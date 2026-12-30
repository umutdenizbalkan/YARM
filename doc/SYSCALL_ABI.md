<!-- SPDX-License-Identifier: Apache-2.0 -->

# YARM Syscall ABI v17 (Frozen Contract)

- ABI Version: `17`
- Public syscall count: `23` (`0..=22`)
- Kernel dispatch table count: `32` (`SYSCALL_COUNT`, slots `0..=31`)

## Public ABI v17 syscall numbers

`SYSCALL_COUNT` in the kernel is the dispatch-table size, not the public ABI
count. The current public ABI v17 surface is the contiguous user-callable range
`0..=22` (**23 slots**). Some public slots still enforce capability or control
plane policy and can return `MissingRight`; that does not make them private
kernel-extension slots.

| Nr | Name | Public ABI status |
|----|------|-------------------|
| `0` | `Yield` | public |
| `1` | `IpcSend` | public, endpoint capability/right checked |
| `2` | `IpcRecv` | public, endpoint capability/right checked |
| `3` | `VmMap` | public, capability-targeted YARM-native VM map syscall |
| `4` | `TransferRelease` | public, releases a recv auto-mapped shared-memory transfer |
| `5` | `IpcRecvTimeout` | public, bounded non-blocking receive with scheduler-yield retry budget |
| `6` | `IpcCall` | public, send with kernel-minted ephemeral reply-cap transfer |
| `7` | `IpcReply` | public, consumes a reply-cap and sends reply to the bound caller endpoint |
| `8` | `ControlPlaneSetCnodeSlots` | public control-plane ABI; policy-gated by `control_plane_set_process_cnode_slots`, non-authorized callers receive `MissingRight` |
| `9` | `FutexWait` | public (`arg0=addr`, 4-byte aligned; `arg1=expected`, `u32`; `arg2=flags`; `arg3=deadline_ns`, an absolute `CLOCK_MONOTONIC` instant, read only with `FUTEX_FLAG_TIMED`; `arg4=mask`, a nonzero `u32`, read only with `FUTEX_FLAG_BITSET`) — FUTEX-FOUND1, timed form FUTEX-TIME1, absolute deadline and bitset FUTEX-ABS-BITSET1 (ABI v13) |
| `10` | `FutexWake` | public (`arg0=addr`, 4-byte aligned; `arg1=count`, `u32`; `arg2=flags`; `arg4=mask`, a nonzero `u32`, read only with `FUTEX_FLAG_BITSET`) — FUTEX-FOUND1, bitset FUTEX-ABS-BITSET1 (ABI v13) |
| `11` | `SpawnThread` | public (`arg0=tls_base`, `arg1=user_stack_top`, `arg2=user_entry`) |
| `12` | `Fork` | public, forks current process with CoW and returns child tid in parent |
| `13` | `VmAnonMap` | public, wired anonymous page mapping syscall; `arg4` bit 0 (`VM_ANON_F_OBJECT`) maps ONE zeroed system-RAM MemoryObject and returns its capability in `ret2` — STORAGE-TRANSPORT1 (ABI v16); with bit 1 (`VM_ANON_F_FORK_EXCLUDED`) the object is excluded from fork — VM-SHARED2 (ABI v17) |
| `14` | `VmBrk` | public staged syscall; query, grow, and page-granular shrink are supported |
| `15` | `DebugLog` | public debug logging syscall |
| `16` | `ExitCurrentTask` | public; terminates the **calling** task. Never returns on success — the trap disposition is non-returning, so there is no return-register contract for the success case. `16` was audited unused before assignment: the `0..=31` space held `0..=15`, `23`, `24`, `26`, `28..=31`, leaving `16..=22`, `25` and `27` free. |
| `17` | `FutexCmpRequeue` | public (`arg0=source`, `arg1=target`, both 4-byte aligned; `arg2=expected`, `arg3=wake`, `arg4=requeue`, each `u32`; `arg5=flags`: bit 0 source shared, bit 1 target shared) — FUTEX-REQUEUE1, ABI v11. `17` is the lowest number of the former reserved gap `17..=22`. |
| `18` | `ClockGetTime` | public (`arg0=clock_id`: `0` `CLOCK_REALTIME`, `1` `CLOCK_MONOTONIC`; `arg1=ts_ptr`, 8-aligned, 16 bytes the caller may write, copy-on-write memory included) — writes one `Timespec`; SCHED-TIME-FOUNDATION1, ABI v12 |
| `19` | `ClockSetRealtime` | public control-plane ABI (`arg0=ts_ptr`, 8-aligned `Timespec`, UTC since the Unix epoch); policy-gated: only a `SystemServer` caller may initialize `CLOCK_REALTIME`, others receive `MissingRight` — SCHED-TIME-FOUNDATION1, ABI v12 |
| `20` | `ClockNanosleep` | public (`arg0=clock_id`; `arg1=flags`: bit 0 `TIMER_ABSTIME`; `arg2=req_ptr`, 8-aligned `Timespec`; `arg3=rem_ptr`, `0` or 8-aligned, never written) — blocks until a `CLOCK_MONOTONIC` deadline; returns `0`. SCHED-TIME-FOUNDATION1, ABI v12 |
| `21` | `IpcCallerSession` | public (`arg0=op`: `0` = the process behind the reply capability `arg1` — `ret0` thread-group id, `ret1` process incarnation, `ret2` caller TID; `1` = live thread count of the process `arg1` (thread-group id), `arg2` (incarnation) in `ret0`, `ret1 = 1`, `SystemServer` only) — VFS-CORRECT1C (ABI v14) |
| `22` | `CapRelinquish` | public (`arg0=cap`, a MemoryObject capability in the caller's own CNode) — gives up exactly that slot; capabilities delegated from it survive, re-parented to the slot's own delegation parent (or made roots); `ret0` re-parented count, `ret1 = 1` if the object left the registry, `ret2 = 1` (`CAP_RELINQUISH_STATUS_DONE`) — VFS-LIFETIME1 (ABI v15) |

## ABI slot status matrix

Status terms used by this matrix:

- **public v17**: part of the stable user-callable syscall ABI for version `17`.
- **privileged extension**: implemented dispatch-table slot outside the public v17
  range; intended for PM/SystemServer/bootstrap plumbing and not counted in the
  public ABI surface.
- **reserved gap**: not assigned and not dispatched in v17. Calls currently fail
  with `InvalidNumber`; assignment to a public user ABI requires a future ABI
  version as described below.
- **deprecated**: still dispatched for compatibility, but discouraged, with a
  documented replacement and removal plan. **No public v17 syscall is currently
  deprecated.**
- **removed/invalid**: not dispatched by this kernel ABI.

| Slot/range | Name | Status | Caller class | Notes |
|------------|------|--------|--------------|-------|
| `0` | `Yield` | public v17 | any user task | Stable public syscall. |
| `1` | `IpcSend` | public v17 | any user task with endpoint rights | Capability/right checks apply. |
| `2` | `IpcRecv` | public v17 | any user task with endpoint rights | Capability/right checks apply. |
| `3` | `VmMap` | public v17 | any user task with mapping capability | Capability-targeted VM mapping. |
| `4` | `TransferRelease` | public v17 | transfer receiver | Releases auto-mapped shared-memory transfer. |
| `5` | `IpcRecvTimeout` | public v17 | any user task with endpoint rights | Bounded receive/probe variant. |
| `6` | `IpcCall` | public v17 | any user task with endpoint rights | Request send with kernel-minted reply-cap transfer. |
| `7` | `IpcReply` | public v17 | reply-cap holder | Consumes one-shot reply capability. |
| `8` | `ControlPlaneSetCnodeSlots` | public v17 | policy-gated user/control-plane callers | Public ABI slot; kernel policy may return `MissingRight`. |
| `9` | `FutexWait` | public v17 | any user task | Futex address validation applies. |
| `10` | `FutexWake` | public v17 | any user task | Futex address validation applies. |
| `11` | `SpawnThread` | public v17 | any user task | Spawns a thread in the current process/thread group. |
| `12` | `Fork` | public v17 | any user task | CoW process fork. |
| `13` | `VmAnonMap` | public v17 | any user task | Wired anonymous mapping syscall; not reserved or deprecated. |
| `14` | `VmBrk` | public v17 | thread-group leader | Staged per-task brk contract. |
| `15` | `DebugLog` | public v17 | any user task | Debug logging aid; semantics are best-effort. |
| `16` | `ExitCurrentTask` | public v17 | any user task | Terminates the calling task; non-returning trap disposition, so no success return-register contract. |
| `17` | `FutexCmpRequeue` | public v17 | any user task | Futex address validation applies to both words; split from birth on every port. |
| `18` | `ClockGetTime` | public v17 | any user task | Coherent clock read; split from birth on every port. |
| `19` | `ClockSetRealtime` | public v17 | `SystemServer` only | Realtime epoch initialization; others receive `MissingRight`; split from birth. |
| `20` | `ClockNanosleep` | public v17 | any user task | Sleep on a monotonic deadline; a switching class parked through the FutexWait park tail on every port. |
| `21` | `IpcCallerSession` | public v17 | any user task holding a reply capability (op 0); `SystemServer` (op 1) | Authenticated session identity for servers; broad route. |
| `22` | `CapRelinquish` | public v17 | any user task holding a MemoryObject capability | Single-slot release of the caller's own copy; delegated copies survive. Split route on every port. |
| `23` | `SpawnProcess` | privileged extension | privileged/bootstrap control-plane use | Implemented kernel dispatch slot; not part of public v17 count. |
| `24` | *(retired)* | — | — | `SpawnProcessFromUserBuf`, removed in U9-SPAWN2 §1. The number stays **unassigned and non-reusable**; see `RETIRED_SYSCALL_NUMBERS`. |
| `25` | — | reserved gap | none | `Syscall::decode` rejects this with `InvalidNumber`; unavailable until explicitly assigned in a future ABI. |
| `26` | *(retired)* | — | — | `SpawnFromInitramfsFile`, removed in U9-ASPACE1 §2. The number stays **unassigned and non-reusable**; see `RETIRED_SYSCALL_NUMBERS`. |
| `27` | — | reserved gap (removed) | none | Formerly `InitramfsReadChunk` (Phase 2A/2B byte-copy bridge), removed in Stage 197A. `Syscall::decode` rejects `27` with `InvalidNumber`; the number is unused and reusable by a future ABI. |
| `28` | `CreateInitramfsFileSliceMo` | privileged extension | SystemServer only | Phase 3A initramfs MemoryObject helper; not part of public v17 count. |
| `29` | `SpawnFromMemoryObject` | privileged extension | PM TID `3` only | Phase 3A zero-copy spawn helper; not part of public v17 count. |
| `30` | `RecvSharedV3` | non-blocking recv extension | any user task | Stage 42+43: non-blocking `recv_shared_v3` (NR 30); `timeout_ticks=0` only; no mapped receive. See `KERNEL_LOCKING.md §58`. |
| `31` | `ReapFaultedTask` | privileged PM restart-cleanup extension | PM TID `3` only | SUP-L7K-A: reaps an old terminal Faulted/Exited/Dead task after PM has successfully spawned and recorded a restart replacement. `arg0=target_tid`; self-target returns `InvalidArgs`; non-PM returns `MissingRight`; Running/Runnable/Blocked targets return `WrongObject`; missing targets are treated as already gone and return success. Uses the no-allocation terminal-task reap cleanup path (`reap_faulted_task_noalloc_cleanup`) for VM/task/cnode release; not a kill-running-task syscall. |
| `32+` | — | removed/invalid | none | Outside `SYSCALL_COUNT = 32`; not dispatched. |

## ABI versioning and deprecation policy

The v17 contract is frozen for the public ABI slots listed above. Freezing means
call numbers and incompatible user-visible semantics do not change inside v17;
it does not prevent compatible implementation fixes or documentation updates.

**v16 → v17 (VM-SHARED2).** NR `13` `VmAnonMap` object mode gains `args[4]` bit 1
(`VM_ANON_F_FORK_EXCLUDED`), read only together with bit 0: mode `0x3` creates an object that is
excluded from fork, for its whole life. NR `12` `Fork` leaves every mapping of such an object in the
parent as it is — same frames, same permissions, no copy-on-write mark, no invalidation — and gives
the child neither a mapping of it nor a capability to it. `Fork` can now also return `WouldBlock`
because a capability transfer that would hand the child such an object is pending; see the fork
contract below. Mode `0x1` is v16's object mode, and mode `0x3` was refused in v16 (`InvalidArgs`), so
no v16 success changes meaning. With bit 0 clear bit 1 is ignored with the rest of the word, as
before. `SYSCALL_ABI_VERSION` and `RECV_V3_ABI_VERSION` are `17`. No syscall number, count or layout
changed.

**v15 → v16 (STORAGE-TRANSPORT1).** NR `13` `VmAnonMap` gains object mode, selected by `args[4]`
bit 0 (`VM_ANON_F_OBJECT`). With the bit clear nothing changes: the per-page path runs, `args[4]` is
otherwise ignored as before, and `ret2 = 0`. With it set the kernel allocates ONE physically
contiguous, zeroed system-RAM MemoryObject covering the rounded range (at most
`VM_ANON_OBJECT_MAX_PAGES` = 16 pages), maps every page of it at `args[1]` in the caller's address
space, and returns `ret0 = addr`, `ret1 = rounded length`, `ret2 =` the object's full-width
capability (rights `READ | WRITE | MAP`, independent of the mapping's `prot`). The operation is
all-or-nothing: an undefined `args[4]` bit next to bit 0, `prot` without `READ` or with `EXEC`, a
zero or over-limit length, a misaligned or non-user range, or any page of the range already mapped
is refused (`InvalidArgs`) before anything changes; a failed contiguous allocation or a full
object registry (the allocator's / registry's error), frames the kernel cannot clear (`Internal`), a
failed capability mint or a failed install leaves no mapping, no capability and no allocated frame
behind. The capability is how the owner shares the buffer (an NR 1 large send
of it) and how it releases it: NR 4 in its explicit form `(cap, addr, len)` unmaps the owner's range,
revokes the capability and every copy delegated from it (with their transfer mappings), and the
frames return to the allocator once no capability, mapping or pin remains. The process CNode
teardown at reap gives back the capability references of every MemoryObject kind (v15 did this for
file slices only), so an exited owner's object is reclaimed by PM's reap. `SYSCALL_ABI_VERSION` and
`RECV_V3_ABI_VERSION` are `16`. Every other number, layout and contract is v15's.

**v14 → v15 (VFS-LIFETIME1).** NR `22` `CapRelinquish` is assigned (it was a reserved public
gap). It removes exactly one slot of the caller's own CNode that names a MemoryObject, without
revoking anything delegated from it: each delegated child is re-parented to the released slot's own
delegation parent, or becomes a root when the slot had none. Rights, other holders' mappings and the
remaining ancestors' revocation authority are unchanged; the object's capability reference count
drops by one, and the object leaves the registry when no capability, mapping or pin remains. This is
how a file-grant holder that only relays or consumes a grant gives its copy up: initramfs and VFS
when the descriptor the grant was made for closes, PM after NR 29 (`doc/VFS.md` §3.4). `TransferRelease` (NR 4) and the recursive revoke are
unchanged. Errors (nothing is changed on any of them): a stale or already-released id is
`InvalidCapability`; a capability that is not a MemoryObject, has derived children in the same
CNode, or backs an active transfer mapping is `WrongObject`; a pending transfer that still names
the slot as its source, or a delegation table that changed during the call, is `WouldBlock` (retry
later); a full kernel heap is `QueueFull`. On AArch64 / RISC-V `ret2 == 0` is the error test.
`SYSCALL_ABI_VERSION` and `RECV_V3_ABI_VERSION` are `15`. Every other number, layout and contract
is v14's.

**v13 → v14 (VFS-CORRECT1C).** NR `21` `IpcCallerSession` is assigned (it was a reserved
public gap). A server holding a reply capability for an NR 6 request learns the requesting
PROCESS: op 0 returns its thread-group id and its process incarnation — the incarnation of the
thread that created the process, shared by every thread `SpawnThread` adds to it and never reused
— plus the calling thread's TID. The record behind the reply capability must still be `Available`
(the caller blocked in that call), so the answer cannot describe a later occupant of a reused
TID. Op 1 (`SystemServer` only) returns how many threads of such a process are still live (0:
gone). Errors: a capability that is not a reply capability is `WrongObject`; a consumed,
cancelled or reserved record, or a caller no longer present, is `InvalidCapability`; another op
is `InvalidArgs`; op 1 from a non-`SystemServer` task is `MissingRight`. On AArch64 / RISC-V both
ops return `ret1 != 0` on success, so `ret1 == 0` is the error test. `SYSCALL_ABI_VERSION` and
`RECV_V3_ABI_VERSION` are `14`. Every other number, layout and contract is v13's.

**Within v13 (VFS-CORRECT1B), privileged extensions only.** NR `23` `SpawnProcess` and NR `29`
`SpawnFromMemoryObject` return three unpacked, full-width capability lanes: `ret0` the spawner's
own SEND capability for the child's service endpoint, `ret1` the TID, `ret2` the requester's copy.
They used to return `ret0 = 0` and pack the two capabilities into `ret2` as two 32-bit halves,
which cannot carry an ID whose generation exceeds 65,535 (`CapId = generation << 16 | index`).
Both gain an optional admin-endpoint out-address (NR 23 `arg4`, NR 29 `arg5`, previously
reserved); a spawned child's startup slot 17 is kernel-owned (the admin RECEIVE capability, or 0).
These are privileged extension slots outside the public range, so this is a refinement allowed
within v13 (below); no public number, layout, flag or contract changed. NR 23 has no class or TID
gate, so every caller sees the new lanes: all in-tree callers moved with it
(`yarm_user_rt::syscall::decode_spawn_return`). The public IPC syscalls always carried 64-bit IDs;
the user runtime cut them to 32 bits, which VFS-CORRECT1B fixed on the user side only.

**v12 → v13 (FUTEX-ABS-BITSET1).** NR `9` `FutexWait` with `FUTEX_FLAG_TIMED` (bit 1) now takes
an ABSOLUTE `CLOCK_MONOTONIC` deadline in nanoseconds in slot 3 (in v12 it took a relative timeout
the kernel converted to scheduler ticks; that meaning is gone, so the bump). NR `9` and NR `10` gain
`FUTEX_FLAG_BITSET` (bit 2): slot 4 is a nonzero `u32` wake mask and a wake takes only waiters
whose masks share a bit with its own (`FUTEX_BITSET_MATCH_ANY = u32::MAX`). A timed wait with no
monotonic clock is refused with `Unavailable` (`11`), nothing parked. `SYSCALL_ABI_VERSION` is
`13`, and the `abi_version` field NR 30 writes reports it (`RECV_V3_ABI_VERSION`). Unmasked,
untimed waits and wakes, NR `17` and every other number, layout and contract are v12's. See
"Futex safety contract" below.

**v11 → v12 (SCHED-TIME-FOUNDATION1).** NR `18` `ClockGetTime`, NR `19` `ClockSetRealtime` and
NR `20` `ClockNanosleep` are assigned from the reserved gap, and error code `11` `Unavailable` is added (a clock that has
no trustworthy value: `CLOCK_REALTIME` before an authorized initialization, or no monotonic
source). `SYSCALL_ABI_VERSION` is `12`, and the `abi_version` field NR 30 writes reports it
(`RECV_V3_ABI_VERSION`). Every other number, layout and contract is v11's. See
"Timekeeping (SCHED-TIME-FOUNDATION1)" below.

**v10 → v11 (FUTEX-REQUEUE1).** NR `17` `FutexCmpRequeue` is assigned from the reserved gap,
which is what this policy reserves a version bump for. `SYSCALL_ABI_VERSION` is `11`, and the
`abi_version` field NR 30 writes reports it (`RECV_V3_ABI_VERSION`). Nothing else changes: every
other number, layout and contract is v10's. The bump also formally covers FUTEX-FOUND1's NR 9 /
NR 10 argument redesign (slot 2 became `flags`; the `observed` argument was removed), which was
made while the version still read `10`.

Changes that require an ABI v17 bump include:

- renumbering any public syscall;
- changing public syscall argument layout, return layout, error behavior, or
  side effects incompatibly;
- assigning a reserved public gap (`25`) to a user-visible public
  syscall;
- changing public struct layout, encoded metadata bytes, flag bits, sentinel
  values, or existing flag meanings incompatibly;
- removing or making invalid a public v17 syscall that is still documented as
  callable.

Changes allowed within v17 include:

- bug fixes that preserve the documented public behavior;
- documentation clarifications and reserved-slot documentation;
- adding or refining privileged extension slots outside the public v17 range,
  provided they do not change existing public syscall behavior;
- tightening access checks for privileged-only extension syscalls;
- compatible additions that do not change existing public argument/return
  layouts, existing flag meanings, or existing success/error contracts.

Reserved/deprecated terminology:

- **Reserved** means not callable and invalid in the current ABI; a reserved slot
  may be assigned only by an explicit future ABI decision.
- **Deprecated** means callable for compatibility but discouraged; deprecation
  requires this document to name the replacement, first-deprecated ABI version,
  and planned removal gate.
- **Removed/invalid** means not dispatched by this kernel ABI.

The public tail slots `13..=15` are assigned and dispatched in v17:
`13` is `VmAnonMap`, `14` is `VmBrk`, and `15` is `DebugLog`.
They are not reserved gaps and are covered by the public ABI v17 matrix above.

## Per-architecture broad-lock dispatch matrix

Which syscalls are serviced **without** the broad `SpinLock<KernelState>`. Everything
absent from this table enters the broad lock via `SharedKernel::with_cpu`. Census and
evidence: `doc/KERNEL_UNLOCK_AUDIT.md` §2.

| Nr | Class | x86_64 | AArch64 | RISC-V | Gate |
|----|-------|--------|---------|--------|------|
| `15` | `DebugLog` | off-lock | off-lock, **broad re-acquire on return**¹ | off-lock | ungated |
| `10` | `FutexWake` | off-lock | off-lock, **broad re-acquire on return**¹ | off-lock | ungated |
| `17` | `FutexCmpRequeue` | off-lock | off-lock | off-lock | ungated — split from birth (FUTEX-REQUEUE1) |
| `18` | `ClockGetTime` | off-lock | off-lock | off-lock | ungated — split from birth (SCHED-TIME-FOUNDATION1) |
| `19` | `ClockSetRealtime` | off-lock | off-lock | off-lock | ungated — split from birth (SCHED-TIME-FOUNDATION1) |
| `22` | `CapRelinquish` | off-lock | off-lock | off-lock | ungated — split from birth (VFS-LIFETIME1) |
| `8` | `ControlPlaneSetCnodeSlots` | off-lock | broad | broad | ungated |
| `2` | `IpcRecv` — kernel-task queued-plain case only | off-lock | broad | broad | ungated |
| `14` | `VmBrk` — page-crossing shrink case only | off-lock | broad | broad | ungated |
| `6` | `IpcCall` direct | off-lock | off-lock | off-lock | `ipccall_direct_proof_enabled()` — **default OFF** |
| `7` | `IpcReply` direct | off-lock | off-lock | off-lock | `ipccall_direct_proof_enabled()` — **default OFF** |

¹ AArch64 `finalize_split_handled_syscall` (`src/arch/trap_entry.rs:1432`) re-takes
`with_cpu` to export results and advance past the SVC, so AArch64 split classes are not
broad-lock-free end to end. It is a **runtime-required** broad callsite that canonical
**204B**/**204E** must localize. Canonical **205A** (complete syscall matrix) *reports* this
cell; it is not where the defect is retired.

AArch64 admits a syscall to the split seam only through its selective ABI import
(`src/arch/trap_entry.rs:1384`), so NR 8 / NR 2 / NR 14 never reach it. RISC-V uses a
purpose-built bridge (`src/arch/riscv64/trap.rs:417`) whose gate admits a fixed whitelist of numbers
(the split-from-birth NR 17, NR 18, NR 19 and NR 22 among them). NR 13's object mode runs on the
route NR 13 already takes on each port (the split VM transaction where NR 13 is split-routed, the
broad adapter otherwise); it adds no route.

## Reserved and gap slots

- `22`: `CapRelinquish` since ABI v15 (VFS-LIFETIME1). The former public gap is closed: `21` became `IpcCallerSession` in v14; `17` became `FutexCmpRequeue` in v11; `18` `ClockGetTime`, `19` `ClockSetRealtime` and `20` `ClockNanosleep` in v12. (`16` is now `ExitCurrentTask` — see above.)
- `25`: reserved/unassigned in ABI v17. `Syscall::decode` rejects this number
  with `InvalidNumber`.
- `30`: `RecvSharedV3` — Stage 42+43 live non-blocking recv_shared_v3 extension (NR 30).
- `31`: `ReapFaultedTask` — SUP-L7K-A PM-only terminal-task cleanup extension.
- `32+`: outside the current kernel dispatch table and rejected with
  `InvalidNumber`.

## Privileged kernel extensions

The kernel currently declares `SYSCALL_COUNT = 32`, so dispatch-table slots
`0..=31` are in range. This is deliberately a different concept from the
public ABI count above: slots `23`, `24`, `26`, `28`, `29`, and `30` are
non-public kernel extensions used by PM, SystemServer, and bootstrap service
plumbing. (Slot `27`, formerly `InitramfsReadChunk`, was removed in Stage 197A and
is now a reserved hole.) They are documented here so integrators can distinguish
reserved holes from implemented privileged paths.

| Nr | Name | Caller restriction | Args | Returns | Failure / denial | Related docs |
|----|------|--------------------|------|---------|------------------|--------------|
| `23` | `SpawnProcess` | Privileged/bootstrap spawn extension intended for PM/control-plane bootstrap use. The current handler does not perform a class/TID gate before loading from the boot initrd. | `arg0=image_id`, `arg1=parent_pid`, `arg2=startup_args_ptr`, `arg3=startup_args_count`, `arg4=admin_out_ptr` (0, or an 8-byte-aligned user address: provision an ADMIN endpoint, VFS-CORRECT1B), `arg5` reserved/unused. | On success, `ret0` = the spawner's own SEND capability for the child's service endpoint, `ret1=spawned_tid`, `ret2` = the requester's copy (delegated into `parent_pid` when `parent_pid != 0`, otherwise the spawner's again), each a full-width capability ID (0 when the child has no service endpoint); with `admin_out_ptr` the kernel also writes the spawner's admin SEND capability ID there and delegates the RECEIVE side into the child's startup slot 17. On AArch64/RISC-V an error has `ret1 = 0`. | Invalid image IDs, malformed startup args, missing initrd entries, ELF/load failures, task/capacity exhaustion, or user-copy failures return the corresponding syscall error (an unwritable or misaligned `admin_out_ptr` included: refused before anything is created, or unwound if the write faults, with nothing left behind); no access-denial error is emitted by this handler today. | `doc/PROCESS_AND_SPAWN.md` bootstrap boundary |
| `24` | *(retired)* | `SpawnProcessFromUserBuf`, removed in U9-SPAWN2 §1. PM's byte-copy spawn: it read a whole image through VFS into a user buffer and handed it to the kernel. Stage 197A had already made the MemoryObject zero-copy grant mandatory for every gated image; this was the last route contradicting that, and it survived only because the kernel image path table lacked the restart test's image 13. | Invoking `24` returns `InvalidNumber`, refused pre-lock by the split dispatcher. | — | — | `RETIRED_SYSCALL_NUMBERS` in `src/kernel/syscall.rs` |
| `26` | *(retired)* | `SpawnFromInitramfsFile`, removed in U9-ASPACE1 §2. **The entry this replaces was wrong**: it said PM used NR 26 "for image IDs `>= 4` through `pm_vfs_spawn_inline`", but that function calls `SpawnProcessFromUserBuf` (NR 24). NR 26's userspace wrapper had no caller anywhere, and no boot ever dispatched it. | Invoking `26` returns `InvalidNumber`, refused pre-lock by the split dispatcher rather than by the broad one. | — | — | `RETIRED_SYSCALL_NUMBERS` in `src/kernel/syscall.rs` |
| `27` | — (removed) | Formerly `InitramfsReadChunk`, removed in Stage 197A. `Syscall::decode(27)` returns `InvalidNumber`; the number is unused and reusable by a future ABI. | — | — | Raw `nr=27` is a normal unknown-syscall error encoded into the trap frame (non-fatal), not a privileged path. | Removed: MemoryObject zero-copy grant (NR 28/29) is the sole ELF-load path |
| `28` | `CreateInitramfsFileSliceMo` | SystemServer-only (`initramfs_srv`) Phase 3A bridge. Non-`TaskClass::SystemServer` callers receive `MissingRight`. | `arg0=name_ptr`, `arg1=name_len`, `arg2=flags` (reserved, must be `0`), `arg3..arg5` reserved/unused. | On success, `ret0=0`, `ret1=cap_id`, `ret2=file_len`. | Non-SystemServer receives `MissingRight`; empty/overlong names, nonzero flags, invalid user memory/UTF-8, missing/empty files, bounds failures, or MemoryObject/capability allocation failures return errors. | MemoryObject-backed initramfs spawn path |
| `29` | `SpawnFromMemoryObject` | PM-only Phase 3A zero-copy spawn path. Caller TID must be PM bootstrap TID `3`; other callers receive `MissingRight`. | `arg0=image_id`, `arg1=mo_cap`, `arg2=parent_pid`, `arg3=startup_args_ptr`, `arg4=startup_args_count`, `arg5=admin_out_ptr` (as NR 23's `arg4`). | On success, the three lanes are NR 23's (`ret0` spawner send, `ret1` TID, `ret2` requester send, full width), and `admin_out_ptr` behaves as NR 23's. | Non-PM callers receive `MissingRight`; invalid caps, wrong object type/kind, invalid initrd slice bounds, malformed ELF/startup args, or spawn/load/capacity failures return errors. | Phase 3A MemoryObject zero-copy spawn path |
| `30` | `RecvSharedV3` | Any user task with a RECEIVE-right capability. No class/TID gate. | `arg0=req_ptr` (ptr to `RecvSharedV3Request`, ≥64 bytes), `arg1=req_len`. Output written to `metadata_ptr` field inside the request struct. `timeout_ticks` must be 0 (non-blocking only). `map_intent`: `0x0`=no mapping, `0x1`=MAP_READ, `0x3`=MAP_READ\|MAP_WRITE; `0x2` (WRITE-only) is invalid. When `map_intent != 0`, `metadata_ptr` must be non-zero and `metadata_len >= V3_LIVE_OUTPUT_LEN`. | On success (message delivered): `ret0=V3_STATUS_OK(0)`, `ret1=sender_tid`, `ret2=0`; `RecvSharedV3Output` (80 bytes) written to `metadata_ptr`: `version=3`, `record_len=80`, `abi_version=14`, `result_status`, `sender_tid`, `message_len`, `message_flags`, `transferred_cap` (cap ID or `RECV_V3_NO_TRANSFER_CAP`). When `map_intent != 0`: `mapped_base` (offset 88), `page_rounded_mapped_len` (offset 96 — the sender descriptor's object-relative selection, page-rounded; not the whole capability window), `actual_mapping_perm` (offset 104; `1`=RO, `3`=RW), `cleanup_token` (offset 112). A mapped receive requires a `DmaRegion` grant. FUTURE fields are 0. | `req_len < 64` → `InvalidArgs`; `timeout_ticks != 0` → `WouldBlock`; `map_intent=0x2` (WRITE-only) → `InvalidArgs`; unknown `map_intent` bits → `InvalidArgs`; `map_intent != 0` with `metadata_len < V3_LIVE_OUTPUT_LEN` → `InvalidArgs`; cap lacks `CAP_RIGHT_WRITE` but `map_intent=0x3` → `InvalidArgs`; invalid/wrong-type cap → `WrongObject`/`InvalidCapability`; empty queue → `WouldBlock`; cap materialization failure → `InvalidCapability`; user-copy fault to `metadata_ptr` → rollback + `InvalidArgs`; a mapped receive of a bare `MemoryObject` grant, or of a selection its backing cannot hold → rollback + `InvalidArgs`, nothing consumed. See `KERNEL_LOCKING.md §58`. | Stage 42+43+72 recv_shared_v3 |

## Syscalls `9..14` status

- `9` `FutexWait`: exposed and wired.
- `10` `FutexWake`: exposed and wired.
- `11` `SpawnThread`: exposed and wired.
- `12` `Fork`: exposed and wired.
- `13` `VmAnonMap`: exposed and wired; maps anonymous pages at a caller-selected page-aligned virtual address.
- `14` `VmBrk`: staged syscall; query, grow, and page-granular shrink are supported.

## Futex safety contract

- `FutexWait`/`FutexWake` validate the futex address as a userspace `u32` word (4 bytes) before acting.
- Kernel/high-half, non-user, and unmapped addresses are rejected with user-memory fault/error mapping rather than being treated as trusted kernel pointers.
- **ABI (FUTEX-FOUND1).** `FutexWait(addr, expected, flags)` and `FutexWake(addr, count, flags)`.
  `addr` must be 4-byte aligned and `expected` / `count` must fit in `u32`. `flags` bit 0 is
  `FUTEX_FLAG_SHARED`; every other bit is reserved and a set reserved bit is `InvalidArgs`. All
  three argument errors are `InvalidArgs` and are answered before the address range or the caller
  is consulted. Further slots are read only when a flag bit gives them meaning (ABI v13,
  FUTEX-ABS-BITSET1):

  | flag | bit | NR 9 `FutexWait` | NR 10 `FutexWake` |
  |---|---|---|---|
  | `FUTEX_FLAG_SHARED` | 0 | shared key | shared key |
  | `FUTEX_FLAG_TIMED` | 1 | slot 3 = absolute `CLOCK_MONOTONIC` deadline, ns, any `u64` | reserved: `InvalidArgs` |
  | `FUTEX_FLAG_BITSET` | 2 | slot 4 = wait mask, nonzero `u32` | slot 4 = wake mask, nonzero `u32` |
  | any other | ≥ 3 | reserved: `InvalidArgs` | reserved: `InvalidArgs` |

  Without its flag a slot is not read (whatever it holds). The decode answers, in this order and
  all with `InvalidArgs`: an undefined flag, a value or count wider than `u32`, a misaligned
  address, then a mask wider than `u32` or zero. Compare-and-requeue has its own number (NR 17,
  below). There is no caller-supplied `observed`.
- **Keys.** A *private* futex (`flags = 0`) is `{address space, its generation, va}`: threads of one
  address space share it, and nothing in another address space — including a later address space
  that reuses the same ASID number — can reach it. A *shared* futex (`flags = FUTEX_FLAG_SHARED`)
  is `{MemoryObject id, offset}`: every process that maps the object, at any VA, reaches the same
  waiters. Object ids are never reused. A shared wait or wake on memory that no allocator-owned
  MemoryObject backs is refused with `WrongObject`; it is never silently treated as private.
- `FutexWait` blocks only while the word at `addr` still holds `expected`. **One operation
  (FUTEX-WAIT-ATOMIC1):** the key is resolved, the word read (one atomic acquire load) and
  compared, and the waiter registered on that key, all in ONE critical section (task lock, then
  VM, then memory). That load is the wait's linearization point. Every `FutexWake`,
  `FutexCmpRequeue`, exit and mapping change takes the task or VM lock, so it is wholly before the
  point — and then a store the waker made before its call is visible to the load, and the wait
  returns `0` — or wholly after it, and then it finds this waiter, oldest first among later ones.
  A plain store that no futex call follows is ordered by the load alone: a wait that loaded the old
  value blocks, and stays blocked until a wake (the store wakes nobody). A word that no longer
  holds `expected` returns `0` (not blocked); `1` means the caller blocked and was woken. The
  physical park (leaving the CPU) and the return to userspace come later and are separate: a wake
  that reaches the waiter after its registration but before it has left the CPU is detected and
  the caller continues exactly once. A return of `1` is a wake of the same key, so callers re-check
  their condition. (Before FUTEX-WAIT-ATOMIC1 the word was compared before the registration and
  read again after it; a wake or requeue between the two did not see the waiter, and one after
  the registration could still take it although the word had already moved.)
- **Timed waits (FUTEX-TIME1; absolute since FUTEX-ABS-BITSET1, ABI v13).**
  `FutexWait(addr, expected, flags | FUTEX_FLAG_TIMED, deadline_ns)`.
  - *Units.* `deadline_ns` is an ABSOLUTE instant on `CLOCK_MONOTONIC` (the NR 18 clock, below),
    in nanoseconds, a full `u64` (`u64::MAX` is an instant no clock reaches). The kernel never
    converts it: the record holds the instant together with its clock domain, and it is compared
    with that clock directly, never with the scheduler tick, and never with a clock inferred from
    the word's key. A wait that retries (after a spurious wake, or to re-check its condition) passes
    the SAME instant again, so retries never extend the total wait; `yarm_user_rt`'s relative
    helper reads the clock once and makes one absolute call. The deadline is a LOWER bound: the
    wait is never ended before the clock reaches it, and ends at the first collector pass after it
    (below) plus scheduling latency; no sub-tick latency is promised. (v12's relative tick timeout,
    `ceil(timeout_ns / period) + 1` ticks, is gone.)
  - *Admission order.* Inside the one compare-and-register hold: the arguments are validated (the
    decode above), the key resolved and the word loaded and compared — a differing word answers
    `0` whatever the deadline and whatever the clock — then the deadline's own clock is read: no
    reading (no monotonic source) refuses the wait with `Unavailable` (code `11`), and a deadline
    already reached (`now >= deadline`, equality included) is `TimedOut`; neither publishes
    anything, and a timed wait is never turned into an untimed one. Otherwise the waiter is
    registered with its deadline and mask.
  - *Results.* `0`: the word did not hold `expected` (nothing parked, whatever the deadline).
    `1` (`Ok(true)`): a wake — `FutexWake` with a matching mask, the wake portion of
    `FutexCmpRequeue`, or a robust exit wake — claimed this wait. `TimedOut` (code `9`): the
    deadline claimed it. Exactly one of the two claims a cycle; `1` is never returned because a
    timed wait merely stopped blocking. On x86_64 the error is in the error lane; on AArch64 and
    RISC-V `ret0 > 1` is the error code. (NR 20 `ClockNanosleep` shares the collector but answers
    success `0` at its deadline, never `TimedOut`; the two completions never cross.)
  - *Arbitration.* The deadline is attached to the waiter's record inside the same
    compare-and-register hold. From then on a wake, a requeue, the timeout, exit and teardown all
    act on the record under the task lock, by its exact `{slot, generation}` token: whichever
    claims first ends the cycle, and every later claimant finds nothing. A requeue moves the record
    with its deadline, its clock domain and its mask, unchanged: the wait times out on the target
    word at the instant it was admitted with, or is woken there. A requeue whose wake portion has
    already committed to the waiter owns it; the timeout skips it.
  - *Capacity.* A timeout, like a wake, claims only after it has reserved a run-queue slot on the
    waiter's home CPU. If that queue is full, the timeout still wins: the record moves to a key
    private to the kernel (no user wake or requeue can reach it), keeping its deadline and mask, the
    task stays blocked — never runnable without a queue slot — and a later collector pass places it
    once room appears; the call then returns `TimedOut`, once. With budgets enforced (RT profile,
    `SCHEDULING_CONTRACT.md` §24), a waiter whose budget is exhausted is settled the same way and
    placed Ready but budget-parked (no queue position, its rejoin slot held); its replenishment
    rejoins it, with no second completion.
  - *Who ends a wait.* A bounded collector runs on every CPU's trap tail and in the kernel timer
    thread, including on idle CPUs (each CPU's timer keeps firing while it idles; the scheduler clock
    is advanced by CPU 0's). It examines at most 64 timed records per pass, resumes from a cursor, and
    hands out at most 8 due waiters, so every timed wait is examined within a bounded number of
    passes. No user thread has to run or poll for a timeout to fire.
  - *Lifetime.* Exit, reap and address-space teardown retire the record with its deadline; a
    reused slot or TID can never receive another cycle's result (each timed cycle carries its own
    wait generation).
- `FutexWake` wakes up to `count` waiters of the key `addr` resolves to in the caller's address
  space, oldest first, and returns how many it woke. `count = 0` wakes nobody.
- **Selective wake (FUTEX-ABS-BITSET1, ABI v13).** Every waiter has a `u32` mask: the one its
  `FutexWait` passed with `FUTEX_FLAG_BITSET`, else `FUTEX_BITSET_MATCH_ANY` (`u32::MAX`). Every
  wake has one too, the same way. A wake matches a waiter iff `(wait_mask & wake_mask) != 0`; a
  zero mask is `InvalidArgs` on both calls. A masked `FutexWake` walks the key's waiters oldest
  first and takes the matching ones in that order; a non-matching waiter is passed over IN PLACE —
  it stays parked, keeps its position and does not consume the count. A matching waiter whose
  placement cannot be reserved stops the wake (it is never bypassed for a later match), so the
  return is the number actually claimed, and `0` may be a capacity refusal. An unmasked
  (`MATCH_ANY`) wake matches every waiter, so an ordinary wake also releases masked waiters, and
  unmasked untimed waits and wakes behave exactly as in v12. NR 17's wake portion is `MATCH_ANY`;
  the waiters it moves keep their masks. Robust exit cleanup is not selective. The collector
  ignores masks.
- **Every waiter counted is placed (FUTEX-WAKE-CAP1).** A waiter is claimed only after a run-queue
  slot on its home CPU is reserved for it, so a woken waiter is always queued exactly once (or is
  still current, finishing its own wait). When no slot can be reserved — the home CPU's queue for
  that priority is full (64 user entries), or the CPU cannot take work — the wake stops: that
  waiter and every later one stay parked with their records, are not counted, and are reached by a
  later wake. So the return value can be less than `count` while waiters remain — and `0` does
  NOT mean "no waiter is left": it may mean the oldest waiter's home queue is full. Re-issuing
  `FutexWake` until it returns `0` is therefore not a correct broadcast (it can stop with waiters
  parked, and when it does succeed it makes every waiter runnable at once). A broadcast uses
  `FutexCmpRequeue` instead (below), which reports a capacity stop explicitly and moves the
  remaining waiters without needing any run-queue room. `FutexWake`'s ABI is unchanged; the
  ambiguity of its `0` remains, and is recorded with SC-POOL-3.
- **`FutexCmpRequeue(source, target, expected, wake, requeue, flags)` (NR 17, FUTEX-REQUEUE1;
  one operation since FUTEX-REQUEUE-ATOMIC1).**
  Atomically, while the source word still holds `expected`: wake up to `wake` source waiters,
  oldest first, then move up to `requeue` further source waiters, in their order, to the target
  key, where they are queued behind the target's existing waiters and wait exactly as if they had
  called `FutexWait` there. A moved waiter is **not** made runnable, takes no run-queue slot and no
  scheduler lock, and keeps its wait identity; a later wake of the target resumes it once.
  - *Flags.* bit 0: the source is shared; bit 1: the target is shared — each key is resolved in
    its own namespace. Every other bit is reserved: `InvalidArgs`. Misaligned addresses and counts
    wider than `u32` are `InvalidArgs` as well, answered before anything else is consulted.
  - *Atomicity.* The whole outcome — which waiters are woken, which are moved, and the comparison
    that allows it — is decided in ONE critical section (task lock, then VM, then memory): both
    keys are resolved, the source word is read and compared, and BOTH portions are selected from
    one view of the source queue and moved. Every wait, wake, requeue and exit takes the task lock,
    so each concurrent operation is wholly before this point or wholly after it. The waiters of the
    wake portion leave the source at that point (to a key private to the operation: no other
    FutexWait, FutexWake or FutexCmpRequeue can reach them); they are made runnable and placed just
    after, each into a run-queue slot reserved for it before the decision. So a concurrent wake
    cannot take them, a waiter that arrives later cannot be woken in their place, and a waiter that
    exits after the point was still woken by it. (FUTEX-REQUEUE-ATOMIC1. Before it, the wake portion
    was an ordinary `FutexWake` run after the transfer, and took whichever waiter was oldest by
    then.)
  - *A waiter still in its own `FutexWait`.* A waiter registered but still finishing its wait when
    this operation moves it, or selects it to be woken, keeps that outcome: a moved one stays
    parked on the target; a selected one is woken. Since FUTEX-WAIT-ATOMIC1 a wait never reads its
    word again after registering, so nothing retracts a registration another operation has acted
    on.
  - *Wake portion and capacity.* The wake portion is the longest prefix of the source queue, up to
    `wake` waiters, whose placement is secured (a run-queue slot reserved on each one's home CPU). It
    stops at the first waiter that cannot be placed — its home queue full, its CPU unable to take
    work — reported as `CAPACITY_LIMITED`. That waiter is never skipped for a later one whose CPU has
    room: it is the first waiter the requeue portion takes. So the source queue is cut into one
    woken prefix, one moved block and the rest, in order; a waiter that could not be woken is moved
    ahead of the younger ones (with `requeue = 0` it stays at the head of the source, parked).
    Moving needs no room at all. If concurrent operations keep changing the source queue between
    the reservation and the decision, the operation retries a bounded number of times and then
    reports the stop as `CAPACITY_LIMITED` in the same way (placement not secured), never a guess.
  - *Results.* Success: `ret0 = woken`, `ret1 = requeued`, `ret2 = status` with bit 8 `DONE`
    always set and bit 0 `CAPACITY_LIMITED` as above (on AArch64 and RISC-V an error has `ret2 = 0`,
    so a success is never read as an error). The source word no longer holding `expected`:
    `WouldBlock`, and nothing was woken or moved. A target that is the same key as the source
    (including another mapping of the same object): `InvalidArgs`, nothing moved. An unmapped or
    otherwise unresolvable word: the error `FutexWake` gives for it, nothing moved. No waiters: a
    successful `(0, 0)`.
  - *Bounds.* Two walks of the source key's bucket under the one hold (≤ 512 records, O(1) each,
    no allocation, no per-waiter stack array); the move is unlink, rekey, append. Reservations are
    counted per CPU and priority (a fixed 384-byte table). Scheduler work is proportional to the
    waiters woken, never to those moved; at most 4 attempts.
- **Condition-variable broadcast.** The waiter: lock the mutex, check the predicate, read the
  sequence, unlock, `FutexWait(seq, seen)`, then re-lock in the CONTENDED state (a woken or
  requeued waiter cannot know whether others are parked behind it). The broadcaster, holding the
  mutex: bump the sequence, store CONTENDED (`2`) in the mutex word, then
  `FutexCmpRequeue(seq, mutex, new_seq, 1, MAX)`; on `CAPACITY_LIMITED` repeat with `wake = 0`
  (since FUTEX-REQUEUE-ATOMIC1 a capacity stop has already moved the unplaceable waiter to the
  mutex, so the repeat normally moves nothing; anything it does move registered after the bump and
  sees a spurious wake, which a condition variable allows); on `WouldBlock` (a signal moved the
  sequence) fall back to waking every sequence waiter. The
  CONTENDED store is what makes the broadcaster's own unlock issue the first mutex wake: without
  it, a broadcast that woke nobody would leave every moved waiter parked on a mutex whose word
  says "uncontended". `yarm_user_rt::futex_sync` implements exactly this; it is not a pthread
  implementation (no attributes, no robustness, no priority protocol, no cancellation, no realtime
  clock). The protocol does not use masks. Its timed forms are below.
- **Timed mutex and condition-variable waits (`yarm_user_rt::futex_sync`, FUTEX-SYNC-TIME1).**
  User-runtime functions on this ABI (NR 9 absolute deadlines, NR 10, NR 17, NR 18); no kernel
  change, ABI v13 unchanged. Deadlines are absolute `CLOCK_MONOTONIC` nanoseconds.

  | function | result |
  |---|---|
  | `FutexMutex::lock_until(&self, deadline_ns: u64)` | `LockOutcome::{Acquired, TimedOut, Failed(SyscallError)}`; held iff `Acquired` |
  | `FutexMutex::lock_timeout(&self, timeout: Duration)` | the same, at one deadline computed first |
  | `FutexCondvar::wait_until(&self, &FutexMutex, deadline_ns: u64)` | `WaitOutcome::{Notified, TimedOut, Failed(SyscallError)}`; held again on EVERY return |
  | `FutexCondvar::wait_timeout(&self, &FutexMutex, timeout: Duration)` | the same (replaces the earlier `bool` form) |
  | `FutexCondvar::wait_while_until(&self, &FutexMutex, deadline_ns: u64, keep_waiting: FnMut() -> bool)` | `WaitWhileOutcome::{Satisfied, TimedOut, Failed(SyscallError)}`; held again on every return |
  | `FutexCondvar::wait_while_timeout(&self, &FutexMutex, timeout: Duration, keep_waiting)` | the same, at one deadline computed first |

  Every operation also has a `*_with(ops, …)` form over a `FutexOps` (the futex primitives); the
  plain form is that same code over `Syscalls`. The seam exists for tests, not as another
  implementation.
  - *Mutex protocol.* `0` unlocked, `1` locked, `2` contended (the unlock wakes one). The fast
    path is one `compare_exchange(0 → 1, Acquire)`; unlock is `swap(0, Release)` and a wake of
    one waiter when the old value was `2`. Every acquisition is an `Acquire` read-modify-write
    and every unlock a `Release`, so a previous owner's writes before its unlock happen-before
    the next owner's critical section, whatever path acquired. The slow path (timed or not, and
    every condition reacquisition) acquires only by `swap(2)` and never turns `2` back into `1`:
    an owner that came through it may have waiters parked behind it.
  - *Wake responsibility.* A timed waiter gives up only after a `swap(2)` that found the word
    held by another owner; that swap leaves it `2`, so the current owner's unlock still wakes
    the next parked waiter. A waiter that received an unlock's only wake and resumes after its
    deadline finds the `0` that unlock left and ACQUIRES (it does not abandon a free mutex with
    others parked behind it); if a third thread took the mutex in between, the waiter gives up
    and that owner's unlock (of the `2`) carries the wake on. No path infers "no waiters" from a
    wake that returned `0` (see *Every waiter counted is placed*).
  - *Boundaries.* An available mutex is acquired whatever the deadline, even one already passed
    (no system call). A deadline observed while the mutex is free acquires it; `TimedOut` means
    the deadline passed and another owner held the mutex at the last attempt. Every retry in one
    call passes the same instant: a wake, `ValueChanged` or a spurious return never extends it,
    and after such a return the deadline is checked before waiting again, so `ValueChanged`
    churn cannot carry a call past it. A missing clock is `Failed(Unavailable)`, never an
    untimed wait. A timeout is not a return-time guarantee: it is observed by the kernel's
    collector (each CPU's tick at the latest), and returning needs a CPU and, for a condition
    wait, the mutex.
  - *Relative helpers.* `*_timeout` read the clock once, first, and refuse a duration wider than
    `u64` nanoseconds or a deadline that would overflow with `Failed(InvalidArgs)` (never a wait
    without end); with no clock, `Failed(Unavailable)`. Either failure returns before anything is
    attempted: a condition wait then never released its mutex.
  - *Condition wait.* The caller holds the mutex; the sequence is read under it; the mutex is
    unlocked; NR 9 compares the sequence with that reading (a notification between the reading
    and the park is seen as `ValueChanged`, i.e. `Notified`); then the mutex is reacquired
    through the contended path, WITHOUT a deadline, on every return path: a timeout on the
    sequence, a timeout after a requeue onto the mutex word, an error. The timeout or error
    result is kept through the reacquisition and returned with the mutex held. `Notified`
    includes spurious returns.
  - *Predicate wait.* `keep_waiting` is evaluated only with the mutex held: first, and after
    every return. A notification is never taken as satisfaction. Rule: the condition, evaluated
    under the reacquired mutex, wins over a timeout in the same round (`Satisfied`); `TimedOut`
    only if it still asks to wait; a failure is returned as `Failed` without evaluating it again.
    One deadline for every wait of the loop.
  - *Broadcast and requeue* are unchanged (above): NR 17 wakes one and moves the rest to the
    mutex word, `CONTENDED` stored first, the capacity-limited continuation kept, never a
    wake-all except after `WouldBlock`. A moved timed waiter keeps its deadline on the mutex word
    (NR 17's contract); if it expires there it still reacquires the mutex, through the contended
    path, so the unlock chain behind it is intact. Ordinary, timed and requeued waiters share the
    one word protocol.
  - *Preconditions (not checked):* the caller of a condition wait holds the mutex; one condition
    variable is used with one mutex; the scope is valid for the word's memory (an untimed lock
    whose word the kernel rejects retries without end, as before).
  - *Limits.* The inherited wake-capacity limitation applies (`0` from a wake may be a capacity
    refusal); no priority inheritance; no fairness guarantee (a barger can take a free mutex
    before a woken waiter).
- A waiter table slot exists for every possible task, so a wait cannot run out of waiter storage.
  The capacity refusal is still implemented (`TaskTableFull`, decided before anything is written).
- Robust-futex cleanup at task exit wakes each robust word in the EXITING task's own address space,
  under its private key and, when an object backs the word, its shared key, whatever the waiters'
  masks (a `MATCH_ANY` wake).

## Timekeeping (SCHED-TIME-FOUNDATION1)

ABI v12 adds a nanosecond clock that is separate from the scheduler tick. Since ABI v13
(FUTEX-ABS-BITSET1) `FutexWait` deadlines are instants on this clock's `CLOCK_MONOTONIC`, as
`ClockNanosleep`'s are. IPC and reply deadlines, budgets and scheduler quanta keep their tick
semantics; nothing in those paths reads this clock.

- **`Timespec`** (`#[repr(C)]`, 16 bytes, 8-aligned): `sec: i64` at offset 0, `nsec: i64` at
  offset 8. Every value the kernel writes is normalized, `0 <= nsec < 1_000_000_000`. A value the
  kernel reads (NR 19) must be normalized and have `sec >= 0`, else `InvalidArgs`.
- **`CLOCK_MONOTONIC` (`1`)**: nanoseconds since the clock origin, the counter value sampled on
  the bootstrap CPU before userspace starts. It never moves backward as observed by any sequence of
  reads on any CPU, and it advances while CPUs idle.
- **`CLOCK_REALTIME` (`0`)**: UTC since the Unix epoch, defined only after an authorized
  `ClockSetRealtime`. Before that, `ClockGetTime(CLOCK_REALTIME)` returns `Unavailable` (`11`).
  The kernel never invents an epoch. Realtime is `monotonic + offset`; the offset is published
  under a sequence count, so a reader sees either the old or the new offset, never a mix. A reader
  that sees a write in progress through 64 bounded retries returns `Unavailable` instead of
  spinning, and a writer that finds another write in progress gets `WouldBlock` with nothing
  changed. Setting realtime does not move `CLOCK_MONOTONIC`.
- **`ClockGetTime(clock_id, ts_ptr)`** (NR 18): checks run in this order. An unknown clock, a null
  pointer, a pointer that is not 8-aligned, or a range that wraps returns `InvalidArgs`. If the
  clock has no value, it returns `Unavailable`. If the caller may not write to any of the 16 bytes
  (nothing mapped, read-only, the hole a fork leaves for excluded memory), it returns `PageFault`.
  Otherwise it writes one `Timespec` and returns `0`.
  - *Copy-on-write* (VM-COPYOUT1). A page that a fork left read-only until its first write is
    writable memory. The kernel makes the caller's private copy, as a store would, and the call
    succeeds the first time. No other process sees the write. A caller needs no retry and no
    store to the page beforehand. Demand-backed memory that is not mapped yet is not mapped by
    this call: that is `PageFault`.
  - *Resource failure.* If a private copy cannot be made, the call returns `Internal` (`255`: no
    frame, memory object or capability slot), or `WouldBlock` (`7`) when another CPU did not
    acknowledge an invalidation, or when other threads of the process changed the page during each
    of 16 attempts. Trying again later is correct.
  - *All or nothing.* On every error none of the 16 bytes is written. If the first of two pages
    already had its private copy, it keeps it: same bytes, one more private page of the caller's.
  - *Order against a fork.* A child gets the 16 bytes from before the write or all of the answer,
    across a page boundary too. An unsynchronized thread that reads them meanwhile has no such
    promise.
- **`ClockSetRealtime(ts_ptr)`** (NR 19): the pointer is checked first (`InvalidArgs`), then the
  policy. A caller that is not `SystemServer` gets `MissingRight`, and nothing is read or changed.
  Then come the copy-in (`PageFault`), the value check (`InvalidArgs`) and publication; it returns
  `0`.
- **Sources** (`src/arch/clock.rs`; no frequency is hard-coded):

  | port | counter | frequency evidence | cross-CPU |
  |---|---|---|---|
  | x86_64 | `rdtsc` (after `lfence`) | measured against the 8254 PIT (1 193 182 Hz) over three 10 ms windows; the median is used | not proven synchronized, so reads are clamped nondecreasing through one global `fetch_max` |
  | AArch64 | `CNTPCT_EL0` (after `isb`) | `CNTFRQ_EL0` | one system counter shared by every PE |
  | RISC-V | `time` CSR | the device tree's `/cpus/timebase-frequency` | one platform `mtime` shared by every hart |

  If a port cannot find its frequency evidence, it installs no source, and both clocks return
  `Unavailable`. Boot logs `TIMEKEEP_SOURCE source=… freq_hz=… res_ns=…
  cross_cpu_synchronized=…`.
- **Resolution** is `ceil(1e9 / freq_hz)` ns: the counter's, not the tick's. A nanosecond field
  does not by itself claim nanosecond precision.
- **Conversion** of `delta * 1e9 / freq` is done in 128 bits. A result that would not fit `u64`
  (about 584 years of uptime) is refused rather than wrapped.
- **Locking**: NR 18 and NR 19 are split from birth on every port and take no broad lock. The clock
  read takes no lock. The copy-out judges and writes all 16 bytes in one hold of the caller's VM and
  memory seams (ranks 5 and 6), and nothing else if the pages are writable. A private copy runs
  between two such holds through the owners the page-fault route uses; no domain lock is held while
  it waits for another CPU. The
  realtime writer claims the sequence with one compare-and-swap; it does not spin.

### Userspace clock fast path (VDSO-TIME1): deferred

Clock reads go through NR 18. A shared-clock page or ELF vDSO would let userspace skip the trap,
but it is **deferred**, because its prerequisites cannot be proven in this tree (audit:
SCHED-TIME-FOUNDATION1 D):

| prerequisite | x86_64 | AArch64 | RISC-V |
|---|---|---|---|
| user-mode counter read | `rdtsc` is not trapped (`CR4.TSD` clear), but the TSC is not proven synchronized or invariant across CPUs (`qemu64` reports no invariant TSC), and a fast path must not read it directly across CPUs | `CNTKCTL_EL1` is never configured, so `EL0PCTEN`/`EL0VCTEN` keep their reset value and an EL0 read of the counter traps | `scounteren.TM` is never set, so U-mode `rdtime` traps; it also depends on firmware's `mcounteren`, which the kernel cannot establish |
| kernel-owned read-only page in every address space | no mechanism | no mechanism | no mechanism |
| discovery of the page by userspace | no auxiliary vector, no startup-argument field | same | same |
| page lifetime across fork / CoW / teardown and ASID reuse | unproven (the borrowed initramfs MemoryObject never frees its frames on teardown, a partial precedent, but fork and CoW of such a mapping are not covered) | same | same |

The sequence-count publication a fast path would read already exists (the realtime offset
seqcount, reads bounded at 64 retries). A future implementation needs the rows above
established per port, a read-only mapping of one kernel page with a documented address
contract, and a syscall fallback whenever the page's sequence is odd or its source is not
proven synchronized. That is the only behaviour x86_64 may have until TSC synchronization is
proven.

### Sleeping: `ClockNanosleep` (NR 20)

`ClockNanosleep(clock_id, flags, req_ptr, rem_ptr)` blocks the caller until `CLOCK_MONOTONIC`
reaches a deadline, then returns `0`. It is never answered before the deadline. The user runtime
offers `clock_nanosleep(clock, flags, &req, rem)` and `nanosleep(&req, rem)` (the latter is a
relative sleep on `CLOCK_MONOTONIC`).

- **Deadline.** It is fixed once, at admission, as an absolute monotonic instant in nanoseconds
  (`timekeeping::sleep_deadline_at`):
  - relative, on either clock: `now + req`. Elapsed time is not changed by a realtime adjustment.
  - absolute `CLOCK_MONOTONIC` (`TIMER_ABSTIME`): `req` itself.
  - absolute `CLOCK_REALTIME`: the monotonic instant at which realtime reaches `req`, computed
    from one coherent realtime read at admission. A later `ClockSetRealtime` does **not** move an
    admitted deadline; this kernel sets realtime once, from the control plane.
- **Realtime.** `CLOCK_REALTIME`, relative or absolute, requires an initialized realtime clock;
  otherwise the call fails with `Unavailable` and nothing is parked.
- **Zero and expired deadlines.** A zero duration, or an absolute deadline at or before now,
  returns `0` at once. Nothing is registered and the caller is not descheduled.
- **Overflow.** A deadline beyond `u64` nanoseconds saturates to `u64::MAX` (about 584 years of
  uptime). Such a sleep never ends on its own, and it never wraps into an early deadline.
- **Errors, in check order.** `InvalidArgs` for an unknown clock, an undefined flag bit, a null or
  misaligned `req_ptr`, or a misaligned `rem_ptr`. Then `PageFault` if `req_ptr` is not readable.
  Then `InvalidArgs` if `nsec` is outside `[0, 1e9)` or `sec < 0`. Then `Unavailable` if
  realtime is not initialized or there is no monotonic source. Every refusal publishes nothing.
- **No signals.** POSIX writes `rem` only when a sleep is interrupted. Nothing interrupts a sleep
  here; it ends at its deadline or with its task. So `rem_ptr` is accepted (its alignment is
  checked), it is never written, and there is no `EINTR`. A future signal contract would end the
  cycle through the same exact-token claim and fill `rem` there; this ABI reserves the slot for
  that.
- **Lifecycle.** A sleep is a blocked task with its own cycle identity. The caller is registered
  in the FUTEX-TIME1 waiter table on a kernel-private `FutexKey::Sleep { tid }` key, which no word
  resolves to. So no `FutexWait`, `FutexWake`, `FutexCmpRequeue` or robust exit wake can reach it.
  The TCB is `Blocked(Futex(token))`, the token being `{slot, generation}`, and its
  `futex_wait_generation` is advanced in the registration hold. The park is NR 9's: the same
  deferral, compare-and-clear and read-back, on both routes. The frame carries the fail-closed
  provisional (`Internal`).
- **Ending.** The bounded FUTEX-TIME1 collector is the only owner that can end a sleep.
  - It reads `CLOCK_MONOTONIC` inside its claim, so a sleep is never ended early. A missing clock
    reads as "not reached".
  - It reserves the home run-queue slot before it claims (FUTEX-WAKE-CAP1), then makes the task
    `Runnable`, retires the record and parks a `BlockedSyscallClass::Sleep` completion (success,
    `ret0 = 0`, generation-bearing) in one hold, and commits the reserved slot.
  - If the home queue is full, nothing changes: the task stays `Blocked` and its record stays
    due, and a later pass places it. A sleeper is never `Runnable` without a slot.
  - The resume boundaries consume the completion exactly where they consume a timed `FutexWait`
    one: the x86_64 completion registers and RISCV-PARK-RET1's parked-return commit included.
  - Exit retires the record, so a dead sleeper is never resurrected. A stale token claims nothing,
    and a claimed cycle cannot be claimed again.
- **Resolution and latency.**
  - The deadline is compared at the counter's resolution (`res_ns`: 1 ns at or above 1 GHz, 16 ns
    on the QEMU AArch64 counter, 100 ns on the QEMU RISC-V `time`).
  - A sleep ends at the first collector pass after its deadline. Passes run in every trap tail on
    every CPU (syscalls, timer ticks, device interrupts) and at every kernel-thread return. With
    no other activity the next pass is the next timer tick, at most one period: 0.8 s on x86_64,
    50 ms on AArch64, 10 ms on RISC-V. Placement and dispatch add scheduling latency on top. No
    wake latency is promised; only the lower bound is.
- **Timer granularity (x86_64).** The 0.8 s x86_64 period is a re-armed LAPIC count, and every
  serviced interrupt is one scheduler tick. The FutexWait and IPC tick timeouts rely on that for
  their lower bound (`n` ticks span at least `n − 1` periods). Programming an earlier one-shot for
  a sleep would add interrupts that advance the tick early and break those bounds. This stage
  therefore does not change the programming. The integration point for finer sleep wake-ups is a
  per-CPU earliest-deadline one-shot whose interrupt is not counted as a period, or tick
  accounting derived from `CLOCK_MONOTONIC`. That is a timer change outside this stage.

## Fork contract (current behavior)

- Child is created via CoW address-space clone and resumes from copied parent user context.
- Child return register (`arg0` / arch return register, e.g. `x0`) is set to `0`.
- Child preserves parent `arg1..arg5`.
- Parent `Fork` syscall return is child TID (`ret0`).
- If child inherits a TLS pointer, TLS-restore pending is enqueued for child.
- Child robust-futex state is initialized empty (no inherited robust-futex head/list record).
- **Memory excluded from fork** (NR 13 mode `0x3`, VM-SHARED2, ABI v17). The parent's mappings of it
  stay on their frames with their permissions; they are not write-protected, marked copy-on-write or
  invalidated. In the child the range is unmapped and no capability in its CNode names the object.
  All other memory is forked copy-on-write as before, adjacent pages included. If the parent's page
  table and the objects disagree about what is excluded, the fork is refused (`WrongObject`) before
  anything is written.
- **`WouldBlock` for a pending transfer.** `Fork` returns `WouldBlock`, and no child exists, while a
  capability transfer already published to an endpoint whose receive right the child would inherit
  would give the child excluded memory. The transfer stays queued, unchanged, for its receiver; a
  `Fork` issued after it has been received can succeed. The kernel does not wait. Transfers bound to
  one receiving thread, replies, transfers of ordinary memory and transfers on endpoints the child
  cannot receive from do not refuse a fork.
- The order between the two is the child's publication: a transfer published before it is pending, a
  transfer published after it is a new grant on an endpoint that both processes can receive from.
  A send that has entered the kernel but is not yet published counts as after. A process that keeps
  receiving excluded memory on an endpoint it lets a child inherit has to stop doing one of the two.
- Two threads of one process may fork at the same time (VM-COW-ORDER1). Neither waits for the other or
  is refused because of it. Each child has memory as it was at its own fork, whichever fork finishes
  first, and a fork that fails changes nothing for the other's child.
- **When a capability is inherited** (VM-COW-LIFETIME1; this states what v17 does and changes nothing).
  After the memory is cloned, the fork gives the child the parent's capabilities one after the other.
  Each is inherited when its turn comes; there is no single moment for all of them.
  - Another thread releases one with `CapRelinquish` *before* its turn: the child does not get it, and
    the fork does not fail because of it. The child still has the memory that was mapped at the clone.
  - It is released *after* its turn: the child has a capability of its own and keeps it, as NR 22 says
    of every delegated child.
  - A release that runs at the same time as the fork can fall on either side. A caller that needs one of
    the two results has to finish the release before `Fork`, or make it after `Fork` has returned.
  - A capability that the parent still has and that cannot be given to the child, for want of room for
    example, fails the fork, and nothing of the child is left.
- A refused `Fork` puts its error code in the first return lane on AArch64 and RISC-V (`x0` / `a0`),
  like every other syscall there. Codes are 1..=11 and 255; a child TID is at least `10000`
  (`INITIAL_DYNAMIC_TID`), so the lane is unambiguous.

## CoW staged limitation and exhaustion behavior

- CoW marks are kept per address space, one per page, in ordered sets on the kernel heap. There is no
  fixed page limit (the earlier `MAX_COW_PAGES` tables of 1024 and 256 entries are gone); the bound is
  the kernel heap. `MemoryObjectFull` remains the error of a clone that cannot add a mark, reached
  only by injection in hosted tests.
- Failed CoW clone/fork now cleans up partial child clone state by destroying the in-progress child ASID/mappings and clearing child CoW records before returning error.

## `VmBrk` staged contract (syscall `14`)

- Current implementation is intentionally minimal and **per-task**.
- Staged ownership gate: only thread-group leader may issue `VmBrk`; non-leader threads are rejected.
- `args[0] == 0`: query current break.
  - Returns current `brk_end` when bounds exist for current tid.
  - Returns `0` when no brk bounds are set yet.
- `args[0] > 0`: set-break request.
  - Validates userspace range (must be below kernel-space split).
  - If no bounds exist yet, non-query requests are rejected (`InvalidArgs`) to avoid creating an empty `[base,end)` heap window.
  - Rejects requests below `base`.
  - Growth (`requested >= current_end`) only updates the byte-granular `brk_end`; heap pages continue to be mapped lazily on demand faults.
  - Shrink (`requested < current_end`) updates `brk_end` after page-granular unmap bookkeeping succeeds. The unmap window is `align_up(requested, PAGE_SIZE)..align_up(current_end, PAGE_SIZE)`, so the partially used page containing `requested` is preserved and lazy/unmapped pages in the shrink range are skipped safely.
- Initial bounds are installed for the first user task at ELF boot/startup using:
  - `heap_base = page_align_up(max(PT_LOAD.p_vaddr + PT_LOAD.p_memsz))`
  - `set_task_brk_bounds(leader_tid, heap_base, heap_base)`
- Growth relies on existing demand-page-fault behavior in `[brk_base, brk_end)` to allocate/map heap pages lazily when touched.
- Fork staging rule: child process leader copies parent leader brk bounds (base/end).
- Spawn-thread staging rule: spawned threads do not receive independent copied brk bounds.
- Future work: move from tid-keyed staging toward process-wide brk ownership/model.

## Floating-point and vector registers are not part of this ABI

**No syscall argument, no return value, no startup argument and no IPC payload is ever passed in a
floating-point or vector register, on any architecture.** Every lane in this document is an integer
register, and so is every startup-argument slot handed to a freshly spawned task. There is no
`f32` or `f64` anywhere in the shared IPC ABI crate or in any userspace crate, and a repository
guard fails if one appears.

On **RISC-V this is load-bearing, not incidental** (canonical 199E-R1F). Userspace is built
**RV64IMAC / LP64 soft-float**: the user target is `lp64` with features `+m,+a,+c` and no `F`, `D`
or `V`. The kernel target remains **RV64GC / LP64D**, so the two sides deliberately differ — and
the difference is intentionally and **exclusively** FP capability and FP ABI, with identical
integer feature sets and a guard on any other divergence. It is sound only because no syscall,
startup or IPC interface carries an FP value. They are separate ELF images and are never linked
together.

The reason is the asynchronous-preemption contract. A timer interrupt can preempt a user task at
any instruction, and the saved context (`RiscvTrapFrame`, `UserRegisterContext`) holds the integer
register file only — there is nowhere to put `f0..f31` or `fcsr`. Permitting user floating-point
would therefore mean silently losing it across a preemption. Instead:

- every return to U-mode forces `sstatus.FS = Off` and `VS = Off`;
- an unsupported floating-point or vector instruction raises an illegal-instruction trap and
  **fails closed** through the ordinary per-task user-fault policy — the task is faulted, the
  kernel is not;
- there is no emulation, no lazy-FPU and no partial save area.

Full FP/vector support is future work and requires **per-task FP ownership plus save/restore**.
Until it lands, **a userspace ABI that needs to pass a floating-point value must marshal it as
integer bits**; adding an FP lane to a syscall would be an ABI change requiring that
context-management stage first.

## Argument register layout (`args[0..]`)

- `args[0]`: endpoint capability id
- `args[1]`: user pointer (small copy path) or shared-region offset (grant path): a page-aligned
  byte offset relative to the underlying `MemoryObject` — not a page index and not a virtual
  address (see the shared-memory contract below)
- `args[2]`: length
- `args[3]`: inline payload lane 0 (kernel/no-ASID path) and recv metadata lane 0
- `args[4]`: inline payload lane 1 (kernel/no-ASID path) and recv metadata lane 1
- `args[5]`: optional transfer capability id (`0` or `u64::MAX` => none)

### `IpcRecvTimeout` argument layout

- `args[0]`: receive endpoint capability id
- `args[1]`: user receive buffer pointer
- `args[2]`: user receive buffer length
- `args[3]`: timeout budget in scheduler ticks (`0` means immediate probe)
- `args[4]`: user pointer to an `IpcRecvMetaV2` struct, or `0`
- `args[5]`: its length in bytes; at least `40` (`IPC_RECV_META_V2_ENCODED_LEN`) selects the recv-v2 form

This text called `args[4]` and `args[5]` reserved until VM-COPYOUT2. The kernel and the runtime have used them for
the metadata pointer since recv-v2 existed (`IpcRecv` has its own in `args[3]` and `args[4]`), so nothing changed
but the text. A legacy caller passes `0` in both and gets the plain form.

`IpcRecvTimeout` semantics:

- `args[3] == 0`: immediate probe, empty queue returns `WouldBlock`.
- `args[3] > 0`: kernel arms a timed wait-state and returns `TimedOut` when the deadline expires without a message.

### `IpcCall` argument layout

- `args[0]`: send endpoint capability id
- `args[1]`: payload pointer (user) or inline lane source selector (kernel/no-ASID)
- `args[2]`: payload length (must be `<= Message::MAX_PAYLOAD`)
- `args[3..4]`: inline payload lanes for kernel/no-ASID path
- `args[5]`: caller reply-receive endpoint capability id (kernel mints and transfers ephemeral reply cap)

`IpcCall` runtime semantics (current contract):

- `IpcCall` performs request send/queue only.
- Reply payload is **not** consumed from syscall return registers.
- Caller must receive replies explicitly via `IpcRecv`/`IpcRecvTimeout` (recv-v2 out-meta path).
- Old inline reply-consumption behavior is obsolete and must not be assumed.

### `IpcReply` argument layout

- `args[0]`: reply capability id (`CapObject::Reply` with `SEND` right)
- `args[1]`: payload pointer (user) or inline lane source selector (kernel/no-ASID)
- `args[2]`: payload length (must be `<= Message::MAX_PAYLOAD`)
- `args[3..4]`: inline payload lanes for kernel/no-ASID path
- `args[5]`: reserved (must be `0`)

### `VmMap` argument layout

- `args[0]`: address-space mapping capability id (`CapId`)
- `args[1]`: virtual address (page-aligned)
- `args[2]`: mapping length in bytes (rounded up to page size)
- `args[3]`: protection flags bitmask (`READ=0x1`, `WRITE=0x2`, `EXEC=0x4`)
- `args[4]`: reserved (must be `0`)
- `args[5]`: reserved (must be `0`)

### `VmAnonMap` argument layout

- Syscall number: `13`
- `args[0]`: reserved for future use; portable callers should pass `0`
- `args[1]`: virtual address (page-aligned)
- `args[2]`: mapping length in bytes (rounded up to page size)
- `args[3]`: protection flags bitmask (`READ=0x1`, `WRITE=0x2`, `EXEC=0x4`)
- `args[4]`: mode. Bit 0 `VM_ANON_F_OBJECT` (ABI v16) selects object mode; bit 1
  `VM_ANON_F_FORK_EXCLUDED` (ABI v17) next to it excludes the object from fork. With bit 0 set every
  bit from 2 up must be `0`. With bit 0 clear the value is ignored, as before v16; portable callers
  pass `0`.
- `args[5]`: reserved for future use; portable callers should pass `0`

`VmAnonMap` semantics:

- The syscall is public v17 and wired; it is not reserved or deprecated.
- The kernel validates the `(addr, len, prot)` triple, rejects zero length and
  non-page-aligned addresses, rounds length up to page size, allocates anonymous
  MemoryObjects page-by-page, and maps them into the current address space.
- Success returns `ret0=addr`, `ret1=rounded_length`, `ret2=0`.
- Partial mapping failures roll back physical mappings already installed for the
  requested range; any already allocated MemoryObject cap slots are reclaimed
  with the task cspace on exit.
- The per-page path does not zero its frames (pre-existing; unchanged in v16).

`VmAnonMap` object mode (`args[4]` bit 0, STORAGE-TRANSPORT1, ABI v16):

- One MemoryObject, one capability, one contiguous run of frames, zeroed through the kernel's
  direct map before the first user mapping exists. At most `VM_ANON_OBJECT_MAX_PAGES` (16) pages.
- `prot` must include `READ` and must not include `EXEC`. Every page of the range must be unmapped;
  object mode never replaces a mapping.
- Success: `ret0 = addr`, `ret1 = rounded length`, `ret2 = capability` (full width, `READ | WRITE |
  MAP`). On AArch64 / RISC-V `ret2 == 0` is the error test.
- All-or-nothing: on every refusal or failure no page is mapped, no capability is left in the CNode
  and no frame stays allocated. A failed install whose TLB shootdown is not acknowledged keeps the
  object pinned and the capability held (quarantine), never freed under a stale translation.
- Release by the owner: NR 4 explicit `(cap, addr, len)` — unmap the owner's range, revoke the
  capability and every delegated copy (and its transfer mapping); the frames return to the
  allocator when the last capability, mapping and pin go. Release of a receiver's transfer mapping:
  NR 4 `(cap, 0, 0)` on the receiver's copy. An owner that exits without releasing is reclaimed at
  reap.
- Mode `0x3` (`VM_ANON_F_OBJECT | VM_ANON_F_FORK_EXCLUDED`, VM-SHARED2, ABI v17) is the same
  operation, with the same results, bounds, failures and release; the object is excluded from fork
  from before it is visible until it is destroyed. The flag cannot be set, cleared or read later. It
  belongs to the object: a read-only alias, a receiver's transfer mapping and an explicitly delegated
  capability are all excluded from the holder's own forks. Sending or delegating the object to another
  process, a child included, stays possible and is the only way that process gets it.

### `SpawnThread` argument layout and runtime contract

- Syscall number: `11`
- `args[0]`: `tls_base`
- `args[1]`: `user_stack_top` (**must be 16-byte aligned**)
- `args[2]`: `user_entry`
- `args[3..5]`: reserved (must be `0`)

`SpawnThread` semantics:

- Parent/current thread id is derived by the kernel (not passed by userspace).
- New thread starts at `user_entry` with initial SP=`user_stack_top`.
- Initial user arg register lanes (`arg0..arg5`) are zeroed.
- TLS base is installed and TLS restore is marked pending for first resume/application.
- Returning from `user_entry` is currently undefined/unsupported unless userspace takes an explicit exit path.

### `TransferRelease` argument layout

- `args[0]`: receiver-local transferred capability id (`CapId`)
- `args[1]`: mapped virtual base address (page-aligned)
- `args[2]`: mapped length in bytes (rounded up to page size by kernel)
- `args[3..5]`: reserved (must be `0`)

### `CapRelinquish` argument layout and contract (VFS-LIFETIME1, ABI v15)

- `args[0]`: a capability id in the caller's own CNode that names a MemoryObject
- `args[1..5]`: reserved (pass `0`)
- Success: `ret0` = delegated children re-parented, `ret1` = `1` if the object left the registry,
  `ret2` = `CAP_RELINQUISH_STATUS_DONE` (`1`).
- Ownership: only the named slot goes. A child delegated from it (an IPC transfer recipient's copy)
  keeps its slot, rights and mappings; its delegation link now starts at the released slot's own
  parent, so the source's NR 4 revoke still reaches it. With no parent the child becomes a root.
  The same holds for a copy that a concurrent `Fork` has already given to its child ("Fork contract").
- Commit point: the slot clear and the link edits happen together under the capability lock,
  after a re-check that the slot and every planned link are unchanged; the reference drop and any
  registry removal follow under the memory lock. A refusal changes nothing.
- Retries and slot reuse: a `CapId` carries its slot generation, so a retried release of a slot that
  is already gone (or reused) returns `InvalidCapability` and never touches the newer occupant.
- Refusals: see the v14 → v15 note. `WouldBlock` is the only one a caller retries.

### `ControlPlaneSetCnodeSlots` argument layout

- `args[0]`: target process id (`pid != 0`)
- `args[1]`: requested cnode slot capacity (kernel clamps to `[1, MAX_CAPABILITIES_PER_CSPACE_HARD]`)
- `args[2..5]`: reserved (must be `0`)

`ControlPlaneSetCnodeSlots` semantics:

- Caller policy:
  - `TaskClass::SystemServer`: may resize any target process cnode.
  - non-system-server caller: may only resize its own process cnode.
- Existing process cnode:
  - resized in-place if present.
- Missing process cnode:
  - kernel creates process cnode binding with requested capacity (subject to policy and global slot budget).
- Errors:
  - `InvalidArgs` for `pid == 0` and malformed reserved-arg usage.
  - `MissingRight` when caller policy does not permit targeting the requested process.
  - `Internal` when kernel capacity/budget constraints reject the resize path.

`TransferRelease` fast path for steady-state recycle loops:

- `args[1]=0` and `args[2]=0` means “release via active mapping record”.
- Kernel looks up the receiver’s active transfer mapping for `args[0]` and unmaps/revokes using recorded bounds.

## IPC model details

- **Synchronous rendezvous-friendly path**: small payloads (up to register lanes) can be passed through register lanes without kernel-side user-buffer copying on kernel/no-ASID paths.
- **Capability transfer opportunity on each IPC**: send can optionally attach a capability; recv returns transferred cap id in `ret2`.
- **Inline payload freeze**: `Message::MAX_PAYLOAD` is frozen at **128 bytes** for the current ABI generation.
- **Medium payload policy** (`129..=1024` bytes): fragmentation protocol (see `doc/IPC.md` §2).
- **Large payload shared-memory path**: if send length exceeds `Message::MAX_PAYLOAD`, sender provides a transferable memory capability and kernel sends `OPCODE_SHARED_MEM` metadata (`SharedMemoryRegion { offset, len }`, 16 bytes, unchanged layout).
- **Shared-region descriptor (SHARED-REGION-OFFSET1)**: `offset` and `len` are bytes. `offset` is relative to the underlying `MemoryObject`; a `DmaRegion` capability restricts that interval to its own window and is never added to it. `offset` must be page-aligned. `len` is the exact logical length; the page-rounded `round_up(len, PAGE)` is what is mapped, registered and released. The page-rounded selection `[offset, offset + round_up(len))` must lie inside the capability's window (the whole object for a `MemoryObject`) and the object, with every end computed in checked arithmetic. `IpcSend` refuses any other descriptor with `InvalidArgs` before anything is published: a misaligned offset, `len == 0`, an overflowing end, or a selection outside the window or object (a `MemoryObject` descriptor whose `len` fits but whose `offset + len` does not was accepted before, and is now refused). Every receive path — NR 2, NR 5, NR 30 and the direct delivery — maps page *i* to the object's frame at `offset + i * PAGE`. A non-page-multiple `len` exposes the rest of its final page, which lies inside the same authorized backing; no byte-level isolation of that tail is provided.
- **Shared-memory recv map intent (optional)**: for user-mode `IpcRecv` on `OPCODE_SHARED_MEM`, `args[4]` may carry map-intent bits (`READ=0x1`, `WRITE=0x2`); `0` keeps default read+write mapping intent. If `WRITE` is requested, transferred capability must also carry `WRITE`.
- **Shared-memory recv attenuation**: when map-intent omits `WRITE`, receiver-local transferred capability is attenuated to `READ|MAP`.

## Shared-memory contract freeze (Phase 6)

- For user tasks (tasks with a bound user ASID), `IpcRecv` for `OPCODE_SHARED_MEM` **requires** a non-zero mapping target pointer and sufficient length budget.
- Compatibility descriptor-only receive fallback has been removed for user-mode shared-memory receives.
- Receiver-side auto-map + active mapping tracking + `TransferRelease` lifecycle is the required migration path.

## Phase 6 migration policy (ABI v10 window)

- **Timed wait migration target**: control-plane services should migrate blocking receive loops to `IpcRecvTimeout` with explicit tick budgets; indefinite waits are allowed only where watchdog/supervisor policy explicitly permits.
- **Request/reply migration target**: for standard RPC flows, use `IpcCall`/`IpcReply` single-use reply-cap semantics instead of maintaining ad-hoc reply endpoints.
- **Legacy choreography deprecation**: two-endpoint request/reply choreography is deprecated for new or updated core services during Phase 6. Existing deployments remain supported during the migration window.
  - **waiver ledger source**: `doc/PROJECT_HISTORY.md`.
- **Shared-memory lifecycle requirement**: services receiving shared-memory auto-maps must complete `TransferRelease` as the release primitive; manual side-band cleanup protocols are deprecated.
- **Removal gate**: legacy request/reply choreography removal is deferred until all core control-plane services are migrated and Phase 6 exit criteria are met.
- **Current migration snapshot**: Phase 6 pass 2 migrates the VFS control-plane kernel-IPC roundtrip receive path to bounded timed receives (`IpcRecvTimeout`-equivalent kernel deadline receive), establishing the first service-level cut.
- **Current migration snapshot (pass 3)**: VFS migration path now uses an explicit receive-budget helper for timed queue draining, including zero-tick budget coverage for already-queued request/reply flow.
- **Current migration snapshot (pass 4)**: VFS migration includes a deprecation guardrail test that blocks regression to legacy blocking `IpcRecv` usage in the migrated control-plane roundtrip path.
- **Current migration snapshot (pass 5)**: VFS migration pass-2/3/4 bundle is validated together, with stabilized deprecation guardrail enforcement against legacy blocking `IpcRecv` regression.
- **Current migration snapshot (pass 6)**: Supervisor control-plane receive loop now uses budget-aware receive draining (nonblocking probe plus timed receive when possible), with guardrails against regression to legacy blocking `IpcRecv`.
- **Current migration snapshot (pass 7)**: control-plane module-level guardrails now assert migrated VFS/supervisor sources remain free of legacy blocking `IpcRecv` call-sites.
- **Current migration snapshot (pass 13)**: Process Manager kernel-IPC roundtrip now uses reply-cap call/reply choreography (`create_reply_cap_for_caller` + `ipc_reply`) instead of ad-hoc two-endpoint server reply sends.
- **Current migration snapshot (pass 14)**: VFS kernel-IPC roundtrip now uses reply-cap call/reply choreography (`create_reply_cap_for_caller` + `ipc_reply`) instead of ad-hoc two-endpoint server reply sends.
- **Current migration snapshot (pass 19)**: Phase 6 service migration/deprecation slices are complete at the service level; core control-plane services are recorded as migrated or dated-waived in `doc/PROJECT_HISTORY.md`, with final global sign-off held until remaining Phase 4 lifecycle closure.

## Return layout

- `ret0`: status/value (sender tid for recv)
- `ret1`: auxiliary value (message length)
- `ret2`: transferred capability id (`u64::MAX` sentinel when none)
- `error`: syscall error code (`0` means success)

### RISC-V: the return of a syscall that parks (RISCV-PARK-RET1)

On RISC-V the user runtime's `ecall` declares `a0..a2` as outputs and `a3..a5`, `a7` as preserved
inputs; `a0` carries the error code when non-zero, otherwise `ret0`, and `a1`, `a2` carry `ret1`,
`ret2` (the whole register contract is the next section). Every syscall continuation resumes with the result of THAT invocation, at the instruction
after its `ecall` (the bridge advances `sepc` once, at trap entry), whichever way it resumes:

- **through its own trap** (it never left the CPU): from the frame's return fields;
- **after it parked** (it left the CPU and a later dispatch resumes its saved context): from that
  context. A class whose result is final when the caller leaves the CPU — an untimed `FutexWait`
  (`1`: a parked wait is resumed only after a wake, or a requeue and a wake, claimed it) and `Yield`
  (`0`) — has
  its result committed into the frame's `a0..a2` register and argument lanes immediately before the
  park capture (`riscv_commit_final_park_result`), so every resume arm installs it. A blocking IPC
  receive or send is NOT committed at the park: its result belongs to the completion that ends it
  (a delivery, a timeout, a server death), which publishes it into the saved context or parks an
  exact `{tid, asid, generation}` record the resume consumes. A TIMED `FutexWait` (FUTEX-TIME1) is
  in the second group on every architecture: its result is not known when it parks, so its frame
  carries a fail-closed provisional (`Internal`), and the claim that ends it (wake or timeout)
  publishes `1` or `TimedOut` as the generation-bearing completion the resume boundary consumes
  (on x86_64, where a task resumed on another task's trap returns its continuation's registers,
  the consumer writes the result into RAX/RCX/RDX/R8 too);
- **after an asynchronous preemption**: the interrupted register file, verbatim — no syscall result
  is substituted.

A task that exits while parked is given no result. Before this stage a parked `FutexWait` resumed
with its own futex address in `a0`, which the runtime reported as an error.

### The RISC-V `ecall` register contract (RISCV-ECALL-A7-RET1)

Every RISC-V `ecall` in userspace (`yarm-user-rt`'s `raw_syscall`, and the two hand-written sites
in init's IRQ witness) is an inline-assembly statement, and its operand list IS the contract the
compiler optimizes against:

| register | the runtime declares | after the `ecall` |
|---|---|---|
| `a0` | `inlateout` | `ret0`, or the error code when the call failed |
| `a1`, `a2` | `inlateout` | `ret1`, `ret2` (`0` on an error) |
| `a3`, `a4`, `a5` | `in` | **exactly as the caller left them** |
| `a7` | `in` (the syscall number) | **exactly as the caller left it** |
| `a6`, `ra`, `sp`, `gp`, `tp`, `t0..t6`, `s0..s11` | not named | **exactly as the caller left them** |
| `pc` | — | the instruction after the `ecall` (`sepc` advanced once, at trap entry) |

The kernel keeps this contract on EVERY arm that resumes a syscall continuation — its own trap
(the same-task arm), a completion (the continuation arm, on the bridge and on the S-mode idle
dispatch), and a park or a switch (the switched ordinary arm, likewise on both): the result lanes
are `a0..a2` only, and every input and unnamed register comes from the saved register file, which
the bridge fills from the hardware frame at entry and no completion writes. An asynchronously
preempted task gets its whole register file back verbatim; a FRESH task (never ran) gets its
startup arguments in `a0..a5` and every other register from its zeroed register file (`a7 = 0`).

There is no separate error register. Before RISCV-ECALL-A7-RET1 the same-task and continuation
arms wrote the error code (or `0`) into `a3` and the switched ordinary arm forced `a7 = 0`, so a
caller resumed after a park lost its syscall number and one returning through its own frame lost
its fourth argument, behind the back of the compiler that had been told both survive. No consumer
read the `a3` error lane; userspace decodes errors from `a0`.

## `IpcRecv` / `IpcRecvTimeout` recv-v2 out-meta contract (current)

- Return register success/error only:
  - success: `ret0 == 0`
  - error: syscall error code path
- Recv metadata is returned only through `IpcRecvMetaV2` out pointer memory.
- No recv metadata lanes in `ret0..ret2` (and no `ret5` dependency).
- Reply payloads are delivered unchanged (no opcode-prefix stripping for replies).
- Legacy inline request-prefix stripping applies only to request-framed inline messages.

`IpcRecvMetaV2` encoded layout used by current tests/documented contract:

- bytes `8..10`: opcode (`u16`, LE)
- bytes `12..16`: payload length (`u32`, LE)
- bytes `16..24`: cap field (receiver-local cap id when capability materialization applies; otherwise sentinel)
- bytes `24..32`: recv-meta flags
- bytes `32..40`: sender tid/status lane (where applicable)

Output memory (`IpcRecv` and `IpcRecvTimeout`, plain and recv-v2, when a message is taken by the call itself;
VM-COPYOUT2):

- *What is written.* The 40 metadata bytes, if asked for, and as many payload bytes as the delivered message has. The
  rest of a longer buffer is not touched. If the two ranges overlap, the payload is what remains.
- *Copy-on-write.* A page that a fork left read-only until its first write is writable memory. The kernel makes the
  caller's private copy, as a store would, and the call delivers the first time. The caller needs no retry and no
  store to its buffers beforehand. An empty endpoint costs nothing: no page is looked at.
- *A page that cannot be prepared costs no message.* If a private copy cannot be made, the call returns `Internal`
  (`255`: no frame, memory object or capability slot) or `WouldBlock` (`7`: another CPU did not acknowledge an
  invalidation, or the pages changed in each of 16 attempts). The message is still first in the queue with everything it carries, no sender
  is woken and no output byte is written. A page that already had its private copy keeps it: same bytes, one more
  private page and capability of the caller's.
- *A capability that cannot be made costs the message*, and the next sender goes on: the caller's table has no slot, the kernel's
  table of delegation links is full, or the capability has ended. The call returns `Internal` for the first two.
- *Two exceptions, both about slots.* A private page takes a slot of the caller's table, and so does the capability of the message.
  (1) If a page has to be prepared and fewer than two slots are free for such a message, the call returns `Internal` and takes
  nothing. That repeats until slots come free, and meanwhile the message holds up those behind it. (2) If this very call made a page private and the
  capability then finds no slot, the message stays. That holds for this call only: the page is writable now, so the next
  call loses the message if the table is still full (VM-COPYOUT2A).
- *The error does not say whether the message is still there.* `Internal` covers both. `WouldBlock` can mean "empty" or "still queued".
  Trying again is allowed and may bring the same message, a later one, or none: another receiver may have
  taken it. The runtime's `ipc_recv_v2_timeout_quiet` and `ipc_recv_with_deadline` turn `WouldBlock` and
  `TimedOut` into `Ok(None)`, so one `Ok(None)` does not prove that the endpoint is empty. A loop that polls again is right as it is.
- *A finite `IpcRecvTimeout` that fails this way does not wait.* It has answered, and its time budget is gone.
- *Order against a fork.* A child gets the output bytes from before the receive or all of them, metadata and payload
  together. An unsynchronized thread that reads them meanwhile has no such promise. The capability in the
  metadata is inherited by the ordinary rule ("Fork contract"), which is a step of its own: a child without
  the output may still have been given the capability.
- *A bad argument consumes the message*, as it always did: metadata that is not writable (`PageFault`, nothing
  written, no capability), a payload buffer shorter than the message (`InvalidArgs`; the recv-v2 metadata is written and
  gives the length, and names no capability, because none is kept), or payload memory that is not writable (`PageFault`;
  the metadata is written, a capability it names is the caller's, and no payload byte is).

Notes:

- metadata consumers must read opcode/flags/payload length/cap info from out-meta, not from return registers.
- metadata bytes are ABI data; test-only hosted-dev memory notes are not part of this ABI.

Blocked recv-v2 completion:

- Portable `BlockedRecvState` is stored in task state when recv-v2 blocks.
- Whoever sends, calls or replies writes payload and `IpcRecvMetaV2` into the sleeping receiver's saved buffers, both in one
  step, and completes the call.
- Message is consumed exactly once (no enqueue duplication after waiter completion).
- No syscall re-exec model and no userspace recv retry workaround.

What a receiver that sleeps can count on (VM-COPYOUT3; `doc/IPC.md` §8.6.1):

- *Copy-on-write.* A sibling thread may fork while the receiver sleeps. The pages of its output are still writable memory: the kernel
  makes the private copies, and the one call returns with everything. A child of such a fork has all of the output or none.
- *A receiver whose pages cannot be prepared now* (no frame, object or slot; an invalidation without an answer; 16 lost
  rounds), or whose table has no slot for the message's capability, is not delivered to. The message goes on the queue and the call returns
  `WouldBlock`. Receiving again brings it, by the rules above. The sender's call has succeeded: the message was accepted.
- *`IpcRecv` without metadata* saves nothing to deliver into, by design. It is always answered this way: `WouldBlock`, and the message is
  in the queue. So `WouldBlock` from a blocking receive means "receive again", with or without a message there.
- *Told to receive again* (VM-COPYOUT3A), it was told so for this call and no other, once. The message is the endpoint's, not the
  receiver's: another receiver may take it first, and the next receive then sleeps or answers `WouldBlock` as on any empty endpoint.
- *No room in the receiver's run queue.* A sender that delivers itself gets `WouldBlock` and has used nothing. For a message that was
  accepted into the queue, the receive goes on, with its deadline, and ends with `WouldBlock` once there is room. No further
  send is needed. A deadline that passes first ends it with `TimedOut`, and the message is in the queue.
- *A bad output is the sender's error*, as it always was: memory that is not mapped or may not be written (`PageFault`), a payload
  buffer shorter than the message (`InvalidArgs`). Nothing is written, nothing is queued, and the receiver sleeps on for the next one.
- *A deadline and a delivery*: one of them ends the call. A receiver that was told `TimedOut` gets nothing afterwards, and a
  message that came too late is on the queue.
- *`IpcReply` to a caller that sleeps without metadata, or whose pages cannot be prepared*: the reply is accepted, uses the
  one-shot capability, and waits in the queue of the caller's reply endpoint. The caller is told to receive again.
  An accepted reply has answered the call: neither the reply deadline nor the server's end reports it as failed afterwards.

One live receiver per endpoint (IPC-DISPLACE1, `doc/IPC.md` §8.7):

- An endpoint has at most one blocked receiver. A blocking `IpcRecv` / `IpcRecvTimeout` by a
  different task (different `{tid, asid}`) while another receiver is blocked on the same
  endpoint returns `QueueFull` (`6`). The caller is not blocked and keeps no deadline. The
  receiver already waiting is unaffected and still gets the next message or the endpoint's
  destruction.
- `QueueFull` (not `WouldBlock`, which `yarm-user-rt` maps to `Ok(None)`) is the answer on
  both the split and the broad route. No syscall number, error value or layout changed.

Received-cap materialization:

- Reply/transfer capabilities are materialized into receiver-local cap IDs before writing meta.
- Raw Reply object handles are not exposed directly to userspace.
- One-shot Reply objects must be materialized once per delivered message.
- Manually embedding raw cap-like values in message transfer fields is invalid; materialization requires legitimate kernel transfer-handle flow from call/send.
- The same delivered message cannot be received again to materialize a second capability.
- Reply caps are one-shot when consumed through `IpcReply`.

## recv-v2/reply-cap regression coverage

- `recv_v2_blocked_waiter_direct_delivery_consumes_exactly_once`
  - blocks regressions to syscall replay/duplicate queueing after blocked delivery completion.
- `ipc_reply_wakes_blocked_recv_v2_waiter_without_duplicate_enqueue`
  - blocks regressions where `IpcReply` fails to complete blocked waiters or leaves duplicate replies queued.
- `recv_v2_reports_metadata_only_via_out_meta_and_preserves_plain_reply_payload`
  - blocks regressions that leak recv metadata into return lanes or mutate plain-reply payload bytes.
- `recv_v2_materializes_reply_cap_once_per_message`
  - blocks regressions that allow invalid transfer-handle use, duplicate materialization, or second-receive rematerialization.

## Hosted-dev test harness note (non-ABI)

- Sparse hosted-dev user-memory backing guarantees readback only for bytes actually written.
- recv-v2 tests should read back actual payload length, not full receive-buffer capacity.
- user copy-path tests must use mapped user virtual addresses; host stack pointers are invalid for syscall/blocked-recv user pointers.

Portability boundary:

- Generic kernel recv completion logic is ISA-neutral (no x0/rax/a0/ELR/SVC assumptions).
- Architecture code maps abstract syscall success/error to ISA return registers and resume semantics only.

## Error codes

- `1`: `InvalidNumber`
- `2`: `InvalidArgs`
- `3`: `InvalidCapability`
- `4`: `MissingRight`
- `5`: `WrongObject`
- `6`: `QueueFull`
- `7`: `WouldBlock`
- `8`: `PageFault`
- `9`: `TimedOut`
- `10`: `ServerDied`
- `11`: `Unavailable` (ABI v12: the requested clock has no trustworthy value; since ABI v13 also
  a timed `FutexWait` with no monotonic clock, refused with nothing parked)
- `255`: `Internal`

## Per-ISA shape source of truth

- Trap/syscall argument lane count and IPC inline register-lane width are sourced from `crate::arch::syscall_abi` (`TRAPFRAME_ARG_REGS`, `IPC_REGISTER_WORDS`).
- `src/kernel/syscall.rs` and `src/kernel/trapframe.rs` include compile-time assertions to keep ABI lane mapping synchronized with the selected ISA profile.

## Design note: inline IPC register payload expansion

- `IPC_REGISTER_WORDS` remains **2** for the current ABI generation.
- Raising inline register payload width to **8 words** (64 bytes on 64-bit targets) is **not** blocked by `Message::MAX_PAYLOAD`; that limit is currently **128** bytes.
- The real blocker is syscall/register ABI plumbing:
  - current syscall ABI provides **6** argument lanes and they are already allocated (`cap`, `ptr`, `len`, two inline lanes, transfer-cap lane);
  - `inline_payload_from_frame` currently extracts exactly **2** inline lanes from the trap frame.
- Moving to 8 inline words therefore requires either:
  - a syscall ABI v2 with expanded argument/register mapping, or
  - an alternate payload path that preserves existing syscall argument ABI compatibility.

- IPC receive metadata now distinguishes `reply_cap` (for `ipc_reply`) from `transferred_cap` (application-transferred object capability).
- **IPC_RECV_V2 metadata is returned only via the out-meta pointer** (`IpcRecvMetaV2` memory write).
- `x0` is only syscall success/error for recv; metadata is not returned via `x0/x1/x2/x5`.
- Recv metadata flags in `IpcRecvMetaV2.recv_meta_flags`:
  - `RECV_META_REPLY_CAP = 1<<0`
  - `RECV_META_TRANSFERRED_CAP = 1<<1`
- Cap-kind decode must use `recv_meta_flags`; no opcode/payload heuristic inference is valid.
- Reply payloads are never opcode-prefix stripped.
- Legacy 2-byte opcode-prefix stripping applies only to inline request-framed messages (`OPCODE_INLINE` request path), exactly once.
- Current limitation: `ipc_call` carries a kernel reply capability; simultaneous application cap transfer in the same call message is not yet supported by syscall ABI v2.

---

## Syscall `27`: removed (formerly `InitramfsReadChunk`)

Stage 197A removed the NR 27 `InitramfsReadChunk` byte-copy bridge along with its kernel handler,
split-dispatch retirement wiring, userspace wrappers, and every fallback that used it. Late-service
ELF loading is now exclusively the MemoryObject **zero-copy grant** path (`CreateInitramfsFileSliceMo`
NR 28 + `SpawnFromMemoryObject` NR 29); a required zero-copy load failure is fatal
(`PM_ELF_ZC_REQUIRED_FAIL` + `BOOT_FATAL_ZC_ELF_LOAD_FAILED`) and never falls back to a byte copy.

`Syscall::decode(27)` returns `InvalidNumber`; a raw `nr=27` trap is encoded into the frame as a
normal unknown-syscall error (non-fatal), and the number is unused and reusable by a future ABI.

---

## Stage 81A: Syscall error parity across AArch64 / x86_64 / RISC-V

Prior to Stage 81A, any `SyscallError` from `dispatch_syscall` propagated via `?` out of
`handle_trap` as `TrapHandleError::Syscall(...)`. All three arch entry points treat
`Err(TrapHandleError)` as a fatal kernel halt (AArch64: WFE spin; x86_64: `halt_forever()`; RISC-V:
`?` bubble to bare-metal context). A normal user error such as `InvalidArgs` or `MissingRight` would
lock up the CPU rather than being returned to userspace.

**Fix (Stage 81A):** `handle_trap`'s `Trap::Syscall` arm now calls
`trapframe.set_err(e.code())` on error and returns `Ok(())`. The error is encoded into the trap
frame's `error` field and written back to the user return registers by the arch return path.

`SyscallError::from_code(code: usize) -> SyscallError` was added as a const reverse-mapping helper
(mirrors the `#[repr(usize)]` discriminants; unknown codes map to `Internal`).

Kernel-internal wrappers that call `handle_trap` synthetically and need to observe policy-denial
results (e.g. `control_plane_set_process_cnode_slots_via_syscall`) read `frame.error_code()` after
dispatch and re-raise `Err(TrapHandleError::Syscall(SyscallError::from_code(code)))`.

**Invariants preserved:** syscall numbers, `SYSCALL_COUNT`, `SpawnV5` ABI, Phase2B/Phase3B
semantics all unchanged.

---

## Stage 81B: Spawn image path table extended to optional-FS image IDs

`spawn_image_path_for_image_id()` extended with entries for:

| image_id | CPIO path |
|----------|-----------|
| `10` | `sbin/fat_srv` |
| `11` | `sbin/ramfs_srv` |
| `12` | `sbin/ext4_srv` |

IDs ≥ 13 remain `None` (returns `InvalidArgs` from Phase 2B / Phase 3A spawn paths).

`INIT_SPAWN_OPTIONAL_FS_SERVERS` remains `false` in all core profiles — no live spawning added.
CPIO staging of optional-FS binaries is unchanged from Stage 80.

---

## Mechanism-layer contract freeze

> **Canonical home for the ABI / contract freeze.** This section absorbs the former
> `doc/ABI_CONTRACT_FREEZE.md`, which was deleted in `3c86f362` **without** updating
> `scripts/check-contract-doc-enforcement.sh` — leaving that gate grepping a file that no
> longer existed, so it could not pass. The gate now reads this file. Every source path
> below was re-verified against the tree; the stale paths the old document carried are
> corrected here rather than restored.

These in-kernel mechanism contracts are intentionally stable for the next implementation
phase. Changing one requires updating this section, the corresponding module docs, and the
test that asserts it.

### Frozen contracts

| # | Contract | Source of truth (verified) | Guarantee |
|---|----------|----------------------------|-----------|
| 1 | **Trap routing surface** | `TrapEvent` (`src/arch/trap.rs:44`), `TrapAction` (`src/arch/trap.rs:35`), `route_trap(&TrapEvent) -> TrapAction` (`src/arch/trap.rs:87`) | one canonical entry event, explicit `fault` / `irq` payload, deterministic routing. Guarded by `trap_router_maps_syscall`. |
| 2 | **Trap frame ABI encoding** | `#[repr(C)] pub struct TrapFrame` (`src/kernel/trapframe.rs:12`) | success iff `error == 0`; errors clear the return registers. |
| 3 | **Timer preemption semantics** | `tick_and_check(&mut self) -> (Tick, bool)` (`src/kernel/scheduler_timer.rs:38`) | at most one preempt decision per quantum-boundary tick. |
| 4 | **Restart / fault contracts at the bootstrap boundary** | `restart_task` (`src/kernel/boot/restart_state.rs:270`), `exit_task` (`src/kernel/boot/restart_state.rs:84`), `handle_trap_event` (`src/kernel/boot/fault_state.rs:1127`) | restart backoff / budget / token checks are enforced **before** the task is made runnable. |
| 5 | **Typed wire codecs** | `proc_v2_golden_vector_is_stable`, `vfs_v1_golden_vector_is_stable` (`crates/yarm-ipc-abi/src/{process_abi,vfs_abi}.rs`); versions pinned in `doc/VFS.md` §6 | golden vectors are source-level constants; no binary fixtures in-tree. |

### Retired freeze — Linux-compat syscall dispatch table

The old document froze "`LinuxCompatSyscall::DISPATCH_TABLE` in `src/linux_compat/mod.rs`,
guarded by `linux_dispatch_table_is_frozen_contract`". **That symbol, that module and that
test no longer exist anywhere in the tree** — the `linux_compat` module was removed and only
`crates/yarm-compat-servers/src/posix_compat` remains. The `linux-compat` Cargo feature
still exists (`linux-compat = ["posix-compat"]`) but gates no dispatch table.

This freeze is therefore **retired, not restated**. Re-adding a grep for that symbol would
assert a source of truth that is not in the tree. Current libc / Linux / musl surface:
`doc/LIBC_AND_LINUX_COMPAT.md`.

### CI gate semantics

- Mechanism / core profile must pass: `cargo test -- --test-threads=1`
  (see `doc/KERNEL_TEST_RULES.md` Rule H1).
- POSIX personality profile must pass: `cargo test --features posix-compat`.
- CI workflow source: `.github/workflows/compat-gates.yml`.
- Gate script: `scripts/check-contract-doc-enforcement.sh`.
- Typed-codec golden vectors and truncation-rejection tests are required gates for any
  wire-compatibility change.
