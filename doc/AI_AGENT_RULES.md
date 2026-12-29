# YARM AI Agent Rules: Capability, Spawn, and Zero-Copy Constraints

**Scope:** Rules for AI agents (Claude, Codex, or similar) working on YARM kernel,
IPC, server, or build-script code. These rules encode invariants proven through
Phase 2A → 2B → 3A → 3B. Violating them risks silent correctness regressions that
are hard to diagnose from logs alone.

---

## 1. Capability Rules

### 1.1 Never encode local cap IDs in payload bytes as authority

Cap IDs (slot numbers) are local to a specific cnode/task cspace. Embedding a cap
ID in an IPC message payload and treating it as transferable authority is wrong:
the receiving task's cspace is independent, and the same integer may refer to a
different object (or no object) there.

**Correct:** use the kernel's IPC cap-transfer path (see §1.3).

### 1.2 Cap IDs are cspace-local

A cap ID returned by `create_*`, `grant_*`, or `materialize_*` is valid only within
the cnode of the task that received it. Never assume a cap ID received in a payload
refers to a cap in your own cspace without an explicit materialization step.

### 1.3 Authority transfer must use the real IPC transferred-cap path

The only sanctioned way to transfer a capability between tasks is:

1. Sender: set `FLAG_CAP_TRANSFER_PLAIN` in the IPC flags word and place the local
   cap ID in the designated transfer field of the message.
2. Kernel: stashes the cap on the pending IPC and installs a **copy** in the receiver's
   cspace. The sender keeps its own copy (a transfer delegates; it does not move — verified
   live in VFS-CORRECT1B), and no system call deletes a capability, so a receiver that refuses
   what it was sent cannot give it back: it must account for it (VFS's retained record).
3. Receiver: the cap is materialized into the receiver's cspace under a **receiver-local** ID;
   available via `received.transferred_cap`. That ID differs from the sender's.

Do not encode cap IDs in `payload[0..4]` or similar and expect them to work: a number in a
payload names a slot in the SENDER's cspace and means nothing (or something else) to the
receiver.

Capability IDs are `u64` (`generation << 16 | index`). Never narrow one to `u32`: a slot reused
more than 65,535 times has an ID above `u32::MAX`, and the truncated value names a different
generation, which the kernel refuses as `InvalidCapability`.

A server that keys state on its client must not key it on the sender TID (reused after the thread
exits, and different for each thread of one process): it asks the kernel for the process behind
the request's reply capability (NR 21 `IpcCallerSession`, VFS-CORRECT1C;
`doc/PROCESS_AND_SPAWN.md` §7). And a server must never hand a client a number that is another
server's (VFS translates client fds to backend handles and back, `doc/VFS.md` §3.3).

### 1.4 Use FLAG_CAP_TRANSFER_PLAIN for reply-with-cap

`FLAG_CAP_TRANSFER_PLAIN = 1 << 2`

Use this flag when replying with a transferred cap via `ipc_reply`. It does **not**
strip an opcode prefix from the payload.

**Do not use** the older `FLAG_CAP_TRANSFER` (without `_PLAIN`) for plain replies:
it triggers opcode-prefix stripping, which corrupts the payload when the reply body
does not start with an opcode word.

### 1.5 Reply caps are one-shot and non-delegatable

A reply capability created by `ipc_call` is consumed exactly once by `ipc_reply`.
It cannot be delegated to another task, stored in a cnode for later use, or used to
send additional messages. Attempting a second reply on the same cap returns
`StaleCapability`.

### 1.6 Reply cap cleanup uses fast revoke

When a reply cap is no longer needed (timeout, cancellation), use the fast-revoke
path (`IPC_FAST_REVOKE`). Do not traverse the general revocation/delegation graph
for reply cap cleanup — it is disproportionately expensive and is not designed for
single-shot reply caps.

### 1.7 Capability errors are fatal unless explicitly specified otherwise

The following errors on a cap operation indicate a programming bug or a corrupt
system state and must **not** be silently ignored or retried:

- `MissingRight` — caller lacks the required right for this operation
- `WrongObject` — cap refers to the wrong kernel object type
- `StaleCapability` — cap has been consumed or revoked
- `MaterializeFailed` — cap could not be installed into the receiver cspace

The only permitted recovery is explicit fallback logic documented in the relevant
milestone (e.g., Phase 3A falls back to Phase 2B on `Unsupported` from
`VFS_OP_FILE_GRANT_RO`). All other capability errors must propagate as hard failures.

---

## 2. Startup / Slot Rules

### 2.1 Do not casually change startup cap slots

The startup cap layout for each service is fixed and documented in
`doc/PROCESS_AND_SPAWN.md`. Changing a slot number requires updating every
consumer of that slot and verifying the change in both AArch64 and x86_64 smoke.

### 2.2 image_id 7/8/9 late services use zeroed extra caps

`sbin/driver_manager` (image_id 7), `sbin/blkcache_srv` (image_id 8), and
`sbin/virtio_blk_srv` (image_id 9) are spawned with zeroed extra caps in the
current Phase 3B implementation. Do not reintroduce a `vfs_recv_cap` in slot 13
or any other slot unless a real consumer is implemented and the slot layout is
re-validated end-to-end.

### 2.3 startup_args[0] must be the final task TID before first entry

The first word of the startup args array passed to a newly spawned task must be
its own task ID (TID). This is set by the kernel before the task's first instruction
executes. Do not overwrite `startup_args[0]` from userspace after spawn.

### 2.4 Startup slots live below stack_top; do not assert SP == stack_top

The startup args and cap slots are placed on the initial stack below the nominal
`stack_top` address. At first entry, SP points below `stack_top`, not at it. Do
not add an assertion `SP == stack_top` in entry stubs.

### 2.5 x86_64 first-entry stack must satisfy SysV ABI alignment

At the point of the first user instruction on x86_64, the stack pointer must be
16-byte aligned minus 8 bytes (as if a `call` instruction just pushed a return
address). Violating this causes SSE/AVX faults in functions that use aligned loads.

---

## 3. Fallback Rules

### 3.1 Phase 3A/3B fallback to Phase 2B is allowed only on Unsupported

PM may fall back from `VFS_OP_FILE_GRANT_RO` (Phase 3A/3B path) to
`VFS_OP_READ_BULK` (Phase 2B path) **only** if the VFS reply carries opcode
`Unsupported` (meaning the running kernel or VFS does not implement the operation).

This allows a Phase 3A/3B PM binary to boot on an older kernel that lacks syscall
nr=28 or nr=29.

**VFS-CORRECT1A note.** NR 7 does not carry a reply opcode, so no VFS reply status lives there:
replies to forwarded VFS operations are payload completions (`doc/VFS.md` §3.1), and
"Unsupported" is the completion status `VFS_STATUS_ERR_UNSUPPORTED`. Since Stage 197A there is no
byte-copy fallback at all; PM treats every grant failure as fatal for that image.

### 3.2 Hard errors on the grant-RO path are fatal — do not silently fall back

The following responses from `VFS_OP_FILE_GRANT_RO` must **never** trigger a silent
fallback to Phase 2B. They indicate a real system error:

- `NotFound` — the file does not exist in the CPIO archive
- `PermissionDenied` / `MissingRight` — access control violation
- `PageFault` — memory error during cap materialization
- `OOM` / `CapabilityFull` — resource exhaustion
- `WrongObject` — MemoryObject kind mismatch
- `StaleCapability` — cap was already consumed
- `MaterializeFailed` — cap could not be installed in PM's cspace

Silently falling back to bulk-read in these cases hides real bugs and defeats the
Phase 3B acceptance criteria.

### 3.3 Do not silently fall back to 112-byte inline READ

The Phase 2A inline-read path (112-byte `OPCODE_INLINE` IPC payload) is an
emergency fallback for kernels that do not support `READ_BULK`. It must not be
triggered in the Phase 3B freeze. If `PM_VFS_READ_BULK_PHASE2A_BEGIN` appears in
a smoke log, it is a regression.

### 3.4 Syscall 27 is deprecated after Phase 3B — do not remove yet

Syscall nr=27 `InitramfsReadChunk` (both the self-ASID and cross-ASID paths) is
still present in the kernel for Phase 2B fallback compatibility. It must not be
removed until the long-run gate passes (see `doc/PROJECT_HISTORY.md`).

---

## 4. Zero-Copy Rules

### 4.1 Required alignment condition

Zero-copy mapping from an `InitramfsFileSlice` MemoryObject is only valid when:

```
(initrd_phys_base + file_initrd_offset + elf_page_offset_within_file) % PAGE_SIZE == 0
```

where `PAGE_SIZE = 4096`. This requires both:
- The CPIO archive places the ELF file's data at a 4096-byte boundary
  (`file_initrd_offset % PAGE_SIZE == 0`), and
- The ELF's PT_LOAD segments have `p_offset ≡ p_vaddr (mod PAGE_SIZE)` so that
  each page within the segment also lands on a page boundary in the archive.

### 4.2 Only full non-writable pages may be mapped zero-copy

Pages in a PT_LOAD segment with the W (writable) flag must always be copied to a
fresh anonymous physical frame, never mapped from the initramfs backing.

### 4.3 Writable, BSS, and partial pages must copy

| Page type | Action |
|-----------|--------|
| W segment page | Alloc fresh frame + copy file data |
| BSS page (`va >= p_vaddr + p_filesz`) | Alloc fresh zeroed frame |
| Partial head page (`va < p_vaddr`) | Alloc fresh frame + copy |
| Partial tail page (`va + PAGE > p_vaddr + p_filesz`) | Alloc fresh frame + copy |

### 4.4 W+X segments are rejected

Any PT_LOAD segment with both W and X flags set must be rejected before any page
mapping is attempted. The ZC loader must emit `ZC_PAGE reason=wx_rejected` and
return a hard error, not silently skip the segment.

### 4.5 Use the aligned CPIO packer for boot-service payloads

The standard `cpio` tool aligns file data to 4 bytes only. Every QEMU CPIO
archive containing ELF payloads must use `scripts/pack-initramfs-aligned.py` (or
`common_create_initramfs_aligned`). The rule applies to `/init`, every `/sbin/*`
ELF, and any ELF added later, not only services currently loaded zero-copy.

Verify one `ALIGN_PROOF ... alignment_mod=0 aligned=true` line per ELF. Missing
Python, a missing packer, or any unaligned ELF is a hard packing error.

### 4.6 Do not give child tasks MemoryObject caps

MemoryObject caps created via nr=28 must not be transferred to spawned child tasks.
Only PM (TID=3) may hold and consume MemoryObject caps for spawn. After syscall nr=29
returns, the MemoryObject cap in PM's cspace should be revoked (the kernel does this
automatically upon successful spawn).

---

## 5. Architecture Rules

### 5.1 x86_64 smoke defaults to -smp 1 (Stage 183 admits an explicit override)

`scripts/qemu-x86_64-core-smoke.sh` **defaults** to `-smp 1` via
`QEMU_SMP=${QEMU_SMP:-1}`. Through Stage 182 this was a hard `QEMU_SMP=1` pin. **Stage 183
(SMP-LIVE)** lifts the pin: the smoke now honors a caller-provided `QEMU_SMP` so the
`smp2-*/smp4-*` SMP-LIVE profiles can drive `-smp >1`, while `-smp 1` stays the default.
This selects only the QEMU CPU topology — it is NOT a production fallback knob, and the
graduated seams remain the only x86_64 production path. Do not add a runtime knob that
selects the old global-lock fallback.

**Stage 183/184 accepted status — DO NOT OVERCLAIM.** x86_64 SMP is accepted with APs
**online but WAKE-ONLY**: they idle in a scheduler-owned interruptible loop, take real
remote wakes, and acknowledge real TLB shootdowns, but they **run no dispatcher and
execute NO user tasks** (`dispatching_cpu_count` stays 1; task placement on APs is
denied). Stage 183 does NOT prove multi-dispatcher user scheduling. Stage 184
(CROSS-ARCH-LIVE) attests the accepted graduated D2/D6/D3 correctness + syscall parity
per arch under the single-dispatcher topology, with `mode=out_of_lock` on x86_64 and
`mode=in_lock_single_dispatcher` on AArch64/RISC-V (the in-lock path is the graduated
one, NOT the removed fallback). Stage 184 explicitly does NOT: retire the global lock
(Stage 185), enable multi-dispatcher scheduling, let APs run user tasks, or fake remote
TLB ACK on arches without real remote translation holders. When editing SMP/cross-arch
code or docs, preserve these caveats; do not describe APs as running user tasks or claim
multi-dispatcher scheduling.

**Stage 185 (GLOBAL-LOCK-RETIRE) status — DO NOT OVERCLAIM.** The global
`SpinLock<KernelState>` (`SharedKernel::with` / `with_cpu`) is **still the
authoritative live-runtime serialization** for the accepted single-dispatcher
model — it was **not** retired from live runtime in Stage 185 (which is *not a
rewrite stage*). The lock-free split path is a whitelist-only scaffold; every
other live syscall/IPC/scheduler/capability/VM/fault path runs inside the global
lock by design. Do not describe the global lock as "retired" or live paths as
"lock-free". The sole boot-only raw `&mut KernelState` escape,
`SharedKernel::borrow_kernel_for_boot`, is `pub(crate) unsafe`, used only during
bootstrap ELF load on the boot CPU from `arch/{x86_64,aarch64}/boot.rs`, and must
never appear on a live-runtime dispatch path (guarded by
`stage185_boot_only_global_borrow_confined`). See `doc/KERNEL_LOCKING.md §0` for
the classified inventory and the deferred per-subsystem retirement plan.

**BROAD-LOCK-RETIREMENT1 status — supersedes the Stage 185 paragraph above.** The global
`SpinLock<KernelState>`, the production `SharedKernel::with` / `with_cpu` and
`borrow_kernel_for_boot` are **deleted**. Do not reintroduce a whole-state lock, wrapper,
closure or accessor under any name: production code reaches kernel state only through a domain
owner (`*_split_mut` / `*_split_read` and the `KernelState::*_from_raw` projectors, each field
under its recorded authority), and the only production whole-state `&mut` is the boot exclusive
phase (`BootExclusive`), which ends by publication before the first user entry. The hosted suite's
`with` / `with_cpu` / `lock` exist under exactly `#[cfg(test)]` and must stay there.
`tests/broad_lock_census_guard.rs` enforces all of this. Deleting the lock did NOT complete any of
204B–205 and did not touch VM-INVALIDATION1; do not describe either as done.

**Stage 186A (SPLIT-MUT-INFRA) status — infrastructure only, DO NOT OVERCLAIM.**
The per-domain split-mut seam set (`with_*_split_mut`, exposing only
`&mut <Subsystem>` never `&mut KernelState`) is now complete for ranks 1–6 — Stage
186A added the missing rank-4 `with_capability_state_split_mut` seam. These seams
are `M2_SEAM_HELPER_ONLY`: **no live syscall/IPC/cap/VM path was migrated onto
them** (only the pre-existing VmBrk-shrink and D6-dispatch callers use any seam).
Do **not** describe Stage 186A as retiring the global lock, converting `ipc_reply`,
or making any IPC/cap path "lock-free" — it did none of those. When adding a seam
or a future migration, keep the rank order (`doc/CAPABILITY_MODEL.md §3`): a seam
of rank N must not be entered while holding a lock of rank ≥ N, and cap
materialization (rank 4) must never run under `ipc_state_lock` (rank 3). See
`doc/KERNEL_LOCKING.md §0.1` for the seam table.

**Stage 186E-prereq (VM-USER-COPY-SEAM) status — infrastructure only, DO NOT
OVERCLAIM.** `SharedKernel` now has seam-based user-memory copy helpers
(`copy_to_user_split` / `copy_from_user_split` / `validate_user_access_for_asid_split`,
in `boot/user_memory_state.rs`) built on the VM (rank 5) + memory (rank 6) seams.
They never form a broad `&mut KernelState` and never take the IPC/cap/task/scheduler
locks, and — like the legacy copy path — perform **no COW fault-in** (non-writable ⇒
`UserMemoryFault`). They are `M2_SEAM_HELPER_ONLY`: **not wired into `ipc_reply` or any
live path.** Do not describe Stage 186E-prereq as converting `ipc_reply` or retiring
the global lock — it did neither. `ipc_reply` conversion still additionally needs a
seam form of the cap-transfer engine (`materialize_received_message_cap_routed`), which
does not yet exist. See `doc/KERNEL_LOCKING.md §0.2`.

**Stage 186D-prereq (CAP-TRANSFER-ENGINE-SEAM) status — audited, HARD-STOPPED, DO NOT
OVERCLAIM.** The cap-transfer materialization engine has **no** seam form and this stage
did **not** build one. On audit the materialize path is not cap-only: it spans task
(rank 2), IPC (rank 3), capability (rank 4), and memory (rank 6). `task_cnode` fuses
task+capability; `capability_object_live` reads IPC generations; `mint_capability_in_cnode`
bumps the memory `cap_refcount` (rank 6) in the same critical section as the cnode-slot
install (rank 4) — splitting opens a reclaim race; and the reply arm sets the waiter cap
under IPC (rank 3) after the rank-4 mint. The rank-4 `with_capability_state_split_mut`
seam cannot carry any of this. Do **not** describe 186D-prereq as building a cap-transfer
seam, converting `ipc_reply`, or retiring the lock — it did none of those. Disposition
`CAP_TRANSFER_SEAM_DEFERRED`; no `CAP_TRANSFER_SEAM_*` success marker may be emitted on the
legacy path. Pinned by `stage186d_cap_transfer_engine_seam_entanglement`. See
`doc/KERNEL_UNLOCKING.md` (Stage 186D-prereq) and `doc/KERNEL_LOCKING.md §0.3`.

**Stage 186D-proper (CAPABILITY-MEMORY-MINT-ATOMICITY) status — infrastructure only, DO NOT
OVERCLAIM.** `SharedKernel` now has `mint_capability_with_memory_ref_split` (in
`boot/cap_memory_mint_split.rs`) — an atomic cap↔memory mint that keeps a memory-object's
`cap_refcount` (rank 6) and a published cnode slot (rank 4) consistent via **Model A
(pre-bump then install, rollback on publish failure)**. It never forms a broad
`&mut KernelState`, never takes `ipc_state_lock` (no cap materialization under IPC, no
cap→IPC rank inversion), holds only one subsystem lock at a time (disjoint critical sections,
deadlock-free), takes an object+rights `Capability` (never echoes a sender-local CapId), and
returns `StaleCapability`/`CapabilityFull`/`TaskMissing` as real errors. It is
`M2_SEAM_HELPER_ONLY`: **not wired into `ipc_reply`, `ipc_send`/`recv`/`call`, or the
cap-transfer materialization path.** Do **not** describe it as converting `ipc_reply`,
building the cap-transfer seam, or retiring the lock — it did none of those, and it did
**not** solve the reply-cap IPC rank-inversion blocker (still deferred). It is the
atomic-mint building block a future cap-transfer seam sits on. Pinned by
`stage186d_proper_cap_memory_mint_atomicity`. See `doc/KERNEL_UNLOCKING.md` (Stage
186D-proper) and `doc/KERNEL_LOCKING.md §0.4`.

**Stage 186D2 (CAP-TRANSFER-MATERIALIZATION-SEAM-FIRST-SLICE) status — infrastructure only,
DO NOT OVERCLAIM.** `SharedKernel` now has the first seam-based cap-transfer materializer
(`materialize_received_cap_snapshot_split` / `materialize_received_message_cap_routed_split`,
in `boot/cap_transfer_materialize_split.rs`) built on the 186D-proper atomic mint. It takes a
plain IPC-lock-free `TransferCapSnapshot { receiver_cnode, object, rights }` (captured after
the envelope was consumed under `ipc_state_lock`) and mints an ordinary object cap into the
receiver cnode — no `ipc_state_lock`, no broad `&mut KernelState`, no cap→IPC rank inversion,
no sender-local CapId echoed as authority. Reply objects are explicitly deferred
(`DeferredReplyCap` / `reply_cap_ipc_rank_inversion`), never faked. It is
`M2_SEAM_HELPER_ONLY`: **not wired** into `materialize_received_message_cap_routed`,
`ipc_reply`, `ipc_send`/`recv`/`call`, or any live delivery path. Do **not** describe it as
converting a live path, retiring the lock, or as a drop-in for `grant_task_to_task_with_rights`
— it is **not yet a live-equivalent** (it does not yet record the source→dest delegation link
for revocation propagation; that rank-4 follow-on must land first), and it did **not** solve
the reply-cap IPC rank inversion. Pinned by
`stage186d2_cap_transfer_materialize_seam_first_slice`. See `doc/KERNEL_UNLOCKING.md` (Stage
186D2) and `doc/KERNEL_LOCKING.md §0.5`.

**Stage 186D3 (CAP-TRANSFER-DELEGATION-LINK-SEAM) status — infrastructure only, DO NOT
OVERCLAIM.** `SharedKernel` now records the sender→receiver delegation link via the rank-4
capability seam (`record_cap_delegation_link_split`) and materializes an ordinary transferred
cap seam **live-equivalently** (`materialize_received_cap_snapshot_with_delegation_split`:
atomic mint + delegation link, with `rollback_minted_cap_split` undoing the mint — clear slot
then drop refcount + reclaim — if the link record fails). No `ipc_state_lock`, no broad
`&mut KernelState`, no cap→IPC rank inversion; the delegation carries `source_cap` as a
recorded edge only, never as receiver authority. Reply objects stay `DeferredReplyCap`
(`reply_cap_ipc_rank_inversion`), never delegated. It is `M2_SEAM_HELPER_ONLY`: **not wired**
into `materialize_received_message_cap_routed`, `ipc_reply`, `ipc_send`/`recv`/`call`, or any
live delivery path. Do **not** describe it as converting a live path, retiring the lock, or
live-wiring cap transfer — live wiring (auditing every recv/delivery call site) is a separate
future stage, and it did **not** solve the reply-cap IPC rank inversion. Pinned by
`stage186d3_cap_transfer_delegation_link_seam`. See `doc/KERNEL_UNLOCKING.md` (Stage 186D3) and
`doc/KERNEL_LOCKING.md §0.6`.

**Stage 186D4 (ORDINARY-CAP-TRANSFER-LIVE-WIRING) status — HARD-STOPPED, DO NOT OVERCLAIM.**
Live-wiring the ordinary cap-transfer seam was audited and stopped: no runtime path was
converted. The two live materialization sites (`complete_blocked_recv_for_waiter`,
`try_split_recv_queued_plain_with_snapshot_locked`) run inside a `with`/`with_cpu` closure that
holds the global `SpinLock<KernelState>` and hands the body a `&mut KernelState`; the
`SharedKernel` seam derives `&mut Subsystem` from `self.state.data_ptr()`, so calling it there
would alias the live global-lock `&mut KernelState` — undefined behavior. Releasing the global
lock before materialize is broad IPC decomposition (Stage 187 multi-dispatcher), forbidden in
this stage. Do **not** describe the ordinary transfer seam as live-wired, and do **not** emit
any `CAP_TRANSFER_LIVE_SEAM_*` marker (that would dishonestly mark the legacy global-lock path).
A `&mut KernelState` re-implementation would just be the existing `grant_task_to_task_with_rights`
(mint+link+rollback) relabeled — not real seam wiring. The seam stays `M2_SEAM_HELPER_ONLY`.
Reply-cap materialization, `ipc_reply` conversion, and full global-lock retirement remain
deferred. Pinned by `stage186d4_ordinary_cap_transfer_live_wiring_hard_stop`. See
`doc/KERNEL_UNLOCKING.md` (Stage 186D4) and `doc/KERNEL_LOCKING.md §0.7`.

**VM-COPYOUT2 (current): NR 2 / NR 5 into the caller's own memory.** The split described in the two
Stage 187 paragraphs below is history for a receiver with user memory. Such a receive goes through
`receive_into_user_memory_split` (`src/kernel/boot/recv_commit.rs`): take, capability and output in one
hold of ranks 3–6, the sender woken after it (`phase=after_commit`). Do not bring back a take whose
output is still to be written: a fork can share the pages in between, and the message is lost.
`PendingUserCopy`, `PendingOrdinaryCapUserCopy` and their completions compile only for the hosted tests
written against them.

**Stage 187A (IPC-RECV-DELIVERY-BOUNDARY-SPLIT) status — LIVE boundary split, DO NOT
OVERCLAIM.** The queued-split recv delivery path now performs its user-space writeback
AFTER the `with_cpu` broad `&mut KernelState` is dropped, through the Stage 186E
`copy_to_user_split` seam (`M2_SEAM_LIVE_187A_RECV_BOUNDARY`). Phase A (under the lock,
byte-identical): dequeue + legacy cap materialization + sender wake (§56 order preserved —
wake still before writeback) + by-value `RecvBoundaryUserCopySnapshot`; Phase B: seam copy;
Phase C: frame commit + §58 rollback/fault via brief re-entries. Scope honesty: this stage
does not enable multi-dispatcher/AP user scheduling, does not fully retire the global lock,
does not solve reply-cap materialization (legacy router in Phase A, never seam-routed), does
not convert `ipc_send`/`ipc_call`/`ipc_reply` or blocked-waiter delivery
(`complete_blocked_recv_for_waiter` — still `defer_needs_broad_ipc_decomposition`), and does
not wire the 186D2/186D3 cap-transfer seam (that follow-on now depends only on this
boundary). Do not call any `data_ptr()`-derived seam inside the Phase A closure or the Phase
C re-entry closures — pinned by `stage187a_ipc_recv_delivery_boundary_split`. Relocated
markers: `YARM_RECV_CORE_LIVE kind=user_plain{,_v2}`, `IPC_RECV_V2_META_QUEUED_SPLIT_OK`,
and the queued-split `IPC_RECV_V2_ROLLBACK_OK` sites moved WITH the writeback to runtime.rs
Phase C (same live path; `stage159bcd_target_markers_are_kernel_emitted` re-homed to require
a literal kernel emission in either file). See `doc/KERNEL_UNLOCKING.md` (Stage 187A) and
`doc/KERNEL_LOCKING.md §0.8`.

**Stage 187B (ORDINARY-CAP-TRANSFER-SEAM-LIVE-ON-RECV-BOUNDARY) status — LIVE, DO NOT
OVERCLAIM.** Ordinary (non-reply, non-shared-region) transferred caps received by a user task
on the 187A queued-split boundary are now materialized through the 186D2/186D3 cap-transfer
seam — the first live use of that seam (`M2_SEAM_LIVE_187B_CAP_TRANSFER`). Phase A
(`phase_a_snapshot_ordinary_transfer`, under `with_cpu`) consumes the transfer envelope once
and snapshots object/rights/cnode + delegation identity by value (no mint, no seam;
`source_cap` is the delegation edge only, never receiver authority). Phase B/C
(`SharedKernel::complete_recv_boundary_ordinary_cap`, after the borrow drops): seam mint
(atomic cap↔memory mint + delegation link) → commit receiver-local CapId → deferred sender
wake → 186E user copy → §58 rollback via `rollback_materialized_recv_cap`. Order preserved:
materialize → wake → writeback. Scope honesty: does **not** enable multi-dispatcher/AP user
scheduling, does **not** fully retire the global lock, **reply-cap materialization remains
deferred** (rank inversion — reply caps stay on the legacy in-lock router), and it does not
convert `ipc_reply`/`ipc_send`/`ipc_call`/blocked-waiter delivery (shared-region and
kernel-register cap transfers also stay legacy). The seam must be called ONLY in `runtime.rs`
post-boundary, never in `syscall.rs` Phase A (186D4 aliasing). Markers
`CAP_TRANSFER_BOUNDARY_SEAM_*` fire only on the converted ordinary path. Pinned by
`stage187b_ordinary_cap_transfer_seam_live_on_recv_boundary`. See `doc/KERNEL_UNLOCKING.md`
(Stage 187B) and `doc/KERNEL_LOCKING.md §0.9`.

**Stage 187C (IPC-REPLY-RETRY-AFTER-BOUNDARY-SEAMS) status — HARD-STOPPED, DO NOT OVERCLAIM.**
Retrying the `ipc_reply` conversion was audited and stopped: no runtime path was converted.
`ipc_reply`'s only seam-eligible work (reply payload copy + any cap materialization to the
caller) lives inside `complete_blocked_recv_for_waiter` — the shared blocked-waiter delivery
path (6 production call sites: reply/send/fault) that runs the copy + materialize under the
broad `&mut KernelState`. 187A/187B split the **queued** recv path, not this blocked-waiter
path. Converting `ipc_reply` needs (a) boundary-splitting the shared blocked-waiter delivery
(broad decomposition — out of scope) and (b) for reply-with-cap, the unsolved
`reply_cap_ipc_rank_inversion`. Do **not** describe `ipc_reply` as boundary-split or emit any
`IPC_REPLY_BOUNDARY_*` marker; do not fork `complete_blocked_recv_for_waiter` for reply only
(half-converted path). The reply-cap consume/revoke/enqueue/wake call no seam and need no
boundary. Recommended next step: Stage 187D (split the shared blocked-waiter delivery) then a
focused reply-cap rank-inversion stage. Broader IPC conversion, multi-dispatcher, and full
global-lock retirement remain deferred. Pinned by `stage187c_ipc_reply_retry_hard_stop`. See
`doc/KERNEL_UNLOCKING.md` (Stage 187C) and `doc/KERNEL_LOCKING.md §0.10`.

**Stage 187D (BLOCKED-WAITER-DELIVERY-BOUNDARY-SPLIT) status — HARD-STOPPED, DO NOT OVERCLAIM.**
Splitting `complete_blocked_recv_for_waiter` was audited and stopped: no runtime path was
converted. The helper's seam-eligible shape matches the 187A queued path, but all 6 production
call sites are `&mut KernelState` syscall handlers (`handle_ipc_send`, `handle_ipc_call`,
`ipc_reply`, `ipc_send_with_optional_deadline`, `emit_fault_report_for_fault`) buried inside the
single main-dispatch `with_cpu` closure — none has `&SharedKernel`, and the broad borrow only
drops when the whole `dispatch()` closure returns. Unlike 187A's dedicated pre-dispatch recv
fast path, blocked-waiter delivery has **no SharedKernel-level owner** (`try_split_dispatch_into_frame`
routes only `IpcRecv`/`VmBrk`). Running Phase B/C on the seams needs a dispatch-return
"pending post-boundary work" channel through every handler, or per-caller pre-dispatch forks
(wholesale send/reply/call/fault duplication) — broad IPC/dispatch decomposition, out of scope;
plus the reply-with-cap `reply_cap_ipc_rank_inversion`. Do **not** split the helper into inert
Phase-A-only infra (no live Phase B/C caller — dead infra that masquerades as progress); do
**not** emit any `BLOCKED_WAITER_BOUNDARY_*` marker. Recommended next step: the Stage 188+
multi-dispatcher / dispatch-boundary restructuring (a typed dispatch-return delivery channel).
Reply-cap materialization, broader IPC conversion, multi-dispatcher, and full global-lock
retirement remain deferred. Pinned by `stage187d_blocked_waiter_delivery_hard_stop`. See
`doc/KERNEL_UNLOCKING.md` (Stage 187D) and `doc/KERNEL_LOCKING.md §0.11`.

**Stage 188A (DISPATCH-RETURN-DELIVERY-CHANNEL) status — infrastructure only, DO NOT
OVERCLAIM.** A typed by-value dispatch-return channel (`crate::kernel::dispatch_post_work::DispatchPostWork`:
`None` + `BlockedWaiterPlainDelivery`) lets a handler under the broad `with_cpu` /
`&mut KernelState` borrow stash post-boundary work into a per-CPU `DISPATCH_POST_WORK_STASH`
(mirroring the Stage 117 `PerCpuSwitchPlanStash`); `SharedKernel::drain_dispatch_post_work(cpu)`
executes it in `handle_trap_entry_shared` **after** the broad borrow drops, through the 186E
copy seam. The enum is by-value (no `&mut KernelState`, no borrows, no `CapId`). **No live
handler stashes work** — the channel is inert (one-shot `DISPATCH_RETURN_CHANNEL_READY
mode=helper_only`; zero behavior change); the `BlockedWaiterPlainDelivery` executor is
unit-tested but produced by nothing live. Do **not** describe 188A as converting any IPC path,
enabling AP user-task scheduling, retiring the global lock, or solving the reply-cap rank
inversion (`reply_cap_ipc_rank_inversion` still blocks reply-cap materialization). Do **not**
stash work from a production handler until a focused follow-on wires + proves a specific
blocked-waiter slice. `KernelState::clear_blocked_recv_return_regs` was extracted
byte-identically from `complete_blocked_recv_for_waiter` (shared by the legacy path and the
executor). Pinned by `stage188a_dispatch_return_delivery_channel`. See `doc/KERNEL_UNLOCKING.md`
(Stage 188A) and `doc/KERNEL_LOCKING.md §0.12`.

**Stage 188B (BLOCKED-WAITER-PLAIN-DELIVERY-LIVE) status — first live producer, PLAIN PATH
ONLY, DO NOT OVERCLAIM.** The 188A channel now has one live producer: `ipc_reply`'s
recv-v2-blocked branch, **plain messages only** (no transferred cap, no reply cap). It calls
`crate::kernel::syscall::produce_blocked_waiter_plain_delivery`, which (Phase A, under the broad
borrow) consumes the waiter's `blocked_recv_state`, encodes the recv-v2 meta with
`cap_id = NO_TRANSFER_CAP`, **pre-validates** both user buffers writable with no copy, and stashes
a by-value `BlockedWaiterPlainDelivery`; the executor does the 186E-seam copy + endpoint
slot-clear + single wake after the borrow drops (`DISPATCH_RETURN_CHANNEL_READY mode=live`,
`DISPATCH_POST_WORK_DONE kind=blocked_waiter_plain result=ok`). The producer only stashes with a
trap-entry drainer active (`GLOBAL_LOCK_DROP_TRAP_PATH_ACTIVE[cpu]`), so no orphaned stash; any
non-plain message or drainerless caller returns `Ok(false)` → unchanged legacy path; a
non-writable buffer faults **synchronously** (`UserMemoryFault`, no stash), matching legacy.
**cap-transfer blocked-waiter delivery remains deferred** — do **not** extend this producer to
cap-transfer / reply-cap / fault delivery, and do **not** describe 188B as converting broader IPC,
enabling AP user-task scheduling, retiring the global lock, or solving
`reply_cap_ipc_rank_inversion` (reply-cap materialization still blocked). It converts **only** the
plain, no-cap reply. Pinned by `stage188b_blocked_waiter_plain_delivery_live`. See
`doc/KERNEL_UNLOCKING.md` (Stage 188B) and `doc/KERNEL_LOCKING.md §0.13`.

**Stage 188C (BLOCKED-WAITER-ORDINARY-CAP-DELIVERY-LIVE) status — second live producer, ORDINARY
CAP ONLY, DO NOT OVERCLAIM.** The `ipc_reply` recv-v2-blocked branch now has a second producer,
`produce_blocked_waiter_ordinary_cap_delivery`, for a single ORDINARY (non-reply,
non-shared-region) transferred cap. Phase A (under the broad borrow) consumes the transfer
envelope **once** and snapshots object + rights + receiver cnode + delegation parent edge by
value (no mint, no seam, no copy); the executor materializes the receiver-local cap through the
186D2/186D3 seam (`materialize_received_message_cap_routed_with_delegation_split`), encodes the
recv-v2 meta with that FRESH CapId, copies via the 186E seam, and rolls the mint back on a
user-copy fault (`DISPATCH_POST_WORK_DONE kind=blocked_waiter_ordinary_cap result=ok`;
`DISPATCH_POST_WORK_FAIL …` is an HONEST error marker, absent from a healthy boot log). The
receiver-local CapId is minted fresh — the source CapId is a delegation-link parent edge only,
**never receiver authority**. Do **not** extend this producer to reply caps (they route to
`DeferredReplyCap`; `reply_cap_ipc_rank_inversion` still blocks reply-cap materialization),
shared-region transfers, fault delivery, or broader `ipc_send`/`ipc_call` conversion; do **not**
describe 188C as enabling AP user-task scheduling, retiring the global lock, or solving the
reply-cap rank inversion. It converts **only** the ordinary single cap transfer on the
`ipc_reply` blocked-waiter path. Pinned by
`stage188c_blocked_waiter_ordinary_cap_delivery_live`. See `doc/KERNEL_UNLOCKING.md` (Stage 188C)
and `doc/KERNEL_LOCKING.md §0.14`.

**Stage 188D (REPLY-CAP-RANK-INVERSION-SEAM) status — rank inversion SOLVED at the seam;
ipc_reply slice DORMANT, DO NOT OVERCLAIM.** The `reply_cap_ipc_rank_inversion` blocker is retired
for the dispatch-return channel by **phase separation** (three disjoint critical sections, no
nested acquisition): Phase A (broad borrow) takes the reply-cap transfer envelope once and
snapshots the reply object's `(reply_index, reply_generation)` + receiver cnode by value (no
sender-local CapId as authority); Phase B mints the receiver-local reply cap via the rank-4
`mint_capability_with_memory_ref_split` seam (no IPC lock); Phase C records the CapId via the
rank-3 `SharedKernel::try_record_reply_waiter_cap_split` (`with_ipc_split_mut`), rolling the mint
back on a stale record (`rollback_minted_cap_split`) and additionally clearing the record on a
post-record copy fault (`clear_reply_waiter_cap_split`). The rank-4 mint releases its lock before
the rank-3 record acquires `ipc_state_lock` — **never hold the capability lock while taking the IPC
lock; never mint under `ipc_state_lock`; never record IPC metadata under a broad
`&mut KernelState`.** Do **not** claim a live boot conversion: the only reply-cap→blocked-waiter
path in a real boot is `ipc_call` (out of scope — the broader `ipc_send`/`ipc_call` conversion is
untouched), so the producer is wired into `ipc_reply` and the seam is proven end-to-end by unit
tests; `REPLY_CAP_RANK_SEAM_DONE` does not appear in a standard smoke, and that is correct. Do
**not** describe 188D as enabling AP user-task scheduling or retiring the global lock. Live wiring
into `ipc_call` is the explicit deferred next step. Pinned by
`stage188d_reply_cap_rank_inversion_seam`. See `doc/KERNEL_UNLOCKING.md` (Stage 188D) and
`doc/KERNEL_LOCKING.md §0.15`.

**Stage 188E (IPC-CALL-REPLY-CAP-BLOCKED-WAITER-LIVE) status — 188D seam LIVE on ipc_call.** The
188D reply-cap seam is now wired live: `handle_ipc_call`, on delivery to a blocked recv-v2 receiver,
calls `produce_blocked_waiter_reply_cap_delivery` before the legacy `complete_blocked_recv_for_waiter`
(recv-v2 blocked branch only, drainer-gated). The caller's frame is set to Ok inline; the receiver
mint (rank 4) + record (rank 3, disjoint) + 186E copy + wake run in the dispatch-return executor
after the broad borrow drops, so `REPLY_CAP_RANK_SEAM_DONE result=ok` and
`DISPATCH_POST_WORK_DONE kind=blocked_waiter_reply_cap result=ok` are now live in a real boot. The
envelope is consumed once and the mint is rolled back on stale record / copy fault. Do **not**
extend this to shared-region / fault / unrelated `ipc_send`/`ipc_reply`, and do **not** claim it
enables AP user-task scheduling or retires the global lock. Pinned by
`stage188e_ipc_call_reply_cap_blocked_waiter_live`. See `doc/KERNEL_UNLOCKING.md` (Stage 188E) and
`doc/KERNEL_LOCKING.md §0.16`.

**Stage 188F (IPC-REPLY-BOUNDARY-LIVE-RETRY) status — ipc_reply boundary split, supersedes 187C.**
The 187C hard stop is retired: `ipc_reply`'s blocked recv-v2 delivery is dispatched through a single
boundary helper `try_ipc_reply_boundary_split` that tries the 188B/188C/188D producers (plain →
ordinary-cap → reply-cap) and emits the `IPC_REPLY_BOUNDARY_*` markers
(`IPC_REPLY_BOUNDARY_SPLIT_DONE result=ok` on a stash; `_SPLIT_DEFERRED` for shared-region /
no-drainer; `_SPLIT_FAIL` only on error). Do **not** reintroduce the retired
`stage187c_no_reply_boundary_marker_in_src` guard — the IPC_REPLY_BOUNDARY_* markers are now
legitimate and live in `ipc_state.rs` only. The helper **does not duplicate** any producer, calls no
seam in Phase A, and the seam mint + 186E copy + wake still run only in the trap-entry drain. Do
**not** extend this to shared-region / fault / `ipc_send`/`ipc_call`, and do **not** claim it enables
AP user-task scheduling or retires the global lock. Pinned by `stage188f_ipc_reply_boundary_live`.
See `doc/KERNEL_UNLOCKING.md` (Stage 188F) and `doc/KERNEL_LOCKING.md §0.17`.

### 5.2 x86_64 SMP TODO

Before enabling x86_64 SMP smoke: split the AP trampoline assembly stub from the
Rust SMP initialization logic in `src/arch/x86_64/smp.rs`. The current file mixes
low-level 16-bit/32-bit trampoline code with Rust AP bringup. A clean split is
required before SMP can be tested in CI.

### 5.3 AArch64 user ELFs must keep 4 KiB LOAD alignment

`targets/aarch64-yarm-user-none.json` must retain:
```json
"-zmax-page-size=0x1000",
"-zcommon-page-size=0x1000"
```
Removing these flags restores 64 KiB PT_LOAD alignment and breaks zero-copy loading
for all AArch64 late services.

### 5.4 Kernel page size remains 4 KiB

The kernel uses `PAGE_SIZE = 4096` on all supported architectures. Do not change
this constant. It affects the ZC feasibility check, the CPIO packer alignment target,
and the ELF LOAD alignment requirement simultaneously.

---

## 6. What Not to Do (Hard Constraints)

The following changes require an explicit Phase N+1 plan and are never acceptable
as incidental modifications:

| Prohibited action | Reason |
|-------------------|--------|
| Change syscall ABI (nr, arg layout, return layout) | Breaks all existing server binaries |
| Change SpawnV5 ABI | Breaks init_server and all spawn paths |
| Remove syscall 27 prematurely | Breaks Phase 2B fallback |
| Remove Phase 2B fallback from PM | Breaks old-kernel compatibility |
| Enable `VFS_READ_SHARED_REPLY_ENABLED` | Not validated; may cause IPC state corruption |
| Increase heap sizes | Violates memory budget; may cause OOM on constrained targets |
| Change kernel page size | Cascading breakage across ZC, CPIO, and ELF alignment |
| Change x86_64 SMP in smoke | x86_64 SMP not validated |
| Change service startup cap layout | Breaks slot assumptions in all service entry stubs |
| Map writable file-backed pages | Security invariant: initramfs data is read-only |
| Give child tasks MemoryObject caps | Violates isolation; child must not see initrd phys addrs |
| Use FLAG_CAP_TRANSFER for plain replies | Causes opcode-prefix stripping on reply body |
| Silently fall back on hard cap errors | Hides real bugs; violates Phase 3B acceptance criteria |

---

## 7. Log Marker Reference (Phase 3B Baseline)

The following kernel/server log markers are part of the Phase 3B acceptance
contract. Smoke scripts check these; do not rename or remove them without updating
both the smoke scripts and this document.

| Marker | Source | Meaning |
|--------|--------|---------|
| `PM_VFS_GRANT_RO_BEGIN image_id=N` | PM | Before `VFS_OP_FILE_GRANT_RO` send |
| `VFS_FILE_GRANT_RO_FORWARD` | VFS | VFS routes to backend |
| `INITRAMFS_FILE_GRANT_RO_REPLY` | initramfs_srv | After nr=28 succeeds |
| `PM_VFS_GRANT_RO_RECEIVED image_id=N` | PM | MemoryObject cap received |
| `PM_SPAWN_FROM_MO_DONE image_id=N` | PM | nr=29 returned success |
| `ZC_FEASIBILITY image_id=N feasible=true/false` | kernel | ZC pre-check result |
| `ZC_SEG_BEGIN image_id=N seg=K` | kernel | Per-LOAD-segment entry |
| `ZC_PAGE image_id=N seg=K reason=...` | kernel | Per-page decision |
| `ZC_SEG_DONE image_id=N seg=K mapped=N copied=N` | kernel | Segment summary |
| `PM_ELF_ZC_DONE image_id=N zc_pages=M copied_pages=K` | kernel | Load complete |
| `PM_ELF_ZC_FAIL image_id=N reason=...` | PM/kernel | ZC load error (must be 0) |
| `INITRAMFS_SRV_ENTRY` | initramfs_srv | Service started (must be exactly once) |
| `DEVFS_SRV_ENTRY` | devfs_srv | Service started (must be exactly once) |
| `VFS_SRV_ENTRY` | vfs_server | Service started (must be exactly once) |
| `DRIVER_MANAGER_ENTRY` | driver_manager | Service started (must be exactly once) |
| `BLKCACHE_SRV_ENTRY` | blkcache_srv | Service started (must be exactly once) |
| `VIRTIO_BLK_SRV_ENTRY` | virtio_blk_srv | Service started (must be exactly once) |
| `DRIVER_MANAGER_READY` | driver_manager | Initialization complete (must be exactly once) |
| `BLKCACHE_SRV_READY` | blkcache_srv | Initialization complete (must be exactly once) |
| `VIRTIO_BLK_SRV_READY` | virtio_blk_srv | Initialization complete (must be exactly once) |

### Stage 88-91 optional-FS markers

| Marker | Source | Meaning |
|--------|--------|---------|
| `INIT_PM_RECV_DRAIN_BEGIN` | init | Before draining pm_recv of stale replies |
| `INIT_PM_RECV_DRAIN_DONE count=N` | init | After drain; N replies discarded |
| `INIT_RAMFS_SPAWN_BEGIN` | init | Before spawning ramfs_srv (image_id=11) |
| `INIT_RAMFS_SPAWN_OK child_tid=N` | init | ramfs_srv spawned successfully |
| `INIT_RAMFS_SPAWN_FAIL` | init | ramfs_srv spawn failed (error) |
| `RAMFS_SRV_ENTRY` | bin/ramfs_srv | ramfs_srv binary entry point reached |
| `RAMFS_MOUNT_READY` | ramfs/service | RAMFS service loop ready; mount registered |
| `VFS_MOUNT_REGISTER_RAMFS_OK` | init | VFS accepted RAMFS mount registration |
| `INIT_EXT4_SPAWN_BEGIN` | init | Before spawning ext4_srv (image_id=12) |
| `INIT_EXT4_SPAWN_OK child_tid=N` | init | ext4_srv spawned successfully |
| `INIT_EXT4_SPAWN_FAIL` | init | ext4_srv spawn failed (error) |
| `EXT4_SRV_ENTRY` | bin/ext4_srv | ext4_srv binary entry point reached |
| `EXT4_SRV_READY` | ext4/service | ext4_srv service loop ready |
| `VFS_MOUNT_REGISTER_EXT4_OK` | init | VFS accepted EXT4 mount registration |
| `INIT_FAT_SPAWN_BEGIN` | init | Before spawning fat_srv (image_id=10) |
| `INIT_FAT_SPAWN_SKIPPED reason=profile_disabled` | init | FAT skipped: no virtio_blk in profile |
| `INIT_FAT_SPAWN_SKIPPED reason=server_disabled` | init | FAT skipped: INIT_SPAWN_FAT_SRV=false |
| `INIT_FAT_SPAWN_OK child_tid=N` | init | fat_srv spawned (only if virtio_blk present) |
| `FAT_MOUNT_READY` | fat/service | FAT service loop ready; mount registered |
| `VFS_MOUNT_REGISTER_FAT_OK` | init | VFS accepted FAT mount registration |

---

## 8. Reply-Endpoint Hygiene Rule

### 8.1 Do not reuse a shared reply endpoint across protocol phases without consuming all prior replies

A shared reply endpoint (e.g., `pm_recv`) must have all pending replies consumed or explicitly
drained before it is used for a new round of protocol traffic. A timeout/deadline-0 receive
(`ipc_recv_with_deadline(ep, 0)`) is a poll that returns `None` if no message is pending at that
instant. It does NOT guarantee the endpoint is clean — a reply arriving milliseconds later will
be misinterpreted as the next operation's reply.

**Correct pattern for shared endpoints:**
1. If a service helper sends a non-blocking poll to a shared endpoint, drain the endpoint
   exhaustively before starting the next protocol phase.
2. The `INIT_PM_RECV_DRAIN_BEGIN` / `INIT_PM_RECV_DRAIN_DONE` pattern in `init/service.rs` is
   the reference implementation.

**Correct pattern for per-operation replies:**
Use a dedicated reply-recv cap (not the shared endpoint) for protocol phases that need a clean
reply window. The ext4 and FAT mount-register helpers each use their own `reply_recv_cap`
argument, not `pm_recv`.

**Forbidden:** Reusing `pm_recv` for a VFS mount-register reply without draining it first.
This was the root cause of the "stale 32-byte blkcache reply misinterpreted as 16-byte SpawnV5
reply" bug fixed in commit 234aed2.

### 8.2 Deadline-0 receives on dedicated caps are safe

A deadline-0 receive on a dedicated per-operation reply cap is safe: only the current
operation's reply can arrive on that cap. The drain pattern is only required for shared
endpoints.

---

## 9. Initramfs Path Table Rule

Every server staged in the CPIO archive must be:
1. Present in the CPIO with 4 KiB-aligned file data (`scripts/pack-initramfs-aligned.py`).
2. Registered in `spawn_image_path_for_image_id()` so the kernel path table can map
   image_id → CPIO path.
3. Registered in `InitramfsBackend` inode/path table (`archive.rs`) so VFS can open/statx
   it at `/initramfs/sbin/<name>`.
4. Present in the `from_cpio_newc()` match arm so that live CPIO images update the synthetic
   inode's `file_len`.
5. Covered by an `openat_path`/`statx_path` test through the `InitramfsBackend` API.

**The ext4_srv regression (fixed in commit 690951b):** `sbin/ext4_srv` was staged in CPIO and
registered in the kernel path table, but the `InitramfsBackend` inode table had only 13 slots
— `ext4_srv` was missing. VFS returned `NotFound` when PM tried to open
`/initramfs/sbin/ext4_srv`, causing `PM_ELF_ZC_FAIL` on every ext4_srv spawn attempt.

When adding a new sbin server: bump `MAX_INITRAMFS_INODES`, add the inode, add the
`from_cpio_newc` match arm, and add a path test.

---

## 10. VFS Client Blocking-Receive Rule (Stage 92)

### 10.1 vfs_client.rs IPC helpers MUST use blocking `ipc_recv_v2`

All four IPC helpers in `crates/yarm-user-rt/src/vfs_client.rs`
(`vfs_statx`, `vfs_openat`, `vfs_read`, `vfs_close`) MUST use `ipc_recv_v2(reply_recv_cap)`
(blocking) to consume the VFS server's reply.

**Forbidden:** Using `ipc_recv_with_deadline(reply_recv_cap, 0)` (non-blocking poll)
in any of these helpers.

**Root cause (Stage 92 AArch64 wrong-sender race):**
On AArch64, VFS scheduling is slower than on x86_64. When init calls `vfs_statx` or
`vfs_openat` with a deadline-0 receive, VFS has not yet replied. The helper returns
`Err(NoReply)` but VFS's reply is still in flight and arrives later — at the shared
`pm_recv` endpoint (`E_init_reply`). The pre-spawn drain loop (also using deadline-0)
misses these delayed replies if they arrive after the loop completes. The next
`ipc_recv_v2` call inside `spawn_v5_cap` then receives 1–3 of those 8-byte VFS replies
before the real 16-byte SpawnV5 reply, logging `INIT_SPAWN_V5_WRONG_SENDER_REPLY` ×1–3.

**Fix:** Replace `ipc_recv_with_deadline(reply_recv_cap, 0)` with `ipc_recv_v2(reply_recv_cap)`
and change the match arm from `Ok(Some(ref r)) => decode_reply_u64(r)` to
`Ok(Some(ref received)) => decode_reply_u64(&received.message)` (since `ipc_recv_v2`
returns `ReceivedMessage`, not `Message` directly).

### 10.2 spawn_v5_cap wrong-sender drain loop is defense-in-depth only

The drain loop added in Stage 91 (logs `INIT_SPAWN_V5_WRONG_SENDER_REPLY`) must remain
as defense-in-depth. With the Stage 92 fix applied, this loop should fire 0 times in a
clean run. Do NOT remove the loop.

### 10.3 Smoke script strict mode must enforce count=0

Both `scripts/qemu-aarch64-optional-fs-smoke.sh` and `scripts/qemu-x86_64-optional-fs-smoke.sh`
must check `INIT_SPAWN_V5_WRONG_SENDER_REPLY` count and fail when `QEMU_SMOKE_STRICT=1`
and count > 0. This is the acceptance criterion for Stage 92.

---

## 11. Official FS Profile Matrix (Stage 93)

### 11.1 Profile definitions

| Profile | RAMFS | ext4 | FAT | Block device | Default? |
|---------|-------|------|-----|--------------|----------|
| `core` | disabled | disabled | disabled | none | no |
| `optional-fs` | ✓ live | ✓ read-only | disabled | none | **YES** |
| `fat-block` | ✓ live | ✓ read-only | ✓ read-only | virtio-blk required | no |
| `full-fs-experimental` | ✓ | ✓ | ✓ (future) | virtio-blk | future |

**Current default is `optional-fs`:** RAMFS + ext4 live, FAT disabled.

### 11.2 Gate constants per profile

| Constant | optional-fs | fat-block |
|----------|-------------|-----------|
| `INIT_SPAWN_RAMFS_SRV` | `true` | `true` |
| `INIT_SPAWN_FAT_SRV` | **`false`** | `true` |
| `INIT_SPAWN_EXT4_SRV` | `true` | `true` |
| `VFS_FAT_LIVE_MOUNT_ENABLED` | **`false`** | `true` |
| `VFS_FAT_SHARED_IO_ENABLED` | **`false`** | **`false`** (until read proven) |
| `VFS_EXT4_LIVE_MOUNT_ENABLED` | `true` | `true` |
| `VFS_RAMFS_LIVE_MOUNT_ENABLED` | `true` | `true` |

### 11.3 Forbidden patterns in smoke strict mode (`QEMU_SMOKE_STRICT=1`)

All profiles: `INIT_SPAWN_V5_WRONG_SENDER_REPLY`, `KSPAWN_EXTRA_CAP_DELEGATE_FAIL`,
`PM_VFS_SPAWN_FAIL`, `reason=bad_fd_decode`, `panic`.

`optional-fs` profile (FAT disabled): `INIT_FAT_SPAWN_OK` must be absent.

`fat-block` profile: `INIT_FAT_SPAWN_FAIL`, `FAT_MOUNT_FAILED`, `PM_ELF_ZC_FAIL image_id=10`.

### 11.4 IpcBlockDevice blocking-receive rule

`IpcBlockDevice::read_exact_at` and `write_sector` in `crates/yarm-fs-servers/src/fs/fat/fs.rs`
MUST use `ipc_recv_v2` (blocking). Using `ipc_recv_with_deadline(_, 0)` is a
scheduling race (same root cause as Stage 92's `vfs_client.rs` fix) and will cause
`FatError::Io` on any architecture where blkcache_srv hasn't replied within 0 ticks.

This was fixed in Stage 93 as part of FAT production groundwork.

---

## 12. Optional FS Milestone 1 (Stage 94/100)

### 12.1 Milestone declaration

**YARM Optional FS Milestone 1 is declared at Stage 100.**

The milestone is reached when:
- RAMFS + ext4 optional-FS baseline is clean (strict smoke passes).
- FAT is profile-ready but disabled, with exact blockers documented.
- No yarm-fs-servers or yarm-control-plane-servers failures.
- Docs/rules are current.
- Kernel unlocking handoff seed is written.

See `doc/PROJECT_HISTORY.md` for the full milestone record.

### 12.2 Filesystem work is paused after Milestone 1

Do NOT start new FS feature work after Stage 100 without opening a new dedicated
FS milestone. Permitted after Stage 100:
- Regressions only (RAMFS/ext4 existing behavior).
- Emergency FAT gate doc updates (no code changes).
- Smoke script fixes (not feature additions).

### 12.3 Fatal smoke greps must exclude nonfatal=true (Stage 94)

The `panic` grep in optional-FS smoke scripts must not match log lines that also
contain `nonfatal=true`. Those lines represent non-fatal diagnostic events, not
kernel or userspace panics.

**Correct pattern:**
```bash
# Two-stage: find panic lines, then exclude nonfatal ones
panic_count=$(tr '\r' '\n' <"$LOGFILE" | rg -ai "\bpanic\b" 2>/dev/null \
    | rg -avc "nonfatal=true" 2>/dev/null || echo 0)
```

**Forbidden:**
```bash
# Single-stage: matches nonfatal=true lines
panic_count=$(... | rg -ai -c "\bpanic\b" 2>/dev/null || echo 0)
```

### 12.4 Kernel unlocking handoff

**Canonical source of truth: `doc/KERNEL_UNLOCKING.md`.** New milestone /
context / audit / status fragment files for kernel unlocking are forbidden;
update the canonical doc instead. See `doc/DOCUMENTATION_MAP.md` for the
repo-wide ownership map.

The full invariant list, live-path / fallback tables, recent correctness
fixes, scaffold status, and remaining-work plan all live in
`doc/KERNEL_UNLOCKING.md`. A short summary of the invariants follows for
quick-reference; if these conflict with the canonical doc, the canonical
doc wins.

- SpawnV5 ABI (16-byte reply, argument layout)
- Image IDs 7–12 frozen
- SYSCALL_COUNT = 32 (NR 31 = ReapFaultedTask, added by the SUP/PM crash-restart
  merge; existing NRs 0–30 unchanged), STARTUP_SLOT_COUNT = 18
- recv_shared_v3 ABI offsets
- Optional-FS smoke markers (RAMFS/ext4 expected; FAT skipped)
- No deadline-0 required replies in vfs_client.rs or IpcBlockDevice
- VFS_SUPERVISOR_TASK_EXIT_NOTIFICATION_ENABLED = false

---

## 13. MUST_SMOKE Policy (Stage 101)

### 13.1 Scope — when smoke results are mandatory

Any stage/PR MUST include smoke results when its diff:

1. **live-wires a new split path** in `handle_trap_entry_shared`,
   `dispatch_trap_entry_with_shared_kernel`, `try_split_dispatch_into_frame`, or
   any equivalent trap/syscall entry seam (i.e. a new `Some(Ok(()))` /
   `Some(Err(..))` return on a code path previously returning `None`),
2. modifies **IPC dequeue, sender-waiter, receiver-waiter, timeout, wakeup, or
   reply-delivery logic** (`recv_core.rs`, `ipc.rs`, `ipc_state.rs`, any
   `complete_blocked_recv_for_waiter` /
   `ipc_try_recv_queued_with_cap_transfer` / `apply_split_sender_wake_plan` /
   `apply_split_receiver_wake_plan` callers),
3. changes `entering_tid` / `exiting_tid` / `task_switched` /
   `current_tid_authoritative` / `current_tid_split_read` behavior,
4. changes **trap/syscall result writeback** (`TrapFrame::set_ok`,
   `TrapFrame::set_err`, `encode_transfer_cap_ret`, pack-payload helpers),
5. changes **scheduler dispatch or block/wake** (`dispatch_next_task`,
   `block_current_cpu`, `enqueue_on_cpu`, runqueue ops, membership tables),
6. changes **VM/TLB shootdown** (`vm.rs` two-phase unmap, `DrainedMapping`,
   `execute_tlb_shootdown_wait_plan`, `unmap_range_two_phase`).

### 13.2 Minimum accepted smoke

The minimum accepted smoke for these classes is **x86_64 `-smp 1`** core smoke:

```bash
QEMU_SMP=1 ./scripts/qemu-x86_64-core-smoke.sh
```

If the change touches IPC/scheduler/SMP-sensitive paths and x86_64 SMP is still
known unstable, `-smp 1` is the accepted floor until the x86_64 SMP trampoline /
assembly split in `src/arch/x86_64/smp.rs` is audited (see §5.2).

### 13.3 Optional-FS strict smoke remains a regression gate

If the diff touches **filesystem-facing boot behavior** (init service spawn
ordering, optional-FS profile gates, VFS mount registration, RAMFS/ext4/FAT
spawn paths, or the SpawnV5 path), the strict optional-FS smoke is required
**in addition** to the core smoke:

```bash
QEMU_SMOKE_STRICT=1 ./scripts/qemu-x86_64-optional-fs-smoke.sh
QEMU_SMOKE_STRICT=1 ./scripts/qemu-aarch64-optional-fs-smoke.sh
```

Required markers (see §7 and §12.3) must remain present; forbidden markers must
remain absent.

### 13.4 Pure scaffold / docs / source-label / audit stages

Stages whose diff is purely:
- documentation,
- source-comment validation labels (no behavior change),
- scaffold or plan types not yet live-wired,
- audit/test-only source-scan additions,

do not require smoke runs, but MUST state the no-behavior-change claim and the
source-scan test coverage explicitly in the stage summary.

### 13.5 Do not grep `fatal` naïvely

The `fatal` substring is produced by both real fatal events and by lines of the
form `nonfatal=true`. A naïve `rg fatal` over a smoke log produces false
positives. Use a two-stage filter that excludes `nonfatal=true`:

```bash
# CORRECT (Stage 94 pattern, extended to fatal lookups in general)
fatal_count=$(tr '\r' '\n' <"$LOGFILE" | rg -ai "\bfatal\b" 2>/dev/null \
    | rg -avc "nonfatal=true" 2>/dev/null || echo 0)
```

```bash
# FORBIDDEN — matches `nonfatal=true` lines as fatal
fatal_count=$(... | rg -ai -c "\bfatal\b" 2>/dev/null || echo 0)
```

The same rule applies to `panic` (already enforced by §12.3).

### 13.6 QEMU not available is an acceptable disclosure

If the build/test environment does not have QEMU available (e.g. minimal CI
containers, remote agent sandboxes), the stage summary MUST say so explicitly
("QEMU not available; smoke not run"). It is **not** acceptable to claim a
smoke result that was not actually executed.

### 13.7 Acceptance rules for default-off diagnostic knobs (Stage 180 CI-PROFILES)

The Stage 163P / 166–179 diagnostic profiles are collected into a single runner,
`scripts/run-ci-profiles.sh` (`list` / `quick` / `full` / `extended` / individual
profile names; `--dry-run`, `--keep-going`, `--logs-dir`, `--timeout`, `--build`).
The shared fatal-marker policy lives in `scripts/qemu-smoke-common.sh`
(`log_has_fatal_breadcrumb`, `log_has_unhandled_page_fault`,
`log_has_profile_failure`). The following acceptance rules are BINDING:

1. **No stage is "ACCEPTED" without QEMU/user evidence.** A green `cargo test` and
   `--dry-run` are necessary but never sufficient; record the actual QEMU markers.
2. **The `*_ENABLED` marker alone is NOT acceptance.** A profile is accepted only
   when its invariant + proof/done markers are present (e.g. `*_INVARIANT_OK` +
   `*_PROOF_DONE result=ok`), plus the profile-specific required sequence.
3. **Handled `PAGE_FAULT_*` diagnostics are NOT fatal.** Only
   `PAGE_FAULT_UNHANDLED` / `PAGE_FAULT_FATAL` / `PAGE_FAULT_NOT_HANDLED` are fatal
   page-fault markers (see `log_has_unhandled_page_fault`); the benign
   `PAGE_FAULT_ENTRY`/`_HW_REGS`/`_FRAME_WORDS`/`_FRAME_DECODE`/`_HW_PTE_WALK`/`_RAW`/
   `_X86_ERROR`/`_CR3_COMPARE` and the handled `_HANDLED_COW`/`_HANDLED_DEMAND` are
   not (Stage 171B/173B/175B/178B narrowing).
4. **Default-off knobs are isolated under `D6_SWITCH_PROOF` / `D6_SWITCH_A`.** The
   x86_64 core smoke forces every lower-risk diagnostic knob off under those two
   proof modes; `SMP_READY` raises `QEMU_SMP` only for its own profile (normal smoke
   stays `-smp 1`); `CROSS_ARCH_D6` does not disturb x86_64 D6 paths.
5. **Counts are frozen:** SYSCALL_COUNT=32 (NR 31 = ReapFaultedTask; existing
   NRs 0–30 unchanged), Syscall::VARIANT_COUNT=23, x86_64 MAX_ADDRESS_SPACES=32.
   Any stage that would change these must justify it explicitly; the
   diagnostic/CI stages never do.

QEMU CI is **local/manual-first**: the runner is safe to invoke without QEMU via
`list` and `--dry-run` (CI-safe); real QEMU jobs, if added, must be
`workflow_dispatch`/nightly, never a mandatory PR gate.

---

## 14. Kernel Unlocking Live-Path Rules (Stage 104–106)

> **Canonical reference:** `doc/KERNEL_UNLOCKING.md` (live-paths and
> fallbacks, §2; live-path policy fences, §8). The subsections below are
> retained for the agent-facing quick-reference contract. If they conflict
> with the canonical doc, the canonical doc wins.

### 14.1 Live split paths and their gates

| Path | Live since | Gate |
|------|-----------|------|
| D1 transfer-cap recv materialization (`materialize_received_message_cap_routed`) | Stage 104 | smoke-accepted per local Pass-1/2 runs |
| D5 reply-cap recv materialization (Phase B' fallible record-set + mint rollback) | Stage 105 | same |
| D2 endpoint blocking-recv waiter publish (`publish_recv_waiter_live`) | Stage 106 | smoke-accepted (Milestone 1 declared 2026-06-12) |

Do not remove the canonical fallbacks: `materialize_received_message_cap`
must remain at its ≥4 call sites; the notification-recv blocking path stays
canonical; sender-waiter cap-transfer refills stay on the global lock.

### 14.2 Milestone declaration honesty rule

`doc/KERNEL_UNLOCKING.md` carries an explicit
`Milestone status` line. Only an environment that has actually executed the
smoke checklist may flip it to DECLARED, recording the run results in the
acceptance table. Declaring without smoke is a hard violation of §13.

### 14.3 D2-specific invariants

- `D2_PUBLISH_RACE_UNWIND` is route-specific (IPC-D2-RULE1). Every gate grades it with ONE
  checker, `scripts/check-d2-publish-race.py`, and fails on any verdict but `ok`, whatever
  `QEMU_SMOKE_STRICT` says.
  - **Broad route: stop-ship, always.** The serialized broad arm (`endpoint=<index>`) is the only
    increment of `d2_publish_race_unwinds`, so that counter MUST stay 0. The race cannot occur
    inside one `&mut KernelState` borrow.
  - **Split route: legal only if attributed one-to-one** in the receiver's own program order (one
    printk sequence; cross-CPU print order and proximity are never evidence). An
    `endpoint=split` race must:
    - consume exactly one wait of the receiver's current receive;
    - have exactly one companion `D2_RECV_WAITER_RACE_UNWIND`;
    - have exactly one exact unwind (`via=exact … priority=exact`);
    - settle `queue_non_empty` / `restored`;
    - then deliver one record, linked across CPUs by its (index, generation): queued once on that
      endpoint as a CALL, and bound once in the boot.
  - **Replies.** A call owes exactly one committed reply terminal, identified by the record's
    exact (index, generation) and made by the record's bound responder (its one
    `IPC_RECV_REPLY_CAP_RESPONDER_BOUND`). Three markers are commits, and each counts once:
    - a payload reply that commits in the syscall: `IPCREPLY_DIRECT_TERMINAL_CLAIM … terminal=Reply
      resolution=commit settled=1 result=ok`;
    - a capability-bearing reply that commits in its post-work settle, once its copy is delivered:
      `IPC_REPLY_DIRECT_CAP_SETTLED … terminal_committed=1 result=ok`;
    - a queued reply, which commits the record and enqueues the reply in one IPC-lock section:
      `IPC_REPLY_QUEUED_SPLIT_OK … result=ok`, whatever its `woken` (IPC-D2-SETTLE1).

    `result=ok` on the direct marker reports the syscall, not the terminal: `settled=0` is a
    refused commit and counts zero, as does a release. A refused attempt followed by one commit
    counts once. A queue delivery, authority reclamation or wakeup is never a commit. Two commits,
    on one route or across routes, are a defect, and so is a commit by another replier. A
    reply-terminal line that cannot be read (a missing, malformed, repeated or contradictory field,
    or no readable record) never counts as a commit or as its absence: the call is unverified.
    The reply requirement applies only to operations that owe one. A call whose caller exited
    before any reply committed is terminated by that exit: the caller's `EXIT_TASK_CLAIM_RETIRED …
    caller_records` >= 1 retires the record, and the replier's later reply is refused
    (STORAGE-TRANSPORT1).
  - **Withdrawn calls** (STORAGE-TRANSPORT1). A raced call whose caller exited before the
    receiver took it is delivered as nothing: the restored receive finds the record retired and
    rolls its reply-cap mint back (`YARM_D5_SPLIT_RECORD_ROLLBACK … receiver_tid=R`, in R's own
    program order). That rollback is the race's delivery, provided the record was queued once on
    the endpoint, never bound or committed, rolled back once, and its caller's exit retired a call
    record.
  - **Defects.** Orphans in either direction (a companion with no race, a `queue_non_empty`
    settle with no race) are defects. So is a duplicate publication sharing one recovery, or a
    duplicate commit.
  - **Unverified.** A trace that cannot attribute a race is `unverified`, which is a failure:
    lost printk records, a message with no receive-side identity (queued send or reply), or a
    call released and never committed.
  - **Independent failures.** `IPC_RECV_BLOCK_SPLIT_FAILED_CLOSED` and displacement of another
    receiver are failures independently of any race.
  - **No exclusion** may excuse the marker.
- One live receiver per endpoint (IPC-DISPLACE1, `doc/IPC.md` §8.7): the publish primitive
  refuses a different receiver with zero mutation; `D2_RECV_WAITER_DISPLACED` now only ever
  reports the same receiver superseding its own older record. Never restore overwrite.
- Refusal telemetry (IPC-DISPLACE1-MARKER1, `doc/IPC.md` §8.7): `D2_PUBLISH_RACE_UNWIND` /
  `D2_RECV_WAITER_RACE_UNWIND` name the queue-publication race ONLY, never a refusal that
  shares its exact unwind. A competing receiver refused and restored is reported once, as
  `IPC_RECV_BLOCK_SPLIT_SETTLED reason=receiver_already_waiting ... outcome=restored
  resumable=1`. `IPC_RECV_BLOCK_SPLIT_FAILED_CLOSED` stays a zero gate: it is logged for any
  refusal the unwind did not restore and for `InvalidEndpoint`. Never move a marker to make
  a gate pass without attributing every emitter first.
- Notification lifetime is capability-referenced (NOTIF-LIFETIME1, `doc/IPC.md` §8.8). Never
  destroy a Notification by slot index or because one capability went. Reserve its reference
  before a capability becomes visible and release it after the capability is gone, through
  `notification_lifetime`.
- A notification has one blocking receiver (NOTIF-WAITER1, `doc/IPC.md` §8.9). Never write
  `notification_waiters` outside `notification_waiter`: publish only after the block, through
  the one rank-3 decision (generation, queue, competing record), and remove only by complete
  `{tid, asid}`. A refused receiver is restored through the receive family's unwind, never by
  a status write.
- IRQ binding needs line authority (IRQ-AUTH1, `doc/IPC.md` §8.10). Never bind from a raw line
  number: a route is published only by `irq_binding`, from an IRQ capability and a Notification
  SIGNAL capability resolved in the caller's cnode, in the one rank-3 decision. An occupied line
  is never redirected. A route is owned by its exact IRQ capability and released through the
  removal report, so a new removal path must record what it removes in that report.
- IRQ saturation is a settled ending (IRQ-DELIVERY1, `doc/IPC.md` §8.11). Never make a full
  Notification queue an error, and never drop an interrupt to fit the queue. `send_irq` coalesces
  into the line's pending bit, a receive takes the queue, then the lowest pending line, and clears
  exactly that bit. Every delivery ending is completed exactly once through
  `InterruptCompletion::complete`. Never widen this into suppressing trap errors.
- A blocking-send cycle ends by ONE claim (IPC-SENDER-ID1, `doc/IPC.md` §8.12). Never wake a
  blocked sender by bare TID: a receiver-side or timeout-side path calls
  `sender_waiter::claim_blocked_send_cycle_locked` with the waiter's exact
  `{tid, asid, send_generation}` and wakes only if that claim succeeded. Remove sender waiters only
  through `sender_waiter` (one cycle by its triple; a task by its TID, which names one TCB).
- The sender waiter is the blocking-send cycle's arbitration token (SEND-TIMEOUT-ARB1,
  `doc/IPC.md` §8.13). Whoever removes it at rank 3 owns the cycle's ending and its message's
  envelope. A timeout withdraws the exact waiter BEFORE it claims; finding no waiter, it changes
  nothing. Any new path that removes a sender waiter must end that cycle itself. Never claim a
  `TimedOut` ending without holding the withdrawn waiter. Never release the envelope of a send
  that parked a waiter.
- Never compare slot indexes across object classes (ENDPOINT-ROLLBACK1, `doc/IPC.md` §8.14).
  Endpoints, Notifications and Replies have independent index spaces and generations. A
  reference to an object is its own class's `{index, generation}`: an IRQ route names a
  Notification and can never refer to an Endpoint.
- A futex is its KEY, never its VA or its physical frame (FUTEX-FOUND1, `doc/SYSCALL_ABI.md`
  "Futex safety contract"). Private: `{asid, address-space generation, va}`; shared:
  `{MemoryObject id, offset}`. Resolve keys only through `boot::futex::resolve_futex_key_locked`
  / `resolve_futex_word_locked`, and read a word only in the acquisition that resolved it. Waiter
  status is written by exactly three owners — `register_futex_waiter_locked`,
  `undo_futex_registration_locked`, `claim_futex_waiter_locked` — and every check of a waiter
  compares the exact token. Never wake a futex waiter by TID or by VA.
- Never make a task `Runnable` before its placement is guaranteed (FUTEX-WAKE-CAP1). A wake that
  must mutate the task before it enqueues it reserves the slot first
  (`task_enqueue::reserve_enqueue_on_cpu_locked`), then mutates, then fills the reservation
  (`commit_reserved_enqueue_on_cpu_locked`), and releases it if the task was taken by another
  owner. Logging a refused enqueue is not recovery.
- Move a futex waiter only by relinking its record (`compare_and_requeue_locked`: unlink, rekey,
  append), never by retiring and re-registering it: its token is its waiter's identity, and the
  waiter's own undo and read-back depend on it (FUTEX-REQUEUE1). A requeue never makes a
  waiter `Runnable` and never takes a run-queue slot; only its wake portion does, through the
  FUTEX-WAKE-CAP1 protocol.
- Decide every part of a compound futex operation in ONE critical section, and let nothing else
  reach what it decided (FUTEX-REQUEUE-ATOMIC1). NR 17's wake portion is selected in its commit and
  parked on a key private to the operation (`FutexKey::Pending`) until it is placed; it is never a
  separate `FutexWake` run afterwards, which would take whoever is oldest by then. Reserve the
  run-queue slots BEFORE the commit (a reservation is a count per CPU and priority, not ownership of
  any waiter), and treat a commit that finds them short as stale: write nothing, release, retry.
- Never skip an unplaceable FIFO head to wake a later waiter whose CPU has room: the wake portion
  stops there, and that waiter is the first the requeue portion takes.
- `FutexWait` compares its word and registers in ONE task → VM → memory hold
  (`compare_and_register_futex_waiter_locked`, FUTEX-WAIT-ATOMIC1), on every route. Never compare in
  one acquisition and register in another, never resolve the key outside the hold that registers
  on it, and never read the word again after registering: a registration is retracted only by its
  own exact undo when the compare-and-clear finds another task current, never because of the word.
- On RISC-V, `set_ok` / `set_err` reach `a0..a2` only for a trap that returns through its own
  frame. A syscall that PARKS is resumed from its captured context, so a class whose result is final
  at the park must have it committed into the frame's register and argument lanes before the
  capture (`riscv_commit_final_park_result`, RISCV-PARK-RET1); a class whose result a later
  completion supplies (receive, send) must not, or the commit would race that completion. Add any
  new parking class to one of the two explicitly, and test what ring 3 observes, not `ret0`.
- A RISC-V write-back arm writes results into `a0..a2` ONLY (the error in `a0`). `a3..a5` and `a7`
  are `in` operands of every userspace `ecall`, and every other register is unnamed, so each arm
  restores them from the saved register file — never zero, never the error, never the argument
  mirror for a continuation (RISCV-ECALL-A7-RET1). A new arm or a new `ecall` site must keep the two
  sides in agreement; `ecall_contract::c01` reads the wrapper's operand list and evaluates it
  against every arm's source, and the live witness (`scripts/qemu-riscv-ecall-witness-smoke.sh`)
  reads every register back in ring 3.
- A timed `FutexWait` has ONE terminal owner (FUTEX-TIME1): a wake, the timeout, or exit, each
  acting on the exact `{slot, generation}` token under the task lock. Attach the deadline inside the
  compare-and-register hold, never after it; let a requeue carry it; never cancel or claim a timed
  wait by bare TID or by its original key. The timeout reserves a run-queue slot before it claims,
  exactly as a wake does; with no slot it still wins, by moving the record to its private
  `Expired` key with the task left `Blocked` (never `Runnable` without a slot), and a later
  collector pass places it. Never skip such an owed placement, and never let the timeout take a
  waiter on an NR 17 `Pending` key. Its result is published as a `FutexWait` completion and
  consumed at the resume; the parked frame carries only a fail-closed provisional, never `1`.
- On x86_64 a task resumed on ANOTHER task's trap returns its continuation's registers, not the
  frame's return fields: a completion consumed there must be written into RAX/RCX/RDX/R8 as well
  (`encode_x86_blocked_completion`, FUTEX-TIME1). Test what ring 3 sees after a switched resume.
- Do not recommend "re-issue FutexWake until it returns 0" as a broadcast: `0` can mean the oldest
  waiter's queue is full. Broadcast with `FutexCmpRequeue` and the contended-mutex protocol
  (`doc/SYSCALL_ABI.md`, *Condition-variable broadcast*).

### 14.4 D3/D6 fences

- D3: no `with_vm_split_mut` / `with_memory_split_mut` may be added without
  the lock-free `await_tlb_shootdown_ack` design and multi-CPU smoke.
  The shootdown-before-reclaim source order inside
  `execute_tlb_shootdown_wait_plan` is UAF-load-bearing.
  - **U9-D3 DISCHARGED this precondition.** The design exists and is live:
    vector `0xF1` is the SOLE target-side invalidation and generation-matched
    ACK producer (the trampoline's mailbox service block is deleted, so nothing
    races it), and it earns real ACKs from BOTH CPL0 and CPL3 —
    `qemu-x86_64-ap-saved-return-smoke`, three identical runs,
    `kernel_acks=2, user_acks=1`, `DONE result=ok context=user_origin`.
    `SharedKernel::complete_unmap_shootdown_split` drives it with NO domain or
    broad lock held, targeting `live_cpu_bitmap_for_asid_split` rather than the
    complement `online_wake_only_ap_bitmap`.
  - The fence itself is NOT retired, and what it now requires is stricter, not
    looser: a new `with_vm_split_mut` / `with_memory_split_mut` must reach the
    shootdown through that coordinator and must preserve
    **unmap before ACK before reclaim** — reclaim only after every target has
    published `ack_gen == req_gen`. A shootdown that does not complete must
    leave the frame UNAVAILABLE for reuse rather than recycling memory a remote
    CPU may still translate; that is the fail-safe direction, and it is why the
    refcount drop is never gated while the reclaim always is.
  - Do NOT reach for `request_live_asid_shootdown` to satisfy this: it
    impersonates the requester onto each target (`set_current_cpu`), drains the
    targets' mailboxes from the requester, and calls `yield_current` — none of
    which is permissible off the broad lock.
  - **VM-INVALIDATION1:** the coordinator is reached only through the
    requester-explicit forms (`complete_unmap_shootdown_from_split`,
    `unmap_range_two_phase_from_split`); the ambient forms that read
    `sched.current_cpu` are deleted and must not return. An unacknowledged
    invalidation is a failure settlement for its caller, never a success, and a
    page-table root may be freed only when no CPU has it loaded
    (`doc/KERNEL_UNLOCKING.md` §VMI1).
- D6 (SCHED-LOCK1 revision; the former "no per-CPU scheduler lock types"
  prohibition is retired, as SCHED-LOCK1's brief authorised). The scheduler
  domain is `SchedDomain` (`doc/SCHEDULING_CONTRACT.md` §16):
  - each CPU's run queues, current slot and quantum belong to that CPU's own
    lock (rank 1L); admission/topology and the balanced rotation to rank 1G;
    the scheduler tick, the admission bitmaps and the per-CPU mirrors are
    atomics. There is no whole-domain scheduler lock and none may be added;
  - a 1L guard projects ONLY its CPU (`CpuView`). Never build a whole-domain
    or overlapping `&mut` view under a per-CPU lock. The coherent view
    (`SchedAll`) exists only with 1G and every 1L held (ascending acquire,
    descending release) or under exclusive `&mut KernelState`;
  - an ordinary dispatch, enqueue, block, preempt or tick takes exactly one
    1L. Production uses the coherent view only on the rare paths §16.1 names;
    hot "anywhere/elsewhere" checks read mirrors or the frozen-subject scan;
  - no scheduler lock is held across an architectural switch, an IPI, or a
    remote-completion wait; the wake IPI follows the enqueue guard's release;
  - the ambient `current_cpu` selector is gone from the scheduler. Every
    production decision names its CPU explicitly; the hosted-only test
    selector (`hosted_ambient_cpu`) is never read by a split path;
  - enforced by `sched_lock1_d6_per_cpu_scheduler_ownership_rules`
    (`src/kernel/syscall.rs`).
  `entering_tid`/`exiting_tid` remain Class F (authoritative read only).

### 14.5 Stage 108 seam and knob rules

- The Stage 108 split-mut seams (`with_task_tcbs_split_mut`,
  `with_vm_user_spaces_split_mut`, `with_memory_split_mut`) are
  M2_SEAM_HELPER_ONLY. (SCHED-LOCK1 retired `with_scheduler_split_mut`; the
  scheduler's seams are `with_cpu_sched_split`, `with_cpu_admission_split`,
  `with_all_cpus_sched_split` and the lock-free `sched_domain()` reads, under
  the D6 rules above.) Live-wiring any of them
  requires its own PR + MUST_SMOKE run + deletion of the helper-only fence
  in the same PR.
- `yarm.loglevel=` may be used in verbose smoke runs; never change the
  production default (Info), and never rely on Debug-level markers in
  acceptance greps.
- §5.2 is satisfied: the trampoline asm lives in
  `arch/x86_64/smp_trampoline.rs`. §5.1 still stands: core smoke stays
  `-smp 1` until the AP per-CPU environment exists and an SMP smoke is
  genuinely accepted (no fake SMP acceptance).

---

## 15. Source-file licensing header (canonical)

All new source files must begin with the following header, before any
other content including `#![no_std]`:

```
// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan
```

Do not omit this header. Do not add any other license text.

---

## 16. Server-runtime boundary rules

The `yarm-server-runtime` crate must remain a narrow userspace
server-runtime boundary.

- It may export only intentional server-facing surfaces such as:
  - `ipc_abi`
  - `user_rt`
  - freestanding allocator installer
  - startup slot installer / helpers
- It must never depend on or re-export the root `yarm` crate.
- It must never expose `KernelState`, `Bootstrap`, `TrapFrame`,
  `ProcessManager`, `kernel::boot`, or other kernel-internal surfaces.
- Do not use `yarm-server-runtime` as a compatibility bridge for server
  crates.
- If a server needs a new runtime surface, add the smallest explicit
  userspace-facing API instead of glob re-exporting kernel internals.
