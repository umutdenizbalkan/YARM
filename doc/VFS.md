<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->

# YARM VFS

> **Ownership rule.** VFS request-loop ABI, shared-I/O contract, shared-I/O
> mapper requirements, and proc/VFS typed codec freeze constants live here.
> Per-server filesystem behavior lives in
> `doc/FILESYSTEM_AND_STORAGE_CONTRACTS.md`. The kernel-side directive
> status lives in `doc/KERNEL_UNLOCKING.md`. New VFS fragment files are
> forbidden; update this doc instead. See `doc/DOCUMENTATION_MAP.md`.

The authoritative implementation lives in
`crates/yarm-control-plane-servers/src/control_plane/vfs/service.rs`.

---

## 1. VFS server position in the capability graph

The VFS server requires three caps before entering its resident loop:

| Slot | Constant | Content |
|------|----------|---------|
| 12 | `process_manager_service_recv_ep` | VFS server's own IPC receive endpoint cap |
| 13 | `service_extra_cap_0` | send cap to `initramfs_srv` (for CPIO lookups) |
| 14 | `service_extra_cap_1` | send cap to `devfs_srv` (for `/dev/` requests) |
| 17 | `service_admin_recv_ep` | receive side of the mount-admin endpoint (§3.2; VFS-CORRECT1B) |

These caps are delivered by the PM spawn path: the init server places the
initramfs and devfs send caps into `SpawnV5CapArgs.service_caps[0]` and
`[1]` before calling `PROC_OP_SPAWN_V5_CAP` for `image_id=6`. PM copies
them to slots 13 and 14 of the VFS task's startup args. Slot 12 is the recv
endpoint cap the VFS server blocks on in its resident loop. It is distinct
from PM's recv cap.

---

## 2. Two-phase startup

### Phase 1 — Setup loop (`run_request_loop`)

The VFS server accepts control-plane probe messages on the path prefix
`b"/control-plane/vfs-probe"`. Purpose: allow PM or init to verify the VFS
server is live and has completed mount-table registration before any
client opens files. The setup loop uses
`synthetic_roundtrip_call_reply_with_budget`
(`crates/yarm-control-plane-servers/src/control_plane/ipc_roundtrip.rs`),
which internally calls `ipc_recv_with_deadline` (timed receive) and
`ipc_reply` (reply-cap send). This satisfies the Phase 6 migration
invariant: no legacy blocking `kernel.ipc_recv(` calls.

The setup loop exits when the probe is acknowledged; control transfers to
Phase 2.

### Phase 2 — Resident loop

The resident loop calls `ipc_recv_v2(recv_cap)` on slot 12 indefinitely.
For each delivered message it routes by opcode, performs the operation,
and replies through the reply cap.

---

## 3. Frozen opcodes (v1)

Authoritative values from
`crates/yarm-ipc-abi/src/vfs_abi.rs`. Also pinned in
§ "Proc/VFS typed codec freeze" below.

| Name | Value | Direction | Purpose |
|------|-------|-----------|---------|
| `VFS_OP_OPENAT` | `10` | client → VFS | open a file, returns fd |
| `VFS_OP_CLOSE` | `11` | client → VFS | close fd, release table entry |
| `VFS_OP_READ` | `12` | client → VFS | read from open fd |
| `VFS_OP_WRITE` | `13` | client → VFS | legacy length-only write |
| `VFS_OP_IOCTL` | `14` | client → VFS | (reserved) |
| `VFS_OP_STATX` | `22` | client → VFS | stat a path (no fd required) |
| `VFS_OP_WRITE_INLINE` | `28` | client → VFS | inline write (FAT-only route; 1–96 bytes payload, current-open-file-offset semantics) |
| `VFS_OP_MOUNT_REGISTER` | `23` | — | retired by VFS-CORRECT1B: always refused, status 5 (§3.2) |
| `VFS_OP_MOUNT_STAGE` | `29` | administrator → VFS admin endpoint | stage a mount, backend endpoint transferred (§3.2) |
| `VFS_OP_MOUNT_COMMIT` | `30` | administrator → VFS | commit a staged mount (§3.2) |

Live shared-I/O opcodes `26`, `27`, and `28` (generic) **remain unsupported** at
the generic `VfsService` level. The exact-inline `VFS_OP_WRITE_INLINE = 28`
is FAT-only (the FAT service implements it directly; the generic router
rejects it). See §5 for the shared-I/O status.

Replies to the operations the router forwards are payload completions (§3.1); the reply
opcode is not part of the contract (NR 7 does not carry it). Mount registration replies with a
4-byte status (§3.2).

### 3.1 Request/reply transaction and completions (VFS-CORRECT1A)

One VFS operation is one NR 6 (`IpcCall`) and, **only when NR 6 succeeded**, one blocking
`ipc_recv_v2` on the caller's reply endpoint. Any NR 6 failure — `WouldBlock` included — has
delivered nothing (the kernel's send path returns the error and removes the transfer envelope), so
it is returned at once and no receive is attempted. This holds for the client wrappers
(`yarm_user_rt::vfs_client`), for the router's forward to a backend, and for PM's VFS calls.
Nothing is retried; in particular a READ is never re-sent, because a second READ after an
ambiguous completion could advance the file cursor twice.

NR 7 (`IpcReply`) delivers the reply's payload bytes and at most one transferred capability; the
kernel rebuilds the message from the payload, so the replier's `Message.opcode` does not reach the
caller. Every reply to an operation the router forwards (STATX, OPENAT, READ, CLOSE,
FILE_GRANT_RO), and every router-local error for one, is therefore a **completion carried in the
payload** (`yarm_ipc_abi::vfs_abi::VfsCompletion`):

| offset | size | field | |
|---|---|---|---|
| 0 | 2 | magic | `VFS_COMPLETION_MAGIC` (`b"VC"`) |
| 2 | 2 | op | the `VFS_OP_*` this completes |
| 4 | 4 | status | `VFS_STATUS_OK` or a `VFS_STATUS_ERR_*` |
| 8 | 8 | value | OPENAT: fd; READ: byte count; STATX: the statx value; CLOSE: 0; FILE_GRANT_RO: file length; 0 on error |
| 16 | 8 | fd | the request's fd (READ, CLOSE, FILE_GRANT_RO); 0 for path operations |
| 24 | n | data | READ success only: exactly `value` bytes |

The reply carries a transferred capability exactly when it is a successful FILE_GRANT_RO, and never
a reply capability. All fields are little-endian. Kernel syscall ABI v13 is unchanged; this is a
service wire format.

**Limits.** An NR 7 reply carries at most `Message::MAX_PAYLOAD` = 128 payload bytes, so one READ
completion carries at most `VFS_INLINE_READ_MAX` = 128 − 24 = **104** bytes. NR 6 places the
2-byte opcode in front of the request payload inside the same 128-byte limit, so a request payload
is at most `VFS_REQUEST_PAYLOAD_MAX` = 126 bytes (a READ request is 32).

**Validation** (`validate_vfs_completion`, shared by the client, the router and PM) happens before
a byte is copied, an fd is published or a grant is consumed: magic and length, operation, fd echo,
status (an error carries value 0, no data and no capability), the READ count against the request
(≤ requested, ≤ 104) and against the bytes actually carried (equal), and the capability shape. A
caller can tell apart: a transport failure (`VfsClientError::Send` / `Recv` / `NoReply`), a
malformed completion (`Malformed(fault)`), a router or backend error (`Status(code)`), and end of
file (`Ok(0)` for a nonempty request).

**READ semantics.** `vfs_read(fd, buf)` asks for `min(buf.len(), 104)` bytes. The resident server
asks its backend for at most that many **before** the backend advances its cursor, so the next READ
starts at the first undelivered byte, and the completion carries exactly the bytes delivered; a
backend that reports a count without bytes (no byte source) answers `VFS_STATUS_ERR_UNSUPPORTED`,
never a success. On success the client copies exactly the validated count into `buf[..n]` and
leaves `buf[n..]` untouched; a short read is valid. On any error `buf` is untouched. A zero-length
request is valid and returns 0; EOF repeats.

**Status codes** (`VFS_STATUS_ERR_*`): 1 unknown op, 2 invalid path (including a path the backend
does not have), 3 no mount, 4 bad fd (not in the router's table for this client, or unknown to the
backend), 5 backend transport (forward send or backend receive failed), 6 codec, 7 unsupported, 8
permission (backend path policy), 9 no free fd, 10 backend completion malformed (the router
validated the backend's reply and did not relay it).

**Router.** The router validates each backend completion for the forwarded (op, fd, length) before
it touches its fd table or relays anything: an OPENAT fd is tracked only from a valid success, a
CLOSE removes the entry only on a valid success, and a malformed backend completion is answered with
status 10 instead of being relayed. `VFS_OP_MOUNT_REGISTER` keeps its own 4-byte status reply;
`VFS_OP_READ_BULK` (retired since Stage 197A) is relayed unvalidated.

**PM.** PM publishes an OPENAT fd and consumes a FILE_GRANT_RO MemoryObject only from a validated
completion (status, op, fd echo, a transferred cap present exactly on success); any other outcome
is a hard failure for that image, as before (no fallback exists).

**Fixture.** Every QEMU initramfs carries `etc/vfs-fixture`, served as `/initramfs/etc/vfs-fixture`:
300 bytes, `byte[i] = (i * 131 + 43) mod 256` (`scripts/fixtures/README.md`). Later VFS passes
compare against it.

**Not in this contract** (later passes): fd namespaces, grant reclamation, shared buffers and rings, a per-request nonce (association is the
operation plus the fd; the one-shot reply capability and the client's sequential calls cover the
rest), and any other service's send/reply path.

### 3.2 Mount authority and capability identities (VFS-CORRECT1B)

**Capability identities are full width.** A `CapId` is `generation << 16 | slot index`, a `u64`;
a slot reused more than 65,535 times has an ID above `u32::MAX`. Every user-runtime path carries
the whole value: startup slots (`cap_from_slot`), NR 2 receive metadata (`decode_recv_meta_v2`:
reply capability, transferred capability and the `NO_TRANSFER_CAP` sentinel stay distinct), the
call/reply/send wrappers, the VFS client, VFS's mount and fd routing records, the backends' own
endpoints and PM's FILE_GRANT_RO relay into NR 29. NR 23 and NR 29 return three unpacked lanes
(`doc/SYSCALL_ABI.md`, "Within v13 (VFS-CORRECT1B)"). A truncated ID names another generation of
the same slot, which the kernel refuses as `InvalidCapability`.

**Mount administration is a capability.** At spawn PM asks the kernel for a third endpoint for
`image_id=6` (NR 29 `arg5`, or NR 23 `arg4`): VFS gets its RECEIVE side in startup slot 17, PM gets
the SEND side and returns it to the spawn requester (init) as a transferred capability on the
`PROC_OP_SPAWN_V5_CAP` reply. An ordinary client holds only VFS's public endpoint (slot 12's
send side) and cannot reach the admin endpoint. The authority check is the kernel's: a message on
the admin endpoint was sent by a holder of its SEND capability.

A registration is two steps (`yarm_fs_servers::fs::common::mount_admin`):

1. **Stage.** NR 1 (`IpcSend`) to the **admin** endpoint, opcode `VFS_OP_MOUNT_STAGE`, payload
   `MountStageArgs` (`flags: u64`, `sender_local_cap: u64` — informational, never used for
   routing — `prefix_len: u8`, prefix), and the backend's service endpoint as the message's
   **transferred capability**. The kernel checks the administrator's capability (a stale or
   wrong one refuses the send at the sender; nothing is queued) and installs a copy of the
   backend capability in VFS's CNode under a **VFS-local** ID. The sender keeps its own copy.
2. **Commit.** NR 6 to the **public** endpoint, opcode `VFS_OP_MOUNT_COMMIT`, payload the prefix;
   the reply is a 4-byte status and carries no capability. VFS first drains its admin endpoint
   (non-blocking), then matches the commit to a staged mount by the kernel-authenticated sender
   TID and the prefix. In order: no match → 6 `NOT_STAGED`; flags outside
   `VFS_MOUNT_FLAGS_SUPPORTED` (only `VFS_MOUNT_FLAG_READONLY = 1`) → 8 `UNSUPPORTED_FLAGS`; an
   invalid prefix → 4, a duplicate → 1, a full table → 2; then the **handshake**, one
   `VFS_OP_STATX` of the prefix through the staged VFS-local capability, where the kernel enforces
   object kind, SEND right and live generation (`WrongObject`, `MissingRight`,
   `InvalidCapability`) and a backend must answer with a valid completion → otherwise 7
   `BACKEND`; only then is the mount inserted (0), routing through the VFS-local ID.

`VFS_OP_MOUNT_REGISTER` (23), which named the backend by the **sender's** numeric slot, is refused
with 5 `PERMISSION` whatever it names, as is a commit when VFS has no admin endpoint.

**Failure cleanup.** A refused commit leaves the routing table exactly as it was; existing routes
keep working. No system call deletes a capability, so VFS cannot hand back the copy the stage
brought in: it moves it to a bounded **retained** record (`MAX_RETAINED_CAPS = 8`), logged with
`VFS_MOUNT_ADMIN_REFUSED … retained_cap=` and never routed. A stage that cannot be recorded
(malformed payload, a second stage of the same sender and prefix) is retained the same way. At most
`MAX_STAGED_MOUNTS = 4` stages are held; VFS drains its admin endpoint only while every staged
mount could still be retained, so each acquired capability is always either published or
retained. Past that bound further admin messages stay queued in the kernel and commits answer 6.
Statuses 5 to 8 are new; 0 to 4 keep their meaning.

**Live witness** (`vfs-mount-witness`; optionally with the kernel's `cap-gen-witness`, which
starts every CNode slot at generation 0x1_0001 so every ID exceeds 2^32): init's
`init/vfs_mount_witness.rs` drives the production client against the resident VFS and ramfs,
which seeds `/ram/vc1b-witness` (192 bytes, `byte[i] = (i * 37 + 11) mod 256`). Graded by
`scripts/grade-vfs-mount-witness.py`; `scripts/qemu-vfs-mount-witness-smoke.sh ARCH SMP wide|narrow`
also runs the VFS-CORRECT1A grader on the same boot.

**Limits.** The retained record is never drained (eight refusals exhaust mount administration
until VFS restarts); a stage that is never committed holds its slot; association is sender TID
plus prefix, with no nonce; one administrator capability, no delegation or revocation of mount
authority; unmounting does not exist.

### 3.3 Client fd namespace, sessions and canonical paths (VFS-CORRECT1C)

The resident router is `crates/yarm-control-plane-servers/src/control_plane/vfs/router.rs`; the
descriptor model is `yarm_fs_servers::fs::common::fd_space`. Every request except mount
administration is handled in this order.

**1. Who is asking: the session.** A session is a **process**, named by the kernel as
`(thread_group_id, process_incarnation)` through NR 21 `IpcCallerSession` op 0 on the request's
reply capability (`doc/SYSCALL_ABI.md`, ABI v14). Every thread of a process shares it; a process
incarnation is never reused, so a recycled TID or thread-group id names a different session. A
request whose reply capability names no live caller is refused with 8 `PERMISSION` and nothing is
forwarded. The NR 6 sender TID is no longer an identity for anything but mount administration
(§3.2).

**2. Housekeeping.** Before routing, VFS retries at most one undelivered backend close (below) and
asks the kernel, for every other session holding descriptors, whether it still has a live thread
(NR 21 op 1; VFS is a `SystemServer`). A session with none is **reclaimed**: its descriptors are
removed and every backend handle only they referred to is closed at the instance that opened it.
Reclamation is therefore driven by the next request from any client, not by an exit notification.

**3. Descriptors and open file descriptions.** A client fd is chosen by VFS: the lowest number
`>= 3` the session does not hold. It names a descriptor (session, fd), which refers to an open
file description (OFD): the exact backend instance — the mount registration's instance id, unique
for the life of VFS, plus VFS's own full-width endpoint capability — and the backend's handle. A
backend handle never reaches a client and a client fd never reaches a backend. Capacity:
`MAX_DESCRIPTORS = 32` in total, `MAX_FDS_PER_SESSION = 16`.

| op | client → VFS | VFS → backend | backend completion validated against | client completion |
|---|---|---|---|---|
| `STATX` | path | the canonical path, `dirfd` 0, flags and mask as sent | op, fd 0 | value as returned, fd 0 |
| `OPENAT` | path | the canonical path, `dirfd` 0, flags and mode as sent | op, fd 0 | value = the new **client fd**, fd 0 |
| `READ` | client fd, len | backend handle, same len | op, **the forwarded handle**, len | the same bytes and count, fd = client fd |
| `FILE_GRANT_RO` | client fd | backend handle, other fields as sent | op, the forwarded handle, cap present | value as returned, fd = client fd, the capability transferred on |
| `CLOSE` | client fd | backend handle, only when no other descriptor refers to the OFD | op, the forwarded handle | value as returned (or 0), fd = client fd |

A completion that names any other fd — a backend echoing a client fd, say — is malformed (10).
An fd the session does not hold, or one whose instance is no longer the registration in the mount
table, answers 4 `BAD_FD` and is not forwarded.

**4. Open is recoverable.** OPENAT reserves the descriptor and OFD **before** the backend is asked:
a full session or table answers 9 `NO_FD` and nothing is opened anywhere. Then:

- the backend refuses (a valid error completion) → the reservation is released, the status
  relayed;
- NR 6 fails (nothing delivered) → released, 5 `BACKEND`;
- the backend opened handle H → the descriptor is committed and the client told its fd; if that
  NR 7 is refused (the client cannot be told), the open is **rolled back**: the descriptor goes
  and H is closed at the same instance (`VFS_OPEN_ROLLBACK`);
- no reply, or a malformed one → released, 5 or 10, and the open is counted as
  `unknown_backend_opens`: the backend may hold a handle nobody can name. It is never closed by
  guess, because the number may already belong to someone else.

**5. Close and its failures.** CLOSE removes the descriptor first; a failed backend close still
releases the client's fd (as POSIX `close`). The backend close itself settles as: answered →
done (a refusal's status is relayed); NR 6 failed → **pending**, retried later against the same
instance and handle (at most one per request; `MAX_PENDING_CLOSES = 8`, overflow counted); sent but
no valid answer → **quarantined**, never retried, counted. The same settlement covers the rollback
close and reclamation closes. A session that exits mid-operation cannot: VFS is single-threaded,
so a reservation lives only inside one request.

**6. Canonical paths.** For STATX and OPENAT the path is normalized once (`vfs::path::normalize`:
repeated `/` collapse, `.` is dropped, `..` pops a component and stays at `/`, a trailing `/` is
dropped, at most 96 bytes, absolute only); that one result selects the mount (longest prefix, on
whole components: `/ram/bx` is not under `/ram/b/`, `/ram/b` is its root) and is the path the
backend receives, re-encoded with the other fields preserved. A canonical path is never longer
than the one decoded, so the wire limit holds. Symlinks do not exist here.

**7. `dirfd`, `dup`, `fork`, `exec`.** Paths must be absolute, so `dirfd` takes no part; a
nonzero one is logged (`VFS_DIRFD_IGNORED`) and not forwarded. `dup` is not implemented
(`VFS_OP_DUP` answers 1 `UNKNOWN_OP`; the OFD keeps a reference count for it). A fork child is a
new process and so a **new session with no descriptors**: it does not inherit its parent's fds,
and the parent's numbers resolve nothing in it. An `exec` gives the process a new incarnation, so
its old session is reclaimed. `VFS_OP_READ_BULK` (24) is retired: 7 `UNSUPPORTED`. Other fd-bearing
opcodes (`WRITE`, `IOCTL`, `FCNTL`, `POLL`, `EPOLL_*`, `SENDFILE`, shared I/O) answer 1.

**Backend restart.** No path removes or replaces a mount yet. If one did, the new registration gets
a new instance id; an old descriptor's instance is no longer in the table, so it answers `BAD_FD`
and is never forwarded — even to a restarted backend that hands out the same handle numbers.
`Router::instance_gone` then marks its OFDs stale and drops its pending closes (hosted tests only).

**Live witness** (`vfs-fd-witness`; `scripts/qemu-vfs-fd-witness-smoke.sh ARCH SMP wide|narrow`,
graded by `scripts/grade-vfs-fd-witness.py` and, on the same boot, the VFS-CORRECT1A grader):
init's `init/vfs_fd_witness.rs` spawns a second ramfs, mounts it at `/ram/b`, and drives the
two-backend handle collision, canonical spellings and mount boundaries, the full session, a failed
client reply (VFS's one injection under this feature: an OPENAT of `/ram/vc1c-failreply` is
answered first through a stale reply capability), a second thread, and a fork child that exits
holding two descriptors. Each ramfs seeds its files with bytes of its own TID and answers a STATX of
`…/vc1c-stat` with its handle counts.

The witness passes at SMP1 under the unmodified core smokes. At SMP2 its thread and fork child
can run on another CPU while VFS blocks in its receive. They then reach the split receive route's
queue-publication race (`doc/IPC.md` §8.7). The route unwinds exactly and the message is still
received. But the `D2_PUBLISH_RACE_UNWIND` it logs is a stop-ship marker
(`doc/AI_AGENT_RULES.md` §14.3), so every core smoke rejects that boot, and so does the
grader's RACE rule. No exclusion admits it.

**Limits.** Reclamation waits for the next request; a quarantined or unknown backend open stays
open at the backend for its life; descriptors are not shared across processes (no fd passing, no
`dup`); a late reply to a request VFS gave up on could still arrive on its backend reply endpoint
(completion validation rejects one for another operation or fd); a grant a client never releases
is held as long as the client lives (§3.4).

### 3.4 File-grant lifetime (VFS-LIFETIME1, audit finding F08)

Every FILE_GRANT_RO creates a fresh read-only `InitramfsFileSlice` MemoryObject (NR 28 in
initramfs). Until this pass every holder on the path kept its copy for good: initramfs its source
capability after replying, VFS its copy after relaying, PM its copy after NR 29. Each launch left one
registry entry, three capability slots and two delegation links behind.

Each holder now gives up exactly its own copy with NR 22 `CapRelinquish` (`doc/SYSCALL_ABI.md`).
That syscall removes one slot and re-parents the copies delivered from it, so a release never
reaches downstream. Rights, other holders' mappings and the remaining ancestors' revoke authority
are unchanged. The object leaves the registry with its last reference.

| holder | commit point | released by |
|---|---|---|
| initramfs (source) | reply undelivered | at once (`INITRAMFS_GRANT_RELEASE why=undelivered`) |
| initramfs (source) | delivered: when the backend handle the grant was made for is CLOSED | the CLOSE (`why=closed`) |
| VFS (relay) | backend completion rejected (wrong op or fd, malformed, an error status carrying a cap) | at once (`VFS_GRANT_RELEASE why=rejected_*`) |
| VFS (relay) | client reply undelivered | at once (`why=reply_refused`) |
| VFS (relay) | delivered: when VFS closes the backend descriptor (client CLOSE, session reclaim, close retry) | `backend_close` (`why=closed`) |
| PM (recipient) | NR 29 returned, successful or not (the child references nothing of the grant) | at once (`PM_GRANT_RELEASE why=spawned\|spawn_refused`) |
| PM / any client | completion rejected after the kernel installed its capability | at once (`why=rejected_completion`; `vfs_client::vfs_file_grant_ro`) |
| a holder that exits | process teardown | PM's reap (NR 31) releases the dead CNode's grant references (`REAP_GRANT_REFS_RELEASED`) |

A delivered reply is not the relays' commit point. The receiver's copy can still be in flight when
the replier's NR 7 returns, because the delivery is a post-work item. The client's CLOSE comes only
after the client holds its own copy. So the source and the relay release after it, and the order is
fixed by the protocol rather than by timing. PM closes its fd before NR 29, so by the time PM uses
a grant it is the only holder.

`WouldBlock` (a queued transfer still names the slot) parks a release for retry at the holder's
next request (`grant_release::PendingReleases`). `InvalidCapability` is final, since the slot is
already gone. A CapId carries its slot's generation, so a retried release never reaches a newer
occupant of a reused slot. A full table (16 held grants per relay) releases at once instead.

**Limits.**
- A process that exits holding a grant keeps it until reaped. The exit (U9-EXIT1) does no general
  capability revoke, and only PM's restart path reaps; an unsupervised fork child is never reaped
  today. This is general zombie retention, not specific to grants.
- The reap releases the reaped CNode's references to every MemoryObject, file slices and
  allocator-owned objects alike (STORAGE-TRANSPORT1 extended it beyond file slices).
- Releasing a slot in the instant between a receiver taking its transfer envelope and minting its
  copy cancels that delivery, as the sender's exit would. The relays here never do so, because
  they release only after the client's CLOSE.

The live evidence is `scripts/qemu-vfs-lifetime-witness-smoke.sh`, graded by
`scripts/grade-vfs-lifetime-witness.py`, with two negative controls. Its failed handoffs produce
error lines on purpose, which the core smokes would otherwise reject: five `PM_ELF_ZC_FAIL
image_id=14` lines, which the strict x86_64 and AArch64 Phase 3B check forbids, and a few lines the
AArch64 blocker scan flags. The smoke excuses exactly those lines, through
`WITNESS_ZC_FAIL_EXCLUDE_REGEX` and `WITNESS_BLOCKER_EXCLUDE_REGEX`. The grader's `INJECTED` rule
requires each excused line to appear exactly as often as the witness causes it, and nowhere else.

### 3.5 Request trace and the synchronous loop (VFS-PERF1, audit finding F12)

**Trace.** VFS's per-request trace is opt-in: the feature `vfs-request-trace` (default off). The
routine success-path markers go through `vfs_trace!` (`control_plane/vfs/mod.rs`), which is
`yarm_user_rt::log_if!(REQUEST_TRACE, …)`; with the feature off the call is a dead branch, so its
arguments are not evaluated, nothing is formatted and NR 15 is not entered:

| gated (routine, per request) | always logged |
|---|---|
| `VFS_RECV_GOT_MSG`, `VFS_FORWARD_CALL`, `VFS_BACKEND_REPLY`, `VFS_ROUTE_LOOKUP`, `VFS_FD_OPEN`, `VFS_FD_CLOSE`, `VFS_FD_STATE`, `VFS_FILE_GRANT_RO_RELAY`, `VFS_GRANT_HELD`, `VFS_GRANT_RELEASE` (a delivered grant's release), `VFS_DIRFD_IGNORED` | startup and mount administration (`VFS_SRV_*`, `VFS_MOUNT_*`, `VFS_ROUTE_INIT`, `VFS_FD_SPACE_READY`, `VFS_BACKEND_REPLY_CAP`); every failure, refusal and rejection (`*_FAIL`, `*_REFUSED`, `*_REJECT`, `VFS_BACKEND_STATUS`, `VFS_BACKEND_COMPLETION_MALFORMED`, `VFS_FD_BAD`, `VFS_FD_NO_FREE`, `VFS_ROUTE_NO_MOUNT`, `VFS_ROUTE_UNKNOWN_OP`, `VFS_ROUTE_UNSUPPORTED`, `VFS_SESSION_UNKNOWN`, the rejected-completion `VFS_GRANT_RELEASE`); lifecycle and recovery (`VFS_OPEN_ROLLBACK`, `VFS_OPEN_BACKEND_STATE_UNKNOWN`, `VFS_SESSION_RECLAIM`, `VFS_CLOSE_RETRY`, `VFS_GRANT_RELEASE_RETRY`); witness injections |

VFS prints `VFS_REQUEST_TRACE mode=on|off` once at startup. Consumers of the gated markers are the
fd witness grader (`VFS_FORWARD_CALL`, `VFS_ROUTE_LOOKUP`, `VFS_FD_*`), the mount witness grader
and the RISC-V `mount` obligation (`VFS_FORWARD_CALL`), and the lifetime witness grader
(`VFS_GRANT_*`): their smokes build `vfs-request-trace` in every profile, so their evidence is
unchanged. The core smokes, the D2 checker, the storage witness and the read-path witness read none
of them (the D2 fixtures contain VFS lines only as surrounding context).

**Synchronous loop.** VFS handles one client request at a time: a forwarded request is an NR 6 to
the backend followed by a blocking receive on VFS's backend reply endpoint, and VFS receives its
next client request only after that reply (or its failure). A backend that holds its reply
therefore holds every other client, whatever mount it uses. VFS-PERF1 measures it live
(`scripts/qemu-vfs-perf-smoke.sh`, `VP1_BLOCK_*`): a client of the healthy mount `/ram/b/` issued
while backend `/ram/` holds a request completes only after that request is released. This is the
baseline VFS-SESSION1 is compared against. The measured numbers, the workload and how to repeat
them are recorded in `doc/KERNEL_UNLOCKING.md` (VFS-PERF1).

### 3.6 Bounded dispatch: per-mount lanes (VFS-SESSION1, findings F12, F16, F18)

VFS-SESSION1 replaces the synchronous loop for every mount that has a lane. Implementation:
`control_plane/vfs/lanes.rs` (lanes, admission, outbox), `service.rs` (`dispatch`, `run`).

**Shape.** VFS's main thread is the **dispatcher**: the only thread that receives client requests
and the only thread that replies to clients; it never makes an NR 6. Each **lane** is a VFS thread
(NR 11) with a reply endpoint of its own; it runs the router for one request at a time and makes
that request's backend calls (NR 6, then a blocking receive on its own endpoint). ABI v16 creates
endpoints only at spawn, so the endpoints come from there:

| lane | reply endpoint | serves |
|---|---|---|
| 1.. | the mount backend's spare reply endpoint (ramfs makes no calls of its own), donated as a RECEIVE capability: init asks the backend (`VFS_BACKEND_OP_LANE_EP`, init only, once) and stages it with the prefix (`VFS_OP_MOUNT_STAGE_LANE`); VFS starts the lane when it commits that prefix | that mount |
| 0 | VFS's own reply endpoint | mounts with no lane (initramfs, devfs) and every mount commit's handshake |

Lane 0 starts at the first mount commit, before that commit's handshake, once the administrator
has given VFS a SEND capability to its own endpoint (`VFS_OP_ADMIN_SELF_SEND`, sent by init right
after VFS's spawn): from then on only lane 0 ever calls through VFS's reply endpoint. Until then
(and always under the `vfs-nc-sync-router` control) VFS serves requests synchronously as in §3.5.

**Admission and backpressure.** The dispatcher resolves the caller's session (NR 21) and the
request's mount instance (by path, or by descriptor), and admits it to that instance's lane: one
running plus `LANE_QUEUE_DEPTH` (4) waiting. A full lane answers `VFS_STATUS_ERR_BUSY` (11) at once,
from the dispatcher; other lanes are unaffected. Requests that name no backend (an unknown session,
an unknown descriptor) are answered on the dispatcher. A lane parked on a full backend endpoint
(NR 6 has no send timeout, F18) or on a held reply parks only its own mount.

**Binding.** A job carries the authenticated caller (`SessionId`: thread group and incarnation, from
NR 21 on the request's reply capability), the exact one-shot reply capability the dispatcher
received, the mount instance it was admitted for, and a request generation (monotonic per VFS). A
lane that finds the instance no longer its own (the mount was replaced between admission and
execution) answers `BUSY` without touching any backend, and the client's retry is routed afresh.

**Settlement, exactly once.** The lane never replies itself: it posts the reply (capability and
message) to its outbox and wakes the dispatcher with a timed NR 1 to VFS's own endpoint, re-sent
until one is delivered or the outbox was drained on another message's account (the endpoint is
synchronous: a wake that times out is not queued). The dispatcher drains every outbox after each
message it receives: one NR 7 per posted reply, its outcome returned to the lane, which then takes
its next job. A reply refused because the client has gone (its deadline expired, or it exited) is
a settled request: the router's own failure path runs (an OPEN is rolled back, §3.3), and the kernel
frees the dead reply capability (F16, below). Servers on this path (VFS, ramfs, initramfs, devfs)
reply through `ipc_reply_settled`, which retries the kernel's `WouldBlock` ("not now": the caller
has not blocked yet) instead of dropping the reply. Since the VFS-RING1 recovery every server does
(ext4 and fat included: a dropped `WouldBlock` from ext4 hung qual-1's W_1b RISC-V boot), no reply
result is discarded, and a reply whose caller is still live after a full round of `WouldBlock` is
held, not dropped (`doc/KERNEL_UNLOCKING.md`, "settled server replies";
`tests/server_reply_settlement_scope.rs`).

**Housekeeping and deferred closes.** The router's housekeeping (dead-session reclaim, pending
backend-close retries) runs on the lane serving the request, and closes only backends that lane
owns (`owns_instance`); another lane's closes stay pending (`NotDelivered`) for that lane. A session
with a job in flight on any lane (`session_busy`) is never reclaimed.

**F16.** Before VFS-SESSION1 every reply refused because its record was settled left a dead reply
capability in VFS's CNode; a server answering abandoned requests lost a slot per request. The kernel
now frees that slot on the refusal (`doc/KERNEL_UNLOCKING.md`, VFS-SESSION1 (2a/3)).

**Live witness** (`scripts/qemu-vfs-perf-smoke.sh`, graded by `scripts/grade-vfs-perf.py`): with
backend A holding a request (A acknowledges it), mount B completes its STATX and a fresh OPEN that
reaches B's backend (B's own OPENAT count rises) before the coordinator (init) releases A; the same
with A's endpoint provably full and VFS's sender to A parked on it (`VS1_FULL`); a fresh STATX of A
after each (recovery); and abandon rounds that keep VFS's CNode occupancy flat (`VS1_LEDGER_CNODE`).
The `vfs-nc-sync-router` image fails the PROGRESS rule and only it. The witness's bounds (B's
window, A's stall, the abandon and exit-round deadlines, every settle wait and its poll period, the
direct witness's handoff deadline) are calibrated on the quiet benchmark console; an instrumented (verbose) image stretches them all by 8 (`VS1_PROGRESS_BEGIN
time_scale=8`), because there every kernel line goes through the serial console and on RISC-V one
VFS operation takes 0.7-2 s of guest time. The acceptance claims rest on the quiet images.

**Grant releases under lanes.** A relayed grant reply can now reach its client before the client
blocks on its reply endpoint; the kernel then queues it (`QueueUnblocked`), and until the client's
receive materializes it, NR 22 on VFS's copy answers `WouldBlock`. VFS parks that release and retries
it at its next request, exactly as VFS-LIFETIME1 specifies (`VFS_GRANT_RELEASE_RETRY`, an always-on
line that can therefore appear inside a measured phase). The witness's ledger checkpoints read VFS's
parked count from its counter query and account those slots separately: they are grant copies, not
reply capabilities.
Lanes also let VFS's release of its relay copy run on one CPU while initramfs releases the source
copy on the other. Until VS1-K2 the kernel answered that race `WouldBlock` too (the neighbour's commit
moved a link between NR 22's plan and commit) and VFS parked a release nothing was pending on; NR 22
now plans again itself (`CAP_RELINQUISH_REPLAN`, at most four attempts in all), so the release
completes in the same call.

### 3.7 Delegated file sessions (VFS-SESSION1)

An already-open file's I/O can go from the client straight to the backend that holds it, with no
VFS hop. ABI: `yarm_ipc_abi::file_session_abi`; backend: `yarm_fs_servers::ramfs::session`
(`DirectServer`); client: `yarm_user_rt::file_session` (`DirectFile`, `Window`); VFS:
`Router::open_session` / `session_admin_reach`.

**Open (through VFS).** `VFS_OP_OPEN_SESSION` (40) carries an `OpenAtInlinePath` whose `flags` hold
the rights (`SESSION_RIGHT_READ`/`_WRITE`) and `OPEN_F_WANT_REACH`. VFS resolves and canonicalizes
the path, routes it to its mount (the mount authority of §3.2), reserves a client descriptor
(§3.3), and asks the backend `VFS_BACKEND_OP_SESSION_OPEN` (42) for the owner the kernel named
(NR 21 op 0: thread group and process incarnation) — never one the client claims. The backend
accepts this only from VFS (the thread group init named once with `VFS_BACKEND_OP_TRUST_VFS`, 44).
VFS's descriptor for the session has the backend handle `session_handle(id, generation)` (the tag
bit 63), so the client's close, a dead owner's reclaim (§3.3) and an OPEN's rollback all reach the
backend as an ordinary `VFS_OP_CLOSE` of that handle and end the session. The reply is the
descriptor and a `SessionGrant` (session id/generation, backend epoch, VFS's instance), plus — only
when asked — a copy of VFS's SEND capability to the backend's endpoint (the reach). A reply that
cannot be delivered rolls the session back at the backend before VFS forgets it.

**Authority, per use.** ABI v16 creates no endpoints at run time, so a session is not a private
endpoint: every session's owner shares the backend's one service endpoint. Each direct request is
authenticated on its own: the backend asks the kernel who sent it (NR 21 op 0 on the request's
reply capability) and serves it only if that is the session's owner (thread group *and*
incarnation), the `(id, generation)` names a live slot, and the session holds the right. The reach
is a SEND capability and cannot be revoked from the owner's CNode; nothing depends on it. The
events that end a session's authority are the backend's own: its close (`STALE` after), the
owner's exit (a new incarnation never matches; VFS's reclaim then ends the session), the slot's
reuse (a new generation) and the backend's replacement (another endpoint; slot generations start
from the instance's epoch, `first_generation`). Threads of the owner share the session and its
one cursor (one OFD); a fork child is another thread group and is refused (`NOT_OWNER`) — it opens
its own session. Registered windows do not survive a fork in either process (§3.8, "Registered
memory across fork"): the runtime refuses them, and memory mapped after the fork registers anew.

**Inline I/O.** One frame: 128 payload bytes. `DIRECT_OP_READ`: a 24-byte `DirectIo` request, a
completion of 24 bytes plus at most 104 data bytes. `DIRECT_OP_WRITE`: the 24-byte header plus at
most 104 data bytes. `DIRECT_F_EXPLICIT_OFFSET` = pread/pwrite (the cursor neither read nor moved);
without it the session cursor is used and advanced. Reads past EOF are short (0 at EOF). Copies:
backend file→frame, kernel frame→client buffer, wrapper→caller (READ); the reverse for WRITE.

**Registered windows.** The owner maps an NR 13 object-mode buffer, asks VFS for a copy of the
backend's ADMIN SEND (`VFS_OP_SESSION_ADMIN_REACH`, 41: only for the holder of a session
descriptor on that backend instance; init stages it with the mount, `VFS_OP_MOUNT_STAGE_ADMIN`, PM
provisions the endpoint for the ramfs image) and registers the buffer with STORAGE-TRANSPORT1's
ticketed `regio` protocol (`common::regio`, now shared by ramfs and the block stack). A transfer
(`DIRECT_OP_READ_REG`/`_WRITE_REG`, a 48-byte `DirectRegIo`) names the session id/generation, the
registration id/generation, a request id (echoed in the completion's `fd`), the direction, the
window offset, the length and the file offset; the backend copies between the file and its own
mapping of the window — the one copy — and the completion carries no data. No mapping or unmapping
happens per transfer. Access discipline (F15): a transfer takes `&mut Window`, so the owner cannot
read the window or start a second transfer on it while one is in flight; the call returns only
after the completion; unregistering consumes the window; the backend serves one request at a time,
so a close from another thread lands before or after a transfer, never inside it, and the
backend's own mapping keeps the pages valid either way. An owner's windows are released with its
last session (`RegTable::release_owner`), since a session server cannot ask the kernel whether the
owner lives (NR 21 op 1 is the SystemServer's).

**Live witness** (`scripts/qemu-vfs-perf-smoke.sh`, rules DIRECT, D_SEMANTICS, D_FAILURES, SWEEP;
init `vs1_direct.rs`, client `ramfs/session_witness.rs`): with mount A held, a client's inline and
registered READ/WRITE on mount B, every byte checked against the client's shadow of the file, each
one request and one completion, VFS's own counters unchanged (no request, no backend call, no
reply), no file byte in IPC for registered transfers, no mapping syscall in client or backend in
steady state; cursor, pread, EOF and separate-OFD semantics; `NO_RIGHT`, `STALE`, `NOT_OWNER`, a
retired registration refused; an OPEN whose reply is abandoned rolled back; an exited owner's
session and window reclaimed; and a sweep (103/104/105/512/4096/8192 bytes) of relay through VFS,
direct inline, registered with one registration, and registered per operation. Controls:
`nc-direct-relay`, `nc-direct-bytes`, `nc-direct-nogen`. Threads, fork, backend replacement and
close-during-transfer are hosted-tested (`ramfs::session` tests), not live.

### 3.8 Session queue pairs (VFS-RING1)

A delegated session (§3.7) may carry one submission/completion queue pair, so a client can have
many registered-window transfers in flight and collect their completions with few IPC
notifications. VFS stays on the open and lifecycle path only. ABI: `yarm_ipc_abi::ring_abi`;
backend: `ramfs/session_ring.rs` (inside `DirectServer`); client: `yarm_user_rt::file_ring`
(`BufPool`, `Lease`, `RingQueue`).

**Binding (authenticated once, enforced per entry).** A queue entry is shared memory: it has no
reply capability for NR 21 to name its sender. The authority is therefore established at
`RING_OP_CREATE` (an NR 6 on the backend's endpoint, authenticated like every direct request) and
pinned: the ring is bound to the creating process's `(thread group, incarnation)`, the session's
`(id, generation)`, the control registration's `(reg_id, generation)` and the backend instance
(its epoch is in the header the backend writes, and the client checks it against its grant). One
ring per session; the control area is a `regio` registration of the same owner, direction both, at
least `ring_bytes(entries)` (`entries` a power of two, 1–256). Every entry is then checked against
the binding before it is executed: the session still live with the same generation and owner
(`authorize`), the operation's right held, the window a live registration of the SAME owner, never
the ring's own (or any ring's) control area, the range inside the window. Nothing the client writes
into the ring can change the binding. The control area stays registered while the ring lives
(`UNREGISTER` → `Busy`) and is never a data window (a synchronous transfer naming it → `Busy`).

**Layout and index ownership.** Header page (each word on its own 64-byte line), then the SQ
(32-byte `Sqe`s) and the CQ (16-byte `Cqe`s). 32-bit free-running indices; slot = `index &
(entries - 1)`; counts are `tail - head` (wrapping).

| word | written by | ordering |
|---|---|---|
| `sq_tail` | client | entry bytes, then a RELEASE store; the backend's load is ACQUIRE |
| `sq_head` | backend | RELEASE store after the snapshot of the entries it passes |
| `cq_tail` | backend | completion bytes, then a RELEASE store; the client's load is ACQUIRE |
| `cq_head` | client | RELEASE store after it read the completions |
| `backend_idle`, `cq_space_wanted` | backend sets 1, client swaps to 0 | see the wake protocol |
| `client_waiting` | client sets 1, backend swaps to 0 | see the wake protocol |
| `state` + final `sq_head`/`cq_tail`/reason | backend (teardown) | the finals, then `state = DEAD` |

The backend keeps its own `sq_head` and `cq_tail` and never reads them back; every client word it
reads is bounded (`sq_tail - sq_head <= entries`, `cq_tail - cq_head <= entries`); an impossible
value poisons the ring (torn down, reason `POISON`).

**Acceptance and completion reservation.** An entry is *accepted* when the backend has reserved a
CQ slot for it (`cq_tail + accepted-unposted - cq_head < entries`), copied it into its own memory
(the snapshot — the shared slot is never read again) and advanced `sq_head` past it. Every
accepted entry gets exactly one completion, success or refusal (`CQE_STATUS_BAD_ENTRY` for an
unknown op or flag, cursor I/O or zero length; `CONFLICT`; `CONTROL_AREA`; `STALE`, `NO_RIGHT`,
`REG` with the `RegStatus`, or the file status). An entry the backend has no CQ room for stays in
the SQ, unaccepted: the backend stops that ring (`cq_full_stops`), asks for space and serves other
rings. A client may have `entries` unaccepted entries and `entries` posted, unreaped completions.
At teardown (`RING_OP_DESTROY`, the session's end — close, reclaim, sweep —, poison, the control
area revoked) the backend publishes `DEAD` and its final `sq_head`: every index below it was
accepted and completed, every index at or above it was never accepted and never will be. A
revoked control area is not written at all (the client's mapping is gone).

**Explicit offsets.** Queued I/O must carry `SQE_F_EXPLICIT_OFFSET`; it never reads or moves the
session's shared cursor. The synchronous calls keep the cursor contract of §3.7.

**Wake protocol.** Each side publishes, issues a SeqCst fence, then checks the other's flag.
*Backend sleep:* before blocking on its endpoint the backend stores `backend_idle = 1`, fences and
re-reads every ring (`arm_rings`); it blocks only if the re-read found nothing. A producer
publishes `sq_tail`, fences and, if it swaps `backend_idle` from 1 to 0, sends ONE doorbell (an
NR 1 `RING_OP_DOORBELL`, never blocking: a full endpoint means the backend is awake anyway).
Either the backend's re-read sees the entry or the producer sees the flag. *Reverse wake:* a
backend stopped on a full CQ stores `cq_space_wanted = 1`, fences and re-reads `cq_head`; a
client that advanced `cq_head` fences and, if it swaps the flag from 1 to 0, rings once. *Client
sleep:* the client stores `client_waiting = 1`, fences, re-reads `cq_tail` and waits on that word
with a shared futex (the kernel compares before parking; the key is the frame's MemoryObject, the
same in both processes); a backend that posted completions fences and, if it swaps the flag, calls
NR 10 on the word. A doorbell or a futex wake carries nothing: both sides re-read on every wake,
so a spurious one is harmless and the doorbell is only a hint. While the backend is busy it clears
`backend_idle` and producers ring nothing. Between ring passes that accepted work, the backend
polls its endpoint (NR 5, deadline 0), so synchronous requests and rings interleave.

**Buffer lifetime through completion.** A synchronous transfer borrows `&mut Window` until it
returns. The asynchronous equivalent is an owned `Lease` of a byte range of a registered window,
issued by a `BufPool`: exclusive (the CPU or the backend may write it: a READ's destination) or
shared (read-only for all: a WRITE's source; shared leases may overlap each other). The pool
refuses a lease overlapping an exclusive one, and an exclusive one overlapping anything.
`RingQueue::submit` takes the lease by value and keeps it in its in-flight table until the entry's
completion is reaped; only the `Completion` gives it back. So while an operation is in flight its
range cannot be read, written, released, re-leased for a conflicting use, or have its window
unregistered (`BufPool::take_window` refuses while any lease of the window is outstanding). A
dropped lease keeps its range leased forever (a lost lease can only waste a range). A queue
dropped with entries in flight first destroys its ring by RPC — the backend answers only when it
will touch none of them again — and its leases are dropped, i.e. stay quarantined. On the backend
an entry is in flight only inside the pass that accepted it (ramfs is single-threaded, so no close,
unregister or other request interleaves with it); within one pass a later entry overlapping an
earlier one where either writes the window is refused (`CONFLICT`).

**Who can write the ring.**

| event | the owner's later writes | another process's writes | the backend |
|---|---|---|---|
| fork | refused by the runtime (`Forked`); had they been made they would land in a private copy (copy-on-write in the parent too) and never be seen | the child's writes land in its own copy: never seen; its runtime refuses them too | keeps serving its mapping until destroy or session end; accepts nothing new |
| close / reclaim / sweep | ignored: the ring is `DEAD`, never read again | — | wrote `DEAD` + finals, then released the control area |
| destroy | ignored likewise | — | same, on the owner's authenticated RPC |
| backend replacement | ignored: the old instance's mapping died with it | — | the new instance knows no ring of its predecessor (`STALE_RING`) |

Fork is the subtle one: every writable page is copy-on-write after fork in BOTH processes
(`cow_clone`), so the parent's first write to its ring after a fork lands in a private copy the
backend never sees. `RingQueue` therefore refuses every operation once the process forked through
this runtime (`syscall::fork_epoch`, bumped by `fork` and `fork_raw` in parent and child) with
`Forked`; the parent destroys the ring by RPC and builds a new one, on memory mapped after the
fork. The same holds for §3.7's registered windows (VR1-F1, repaired by VFS-FORK1 below). The child
cannot use the parent's session anyway (`NOT_OWNER`).

**Registered memory across fork (VFS-FORK1).** *The defect (VR1-F1).* NR 12 write-protects every
writable page of the parent and maps it copy-on-write into the child, MemoryObject-backed window
pages included (`cow_clone` has no shared-mapping exception), and a COW fault always copies into
a new frame and a new object (`private_copy`). So the first write either process makes to a window
page after a fork moves that process off the frame the backend maps. On the baseline a registered
WRITE then reported success while the backend stored the window's pre-fork bytes, a registered
READ reported success while the caller's view kept its old bytes, a new ring could be built on a
pre-fork control window, and a pre-fork lease was accepted on a ring made after the fork
(reproduced live: x86_64 SMP2, witness case `forkwin`, VFS-FORK1 evidence `repro-baseline-x86_64`).
Re-registering a pre-fork buffer already failed (the ticket write COW-breaks page 0, the backend
reads the original frame: `Auth`), but the existing registration kept working on stale data.

*The contract.* Memory meant for registration is a `RegBuf`, stamped with the runtime fork epoch
(`syscall::fork_epoch`) read *before* it was mapped (`RegBuf::map`; `RegBuf::adopt` for memory the
caller mapped itself, with the epoch it read first). A window keeps its buffer's stamp; a queue
keeps its control window's. Once the epoch differs, every use is refused before anything is sent,
any request id consumed or any SQ entry written: `DirectFile::register` (`SessionError::Forked`,
the buffer returned), `read_window` / `write_window` (`Forked`: no file change, no cursor move, no
backend call), `BufPool::add` and `lease` (`LeaseError::Forked`, the window returned),
`RingQueue::create` on a pre-fork control window (`RingError::Forked`, before the RPC, the window
returned) and `RingQueue::submit` of a lease of a pre-fork data window (`Forked`, the lease
returned), on any queue, including one built after the fork. A stamp is never refreshed: no call
turns pre-fork memory into current memory; only memory mapped after the fork registers and works,
with exact bytes both ways.

*Parent and child.* Both processes see the epoch move (the child inherits the advance made before
the syscall and makes its own after it), so in both every pre-fork buffer, window, lease and queue
is refused. The parent keeps its sessions and its registrations; the child's runtime refuses
before the backend would (`NOT_OWNER`), so a child's attempt costs no IPC.

*Cleanup.* Authenticated RPCs that read no shared memory stay allowed after a fork:
`DirectFile::unregister` (returns the buffer, still stale; on failure the window comes back),
`RingQueue::destroy`, session close. `BufPool::take_window` hands a pre-fork window back even
with leases outstanding — they can never be submitted again, and a forked queue cannot settle its
in-flight ones — and retires their records (those leases turn foreign), so no registration is
stranded. Owner exit and VFS's reclaim release everything as before.

*Failed and concurrent fork.* `syscall::fork` and `fork_raw` advance the epoch once before entering
NR 12 and once after it returns, whatever the result (AArch64 and RISC-V have no error lane; a
failed fork is treated as a fork everywhere — conservative: registrations made before it must be
re-made). Fork is allowed in a multithreaded process (`handle_fork` clones only the caller); a
sibling thread that checks after the first advance is refused at once, and memory mapped while
the fork is in progress is stale after the second. Check-to-use: an operation already past its
check when the fork begins proceeds; it holds the window exclusively (`&mut Window`), so no write
of this process COW-breaks its pages meanwhile and its bytes are the backend's; the next
operation is refused. A queue's SQ write racing a fork that began after its check lands, at
worst, in a private copy the backend never reads, and the following `publish` is refused: the
entry is never accepted and never completed, and its lease is retired with the window.

*Runtime, not kernel.* All of this is enforced by `yarm-user-rt`, not by the kernel: an NR 12
issued without the runtime's wrappers does not move the epoch, a process that maps its own memory
and passes a later epoch to `RegBuf::adopt` defeats the check, and the backend cannot tell a
stale window from a fresh one. The steady-state cost is one atomic load and compare per transfer,
registration, adoption, lease and submission; no IPC, mapping, lock or allocation was added.

*Limits; a VM pass.* A READ already in flight when the fork happens completes into the shared
original frame, which the child also maps until it writes that page (VF1-F3: child visibility).
Storage transport's regio clients (blkcache, the block service, the STORAGE-TRANSPORT1 witness's
own helper) have the same exposure for a client that forks with live registrations; none does
today, and the runtime check does not cover them (VF1-F2). The kernel
attribute that closes them exists since VM-SHARED2 (NR 13 mode `0x3`, memory excluded from fork,
`doc/VM_SHARED_DESIGN.md`), but no registration here uses it yet, so both exposures stand for
every window, ring and storage buffer in use, and the runtime keeps refusing after a fork. Witness: the ring-quiet lifetime case
`forkwin`, graded by FORKWIN; controls `nc-fork-window`, `nc-fork-data-window`,
`nc-fork-ctrl-window`; hosted tests `ring_e2e::fork_*` and `yarm-user-rt` `tests/fork_epoch.rs`.

**Live witness** (`scripts/qemu-vfs-perf-smoke.sh` profiles `ring-quiet`, `ring-verbose`, graded
by `scripts/grade-vfs-ring.py`; init `vr1_ring.rs`, client `ramfs/ring_witness.rs`). Acceptance: A
completes 128 reads and leaves its CQ full and undrained, with 128 more submitted that the backend
cannot accept; B's byte-checked reads and write on its own ring complete while A's indices stand
still; then A drains and all 256 complete exactly once. Forced races at the three points where a
lost wake would hide (`RACE_BEFORE_ARM`, `RACE_AFTER_ARM`, `RACE_CQ_BEFORE_ARM`). Lifetime:
overlap, a backend conflict, a stale registration, a dropped queue, a session closed with entries
unaccepted, fork, owner exit. Benchmark: the ring against the warm registered direct RPC, on the
same windows, ranges, offsets and bytes, interleaved. Controls: `nc-ring-lost-wake` (WAKE),
`nc-ring-drop-cqe` and `nc-ring-dup-cqe` (EXACT), `nc-ring-bell-per-op` (COALESCE). Backend
replacement and the interleavings of the wake protocol are hosted-tested (`ramfs::session`
`ring_tests`, `ring_e2e`: the production client against the production server over shared memory).

**Limits.** RAMFS only; one ring per session, four per backend; at most 16 registrations per
backend (a ring's control area is one); windows of at most 16 KiB (`REG_MAX_PAGES`), so the depth
of distinct exclusive ranges is bounded by the windows a client registers; the backend executes
entries synchronously within a pass (no backend-side concurrency); the owner's own release of a
registered object between the backend's liveness check and its use is not prevented (as in §3.7).

---

## 4. Fd / mount table semantics

### Fd table

The client fd namespace of §3.3: descriptors are per **session** (process), numbered by VFS,
and refer to open file descriptions bound to one backend instance and handle.

- A `VFS_OP_READ`, `VFS_OP_CLOSE` or `VFS_OP_FILE_GRANT_RO` for an fd the calling session does not
  hold returns `VFS_STATUS_ERR_BAD_FD`, and nothing is forwarded.
- `VFS_OP_CLOSE` removes only the calling session's descriptor; another session's file with the
  same number is unaffected.

### Mount table

- Dynamic mount registration is the two-step stage/commit protocol of §3.2, by the holder of the
  mount-admin capability (init, for `ramfs`, `ext4` and optionally FAT).
- Mount-table changes are committed before the commit's reply; a refused commit changes nothing.

### Unknown opcode

The router replies `VFS_STATUS_ERR_UNKNOWN_OP` immediately and continues —
the loop must not drop the recv slot.

---

## 5. Shared-I/O contract (currently unsupported in production)

The VFS shared-region mapper design (FS-19) concluded that a
**userspace-only production mapper is not currently safe**. A future,
separately reviewed kernel ABI is required to return authoritative object
metadata and to resolve the legacy `ipc_recv` versus `recv-v2` map-intent
lane conflict.

### Current state

- `UnsupportedSharedIoMapper` remains the production default.
- Live VFS opcodes `26`, `27`, and `28` (generic) **remain unsupported**.
- RAMFS shared-I/O remains test/helper-only.
- FAT production writes remain unwired.
- ext4 remains read-only.

### Required future mapping metadata

A future versioned mapped-receive result must be logically equivalent to
`MappedSharedObjectMeta` and authoritatively establish:

1. That the transferred capability names a `MemoryObject` or future
   `SharedBuffer` (vs an endpoint / reply / notification / address space /
   other).
2. The effective receiver-local rights after attenuation.
3. Total object size + exact unrounded transferred region length.
4. Object / transfer generation stable across cap-slot reuse.
5. Delivered VFS opcode and request ID on the **same atomic receive** that
   created the mapping.
6. A cleanup-token identity that cannot be confused with a later mapping
   of the same local cap slot.
7. Requester ownership and requester-exit cleanup authority.
8. Whether revocation occurred while the server was using the range.

No existing userspace wrapper can synthesize these facts. A userspace
broker could provide policy and allocation, but it cannot authoritatively
identify kernel objects or rights without a trusted kernel query/result.

### Information available today (audit summary)

| Source | Available fields | Authority |
|--------|------------------|-----------|
| legacy mapped `ipc_recv` / `MappedTransferRecv` | sender TID, receiver-local cap, caller-selected mapping base, page-rounded mapped length, requested map intent | Kernel-authoritative for mapping + local cap; does **not** identify the delivered opcode or exact unrounded length |
| `SharedMemoryRegion` payload | sender offset + exact region length | Decoded by kernel during mapping; not returned in a portable mapped-receive result |
| recv-v2 out metadata | sender TID, application opcode/flags, payload length, returned cap, reply/transfer classification | Cannot currently carry explicit shared map intent (the metadata-length argument occupies the map-intent lane) |
| `VfsSharedBufferDescriptor` | opaque handle, descriptor generation, buffer offset/length, intended access | Helper/service assertion only — **not** a kernel cap slot |
| `VfsReadSharedRequest` / `VfsWriteSharedRequest` | VFS opcode by envelope, FD, file offset mode, requested length, request ID, flags, descriptor | Disabled helper ABI; no mapped transfer is atomically bound to it |
| `VfsSharedIoHandleTable` | local handle allocation + generation reuse protection | Protects helper-local lifecycle state, not kernel identity |
| `VfsSharedIoLifecycle` | direction, request state, terminal reason, first-winner cleanup, fallback gating | Does not own a real mapping / cap / process-exit hook / timeout source / revocation notification |
| `TransferReleaseToken` | local cap + explicit base/length or active-record release | Metadata-only; does not prove object type, rights, request identity, or exact region length |

---

## 6. Proc/VFS typed codec freeze (v2+)

> **CI gate token.** `scripts/check-proc-vfs-codec-freeze.sh` enforces these
> values; `scripts/check-contract-doc-enforcement.sh` greps for the
> `PROC_CODEC_V2_VERSION = 2`, `VFS_CODEC_V1_VERSION = 1`, and
> `scripts/check-proc-vfs-codec-freeze.sh` literals in **this section**. Do
> not rename or reword the constants below without updating both scripts.

### Process Manager (`src/kernel/process_abi.rs`)

- Server ABI version: `PROC_SERVER_ABI_VERSION = 1`
- Typed codec version: `PROC_CODEC_V2_VERSION = 2`
- Extended typed codec versions:
  - `PROC_CODEC_V3_VERSION = 3` (`ProcV3Args`)
  - `PROC_CODEC_V4_VERSION = 4` (`ProcV4Args`)
- Typed request args: `ProcV2Args`
  - Encoding: little-endian `[arg0:u64, arg1:u64]`
  - Exact payload length: `16` bytes
  - Decode policy: **exact-length only** (reject truncated or oversized)
  - Golden vector (stable test fixture):
    - args = `(0x1122334455667788, 0x99aabbccddeeff00)`
    - bytes = `88 77 66 55 44 33 22 11 00 ff ee dd cc bb aa 99`

Additional frozen process payloads:

- `ProcV3Args(parent_pid, image_id, requested_cnode_slots)`
  - Encoding: little-endian `[arg0:u64, arg1:u64, arg2:u64]`
  - Exact payload length: `24` bytes
  - Decode policy: **exact-length only**
- `ProcV4Args(parent_pid, image_id, requested_cnode_slots, task_class_hint)`
  - Encoding: little-endian `[arg0:u64, arg1:u64, arg2:u64, arg3:u64]`
  - Exact payload length: `32` bytes
  - Decode policy: **exact-length only**
  - `task_class_hint` values: `0 = TaskClass::App`, `1 = TaskClass::Driver`,
    `2 = TaskClass::SystemServer`.

Opcodes frozen in this phase:

- `PROC_OP_GETPID = 1`
- `PROC_OP_EXIT = 2`
- `PROC_OP_GETPPID = 3`
- `PROC_OP_SPAWN_V2 = 4`
- `PROC_OP_WAITPID_V2 = 5`
- `PROC_OP_SPAWN_V3 = 6`
- `PROC_OP_SPAWN_V4 = 7`

### VFS (`src/kernel/vfs_abi.rs`)

- Server ABI version: `VFS_SERVER_ABI_VERSION = 1`
- Typed codec version: `VFS_CODEC_V1_VERSION = 1`
- Typed request args: `VfsV1Args`
  - Encoding: little-endian `[arg0:u64, arg1:u64, arg2:u64, arg3:u64]`
  - Exact payload length: `32` bytes
  - Decode policy: **exact-length only**
  - Golden vector:
    - args = `(0x0102030405060708, 0x1112131415161718,
       0x2122232425262728, 0x3132333435363738)`
    - bytes = `08 07 06 05 04 03 02 01 18 17 16 15 14 13 12 11
       28 27 26 25 24 23 22 21 38 37 36 35 34 33 32 31`

### Compatibility policy

Any version or payload-width change must:

1. Introduce a new codec version constant and typed struct.
2. Keep old decode paths intact until all call-sites migrate.
3. Add explicit round-trip and malformed-vector tests for both old and
   new versions.

CI gate: `scripts/check-proc-vfs-codec-freeze.sh` enforces version
constants and runs golden-vector tests.

---

## 7. Smoke / observability markers

The VFS server resident loop emits:

- `VFS_SRV_RECV_MSG op=N` — message received with opcode N.
- `VFS_ROUTE_UNKNOWN_OP op=N` — opcode not handled by router.
- `VFS_ROUTE_ERR status=N` — a router-local error completion (§3.1).
- `VFS_FORWARD_CALL_FAIL op=N err=E` — the forward NR 6 failed; the client got status 5 and the
  backend reply endpoint was not received on.
- `VFS_BACKEND_STATUS op=N fd=F status=S` — a valid backend error completion, relayed.
- `VFS_BACKEND_COMPLETION_MALFORMED op=N fd=F fault=… has_cap=…` — a backend completion failed
  validation; the client got status 10.
- Live witness (init built with `vfs-correct-witness`, `scripts/qemu-vfs-correct-witness-smoke.sh`):
  `VC1A_*`, graded by `scripts/grade-vfs-correct-witness.py`.
- VFS-CORRECT1C (§3.3): `VFS_FD_SPACE_READY`, `VFS_FD_OPEN tgid= incarnation= tid= client_fd=
  instance= target= backend_handle=`, `VFS_FD_CLOSE … outcome=`, `VFS_FD_BAD op= fd= reason=`,
  `VFS_FD_NO_FREE reason=session_full|table_full`, `VFS_OPEN_ROLLBACK`,
  `VFS_OPEN_BACKEND_STATE_UNKNOWN`, `VFS_CLOSE_RETRY`, `VFS_SESSION_RECLAIM`,
  `VFS_SESSION_UNKNOWN`, `VFS_CALLER_SESSION_FAIL`, `VFS_SESSION_ALIVE_FAIL`,
  `VFS_CLIENT_REPLY_REFUSED`, `VFS_DIRFD_IGNORED`, `VFS_ROUTE_LOOKUP path=<canonical> target=
  instance= canonical=0|1`, and `VFS_FD_STATE why= descriptors= ofds= sessions= pending_retry=
  quarantined= pending_overflow= unknown_backend_opens=` after each change. The live witness
  (`vfs-fd-witness`) logs `VC1C_*`, graded by `scripts/grade-vfs-fd-witness.py`.

Optional-FS strict smoke markers (do not rename or remove — see
`doc/KERNEL_UNLOCKING.md` §3):

- `VFS_MOUNT_REGISTER_RAMFS_OK`
- `VFS_MOUNT_REGISTER_EXT4_OK`

---

## 8. Authoring rule

Future VFS changes update **this file** and (where applicable)
`crates/yarm-ipc-abi/src/vfs_abi.rs`. Do **not** create new `VFS_*` /
`PROC_VFS_*` fragment files. Closed phase / milestone outcomes belong in
`doc/PROJECT_HISTORY.md`.
