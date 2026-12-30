<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->

# YARM IPC

> **Ownership rule.** All IPC documentation — message framing, fragmentation
> policy, shared-memory fastpath, throughput patterns, migration / phase
> history — lives here. New IPC fragment files are forbidden; update this doc
> instead. The per-syscall public ABI is in `doc/SYSCALL_ABI.md` (canonical);
> the typed wire codec versions are in `doc/VFS.md` §6. See
> `doc/DOCUMENTATION_MAP.md`.

For the finalized recv-v2 / reply-cap contract see `doc/ARCH_AARCH64.md` §4
(the portable AArch64 reference). For the kernel-side directive split
status (D1 / D2 / D5 routers and fallbacks) see `doc/KERNEL_UNLOCKING.md`
§2 and §6.

---

## 1. Frozen payload + framing policy

- **Inline payload capacity:** `Message::MAX_PAYLOAD = 128` bytes, frozen.
- Medium payloads (`129..=1024` bytes) use the fragmentation protocol (§2).
- Large payloads (`>1024` bytes) use the shared-memory descriptor path
  (`OPCODE_SHARED_MEM`) with auto-map on receive (§3).

Phase 1 benchmark snapshot (historical, see `doc/PROJECT_HISTORY.md`):
`inline64 = 94.96 ns/op`, `inline128 = 96.80 ns/op`,
`shared_desc = 80.93 ns/op`, `simulated_2x128 = 193.61 ns/op`.

---

## 2. Medium-payload fragmentation protocol

Each fragment is a normal `Message` payload with this fixed 12-byte prefix:

| Field | Type | Size |
|-------|------|------|
| `message_id` | `u32` | 4 |
| `fragment_index` | `u16` | 2 |
| `fragment_count` | `u16` | 2 |
| `fragment_len` | `u16` | 2 |
| `reserved` | `u16` | 2 |
| (data) | `[u8; fragment_len]` | up to 116 |

Usable fragment data per message: `MAX_PAYLOAD (128) − prefix (12) = 116`
bytes.

### Sender rules

1. Generate a non-zero `message_id` unique per sender endpoint stream.
2. Compute `fragment_count = ceil(total_len / 116)`.
3. Emit fragments in index order (`0..fragment_count-1`).
4. Use the consistent opcode for all fragments of the same logical message.

### Receiver rules

1. Group by `(sender_tid, opcode, message_id)`.
2. Reject duplicate fragment indexes.
3. Require all fragments to arrive before exposing the reassembled payload.
4. Drop partial assemblies on timeout / sender death / endpoint teardown.

---

## 3. Shared-memory fastpath

Receiver auto-map shared-memory delivery with explicit lifecycle and
revocation. The full phased plan is closed; current live behavior:

### Transfer object model

Dedicated kernel record: `(transfer_id, source_tid, receiver_tid,
endpoint_binding, memory_object_id / dma_region_id, byte_range, rights_mask,
generation)`. Explicit states: `Created → MappedReceiver → MappedBoth →
(Released | Revoked)`. Telemetry counters track creation /
materialization / revocation / failures and map/release parity.

### Receiver auto-map plumbing

On `IpcRecv` of `OPCODE_SHARED_MEM`:

1. Recv-side map request contract = `(target_VA, map_flags,
   optional fixed/anywhere policy)`.
2. Receiver pages are mapped automatically from the transferred capability
   according to policy.
3. Result metadata (`mapped_VA`, `mapped_length`, `transfer_id`) is returned
   through syscall return lanes.

Partial-map mid-range mapping faults trigger rollback (no half-mapped
state). The legacy descriptor return path remains as a compatibility
fallback behind an ABI gate.

### Sender / receiver dual-map + pinning lifecycle

- Pin/unpin rules pin shared transfer frames while either side holds active
  mappings.
- Map refcounts are updated for both sides and survive task scheduling /
  restart boundaries.
- The unmap / release syscall path drops active mapping references and
  transitions transfer state.

### Telemetry contract

Track `shared_mem_bytes_mapped`, `shared_mem_bytes_released`, and
`transfer_release_calls`. If `_mapped` grows much faster than `_released`
under steady load, tune ring depth and release cadence.

Reclamation tests must prove no early free while mappings remain.

---

## 4. Throughput patterns (FS / network / display)

### Common contract

- Prefer **one long-lived data endpoint per producer/consumer pair**.
- Use a **ring descriptor in shared memory** (`head`, `tail`, `entries[]`)
  and transfer only capabilities for reusable page-aligned regions.
- Receiver calls `IpcRecv` with an auto-map target VA and keeps the mapping
  hot until ring pressure requires recycling.
- Recycle with `TransferRelease` fast path (`ptr=0`, `len=0`) when an
  active transfer mapping record exists.

### FS servers (large read / write)

- Batch adjacent file blocks into **64 KiB+ transfer windows** when
  possible.
- Keep **2–4 in-flight transfer regions per client** to overlap disk and
  user-copy completion.
- Ring watermarking: low watermark → request refill; high watermark → stop
  issuing new read windows.

### Network servers (RX / TX)

- Use fixed-size packet slot rings (MTU-sized or jumbo-sized classes).
- Reserve separate RX / TX rings to avoid cross-direction cache thrash.
- Return consumed RX slots in batches (every `N` packets or every poll
  tick).

### Display servers (framebuffer updates)

- Prefer tile / dirty-rect rings over full-frame transfers.
- Use stable backing mappings for frequently updated regions.
- Batch tile commit notifications so one control message can acknowledge
  multiple transfer ids.

---

## 5. Shared-IPC migration ownership

- **ABI opcode/payload ownership:** `crates/yarm-ipc-abi`.
- **Shared service-side helper / runtime glue:** `crates/yarm-srv-common`.
- **Service implementation ownership:** extracted server crates
  (`yarm-*-servers`).

### Migration rule

When migrating an IPC surface:

1. Define / freeze the request+reply codec in `yarm-ipc-abi`.
2. Use shared decode / reply helpers from `yarm-srv-common` where
   applicable.
3. Keep policy / orchestration in service crates, **not** kernel.
4. Add deterministic tests in the owning service crate.

### Shared-memory flow expectations

For transfer-cap / shared-memory flows:

1. Receive / map through the current IPC contract.
2. Consume in a bounded region.
3. Release transfer mapping (`TransferRelease`) to avoid leaks / drift.

### Gate expectations

- `scripts/phase7-shared-ipc-gates.sh` is the shared-IPC migration check.
- Map / release parity must remain green in canary tests
  (`transfer_records_created == transfer_records_revoked`;
  `shared_mem_bytes_mapped == shared_mem_bytes_released`).

---

## 6. Finalized IPC ABI summary

(Full contract: `doc/ARCH_AARCH64.md` §4; per-syscall ABI: `doc/SYSCALL_ABI.md`.)

- **`ipc_call`** is send / queue only. No inline syscall reply consumption.
- **`ipc_recv_v2`** ABI: `ret0` carries syscall success / error only; all
  metadata in `IpcRecvMetaV2` (out-meta only); no inline reply prefix
  stripping for plain replies.
- **Portable blocked recv-v2 completion** with delivery-time payload + 40-byte
  meta copy; one-shot message consumption; no syscall replay; no retry
  workaround.
- **`ipc_reply`** completes blocked recv-v2 waiters directly; no duplicate
  enqueue on the reply path.
- **Reply-cap materialization:** receiver-local CapIDs only; reply caps are
  one-shot; raw reply handles are never exposed to userspace.
- **`recv_shared_v3`** ABI offsets are frozen (see `doc/KERNEL_UNLOCKING.md`
  §3).

### Regression coverage (regression-set)

- `recv_v2_blocked_waiter_direct_delivery_consumes_exactly_once`
- `ipc_reply_wakes_blocked_recv_v2_waiter_without_duplicate_enqueue`
- `recv_v2_reports_metadata_only_via_out_meta_and_preserves_plain_reply_payload`
- `recv_v2_materializes_reply_cap_once_per_message`

---

## 7. Phase 5 — shared-memory transfer hardening artifacts

These invariants remain live:

- `IpcSend` large-payload transfer path requires transfer-cap rights
  `READ | MAP` before descriptor send.
- Repeated rejection due to missing transfer rights leaves
  `transfer_records_created` unchanged (`0`).
- Shared-memory recv validation / map failures revoke materialized
  transfer caps (no leaked receiver-local cap on failure).
- Receiver mapping-intent validation: `read` required; unknown bits
  rejected; write-intent rejected unless materialized transfer cap
  includes `WRITE`; read-only intent attenuates receiver-local cap to
  `READ | MAP` (drops `WRITE`).
- Repeated recv map-intent / write-intent failures keep
  `shared_mem_bytes_mapped` and `_released` at `0` (no accounting drift).
- Process-cleanup purge of active shared-memory transfer mappings records
  `shared_mem_bytes_released`.
- Direct transfer-cap revoke force-unmap records released-byte telemetry.
- Mixed cleanup / revoke keeps both invariants stable:
  `transfer_records_revoked >= transfer_records_created` (no stale
  records); `shared_mem_bytes_mapped == shared_mem_bytes_released`.

---

## 8. Reply caps, shared regions, direct IPC, reply timeout, and server death

> Consolidated from the per-stage reports for Stages 198C – 200D, which were deleted
> after migration (inventory: `doc/DOCUMENTATION_MAP.md` §"Consolidation Pass 6").
> Lock classification for every path below: `doc/KERNEL_UNLOCK_AUDIT.md` §2.

### 8.1 Reply-cap semantics (authoritative kernel model)

**Creation.** `create_reply_cap_for_caller[_in_cnode]` (`src/kernel/boot/ipc_state.rs`)
mints a one-shot reply capability into the **caller's** cspace and records a `Reply`
record identified by `{ index, generation }`. The record captures the caller's
incarnation ASID and, when a responder is bound, the responder's incarnation ASID.
An **unbound** record (responder `None`) carries no replier incarnation.

**Identity is generation-bearing, never numeric-TID-only.** A record is valid only
while both the recorded `{ tid, asid }` incarnations still match; a reused TID with a
new ASID does not inherit authority. This is the `numeric_tid_only_authority=0`
invariant.

**Invocation.** `ipc_reply(reply_cap, msg)` is **one-shot**. The second reply through
the same cap — or through an alias produced by `grant_capability_task_to_task`, which
resolves to the *same* reply record/object — is rejected canonically with
`InvalidCapability` or `StaleCapability`, and wakes nobody. Aliases never multiply
authority: `duplicate_replies=0`, `duplicate_wakes=0`.

**Transfer.** Reply caps move on the split delivery path; receiver-local CapIDs only,
raw reply handles are never exposed to userspace.

**Queued reply-cap enqueue is UNSUPPORTED.** The queued envelope stores a flag-based
routing gate rather than kernel-derived object identity; the accepted redesign is
*typed queued transfer envelope carrying kernel-derived object identity*, with
liveness revalidation (`capability_object_live`, else `InvalidCapability`) **before**
minting the receiver-local SEND-only cap. Until that lands, the queued reply-cap class
has zero live cells by policy, not by omission.

### 8.2 Shared-region `IpcSend` — the large-transfer contract

The shared-region transfer is **NOT** selected by an inline `OPCODE_SHARED_MEM`
message. A small inline cap-transfer message is decoded by the kernel as an *ordinary*
inline cap transfer. The kernel selects the shared-region path purely by the
**large-transfer form of `IpcSend`**: `arg(LEN) > Message::MAX_PAYLOAD`.
`OPCODE_SHARED_MEM` is *produced by the kernel* on that path (`handle_ipc_send`), not
supplied by userspace.

| Item | Value / source |
|------|----------------|
| syscall | `IpcSend` = `SYSCALL_IPC_SEND_NR` = **1** |
| arg 0 | `SYSCALL_ARG_CAP` — SEND cap to the endpoint the receiver recv-v2-blocks on |
| arg 1 | `SYSCALL_ARG_PTR` — byte **offset** of the region, relative to the underlying `MemoryObject` (not a page index, not a sender or receiver virtual address). **Must be page-aligned** (SHARED-REGION-OFFSET1) |
| arg 2 | `SYSCALL_ARG_LEN` — the region's exact **logical** byte length |
| arg 5 | `SYSCALL_ARG_TRANSFER_CAP` (`= TRAPFRAME_ARG_REGS − 1 = 6 − 1`, all three arches) — the init-local source cap |
| args 3 / 4 | inline payload 0 (unused here) / send-timeout ticks (0 = non-blocking) |
| **path selector** | `len > Message::MAX_PAYLOAD` (**128**, `crates/yarm-kernel/src/ipc.rs:90`) selects the large shared-region branch. `len ≤ 128` takes the ELSE branch — an ordinary `OPCODE_INLINE` cap transfer. The region length **must** exceed 128. |
| source object forms | `CapObject::MemoryObject` or `CapObject::DmaRegion` only; anything else → `WrongObject`. `validate_shared_mem_transfer_rights` gates required rights. |
| region validation | user sender only, historical: `validate_user_region(offset, len)` — `offset < KERNEL_SPACE_BASE`, no overflow, `offset + len ≤ KERNEL_SPACE_BASE`. Then, for every sender, THE range policy (`shared_region_selection`, asked by both NR 1 arms before the envelope is stashed): `len > 0`; `offset` page-aligned; `mapped_len = round_up(len, PAGE)`, `offset + mapped_len` and the window end computed with checked arithmetic; the window — `[0, object_len)` for a `MemoryObject`, `[window.offset, window.offset + window.len)` for a `DmaRegion`, which must itself lie inside its object — must contain `[offset, offset + mapped_len)`. Any refusal → `InvalidArgs`, before anything is pinned, published or queued; a misaligned offset is refused, never rounded down |
| **lengths** | `len` (arg 2, the descriptor, and the receiver's reported region length) is the exact logical length. `mapped_len = round_up(len, PAGE)` is what is mapped, registered for release, released by NR 4 and reported as the mapping length (NR 2 / NR 5 `ret1`, NR 30 `page_rounded_mapped_len`) |
| **final page** | a `len` that is not a page multiple maps the whole page holding its last byte; the receiver can read the bytes between `offset + len` and that page's end. Admitted only because the whole page-rounded selection must lie inside the window, and every object and `DmaRegion` window is page-granular — so that tail is the same authorized backing. No byte-level isolation of the tail is claimed |
| **descriptor layout** | `SharedMemoryRegion::ENCODED_LEN` = **16 bytes**, little-endian: `offset: u64` at bytes 0..8, `len: u64` at bytes 8..16 |
| receive backing | page *i* of the mapped region is the object's frame at byte `offset + i * PAGE` — the descriptor's offset is object-relative, so a `DmaRegion`'s window base is **not** added to it — on every receive path (direct, NR 30, queued NR 2 / NR 5), resolved per page through the one owner (`KernelState::shared_region_page_phys_locked`), which re-applies the range policy to the whole selection on every call, so nothing is installed for a selection the backing cannot hold. NR 30 maps the descriptor's selection, not the whole capability window, and still requires a `DmaRegion` grant for a mapped receive. (Before SHARED-REGION-OFFSET1 every path mapped from the window base and ignored `offset`: `doc/KERNEL_UNLOCKING.md`, backlog ledger BL1-a.) |
| **backing lifetime** | the object lives while any capability, any installed page of it (`map_refcount`, one per mapped page of ANY page of the object, in any address space) or any pin is outstanding. A page whose translation is removed or displaced before its invalidation completes is held by the object's identity and settled only after the acknowledgement; an unacknowledged one stays held. Reclamation happens once, by identity, and frees exactly the allocator-owned extent; borrowed (initramfs) backing is never freed and takes no per-page reference. The receiver's capability bounds its own grant only — a fork clone or alias of the mapping keeps the object without it. (SHARED-REGION-LIFETIME1; before it every count was keyed on the object's first frame: `doc/KERNEL_UNLOCKING.md`, backlog ledger BL1-b) A receive that REPLACES a mapped page succeeds only if the replaced translation was invalidated on every CPU running the receiver's address space (the requester being the CPU that executes the install); otherwise every receive family fails with its existing map-failure error, unmaps every page it installed — the old page is not restored — and keeps both pages' backing quarantined (SHARED-REGION-LIFETIME2, ledger BL1-c) |
| envelope | exactly **one** `TransferEnvelope`; the source cap is delegated/duplicated, **not moved** — it stays valid in the sender's CNode |
| pre-ack behavior | if the receiver is not yet an authoritatively-committed recv-v2 waiter the direct producer fails closed with retryable `SyscallError::WouldBlock` — no mutation, source cap and envelope preserved, parent retries |

**Transaction and cleanup ownership — protocol A (executor-owned).** One owner performs
cleanup; teardown matching is generation-bearing; partial-map progress is tracked so
cancellation checkpoints can unwind exactly the pages mapped. Invariants proven by the
hosted seals: `orphan_pages=0`, `duplicate_unmaps=0`, `duplicate_revokes=0`,
`duplicate_pin_releases=0`, `stale_publications=0`, `leaked_transactions=0`.

**Live status:** direct class sealed on all three architectures —
`SECOND_COHORT_SHARED_REGION_DIRECT_MATRIX_SEAL arches=3 classes=1 live_cells=3
fuse_trips=0 duplicate_wakes=0 result=ok`. The **enqueue** class is hosted-sealed only
(`SECOND_COHORT_SHARED_REGION_ENQUEUE_HOSTED_SEAL cases=23 … result=ok`) and has zero
live cells.

### 8.3 Direct `IpcCall` / `IpcReply` (NR 6 / NR 7) — off-lock transaction

The off-lock direct request/reply transaction is **implemented and live-proven, but
proof-gated and default-OFF** (`ipccall_direct_proof_enabled()`,
`src/kernel/boot/mod.rs:3095`). A normal boot never takes it. See
`doc/KERNEL_UNLOCKING.md` §0 blocker 3.

Transaction shape: reserve → caller-copy → exact-waiter claim → record `Consumed` →
single enqueue. Race outcomes (deterministic, hosted):

* **Reply vs caller exit** — reserve → caller `mark_task_dead` → commit ⇒ `commit=GoneDead`;
  stale authority restored 0, caller wakes 0, record left `Reserved` 0, reply alias usable 0.
* **Request vs server exit** — claim server waiter → server `mark_task_dead` → commit ⇒
  `commit=GoneDead`; cap minted into replacement CNode 0, reply-record leak 0, server wake 0.

**Achieved-invariant seal (Stage 199A2A):**

```
STAGE_199A2A_INCARNATION_SAFE_REPLY_RECORD_SEAL numeric_tid_only_authority=0 request_copy_before_record_reserve=1 reply_claim_before_source_copy=0 leaked_reply_records_on_fault=0 duplicate_replies=0 duplicate_wakes=0 result=ok
```

**Honestly deferred seal — the broad-lock payload copy was NOT removed.** Preserved
verbatim because it records a still-open blocker:

```
STAGE_199_IPCCALL_REPLY_OFFLOCK_SEAL request_copy_under_lock=1 reply_copy_under_lock=1 request_copy_before_record_reserve=1 reply_claim_before_source_copy=0 numeric_tid_only_authority=0 duplicate_replies=0 duplicate_wakes=0 leaked_reply_records=0 result=deferred reason=broad_lock_payload_copy_needs_pre_global_lock_split_seam_which_is_hosted_disabled_and_block_dispatch_switch_required
```

Two source-grounded reasons, both still true:

1. The only way to copy user memory off the broad `&mut KernelState` is the
   pre-global-lock split seam, whose copy helper `copy_from_user_asid_split_read` is
   `#[cfg(not(feature = "hosted-dev"))]`-only — the `hosted-dev` stubs return `None`.
   An off-lock copy for NR 6 / NR 7 therefore cannot be exercised, let alone proven,
   in a hosted test.
2. NR 6 / NR 7 block the caller and drive a queue-advancing dispatch — exactly the
   `switch_required` case the codebase already defers for `FutexWait`
   (`GLOBAL_LOCK_RETIRE_CLASS_DEFERRED class=FutexWait
   reason=block_dispatch_switch_required_needs_global_lock`).

**Live evidence (x86_64, SMP=2, all knob-gated):**
`STAGE_199_X86_DIRECT_IPC_FINAL_SEAL functional_smp1=1 ap_dispatch_smp2=1
cross_cpu_request_smp2=1 cross_cpu_reply_smp2=1 request_user_consumed=1
reply_user_consumed=1 trap_depth_errors=0 wrong_current_task=0 duplicate_replies=0
duplicate_wakes=0 overwrite_fuse_trips=0 result=ok`. A duplicate NR 7 through the
consumed reply cap is refused: `IPCREPLY_DIRECT_SMP_DUPLICATE_REFUSED
reason=consumed_barrier reply_copies=1 caller_wakes=1 ipis=1`.

### 8.4 Reply timeout — terminal ownership and the three-architecture matrix

**Terminal ownership (Stage 200A).** Reply, timeout and peer-death compete for a single
terminal claim on the reply slot. The winner is recorded once; the loser observes the
terminal state and takes no action. Terminal state is generation-bearing and integrates
with the existing reply reservation, so a slot/generation reuse cannot resurrect a stale
claim.

**Deadline tokens (Stage 200B).** Deadlines live in a generation-bearing token store;
arm / fire / cancel are idempotent against slot and generation reuse. Reply-wins
disarms the deadline via `disarm_deadline_after_terminal_completion`; timeout-wins
rejects the late reply. `late_reply_successes=0`, `late_timeout_claims=0`.

**Completion transaction (Stage 200C).** The completion runs as a narrow transaction:
`IPC_REPLY_TIMEOUT_LOCK_STATUS … completion_transaction_narrow=1`. On x86_64 the
deadline **scan** is also off the broad lock (`scan_broad_lock=0`,
`GLOBAL_LOCK_RETIRE_CLASS_DONE arch=x86_64 class=IpcReplyTimeout result=ok`); on
AArch64 and RISC-V the scan is still `scan_broad_lock=1`, and the broad-lock fallback
`run_reply_timeout_completion_locked` (`src/runtime.rs:3725`) survives.

**Three-architecture live matrix — 6/6 cells earned.**
`STAGE_200_IPC_REPLY_TIMEOUT_MATRIX_SEAL` (commit `72a4ebf`,
`scripts/qemu-ipc-reply-timeout-matrix-smoke.sh`) freezes timeout-wins and reply-wins on
x86_64, AArch64 and RISC-V from one clean exact commit:

* **Architecture-local selector decoding.** Slot-5 scenario pairs overlap (AArch64 8/9,
  RISC-V 9/10, x86_64 10/11), so a number alone never identifies a scenario.
  `yarm_ipc_abi::ipc_reply_timeout_abi` owns one typed decoder
  (`IpcReplyTimeoutScenario`, `ipc_reply_timeout_scenario_for_current_arch`) whose
  current-arch base is `cfg`-selected, plus the matching encoder the kernel uses to
  publish slot 5. A selector belonging only to another architecture decodes to `None`,
  never to the wrong scenario.
* **Per-cell evidence.** Reply-wins additionally proves a duplicate NR 7 through the
  consumed reply cap is rejected (`duplicate_reply=rejected`). RISC-V timeout-wins
  proves its return chain with three independently observed values of `a0`:
  `RISCV_BLOCKED_RETURN_PUBLISHED` (stored TCB lanes) →
  `RISCV_BLOCKED_SYSCALL_COMPLETION_DELIVERED` (final sret frame) →
  `USER_RT_RECV_AFTER_SYSCALL` (first userspace observation), all required to be 9, in
  that order.
* **Single-boot proof.** A one-shot `YARM_BOOT_INSTANCE` marker carries a per-boot nonce
  read from the architecture's free-running counter. Runners assert one QEMU launch, one
  firmware banner, one kernel entry, one boot completion, and exactly one **distinct**
  nonce — the last is what separates one boot from two that produced identical-looking
  lines.

### 8.5 Server death (`ServerDies`) — mechanism landed, zero live cells

The server-death terminal mechanism and its deferred post-lock completion are landed and
hosted-proven (`drain_server_death_post_work`, `src/arch/trap_entry.rs:1129`). The
liveness foundation defines **nine transition classes**, **fifteen hard-fail literals**,
**twenty-four deterministic races** and **nine wiring guards**
(`src/kernel/boot/mod.rs:3985`–`4152`).

**No ServerDies live cell has been earned on any architecture.** Four live attempts,
none sealed. Two defects were found live:

1. **Restore-owner staleness (fixed, hosted-only).** x86_64 resolves the restore owner
   **in-lock**, strictly before the post-lock drains — and the drains are exactly where
   wakes are published. The server-death drain made a caller runnable and enqueued it;
   the epilogue committed the earlier `owner=idle` decision anyway; the CPU halted
   holding an idle frame while a runnable task existed, re-idling on every tick until the
   boot timed out. The violated invariant: *a restore-owner decision taken before the
   post-lock drains must be re-validated after them.* AArch64 and RISC-V consume the
   disposition **after** the drains, so they never had this gap.
   Fixed by `revalidate_idle_owner_after_drains` (`src/runtime.rs:665`, wired at
   `src/arch/x86_64/descriptor_tables.rs:1324`) with the typed outcome:

   ```rust
   enum OwnerRevalidation { Idle, Replacement(u64), RestoreFailed { tid: u64, rolled_back: bool } }
   enum OwnerCommit       { Idle, Replacement(u64), FailClosed(u64) }
   ```

   Only `RestoreFailed { rolled_back: false }` maps to `FailClosed`, which takes the
   existing fatal architecture path rather than a second policy. **This fix has never run
   in QEMU.** The `FailClosed` arm is a currently-unreachable backstop.

2. **`LINK_LEAK created=54 detached=1 result=fail` — RESOLVED (Stage 199D increment).**
   It was never a resource leak: the ordinary reply path does close its links, through
   `finalize_server_reply_link_for_record`. One pair of counters was being asked to answer
   two different questions and could answer neither. `LinkCreated` was recorded by
   `register_server_reply_link` for **every** bound `IpcCall` in the system; `LinkDetached`
   only by `take_server_reply_link`, the exit path; and the ordinary terminal close
   (`detach_server_reply_link_exact`) recorded **nothing at all**, so the pair was not even
   a valid global leak invariant. `audit_success_path` then compared a system-wide creation
   count against one death's detach count and additionally demanded every class equal 1 —
   true only when the direct transaction was the sole link creator and the counters were
   reset per hosted case. `reset_instance()` had no live caller, so a real boot accumulated
   from boot.

   The two questions are now separated.

   **Tier 1 — system-wide link-lifecycle totals** (`links_created` / `links_closed`).
   Incremented by every genuine installation and by every genuine removal at **both**
   closing edges. This is the real reverse-link leak invariant, and it is what the
   `IPC_SERVER_DEATH_LINK_LEAK` literal now compares:
   `IPC_SERVER_DEATH_LINK_LEAK created=<n> closed=<m> scope=system result=fail`. A link
   created anywhere and never closed still fails the audit.

   **Tier 2 — the nine-vector, scoped to exactly one armed ServerDies transaction**,
   identified by the reply record `{index, generation}` it owns. Unrelated earlier or later
   calls carry a different record identity and cannot move it, so the expectation is
   `LinkCreated = 1` and `LinkDetached = 1` regardless of how much unrelated IPC the boot
   performs.

   The scope is armed at `register_reply_receive_deadline` — the point at which the
   transaction first becomes identifiable, and the same site that already records the
   ServerDies stale token. The reverse link is installed earlier, when the reply record is
   created, so the creation edge cannot scope itself; instead the arm **observes live
   state**, resolving the record's bound replier and reading its TCB link back
   (`IPC_SERVER_DEATH_SCOPE_ARMED … link_present=<0|1>`). That keeps `LinkCreated` a
   genuine observation rather than an inference from the later detach: an armed record that
   owns no reverse link leaves it at 0 and fails the audit, which is exactly the defect
   Stage 200D-2B1D-x86 hit live (`DEFERRED_RESERVED` reached, `LINK_CAPTURED` absent).

   Fail-closed behaviour is preserved throughout: a second close of the armed record leaves
   the class visibly `>1`; a close for a different record while armed is reported
   (`IPC_SERVER_DEATH_FOREIGN_LINK_CLOSE … counted=0`) and not counted; a stale record
   generation or stale server incarnation detaches nothing and counts nothing; a **losing**
   terminal path (reply wins) closes the armed link so `LinkDetached = 1` while
   `PeerDeathWinner = 0`, and the existing record-leak literal fires; and an unarmed
   instance fails outright (`IPC_SERVER_DEATH_SCOPE_UNARMED`). A second, different arm is
   refused (`IPC_SERVER_DEATH_SCOPE_CONFLICT`), so two overlapping scenarios can never
   share a vector.

   Ten focused hosted cases pin this (`d01`–`d10`), including the original reproduction
   with unrelated links created on both sides of the armed transaction.

3. **First ServerDies live cell — x86_64, EARNED.** Historical seal name
   `STAGE_200D2B1C_X86_64_SERVER_DIES_SEAL`; canonically a **Stage 199D server-crash-cleanup
   increment** (it also exercises the reply-object-cleanup element canonical 202D owns).
   Exact commit `f5669cb55325ac58aba6a15207a89c95ad8cad3d`, tree
   `e2fd0b5c7a82dc6c8c422d5c6db242473533a9a6`, one fresh boot, clean tree frozen and
   re-checked after every phase.

   ```
   STAGE_200D2B1C_X86_64_SERVER_DIES_SEAL arch=x86_64
     sha=f5669cb55325ac58aba6a15207a89c95ad8cad3d
     tree=e2fd0b5c7a82dc6c8c422d5c6db242473533a9a6
     live_cells=1 caller_wakes=1 peer_death_winners=1
     exit_returns=0 feature_off_oracle_literals=0 result=ok
   ```

   Live evidence for the accounting model, both tiers:

   * **Scoped vector `[1, 1, 1, 1, 1, 1, 1, 1, 1]`** with `result_before_enqueue=1` —
     `IPC_SERVER_DEATH_TRANSITION_AUDIT`. All nine transitions once, in order.
   * **Quiescent system balance `created=54 closed=54 live_links=0`** —
     `IPC_SERVER_DEATH_LINK_BALANCE_QUIESCENT … scope=system result=ok`. **54 is the exact
     count that used to be reported as the leak** (`created=54 detached=1 result=fail`): the
     links were always being closed, the ordinary terminal path simply never counted its
     closes.
   * Scope armed by observation, not inference — `IPC_SERVER_DEATH_SCOPE_ARMED
     record_index=1 record_generation=17 server_tid=10008 server_asid=1 link_present=1`.
   * **Owner revalidation executed for the first time in QEMU** —
     `EXIT_TASK_OWNER_REVALIDATED arch=x86_64 cpu=0 prepared=idle committed=replacement
     next_tid=1 advances=1 broad_lock=0 result=ok`, and the **replacement return** is
     correct: `EXIT_TASK_COMMON_EPILOGUE_OWNER … owner=replacement clears=1
     frame_committed=1`. This closed the Stage 200D-2B1D4 hang, in which the epilogue
     committed a stale `owner=idle` decision taken before the drains published the wake.
   * `IPC_SERVER_DEATH_TERMINAL_CLAIM terminal=PeerDeath result=won` →
     `IPC_SERVER_DEATH_USER_VALIDATED result=ServerDied code=10 continuations=1`;
     `reply_aliases_invalid=1 reply_copies=0`; survivor and health attested
     (`SURVIVOR_PROGRESS_OK … yields=64`, `SYSTEM_HEALTH_OK`).
   * Zero `result=fail` in the whole 14215-line log; all eighteen forbidden markers absent;
     one boot banner; `caller_wakes=1`, `peer_death_winners=1`.

   **This is one cell on one architecture.** AArch64 and RISC-V ServerDies cells remain
   unearned, and canonical 199D is not sealed.

### 8.6 Preserved contracts from the deleted stage reports

Facts that existed only in per-stage files and have no other home.

**Ordinary-cap transfer is COPY / DELEGATION, not move.** The source capability is
recorded only as a delegation-tree **parent edge** and is **never revoked**; the
destination rights **equal** the source rights (no attenuation). The delivery layer
resolves the full freshly-minted capability
(`resolved_capability_split(receiver_cnode, cap)`), compares the full `CapObject` for
identity, and only then attests destination rights against the canonical transfer result.
Live attestation, direct and queued, on all three architectures:
`IPC_ORDINARY_CAP_RIGHTS receiver_tid=<t> dst_rights=Some(<r>) expected_rights=<r>
rights_ok=1 object_endpoint=1 reply_object=0 generation=<g>` and
`IPCSEND_ORDINARY_CAP_RIGHTS_OK arch=<a> class=<class> source_semantics=copy …`.

**Reply-delivery ordering is fixed and load-bearing.** Under the internal
`SpinLock<KernelState>` a delivery copies the reply bytes, **then** transitions the record
`Reserved → Consumed`, **then** — strictly last and non-fallibly — enqueues the caller:

```
reply bytes copied → record Consumed → scheduler enqueue → resumed caller observes
    reply bytes AND a Consumed (non-invokable) record
```

Only the reservation **owner** may consume or release; an alias fails closed. The caller
cannot dispatch before **both** the reply bytes and the `Consumed` barrier are visible;
the enqueue publishes the completed wake state to whichever CPU dispatches.

**The direct-IPC acknowledgement store is bounded, endpoint-indexed, generation-bearing
and multi-pair** (Stage 199D; `src/kernel/direct_ack_store.rs`). It replaces the former
single-outstanding-pair slot with the store the Stage 199A2D1 race model specified.
`ipccall_direct_ack` and `ipcreply_direct_ack` are now endpoint-keyed views over one
`DirectAckStore` instance each; neither holds any synchronisation of its own.

*Model.* A fixed array of `DIRECT_ACK_STORE_CAPACITY` slots — no allocation, no unbounded
growth. Each slot runs `Vacant → Reserved → Committed → Consumed`, with `cancel`
(`Reserved → Vacant`) and `restore` (`Consumed → Committed`, same publication only).

* **reserve** binds one slot to one `(endpoint_index, endpoint_generation)` pair and one
  waiter incarnation `{tid, asid}`. It publishes nothing an observer can consume, and it
  is the ONLY refusal point — capacity is refused here, **before** any irreversible
  publication, so a refusal costs nothing to unwind.
* **commit** is the single irreversible publication. It consumes the reservation token by
  value (so one reservation commits at most once) and requires the committed fields to
  name exactly the endpoint and waiter incarnation the reservation was taken for.
* **consume** is the exactly-once ownership transfer, keyed by the EXACT endpoint
  incarnation and optionally by the exact waiter incarnation. Absent, stale-generation,
  foreign-waiter, not-yet-committed and already-consumed attempts are each refused
  fail-closed, counted separately, and mutate nothing.
* **cancel** returns an uncommitted reservation to `Vacant` with every identity wiped —
  a rollback that leaks neither a slot nor a waiter.

*Identity and staleness.* Each slot carries a per-slot generation bumped on every entry
into `Reserved`, so a reservation token that outlived its slot can neither commit nor
cancel someone else's pair. A recycled endpoint slot (same index, newer generation) and a
recycled thread id in another address space are both DIFFERENT incarnations and are
refused.

*Fail-closed refusals.* The former overwrite fuse survives as the refusal of a SECOND LIVE
pair on the SAME endpoint: the already-published acknowledgement is preserved untouched and
`IPCCALL_DIRECT_ACK_OVERWRITE_FUSE` / `IPCREPLY_DIRECT_ACK_OVERWRITE_FUSE` is marked
(`overwrite_fuse_count()`, still 0 in the sealed flow). Capacity exhaustion marks
`IPCCALL_DIRECT_ACK_CAPACITY_REFUSED` / `IPCREPLY_DIRECT_ACK_CAPACITY_REFUSED`. **Hosted
builds keep last-writer-wins** in the `publish` convenience wrapper, because the wiring
fixtures share the process-global stores.

*Concurrency.* Commit publishes the slot state with `Release` after the fields; consume is
an `AcqRel`/`Acquire` compare-exchange; readers `Acquire` the state first. The endpoint
uniqueness decision and the slot allocation are taken together under a leaf admission
guard, because they touch different words and no CAS ordering alone can make them one
decision; every other operation is lock-free. Deterministic hosted races cover two and
`DIRECT_ACK_STORE_CAPACITY` simultaneous pairs, contended consumption, capacity
exhaustion, same-endpoint reservation, stale/foreign consumption, and reserve→cancel
rollback (`stage199d_multi_pair_races`).

**Scope.** This lifts the ack store's own one-pair limit. It does NOT widen who may use
the off-lock NR6/NR7 path: the proof gate and the oracle endpoint confinement are
unchanged, and no production default was flipped.

### 8.6.1 The canonical receiver-visible delivery projection

A sender frames a message one way; a receiver observes another. `ipc_send` / `ipc_call`
prepend a 2-byte little-endian **application opcode** to the payload, because the kernel ABI
carries no opcode lane — so the kernel must un-frame it and report the application opcode
through the recv-v2 metadata instead. Userspace decodes **exclusively** from that metadata
(`ipc_recv_v2` takes `opcode = meta.opcode` and `payload[..meta.payload_len]`), so getting
the projection wrong does not fail loudly: it hands the receiver a payload shifted by two
bytes and an opcode of 0.

`src/kernel/syscall/ipc_recv_core.rs` holds the **single canonical rule**:

* `RecvDelivery` — the receiver-visible projection: `app_opcode`, `app_payload`,
  `stripped_prefix`, `raw_flags`, `sender_tid`.
* `project_recv_delivery(&Message)` / `project_recv_delivery_parts(opcode, flags, sender,
  raw)` — the projection itself; the `_parts` form serves producers that have not
  materialized a `Message` (the off-lock direct NR6 transaction).
* `should_strip_inline_opcode_prefix_parts` — the framing predicate.
  `ipc_abi::should_strip_inline_opcode_prefix` delegates to it, so the header predicate and
  the payload projection cannot drift apart.
* `encode_blocked_waiter_meta` — the blocked-waiter metadata encoder (`status` and
  `msg_flags` are 0), shared by all three blocked-waiter producers.
* `RecvDelivery::reply_cap_recv_meta_flags` — the reply-cap `recv_meta_flags` word.
  `FLAG_CAP_TRANSFER_PLAIN` deliberately does not set it; only `FLAG_REPLY_CAP` denotes a
  reply cap.

**Malformed / too-short disposition.** The prefix is stripped only when the sender framed
one AND the raw payload is at least 2 bytes. A framed message with a shorter payload has no
prefix to read, so the projection falls back to the sender's own `opcode` and the verbatim
payload rather than fabricating an opcode from a truncated read.
`RecvDelivery::inline_prefix_malformed()` names that case. This is the historical behaviour
of every legacy site and is part of the frozen contract — it must not be turned into a
rejection.

**Producers that project through it:** the four blocked-waiter completions in `syscall.rs`,
the immediate full-recv path in `syscall/ipc.rs`, the deferred reply-cap producer, and the
off-lock direct NR6 transaction.

**Stage 199D conformance record.** The direct NR6 transaction previously delivered the raw
wire frame and reported `OPCODE_INLINE` with the unstripped length — the oracle's contract,
not the production one, and the oracle server reparsed the prefix itself so nothing caught
it. It now projects the header words it *would* have framed
(`OPCODE_INLINE` + `FLAG_REPLY_CAP`), copies `delivery.app_payload`, and encodes through the
shared blocked-waiter encoder, making its delivery byte-identical to the legacy one. The
oracle server was rewritten to consume the ordinary production `ipc_recv_v2` contract with
no manual prefix reparse.

Proved by `stage199d_delivery_projection_differential`: the same message fed through BOTH
deliveries — a real `IpcCall` trap for the legacy side, `drain_direct_request_post_work` for
the direct side — with every receiver-visible field compared (`status`, `opcode`, `flags`,
`payload_len`, `cap_id`, `recv_meta_flags`, `sender_tid`), the payload bytes read back from
the receiver's own address space, and the reply-cap identity. Cases: empty application data,
nonzero opcode, zero opcode, the maximum framed inline payload (126 data bytes in a 128-byte
frame), and the malformed too-short prefix.

**The NR7 reply direction was already conforming** — reply messages carry no opcode prefix,
so its `OPCODE_INLINE`/verbatim encoding already matched `Message::new`.

#### Replacement live seal (current)

The NR6/NR7 direct round trip has been re-earned twice: once for delivery conformance
(HARD-STOP A) and again for the successful-return ABI (HARD-STOP C, which changed the NR6
`ret2` lane). The seal below is the current one.

| Field | Value |
|---|---|
| Seal | `STAGE_199_IPCCALL_REPLY_DIRECT_LIVE_SEAL arch=x86_64 classes=2 live_cells=2 duplicate_replies=0 duplicate_wakes=0 result=ok` |
| Exact commit | `a4bb63e3e83e93ecc3e9e33582e493c8b37c33fe` |
| Exact tree | `2f0fddddfccd2b5018c761a32967804d8f64ea95` |
| Runner | `scripts/qemu-ipccall-reply-direct-x86_64-smoke.sh`, QEMU 8.2.2 TCG, `-smp 1`, `yarm.x86_64_ipccall_direct_oracle=1` |
| Supersedes | `458bb3d4` (delivery conformance, pre-`ret2`-parity) and `2c07ac96` (pre-conformance NR6 delivery) |

**Return-lane parity attested live** — the successful NR6 call returned the legacy
transfer-cap sentinel, not 0:

```
IPCCALL_DIRECT_ORACLE_CLIENT_CALL_RET2 ret2=18446744073709551615
    expected=18446744073709551615 ret2_ok=1 result=ok
```

`18446744073709551615` is `u64::MAX` = `SYSCALL_NO_TRANSFER_CAP`. The round-trip completion
is gated on this attestation, and the runner requires the marker with that exact value.

Conformance evidence from that boot log — the two numbers that were wrong before:

```
IPCCALL_DIRECT_ORACLE_SERVER_RECV opcode=1543 opcode_ok=1 data_ok=1 plen=8 reply_cap=1114117 reply_cap_ok=1
```

`opcode=1543` is `0x0607`, the **application** opcode (it was `0` before the fix), and
`plen=8` is the **stripped** application length (it was `10`, the framed length). The
`framed_ok=` marker of the old reparsing server is absent from the log entirely. Both kernel
classes and the userspace completion appear exactly once:

```
IPCCALL_DIRECT_REQUEST_OK arch=x86_64 source_copy_offlock=1 reply_cap=1 server_wakes=1
IPCREPLY_DIRECT_OK       arch=x86_64 source_copy_offlock=1 caller_wakes=1 one_shot=1
X86_IPCREPLY_DIRECT_SEND attempts=1 early_retries=0 result=ok
X86_IPCCALL_DIRECT_ROUNDTRIP_DONE request_ok=1 reply_ok=1 duplicate_reply=rejected
    server_wakes=1 caller_wakes=1 client_continuations=1 server_continuations=1 result=ok
YARM_BOOT_OK present_cpus=1 present_bitmap=0x1 online_cpus=1
```

The seal covers the NR6/NR7 **oracle-confined** round trip only. It is **not** a Stage 199D
stage seal, and no production default was flipped.

#### A receive into the caller's own memory is one step (VM-COPYOUT2)

An NR 2 or NR 5 that finds a message takes it, makes its capability or reply record, and writes metadata and payload in
one hold of ranks 3 to 6 (`src/kernel/boot/recv_commit.rs`). Pages that a fork shares get their private copies before
that, with no lock held, and the endpoint is looked at again afterwards. So a message leaves the queue only when its output
can be written, when the caller's arguments are bad, or when its capability cannot be made.

**A sender that goes on has not been received.** Three things are easily taken for one another. A waiting sender (NR 1 or NR 6)
*completes* when its message gets a place in the queue. The message is *received* when a receiver takes it, maybe much later,
maybe never. A call is *answered* when the receiver uses the reply capability. The marker `phase=after_commit` says that the
kernel went to wake a sender. It does not even say that this succeeded: `U6_SEND_COMPLETION_PUBLISHED` and the port's own
resumption line do. The full-endpoint witness checks each of these for itself (VM-COPYOUT2A).

| The call ends with | Message | Sender that was waiting for room | Capability |
|---|---|---|---|
| delivery | taken once | its message moved up, woken once, after the step | one, named in the metadata |
| a page could not be prepared, or the endpoint is gone | stays, same place | still waits | none |
| its capability cannot be made | taken | moved up, woken | none |
| its capability finds no slot, and a private page that *this call* made has taken one | stays, same place | still waits | none |
| a page has to be prepared, and fewer than two slots are free for a message with a capability | stays, same place | still waits | none |
| bad metadata pointer, or short buffer | taken | moved up, woken | none |
| bad payload pointer | taken | moved up, woken | kept |

The wake comes *after* the output and before the call returns. It used to come between the take and the copy, which left a
gap in which a fork could share the pages again. The rule behind it stands and is now kept on every row: a sender whose message was
accepted is woken whatever becomes of the message before it. Before, a capability that could not be made left that sender asleep.

Not on this path: a receive that parked and is completed by its sender (the next section), a shared-region message,
NR 30, and a receiver without user memory. The last three keep their order, wake first.

#### A delivery into a receiver that sleeps is one step (VM-COPYOUT3)

NR 1, NR 6, NR 7 and the kernel's own fault report can all find a receiver asleep in NR 2 or NR 5. Then the *deliverer* writes to the
receiver's memory, usually in another process (`src/kernel/boot/parked_delivery.rs`).

**Who owns the sleeping receive.** Two records, with different jobs:

| Record | Says | Written | Ends |
|---|---|---|---|
| the claim, `claimed_recv_generation` in the receiver's TCB | one delivery is working on this wait | rank 2, with rank 3 inside, together with taking the saved state | the receive is completed, or given back as it was |
| the endpoint's waiter record `{tid, asid, wait generation}` | the wait has not ended | when the receive parks | removed once, at rank 3, by whichever ends the wait: this delivery, an exit, a reply deadline, a server's death, the end of the endpoint |

The claim keeps others off: a second delivery, a wake for queued work, and the receive's own deadline, which stays armed and is looked
at again if the claim is given back. It is written down. Before, it was inferred from a missing saved state, and an NR 2 without
metadata, which saves none, always looked claimed. The waiter record decides who won. It is found, the output is written and it is
removed in one hold of ranks 3 to 6. An old delivery cannot reach a later wait, because its generation differs.

**What the parties are told.**

| The delivery finds | Message | Sender | Receiver |
|---|---|---|---|
| everything ready | delivered: capability, payload, metadata together | success | its one call returns with it |
| a page or a slot that cannot be had now | queued, once | success | `WouldBlock`; receives it from the queue |
| no saved state (NR 2 without metadata) | queued, once | success | the same |
| the receive ended meanwhile, or another delivery has it | queued, or offered to the next receiver | success, or as the queue answers | – |
| memory that is none, a buffer too short, a capability that is no longer good | not accepted | the error | sleeps on, in the same wait with the same deadline |
| no place in the receiver's run queue | not accepted | `WouldBlock` | sleeps on |

*Earliest step that cannot be undone:* the hold that writes. Everything before it is given back: the place in the run queue, the claim,
the reply record and the acknowledgement of a direct route. Everything after it cannot fail, and the message is never given
back. The receiver becomes runnable last, once a reply's record and terminal are settled.

A message that arrives while the receive is claimed is queued and leaves the wake to the claimant. A claimant that gives the
receive back therefore looks at the queue and wakes the receiver itself.

NR 7 with a capability used to be left for the end of the replier's trap, and on x86_64 and AArch64 nothing ran it there. It is now delivered
in the call, like the rest. Only shared regions still use that deferred step.

#### A message queued beside a sleeping receiver wakes that wait, once (VM-COPYOUT3A)

When the message goes on the queue instead, `src/kernel/boot/queued_wake.rs` tells the receiver. It is the only owner of that wake, for NR 1, NR 6, NR 7, the
kernel's fault and revoke reports, and a claimant that gives the receive back.

- *One wait.* The wake names the waiter record it saw: thread, address space, wait generation. It ends that wait in one hold if the record is still there and nobody has
  claimed the receive. A deadline, an exit or the end of the endpoint that comes first removes the record, and the wake does nothing. A later wait of the same thread
  has another generation.
- *A place first.* The slot in the run queue is promised before the wait ends. With no slot the wait goes on as it was, its deadline too, and the wake is owed to it in
  the TCB. The deadline scan pays it when there is room. An accepted message therefore always has a receiver that is asleep, owed a wake, or queued to run.
- *Order.* A receive cannot be claimed while messages are queued at its endpoint, so no delivery passes them.
- *The message is the endpoint's.* It keeps its place, its rights and its envelope. Another receiver may take it before the woken one asks again.
- *A queued reply* settles its call in the hold that queues it. The reply deadline and the server's death come before that, and the reply is refused, or do nothing.
- *The direct routes of NR 6 and NR 7* are promised the receiver's place before they write anything. Without one, NR 6 answers `WouldBlock` and has used nothing; NR 7
  queues the reply, and the caller is owed its wake.

### 8.6.2 The direct-transaction disposition contract

Every direct NR6/NR7 outcome is classified, never discarded. `src/kernel/direct_disposition.rs`
maps each transaction result onto exactly one of:

* **`Completed`** — keep the existing successful frame encoding;
* **`DeclinedBeforeMutation`** — nothing was delivered and nothing observable was left
  behind, so the split helper returns `None` and the legacy path runs;
* **`Failed(SyscallError)`** — the legacy path must NOT run; the canonical error is encoded
  with `frame.set_err(err.code())`, byte-for-byte how the global-lock handler encodes a
  `SyscallError`.

The mapping is pure and **exhaustive with no wildcard arm**, so a new error variant is a
compile error until its disposition is decided. Fallback is admissible only when all six of
these hold of the state the transaction leaves: no reply record reserved or committed, no
capability minted or installed, no user payload/meta copied, no waiter or run-queue change,
no acknowledgement committed as a delivery, no wake published. Any *attempted* user copy
disqualifies fallback — a faulted copy may have written a prefix of its bytes.

Past the publication line — the endpoint waiter claimed, the request bytes in the receiver's
address space, or the receiver committed `Runnable` — every variant is `Failed`
unconditionally, because running legacy afterwards would deliver the same message twice.

The reply direction's `WaiterLost` was split into `WaiterLost` (the pre-reserve, pre-copy
check — fallback-safe) and `WaiterLostAfterCopy` (the claim, which runs after both copies
have landed — never a fallback), because one variant cannot carry two post-states.

Full per-variant tables, the legacy equivalent of each, and the cases where honest parity
does not exist are in `doc/KERNEL_UNLOCK_AUDIT.md` §6.1.2.

### 8.6.3 The successful-return lane contract

Legacy `handle_ipc_call` **and** `handle_ipc_reply` both end their success path with

```text
frame.set_ok(0, 0, 0);
encode_transfer_cap_ret(frame, None)?;   // → set_ret2(SYSCALL_NO_TRANSFER_CAP)
```

so a successful NR6 or NR7 returns `error = 0`, `ret0 = 0`, `ret1 = 0`,
`ret2 = SYSCALL_NO_TRANSFER_CAP` (`u64::MAX`) — *not* zero. The direct path wrote
`set_ok(0, 0, 0)` alone, leaving `ret2 = 0`: a silent divergence on the **successful** path,
in both directions (the NR7 audit did not confirm the prior assumption that it already
matched).

`direct_disposition::apply_direct_disposition` is now the single frame-encoding site for both
directions:

* **Completed** → `set_ok(0, 0, SYSCALL_NO_TRANSFER_CAP as usize)`, taking the sentinel from
  the same constant `encode_transfer_cap_ret` writes rather than duplicating the literal;
* **Failed** → `set_err`, which zeroes `ret0`/`ret1`/`ret2` before setting the code, so a
  failure can never leave a stale success value in any lane — including the sentinel;
* **DeclinedBeforeMutation** → nothing is written; the legacy fallback gets a pristine frame,
  arguments and syscall number included.

Neither split helper writes a return lane after the drain. Proved by
`stage199d_delivery_projection_differential::injection`: a successful legacy `IpcCall` trap
supplies the empirical lane baseline and every lane is compared against the production
encoder's output (fed a poisoned frame first, so parity cannot be an accident of zeroes); the
shared legacy encoding is pinned at source level for both handlers; every `Failed` arm is
asserted to clear all three lanes starting from a full success frame; and a decline is
asserted to modify nothing. Attested live — see the seal above.

The endpoint confinement remains load-bearing for scope, and the proof gate remains
proof-only; no production default has been flipped. See `doc/KERNEL_UNLOCK_AUDIT.md` §6.1.

### 8.6.4 Direct-IPC eligibility and observability

**Eligibility** (`src/kernel/direct_eligibility.rs`) is one pure, exhaustive classification
over facts the call site gathers — no wildcard arm, so a new decline reason cannot be added
without deciding what it means.

NR6 is eligible only when the send cap resolves **with `SEND` rights**, names an `Endpoint`,
the endpoint **incarnation is current** (slot occupied and generation matched), the mode is
`Buffered`, and the message shape is one the transaction supports. **`Synchronous` endpoints
decline before any mutation** and fall through to the legacy rendezvous path — the direct
transaction claims a waiter and delivers straight into the receiver's address space, and does
not reproduce the scheduling-level rendezvous. The mode check runs *before* the confinement
check, so the decline stays meaningful once the confinement is eventually removed.

NR7 eligibility is tied to a live one-shot `Reply` object and its exact caller /
reply-endpoint incarnation, with **no `EndpointMode` requirement**: NR7 does not send to an
endpoint, so the endpoint's queueing discipline never applies. The facts type has no place to
express a mode, and a test pins that the classifier never mentions one.

**Counters** (`src/kernel/direct_ipc_counters.rs`) are per-direction and observational —
relaxed atomics incremented after a decision is already made, never read back into one. The
terminal-bucket invariant is:

```text
attempts = declined_preflight        (ineligible)
         + declined_pre_transaction  (eligible, but no ack / copy fault / no snapshot)
         + completed
         + failed (Σ failed_by_error_code)
         + legacy_fallback_after_decline
```

with `eligible = attempts - declined_preflight` and `declined_ineligible_mode` the
`Synchronous` subset of the preflight declines. An attempt that is refused at the preflight has
that as its one terminal, whichever error the caller gets: the error is on the frame and in
`IPCREPLY_DIRECT_REFUSED_PRE_LOCK`, never also in `failed` (IPC-ACCOUNT1). `failed`, and its
histogram by error code, holds eligible attempts only. The acknowledgement store reports
reserve/restore/commit/consume/release/cancel, live occupancy, an occupancy high-watermark bounded by
`DIRECT_ACK_STORE_CAPACITY`, and every fail-closed fuse (capacity refusal, overwrite fuse,
stale / foreign / duplicate / not-committed consumes).

The attestation is emitted from the existing off-lock `DebugLog` observation point — no new
emission site — and is bounded to **two latched samples per direction**: a `first` census as
soon as that direction is attempted at all (the only sample an ordinary confinement-declining
boot gets), and a `settled` sample once that direction produced a terminal beyond a preflight
decline. The latches are per-direction because a reply necessarily follows its request.

Observed on a live oracle boot:

```
IPC_DIRECT_PATH_COUNTERS phase=settled dir=nr6 attempts=55 eligible=1
    declined_ineligible_mode=0 declined_preflight=54 declined_pre_txn=0 completed=1
    failed=0 legacy_fallback=0 balanced=1
IPC_DIRECT_PATH_COUNTERS phase=settled dir=nr7 attempts=55 eligible=2
    declined_ineligible_mode=0 declined_preflight=53 declined_pre_txn=1 completed=1
    failed=0 legacy_fallback=0 balanced=1
IPC_DIRECT_ACK_COUNTERS phase=settled dir=nr6 reserve=1 commit=1 consume=1 cancel=0
    live=0 high_watermark=1 capacity=8
```

The 54/53 preflight declines are the ordinary service chain being turned away by the endpoint
confinement — exactly the census a production audit wants. The single NR7
`declined_pre_txn` is the oracle server's bounded pre-acknowledgement retry, and the one
`duplicate` fuse trip on the NR7 store is the oracle's deliberate duplicate-reply rejection.

**`declined_pre_transaction` exists because a live boot found it missing.** The first
attestation showed NR7 with `eligible=2` but only one terminal, `balanced=0`: eligible
attempts that stopped at the ack claim were reaching no bucket at all. The invariant caught a
real hole in its own model — the kind of thing only a real boot produces.

**Retirement-seal isolation model — Model 1, serialized master.**
`scripts/qemu-combined-retirement-seal.sh` runs the first-cohort (12), plain (6) and
ordinary-cap (6) seals **strictly sequentially** — one QEMU at a time — each with a unique
per-run `LOGDIR` and `ORACLE_RUN_ID`, so there is no CPU/memory starvation and no shared
log, artifact or socket contention. Audited shared resources: target dirs (per-arch,
fixed), QEMU serial (per-boot stdio, no sockets), oracle scratch logs (per-invocation
`ORACLE_SCRATCH_DIR`), timeout state (per inner script), manifests (per-arch).
`scripts/qemu-retirement-seal-isolation.sh` runs the combined seal 3× consecutively and
requires each cohort cell exactly once per run, no inner timeout (exit 124), and every
run's `COMBINED_RETIREMENT_SEAL result=ok`, emitting
`RETIREMENT_SEAL_ISOLATION serialized=1 repeated_runs=3 successful_runs=3
contaminated_runs=0 timeout_runs=0 result=ok`.

### 8.6.5 The x86_64 production-default enablement — HELD OFF

Every dependency on the proof oracle has been removed from admission, eligibility and
acknowledgement publication. The enablement is now a single expression:

```rust
// src/kernel/boot/mod.rs
pub const fn ipccall_direct_production_enabled() -> bool { false }
//                                                        ^^^^^ → cfg!(target_arch = "x86_64")
```

It is **deliberately not flipped**. The flip was implemented, built and run on a normal
feature-off x86_64 boot (no direct-IPC oracle knob), and hard-stopped on a service-chain
regression. The A/B is exact — same tree, same artifacts, one constant:

| `ipccall_direct_production_enabled()` | `scripts/qemu-x86_64-core-smoke.sh` |
| --- | --- |
| `false` (held off) | `all 6 service entries present exactly once` |
| `cfg!(target_arch = "x86_64")` | 6 service entries **missing**, `PM_ELF_ZC_FAIL`, boot times out (status=124) |

Four defects, all masked until now by the oracle's endpoint confinement:

**1. Capability transfer is silently dropped — this is the one that breaks the boot.**
Legacy `ipc_reply` reads `SYSCALL_ARG_TRANSFER_CAP`, validates it and stashes a transfer
handle so the caller's `recv` installs the capability. The direct NR7 path
(`try_split_ipcreply_direct_into_frame`) reads only `CAP`/`PTR`/`LEN`; neither the
eligibility contract nor `ipccall_direct_txn` mentions a transferred capability anywhere.
A cap-bearing reply taken by the direct path therefore loses the capability. Live chain:

```
USER_LOG tid=3 msg=PM_VFS_REPLY_FULL op=25 len=12 transferred_cap=0
USER_LOG tid=3 msg=PM_ELF_ZC_FAIL image_id=7 reason=grant_ro_unsupported
USER_LOG tid=3 msg=PM_VFS_SPAWN_FAIL_DETAIL image_id=7 site=mo_create err=grant_ro_unsupported
```

VFS's read-only memory-object grant never reaches PM, so blkcache, virtio-blk and the
driver manager never spawn. **Fix direction:** the eligibility contract must decline any
reply carrying a transfer cap (mutation-free, falls through to legacy) — or the transaction
must reproduce the stash. Declining is the smaller, provable step.

**2. The acknowledgement store has no production release path.** A pair is published
whenever a task commits a blocking recv-v2, and cleared only by a direct delivery's
`consume`. Publication is driven by *blocking*; consumption is driven by *direct delivery* —
the two are not paired. Any recv satisfied by the legacy path, a timeout, or server death
orphans a `Committed` slot permanently. `release_endpoint_index` exists but has no
production caller; under confinement one endpoint published and always consumed, so the
gap never showed.

**3. Orphans trip the overwrite fuse.** Re-blocking on an endpoint that still holds an
orphan is refused as `EndpointAlreadyLive`: **17 trips on one short boot** (7
`IPCCALL_DIRECT_ACK_OVERWRITE_FUSE slot=server`, 10 `IPCREPLY_DIRECT_ACK_OVERWRITE_FUSE
slot=caller`).

**4. Capacity pressure is structural.** `DIRECT_ACK_STORE_CAPACITY` is 8, and a normal boot
keeps more than 8 servers blocked in recv-v2 at once. Once the store fills, publication is
refused and the direct path degrades to permanent legacy fallback with no signal but the
counter.

Blockers 2–4 are one defect's symptoms (an unpaired lifecycle). Blocker 1 is independent.

**The quiescent attestation is what caught this**, and it is retained. It fires once, from
the off-lock `DebugLog` point, only after `INIT_SPAWN_V5_REPLY_RECV_OK` establishes that the
service chain is healthy, and checks eleven invariants per direction: attempts equal all
terminal buckets; `completed > 0`; no confinement decline; no fallback after a terminal;
ack live occupancy zero; `reserve = commit + cancel`; `commit = consume`; high-watermark
within capacity; and every fuse clear. On the attempted flip it reported, correctly:

```
IPC_DIRECT_PRODUCTION_QUIESCENT dir=nr6 attempts=2 completed=1 failed=0 preflight=0
    pre_txn=1 fallback=0 not_admitted=0 terminals=1 eligibility=1 completed_gt0=1
    no_confinement=1 no_late_fallback=1 result=fail
IPC_DIRECT_PRODUCTION_ACK_QUIESCENT dir=nr6 reserve=4 commit=4 consume=1 cancel=0 live=3
    high_watermark=3 capacity=8 live_zero=0 reserve_resolves=1 commit_consumed=0
    watermark_ok=1 fuses_clear=0
IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL nr6_ok=0 nr7_ok=0 result=fail
```

The direction-level counters are healthy — `not_admitted=0` proves the confinement really
is gone, and `completed=1` proves ordinary feature-off production traffic took the direct
path. It is the **ack lifecycle** that fails: `commit=4 consume=1 live=3`.

**No production-default live seal is issued.** AArch64 and RISC-V are untouched and remain
proof-gated. The oracle regression (`live_cells=2 result=ok`) and the feature-off boot both
pass with the flip held off.

### 8.6.6 Transfer-cap safety and the authoritative acknowledgement lease

Blockers 1–3 of §8.6.5 are closed. Blocker 4 (capacity) remains, and the flip stays held off.

#### Transfer-cap safety (blocker 1)

`DirectReplyFacts` now carries `transfer_cap_present`, and
`DirectReplyEligibility::TransferCapUnsupported` declines a cap-bearing reply **before any
mutation**, falling through to the legacy path which does the transfer. Direct capability
transfer is still unimplemented; declining is the entire fix.

Three properties make this structural rather than careful:

* **One presence predicate.** `ipc_abi::transfer_cap_arg_present` is the single place the
  `SYSCALL_NO_TRANSFER_CAP` sentinel is tested, and the legacy `transfer_cap_arg` decode is
  built on it. So the direct contract and `ipc_reply` cannot disagree about what "cap-bearing"
  means — including the trap that a raw `0` **is** a capability id, not an absence.
* **The check precedes every capability resolution.** It runs before the reply object is
  resolved, so a cap-bearing reply never reaches an endpoint incarnation, an acknowledgement
  claim, a payload copy, or the transaction. Only the two checks that need no capability at all
  (payload length, requester availability) outrank it.
* **The transaction has no transfer machinery at all.** `ipccall_direct.rs` and
  `ipccall_direct_txn.rs` contain no `transfer_cap`, `stash_transfer_handle` or
  `validate_transfer_cap` — which is *why* the decline is necessary rather than merely prudent.

NR6 needs no equivalent: `IpcCall` **repurposes** the `SYSCALL_ARG_TRANSFER_CAP` slot for the
reply-endpoint receive capability, and the direct request path reads that slot the same way
`handle_ipc_call` does, so no capability transfer is in flight on the request side.

#### The acknowledgement lease is owned by the endpoint waiter lifecycle (blockers 2–3)

Publication was driven by *blocking* and consumption by *delivery*, and the two were never
paired. The lease now ends when its waiter is removed, for any reason.

`DirectAckStore::release(endpoint, waiter)` is the non-direct terminal edge. It adds a fourth
slot state, `Released` — terminal, spent, never consumed — and is exact in all four components
(endpoint index, endpoint generation, waiter TID, waiter ASID). Only `Released(seq)` mutates:
`Absent`, `StaleGeneration`, `ForeignWaiter`, `NotCommitted`, `AlreadyConsumed` and
`AlreadyReleased` all leave the slot untouched.

**Centralized in the waiter primitives, not at the terminal branches.** Every canonical closing
edge in the kernel — direct consume, legacy delivery, timeout, cancellation, task/server death,
endpoint destruction, stale waiter cleanup — funnels through exactly three `IpcSubsystem`
methods:

| primitive | closing edges it serves |
| --- | --- |
| `take_endpoint_waiter` | direct claim, `wake_waiter_for_endpoint`, `ipc_reply` wake plan, shared-region claim |
| `clear_endpoint_waiter_if_identity` | legacy split-send delivery, recv-v2 finalize, sync rendezvous handoff |
| `clear_endpoint_waiters_for_identity` | task/server death, timeout batch, cancellation, stale cleanup |

`IpcSubsystem::release_direct_ack_lease` is called from those three and nowhere else, reading
the live `endpoint_generations` entry so the release is generation-bearing. A guard pins that no
terminal branch anywhere releases a lease by hand: coverage is a property of the structure, and
a new removal path gets it for free.

**The two terminal edges are mutually exclusive.** `consume` refuses a `Released` slot
(`AckConsume::AlreadyReleased`, counted as a crossed terminal) — which is what stops a delivery
into a departed waiter's buffers. `release` on a `Consumed` slot reports `AlreadyConsumed`; that
ordering is the ordinary trace of a successful direct delivery, counted separately as
`release_after_consume`. Since IPC-LEASE1 that release also **retires** the consumed publication
(`Consumed → Retired`), so it can never be restored. See "Acknowledgement ownership across
consecutive receives" below. A deterministic 200-run race pins that exactly one of the
two mutates, in either order.

`release` takes the leaf admission guard, because it must be excluded against slot **recycling**:
a release that observed a slot as `Committed` must never retire a different pair that was
reserved and re-committed into that slot meanwhile. The common case — a removal on an endpoint
that never published — is resolved lock-free before the guard is taken, so ordinary waiter
removals pay nothing. A second 200-run race pins that a stale release cannot touch a recycled
pair.

#### Live evidence, feature-off x86_64 boot, flip temporarily enabled

| | first attempt (§8.6.5) | with this increment |
| --- | --- | --- |
| service entries | 6 **missing**, boot timed out | **all 6 present exactly once** |
| `PM_ELF_ZC_FAIL` | 1 (`grant_ro_unsupported`) | **0** |
| overwrite fuse | **17** trips | **0** |
| leases retired by their waiter | n/a (no release edge) | NR6 **52**, NR7 **64** |
| cap-bearing replies declined | n/a (silently robbed) | **10** |

```
IPC_DIRECT_PRODUCTION_QUIESCENT dir=nr6 attempts=54 completed=53 failed=0 preflight=0
    pre_txn=1 fallback=0 not_admitted=0 transfer_cap=0
IPC_DIRECT_PRODUCTION_ACK_QUIESCENT dir=nr6 reserve=113 commit=113 consume=53 release=52
    rel_after_consume=53 cancel=0 live=8 spent=0 high_watermark=8 capacity=8
IPC_DIRECT_PRODUCTION_QUIESCENT dir=nr7 attempts=53 completed=41 failed=0 preflight=10
    pre_txn=2 fallback=0 not_admitted=0 transfer_cap=10
IPC_DIRECT_PRODUCTION_ACK_QUIESCENT dir=nr7 reserve=113 commit=113 consume=41 release=64
    rel_after_consume=41 cancel=0 live=8 spent=0 high_watermark=8 capacity=8
```

**The genuine post-release high-watermark is 8 — the full capacity — and there is exactly one
`CAPACITY_REFUSED` per store.** The eight live leases are **not** orphans; the accounting is
exact in both directions:

```text
reserve == consume + release + cancel + live
    nr6:  113 == 53 + 52 + 0 + 8
    nr7:  113 == 41 + 64 + 0 + 8
```

Ten distinct servers blocked in recv-v2 over the boot, and at `INIT_IDLE_PARK_BEGIN` the
resident services (PM, VFS, ramfs, ext4, blkcache, virtio-blk, driver manager, init) are all
parked holding legitimate leases. The store is simply **saturated**: a ninth parked server gets
no lease and its endpoint falls back to legacy. That is blocker 4 exactly, and resizing is out
of scope for this increment.

#### Two measurement corrections the live boot forced

* **The quiescent trigger moved to `INIT_IDLE_PARK_BEGIN`.** At the previous trigger
  (`INIT_SPAWN_V5_REPLY_RECV_OK`) the boot measured `high_watermark=2` and then went on to
  saturate all eight slots — an early sample reported as a settled one. The bounded
  per-direction census still fires at first use, so a boot that never reaches the park loses no
  diagnostic.
* **`live == 0` is not a valid quiescence requirement** for a running microkernel: a healthy
  system always has its resident services parked in recv-v2, each holding a legitimate lease.
  It is still reported, but `QuiescentVerdict::ok` now requires `no_orphaned_lease`
  — the leak invariant that holds at any instant — instead of `ack_live_zero` and
  `terminal_edges_balance`. Its equation is in "The lease balance" below; the one used at this
  stage, `reserve == consume + release + cancel + live`, left out re-armed leases.

Kernel log lines are capped at `PRB_MSG_MAX = 192` bytes and truncate silently, so the quiescent
attestation is split into several lines per direction; the first version clipped its own verdict
flags.

#### Acknowledgement ownership across consecutive receives (IPC-LEASE1)

**Defect (IPC-SF01, High).** A server blocked in receive A and its acknowledgement was published.
Then:

1. NR 6 consumed the acknowledgement at the trap gate.
2. A competing NR 1 won receive A.
3. NR 6 lost and decided to restore.
4. The waiter removal found the slot `Consumed`, counted `releases_after_consume` and left the state
   unchanged.
5. NR 6 restored by sequence.
6. The server blocked again in receive B.
7. A's resurrected acknowledgement blocked B's publication.
8. A later direct delivery could use A's descriptor for B.

NR 7 had the same shape on the caller's reply receive. Live evidence:
`vfs-ring1r/evidence/qual-4/T_settle_x86_64` (`5c4350e`), boot.log lines 436235–436562.

**Invariants.**

| | |
|---|---|
| I1 | An acknowledgement belongs to exactly one blocked receive: the waiter identity *and* its wait generation (`receive_generation`). |
| I2 | Successive receives by one waiter are distinct operations. Each block takes a fresh wait generation. |
| I3 | A receive that is removed, completed, cancelled or retired can never have its acknowledgement restored. |
| I4 | Restore happens only for a retryable rollback of the same publication (`seq`), for the same receive, while that receive is still blocked. |
| I5 | A stale operation (older `seq`, older endpoint generation, older receive) cannot retire, consume, restore or overwrite a newer publication. |
| I6 | The transaction owns the exact receive (the F3 claim) before any receiver-visible write, and keeps it through the last write. |
| I7 | A losing producer follows admission and rollback. Delivery is exactly-once, and the system makes progress. |
| I8 | A receive that is still blocked stays serviceable: a declined direct transaction leaves its lease, or the queued lane, able to deliver. |
| I9 | Reuse of a slot, endpoint index, TID or ASID is safe, because every check is generation-exact. |
| I10 | Counters and markers are observational. No decision reads them. |

**Store states and transitions** (`DirectAckStore`, one slot per endpoint index; word =
`pack(slot generation, state)`; every edge is one compare-exchange of an observed word).

| From | Edge | To | Linearization point |
|---|---|---|---|
| Vacant / Consumed / Released / Retired | `reserve` (block) | Reserved (new `seq`) | Reserve exchange. A `Reserved` or `Committed` slot refuses (`endpoint_live_refusals`): the overwrite fuse. |
| Reserved | `commit` | Committed | Commit exchange, **inside the IPC-lock section** in which the publisher verifies that the endpoint's live waiter record is this identity **and** this receive |
| Reserved | `cancel` | Vacant | Cancel exchange (`live -= 1`) |
| Reserved | `release` (waiter removal) | **Interrupted**: the same reservation, marked (IPC-SEAL2) | Mark exchange (`interruptions += 1`; the event is classified and stays in the `not_committed` total). The removal holds the IPC lock, so it precedes the publisher's section; the verify then fails and the publisher cancels. |
| Interrupted | `cancel` | Vacant | Cancel exchange (`cancels_after_removal += 1`): the obligation is met |
| Interrupted | `commit` | Committed | Counted as `commits_after_removal`: a publication for a receive that had ended, a violation |
| Committed | `consume(endpoint, waiter)` (direct trap gate) | Consumed | Consume exchange |
| Committed | `release` (waiter removal) | Released | Release exchange (`live -= 1`, exactly once) |
| Consumed | `restore(seq)` (retryable rollback, same receive still blocked) | Committed | Restore exchange, which matches `seq` (`restores += 1`, `live += 1`) |
| Consumed | `release` (waiter removal, not the holder's own claim) | **Retired** | Retire exchange (`releases_after_consume += 1`; `live` unchanged) |
| Consumed | holder's own claim removes the waiter (`release_holding`) | Consumed | The retirement is deferred to the claim's settlement: `retire_consumed(seq)` on consume or cancel. On restore nothing happens, because the same receive is republished. |
| Retired | `restore` | — refused | `restore` accepts only `Consumed`; a refusal counts nothing |
| Released / Retired | `release` | unchanged | Counted (`duplicate_release` / `releases_after_consume`) |

**The lease balance** (IPC-ACCOUNT1). At a consistent observation:

```text
reserve + restores = consume + release + cancel + live     no_orphaned_lease
reserve + restores = consume + release + cancel            terminal_edges_balance (live = 0)
reserve            = commit + cancel                       reserve_resolves
```

- A lease becomes claimable by a reservation or by a re-arm, and each time ends by one terminal. A
  re-arm is not a new reservation or a new commit. A release that follows a consumption is
  `releases_after_consume`, not `release`.
- Only the winning `Consumed → Committed` exchange counts. A transaction's own `AckLease` decision,
  a stale sequence, a refused or retired restore, a lost exchange and a discard count nothing.
- The balance is a sum, so one lost lease and one extra lease cancel out. The waiter/lease bijection
  (`IPC_DIRECT_WAITER_BIJECTION`) is the independent check that sees that, and stays required.
- `restores` is printed on its own line, `IPC_DIRECT_PRODUCTION_ACK_RESTORES dir= restores=`, after
  `…_ACK_QUIESCENT`, which has no room left under the 192-byte limit.

**The hand-off line** (IPC-ACCOUNT1). A direct request that declines before mutation moves to the
buffered lane and prints `IPCCALL_DIRECT_TO_BUFFERED tid= endpoint= endpoint_generation= rearm=
reason= result=ok`. It is not a terminal: the lane charges the attempt's one bucket.
- `reason` is the check that refused. `ReverseLinkUnavailable`: the server cannot take another owed
  reply; its link is occupied, or it is exiting or no longer that incarnation, and the check does not
  tell which. `RecordFull`: no reply record could be reserved. `WouldBlock`: any of the checks that
  the server is still blocked in, and can be claimed for, the leased receive. All three route and
  answer alike.
- `rearm` is this transaction's own result from the store. `rearmed`: the lease is claimable again.
  `refused`: a re-arm was attempted and the receive had already ended. `none`: no re-arm was
  attempted.

Both race orders of "restore vs removal" are covered:
- **Removal first.** The slot is `Retired`, and the restore is refused.
- **Restore first.** The slot is `Committed` again, and the removal releases it (`Released`, live
  decremented once).

Either way the old receive's publication ends, and B's `reserve` sees a spent slot.

**Publication is one IPC-lock section.**
- Both publication bodies (`publish_ipccall_direct_blocked_server_ack_with`,
  `publish_ipcreply_direct_blocked_caller_ack_with`) reserve first, outside any lock.
- They then verify the live receive **and** commit inside one section: the split route's
  `with_endpoint_waiter_receive_split`, the broad arm's `with_ipc_state`. Every waiter removal, and
  with it every lease release, holds that same lock.
- A removal therefore either precedes the decision (the verify fails and the reservation is
  cancelled) or follows the commit (its release ends the `Committed` lease).
- Only lock-free store operations run inside the section.
- Before this, the verify and the commit were two steps. A removal landing between them met
  `Reserved` (`not_committed`, nothing to end), and the commit then published a lease for a receive
  that had already ended. That lease refused the next receive's publication (`endpoint_live`).
- Q2 qual-1 caught this live: T_settle x86_64 on C4, server 10002 receive 114, and server 10006
  receive 2216. The window predates IPC-LEASE1.

**Binding to the receive generation.**
- `BlockedServerAck` / `BlockedCallerAck` carry `receive_generation`.
- The census entry binds each live lease to its waiter's receive. `receive_mismatches` is part of
  `ok()`.
- NR 6 claims the server's receive (F3) at that generation.
- NR 7 takes the same F3 claim on the caller's reply receive after reserving its reply record.
- The claim holds the receive from before the first receiver-visible write until settlement. No
  lock is held across the user copies, and there is no check-then-copy gap.
- The destinations come from the claimed receive's own state (`DirectDestination::for_claimed_receive`).
  They must equal the acknowledgement's descriptor, the payload must fit the receive's own bound,
  and the metadata buffer must hold V2. Otherwise the transaction declines before any write:
  - NR 6 returns `WouldBlock`, and the request takes the queued lane.
  - NR 7 returns `WaiterLost`. The reply record is kept, because reply authority belongs to the
    call, not to one receive.
- A stale descriptor therefore cannot claim B, even when B uses the same buffers as A.

**Releases** stay identity-keyed and authoritative: an endpoint has one waiter record, and its
removal ends whatever that waiter's slot holds. The removal also passes its wait generation, so the
store can classify a release that met something other than its own live publication; see "The quiescent
verdict".

**Live witness** (default-off; witness images only):
- Feature `ipc-lease1-witness`, knob `yarm.ipc_lease1_witness=1`, init slot-5 selector 19, runner
  `scripts/qemu-ipc-lease1-witness-smoke.sh`, grader `scripts/grade-ipc-lease1-witness.py`.
- Init's first three threads are homed: server and sender on CPU 1, caller on CPU 0.
- The kernel holds the caller's NR 6 drain, bounded and lock-free, between the trap gate's
  consumption and the drain.
- While the drain is held:
  - the sender's NR 1 wins receive A;
  - the window replays the delayed restore, which must be refused because A is `Retired`;
  - the server blocks in B, and B's publication must succeed (`endpoint_live_refusals=0`).
- The stale drain must then deliver nothing and leave B's lease and wait intact. The request
  arrives in B through the queued lane, and A's buffer bytes are unchanged.

**Pre-existing, out of scope (IPC-LEASE1-N1).** `rollback_direct_request_after_commit` calls
`cancel_direct_reply_record_split`, which cancels only a `Reserved` reply record. A record that has
already become available is not cancelled on that rollback. This is recorded, not repaired here.
*Closed by IPC-ROLLBACK1; see the next section.*

#### The quiescent verdict (IPC-SEAL2)

At init's `INIT_IDLE_PARK_BEGIN` the kernel attests, once per boot, that the direct NR 6 and NR 7 paths kept
their books and lost no lease. Nothing decides from it; it is evidence. Code: `direct_ipc_seal.rs`,
`direct_ack_store.rs`, `direct_ack_census.rs`, `direct_ipc_counters.rs`.

**Each event is charged to one class, where it is decided.** `not_committed` and `duplicate_release` are
totals over operations that mean different things. Both are still printed, and each equals the sum of its
classes. The class comes from the decisive exchange and from the identity stamped for exactly the word
that was read: endpoint incarnation, waiter `{tid, asid}`, wait generation, slot generation. Fields of a slot
whose reservation is not stamped yet are never used.

| Met | By | Class | Seal |
|---|---|---|---|
| a reservation | an endpoint-keyed probe (the trap gate) | `probe_reserved` | benign: nothing was claimable |
| a reservation | a consumer entitled to a committed lease | `entitled_reserved` | **violation** |
| a reservation | the removal of the same receive, of an earlier one's, or before it was stamped | `rsv_same`, `rsv_other`, `rsv_unstamped` | benign **only with** its cancellation: a commit afterwards is `commits_after_removal`, a **violation** |
| an ended lease of an earlier receive, or of another waiter | a removal that came before its own receive's reservation | `dup_other`, `dup_other_waiter`; `spent_other` if it had been consumed | benign: that receive has no publication yet, and the publisher will find its waiter gone |
| the ended lease of the very same receive | a removal | `dup_same` | **violation** |
| a live lease of an earlier receive | a removal | `committed_other` | **violation**: it outlived its receive |
| a lease of a later receive | a removal | `later` | **violation** |
| a reservation or an ended lease | a release that named no receive | `unbound_reserved`, `unbound_released` | **violation**: it cannot be shown to be benign |

The other fail-closed fuses are unchanged: `capacity`, `endpoint_live`, `stale_generation`,
`foreign_waiter`, `duplicate_consume` and `crossed_terminal`. Counts are exact. Markers are not: at most
eight for benign classes and eight for violations, per store and boot, and `unprinted` counts the rest.

**One observation.** A sample is: read both directions' books and all slots; walk the waiter table; read
everything again. The grade is a function of that one record, and only that record is printed.

- *Stable* means that both readings agree. Waiters linked and unlinked are part of them, so the table did
  not change around the census.
- Two equal readings can still straddle a writer paused between its exchange and its counts. So every
  transition publishes the slot first and counts afterwards, with Release; the slots then show what has not
  been counted. The gaps are built so that no paused writer can make one negative, and two therefore cannot
  hide each other.
- An attempt is counted when it opens and its terminal when it closes. Any consume, re-arm, rollback or
  refusal in progress is inside an attempt without a terminal. So is an NR 6 park that its drain has not
  decided.
- A removal, its two releases and their counts are one IPC-lock section, and the census takes that lock
  between the readings.

| Result | When |
|---|---|
| `ok` | a stable sample, nothing in flight, every condition true in both directions, census exact |
| `fail` | a violation, or a disagreement larger than the other online CPUs could have in flight. Decided at once and never sampled again |
| `inconclusive` | ten samples, about half a million spin hints in all, and always something in flight. With one CPU nothing can be |
| `unobserved` | the census was not measured, and nothing else failed |
| `skipped` | the production path is disabled; an ordinary direct completion there is still a `fail` |

Only `ok` is a pass. A waiter without a lease and a lease without a waiter are counted apart, so one of each
fails although every total balances.

**A parked NR 6** is charged when the post-lock drain decides it: `completed` when the sender waiter is
published, `failed` with the caller's own error when it is refused. Until then the attempt is open. NR 1 uses the
same drain and charges nothing.

**The summary line** ends the attestation in every console mode, `console-quiet` included:

```text
IPC_DIRECT_SEAL_SUMMARY v=1 result=ok why=000 prod=1 cpus=2 samples=1 nr6=7ff nr7=7ff census=11 fatal=0/0 benign=3/9 live=14/14 end=1
```

- `nr6`, `nr7`: the eleven conditions as bits. `why`: the reasons (`direct_ipc_seal.rs`, `mod why`).
  `census`: exact per direction, `--` if not measured. Pairs are NR 6 / NR 7; a count stops at 999999999.
- The widest possible line is exactly 192 bytes, one console record. A record clips silently, so a line without `end=1` is
  not a record.
- `scripts/lib/ipc-seal-summary.py` reads it and refuses a missing, repeated, clipped, malformed or
  contradictory one. `grade-vfs-perf.py` applies it as rule `IPC_SEAL`. A log from before IPC-SEAL2 is
  `unobserved`.

**Cost.** On the paths of ordinary calls:
- reserving a lease: one more store and one Release fence;
- a claim or a removal: one more read of the slot's word after its identity, with an Acquire fence;
- resolving a reservation: one more read of the word before the exchange;
- re-arming a lease: one more increment and one fence;
- counters that were already incremented use Release instead of Relaxed, and the waiter census keeps two
  monotone counters where it kept one gauge.

On x86_64 the fences are compiler-only and the increments are the same instructions. The mark exchange happens
only when a removal meets a reservation. Measured, that is 0.06 % more
instructions per VFS operation on x86_64 (IPC-SEAL2 record in `doc/KERNEL_UNLOCKING.md`). No lock, scan or additional shared counter was added per ordinary
operation; the scans are the seal's own.

**Known false failures.** All of these fail a boot that lost nothing; none passes one that did.
- After a direct transaction claims a waiter and rolls back (a fault path), the other store's lease has
  ended. The later removal reads as `dup_same`, and a publication in flight at that moment as
  `commits_after_removal`.
- A recycled `{tid, asid}` restarts its wait generations, so an old slot could read as the same or a later
  receive.
- A spent slot of an older endpoint incarnation is still `stale_generation`.

**Not visible to the store.** A second removal of a receive whose slot is vacant again (its reservation was
cancelled) or already belongs to a later receive leaves no trace of its own, or reads as `later`. The IPC
lock and the single waiter record per endpoint exclude it; the seal does not prove it.

#### Reply-record reclamation after a failed publication (IPC-ROLLBACK1)

NR 6 commits its reply record `Reserved → Available` at step (11). It does this before it registers
the server's reverse link (11b) and before the final enqueue (12). Three failures can follow the
commit:

| branch | result | server afterwards |
|---|---|---|
| reverse link refused at (11b) | `RecordCommitFailed` | restored `Blocked` with its waiter; lease re-armed |
| recoverable enqueue refusal at (12) (`receiver_is_unplaced`) | `EnqueueRejected(error)` | restored `Blocked` with its waiter; lease re-armed |
| unreconciled enqueue refusal at (12) (current, duplicated, vanished) | `EnqueueRejectedUnreconciled(membership)` | fail-closed: never forced back to `Blocked`; lease discarded; waiter claim cancelled |

**Ownership.** Until the server can run, the transaction is the only holder of the record:
- the record's only capability is the provisional server cap it minted;
- the caller has no alias, and it cannot arm a reply wait while it is executing the call;
- a death teardown reaches the record only through the reverse link;
- a direct request has no reply timeout.

Reply authority can pass to another actor at three points:
- **an NR 7 reply** through the server cap, once the receiver runs. Of the failures above, only
  the unreconciled branch lets it run, since there it may already be current;
- **a server-death teardown** that detaches the reverse link after (11b);
- **the caller's terminal cell**, once it is armed for the record, together with the reply,
  deadline, peer-death, caller-exit and endpoint-gone claimants it admits.

**Contract.** Each post-commit failure settles the record's authority in this order:

1. The reverse link, but only if this transaction registered it. If that exact link is gone, a
   death teardown owns the record and it is left to that teardown.
2. The provisional server cap, so that nothing resolves to the record any more.
3. The record itself, through `reclaim_undelivered_direct_reply_record_locked`. One
   `ipc_state_lock` section both re-validates sole ownership and clears the slot. Sole ownership
   means all of the following still hold:
   - the incarnation is the exact `(index, generation)`;
   - the state is still `Available`;
   - the record names this caller, this replier and this server cap;
   - the terminal cell is `Open` and names no record;
   - no server death is parked for this incarnation.

Any other state is a typed outcome: `Gone`, `ClaimedByReply`, `TerminalArmed`, `DeathParked` or
`Foreign`. The slot is then left to the owner the outcome names, and the failure-only marker
`IPC_DIRECT_REQUEST_RECORD_RECLAIM_REFUSED` is emitted.

The generic `cancel_direct_reply_record_split` is deliberately not broadened. After the commit, a
`Reserved` record means an NR 7 reply owns it, so cancelling it would destroy a legitimate reply.
The pre-commit failure paths and the defensive commit failure are unchanged; their record is still
`Reserved` and is still the transaction's to cancel.

**Consequences.**
- A recoverable failure leaves exactly the records that existed before the attempt.
- One retry delivers, and exactly one reply follows.
- Repeated failures never consume capacity. Before the repair, `MAX_REPLY_CAPS` such failures by
  one caller exhausted the whole table (`RecordFull` on attempt 512).
- The leaked record could also be captured by the caller's next reply-wait arming, which takes
  the first `Available` record naming that caller and reply endpoint. That hazard is gone too.

### 8.6.7 The structural capacity, the waiter census, and the production default

Blocker 4 is closed and the x86_64 production default is **ON**.

#### Capacity is derived, not chosen

`DIRECT_ACK_STORE_CAPACITY` is now `crate::kernel::boot::ENDPOINT_WAITER_SLOTS` — the length of
the authoritative endpoint receive-waiter table — with two compile-time assertions pinning
`>=` and `==` against it. A lease exists exactly while an endpoint receive-waiter does, so the
bound is not merely sufficient, it is exact. The magic 8 is gone and no number was read off a
boot to replace it.

The store is now **one slot per endpoint index**: the slot's position *is* the endpoint index.
That makes several previously-defended properties structural instead:

| property | before | now |
| --- | --- | --- |
| endpoint uniqueness | leaf admission spinlock over check+allocate | impossible — an index has one slot |
| capacity exhaustion | real, and hit on a live boot | impossible for a valid index |
| reserve | lock + scan + allocation policy | one compare-exchange on one word |
| release vs. slot recycling | needed the admission guard | no slot is ever reused by another endpoint |
| lookup | linear scan | `slots[endpoint_index]` |

The admission spinlock is gone, so **every** store operation is lock-free. Occupancy is
maintained incrementally (a scan would be O(table) on the blocking-recv path);
`live_pair_count_scan` is the independent derivation the tests compare it against on every
transition. `AckReserveError::CapacityExhausted` survives only as a fail-closed guard for an
endpoint index outside the table, which cannot arise.

#### The independent waiter census

`src/kernel/direct_ack_census.rs` measures the same population from the other side. The store
can balance its own books while being wrong — capacity 8 did exactly that, refusing a ninth
parked server a lease while every one of its counters read clean — so the census reads the
endpoint receive-waiter table instead, and **is not bounded by the store's capacity**. A guard
pins that it never references the store it audits.

* **Running census** — current and high-watermark endpoint receive-waiter counts, maintained by
  the waiter table's own mutators (one link site, and the same three removal primitives that
  retire the lease), so the watermark is a true peak rather than whatever a log happened to
  sample.
* **Final bijection** — two passes over the endpoint table at `INIT_IDLE_PARK_BEGIN`, matching
  live leases against eligible waiters on the complete
  `{endpoint_index, endpoint_generation, waiter_tid, waiter_asid}` identity. Eligibility is
  re-derived from committed state (`recv_abi == RecvV2`, non-null payload and metadata
  destinations, endpoint admitted), not remembered, so a lease issued against a waiter that
  never qualified is detectable. It runs on the IPC (rank 3) and task (rank 2) **split seams,
  one index at a time and never simultaneously** — it adds no broad-lock acquisition, and
  `tests/broad_lock_census_guard.rs` enforces that.

`LeaseBijection::ok()` requires equal populations *and* zero violations: a count-only check
would miss a store that held one extra lease and dropped another waiter's.

#### The flip is healthy — and HELD OFF on a fifth blocker

With `ipccall_direct_production_enabled()` temporarily enabled, the normal feature-off x86_64
boot is fully healthy:

```text
YARM_BOOT_OK present_cpus=1 present_bitmap=0x1 online_cpus=1
[ok] x86_64 core smoke: all 6 service entries present exactly once
[ok] Phase 3B: PM_ELF_ZC_FAIL count=0

IPC_DIRECT_PRODUCTION_QUIESCENT dir=nr6 attempts=54 completed=53 failed=0 preflight=0
    pre_txn=1 fallback=0 not_admitted=0 transfer_cap=0
IPC_DIRECT_PRODUCTION_QUIESCENT_FLAGS dir=nr6 terminals=1 eligibility=1 completed_gt0=1
    no_confinement=1 no_late_fallback=1 result=ok
IPC_DIRECT_PRODUCTION_ACK_QUIESCENT dir=nr6 reserve=114 commit=114 consume=53 release=52
    rel_after_consume=53 cancel=0 live=9 spent=3 high_watermark=9 capacity=256
IPC_DIRECT_PRODUCTION_ACK_FLAGS dir=nr6 live_zero=0 reserve_resolves=1 no_orphan=1
    terminal_edges=0 exclusive=1 watermark_ok=1 fuses_clear=1
IPC_DIRECT_PRODUCTION_QUIESCENT dir=nr7 attempts=53 completed=41 failed=0 preflight=10
    pre_txn=2 fallback=0 not_admitted=0 transfer_cap=10
IPC_DIRECT_PRODUCTION_ACK_QUIESCENT dir=nr7 reserve=114 commit=114 consume=41 release=64
    rel_after_consume=41 cancel=0 live=9 spent=0 high_watermark=9 capacity=256
IPC_DIRECT_WAITER_CENSUS dir=nr6 waiters_current=10 waiters_high_watermark=10
    ack_capacity=256 eligible=9 live_leases=9
IPC_DIRECT_WAITER_BIJECTION dir=nr6 waiters_without_lease=0 leases_without_waiter=0
    identity_mismatch=0 generation_mismatch=0 duplicate_incarnation=0 result=ok
IPC_DIRECT_WAITER_BIJECTION dir=nr7 ... result=ok
IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL nr6_ok=1 nr7_ok=1 census_ok=1 result=ok
```

**53 NR6 and 41 NR7 ordinary syscalls were serviced entirely off-lock** — the split-dispatch
counts (`YARM_LOCK_SPLIT_DISPATCH nr=6` ×53, `nr=7` ×41) match `completed` exactly, with **zero**
broad-lock NR6/NR7 entries. Zero capacity refusals, zero overwrite-fuse trips, zero stale,
foreign, duplicate or crossed terminals, and an exact lease/waiter bijection in both directions.
The x86 direct NR6/NR7 oracle regression passes with the flip on (`live_cells=2 result=ok`).

The ten `transfer_cap` declines are cap-bearing replies correctly staying on the mutation-free
legacy path — the population that used to be silently robbed.

Two readings that are *not* violations and are reported rather than gated: `live=9` (nine
resident services legitimately parked in recv-v2, each holding a valid lease) and
`terminal_edges=0` (the same fact). `no_orphan=1` —
`reserve == consume + release + cancel + live`, exactly 114 == 53+52+0+9 and 114 == 41+64+0+9 —
is the leak invariant that holds on a running system. The census independently confirms it:
10 waiters, 9 eligible, 9 leases, zero mismatches.

**No seal is issued, and the constant is restored to `false`, because the ServerDies regression
fails.** `SharedKernel::register_server_reply_link_split` — the direct NR6 transaction's
reverse-link installation — writes `tcb.server_reply_link` but does **not** stamp
`server_dies_counters::note_link_created`, while its legacy twin
`KernelState::register_server_reply_link` does. With the direct path as the production default,
every request installs a link the system-wide leak accounting never counts as created while the
close edge still counts:

```text
IPC_SERVER_DEATH_LINK_LEAK created=0 closed=13 scope=system result=fail
STAGE_200D2B1C_X86_64_SERVER_DIES_SEAL arch=x86_64 result=fail
```

The links themselves are installed and closed correctly — this is an instrumentation gap in the
split twin, not a link leak. It is not cosmetic: while it is open, the attestation that would
detect a *real* reverse-link leak is blind on the production path, which is precisely what the
ServerDies cell exists to guarantee. The fix is to stamp the creation edge in the split twin as
the legacy one does and re-run the regression.

### 8.6.8 Reverse-link creation parity — and the close edge that mirrors it

**Creation parity is done.** `KernelState::register_server_reply_link` and
`SharedKernel::register_server_reply_link_split` carried independent copies of the same
installation decision and drifted: the split twin installed the link without stamping
`server_dies_counters::note_link_created`, while the legacy one stamped it. Both now delegate to
`boot::install_server_reply_link` — one status gate, one set of match arms, one stamp — so the
accounting is identical by construction rather than by inspection.

| case | installs | returns | stamps |
| --- | --- | --- | --- |
| no link present | yes | `true` | **yes** |
| identical link already present (duplicate retry) | no | `true` | no |
| a DIFFERENT live link present | no | `false` | no |
| incarnation has committed to exit | no | `false` | no |

A missing or foreign TCB never reaches the decision — both callers resolve the exact
`{tid, asid}` incarnation first. The stamp sits in the `None =>` arm *after* the write, so it is
unreachable without a genuine installation; guards pin that the stamp exists exactly once in the
tree, follows the write, and is preceded by every refusal arm.

Live effect: `created` went from **0 to 54** on the ServerDies boot.

#### Close parity, delivered the same way

All four closing paths — `KernelState::detach_server_reply_link_exact`,
`KernelState::take_server_reply_link`, `SharedKernel::unregister_server_reply_link_split` and
the reply-timeout domain's `rt_detach_server_link` — now delegate to
`boot::close_server_reply_link`. Two of the four used to remove links without stamping at all,
which is why unifying creation produced `created=54 closed=13`.

| selector | used by |
| --- | --- |
| `Exact { record_index, record_generation }` | every ordinary terminal close |
| `Any` | the exiting-server take path, and only it |

| case | removes | outcome | stamps |
| --- | --- | --- | --- |
| `Exact`, link matches the record | yes | `Closed(link)` | **yes** |
| `Any`, a link is present | yes | `Closed(link)` | **yes** |
| no link present (absent, or a repeat) | no | `AlreadyAbsent` | no |
| `Exact`, same slot at a later generation | no | `StaleRecordGeneration` | no |
| `Exact`, a different record is live | no | `DifferentLiveLink` | no |

The stamp follows a genuine `Some(link) → None` mutation and is attributed by the **removed**
link's record identity, not by the selector, so the `Any` path reports the record it actually
closed. Every caller's return contract is preserved exactly, including the split seam's
defensive server re-verify, which stays at that call site. There is now exactly one link-close
mutation and one `note_link_closed` call in the tree, mirroring the one install mutation and one
`note_link_created` call; guards pin both.

Live: `IPC_SERVER_DEATH_LINK_BALANCE_QUIESCENT created=54 closed=54 live_links=0 scope=system`,
with the ServerDies scoped vector `[1, 1, 1, 1, 1, 1, 1, 1, 1]`, one PeerDeath winner and one
caller wake.

### 8.6.9 Terminal-arbitrated replies are ineligible — and the production default is ON

A reply whose record is arbitrated by an armed terminal-ownership / reply-timeout cell must
reserve the terminal *before* its caller copy and commit it *after*, so a concurrent timeout
claimant provably loses. That lease — `reserve_reply_win_before_copy` → delivery →
`commit_reply_win_after_delivery`, with `rollback_reply_win` on a retryable fault — lives only
on the legacy reply path. Servicing an arbitrated reply off-lock therefore lost the race the
caller was promised: the reply reserved, rolled back, and the timeout's deferred path completed.

Rather than port the lease, the arbitrated population is now **explicitly ineligible** for
direct NR7. Porting it is recorded as future canonical 199E work.

#### The fact is canonical and exact

`SharedKernel::reply_record_terminal_arbitrated_split_read(index, generation)` reads the
authoritative `reply_terminal_ownership` cell — co-located with, and indexed identically to,
`reply_caps`. Never an oracle selector, a marker or a counter. A cell arbitrates this reply only
when its epoch is non-zero (a vacant cell is epoch 0 with `TerminalIdentity::ZERO`) **and** its
immutable identity names this exact record index **and** generation, so a cell armed for a
previous occupant of a recycled slot correctly arbitrates nothing.

**It is not a TOCTOU test**, for two independent reasons:

1. **Internal consistency.** The record generation and the terminal cell are read under ONE
   rank-3 acquisition, so the pair cannot be torn — the generation cannot advance between
   reading it and reading the cell armed for it.
2. **Arming strictly precedes reply deliverability.** The cell is armed by
   `maybe_arm_reply_timeout_oracle` at the caller's blocking-recv publication
   (`IPC_RECV_BLOCK_REGISTER`), which happens *before* the blocked-caller acknowledgement is
   published at `IPC_RECV_BLOCKED_STATE_SAVE`. The direct NR7 path cannot reach eligibility for
   a record whose caller has not yet published that acknowledgement. A cell therefore cannot go
   unarmed → armed for this incarnation between the read and the transaction: either the arming
   already happened, or the reply is not deliverable yet at all.

#### The decline precedes every mutation

`DirectReplyEligibility::TerminalArbitrationUnsupported` is returned as soon as the record
identity is known — before the endpoint is even resolved, and therefore before the
acknowledgement claim, any record reservation or consumption, the payload/meta copy, any waiter
mutation or wake, the reverse-link close, and any direct transaction call, all of which happen
only on the `Eligible` arm. It carries no error and no endpoint, so the legacy path returns the
real result. Its own counter, `declined_terminal_arbitration`, is a breakdown of
`declined_preflight` rather than a new bucket, so the terminal-balance invariant is untouched.

#### FIRST x86_64 NR6/NR7 PRODUCTION-DEFAULT LIVE SEAL

Exact commit `0b5ec254`. `ipccall_direct_production_enabled()` is
`cfg!(target_arch = "x86_64")`.

**1. Normal feature-off x86 core boot**

```text
YARM_BOOT_OK present_cpus=1 present_bitmap=0x1 online_cpus=1
[ok] x86_64 core smoke: all 6 service entries present exactly once
[ok] Phase 3B: PM_ELF_ZC_FAIL count=0
IPC_DIRECT_PRODUCTION_QUIESCENT dir=nr7 attempts=53 completed=41 failed=0 preflight=10
    pre_txn=2 fallback=0 not_admitted=0 transfer_cap=10 arbitrated=0
IPC_DIRECT_WAITER_BIJECTION dir=nr6 ... result=ok
IPC_DIRECT_WAITER_BIJECTION dir=nr7 ... result=ok
IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL nr6_ok=1 nr7_ok=1 census_ok=1 result=ok
YARM_LOCK_SPLIT_DISPATCH nr=6 ×53   nr=7 ×41   (zero broad-lock NR6/NR7 entries)
```

**2. Direct NR6/NR7 oracle regression** —
`STAGE_199_IPCCALL_REPLY_DIRECT_LIVE_SEAL classes=2 live_cells=2 duplicate_replies=0
duplicate_wakes=0 result=ok`

**3. ServerDies regression**

```text
IPC_SERVER_DEATH_TRANSITION_AUDIT vector=[1, 1, 1, 1, 1, 1, 1, 1, 1] result_before_enqueue=1 result=ok
IPC_SERVER_DEATH_LINK_BALANCE_QUIESCENT created=54 closed=54 live_links=0 scope=system result=ok
STAGE_200D2B1C_X86_64_SERVER_DIES_SEAL live_cells=1 caller_wakes=1 peer_death_winners=1 result=ok
```

**4. x86 reply-timeout matrix, both cells** — zero `[fail]` lines.

```text
reply-wins    IPC_REPLY_WIN_RESERVE = 1        IPC_REPLY_WIN_ROLLBACK = 0
              IPC_REPLY_TIMEOUT_DEFERRED = 0
              IPC_REPLY_BEATS_TIMEOUT_OK arch=x86_64 terminal=Reply reply_copies=1
                  deadline_disarmed=1 late_timeout_claims=0 caller_wakes=1 result=ok
              IPC_DIRECT_PRODUCTION_QUIESCENT dir=nr7 ... arbitrated=1
              IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL nr6_ok=1 nr7_ok=1 census_ok=1 result=ok

timeout-wins  IPC_REPLY_TIMEOUT_OK arch=x86_64 terminal=Timeout timeout_result=TimedOut
                  caller_wakes=1 reply_aliases_invalid=1 late_reply_successes=0 result=ok
              X86_IPC_REPLY_TIMEOUT_DONE caller_result=TimedOut late_reply=rejected result=ok
```

The `arbitrated=1` on the reply-wins boot is the whole causal chain in one number: exactly one
NR7 reply — the arbitrated one — declined to legacy, legacy took the terminal lease, and the
reply provably beat the timeout with zero rollback and zero deferred completion, while the other
41 ordinary replies still went off-lock.

Zero `result=fail`, leak, duplicate, stale or fatal markers in any run.

> The AArch64 and RISC-V matrix cells could not be executed: `qemu-system-aarch64` and
> `qemu-system-riscv64` are not installed in this environment. Neither architecture was changed
> — both still resolve to the proof gate and the oracle confinement — so their behaviour is
> byte-identical by construction, but the 3-arch matrix seal remains unearned here.

AArch64 and RISC-V are untouched and remain proof-gated.

AArch64 and RISC-V are untouched and remain proof-gated.

### 8.6.10 AArch64 NR6/NR7 production-readiness audit — NOT READY

> **Superseded by §8.6.11 and §8.6.12:** all three blockers below are now closed —
> blockers 1 and 2 in §8.6.11, blocker 3 structurally in §8.6.12. The AArch64 production
> default is still OFF and live acceptance is still pending (`qemu-system-aarch64` is absent
> here). This section is retained as the original audit.

**Question:** can an eligible NR6/NR7 transaction complete on AArch64 without reacquiring the
broad `KernelState` lock? **Answer: no.** Three blockers, all outside the canonical contracts.

#### What IS ready

The whole canonical contract stack is **architecture-neutral** — `direct_eligibility.rs`,
`direct_disposition.rs`, `direct_ack_store.rs`, `direct_ack_census.rs`,
`direct_ipc_counters.rs`, `ipccall_direct.rs` and `ipc_recv_core.rs` contain **zero**
`target_arch` references, and `ipccall_direct_txn.rs` has exactly two, both selector-gated x86
SMP-oracle IPI sends that are no-ops at SMP=1. The transaction body and the split helper take
no broad lock at all. **No AArch64 semantic copy is needed or wanted.**

Per audited area:

| area | AArch64 status |
| --- | --- |
| admission / endpoint confinement | predicates already `production \|\| proof/oracle` — no AArch64 branch needed; **but see blocker 1** |
| ack publication + consumption | arch-neutral; publication gated by `ipccall_direct_publication_enabled()` + `_endpoint_admitted`, consumption in the split helper |
| recv-v2 projection | arch-neutral — one shared `project_recv_delivery` |
| return-lane parity | frame encoding arch-neutral; **delivery of those lanes is blocker 2** |
| transfer-cap decline | arch-neutral (`transfer_cap_arg_present`) |
| terminal-arbitration decline | arch-neutral (authoritative terminal cell) |
| waiter / lease lifecycle | arch-neutral — one slot per endpoint index, released from the three waiter primitives |
| reverse-link create / close accounting | arch-neutral — one shared install decision, one shared close decision |
| blocked-task wake | enqueue is arch-neutral via the scheduler split seam; **downstream dispatch is blocker 3** |
| saved-frame return | **blocker 2** |

#### BLOCKER 1 — the AArch64 syscall-ABI import is still proof-gated

`pre_split_import_syscall_abi` admits NR6/NR7 only when `ipccall_direct_proof_enabled()`.
With the proof gate off, `nr` stays 0, the split dispatcher declines and NR6/NR7 fall back to
the broad-lock path — so **flipping the production predicate alone would be a silent no-op on
AArch64**, not an enablement.

*Fix:* ask the canonical `ipccall_direct_admission_enabled()` — the same predicate the split
dispatcher already uses. No AArch64-specific admission rule is introduced.

#### BLOCKER 2 — the AArch64 split return path reacquires the broad lock (decisive)

```rust
// src/arch/trap_entry.rs — #[cfg(target_arch = "aarch64")]
let _ = shared.with_cpu(cpu, |kernel| {
    super::aarch64::trap::split_finalize_handled_syscall(kernel, cpu, frame)
});
```

`with_cpu` **is** the broad `KernelState` lock. Every HANDLED AArch64 split syscall — NR6/NR7
included — reacquires it on the way out, to save the user context
(`kernel.set_thread_user_context`), restore arch thread state (`restore_arch_thread_state`) and
export x0..x5. x86_64 needs none of this: its trap stub already returns results from the ret
lanes, so its `finalize_split_handled_syscall` is a genuine empty no-op.

This is why the audit's answer is *not ready*. The split seam is clean; the arch return path
is not. The same finalize is additionally proof-gated for NR6/NR7 — blocker 1's return-path
twin.

*Fix:* move the context save, the arch thread-state restore and the GPR export onto per-domain
seams (task, rank 2), or prove they need no kernel state. This is real work, not a config flip,
and it is the gating item for AArch64 NR6/NR7.

#### BLOCKER 3 — off-lock authoritative dispatch is x86_64-only

`d6_genuine_enabled()` is `cfg!(target_arch = "x86_64")`. The direct transaction only
*enqueues* the woken task through the scheduler split seam, so this does not stop the
transaction completing — but on AArch64 the woken task's dispatch and saved-frame resume still
run under the broad lock, so the **end-to-end** wake is not off-lock.

#### Outcome

Nothing was staged live and the production default is unchanged (x86_64 only):
`stage199d_aarch64_readiness_audit` pins all three blockers plus the two ready properties, so
the map is executable and cannot drift. When blockers 1 and 2 are closed, widening the one
constant is the whole enablement — the arch-split predicates already have the right shape and
need no AArch64 branch.

The live suite additionally cannot run here: `qemu-system-aarch64` is not installed in this
environment.

### 8.6.11 AArch64 blockers 1 and 2 CLOSED; blocker 3 still open

Structural preparation only. **The AArch64 production default is unchanged (OFF)**, no live
AArch64 seal was issued, and no dispatch class was retired.

#### Blocker 1 — CLOSED: the ABI import uses the canonical admission predicate

`pre_split_import_syscall_abi` (and its return-path twin `finalize_split_handled_syscall`) now
admit NR6/NR7 through `crate::kernel::boot::ipccall_direct_admission_enabled()` — literally the
same predicate the split dispatcher itself consults. No `ipccall_direct_proof_enabled()` call
survives anywhere in `src/arch/trap_entry.rs`, so AArch64 has **no architecture-specific
admission rule** left. The predicate is still `production || proof` and production is
`cfg!(target_arch = "x86_64")`, so on AArch64 it still resolves to the armed proof gate today:
a normal AArch64 boot keeps `nr = 0` and falls back byte-identically. When the production
constant is eventually widened, the import follows automatically instead of silently no-opping.

#### Blocker 2 — CLOSED: the handled split return takes no broad lock

`shared.with_cpu(cpu, |kernel| split_finalize_handled_syscall(kernel, cpu, frame))` is gone.
`split_finalize_handled_syscall` is now driven by an **exact entering task identity**
`SplitReturnIdentity { tid, asid }`, captured in `handle_trap_entry_shared` *before*
`try_split_dispatch_into_frame` runs and threaded to both finalize call sites (the `Ok` arm and
the handled-`Err(TrapHandleError::Syscall)` arm). Nothing after the direct transaction
re-discovers an unqualified "current task".

The return work is separated into:

* **Frame-only work, outside every lock** — resume PC from `last_vector_raw_elr()` with **no
  extra `+4`** (unchanged Stage 195B contract), `export_syscall_result_to_user_gprs`, the
  `args[0..2]` ← `x0..x2` resynchronisation, and all six diagnostic markers.
* **Two bounded rank-2 task-domain transactions** — `split_return_take_tls_split(id)` (exact
  incarnation validation + TLS-restore take) and `split_return_commit_context_split(id, ctx)`
  (the final post-export context commit). Both validate `t.tid.0 == id.tid && t.asid ==
  Some(id.asid)` and mutate nothing on a stale identity. Both go through
  `KernelState::task_return_split_mut_ptrs_from_raw`, which takes **one** rank-2 task lock over
  two same-domain storages (`tcbs`, `tls_restore_pending`).

**The pre-export save → restore → re-read round trip was proved redundant and removed** — not
merely relocated. `TrapFrame::apply_user_context(capture_user_context())` is an exact identity
pair (both move the same nine fields: `instruction_ptr`, `stack_ptr`, `user_gprs`, `arg0..arg5`
— nothing else), and `set_thread_user_context` / `thread_user_context` store and return
`tcb.user_context` verbatim. The pre-export save's only consumer was the read-back inside
`restore_arch_thread_state`, and the post-export save overwrites the result before anything can
observe it — so the round trip could only ever restore what it had just written. What is *not*
redundant, and is kept, is the TLS-restore take and the stale-incarnation bail (which still logs
`SCHED_ENTER_IDLE`, exactly as the legacy path did when `current_tid()` was absent, `0`, or had
no ASID; the export still runs).

Preserved byte-for-byte: success and canonical-error return lanes, ELR/SPSR/SP and all user
GPRs, x18 TLS restoration, stale-identity failure behaviour, and **every** existing AArch64
split class — DebugLog (NR 15) and FutexWake (NR 10) included, not only NR6/NR7. The path
**never** falls back to the broad path after a handled direct transaction.

*Census effect:* `src/arch/trap_entry.rs` drops 12 → 11 audited `with_cpu` sites; the tree total
falls 51 → **50**, `AUDITED_WITH_CPU_TOTAL` 41 → **40**, `CLASS_RUNTIME_REQUIRED` 46 → **45**.
No new broad-lock acquisition site was introduced anywhere.

#### Blocker 3 — STILL OPEN

`d6_genuine_enabled()` remains `cfg!(target_arch = "x86_64")`, unchanged and explicitly open.
The direct transaction only *enqueues* the woken task through the scheduler split seam, so this
does not stop an NR6/NR7 transaction completing; but on AArch64 the woken task's dispatch and
saved-frame resume still run under the broad lock, so the **end-to-end** wake is not yet
off-lock. This is the sole remaining gating item for an AArch64 production flip.

#### Executable proof

`stage199d_aarch64_readiness_audit` now pins blockers 1 and 2 as *closed* and blocker 3 as
*open*. `stage199d_split_return_without_broad_lock` adds 11 tests: the capture/apply round-trip
identity, the provably dead pre-export save, TLS exactness and take-once, stale-incarnation
rejection mutating nothing, the full saved context including the x18 TLS lane, the success and
error lanes, plus four structural guards — handled split finalization contains no `with_cpu`,
`with`, `KernelState` or broad-lock call; the entering identity is captured before the split
dispatch; import and dispatcher share one admission predicate; `d6_genuine_enabled()` is
untouched. `stage160c` / `stage160d` were re-pinned to the new contract, including a **negative**
pin that the removed round trip cannot creep back.

`qemu-system-aarch64` is still not installed here, so no AArch64 live run was possible — which
is consistent with this increment being structural preparation with the production default OFF.

### 8.6.12 AArch64 blocker 3 CLOSED structurally; live acceptance pending

The last blocker: the authoritative queue-advancing dispatch — the step that picks the next
runnable task and *actually resumes it* — was reachable only through `d6_genuine_enabled()`, a
compile-time x86_64 constant. An eligible NR6/NR7 transaction could complete off-lock, but the
**end-to-end** wake still finished under the broad lock on AArch64.

**The AArch64 production default remains OFF.** No flip, no live seal, no RISC-V work.

#### The two directions, classified

| direction | what happens | dispatch work published? |
| --- | --- | --- |
| **NR6** | the caller leaves `current` and commits `Blocked(EndpointReceive(reply_cap))` | **yes** — exactly one item, at that commit |
| **NR7** | the replying server **remains `current`**; the caller is woken/enqueued once inside the transaction | **never** |

NR7 returns through the narrow handled-return finalizer from §8.6.11 and forces no context
switch. That is enforced twice over: a reply never reaches the reply-blocked commit that
publishes, and `direct_dispatch::try_publish` independently REFUSES the `IpcReply` class, so the
contract holds even against a mistaken future caller.

The NR6 publication site is the reply-blocked commit itself — after Phase A removed the caller
from `current`, Phase B committed the blocked TCB and Phase C published the waiter. Publishing
earlier would name a block that had not happened yet; the ordering is pinned structurally.

#### The typed, generation-bearing work item

`DirectDispatchWork { outgoing_tid, outgoing_asid, blocked_generation, cpu, class }`.

The existing FutexWait/Yield deferrals record a bare TID, which suffices for those classes. It
does **not** suffice here: between publication and drain the caller may have been replied to,
timed out, exited, or had its TID reused by a replacement incarnation in another address space.
A bare TID cannot distinguish those. So `{tid, asid}` identifies the *incarnation*,
`blocked_generation` identifies the *block*, `cpu` confines the item to its publisher, and
`class` makes the NR6/NR7 distinction a type rather than a convention.

Publication is single-shot (per-CPU compare-exchange; a second publication declines rather than
overwriting) and the drain **takes** the item destructively — so a published item drives at most
one dispatch however many traps observe the CPU. That is the no-duplicate-wake edge.

#### The drain, outside the broad lock

1. revalidate the exact outgoing incarnation and its committed blocked state (rank 2);
2. **one** authoritative dequeue through the rank-1 scheduler seam;
3. mark the selected task Running (rank 2), then confirm the authoritative `current` slot agrees
   with the selection;
4. activate its ASID/TTBR0 through the same arch primitive the in-lock path uses, carrying the
   established AArch64 DSB/ISB/TLBI ordering;
5. restore its complete EL0 frame and x18 TLS state, plus — before the argument mirror — any
   parked blocked-syscall completion, byte-for-byte as the in-lock resume does;
6. return through the existing eret model, or enter the existing `idle_no_eret_loop()` primitive
   when nothing is runnable.

**One scheduler policy, not two:** steps 2 and 3 reuse the *existing* rank-1 queue-advancing
dequeue and rank-2 mark-Running seam that FutexWait and Yield already use, and the idle outcome
delegates to the same idle loop the normal path, the 195F FutexWait idle and the 200D-0C1 exit
idle all use. What differs is only that this drain takes **no broad lock**: the ASID activation
and the frame/TLS restore, which those drains obtain from a brief `with_cpu` re-acquire, are
obtained here from bounded rank-2 seams. Each seam acquires and releases before the next — no
nested rank acquisition. **Existing AArch64 FutexWait/Yield behaviour is unchanged**; this
increment added a path beside them.

To make step 4 possible without a `KernelState` mutation, the HAL's active-ASID record moved out
of `SelectedIsaHal` (reachable only under the broad lock) into a lock-free cell.
`SelectedIsaHal::active_asid()` now READS that cell, so this keeps **one** authority rather than
creating a second: an off-lock activation and an in-lock activation are observed identically by
every existing consumer.

#### Races: exhaustive and fail closed

`DrainOutcome` has no wildcard arm, so a new race must be named before the drain compiles:
`NoWork`, `Dispatched`, `Idle`, `StateChangedBeforeDrain`, `OutgoingAlreadyRunnable`,
`StaleIdentity`, `DispatchCurrentDisagreement`. Exactly one arm advances the run queue; every
other resumes nothing and mutates nothing. `Idle` is a **success**: the caller stays parked,
`current` stays clear, no frame is restored and no incoming task is fabricated. **No broad-lock
fallback exists anywhere after a direct transaction has committed.**

#### Admission

`d6_genuine_enabled()` is deliberately **unchanged and still x86_64-only** — it gates the D6
queue-neutral slice and three `exec_state` decisions whose x86_64 semantics must not move.
AArch64 is admitted by the canonical replacement,
`offlock_authoritative_dispatch_enabled()`: x86_64 answers exactly `d6_genuine_enabled()`,
AArch64 answers `ipccall_direct_admission_enabled()` (minus the D6-switch diagnostics), RISC-V
is not admitted. Because `ipccall_direct_production_enabled()` is x86_64-only, AArch64 resolves
to the armed proof/oracle gate: **an ordinary AArch64 boot publishes nothing and drains
nothing**, and proof/oracle confinement is retained.

#### Proof and limits

`stage199d_aarch64_offlock_dispatch` plus `kernel::direct_dispatch` carry the proof
obligations. **Live acceptance is pending:** `qemu-system-aarch64` is not installed in this
environment, so no AArch64 live suite could run; the production default is OFF for exactly that
reason.

### 8.6.13 Correctness repair of the post-lock dispatch

The §8.6.12 landing had four defects. Each is repaired below; none required weakening the
contract, and the AArch64 production default is still OFF.

#### (1) The publication protocol was a boolean

A single `PENDING` flag conflated three distinct conditions — *being written*, *readable*, and
*being read* — so it was only correct under an unstated non-reentrancy assumption. It is
replaced by an explicit per-CPU state machine:

```text
  EMPTY --publisher CAS--> WRITING --payload written, Release--> READY
  READY --taker CAS (AcqRel)--> READING --payload read--> EMPTY
```

A publisher claims only `EMPTY`; a taker claims only `READY`; the slot returns to `EMPTY` only
after the taker has copied the payload out. So a second publisher can never overwrite a slot in
`WRITING`/`READY`/`READING`, a second taker can never observe a half-written payload or
double-take a readable one, and a publisher can never begin overwriting a payload a reader still
holds. `PublishOutcome::SlotBusy` carries the state actually observed, so a decline is
diagnosable rather than anonymous.

#### (2) The `current`-clear is a DEBT, not an opportunity

This was the serious one. Once the NR6 commit removes the caller from `current`, **the CPU is
running nothing** and the trap frame the drain would `eret` through belongs to a parked task.
The previous drain treated its pre-mutation revalidation as a *verdict*: a caller that a reply or
timeout had made `Runnable` produced `OutgoingAlreadyRunnable`, the drain returned "declined",
and the CPU `eret`-ed through the stale frame with `current` still `None` and the woken task
still queued.

The revalidation is now an **observation** (`OutgoingObservation`), used for diagnostics only.
Settlement is unconditional: every taken debt ends in exactly one of

* `Settlement::Dispatched` — one task selected, activated and restored; or
* `Settlement::Idle` — the run queue was empty, so the established idle primitive is entered.

A wake before the drain does not cancel the debt; the woken caller is simply back on the run
queue, where the authoritative dequeue may select it like any other candidate. There is no
"declined" return path.

After the dequeue has mutated scheduler state (selected a task, set `current`, marked it
`Running`), a later failure — dequeue/`current` disagreement, or no saved context to resume —
**rolls that mutation back exactly** (status `Running` → `Runnable`; `current` cleared and the
task re-enqueued, via the existing `preempt_reenqueue_only_on` inverse) and then takes an
**explicit fatal path** that never returns to userspace. Partially committed scheduler state is
never returned through.

The one remaining no-debt exit is a **superseded lease** (below), where a later cycle
demonstrably owns settlement.

#### (3) `blocked_recv_generation` claimed protection it could not provide

The field is declared and read by the reply-timeout revalidation, but **nothing in the tree
increments it** — every TCB reports 0 forever, so it could not distinguish any two dispatch
cycles. Rather than change reply-timeout terminal arbitration (out of scope), the claim is
withdrawn and replaced by a dedicated **per-CPU dispatch lease**: a monotonically increasing
epoch opened at exactly one site — the `current`-clear commit that creates the debt — and carried
in the work item. `lease_is_current` then decides staleness for real: an item whose lease is no
longer this CPU's current lease belongs to a cycle already settled elsewhere, so it owes nothing
and must not dispatch. A hosted test asserts both halves: that the old coordinate is
indistinguishable across tasks, and that the lease is not.

#### (4) `ACTIVE_ASID` was one global cell

`TTBR0_EL1` and `CR3` are per-core registers, so "the active address space" is not a global
fact. A single cell let one core's activation overwrite another's, and would let a consumer on
CPU 0 compute a page-table root from CPU 1's ASID. The record is now a per-CPU table keyed by
`CpuId`, and the `Hal::switch_address_space` trait method takes the `CpuId` explicitly so the
key cannot be inferred wrongly. `SelectedIsaHal::active_asid_on(cpu)` replaces `active_asid()`;
all five consumers (x86_64 D6 diagnostics and the demand-paging CR3 correction) pass
`self.current_cpu()`. An out-of-range CPU index aliases no slot.

#### Coverage

Tests added or rewritten cover: wake-before-drain dispatching the now-runnable caller with the
debt taken exactly once; an exited/stale outgoing task still settling the CPU; no stale-frame
`eret`; transactional rollback after a partially committed dispatch, checked on all three
coordinates (queue, `current`, status); publisher, taker and recycle races, each driven
deterministically rather than by timing; independent active-ASID values on two CPUs; and the
absence of any broad-lock acquisition with the census held at 50.

Because the HAL authority changed globally, the **x86_64 live** core-boot and ServerDies
regressions were re-run in addition to the hosted battery.

### 8.7 One live receiver per endpoint (IPC-DISPLACE1)

An endpoint holds at most **one** published receive waiter — one `EndpointWaiterRecord
{ receiver: {tid, asid}, wait_generation }` — and that record is the only way delivery,
direct `IpcCall`/`IpcReply` claims and endpoint destruction find a blocked receiver.

**The defect this replaces.** Until IPC-DISPLACE1 the publication owner kept
last-receiver-wins: a second receiver blocking on the same endpoint replaced the first
receiver's record (WA3C2 retired the departing incarnation's ownership, but did not touch
the task). The replaced task stayed `Blocked(EndpointReceive)` with no record, so no
delivery, claim or destroy could ever reach it again. An untimed receiver was stranded for
good, and a timed one was released only by its deadline.

**The rule.** `IpcSubsystem::publish_endpoint_waiter`, the one publication owner shared by
both receive routes, decides before it mutates anything:

| Existing record | Arriving record | Result |
|---|---|---|
| none | any | published (`Published`) |
| receiver A, generation g | A, generation > g | A's own older record is superseded (CLAIM(Teardown) → CANCEL → RETIRE, then ARM) |
| receiver A, generation g | A, generation ≤ g | refused: `ReceiverAlreadyWaiting` |
| receiver A | a different `{tid, asid}` (including the same TID in another address space) | refused: `ReceiverAlreadyWaiting` |
| none, but an in-flight direct transaction holds a claim | any | refused: `WaiterOwnershipBusy` (unchanged) |
| a record whose ownership belongs to a superseded endpoint generation (not live) | any | the stale incarnation is retired and the arriving record published (unchanged) |

A record is *live* when its exact incarnation, keyed at the current endpoint generation,
is armed and unclaimed in the ownership table
(`IpcSubsystem::waiter_ownership_record_is_live`). Every receiver a production path
publishes stays in that state until its record is removed. A refusal returns before the
superseded-generation retirement, the ownership pre-flight,
the direct-ack lease release and the waiter census. So the live receiver's record,
generation, ownership slot, lease and census entry are exactly as they were, and the live
receiver is neither woken nor cancelled. There is no second table and no queue of
receivers. Endpoint-generation checks and the retirement of a destroyed endpoint's stale
incarnation are unchanged.

**The refused receiver.** Both routes unwind its block exactly and answer the syscall:

* the split route (`try_split_blocking_ipc_recv_into_frame`) runs
  `recv_block_unwind_exact_split`, which clears the receive state and deadline on the exact
  `{tid, asid, wait_generation}` incarnation, then restores it as this CPU's current task
  (or queues it). It then settles once through `recv_settle_after_unwind`, so the answer
  reaches the refused task's own frame or saved continuation, never another task's;
* the broad route (`block_current_on_receive_with_deadline`) reverses rank 2 (`Runnable`,
  deadline cleared) and rank 1 (re-placed, redispatched), the same unwind its
  `WaiterOwnershipBusy` arm uses. It used to answer `WrongObject` and leave the task
  `Blocked` (audit item A4).

**User-visible ABI.** `IpcRecv` (NR 2) and `IpcRecvTimeout` (NR 5) return **`QueueFull`
(6)** when another live receiver already waits on the endpoint. No syscall number, error
value or layout changed: `QueueFull` already existed, and no receive path returned it
before. `WouldBlock` was rejected because `yarm-user-rt`'s `ipc_recv`/`ipc_recv_v2` map it
to `Ok(None)` ("no message"), and a caller would retry straight into the same refusal.
`QueueFull` passes through as `Err(QueueFull)`. Every in-tree server receives each endpoint
from one task, so no default workload observes the new answer.

**Known transient.** The off-lock receive-timeout drain marks a timed-out receiver
`Runnable` at rank 2 and removes its record at rank 3. A different receiver that publishes
in between is refused with `QueueFull` even though the old receiver has just stopped
waiting. The window is bounded by that drain and the refused caller may retry. The same
receiver blocking again in that window has a newer wait generation and is admitted.

**Telemetry (IPC-DISPLACE1-MARKER1).** The split route's exact unwind
(`recv_block_unwind_exact_split`) serves four causes: the queue-publication race
(`QueueNonEmpty`), the ownership-busy refusal, the receiver-already-waiting refusal and the
deadline-reservation refusal. It therefore names none of them; its own
`D2_RECV_SPLIT_UNWIND_OK` / `_FAIL` lines attest the unwind. Each cause is reported by its
caller:

| cause | race pair `D2_PUBLISH_RACE_UNWIND` + `D2_RECV_WAITER_RACE_UNWIND` | settle line | `IPC_RECV_BLOCK_SPLIT_FAILED_CLOSED` |
|---|---|---|---|
| queue-publication race | yes | `reason=queue_non_empty` (`_unwound` when not restored) | no |
| ownership busy | no | `reason=waiter_ownership_busy` (`_unwound` when not restored) | no |
| receiver already waiting, unwind restored | no | `reason=receiver_already_waiting answer=6 outcome=restored resumable=1` | no |
| receiver already waiting, unwind not restored | no | same reason, `resumable=0` | **yes** |
| `InvalidEndpoint` (defensive) | no | `reason=publish_refused` | **yes** |
| deadline reservation refused | no | `reason=deadline_reservation` | no |

The settle line is written by `recv_settle_after_unwind` after the unwind's outcome is known,
so a settled refusal is never reported before the unwind authorizes it. `FAILED_CLOSED` is
still a zero gate (U9-RX4). Before MARKER1 both markers fired on every competing-receiver
refusal, which made any boot that exercised the refusal fail its core smoke.

**Grading the race (IPC-D2-RULE1).** The race pair is no longer a blanket hard blocker. Every
smoke and witness grader runs `scripts/check-d2-publish-race.py`:
- **Broad route (`endpoint=<index>`): always stop-ship.** It is the only increment of
  `d2_publish_race_unwinds`, which stays 0.
- **Split race (`endpoint=split`): accepted only when attributed one-to-one** to:
  - one wait of the receiver;
  - one companion;
  - one exact, restored unwind settled `queue_non_empty`;
  - one delivery of a record queued on that endpoint;
  - for a call, one committed reply, by the record's exact (index, generation) and from its bound
    responder: a settled direct commit (`settled=1`; a refused `settled=0` counts zero), a
    capability settle, or a queued reply (`IPC_REPLY_QUEUED_SPLIT_OK`) (IPC-D2-SETTLE1).
- **The evidence.** Within the receiver, its own printk program order. Across CPUs, record
  identity only.
- **Orphans, duplicates and fail-closed receives** are defects. A race the trace cannot attribute
  is `unverified`, and also fails. The rule is `doc/AI_AGENT_RULES.md` §14.3.
- **A queued message that owes no reply (STORAGE-TRANSPORT1, checker rule Q).** A send or a
  queued reply carries no call record, so the trace needs another identity. Every endpoint
  enqueue (`Endpoint::send`, the one queue every enqueue route ends in) stamps the entry with
  `q=index/generation/seq` under the IPC lock and prints `IPC_EP_ENQ q=… sender=… kind=call|msg`.
  - The identity travels with the entry and is never copied to user space or compared by
    message equality.
  - A receive route prints `IPC_RECV_QUEUED_DELIVERED tid=R q=… route=…` only after its user
    writeback succeeded, and `IPC_RECV_QUEUED_TAKE_ROLLED_BACK` when the taken message was
    consumed without reaching the receiver.
  - The checker accepts such a race only with exactly one enqueue and one delivery of that
    identity, on the receive's endpoint, and no rolled-back take of it. A take that rolled back
    is never a delivery. Without the identity (any trace from before it existed) the race stays
    `unverified`.

**Live witness.** `scripts/qemu-ipc-displace1-witness-smoke.sh <arch> <smp>` boots the
shared-region oracle kernel and an `ipc-displace1-witness` initramfs with
`yarm.ipc_displace1_witness=1` (default off; slot-5 selector 17). Init's threads R1 and R2
receive on one disposable endpoint and init sends, for 16 rounds plus a final round in which
R2 receives normally. `scripts/grade-ipc-displace1-witness.py` grades the boot from the
kernel's own markers: per round, R1's block, the owner's refusal naming R1's wait generation,
R2's exact unwind and settle on one CPU, one delivery to R1 and one wake of R1. Placement
comes from the markers, never from assumptions. It also requires the unmodified core smoke
to pass. `scripts/ipc-displace1-gate-controls.sh` replays mutated witness logs through the
real core smokes and the grader. A legit log passes. These fail: fail-closed, publish race,
missing unwind, duplicated or missing delivery, and renamed diagnostics.

**Coverage.** `kernel::boot::tests::ipc_displace1` drives the real blocking receive. On the
broad trap route it covers: refusal and exact restore, delivery to the live receiver,
destroy releasing it exactly once, timed live receivers and timed competitors, and repeated
competition. It drives the split route's three phase owners plus its exact unwind on one
CPU and across two CPUs. It also covers the record-level generation rule, a live claim
staying `WaiterOwnershipBusy`, and a source guard on both routes' refusal arms. MARKER1
guards pin the telemetry rules: the shared unwind names no cause, the race pair is logged
by the race only, and a refusal is fail-closed unless its unwind restored it.

### 8.8 Notification lifetime (NOTIF-LIFETIME1)

**Contract.** A Notification is a shareable IPC object. The incarnation `{index, generation}`
exists while at least one live capability names it. Removing a capability gives back that
capability's reference and nothing more. Revocation still removes the capability's delegation
subtree under the existing rules, and each removed capability gives back its own reference. The
object is destroyed only when the last reference goes. A capability naming any other generation
of the slot cannot destroy, modify or decrement the incarnation that occupies it. This holds for
SIGNAL and RECEIVE caps, same-process copies, cross-process delegation, fork inheritance and IPC
cap transfer. Holding a capability does not confer destruction of an object others still hold.

**Accounting.** `IpcSubsystem::notification_refs[i]` counts the references on the incarnation
whose generation is `notification_generations[i]`. It lives with the object at IPC rank 3 and is
changed only by the two bodies in `src/kernel/boot/notification_lifetime.rs`:

* **reserve** runs at rank 3 *before* a capability is inserted at rank 4. It refuses an empty
  slot (`WrongObject`) and a different generation or a zero count (`StaleCapability`). Zero is
  terminal, so no publication can resurrect a destroyed object.
* **release** runs at rank 3 *after* a capability was removed at rank 4, and is THE destruction
  owner. In one rank-3 critical section it compares the generation, decrements, and at zero
  clears the IRQ routes naming the slot, takes the waiter, removes the object and advances the
  generation once. A mismatch, an empty slot or an over-release changes nothing. The retired
  waiter is woken after rank 3 is released, through the existing exact-identity wake.

Because a reference is always taken before its capability can be seen and given back only
after it has gone, the count is never below the number of visible capabilities. Ranks 3 and 4
are never held together. The linearization points are:

* publication: the rank-3 reserve;
* removal: the rank-4 slot clear;
* destruction: the rank-3 release that reaches zero.

A removal whose release is still owed only keeps the object alive a little longer.

**Owners.**

* *Insertion* — each reserves first and gives the reference back on every refusal:
  `create_notification` (one creation hold for the duration of its two mints),
  `mint_capability_in_cnode`, the split mint seam `mint_capability_with_memory_ref_split`
  (which carries transfer materialization), broad delegation (also fork and spawn), and the split
  spawn owner's mint and delegation.
* *Removal* — each reports exactly what it removed and releases it:
  `CapabilitySpace::revoke_reporting` (root and every derived descendant), the broad revoke, leaf
  delete and direct revoke, both split revoke commits, the split mint rollback (only for a slot
  it actually cleared), the provisional-cap release, `release_delegation` (broad and split), the
  broad cnode cleanup, and the no-alloc reap that drops a cspace whole.
* The process-cnode grant is released only before anything is minted into its space.

`kernel::boot::tests::notif_lifetime1::every_cspace_mutation_site_is_an_accounted_owner` pins the
site counts and the reserve-before-publish order.

**A transfer in flight holds no reference.** Materialization delegates from the sender's
capability. If the sender has given up every capability before the receiver materializes, the
object is gone and nothing is materialized.

**Coverage.** Hosted, broad and split:

* `irq_generation1` G1–G6 plant a capability the accounting never counted, because no
  production path can make one, and prove the owner is generation-exact;
* `irq_generation1_lifetime` L1–L3: a second holder's revoke or exit leaves the first
  holder's object;
* `notif_lifetime1`: transfer, recursive revocation, failed mint / delegation / fork /
  creation, the reserve/remove interleavings, stale publication onto a reused slot, and the
  site census.

Every step checks that references equal the live capabilities naming the incarnation. Live
coverage comes from the UART/PL011 IRQ witnesses, the only production creator: creation, the
cross-process mint into init, the bind and delivery. No default image creates a Notification,
and no live path revokes or reaps a Notification holder.

### 8.9 Notification waiter (NOTIF-WAITER1)

**Contract.** A notification incarnation has at most one blocking receiver.
`IpcSubsystem::notification_waiters[i]` names it as `{tid, asid, wait_generation}`. Every
decision about the slot is taken at IPC rank 3 by `src/kernel/boot/notification_waiter.rs`, in
one critical section that also sees the incarnation's generation and its event queue:

* **immediate take.** The capability's generation is compared in the same acquisition as the
  take, so an older capability never consumes a newer incarnation's event.
* **publication.** It happens after the receiver is `Blocked(EndpointReceive)` and its receive
  wait generation has been bumped, so a signal that finds the record can always wake it. In
  order:
  1. a gone or recycled incarnation refuses (`StaleCapability`);
  2. a queued event is consumed for the receiver, because the signal raced the block;
  3. another receiver's record refuses (`EndpointQueueFull`), and so does the same receiver's
     record unless the new block has a strictly newer wait generation;
  4. otherwise the record is published.
* **stale reclaim.** A record is live only while its exact `{tid, asid}` task is
  `Blocked(EndpointReceive)` under the record's wait generation. A competing record is tested
  at task rank 2, before rank 3 is re-entered. If it is stale, the decision is retaken and may
  replace exactly that record. The wait generation only grows, so a record that is once stale
  stays stale. A record left behind by any wake therefore never locks out the next receiver.
* **removal.** Each removal matches the complete `{tid, asid}`, never a bare TID. This covers
  the signal's take, destruction (NOTIF-LIFETIME1, §8.8), task teardown, the broad timeout scan,
  the reap and exit claim body, and the split receive-timeout settle. A record of a different
  incarnation that shares the numeric TID is left alone; the signal's exact proof never wakes
  it, and the next receive reclaims it.

**No lost event.** Either the receiver consumes an available event, or it is the published,
wakeable waiter. The signal side is unchanged: the broad route and the split IRQ delivery queue
the event and take the record in one rank-3 acquisition, then wake through the exact-identity
proof. So:

* a signal before publication is found by step 2;
* a signal after publication finds the record.

**Restoration.** Every unpublished outcome (gone incarnation, event taken, competing receiver)
restores the receiver through the receive family's unwind: `wake_tid_to_runnable`, which
disarms its timeout and enqueues it, then `dispatch_next_task`. This is the IPC-DISPLACE1
refusal shape. A published receiver that a timeout or teardown settled in the window between
the block and the publication is no longer parked. Its exact record is retracted, so the
timeout's wake stands and nothing stale remains.

**Lifetime.** A waiter holds no reference. The final capability release still destroys the
object, retires the waiter and wakes it (§8.8).

**Reachability.** No syscall reaches the blocking notification receive on any ISA or build:

* NR 2 and NR 5 validate an endpoint capability before any receive (`validate_endpoint_right`
  answers `WrongObject` for a notification);
* the witness builds' only notification door is the non-blocking NR 5 probe, which publishes no
  waiter.

This is a kernel primitive repair, proven hosted. The live UART/PL011 witnesses exercise the
unchanged signal delivery.

**Coverage.** `kernel::boot::tests::notif_waiter1`:

* N1–N3, the defects, which fail on `dc5c8fd`;
* first-receiver survival, exactly-once delivery and restoration of the refused receiver;
* wait-generation supersession and stale reclaim;
* signals before and after publication, broad and split (the split delivery entered for CPU 1);
* production timeouts in the window and after publication;
* exit, death and destruction during a wait, and the new incarnation left untouched;
* recycled-identity teardown and repeated signals;
* reference accounting and the generation-checked take;
* a structural guard that only the owner publishes and no removal matches a bare TID.

The handshakes run at a test-only hook between the block and the publication. Multi-receiver
FIFO queues are out of scope.

### 8.10 IRQ binding (IRQ-AUTH1)

**Authorities.** Five things are kept apart:

1. **Signal authority** is a Notification capability with SIGNAL.
2. **Line authority** is `CapObject::Irq { line }` with SIGNAL. It is the line's only source.
   Only the kernel mints one (`mint_irq_cap`, `mint_irq_cap_for_task`), no syscall can, fork
   never inherits one, and delegation (`grant_driver_irq`) cannot widen it.
3. **Binding ownership** is the route's owner: the cnode and the generation-bearing `CapId` of
   the IRQ capability the binding was made with.
4. **The Notification's lifetime** belongs to NOTIF-LIFETIME1 (§8.8). A route holds no
   reference.
5. **The IRQ capability's lifetime** follows ordinary capability revocation and reaping.

**Binding.** `bind_irq_notification(irq_cap, notification_cap)` takes both capabilities. It
resolves them in the caller's own cnode in one rank-4 snapshot, and never takes a raw line
number. The line must be below `MAX_IRQ_LINES` and must not be kernel-owned
(`FIRST_DEVICE_IRQ_LINE`):

* x86_64: line 0 is the LAPIC timer vector;
* AArch64: INTIDs below 32 are SGIs and PPIs;
* RISC-V: PLIC source 0 means "no interrupt".

One rank-3 decision (`bind_irq_route_locked`) checks the incarnation's presence and exact
generation, and the line's occupancy, and then publishes. There is no interval between the
generation check and the route write. An occupied line is never redirected:

* the same incarnation is an idempotent success, which keeps the original owner;
* any other target is refused (`EndpointQueueFull`), unless the occupying owner was proved dead
  at rank 4.

A failed bind changes nothing.

**Lease.** `irq_routes[line]` holds `{notification incarnation, owner}`. It lives exactly while
both are live.

* **When the Notification goes:** its final release clears the routes naming it, inside the
  destroying critical section.
* **When the owner goes:** every capability removal already reports what it removed through
  NOTIF-LIFETIME1's removal report. The report now also records IRQ lines. Both releasers
  (`release_notification_refs`, `_split`) revalidate those lines after rank 4 and clear each
  route whose owner no longer resolves. This covers:
  * revoking the owner;
  * a subtree revoke containing it;
  * the split revoke;
  * the reap that drops the owner's cspace.
* **Revoking a delegated copy or a sibling** leaves the route, because the owner still
  resolves.
* **A concurrent owner removal during a bind:** the bind rechecks its owner after publication
  (rank 4) and retracts its exact record. Either the recheck sees the removal, or the removal's
  revalidation sees the route.
* **Transfer:** a binding is never transferred. Once the old lease ends, a holder of the line's
  authority binds afresh.

A stale capability cannot change a newer binding: retraction and stale replacement act only on
the exact record they were given.

**Delivery.** The broad `route_external_irq` and the split `deliver_external_irq_split` check the
route's generation in the same acquisition that signals. A route can never deliver into a
replacement incarnation.

**Reachability.** No syscall binds a line. The only production caller is the default-off
UART/PL011 witness provisioning. It mints line authority through the internal path, binds with
it, and gives init RECEIVE only.

**Coverage.** `kernel::boot::tests::irq_auth1`:

* B1–B10;
* stale-owner reclaim;
* stale-teardown exactness;
* the provisioning shape;
* a structural guard that only `irq_binding.rs` publishes a route and that both releasers
  revalidate.

The UART/PL011 witnesses bind and deliver live on all three interrupt controllers.

**Not changed.** A full notification queue still propagated `EndpointQueueFull` out of the
interrupt, and the port then halted after acknowledging it. IRQ-DELIVERY1 resolved this (§8.11).

### 8.11 IRQ delivery saturation (IRQ-DELIVERY1)

**Contract.** An authorized interrupt delivered to a live routed Notification always ends in one
of these:

* a queued event;
* a retained pending indication for its line;
* a settled refusal that already existed: the route is gone, or the target incarnation is gone.

None of them is an error, and none reaches the trap as one. There is no ending in which the
queue is full, the interrupt is acknowledged, and the event is forgotten.

**State.** A Notification keeps its bounded `irq_queue` (`max_depth` events in arrival order).
It also keeps `overflow_pending`, one bit per IRQ line (`MAX_IRQ_LINES <= 64`, checked at compile
time).

* `send_irq(line)` queues only while no bit is set and the queue has room.
* Otherwise it sets the line's bit and reports `IrqSignal::Coalesced { newly_pending }`.
  `newly_pending` is false when the line was already pending.
* While any bit is set the object stays in coalescing mode. A busy line cannot refill the queue
  and starve a line that overflowed.
* Its only remaining `Err` is a line no route can carry (an internal invariant).

**Receive.** A receive takes the oldest queued event first. With the queue empty, it takes the
lowest pending line and clears exactly that bit. The message is the same either way: the line,
in the header and the payload, so the ABI is unchanged.

A pending line means "at least one interrupt on this line since its last event". Coalesced
interrupts are counted by nobody: a driver that needs a count reads its device.

**Ordering.** Every signal and receive runs inside the IPC rank-3 critical section that owns the
object, so they are totally ordered. A signal for line X after the receive that cleared X's bit
sets it again (or queues). An earlier consumption cannot erase what a later signal published.

The state belongs to the incarnation:

* destruction removes the object with its queue and its bits;
* a replacement starts empty;
* the route generation check (§8.10) keeps an old route from delivering into it.

**Outcomes.**

* The split delivery (`deliver_external_irq_split`) reports `IrqDeliveryOutcome::Coalesced
  { notification_idx, generation, newly_pending }`, marker `coalesced`, with no propagated
  error. The bridge settles it as success.
* The broad delivery (`signal_notification`) returns `Ok`.
* `Failed` now means only an invariant failure.
* No other error class changed meaning: `TrapHandleError` is not suppressed and no other
  `KernelError` became success.
* A saturated interrupt does not touch the trapframe, the PC, the return value or the
  scheduler placement.

**Completion.** The single completion owner (`InterruptCompletion::complete`) runs exactly once for
every ending, saturated or not:

* x86_64: the LAPIC EOI;
* AArch64: the claimed INTID's GICC_EOIR, still written by the vector tail;
* RISC-V: the PLIC completion paired with its claim.

The pending indication is kernel state, not controller state. Nothing is left unacknowledged
for the device to re-raise.

**Not changed.** These are out of scope:

* no syscall, capability type, rights bit, lock, or unbounded storage;
* no driver masking or acknowledgement protocol;
* no binding API.

A level-triggered device that keeps its line asserted re-raises after every completion whether
or not the queue is full. That is driver work (device acknowledgement or masking), recorded in
`doc/KERNEL_UNLOCK_DEFERRED_DEFECTS.md`.

**Coverage.**

* `kernel::boot::tests::irq_delivery1`:
  * Q1–Q7: nonfatal for user and idle origin, bridge, ordinary delivery unchanged, two
    lines, destruction;
  * exact completion on both tokens;
  * interleavings I2–I8 at the rank-3 linearization point;
  * starvation;
  * both producers;
  * the object owner.
* The default-off `irq-saturation-witness` drives real device interrupts past a full queue on
  all three interrupt controllers, through `scripts/qemu-irq-saturation-witness-smoke.sh` and
  `scripts/grade-irq-saturation-witness.py`.

### 8.12 Endpoint sender-waiter identity (IPC-SENDER-ID1)

A sender parked on a full or synchronous endpoint is a `SenderWaiter` carrying one
**blocking-send cycle**, `{tid, asid, send_generation}` (`SenderWaiter::wake_target`).

**Ending a cycle.** There is one rank-2 claim, `sender_waiter::claim_blocked_send_cycle_locked`,
and both ways a cycle can end make it:

* a receiver that consumed the message, through each of the three receiver-side seams
  (`apply_blocked_sender_wake`, `apply_split_sender_wake_plan`,
  `apply_split_sender_wake_plan_split`);
* the send-timeout drain (`drain_send_timeout_post_work`).

The claim succeeds only while that exact incarnation is `Blocked(EndpointSend)` with that
generation. (The timeout's deadline condition was also checked here until SEND-TIMEOUT-ARB1
moved it into the drain, before the withdrawal; see §8.13.) In the
same acquisition it parks the cycle's completion (success or `TimedOut`), makes the sender
`Runnable` and disarms its deadline. Whoever claims first ends the cycle. Every later claimant is
refused with no mutation.

Only a successful claim is followed by the wake. A refused claim wakes nothing, publishes nothing
and is not an error, so a receive that already holds the message never fails because of it. A
target is therefore never applied to another cycle: neither a newer blocking send of the same
task nor another task. An ASID-less sender (a kernel sender) is the cycle with `asid: None`. It is
claimed only by a TCB whose ASID is also `None`, and is woken without a completion.

**Removing waiters.**

* *One cycle* (the timeout): `remove_sender_waiter_for_cycle_locked` matches the whole triple.
* *A task* (exit, death and reap: `clear_ipc_waiters_for_tid` and
  `reap_claim::clear_ipc_waiters_for_identity_locked`): `remove_sender_waiters_for_task_locked`
  matches the numeric TID, by proof rather than by convenience:
  * a TID names one TCB for the life of the system;
  * registration of an existing TID is a no-op, and the dynamic allocator never returns a TID
    a TCB still carries;
  * no production path removes a TCB that went live from the table (the one slot-clearing
    owner, `spawn_reservation::clear_reservation_slot`, only clears a reservation or an undone
    thread spawn that never ran).

  Every waiter carrying the TID therefore belongs to the TCB being torn down, whatever ASID or
  generation it recorded, and removing all of them is the lifecycle contract. Matching a stored
  ASID instead would leave such a waiter with nobody to remove it.

Both removals compact the queue, as a receiver's take does, so a later sender never overtakes an
earlier one. A removed waiter that still owns a transfer envelope is settled once, after rank 3 is
released, by whoever removed it. A waiter a receiver took is the receiver's, and no later removal
finds it.

**Not changed.** These stay as they were:

* receiver arbitration, the endpoint queue and the ABI;
* the timeout's order: claim at rank 2, then remove at rank 3. A timeout that claimed after a
  receiver already took the waiter still ended the cycle with `TimedOut` although the message was
  delivered. SEND-TIMEOUT-ARB1 reversed this order (§8.13).

**Coverage.**

* `kernel::boot::tests::ipc_sender_id1`, which uses real blocking sends, the production take and
  timeout pipeline, and all three seams, in two-CPU orders. It covers:
  * S1: a TID is never recycled;
  * S2: a stale wake against a newer cycle;
  * S3: timeout against receive;
  * S4: a dead sender;
  * S6: repeated cycles;
  * arrival order;
  * the ASID-less cycle;
  * the claim and both removals at the owner.
* `...::shared_region::ipc_sender_id1_envelope` (S5): envelope and pin ownership.

### 8.13 Blocked-send arbitration (SEND-TIMEOUT-ARB1)

A blocking-send cycle's message travels inside its `SenderWaiter`, so **the waiter is the cycle's
arbitration token**. The one irrevocable step of a cycle is the rank-3 removal of its exact waiter.
Whoever performs that removal owns the cycle: its ending, and every obligation its message still
carries (delivery, or cancelling a transfer envelope and its pin).

| Remover | Then |
|---|---|
| a receiver's take (consume, or refill into a freed buffered slot) | delivers the message, then claims `Consumed` at rank 2 and wakes only a claimed cycle (§8.12) |
| the send-timeout drain (`remove_sender_waiter_for_cycle_locked`) | claims `TimedOut` at rank 2, settles the envelope the withdrawn message carried, and wakes only if it claimed |
| `destroy_endpoint` | settles each removed waiter's envelope, then ends each cycle with the `WrongObject` code |
| nobody: the broad block could not publish its waiter (Phase C refused) | no waiter will ever exist, so the blocker ends its own cycle with the refusal's error code, wakes the sender and dispatches |

Death ends a cycle without a claim (the exit sweep removes the task's waiters by TID, §8.12).

**The timeout drain** (`SharedKernel::drain_send_timeout_post_work`) runs these steps:

1. **Not due:** `now < deadline` is refused before any lock.
2. **Precheck, rank 2, read-only:** the exact `{tid, asid, send_generation}` must still be
   `Blocked(EndpointSend)`. Stale work is refused here with no mutation.
3. **Withdraw, rank 3:** remove the exact waiter. This is the arbitration point. If no waiter
   matches (a receiver already took it, it is not yet published, or the cycle is over), nothing
   is mutated and the deadline stays armed.
4. **Claim, rank 2:** this is uncontested, because nothing else can end a cycle whose waiter this
   drain holds. The claim no longer checks the deadline; the drain checked it in step 1.
5. **Settle** the withdrawn message's envelope, once, after rank 3 is released.
6. **Wake** at rank 1, only if step 4 claimed.

The claim in step 4 fails only if the sender stopped being blocked in this cycle between steps 3
and 4. That needs a death, and a death ends the cycle without a claim. The drain then still settles
the envelope and wakes nobody, so nothing is stranded or leaked.

**The pre-publication window.** On the broad in-lock route the sender is made
`Blocked(EndpointSend)` with its deadline armed (Phase B) before its waiter is published (Phase C).
On SMP this is the production route, because the off-lock publication is refused when more than
one CPU dispatches. A timeout in that window finds no waiter and changes nothing. The waiter is
then published for a live cycle, and a later timer pass (or a receiver) ends that cycle. No waiter
ever outlives its cycle.

**The parked envelope.** The in-lock route now returns `BlockingSendProducerOutcome::BlockedInLock`
when it parks the sender. The `IpcSend` syscall still reports `WouldBlock`, and the legacy route
maps the variant to `Err(WouldBlock)`. What changed is that the syscall no longer releases the
transfer envelope: the parked waiter owns it. Before this change, a parked capability send's
waiter named an envelope the syscall had already given back.

**The result always agrees with the message.**

* A sender sees `OK` exactly when a receiver obtained (or was refilled with) its message.
* It sees `TimedOut` exactly when no receiver ever can.
* It sees an error when its endpoint was destroyed or its waiter could not be published.

There is no wall-clock tie-break. At or after the deadline the winner is whichever of the take and
the withdrawal reaches the waiter first.

**Not changed:**

* receiver arbitration and the endpoint queue;
* the public error codes and message layouts;
* the locks, ranks and capacities (no acquisition is nested);
* notifications and IRQs;
* the endpoint-removal index-space observation.

**Coverage.**

* `kernel::boot::tests::ipc_sender_id1::send_timeout_arb1`:
  * R1 (all three receiver seams) and R4 (refill): a timeout inside the receiver's take→claim
    window;
  * R2: a receiver inside the drain's withdraw→claim window;
  * R3: a timeout in the Phase B→C window;
  * R5: a parked capability send through the real `IpcSend` syscall;
  * R6: the deadline boundary;
  * R7: stale work of an older cycle;
  * R8: a dead sender;
  * a refused publication;
  * endpoint destruction.
* `...::shared_region::send_timeout_arb1_envelope`:
  * R5b: the envelope and pin after a timeout lands on a taken waiter;
  * R9: a failed claim after the withdrawal.

The windows a production function does not return across are entered through test-only phase
hooks (`sender_waiter::send_arb_phase_hook`, `cfg(test)`):

* between the broad block's Phase B and Phase C;
* between the drain's withdrawal and its claim.

### 8.14 Provisional endpoint rollback (ENDPOINT-ROLLBACK1)

A failed spawn gives back its service endpoints through
`spawn_ipc_cap_txn::remove_unpublished_endpoint_locked`. The policy
(`spawn_txn::release_service_endpoint_grant`) first revokes both of the grant's capabilities,
together with their delegated children, and only then removes the endpoint.

The removal consults only the endpoint's own state:

* **The exact incarnation:** `endpoints[index]` is occupied and `endpoint_generations[index]`
  equals the token's generation. Otherwise the result is `Stale`: the token owns nothing, and a
  replacement in the slot is never touched.
* **No receiver waiter:** `endpoint_waiters[index]` is empty.
* **No parked sender:** `endpoint_sender_waiters[index]` is empty.

If either waiter check fails, the result is `Published` and nothing is mutated; the endpoint then
belongs to `destroy_endpoint`. Otherwise the slot is cleared and the generation advances.

**Object namespaces are not compared.** An IRQ route names a Notification incarnation
`{index, generation}` (§8.10). Endpoints and Notifications have independent slot indexes and
generations, so a route can never refer to an endpoint, and the removal does not consult
`irq_routes`.

Until ENDPOINT-ROLLBACK1 the removal refused any endpoint whose slot number equalled a routed
Notification's index. A failed spawn then kept that endpoint allocated for good, while its
capabilities were already revoked and nothing could ever name it again.

**Not changed:**

* `IrqRoute`, Notification lifetime and delivery, and binding ownership;
* the rollback order (capabilities, then the endpoint) and the token semantics;
* the rank-3 ownership of the removal;
* `destroy_endpoint`.

**Coverage.** `kernel::boot::tests::endpoint_rollback1` uses real Notifications bound to real lines
through line authority, real deliveries, a real blocked receiver and a real parked
capability-bearing sender. It covers:

* E1: a same-index route, through the broad and the split adapters;
* E2: a route at another index;
* E3: a blocked receiver;
* E4: a parked sender with its envelope;
* E5: a stale token;
* E6: repeated reuse of one slot;
* E7: several routes;
* E8: the real spawn transaction, failing at its commit through a failure-injecting owner set.

---

## 9. Authoring rule

Future IPC changes must update this doc and the relevant per-syscall ABI
in `doc/SYSCALL_ABI.md` (or the typed codec in `doc/VFS.md` §6).
Do **not** create new `IPC_*` / `SHARED_IPC_*` / `STAGE_*` fragment files —
`tests/doc_fragmentation_guard.rs` enforces this. Closed
phase / milestone outcomes belong in `doc/PROJECT_HISTORY.md`.
