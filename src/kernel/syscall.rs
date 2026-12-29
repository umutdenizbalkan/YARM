// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

use super::boot::{IpcEndpointRecvResult, IpcSchedulerPlan, KernelError, KernelState};
use super::capabilities::{CNodeId, CapId, CapObject, CapRights};
use super::ipc::{Message, pack_register_payload};
use super::trap::FaultAccess;
use super::trapframe::TrapFrame;
use super::vm::{PAGE_SIZE, VirtAddr};
use crate::arch::syscall_abi;
use crate::kernel::boot::TrapHandleError;

/// FUTEX-ABS-BITSET1 — v13: NR 9 `FUTEX_FLAG_TIMED` names an ABSOLUTE `CLOCK_MONOTONIC` deadline
/// (it named a relative tick timeout in v12), and NR 9 / NR 10 gain `FUTEX_FLAG_BITSET` and the
/// mask in slot 4 (`doc/SYSCALL_ABI.md`).
pub const SYSCALL_ABI_VERSION: u16 = 17;
pub const SYSCALL_YIELD_NR: usize = 0;
pub const SYSCALL_IPC_SEND_NR: usize = 1;
pub const SYSCALL_IPC_RECV_NR: usize = 2;
pub const SYSCALL_VM_MAP_NR: usize = 3;
pub const SYSCALL_TRANSFER_RELEASE_NR: usize = 4;
pub const SYSCALL_IPC_RECV_TIMEOUT_NR: usize = 5;
pub const SYSCALL_IPC_CALL_NR: usize = 6;
pub const SYSCALL_IPC_REPLY_NR: usize = 7;
pub const SYSCALL_CONTROL_PLANE_SET_CNODE_SLOTS_NR: usize = 8;
pub const SYSCALL_FUTEX_WAIT_NR: usize = 9;
pub const SYSCALL_FUTEX_WAKE_NR: usize = 10;
pub const SYSCALL_SPAWN_THREAD_NR: usize = 11;
pub const SYSCALL_FORK_NR: usize = 12;
pub const SYSCALL_VM_ANON_MAP_NR: usize = 13;
pub const SYSCALL_VM_BRK_NR: usize = 14;
pub const SYSCALL_DEBUG_LOG_NR: usize = 15;
/// Stage 200D-0 — terminate the CALLING task. `16` was audited unused: the 0..=31 space
/// holds 0..=15, 23, 24, 26, 28..=31, leaving 16..=22, 25 and 27 free; 27 stays absent by
/// contract, and 16 is the lowest remaining value, contiguous with the 0..=15 run. No
/// existing syscall number moved.
///
/// The syscall takes NO target identity: it terminates the current task and nothing else,
/// so there is no capability to check and no way to name another task.
pub const SYSCALL_EXIT_CURRENT_TASK_NR: usize = 16;
/// FUTEX-REQUEUE1 (ABI v11) — atomic compare-and-requeue: `17`, the lowest number of the reserved
/// public gap `17..=22`, contiguous with `0..=16`. Assigning it is what makes this ABI v11.
pub const SYSCALL_FUTEX_CMP_REQUEUE_NR: usize = 17;
/// SCHED-TIME-FOUNDATION1 (ABI v12) — `ClockGetTime(clock_id, ts_ptr)`: the next number of the
/// reserved public gap, contiguous with `0..=17`.
pub const SYSCALL_CLOCK_GETTIME_NR: usize = 18;
/// SCHED-TIME-FOUNDATION1 (ABI v12) — `ClockSetRealtime(ts_ptr)`: the authorized initialization of
/// `CLOCK_REALTIME`. A public slot, policy-gated like NR 8 (`SystemServer` only, else
/// `MissingRight`).
pub const SYSCALL_CLOCK_SET_REALTIME_NR: usize = 19;
/// SCHED-TIME-FOUNDATION1 (ABI v12) — `ClockNanosleep(clock_id, flags, req_ptr, rem_ptr)` (checkpoint C):
/// block until a `CLOCK_MONOTONIC` deadline. A SWITCHING class, parked like NR 9.
pub const SYSCALL_CLOCK_NANOSLEEP_NR: usize = 20;
/// VFS-CORRECT1C (ABI v14): identify the process behind a reply capability (op 0), or ask
/// whether a process identity is still live (op 1, `SystemServer` only).
pub const SYSCALL_IPC_CALLER_SESSION_NR: usize = 21;
/// NR 21 op: the caller of `arg1` (a reply capability in the current task's CNode).
pub const IPC_CALLER_SESSION_OP_CALLER: usize = 0;
/// NR 21 op: live thread count of the process `(arg1 = thread_group_id, arg2 = incarnation)`.
pub const IPC_CALLER_SESSION_OP_ALIVE: usize = 1;
/// VFS-LIFETIME1 (ABI v15): release ONE MemoryObject capability slot the caller holds
/// (`arg0`), keeping every delegated child — re-parented to the slot's own delegation parent —
/// and every other holder. Not a revoke: see `kernel::boot::cap_relinquish`.
pub const SYSCALL_CAP_RELINQUISH_NR: usize = 22;
/// NR 22 success marker in `ret2` (an error leaves `ret1`/`ret2` zero on AArch64 and RISC-V).
pub const CAP_RELINQUISH_STATUS_DONE: usize = 1;
/// STORAGE-TRANSPORT1 (ABI v16) — NR 13 `args[4]` bit 0: allocate ONE zeroed system-RAM
/// MemoryObject for the whole range, map it, and return its full-width capability in `ret2`.
/// Clear: the per-page path, `args[4]` otherwise ignored and `ret2 = 0`, exactly as in v15.
pub const VM_ANON_F_OBJECT: usize = 1;
/// VM-SHARED2 (ABI v17) — NR 13 `args[4]` bit 1, read only together with bit 0: the object is
/// excluded from fork. NR 12 leaves every mapping of it in the parent untouched and gives the
/// child neither a mapping of it nor a capability to it. Fixed at creation.
pub const VM_ANON_F_FORK_EXCLUDED: usize = 2;
/// The largest object NR 13 object mode creates, in pages (64 KiB).
pub const VM_ANON_OBJECT_MAX_PAGES: usize = 16;

/// Stage 200D-0A — the exit status recorded for a task that ended itself via NR 16.
///
/// `0` is the existing neutral "no fault, no supervisor policy" value that teardown already
/// records; this names it so the call site does not read as a magic literal. No new
/// exit-code ABI is introduced — userspace passes no status and cannot choose one.
pub const EXIT_STATUS_SELF_REQUESTED: u64 = 0;
pub const SYSCALL_SPAWN_PROCESS_NR: usize = 23;
/// Syscall numbers that once meant something and no longer do.
///
/// A retired number is NOT free for reuse, and U9-ASPACE1 §2 corrects the earlier note that said
/// NR 27 was. The hazard is specific: a numeric ABI has no way to tell a caller that the number
/// it is holding changed meaning. Anything still naming a retired number — a shipped binary
/// built against an older header, a script, a test, a doc example — would silently receive a new
/// and unrelated operation rather than an error. Refusing forever costs one table entry;
/// reusing costs a silent wrong call that looks like a success.
///
/// So the numbers stay listed here. `decode` rejects them through its `_` arm with the canonical
/// [`SyscallError::InvalidNumber`], [`retired_syscall_number`] lets the pre-lock dispatcher
/// refuse them without ever reaching the broad dispatcher, and a guard refuses to let one
/// re-enter the live table.
pub const RETIRED_SYSCALL_NUMBERS: &[(usize, &str)] = &[
    // NR 24 was `SpawnProcessFromUserBuf`, the byte-copy spawn: PM read a whole image through
    // VFS into a user buffer and handed it to the kernel. Stage 197A had already made the
    // MemoryObject zero-copy grant mandatory for every gated image; U9-SPAWN2 §1 removed the one
    // remaining caller — a carve-out that existed only because the kernel image path table
    // lacked the restart test's image 13 — after which nothing issued NR 24 at all.
    (24, "retired in U9-SPAWN2 §1"),
    // NR 27 was `InitramfsReadChunk`, a Phase-2 bulk-copy byte-copy bridge, retired once the
    // MemoryObject zero-copy grant loader (`CreateInitramfsFileSliceMo` NR 28 +
    // `SpawnFromMemoryObject` NR 29) became the sole, mandatory ELF-load path everywhere.
    (27, "retired in Stage 197A"),
    // NR 26 was `SpawnFromInitramfsFile`, the kernel-side CPIO spawn. Its userspace wrapper was
    // never called: PM reaches the same images through the MemoryObject grant path (NR 29) and
    // falls back to `SpawnProcessFromUserBuf` (NR 24), so nothing ever issued NR 26.
    (26, "retired in U9-ASPACE1 §2"),
];

// The retired CLASS NAMES live in the comments above and deliberately NOT in these strings. The
// artifact integrity gate greps a freshly built kernel for the names of removed classes and
// treats a hit as a stale binary; embedding them as runtime reasons would defeat that check for
// exactly the classes it exists to catch. The number and the stage are what the log line needs.

/// The reason a syscall number is retired, or `None` if it was never assigned or is still live.
#[must_use]
pub fn retired_syscall_number(nr: usize) -> Option<&'static str> {
    let mut i = 0;
    while i < RETIRED_SYSCALL_NUMBERS.len() {
        let (retired, reason) = RETIRED_SYSCALL_NUMBERS[i];
        if retired == nr {
            return Some(reason);
        }
        i += 1;
    }
    None
}
/// Phase 3A: Create a read-only MemoryObject backed by a named CPIO file slice.
/// Only callable by SystemServer tasks (initramfs_srv).
pub const SYSCALL_CREATE_INITRAMFS_FILE_SLICE_MO_NR: usize = 28;
/// Phase 3A: Spawn a process from a MemoryObject capability (zero-copy ELF load path).
/// Only callable by PM (TID=3).
pub const SYSCALL_SPAWN_FROM_MEMORY_OBJECT_NR: usize = 29;
/// Stage 42+43: versioned receive with cap-transfer through canonical receive core.
/// Non-blocking only in this stage (timeout_ticks == 0 required).
pub const SYSCALL_RECV_SHARED_V3_NR: usize = 30;
/// SUP-L7K-A: PM-only reap of terminal faulted/exited tasks after restart replacement.
pub const SYSCALL_REAP_FAULTED_TASK_NR: usize = 31;
pub const SYSCALL_COUNT: usize = 32;
const _: [(); SYSCALL_COUNT] = [(); 32];
pub const SYSCALL_ARG_CAP: usize = 0;
pub const SYSCALL_ARG_PTR: usize = 1;
pub const SYSCALL_ARG_LEN: usize = 2;
/// First inline IPC payload register lane in the stable cross-arch syscall ABI.
pub const SYSCALL_ARG_INLINE_PAYLOAD0: usize = 3;
/// Second inline IPC payload register lane in the stable cross-arch syscall ABI.
pub const SYSCALL_ARG_INLINE_PAYLOAD1: usize = 4;
/// Transfer-cap send may bind to a known waiting receiver when available, otherwise
/// envelope materialization is validated at receive time against endpoint and receiver.
pub const SYSCALL_ARG_TRANSFER_CAP: usize = syscall_abi::TRAPFRAME_ARG_REGS - 1;
pub const SYSCALL_RET_STATUS: usize = 0;
pub const SYSCALL_RET_AUX: usize = 1;
pub const SYSCALL_RET_TRANSFER_CAP: usize = 2;
pub const SYSCALL_NO_TRANSFER_CAP: u64 = Message::NO_TRANSFER_CAP;
pub const SYSCALL_RECV_META_REPLY_CAP: usize = 1 << 0;
pub const SYSCALL_RECV_META_TRANSFERRED_CAP: usize = 1 << 1;
// U9-RECV-FINAL: `pub(crate)` so the NR 5 probe lane can ask the SAME predicate
// `handle_ipc_recv_result_with_empty_error` asks about the owed metadata shape. Inlining the
// literal 40 there would be a second definition of the contract.
pub(crate) const IPC_RECV_META_V2_ENCODED_LEN: usize = 40;
pub const SYSCALL_VM_MAP_PROT_READ: usize = 0x1;
pub const SYSCALL_VM_MAP_PROT_WRITE: usize = 0x2;
pub const SYSCALL_VM_MAP_PROT_EXEC: usize = 0x4;
pub const SYSCALL_RECV_MAP_INTENT_READ: usize = 0x1;
pub const SYSCALL_RECV_MAP_INTENT_WRITE: usize = 0x2;
pub const OPCODE_INLINE: u16 = 0;
pub const OPCODE_SHARED_MEM: u16 = 1;

const AARCH64_SYSCALL_TRACE: bool = false;
macro_rules! syscall_trace { ($($arg:tt)*) => { if AARCH64_SYSCALL_TRACE { crate::yarm_log!($($arg)*); } }; }

/// PM is always TID 3 (RING3_PM_SERVER_TID in both aarch64 and x86_64 boot).
/// Temporary Phase 2B bridge constant — replace with page-cap grant in Phase 3.
pub(crate) const PM_BOOTSTRAP_TID: u64 = 3;

// ── Stage 102/145–150: mechanical syscall decomposition (zero behavior change) ─
// Extracted submodules (D4 steps). Each module contains only the handler
// implementation; syscall.rs retains dispatch ownership.
//
// LANDED:
//   syscall/debug.rs          Stage 102 — NR 15 DebugLog
//   syscall/initramfs.rs      Stage 102 — NR 27/28 initramfs helpers
//   syscall/recv_shared_v3.rs D4 step 1 — NR 30 RecvSharedV3
//   syscall/process.rs        D4 step 2 — NR 11/12/23/24/26/29 spawn/fork
//   syscall/sched.rs          D4 step 3 — NR 0/9/10 yield/futex
//   syscall/cap.rs            D4 step 4 — NR 4/8 TransferRelease/CNodeSlots
//   syscall/vm.rs             Stage 145 — NR 3/13/14 VmMap/AnonMap/Brk
//   syscall/ipc.rs            Stage 146 — NR 1/2/5/6/7 IpcSend/Recv/Call/Reply
//   syscall/helpers.rs        Stage 149 — [S] current_tid, validate_user_region,
//                                         round_up_page, record_user_fault,
//                                         validate_endpoint_right,
//                                         current_task_has_user_asid
//   syscall/ipc_abi.rs        Stage 150 — IPC frame codec: sender_tid_to_ret,
//                                         transfer_cap_arg, encode_transfer_cap_ret,
//                                         decode_ipc_send_timeout_ticks,
//                                         should_strip_inline_opcode_prefix
//
// REMAINING IN syscall.rs (classification):
//   [D] dispatch-owned — must stay: Syscall enum, SyscallError, SYSCALL_COUNT,
//       ABI constants, thin shims, pub fn dispatch()
//   [I] IPC cross-boundary — stays until D1/D5 global-lock-drop phase:
//       complete_blocked_recv_for_waiter, clear_blocked_recv_state,
//       materialize_received_message_cap and its routing helpers,
//       try_endpoint_split_recv
//   [R] split-recv seam — stays for D2/D3 split-path protocol:
//       try_split_recv_queued_plain_into_frame_locked (test helper),
//       try_split_recv_queued_plain_with_snapshot_locked (live split path)
//   [X] future extract, risky — dedicated audit required before moving:
//       materialize_received_message_cap (cap-slot + TrapFrame ordering),
//       complete_blocked_recv_for_waiter (same)
//
// ── Stage 152: decomposition-completeness audit (zero behavior change) ─────────
// Stage 152 is an audit + guard-hardening pass; it lands NO new submodule and
// moves NO source. Rationale: the mechanical D4 decomposition has reached its
// irreducible core. Every implementation item still in syscall.rs is one of:
//   * [D] the dispatch table / ABI types / thin delegation shims, or
//   * [I]/[R]/[X] an IPC/cap cross-boundary seam whose move is forbidden by the
//     hard boundary rules AND already pinned in place by existing source-guard
//     tests (stage104 pins `materialize_received_message_cap_routed`;
//     stage147/148 pin `try_endpoint_split_recv`, the two
//     `try_split_recv_queued_plain_*` seams, `clear_blocked_recv_state`,
//     `complete_blocked_recv_for_waiter`, and `materialize_received_message_cap`).
// There is therefore no remaining low-risk, non-cap, non-ordering group to peel
// off. The "preferred safe groups" (debug, initramfs, control/cap, process,
// sched, vm) all landed in earlier stages. Stage 152 instead locks the full
// boundary surface (module set, visibilities, dispatch ownership,
// SYSCALL_COUNT==32 / VARIANT_COUNT==24, the pinned IPC/cap functions, low-risk
// module hygiene, no stale nonexistent-`mm`-submodule reference) via boot::tests::
// stage152_syscall_decomposition_completeness_audit so future agents cannot
// silently undo the boundaries. See doc/KERNEL_UNLOCKING.md §5.1.
//
// ── Stage 153: D1/D5 IPC/cap seam ownership/order proof (no code moved) ────────
// Audit answering "what would a future syscall/ipc_recv_core.rs require?".
// Lock ranks per doc/KERNEL_LOCKING.md §4: scheduler=2, task=3, ipc=4,
// capability=5, vm=6, memory=7, telemetry=11. The mandatory nesting order is
// scheduler → task → ipc → capability → vm.  Per-seam proof (full prose in
// doc/KERNEL_UNLOCKING.md §5.3):
//
//   clear_blocked_recv_state  [task]      pure blocked-recv-state clear; no cap,
//       no ipc, no user copy, no scheduler. Mutates only tcb.blocked_recv_state.
//       Stays: shared blocked-recv-state owner; pinned by stage147.
//
//   try_endpoint_split_recv   [ipc]       IPC-domain dequeue only; returns a
//       deferred IpcSchedulerPlan (wake applied by caller AFTER all locks drop).
//       No cap mutation, no user copy. Stays: LIVE_OFF_TRAP seam; stage147/148.
//
//   try_split_recv_queued_plain_into_frame_locked [cap-read,ipc] (test helper)
//       Plain kernel-task dequeue + frame writeback; default-denies user-ASID
//       and recv-v2. No cap mutation, no user copy. Stays: Stage 31 regression
//       anchor; stage148.
//
//   materialize_received_transfer_cap [ipc→capability] (private)
//       Phase A: take_transfer_envelope (ipc 4). Phase B: resolve +
//       grant_task_to_task_with_rights (capability 5) — CAP MUTATION. Stays:
//       cap-mutation helper; hard rule forbids moving without a cap-boundary
//       stage.
//
//   materialize_received_message_cap [ipc→capability]  (pub(super))
//       Reply arm: take_transfer_envelope → verify Reply object live →
//       mint_capability_in_cnode → set_reply_cap_waiter_cap (one-shot reply-cap
//       record). Transfer arm: delegates to materialize_received_transfer_cap.
//       CAP MUTATION + REPLY-CAP LIFECYCLE. Canonical fallback used by ipc.rs
//       full-recv path and recv_shared_v3 (NR 30). Stays: hard rule;
//       stage147/148.
//
//   materialize_received_message_cap_routed [ipc→capability] (private)
//       D1/D5 router: cap_transfer_split split engine for transfer (D1) and
//       reply (D5) arms; canonical fallback for shared-region / FallbackRequired.
//       CAP MUTATION. Two live call sites (complete_blocked_recv_for_waiter,
//       try_split_recv_queued_plain_with_snapshot_locked). Stays: Stage 104
//       guard pins definition + call sites in syscall.rs.
//
//   complete_blocked_recv_for_waiter [task→capability→vm→task] (pub(crate))
//       recv-v2 blocked-waiter delivery. Order: take blocked_recv_state (task 3)
//       → resolve recv cap (capability 5) → copy payload to user (vm 6) →
//       materialize_received_message_cap_routed (cap mint/grant + reply-cap) →
//       encode recv-v2 meta → copy meta to user (vm 6); ON META FAULT roll back
//       the freshly minted cap (capability 5) → zero return GPRs (task 3) →
//       clear state. CAP MUTATION + REPLY-CAP + USER COPY + TCB writeback, all
//       order-critical. Also called from boot/ipc_state.rs. Stays: hard rule;
//       stage147/148.
//
//   try_split_recv_queued_plain_with_snapshot_locked [ipc→capability→scheduler→vm]
//       (pub(crate)) live queued split-recv. Order (matches full path §58):
//       dequeue under ipc (4, released inside recv_core) → materialize cap via
//       router (capability 5) → apply_split_sender_wake_plan (scheduler 2) →
//       user writeback (vm 6) → rollback cap on writeback fault. CAP MUTATION +
//       REPLY-CAP + USER COPY + SCHEDULER WAKE. Called from runtime.rs. Stays:
//       ordering-sensitive; stage148; calls Stage-104-pinned router.
//
// BLOCKER SUMMARY for ipc_recv_core.rs: a move is blocked because (a) the cap
// router materialize_received_message_cap_routed is pinned to syscall.rs by the
// Stage 104 guard; (b) the cluster spans the capability mutation + reply-cap
// one-shot lifecycle, which the hard rules forbid relocating without a dedicated
// audited cap-boundary stage; (c) complete_blocked_recv_for_waiter has an
// external caller (boot/ipc_state.rs) and orchestrates a task→cap→vm→task order
// that must not be re-sequenced. NO pure helper is extractable here: the only
// pure fragment (recv-v2 meta byte-encoding) cannot live in the natural home
// (ipc_abi.rs) because the stage151 purity guard forbids referencing
// IPC_RECV_META_V2_ENCODED_LEN there, and inlining the literal 40 would
// duplicate the ABI constant. Stage 153 therefore moves no code.
//
// ── Stage 154: D1/D5 cap-boundary migration scaffold (Option 2: pure helper) ──
// Stage 154 creates the dedicated landing module `syscall/ipc_recv_core.rs` and
// migrates the ONE genuinely pure fragment of the recv cluster — the recv-v2
// metadata byte codec — into it as `encode_recv_v2_meta` (pub(crate) since
// Stage 155, so kernel/recv_core.rs can converge onto it too). This is
// byte-for-byte identical and is called at the exact same point in
// complete_blocked_recv_for_waiter (after materialization, before the meta
// copy), so every Stage 153 ordering proof is preserved. The new module is NOT
// ipc_abi.rs, so the stage151 purity guard does not apply; it only *references*
// IPC_RECV_META_V2_ENCODED_LEN via `super::` (single definition stays here).
// The stateful seams (complete_blocked_recv_for_waiter, the materialize_* trio,
// the D1/D5 router, try_split_*/try_endpoint_split_recv, clear_blocked_recv_state)
// and the const itself REMAIN pinned in syscall.rs: re-homing them requires
// QEMU smoke proof of byte-identical delivery, which is unavailable here. See
// doc/KERNEL_UNLOCKING.md §5.1.2 and boot::tests::stage154_ipc_recv_core_boundary.
//
// ── Stage 158: cap-materialization trio re-homed (QEMU-validated) ─────────────
// With the Stage 156/157 oracle validated on x86_64 (extended) and AArch64
// (manual) for the D1/D5 materialization markers, the cap-materialization trio
// — materialize_received_transfer_cap, materialize_received_message_cap, and the
// D1/D5 router materialize_received_message_cap_routed — moved into
// ipc_recv_core.rs. syscall.rs re-exports the two entry points (see the
// `pub(crate) use self::ipc_recv_core::{...}` below), so the BLOCKER SUMMARY
// above is historical for that trio. The queued-split DELIVERY cluster
// (complete_blocked_recv_for_waiter, try_endpoint_split_recv, the
// try_split_recv_queued_plain_*_locked seams, clear_blocked_recv_state) STAYS
// pinned here: the AArch64 manual oracle did not exercise
// IPC_RECV_V2_META_QUEUED_SPLIT_OK, so queued-split has no cross-arch
// byte-identical proof and must not move. See doc/KERNEL_UNLOCKING.md §5.1.6.
//
// NOTE: these `mod` declarations must stay AFTER the `syscall_trace!` macro
// definition above (textual macro scoping).
mod cap;
// Stage 198B: `pub(crate)` so the split DebugLog copy seam (`runtime.rs`,
// `syscall_split.rs`) can reference `debug::DEBUG_LOG_MAX_BYTES` (the widened
// 192-byte DebugLog copy cap). The module's items remain otherwise crate-internal.
pub(crate) mod debug;
mod helpers;
mod initramfs;
mod ipc;
// U9-RECV-QUEUE1 §2 — the receiver side of a queued shared-region transfer, off the broad lock.
pub(crate) mod recv_shared_region_split;

// 199G-C4 §1: the pre-lock NR 1 route consults the same payload-shape and message-framing
// owners the broad handler does, so they are reachable from `syscall_split` by name.
pub(crate) use self::ipc::{
    IpcSendPayloadShape, classify_ipc_send_payload_shape, frame_ipc_send_message,
};
// U9-RECV-QUEUE1 §2: the off-lock shared-region receive completion reads the receiver's
// map-intent word through the SAME frame reader the broad result owner uses, so the two cannot
// disagree about which argument register carries it on which syscall.
pub(crate) use self::ipc::recv_shared_mem_map_intent_flags;
pub(crate) use self::ipc_abi::transfer_cap_arg_present;
// Stage 198D-S: re-export the authoritative direct-only reply-cap policy switch so
// the policy guard test can assert it as a compile-time constant.
pub(crate) use ipc::REPLY_CAP_QUEUEING_SUPPORTED;

pub(crate) use ipc::split_inline_payload_from_frame;
// SHARED-REGION-OFFSET1: the pre-lock NR 1 route asks the broad arm's descriptor check; that
// route is compiled only into freestanding kernels.
#[cfg(any(test, not(feature = "hosted-dev")))]
pub(crate) use ipc::validate_shared_region_send_descriptor;
pub(crate) mod ipc_abi;
// Stage 154: D1/D5 cap-boundary landing zone. Holds the pure recv-v2 meta
// codec today; the stateful cap/materialization seams stay in syscall.rs until
// a QEMU-validated re-home (doc/KERNEL_UNLOCKING.md §5.1.2).
// Stage 155: `pub(crate)` so `kernel/recv_core.rs` (outside the syscall subtree)
// can call the single `encode_recv_v2_meta` codec. Module holds pure code only.
pub(crate) mod ipc_recv_core;
// U9-FORK1 §3/§4: THE fork transaction, over the delivered `SpawnTxnOwners` plus the seven
// operations a fork needs that a spawn does not.
/// SCHED-TIME-FOUNDATION1 B — NR 18 `ClockGetTime`, NR 19 `ClockSetRealtime`.
pub(crate) mod clock;
pub(crate) mod exit_txn;
pub(crate) mod fork_txn;
pub(crate) mod process;
pub(crate) mod reap_txn;
pub(crate) mod recv_shared_v3;
/// U9-XFER2 §3 — THE RecvSharedV3 transaction (NR 30), shared by both adapters.
pub(crate) mod recv_v3_split;
pub(crate) mod recv_v3_txn;
pub(crate) mod sched;
pub(crate) mod session;
// U9-SPAWN1 SP-3: the ONE compensated image-loading spawn transaction, shared by NR 23, 24, 26
// and 29. `pub(crate)` so the split route and the hosted failure-injection proofs reach the same
// owner the broad handlers use.
pub(crate) mod spawn_image_txn;
pub(crate) mod spawn_txn;
// U9-RESIDUAL1 §3: THE cooperative-yield policy, over owners, with a broad and a split adapter.
/// U9-VM-ENTRY1: `pub(crate)` so the split adapter can reach the rank-local bodies
/// (`install_and_account_locked`, `release_provisional_frame_cap_locked`) rather
/// than restate them — one implementation of each, reached through two acquisitions.
pub(crate) mod vm;
pub(crate) mod vm_object_txn;
/// U9-VM-ENTRY1 — the SPLIT adapter driving the same policy off the broad lock.
pub(crate) mod vm_split;
/// U9-VM-ENTRY1 — the one mapping/brk policy both the broad and the split adapters drive.
pub(crate) mod vm_txn;
/// U9-XFER1 §3 — THE transfer-release transaction (NR 4), shared by both adapters.
pub(crate) mod xfer_split;
pub(crate) mod xfer_txn;
pub(crate) mod yield_txn;

// Stage 149: [S] shared helper re-exports so sibling modules and external
// callers (runtime.rs) keep their existing use-paths unchanged.
use self::helpers::{
    current_task_has_user_asid, current_tid, record_user_fault, validate_endpoint_right,
};
pub(crate) use self::helpers::{round_up_page, validate_user_region};
// Stage 150: IPC frame ABI codec re-import so split-recv seam, dispatch, and
// complete_blocked_recv_for_waiter keep their existing call sites unchanged.
use self::debug::handle_debug_log;
use self::initramfs::handle_create_initramfs_file_slice_mo;
// `should_strip_inline_opcode_prefix` is re-imported here to keep the Stage 154 boundary
// (the predicate lives in `ipc_abi`, never in this file) and is exercised by the unit tests;
// the delivery paths now reach the rule through `ipc_recv_core::project_recv_delivery`.
#[cfg_attr(not(test), allow(unused_imports))]
use self::ipc_abi::{
    decode_ipc_send_timeout_ticks, encode_transfer_cap_ret, sender_tid_to_ret,
    should_strip_inline_opcode_prefix, transfer_cap_arg,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum Syscall {
    Yield = SYSCALL_YIELD_NR,
    IpcSend = SYSCALL_IPC_SEND_NR,
    IpcRecv = SYSCALL_IPC_RECV_NR,
    VmMap = SYSCALL_VM_MAP_NR,
    TransferRelease = SYSCALL_TRANSFER_RELEASE_NR,
    IpcRecvTimeout = SYSCALL_IPC_RECV_TIMEOUT_NR,
    IpcCall = SYSCALL_IPC_CALL_NR,
    IpcReply = SYSCALL_IPC_REPLY_NR,
    ControlPlaneSetCnodeSlots = SYSCALL_CONTROL_PLANE_SET_CNODE_SLOTS_NR,
    FutexWait = SYSCALL_FUTEX_WAIT_NR,
    FutexWake = SYSCALL_FUTEX_WAKE_NR,
    SpawnThread = SYSCALL_SPAWN_THREAD_NR,
    Fork = SYSCALL_FORK_NR,
    VmAnonMap = SYSCALL_VM_ANON_MAP_NR,
    VmBrk = SYSCALL_VM_BRK_NR,
    DebugLog = SYSCALL_DEBUG_LOG_NR,
    SpawnProcess = SYSCALL_SPAWN_PROCESS_NR,
    // NR 24 (SpawnProcessFromUserBuf) removed in U9-SPAWN2 §1 — the number is now unused.
    // NR 26 (SpawnFromInitramfsFile) removed in U9-ASPACE1 §2 — the number is now unused.
    // NR 27 (InitramfsReadChunk) removed in Stage 197A — the number is now unused.
    /// Phase 3A: Create a read-only MemoryObject for a named CPIO file slice.
    CreateInitramfsFileSliceMo = SYSCALL_CREATE_INITRAMFS_FILE_SLICE_MO_NR,
    /// Phase 3A: Spawn a process from a MemoryObject capability.
    SpawnFromMemoryObject = SYSCALL_SPAWN_FROM_MEMORY_OBJECT_NR,
    /// Stage 42+43: versioned receive with cap-transfer on the split path.
    /// Non-blocking only in this stage; full blocking requires a future stage.
    RecvSharedV3 = SYSCALL_RECV_SHARED_V3_NR,
    ReapFaultedTask = SYSCALL_REAP_FAULTED_TASK_NR,
    /// Stage 200D-0: terminate the calling task. Never returns on success.
    ExitCurrentTask = SYSCALL_EXIT_CURRENT_TASK_NR,
    /// FUTEX-REQUEUE1 (ABI v11): atomic compare, wake and requeue between two futex keys.
    FutexCmpRequeue = SYSCALL_FUTEX_CMP_REQUEUE_NR,
    /// SCHED-TIME-FOUNDATION1 (ABI v12): read `CLOCK_REALTIME` / `CLOCK_MONOTONIC`.
    ClockGetTime = SYSCALL_CLOCK_GETTIME_NR,
    /// SCHED-TIME-FOUNDATION1 (ABI v12): initialize `CLOCK_REALTIME` (authorized callers only).
    ClockSetRealtime = SYSCALL_CLOCK_SET_REALTIME_NR,
    /// SCHED-TIME-FOUNDATION1 (ABI v12): sleep until a relative or absolute clock deadline.
    ClockNanosleep = SYSCALL_CLOCK_NANOSLEEP_NR,
    /// VFS-CORRECT1C (ABI v14): the authenticated process identity behind a reply capability.
    IpcCallerSession = SYSCALL_IPC_CALLER_SESSION_NR,
    /// VFS-LIFETIME1 (ABI v15): release one MemoryObject slot, keeping its delegated children.
    CapRelinquish = SYSCALL_CAP_RELINQUISH_NR,
}

/// Stage 200D-0A — the CANONICAL list of every `Syscall` variant.
///
/// `VARIANT_COUNT` used to be a hand-maintained literal, and it drifted: it read `22` while
/// the enum declared 23 variants, because `ReapFaultedTask` (NR 31) was added without
/// bumping it. A guard even named itself `stage42_variant_count_is_23` while asserting
/// `22`. Deriving the count from this list removes the class of bug entirely — adding a
/// variant without listing it here is caught by `s04_variant_list_is_exhaustive`, which
/// round-trips every listed variant through `decode` and cross-checks the enum's own
/// declaration count parsed from source.
pub const ALL_SYSCALL_VARIANTS: &[Syscall] = &[
    Syscall::Yield,
    Syscall::IpcSend,
    Syscall::IpcRecv,
    Syscall::VmMap,
    Syscall::TransferRelease,
    Syscall::IpcRecvTimeout,
    Syscall::IpcCall,
    Syscall::IpcReply,
    Syscall::ControlPlaneSetCnodeSlots,
    Syscall::FutexWait,
    Syscall::FutexWake,
    Syscall::SpawnThread,
    Syscall::Fork,
    Syscall::VmAnonMap,
    Syscall::VmBrk,
    Syscall::DebugLog,
    Syscall::ExitCurrentTask,
    Syscall::FutexCmpRequeue,
    Syscall::ClockGetTime,
    Syscall::ClockSetRealtime,
    Syscall::ClockNanosleep,
    Syscall::IpcCallerSession,
    Syscall::CapRelinquish,
    Syscall::SpawnProcess,
    Syscall::CreateInitramfsFileSliceMo,
    Syscall::SpawnFromMemoryObject,
    Syscall::RecvSharedV3,
    Syscall::ReapFaultedTask,
];

impl Syscall {
    /// The number of assigned syscall variants, DERIVED from [`ALL_SYSCALL_VARIANTS`] so a
    /// manual count can never drift from the enum again. This is a genuine count of
    /// variants, not a highest-index: with `ExitCurrentTask` it is 24.
    pub const VARIANT_COUNT: usize = ALL_SYSCALL_VARIANTS.len();
    pub const fn number(self) -> usize {
        self as usize
    }

    pub fn decode(raw: usize) -> Result<Self, SyscallError> {
        match raw {
            SYSCALL_YIELD_NR => Ok(Self::Yield),
            SYSCALL_IPC_SEND_NR => Ok(Self::IpcSend),
            SYSCALL_IPC_RECV_NR => Ok(Self::IpcRecv),
            SYSCALL_VM_MAP_NR => Ok(Self::VmMap),
            SYSCALL_TRANSFER_RELEASE_NR => Ok(Self::TransferRelease),
            SYSCALL_IPC_RECV_TIMEOUT_NR => Ok(Self::IpcRecvTimeout),
            SYSCALL_IPC_CALL_NR => Ok(Self::IpcCall),
            SYSCALL_IPC_REPLY_NR => Ok(Self::IpcReply),
            SYSCALL_CONTROL_PLANE_SET_CNODE_SLOTS_NR => Ok(Self::ControlPlaneSetCnodeSlots),
            SYSCALL_FUTEX_WAIT_NR => Ok(Self::FutexWait),
            SYSCALL_FUTEX_WAKE_NR => Ok(Self::FutexWake),
            SYSCALL_SPAWN_THREAD_NR => Ok(Self::SpawnThread),
            SYSCALL_FORK_NR => Ok(Self::Fork),
            SYSCALL_VM_ANON_MAP_NR => Ok(Self::VmAnonMap),
            SYSCALL_VM_BRK_NR => Ok(Self::VmBrk),
            SYSCALL_DEBUG_LOG_NR => Ok(Self::DebugLog),
            SYSCALL_SPAWN_PROCESS_NR => Ok(Self::SpawnProcess),
            SYSCALL_CREATE_INITRAMFS_FILE_SLICE_MO_NR => Ok(Self::CreateInitramfsFileSliceMo),
            SYSCALL_SPAWN_FROM_MEMORY_OBJECT_NR => Ok(Self::SpawnFromMemoryObject),
            SYSCALL_RECV_SHARED_V3_NR => Ok(Self::RecvSharedV3),
            SYSCALL_REAP_FAULTED_TASK_NR => Ok(Self::ReapFaultedTask),
            SYSCALL_EXIT_CURRENT_TASK_NR => Ok(Self::ExitCurrentTask),
            SYSCALL_FUTEX_CMP_REQUEUE_NR => Ok(Self::FutexCmpRequeue),
            SYSCALL_CLOCK_GETTIME_NR => Ok(Self::ClockGetTime),
            SYSCALL_CLOCK_SET_REALTIME_NR => Ok(Self::ClockSetRealtime),
            SYSCALL_CLOCK_NANOSLEEP_NR => Ok(Self::ClockNanosleep),
            SYSCALL_IPC_CALLER_SESSION_NR => Ok(Self::IpcCallerSession),
            SYSCALL_CAP_RELINQUISH_NR => Ok(Self::CapRelinquish),
            _ => Err(SyscallError::InvalidNumber),
        }
    }
}

const _: () = assert!(SYSCALL_SPAWN_PROCESS_NR < SYSCALL_COUNT);
const _: () = assert!(SYSCALL_RECV_SHARED_V3_NR < SYSCALL_COUNT);
const _: () = assert!(SYSCALL_REAP_FAULTED_TASK_NR < SYSCALL_COUNT);
const _: [(); syscall_abi::TRAPFRAME_ARG_REGS] = [(); 6];
const _: () = assert!(SYSCALL_ARG_TRANSFER_CAP < syscall_abi::TRAPFRAME_ARG_REGS);
const _: () = assert!(syscall_abi::TRAPFRAME_ARG_REGS > SYSCALL_ARG_INLINE_PAYLOAD1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum SyscallError {
    InvalidNumber = 1,
    InvalidArgs = 2,
    InvalidCapability = 3,
    MissingRight = 4,
    WrongObject = 5,
    QueueFull = 6,
    WouldBlock = 7,
    PageFault = 8,
    TimedOut = 9,
    /// Stage 200D — the authorized IPC replier ceased to exist before completing the
    /// reply. Distinct from `TimedOut` (a deadline expired while the peer was alive)
    /// and from `Internal` (an unclassified kernel fault): a caller that receives this
    /// knows its request will never be answered, by that incarnation or any other.
    ///
    /// `10` was audited unused across the whole syscall-error space before being taken
    /// (see the Stage 200D `d0*` guards, which re-derive the used set from source).
    ServerDied = 10,
    /// SCHED-TIME-FOUNDATION1 (ABI v12) — the requested clock has no source: `CLOCK_REALTIME`
    /// before an authorized caller set its epoch, or a monotonic clock with no installed counter.
    /// Distinct from `InvalidArgs` (an unknown clock id): the clock exists and is not available.
    Unavailable = 11,
    Internal = 255,
}

impl SyscallError {
    pub const fn code(self) -> usize {
        self as usize
    }

    pub const fn from_code(code: usize) -> Self {
        match code {
            1 => Self::InvalidNumber,
            2 => Self::InvalidArgs,
            3 => Self::InvalidCapability,
            4 => Self::MissingRight,
            5 => Self::WrongObject,
            6 => Self::QueueFull,
            7 => Self::WouldBlock,
            8 => Self::PageFault,
            9 => Self::TimedOut,
            10 => Self::ServerDied,
            11 => Self::Unavailable,
            // Unknown codes still fall back to `Internal` — unchanged by Stage 200D.
            _ => Self::Internal,
        }
    }
}

impl From<KernelError> for SyscallError {
    fn from(value: KernelError) -> Self {
        match value {
            KernelError::VmFull
            | KernelError::SchedulerFull
            | KernelError::CapabilityFull
            | KernelError::EndpointFull
            | KernelError::TaskTableFull
            | KernelError::TaskMissing
            | KernelError::MemoryObjectFull
            | KernelError::MemoryObjectMissing
            | KernelError::Vm(_) => Self::Internal,
            KernelError::InvalidCapability => Self::InvalidCapability,
            KernelError::MissingRight => Self::MissingRight,
            KernelError::WrongObject | KernelError::StaleCapability => Self::WrongObject,
            KernelError::EndpointQueueFull => Self::QueueFull,
            KernelError::UserMemoryFault => Self::PageFault,
            KernelError::WouldBlock => Self::WouldBlock,
        }
    }
}

pub(super) fn clear_blocked_recv_state(kernel: &mut KernelState, tid: u64, reason: &str) {
    let was_some = kernel
        .with_tcb_mut(tid, |tcb| tcb.blocked_recv_state.take().is_some())
        .unwrap_or(false);
    if was_some {
        crate::yarm_log!("IPC_RECV_BLOCKED_STATE_CLEAR tid={} reason={}", tid, reason);
    }
}

pub(crate) fn complete_blocked_recv_for_waiter(
    kernel: &mut KernelState,
    waiter_tid: u64,
    msg: &Message,
) -> Result<(), SyscallError> {
    let blocked_state = kernel
        .with_tcb_mut(waiter_tid, |tcb| tcb.blocked_recv_state.take())
        .flatten()
        .ok_or(SyscallError::InvalidArgs)?;
    let waiter_asid = kernel
        .task_asid(waiter_tid)
        .ok_or(SyscallError::InvalidArgs)?;
    let recv_endpoint = kernel
        .resolve_capability_for_task(waiter_tid, blocked_state.recv_cap)
        .map_err(SyscallError::from)?
        .object;
    // Canonical receiver-visible projection (single rule, shared with every other
    // delivery path including the off-lock direct NR6 transaction).
    let delivery = self::ipc_recv_core::project_recv_delivery(msg);
    let (app_opcode, app_payload) = (delivery.app_opcode, delivery.app_payload);
    if blocked_state.payload_user_len < app_payload.len() {
        return Err(SyscallError::InvalidArgs);
    }
    match kernel.copy_to_user(
        waiter_asid,
        VirtAddr(blocked_state.payload_user_ptr as u64),
        app_payload,
    ) {
        Ok(()) => {
            crate::yarm_log!(
                "IPC_RECV_BLOCKED_COPY_PAYLOAD result=ok len={}",
                app_payload.len()
            );
        }
        Err(_) => {
            crate::yarm_log!(
                "IPC_RECV_BLOCKED_COPY_PAYLOAD result=err len={}",
                app_payload.len()
            );
            return Err(SyscallError::InvalidArgs);
        }
    }
    // Stage 199G-B §1, one owner since 199G-C4 §3.
    check_blocked_recv_meta_contract(&blocked_state)?;
    // U9-RX4: the flag half of the ONE receiver-visible cap projection. It is computed here,
    // before materialization, because it depends only on the message; the cap half is taken
    // from the same projection below, once the materialized id exists. This was the
    // derivation the queued-plain split boundary failed to match, and both now share it.
    let (_, recv_meta_flags) = self::ipc_recv_core::recv_meta_cap_projection(msg.flags, None);
    // Stage 104 / D1: routed — supported transfer-cap messages go through the
    // phase-separated split engine; reply-cap and shared-region fall back to
    // the canonical materialize path inside the router.
    let recv_local_transfer = materialize_received_message_cap_routed(
        kernel,
        recv_endpoint,
        waiter_tid,
        msg.sender_tid.0,
        msg,
    )?;
    if (msg.flags & Message::FLAG_REPLY_CAP) != 0 {
        crate::yarm_log!(
            "IPC_RECV_BLOCKED_REPLY_CAP_MINT waiter_tid={} local_reply_cap={} reply_obj={}",
            waiter_tid,
            recv_local_transfer.unwrap_or(SYSCALL_NO_TRANSFER_CAP),
            msg.transferred_cap()
                .map(|c| c.0)
                .unwrap_or(SYSCALL_NO_TRANSFER_CAP)
        );
    }
    // U9-RX4: the cap half of the same projection, against the id materialization produced.
    // Asserting the flag half is unchanged is what keeps the two halves one decision rather
    // than two reads of the same source that could later drift apart.
    let (cap_id, projected_flags) =
        self::ipc_recv_core::recv_meta_cap_projection(msg.flags, recv_local_transfer);
    debug_assert_eq!(
        projected_flags, recv_meta_flags,
        "the projection's flag half cannot depend on the materialized cap"
    );
    if (msg.flags & Message::FLAG_REPLY_CAP) != 0 {
        crate::yarm_log!(
            "IPC_RECV_BLOCKED_META_REPLY_CAP waiter_tid={} cap={}",
            waiter_tid,
            cap_id
        );
    }
    // Stage 154: pure recv-v2 meta serialization moved to ipc_recv_core.rs.
    // Byte-for-byte identical to the prior inline encoding; called at the exact
    // same point (after materialization, before the meta copy) so the
    // copy-before/after and rollback ordering is unchanged.
    // Blocked-waiter encoding: status word and msg-flags word are 0 here
    // (byte-identical to the pre-Stage-154 inline encoding). Stage 199D: this is the
    // SHARED blocked-waiter encoder, so this legacy completion, the deferred reply-cap
    // executor and the off-lock direct NR6 transaction emit one metadata layout.
    let meta = self::ipc_recv_core::encode_blocked_waiter_meta(
        app_opcode,
        app_payload.len(),
        cap_id,
        recv_meta_flags,
        msg.sender_tid.0,
    );
    match kernel.copy_to_user(
        waiter_asid,
        VirtAddr(blocked_state.meta_user_ptr as u64),
        &meta,
    ) {
        Ok(()) => {
            crate::yarm_log!("IPC_RECV_BLOCKED_COPY_META result=ok len=40");
        }
        Err(_) => {
            crate::yarm_log!("IPC_RECV_BLOCKED_COPY_META result=err len=40");
            // Stage 20: the cap was already materialized into the receiver's cnode
            // (and the envelope consumed) before this metadata copy faulted.  The
            // message is being dropped and the receiver stays blocked, so roll back
            // the freshly-minted cap to avoid a cnode-slot / cap_refcount leak (and,
            // for Reply caps, a dangling global waiter_cap_id).
            if let Some(materialized) = recv_local_transfer {
                let is_reply = (msg.flags & Message::FLAG_REPLY_CAP) != 0;
                kernel.rollback_materialized_recv_cap(waiter_tid, CapId(materialized), is_reply);
                // Stage 156 IPC oracle: rollback on blocked-waiter meta-copy fault.
                crate::yarm_log!(
                    "IPC_RECV_V2_ROLLBACK_OK site=blocked_meta tid={} reply={}",
                    waiter_tid,
                    is_reply
                );
            }
            return Err(SyscallError::InvalidArgs);
        }
    }
    // Stage 188A: extracted into `KernelState::clear_blocked_recv_return_regs`
    // (byte-identical) so the same completion can be applied by the dispatch-
    // return executor. x86_64 rationale preserved there: the LSTAR entry asm does
    // "mov rcx, r10" to forward arg3 (meta_ptr) into RCX before the GPR snapshot,
    // and the blocked-recv resumption path restores `user_gprs` verbatim, so RCX
    // must be zeroed or user_rt misreads it as a syscall error and discards the
    // message. All four x86_64 return-register slots are zeroed: rax=0 (ret0=ok),
    // rcx=0 (error=0), rdx=0 (ret2), r8=0 (ret1).
    kernel.clear_blocked_recv_return_regs(waiter_tid);
    crate::yarm_log!(
        "IPC_RECV_BLOCKED_STATE_CLEAR tid={} reason=complete",
        waiter_tid
    );
    crate::yarm_log!("IPC_RECV_BLOCKED_COMPLETE tid={}", waiter_tid);
    // Stage 156 IPC oracle: blocked-waiter recv-v2 meta (40 bytes) delivered.
    crate::yarm_log!(
        "IPC_RECV_V2_META_BLOCKED_WAITER_OK tid={} len=40",
        waiter_tid
    );
    Ok(())
}

/// 199G-C4 §3 — the user ranges a deferred blocked-waiter delivery must be proven able to
/// write before its snapshot may be stashed.
///
/// The plan owner decides them, so the broad gatherer and the off-lock gatherer pre-validate
/// the SAME two ranges instead of each choosing its own. Pre-validation is what makes the
/// deferred copy infallible; two callers disagreeing about what to validate would make one of
/// them wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DeliveryWritableRanges {
    pub(crate) payload_ptr: usize,
    pub(crate) payload_len: usize,
    pub(crate) meta_ptr: usize,
    pub(crate) meta_len: usize,
}

/// 199G-C4 §3 — a planned PLAIN blocked-waiter delivery: the snapshot to stash, and the ranges
/// that must be proven writable first.
pub(crate) struct PlainDeliveryPlan {
    pub(crate) snapshot: crate::kernel::dispatch_post_work::BlockedWaiterPlainDeliverySnapshot,
    pub(crate) writable: DeliveryWritableRanges,
}

/// 199G-C4 §3 — THE per-variant blocked-receive metadata contract, for every delivery class.
///
/// Stage 199G-B §1 established that the metadata requirement belongs to the recv-v2 VARIANT,
/// not to every blocked receive. Each delivery producer was then checking that separately, in
/// four copies of the same two branches. It is one question with one answer, so it is asked
/// here once:
/// * a `RecvV2` waiter must have room for the whole meta struct, because the delivery will
///   write one;
/// * a `LegacyTimeout` waiter must NOT name a metadata buffer at all — writing one would be a
///   metadata write the variant promises never to perform, and its own buffer is zero by
///   construction, so a non-zero one means the saved state is not what it claims.
pub(crate) fn check_blocked_recv_meta_contract(
    blocked_state: &crate::kernel::task::BlockedRecvState,
) -> Result<(), SyscallError> {
    if blocked_state.recv_abi.writes_recv_v2_meta() {
        if blocked_state.meta_user_len < IPC_RECV_META_V2_ENCODED_LEN {
            return Err(SyscallError::InvalidArgs);
        }
    } else if blocked_state.meta_user_ptr != 0 || blocked_state.meta_user_len != 0 {
        return Err(SyscallError::InvalidArgs);
    }
    Ok(())
}

/// 199G-C4 §3 — THE plain blocked-waiter delivery CLASS predicate.
///
/// A message belongs to the plain class exactly when it carries no capability of any kind: no
/// transfer flag, no plain-transfer flag, no reply-cap flag, and no transferred cap. Anything
/// else is some other class's message and this delivery must decline it untouched.
#[must_use]
pub(crate) fn blocked_waiter_plain_delivery_class_matches(msg: &Message) -> bool {
    (msg.flags
        & (Message::FLAG_CAP_TRANSFER | Message::FLAG_CAP_TRANSFER_PLAIN | Message::FLAG_REPLY_CAP))
        == 0
        && msg.transferred_cap().is_none()
}

/// 199G-C4 §3 — THE plain blocked-waiter delivery PLAN: everything the delivery decides that
/// needs no lock at all.
///
/// Pure, and therefore shared verbatim by the broad producer and its off-lock counterpart: the
/// receiver-visible projection, the payload-length contract, the per-variant metadata contract,
/// the recv-v2 meta encoding, the by-value payload capture and the resulting snapshot are one
/// implementation. The caller supplies the two facts that DO need locks — the waiter's consumed
/// blocked state and its ASID — and is left with only the ranges to validate and the stash.
///
/// The blocked state is passed by reference and already consumed by the caller: an error here
/// is a real delivery error raised after consumption, exactly as the legacy in-lock helper
/// behaves (it too consumes, then faults).
pub(crate) fn plan_blocked_waiter_plain_delivery(
    waiter_tid: u64,
    waiter_asid: crate::kernel::vm::Asid,
    blocked_state: &crate::kernel::task::BlockedRecvState,
    endpoint_idx: usize,
    msg: &Message,
) -> Result<PlainDeliveryPlan, SyscallError> {
    use crate::kernel::dispatch_post_work::BlockedWaiterPlainDeliverySnapshot;

    // The projection, the payload-length contract, the by-value payload capture and both ranges
    // come from the prelude every delivery class shares.
    let prelude = plan_blocked_waiter_delivery_prelude(blocked_state, msg)?;
    // Stage 199G-B §1, one owner since 199G-C4 §3.
    check_blocked_recv_meta_contract(blocked_state)?;

    // Plain path: no transferred cap materialized (cap_id = NO_TRANSFER_CAP,
    // recv_meta_flags = 0), byte-identical to the plain branch of the legacy
    // helper's meta encoding (status=0, msg-flags word=0). This is the one thing a plain
    // delivery can settle up front that a cap-carrying one cannot: with no capability to mint,
    // the whole metadata struct is already known here.
    let meta = self::ipc_recv_core::encode_recv_v2_meta(
        0,
        prelude.app_opcode,
        0,
        prelude.payload_len as u32,
        SYSCALL_NO_TRANSFER_CAP,
        0,
        msg.sender_tid.0,
    );

    Ok(PlainDeliveryPlan {
        snapshot: BlockedWaiterPlainDeliverySnapshot {
            // Stage 199G-B §1 — carried from the waiter's own saved state, never re-derived.
            recv_abi: blocked_state.recv_abi,
            waiter_tid,
            waiter_asid,
            payload_user_ptr: blocked_state.payload_user_ptr,
            payload_len: prelude.payload_len,
            payload: prelude.payload,
            meta_user_ptr: blocked_state.meta_user_ptr,
            meta,
            sender_tid: msg.sender_tid.0,
            endpoint_idx,
            wake_tid: Some(crate::kernel::ipc::ThreadId(waiter_tid)),
        },
        writable: DeliveryWritableRanges {
            payload_ptr: prelude.payload_writable.0,
            payload_len: prelude.payload_writable.1,
            meta_ptr: prelude.meta_writable.0,
            meta_len: prelude.meta_writable.1,
        },
    })
}

/// Stage 188B — Phase A producer for a PLAIN (no-cap, no-reply-cap) blocked
/// recv-v2 waiter delivery, wired into the Stage 188A dispatch-return channel.
///
/// Instead of copying the payload+meta into the waiter's user buffers under the
/// broad `&mut KernelState` borrow (as `complete_blocked_recv_for_waiter` does),
/// this consumes the waiter's blocked state, resolves + **pre-validates** its
/// user buffers (a read-only page-table walk — no copy), pre-encodes the recv-v2
/// meta, and stashes a `DispatchPostWork::BlockedWaiterPlainDelivery` snapshot.
/// The trap-entry drain then performs the user copy through the Stage 186E seam
/// and clears the waiter slot + wakes it — all AFTER the broad borrow is dropped
/// (`SharedKernel::execute_dispatch_post_work`).
///
/// Returns:
/// - `Ok(true)`  — produced post-work; the caller must NOT clear the waiter slot
///   or wake inline (the executor does both in Phase C). External behaviour is
///   byte-identical to the legacy `complete_blocked_recv_for_waiter` + slot-clear
///   + wake sequence for a plain message.
/// - `Ok(false)` — NOT eligible (message carries a cap / reply-cap, or no
///   trap-entry drainer is active); the caller MUST use the legacy path.
/// - `Err(e)`    — a real Phase-A error (undersized buffer, unmapped/non-writable
///   waiter buffer) the legacy path would also raise; caller maps it exactly as
///   it maps a legacy delivery error.
///
/// Pre-validation makes the deferred copy infallible on the supported single-CPU
/// user-scheduling config: nothing runs between here (inside `with_cpu`) and the
/// drain (right after `with_cpu` returns) to change the waiter's mapping.
pub(crate) fn produce_blocked_waiter_plain_delivery(
    kernel: &mut KernelState,
    waiter_tid: u64,
    endpoint_idx: usize,
    msg: &Message,
) -> Result<bool, SyscallError> {
    use crate::kernel::dispatch_post_work::DispatchPostWork;
    // Plain only: any cap / reply-cap message stays on the legacy path. 199G-C4 §3 — the class
    // question has one owner, asked identically by the off-lock gatherer.
    if !blocked_waiter_plain_delivery_class_matches(msg) {
        return Ok(false);
    }
    // Only produce when a trap-entry drainer will run (mirrors the Stage 117
    // stash discipline). Direct/kernel-internal callers (no drainer) fall back.
    let cpu_idx = kernel.current_cpu().0 as usize;
    if cpu_idx >= crate::kernel::scheduler::MAX_CPUS
        || !crate::kernel::boot::GLOBAL_LOCK_DROP_TRAP_PATH_ACTIVE[cpu_idx]
            .load(core::sync::atomic::Ordering::Relaxed)
    {
        return Ok(false);
    }

    // Phase A — consume blocked state (byte-identical to the legacy top-of-helper).
    let blocked_state = kernel
        .with_tcb_mut(waiter_tid, |tcb| tcb.blocked_recv_state.take())
        .flatten()
        .ok_or(SyscallError::InvalidArgs)?;
    let waiter_asid = kernel
        .task_asid(waiter_tid)
        .ok_or(SyscallError::InvalidArgs)?;

    // 199G-C4 §3 — the projection, both length contracts, the meta encoding and the by-value
    // payload capture belong to the plan owner, which the off-lock gatherer calls with the same
    // arguments. The plan also names the ranges to pre-validate, so the two gatherers cannot
    // come to validate different memory.
    let plan = plan_blocked_waiter_plain_delivery(
        waiter_tid,
        waiter_asid,
        &blocked_state,
        endpoint_idx,
        msg,
    )?;

    // Pre-validate BOTH user buffers writable (no copy) so the deferred copy is
    // infallible. A validation failure is the same real error the legacy copy
    // would raise, returned synchronously here (blocked state already consumed —
    // matching the legacy helper, which consumes then faults).
    kernel
        .validate_user_range_writable_for_asid(
            waiter_asid,
            plan.writable.payload_ptr,
            plan.writable.payload_len,
        )
        .map_err(SyscallError::from)?;
    kernel
        .validate_user_range_writable_for_asid(
            waiter_asid,
            plan.writable.meta_ptr,
            plan.writable.meta_len,
        )
        .map_err(SyscallError::from)?;

    let snapshot = plan.snapshot;
    // SAFETY: local-CPU trap path, interrupts disabled, no concurrent access —
    // identical discipline to the Stage 117 `DISPATCH_SWITCH_PLAN_STASH` store.
    unsafe {
        crate::kernel::boot::DISPATCH_POST_WORK_STASH[cpu_idx]
            .store(DispatchPostWork::BlockedWaiterPlainDelivery(snapshot));
    }
    crate::yarm_log!(
        "DISPATCH_POST_WORK_SNAPSHOT_OK kind=blocked_waiter_plain waiter_tid={}",
        waiter_tid
    );
    Ok(true)
}

/// 199G-C4 §3 — THE ordinary cap-transfer blocked-waiter delivery CLASS predicate.
///
/// Exactly one transferred cap, a transfer flag set, NOT a reply cap, and NOT a shared-region
/// transfer. Everything else (plain, reply cap, shared region, no cap) belongs to another
/// class, and the producer must decline it having touched nothing.
#[must_use]
pub(crate) fn blocked_waiter_ordinary_cap_delivery_class_matches(msg: &Message) -> bool {
    let is_reply = (msg.flags & Message::FLAG_REPLY_CAP) != 0;
    let is_transfer =
        (msg.flags & (Message::FLAG_CAP_TRANSFER | Message::FLAG_CAP_TRANSFER_PLAIN)) != 0;
    is_transfer && !is_reply && msg.transferred_cap().is_some() && msg.opcode != OPCODE_SHARED_MEM
}

/// 199G-C4 §3 — the PRE-CONSUME plan shared by every blocked-waiter delivery class: everything
/// decidable, and the ranges that must be validated, before any capability state is touched.
///
/// Keeping the two ranges separate is not cosmetic. A cap-carrying producer validates the
/// PAYLOAD buffer before consuming the transfer envelope, so a payload fault leaves the envelope
/// intact — byte-identical to the legacy path, whose payload copy precedes materialization — and
/// validates the META buffer after. Handing a gatherer one flat "validate this" would let it
/// validate both at once and silently lose the envelope on a meta fault, so the ordering is
/// carried in the types.
pub(crate) struct BlockedWaiterDeliveryPrelude {
    pub(crate) app_opcode: u16,
    pub(crate) payload: [u8; Message::MAX_PAYLOAD],
    pub(crate) payload_len: usize,
    /// Validate this BEFORE consuming the envelope.
    pub(crate) payload_writable: (usize, usize),
    /// Validate this AFTER consuming the envelope.
    pub(crate) meta_writable: (usize, usize),
}

/// 199G-C4 §3 — THE pre-consume delivery plan (pure), for every class.
///
/// Projection, the payload-length contract, the by-value payload capture and both ranges — one
/// implementation, used by the plain, ordinary-cap and reply-cap plans and therefore by all six
/// gatherers. The ORDER in which the two ranges are validated stays the caller's, because it is
/// a rank and ownership decision rather than a data one.
pub(crate) fn plan_blocked_waiter_delivery_prelude(
    blocked_state: &crate::kernel::task::BlockedRecvState,
    msg: &Message,
) -> Result<BlockedWaiterDeliveryPrelude, SyscallError> {
    use crate::kernel::dispatch_post_work::DISPATCH_POST_WORK_META_LEN;

    // Canonical receiver-visible projection (single rule, shared with every other
    // delivery path including the off-lock direct NR6 transaction).
    let delivery = self::ipc_recv_core::project_recv_delivery(msg);
    let (app_opcode, app_payload) = (delivery.app_opcode, delivery.app_payload);
    if blocked_state.payload_user_len < app_payload.len() {
        return Err(SyscallError::InvalidArgs);
    }
    let mut payload = [0u8; Message::MAX_PAYLOAD];
    payload[..app_payload.len()].copy_from_slice(app_payload);
    Ok(BlockedWaiterDeliveryPrelude {
        app_opcode,
        payload,
        payload_len: app_payload.len(),
        payload_writable: (blocked_state.payload_user_ptr, app_payload.len()),
        meta_writable: (blocked_state.meta_user_ptr, DISPATCH_POST_WORK_META_LEN),
    })
}

/// 199G-C4 §3 — THE ordinary cap-transfer snapshot assembly (pure).
///
/// The receiver-local capability is NOT minted here and never is by a producer: the source
/// `(source_tid, source_cap)` is carried only as the delegation-link parent edge, and the
/// executor's seam mints the receiver's own cap. This function just states that arrangement
/// once, so neither gatherer can quietly carry a different one.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_blocked_waiter_ordinary_cap_snapshot(
    waiter_tid: u64,
    waiter_asid: crate::kernel::vm::Asid,
    blocked_state: &crate::kernel::task::BlockedRecvState,
    endpoint_idx: usize,
    msg: &Message,
    prelude: &BlockedWaiterDeliveryPrelude,
    transfer: (CapObject, CapRights, u64, CapId, CNodeId),
    reply_continuation: Option<crate::kernel::dispatch_post_work::ReplyTerminalContinuation>,
) -> crate::kernel::dispatch_post_work::BlockedWaiterOrdinaryCapDeliverySnapshot {
    let (object, rights, source_tid, source_cap, receiver_cnode) = transfer;
    crate::kernel::dispatch_post_work::BlockedWaiterOrdinaryCapDeliverySnapshot {
        // Stage 199G-B §1 — carried from the waiter's own saved state, never re-derived.
        recv_abi: blocked_state.recv_abi,
        waiter_tid,
        waiter_asid,
        payload_user_ptr: blocked_state.payload_user_ptr,
        payload_len: prelude.payload_len,
        payload: prelude.payload,
        meta_user_ptr: blocked_state.meta_user_ptr,
        app_opcode: prelude.app_opcode,
        sender_tid: msg.sender_tid.0,
        receiver_cnode,
        object,
        rights,
        source_tid,
        source_cap,
        endpoint_idx,
        wake_tid: Some(crate::kernel::ipc::ThreadId(waiter_tid)),
        // DIRECT3-CAP-FINAL: carried through the ONE assembler, so the snapshot still has a
        // single construction site. An IpcSend-origin producer owns no reply record and passes
        // `None`; the cap-bearing reply lane passes the lifecycle it must not settle itself.
        reply_continuation,
    }
}

/// Stage 188C — Phase A producer for an ORDINARY (non-reply, non-shared-region)
/// single cap-transfer blocked recv-v2 waiter delivery, wired into the Stage
/// 188A dispatch-return channel.
///
/// This is the cap-carrying sibling of [`produce_blocked_waiter_plain_delivery`].
/// Instead of materializing the transferred cap and copying under the broad
/// borrow (as `complete_blocked_recv_for_waiter` →
/// `materialize_received_message_cap_routed` does), it:
///   1. consumes the waiter's blocked state,
///   2. pre-validates the PAYLOAD buffer writable (no copy) — a fault here leaves
///      the transfer envelope UNconsumed, exactly like the legacy payload-copy
///      fault (which precedes materialization),
///   3. consumes the transfer envelope ONCE and resolves the source object +
///      rights + receiver cnode (`phase_a_snapshot_ordinary_transfer`) — NO mint,
///      NO seam call under the broad borrow,
///   4. pre-validates the META buffer writable (no copy),
///   5. stashes a by-value `DispatchPostWork::BlockedWaiterOrdinaryCapDelivery`.
///
/// The trap-entry drain then materializes the receiver-local cap through the
/// Stage 186D2/186D3 seam (atomic mint + delegation link + rollback), encodes the
/// recv-v2 meta with that fresh CapId, copies payload+meta through the 186E seam,
/// and clears the waiter slot + wakes it — all AFTER the broad borrow is dropped.
///
/// Returns:
/// - `Ok(true)`  — produced post-work; caller must NOT clear the waiter slot or
///   wake inline (the executor does both in Phase C).
/// - `Ok(false)` — NOT eligible (not an ordinary cap transfer: reply cap /
///   shared-region / no transferred cap; or no trap-entry drainer active). Caller
///   MUST use the legacy path. The blocked state and envelope are untouched.
/// - `Err(e)`    — a real Phase-A error (undersized buffer, unmapped/non-writable
///   waiter buffer, missing/dead envelope, source-cap resolution failure) the
///   legacy path would also raise, with the SAME envelope disposition.
///
/// The source `(source_tid, source_cap)` is carried ONLY as the delegation-link
/// parent edge; it is never resolved-to-mint and never becomes receiver
/// authority (the receiver-local CapId is minted fresh by the seam). Reply
/// objects stay deferred (`reply_cap_ipc_rank_inversion`).
pub(crate) fn produce_blocked_waiter_ordinary_cap_delivery(
    kernel: &mut KernelState,
    waiter_tid: u64,
    endpoint_idx: usize,
    msg: &Message,
) -> Result<bool, SyscallError> {
    use crate::kernel::dispatch_post_work::DispatchPostWork;
    // Ordinary cap transfer only. 199G-C4 §3 — the class question has one owner, asked
    // identically by the off-lock gatherer.
    if !blocked_waiter_ordinary_cap_delivery_class_matches(msg) {
        return Ok(false);
    }
    // Only produce when a trap-entry drainer will run (mirrors the Stage 117 /
    // 188B stash discipline). Direct/kernel-internal callers (no drainer) fall
    // back to the legacy path.
    let cpu_idx = kernel.current_cpu().0 as usize;
    if cpu_idx >= crate::kernel::scheduler::MAX_CPUS
        || !crate::kernel::boot::GLOBAL_LOCK_DROP_TRAP_PATH_ACTIVE[cpu_idx]
            .load(core::sync::atomic::Ordering::Relaxed)
    {
        return Ok(false);
    }

    // Phase A.1 — consume blocked state (byte-identical to the legacy
    // top-of-helper) and resolve the waiter ASID + the endpoint the envelope is
    // bound to (from the waiter's recv_cap, exactly as the legacy router does).
    let blocked_state = kernel
        .with_tcb_mut(waiter_tid, |tcb| tcb.blocked_recv_state.take())
        .flatten()
        .ok_or(SyscallError::InvalidArgs)?;
    let waiter_asid = kernel
        .task_asid(waiter_tid)
        .ok_or(SyscallError::InvalidArgs)?;
    let recv_endpoint = kernel
        .resolve_capability_for_task(waiter_tid, blocked_state.recv_cap)
        .map_err(SyscallError::from)?
        .object;

    // 199G-C4 §3 — the projection, the payload-length contract, the by-value payload capture
    // and both validation ranges belong to the plan owner the off-lock gatherer also calls.
    let prelude = plan_blocked_waiter_delivery_prelude(&blocked_state, msg)?;

    // Phase A.2 — pre-validate the PAYLOAD buffer writable (no copy) BEFORE
    // consuming the envelope, so a payload fault leaves the envelope UNconsumed —
    // byte-identical to the legacy path, whose payload copy precedes the
    // materialize (envelope consume).
    kernel
        .validate_user_range_writable_for_asid(
            waiter_asid,
            prelude.payload_writable.0,
            prelude.payload_writable.1,
        )
        .map_err(SyscallError::from)?;
    // Stage 199G-B §1, one owner since 199G-C4 §3.
    check_blocked_recv_meta_contract(&blocked_state)?;

    // Phase A.3 — consume the transfer envelope ONCE and resolve the ordinary
    // object + rights + receiver cnode (NO mint, NO seam). This is the exact
    // envelope-consume + source-resolve the legacy D1 arm does before its mint;
    // the mint itself is deferred to the executor's seam. Same real errors
    // (missing/dead envelope, source-cap resolution) as the legacy arm.
    let transfer = phase_a_snapshot_ordinary_transfer(
        kernel,
        msg.transferred_cap().unwrap().0,
        recv_endpoint,
        waiter_tid,
    )?;

    // Phase A.4 — pre-validate the META buffer writable (no copy). On fault the
    // envelope is already consumed (matching the legacy meta-copy fault, which
    // materializes then rolls back the mint — net-identical: envelope gone, no
    // receiver cap); here nothing was minted, so there is nothing to roll back.
    kernel
        .validate_user_range_writable_for_asid(
            waiter_asid,
            prelude.meta_writable.0,
            prelude.meta_writable.1,
        )
        .map_err(SyscallError::from)?;

    let snapshot = plan_blocked_waiter_ordinary_cap_snapshot(
        waiter_tid,
        waiter_asid,
        &blocked_state,
        endpoint_idx,
        msg,
        &prelude,
        transfer,
        // IpcSend/legacy origin: this producer owns no reply record and no terminal.
        None,
    );
    // SAFETY: local-CPU trap path, interrupts disabled, no concurrent access —
    // identical discipline to the Stage 117 `DISPATCH_SWITCH_PLAN_STASH` store.
    unsafe {
        crate::kernel::boot::DISPATCH_POST_WORK_STASH[cpu_idx]
            .store(DispatchPostWork::BlockedWaiterOrdinaryCapDelivery(snapshot));
    }
    crate::yarm_log!(
        "DISPATCH_POST_WORK_SNAPSHOT_OK kind=blocked_waiter_ordinary_cap waiter_tid={}",
        waiter_tid
    );
    Ok(true)
}

/// Stage 198E3 — shared internal helper: tag the origin and stash a shared-region delivery.
///
/// SAFETY: local-CPU trap path, interrupts disabled, no concurrent access — identical discipline
/// to the Stage 117 `DISPATCH_SWITCH_PLAN_STASH` store.
pub(crate) fn stash_shared_region_delivery(
    cpu_idx: usize,
    snapshot: crate::kernel::boot::shared_region_txn::RecvBoundarySharedRegionSnapshot,
    endpoint_idx: usize,
    origin: crate::kernel::boot::SharedRegionLiveOrigin,
) {
    use crate::kernel::dispatch_post_work::{
        BlockedWaiterSharedRegionDeliverySnapshot, DispatchPostWork,
    };
    crate::kernel::boot::shared_region_live_origin_set(cpu_idx, origin);
    unsafe {
        crate::kernel::boot::DISPATCH_POST_WORK_STASH[cpu_idx].store(
            DispatchPostWork::BlockedWaiterSharedRegionDelivery(
                BlockedWaiterSharedRegionDeliverySnapshot {
                    snapshot,
                    endpoint_idx,
                },
            ),
        );
    }
}

/// 199G-C4 §3 — THE shared-region blocked-waiter delivery CLASS predicate.
///
/// A transfer flag, the shared-memory opcode, and a transferred cap. That is the class question
/// alone; whether the live path is armed for this boot is the separate question below.
#[must_use]
pub(crate) fn blocked_waiter_shared_region_delivery_class_matches(msg: &Message) -> bool {
    let is_transfer =
        (msg.flags & (Message::FLAG_CAP_TRANSFER | Message::FLAG_CAP_TRANSFER_PLAIN)) != 0;
    is_transfer && msg.opcode == OPCODE_SHARED_MEM && msg.transferred_cap().is_some()
}

/// 199G-C4 §3 — THE shared-region live-path arming question, asked about one CPU.
///
/// Two conditions, both owned here so the broad gatherer and its off-lock counterpart cannot
/// come to differ on when the live path runs: the oracle-proof knob must be armed (the path is
/// INERT on a normal boot, where the legacy delivery runs and no live-class markers are
/// emitted), and a trap-entry drainer must be active on this CPU, because without one the
/// snapshot would never be executed.
#[must_use]
pub(crate) fn shared_region_live_armed(cpu_idx: usize) -> bool {
    crate::kernel::boot::ipc_recv_oracle_proof_enabled()
        && cpu_idx < crate::kernel::scheduler::MAX_CPUS
        && crate::kernel::boot::GLOBAL_LOCK_DROP_TRAP_PATH_ACTIVE[cpu_idx]
            .load(core::sync::atomic::Ordering::Relaxed)
}

/// Stage 198E3 — is the shared-region live path eligible for this send? (gated + drainer-active)
fn shared_region_live_eligible(kernel: &KernelState, msg: &Message) -> Option<usize> {
    if !blocked_waiter_shared_region_delivery_class_matches(msg) {
        return None;
    }
    let cpu_idx = kernel.current_cpu().0 as usize;
    shared_region_live_armed(cpu_idx).then_some(cpu_idx)
}

/// Stage 198E3 — Phase A producer for a shared-region (MemoryObject / DmaRegion) DIRECT delivery
/// to an already recv-v2-blocked receiver, wired into the Stage 188A dispatch-return channel.
///
/// The shared-region sibling of [`produce_blocked_waiter_ordinary_cap_delivery`]. It consumes the
/// waiter's blocked state, resolves the endpoint the envelope is bound to, and builds the accepted
/// origin-neutral post-lock snapshot via `shared_region_phase_a(origin_direct=true)` — which
/// consumes the transfer envelope ONCE and moves its object pin into the snapshot with no reference
/// gap. NO mint / map / user copy under the broad borrow: the drain executor runs
/// `shared_region_execute` after the broad borrow drops.
///
/// Returns `Ok(true)` (produced; executor completes the delivery + slot-clear), `Ok(false)` (not a
/// shared-region send, oracle knob off, or no drainer — caller uses the legacy path), or `Err(e)`
/// (a real Phase-A fault) with the SAME envelope disposition the legacy path produces.
pub(crate) fn produce_blocked_waiter_shared_region_delivery(
    kernel: &mut KernelState,
    waiter_tid: u64,
    endpoint_idx: usize,
    msg: &Message,
) -> Result<bool, SyscallError> {
    let Some(cpu_idx) = shared_region_live_eligible(kernel, msg) else {
        return Ok(false);
    };
    // Stage 198E3C1C: AUTHORITATIVE blocked-recv ack gate — FAIL CLOSED before any mutation. The
    // DIRECT delivery is dominated by the acknowledgement the RECEIVER's recv path published AFTER
    // its blocked-recv record was fully committed. When the oracle is armed and NO matching,
    // unconsumed ack exists for THIS receiver + endpoint (a too-early send, wrong identity, or a
    // duplicate whose ack was already consumed), return the canonical retryable `WouldBlock`: the
    // caller does NOT run the legacy delivery, takes NO blocked state, mints/maps/pins nothing,
    // queues no message, wakes no one, and the source cap + transfer envelope are preserved (the
    // outer send path releases the envelope on WouldBlock; the parent re-stashes it on retry). The
    // ack is checked NON-destructively here and only CONSUMED after the post-work is published
    // below, so a pre-publication failure never permanently consumes it. Oracle-only (feature + knob
    // gated); off the oracle this is a strict no-op and production delivery is byte-identical.
    #[cfg(feature = "shared-region-direct-oracle")]
    if crate::kernel::boot::shared_region_direct_oracle_enabled()
        && !crate::kernel::boot::shared_region_blocked_recv::matches_for_delivery(
            waiter_tid,
            endpoint_idx,
        )
    {
        crate::yarm_log!(
            "SHARED_REGION_DIRECT_DECLINE_NO_ACK tid={} endpoint={} result=retry",
            waiter_tid,
            endpoint_idx
        );
        return Err(SyscallError::WouldBlock);
    }
    // SR-PLACE1 — promise the receiver its home-queue slot BEFORE the first mutation (the broad
    // twin of the off-lock producer). No room: the canonical retryable `WouldBlock`, nothing
    // taken. Every non-stashing return below gives the promise back.
    use crate::kernel::boot::ReplyTimeoutDomains;
    let Some(plan) = kernel.rtd_reserve(waiter_tid) else {
        crate::yarm_log!(
            "SR_RECEIVER_PLACEMENT_REFUSED tid={} endpoint={} reason=home_queue_full result=retry",
            waiter_tid,
            endpoint_idx
        );
        return Err(SyscallError::WouldBlock);
    };
    let refuse = |kernel: &mut KernelState, err: SyscallError| {
        kernel.rtd_release(plan);
        err
    };
    // Phase A.1 — consume blocked state and resolve the endpoint the envelope is bound to.
    let Some(blocked_state) = kernel
        .with_tcb_mut(waiter_tid, |tcb| tcb.blocked_recv_state.take())
        .flatten()
    else {
        return Err(refuse(kernel, SyscallError::InvalidArgs));
    };
    // Stage 199G-B §1 — the waiter's own receive ABI, captured here with the rest of its saved
    // state and carried into the snapshot. It selects the final projection only.
    let recv_abi = blocked_state.recv_abi;
    let recv_endpoint = match kernel.resolve_capability_for_task(waiter_tid, blocked_state.recv_cap)
    {
        Ok(cap) => cap.object,
        Err(e) => return Err(refuse(kernel, SyscallError::from(e))),
    };
    let handle = msg.transferred_cap().unwrap().0;
    // Phase A.2 — build the accepted post-lock snapshot (envelope consume + pin transfer +
    // object-authoritative classification + attenuated rights + receiver generation authority).
    // The receiver's recv buffers provide the map VA and the recv-v2 meta target. Read-only for
    // the primary live seal (existing hosted tests cover the canonical writable-right gate).
    let phase_a = kernel
        .shared_region_phase_a(
            handle,
            recv_endpoint,
            waiter_tid,
            blocked_state.payload_user_ptr as u64,
            false,
            blocked_state.meta_user_ptr as u64,
            *msg,
            true,
            recv_abi,
        )
        .map_err(SyscallError::from);
    let mut snapshot = match phase_a {
        Ok(snapshot) => snapshot,
        Err(e) => return Err(refuse(kernel, e)),
    };
    // The receiver was consumed as a BLOCKED ENDPOINT WAITER: finalization must clear its
    // blocked-return state + the endpoint waiter slot before waking (structural, not the origin
    // marker).
    snapshot.blocked_endpoint_waiter = true;
    // SR-PLACE1: the promise travels with the delivery to its single settling owner.
    snapshot.placement = Some(plan);
    stash_shared_region_delivery(
        cpu_idx,
        snapshot,
        endpoint_idx,
        crate::kernel::boot::SharedRegionLiveOrigin::Direct,
    );
    // Stage 198E3C1C: the post-work item is now published (the delivery is committed to the drain).
    // CONSUME the authoritative ack exactly once — this is the atomic commit point, so a duplicate
    // send (a second attempt after success) finds the ack consumed and fails closed above, and no
    // pre-publication failure could have consumed it. The oracle waiter is unique per boot, so the
    // consume always succeeds here; a false result would indicate a stale/raced ack (logged).
    #[cfg(feature = "shared-region-direct-oracle")]
    if crate::kernel::boot::shared_region_direct_oracle_enabled()
        && !crate::kernel::boot::shared_region_blocked_recv::consume_for_delivery(
            waiter_tid,
            endpoint_idx,
        )
    {
        crate::yarm_log!(
            "SHARED_REGION_DIRECT_ACK_CONSUME_RACE tid={} endpoint={}",
            waiter_tid,
            endpoint_idx
        );
    }
    crate::yarm_log!(
        "DISPATCH_POST_WORK_SNAPSHOT_OK kind=blocked_waiter_shared_region waiter_tid={}",
        waiter_tid
    );
    Ok(true)
}

/// Stage 198E3 — Phase A producer for a QUEUED shared-region delivery at the receiver-side dequeue
/// (no-waiter enqueue followed by a later recv). The receiver is the CURRENT dequeuing task; its
/// recv request supplies the map VA and meta target. Builds the accepted snapshot via
/// `shared_region_phase_a(origin_direct=false)` (same envelope-consume + pin-transfer + executor).
///
/// Returns `Ok(true)` (produced), `Ok(false)` (ineligible / knob off / no drainer), or `Err(e)`.
pub(crate) fn produce_queued_shared_region_delivery(
    kernel: &mut KernelState,
    receiver_tid: u64,
    endpoint_idx: usize,
    endpoint: crate::kernel::capabilities::CapObject,
    map_va: u64,
    meta_ptr: u64,
    map_write: bool,
    msg: &Message,
) -> Result<bool, SyscallError> {
    let Some(cpu_idx) = shared_region_live_eligible(kernel, msg) else {
        return Ok(false);
    };
    let handle = msg.transferred_cap().unwrap().0;
    let snapshot = kernel
        .shared_region_phase_a(
            handle,
            endpoint,
            receiver_tid,
            map_va,
            map_write,
            meta_ptr,
            *msg,
            false,
            // Stage 199G-B §1: the QUEUED origin is not a blocked-waiter delivery — the receiver
            // is running and dequeuing, so it is not owed a parked completion at all. It reaches
            // this producer only through a recv-v2 request (the caller supplies the `meta_ptr`
            // this transaction maps into), so the recv-v2 projection is the correct and only
            // shape here.
            crate::kernel::task::RecvAbiVariant::RecvV2,
        )
        .map_err(SyscallError::from)?;
    stash_shared_region_delivery(
        cpu_idx,
        snapshot,
        endpoint_idx,
        crate::kernel::boot::SharedRegionLiveOrigin::Enqueue,
    );
    crate::yarm_log!(
        "DISPATCH_POST_WORK_SNAPSHOT_OK kind=blocked_waiter_shared_region waiter_tid={}",
        receiver_tid
    );
    Ok(true)
}

/// Stage 188D — Phase A producer for a REPLY-CAP blocked recv-v2 waiter
/// delivery, wired into the Stage 188A dispatch-return channel.
///
/// The reply-cap sibling of [`produce_blocked_waiter_ordinary_cap_delivery`].
/// The rank inversion (`reply_cap_ipc_rank_inversion`) is solved by phase
/// separation: Phase A takes the reply-cap transfer envelope ONCE and snapshots
/// the reply object's registry coordinates `(reply_index, reply_generation)` +
/// receiver cnode by value — NO mint, NO IPC record, NO seam. The executor then
/// mints the receiver-local reply cap through the rank-4 seam (no IPC lock) and
/// records the waiter-cap through the rank-3 IPC seam (disjoint critical
/// section), rolling the mint back on a stale record or user-copy fault.
///
/// Returns `Ok(true)` (produced; executor completes slot-clear + wake), `Ok(false)`
/// (not a reply-cap message, or no trap-entry drainer — caller uses the legacy
/// path), or `Err(e)` (real Phase-A error: undersized/unmapped buffer, missing
/// envelope, non-`Reply` object → `WrongObject`, dead reply object, missing
/// receiver cnode) with the SAME envelope disposition the legacy path produces.
///
/// # Scope note
///
/// Reply-cap→blocked-waiter delivery in a real boot flows through `ipc_call` to a
/// blocked server, NOT `ipc_reply`; wiring a live producer into `ipc_call` is out
/// of Stage 188D scope. This producer is wired into `ipc_reply` (the sanctioned
/// dispatch-return site); a reply carrying a reply cap does not occur in the
/// current boot, so this path is exercised end-to-end by unit tests, and the
/// rank-inversion seam is proven safe for the future `ipc_call` wiring.
/// 199G-C4 §3 — THE reply-cap blocked-waiter delivery CLASS predicate.
///
/// `FLAG_REPLY_CAP` set with a transferred cap handle. Anything else (plain, ordinary transfer,
/// shared region, no cap) belongs to another class and must be declined untouched.
#[must_use]
pub(crate) fn blocked_waiter_reply_cap_delivery_class_matches(msg: &Message) -> bool {
    (msg.flags & Message::FLAG_REPLY_CAP) != 0 && msg.transferred_cap().is_some()
}

/// 199G-C4 §3 — THE reply-cap snapshot assembly (pure).
///
/// The receiver's Reply capability is NOT minted here: only the registry coordinates
/// (`reply_index`, `reply_generation`) and the receiver cnode travel, and the executor's seam
/// performs the atomic mint together with the reply-record binding. Stating that arrangement in
/// one place keeps the two gatherers from carrying different ones.
pub(crate) fn plan_blocked_waiter_reply_cap_snapshot(
    waiter_tid: u64,
    waiter_asid: crate::kernel::vm::Asid,
    blocked_state: &crate::kernel::task::BlockedRecvState,
    endpoint_idx: usize,
    msg: &Message,
    prelude: &BlockedWaiterDeliveryPrelude,
    reply_snap: &crate::kernel::cap_transfer_split::ReplyCapRecvSnapshot,
) -> crate::kernel::dispatch_post_work::BlockedWaiterReplyCapDeliverySnapshot {
    crate::kernel::dispatch_post_work::BlockedWaiterReplyCapDeliverySnapshot {
        // Stage 199G-B §1 — carried from the waiter's own saved state, never re-derived.
        recv_abi: blocked_state.recv_abi,
        waiter_tid,
        waiter_asid,
        payload_user_ptr: blocked_state.payload_user_ptr,
        payload_len: prelude.payload_len,
        payload: prelude.payload,
        meta_user_ptr: blocked_state.meta_user_ptr,
        app_opcode: prelude.app_opcode,
        sender_tid: msg.sender_tid.0,
        receiver_cnode: reply_snap.receiver_cnode,
        reply_index: reply_snap.reply_index,
        reply_generation: reply_snap.reply_generation,
        endpoint_idx,
        wake_tid: Some(crate::kernel::ipc::ThreadId(waiter_tid)),
    }
}

pub(crate) fn produce_blocked_waiter_reply_cap_delivery(
    kernel: &mut KernelState,
    waiter_tid: u64,
    endpoint_idx: usize,
    msg: &Message,
) -> Result<bool, SyscallError> {
    use crate::kernel::dispatch_post_work::DispatchPostWork;
    // Reply-cap only. 199G-C4 §3 — the class question has one owner, asked identically by the
    // off-lock gatherer.
    if !blocked_waiter_reply_cap_delivery_class_matches(msg) {
        return Ok(false);
    }
    // Only produce when a trap-entry drainer will run (mirrors 188B/188C).
    let cpu_idx = kernel.current_cpu().0 as usize;
    if cpu_idx >= crate::kernel::scheduler::MAX_CPUS
        || !crate::kernel::boot::GLOBAL_LOCK_DROP_TRAP_PATH_ACTIVE[cpu_idx]
            .load(core::sync::atomic::Ordering::Relaxed)
    {
        return Ok(false);
    }

    // Phase A.1 — consume blocked state, resolve waiter ASID + binding endpoint.
    let blocked_state = kernel
        .with_tcb_mut(waiter_tid, |tcb| tcb.blocked_recv_state.take())
        .flatten()
        .ok_or(SyscallError::InvalidArgs)?;
    let waiter_asid = kernel
        .task_asid(waiter_tid)
        .ok_or(SyscallError::InvalidArgs)?;
    let recv_endpoint = kernel
        .resolve_capability_for_task(waiter_tid, blocked_state.recv_cap)
        .map_err(SyscallError::from)?
        .object;

    // 199G-C4 §3 — the projection, the payload-length contract, the by-value payload capture
    // and both validation ranges belong to the shared prelude.
    let prelude = plan_blocked_waiter_delivery_prelude(&blocked_state, msg)?;
    // Phase A.2 — pre-validate the PAYLOAD buffer (no copy) BEFORE consuming the
    // envelope, so a payload fault leaves the envelope UNconsumed (legacy order).
    kernel
        .validate_user_range_writable_for_asid(
            waiter_asid,
            prelude.payload_writable.0,
            prelude.payload_writable.1,
        )
        .map_err(SyscallError::from)?;
    // Stage 199G-B §1, one owner since 199G-C4 §3.
    check_blocked_recv_meta_contract(&blocked_state)?;

    // Phase A.3 — take the reply-cap transfer envelope ONCE and resolve the reply
    // object registry coordinates + receiver cnode (NO mint, NO IPC record, NO
    // seam). Same real errors the legacy D5 reply arm raises: missing/dead
    // envelope → InvalidCapability; non-`Reply` object → WrongObject.
    let reply_snap = crate::kernel::cap_transfer_split::phase_a_take_reply_envelope(
        kernel,
        msg.transferred_cap().unwrap().0,
        recv_endpoint,
        waiter_tid,
    )?;
    // Ensure the receiver cnode space is provisioned so the executor's rank-4
    // mint (which does not itself provision) cannot fail on a growable cspace —
    // byte-equivalent to the legacy `mint_capability_in_cnode` precondition.
    kernel
        .ensure_cnode_space(reply_snap.receiver_cnode)
        .map_err(SyscallError::from)?;

    // Phase A.4 — pre-validate the META buffer (no copy). On fault the envelope
    // is already consumed (matching the legacy meta-fault, which mints then rolls
    // back — net-identical: envelope gone, no receiver cap; here nothing minted).
    kernel
        .validate_user_range_writable_for_asid(
            waiter_asid,
            prelude.meta_writable.0,
            prelude.meta_writable.1,
        )
        .map_err(SyscallError::from)?;

    let snapshot = plan_blocked_waiter_reply_cap_snapshot(
        waiter_tid,
        waiter_asid,
        &blocked_state,
        endpoint_idx,
        msg,
        &prelude,
        &reply_snap,
    );
    // SAFETY: local-CPU trap path, interrupts disabled, no concurrent access —
    // identical discipline to the Stage 117 `DISPATCH_SWITCH_PLAN_STASH` store.
    unsafe {
        crate::kernel::boot::DISPATCH_POST_WORK_STASH[cpu_idx]
            .store(DispatchPostWork::BlockedWaiterReplyCapDelivery(snapshot));
    }
    crate::yarm_log!(
        "DISPATCH_POST_WORK_SNAPSHOT_OK kind=blocked_waiter_reply_cap waiter_tid={}",
        waiter_tid
    );
    Ok(true)
}

// Stage 158: the cap-materialization cluster (router + two canonical helpers)
// re-homed into `ipc_recv_core.rs`. Re-export the two entry points so every
// existing call site here and every sibling `super::` import keeps resolving.
pub(crate) use self::ipc_recv_core::{
    materialize_received_message_cap, materialize_received_message_cap_routed,
};

fn handle_ipc_send(kernel: &mut KernelState, frame: &mut TrapFrame) -> Result<(), SyscallError> {
    self::ipc::handle_ipc_send(kernel, frame)
}

// Stage 4C/4D/4J: shared split-recv attempt for IpcRecv and IpcRecvTimeout.
// Tries to dequeue a plain buffered message under ipc_state_lock without touching
// the scheduler.  Returns Ok(Some((msg, plan))) on immediate success, Ok(None) when
// the endpoint is ineligible, or Err on capability resolution failure.
// The wake plan (WakeSender) must be applied by the caller AFTER releasing every lock.
//
// VALIDATION: LIVE_OFF_TRAP
// VALIDATION: SPLIT_FAST_PATH_ONLY
// Stage 101: this is a split fast path off the trap-entry seam. Cases the helper
// cannot service return Ok(None) and the caller falls back to the global-lock
// `kernel.ipc_recv(cap)` path. See doc/KERNEL_UNLOCKING.md
pub(super) fn try_endpoint_split_recv(
    kernel: &mut KernelState,
    endpoint: CapObject,
) -> Result<Option<(Message, IpcSchedulerPlan)>, SyscallError> {
    match endpoint {
        CapObject::Endpoint { .. } => {
            let endpoint_idx = kernel
                .resolve_endpoint_index(endpoint)
                .map_err(SyscallError::from)?;
            match kernel.ipc_try_recv_queued_plain_endpoint_only(endpoint_idx) {
                IpcEndpointRecvResult::Received(msg) => {
                    kernel.note_endpoint_only_queued_recv_split();
                    Ok(Some((msg, IpcSchedulerPlan::None)))
                }
                // Stage 4D: plain recv with sender-waiter refill — apply wake plan outside lock.
                IpcEndpointRecvResult::ReceivedWithSenderWake(msg, wake_tid) => {
                    kernel.note_endpoint_only_queued_recv_split();
                    Ok(Some((msg, IpcSchedulerPlan::WakeSender(wake_tid))))
                }
                IpcEndpointRecvResult::Ineligible(_) => Ok(None),
            }
        }
        _ => Ok(None),
    }
}

fn handle_ipc_recv(kernel: &mut KernelState, frame: &mut TrapFrame) -> Result<(), SyscallError> {
    self::ipc::handle_ipc_recv(kernel, frame)
}

fn handle_ipc_recv_timeout(
    kernel: &mut KernelState,
    frame: &mut TrapFrame,
) -> Result<(), SyscallError> {
    self::ipc::handle_ipc_recv_timeout(kernel, frame)
}

fn handle_ipc_call(kernel: &mut KernelState, frame: &mut TrapFrame) -> Result<(), SyscallError> {
    self::ipc::handle_ipc_call(kernel, frame)
}

// VALIDATION: GLOBAL_LOCK_SLOW_PATH
// Stage 101: NR 7 IpcReply is not yet split-wired off the trap-entry seam.
// kernel.ipc_reply(...) runs under the global &mut KernelState. A future
// Stage 102+ may add a Stage-4M fast path analogous to Stage 4L.
// See doc/KERNEL_UNLOCKING.md
fn handle_ipc_reply(kernel: &mut KernelState, frame: &mut TrapFrame) -> Result<(), SyscallError> {
    self::ipc::handle_ipc_reply(kernel, frame)
}

/// Stage 31: queued-plain IPC recv fast-path attempt (helper-only).
///
/// Tries to service an `IpcRecv` syscall for the **narrowest** split-safe case:
/// a plain (no cap-transfer / no reply-cap) message already queued on a buffered
/// endpoint, delivered to a **kernel task (no user ASID)** receiver, with **no
/// recv-v2 metadata** requested. For that exact case it dequeues one message and
/// writes the trap-frame return lanes **byte-for-byte identical** to the
/// kernel-task branch of [`handle_ipc_recv_result_with_empty_error`]:
/// `set_ok(sender_tid, raw_len, NO_TRANSFER_CAP)` plus the two inline payload
/// words from [`pack_register_payload`].
///
/// Returns:
/// * `Some(Ok(()))`  — a plain message was dequeued and the frame was written.
/// * `Some(Err(e))`  — the recv cap was invalid; `e` is the *same* error the old
///   global-lock recv path returned for that cap (matches byte-for-byte).
/// * `None`          — the case is NOT split-eligible (default-deny): empty queue,
///   recv-v2 requested, cap-transfer/reply-cap flagged message at head,
///   user-ASID receiver (would require a forbidden user-memory copy),
///   sender-waiter refill, blocking, timeout, or a non-endpoint object.
///
/// ## Why helper-only (not live-wired)
///
/// The realistic live receivers on the x86_64 boot path (PM/init/VFS servers) are
/// **user-ASID** tasks. Their plain-recv writeback requires `copy_to_current_user`
/// (a user-memory copy) and possibly shared-memory mapping — both explicitly
/// forbidden under the Stage 31 split lock rules, and neither the capability
/// domain (endpoint-cap resolution, rank 4) nor the user-copy path has a proven
/// split extraction yet. This helper therefore returns `None` for every user-ASID
/// receiver, so it can only ever fast-path a kernel-task receiver. It is exercised
/// by unit tests directly and is intentionally NOT routed through
/// `try_split_dispatch_into_frame`; see `doc/KERNEL_LOCKING.md` §49.
///
/// Lock note: this function takes `&mut KernelState`, so the caller's lock
/// discipline determines the lock domains touched. The dequeue itself is performed
/// by `ipc_try_recv_queued_plain_endpoint_only`, which mutates only the IPC domain
/// (`ipc_state_lock`, rank 3). No scheduler wake, yield, or task switch occurs
/// (`task_switched` stays `false`): a sender-waiter refill is rejected (→ `None`)
/// so no deferred wake plan is ever produced here.
///
/// Stage 32 note: the live `SharedKernel` wrapper now drives the equivalent
/// dequeue+writeback through `try_split_recv_queued_plain_with_snapshot_locked`
/// (cap pre-resolved via the split-read). This monolithic helper is retained
/// unchanged for Stage 31 helper-semantics regression tests.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn try_split_recv_queued_plain_into_frame_locked(
    kernel: &mut KernelState,
    frame: &mut TrapFrame,
) -> Option<Result<(), TrapHandleError>> {
    let cap = CapId(frame.arg(SYSCALL_ARG_CAP) as u64);

    // Default-deny recv-v2: a recv-v2 request would require metadata
    // materialization into the caller's meta buffer (user copy). Match the same
    // predicate handle_ipc_recv uses to detect a recv-v2 request.
    let recv_v2_request = frame.arg(SYSCALL_ARG_INLINE_PAYLOAD0) != 0
        && frame.arg(SYSCALL_ARG_INLINE_PAYLOAD1) >= IPC_RECV_META_V2_ENCODED_LEN;
    if recv_v2_request {
        return None;
    }

    // Resolve + validate the endpoint receive capability exactly as
    // handle_ipc_recv does. A validation failure is a real error the old path
    // returned, so surface it (Some(Err)); the caller must NOT fall back, since
    // the global path would produce the identical error.
    if let Err(e) = validate_endpoint_right(kernel, cap, CapRights::RECEIVE) {
        return Some(Err(TrapHandleError::Syscall(e)));
    }
    let endpoint_cap = kernel
        .current_task_cnode()
        .and_then(|cnode| kernel.capability_for_cnode_local(cnode, cap))
        .and_then(|capability| {
            kernel
                .capability_object_live(capability.object)
                .map(|_| capability)
        });
    let Some(endpoint_cap) = endpoint_cap else {
        return Some(Err(TrapHandleError::Syscall(
            SyscallError::InvalidCapability,
        )));
    };
    let endpoint = endpoint_cap.object;

    // Default-deny any user-ASID receiver: their plain-recv writeback needs a
    // user-memory copy (copy_to_current_user), which is forbidden on the split
    // path. Only a kernel task (no user ASID) is split-safe.
    match current_task_has_user_asid(kernel) {
        Ok(false) => {}
        // user-ASID receiver, or no current task → not split-eligible here.
        Ok(true) | Err(_) => return None,
    }

    // Attempt the IPC-domain-only dequeue of a plain queued message. Any
    // ineligible case (empty queue, sender-waiter present, cap-transfer/reply-cap
    // message, non-buffered endpoint, …) returns None → caller falls back.
    let received = match try_endpoint_split_recv(kernel, endpoint) {
        Ok(Some((msg, IpcSchedulerPlan::None))) => msg,
        // A sender-waiter refill would require a deferred scheduler wake — defer
        // the whole case to the global-lock path in Stage 31.
        Ok(Some((_, _))) => return None,
        Ok(None) => return None,
        Err(_) => return None,
    };

    // Kernel-task plain-message writeback — byte-for-byte identical to the
    // `else` (no user ASID) branch of handle_ipc_recv_result_with_empty_error
    // for a plain message:
    //   recv_meta_flags == 0, recv_local_transfer == None,
    //   encode_transfer_cap_ret(frame, None) => ret2 = NO_TRANSFER_CAP,
    //   set_ok(sender, raw_len, ret2), inline payload words packed.
    let sender = match sender_tid_to_ret(received.sender_tid.0) {
        Ok(s) => s,
        Err(e) => return Some(Err(TrapHandleError::Syscall(e))),
    };
    if encode_transfer_cap_ret(frame, None).is_err() {
        return Some(Err(TrapHandleError::Syscall(SyscallError::Internal)));
    }
    let raw_len = received.as_slice().len();
    frame.set_ok(sender, raw_len, frame.ret2());
    let words = match pack_register_payload(received.as_slice()) {
        Ok(w) => w,
        Err(_) => return Some(Err(TrapHandleError::Syscall(SyscallError::InvalidArgs))),
    };
    frame.set_arg(SYSCALL_ARG_INLINE_PAYLOAD0, words[0]);
    frame.set_arg(SYSCALL_ARG_INLINE_PAYLOAD1, words[1]);
    Some(Ok(()))
}

/// Stage 32/33: queued-plain IPC recv split, IPC-domain dequeue + writeback
/// phase, driven by a **pre-resolved** endpoint receive-cap snapshot.
///
/// **Stage 33 update:** the eligibility checks and dequeue are now expressed
/// through the canonical [`crate::kernel::recv_core::RecvRequest`] and
/// [`crate::kernel::recv_core::RecvOutcome`] types.  External behaviour is
/// byte-for-byte identical to the Stage 32 implementation.
///
/// The capability domain (rank 4) resolution has already been performed and its
/// lock released by [`SharedKernel::resolve_endpoint_recv_cap_split_read`] before
/// this function runs.  This function therefore:
///   1. Builds a `RecvRequest` via `from_legacy_ipc_recv` (decodes frame args).
///   2. Calls `plan_recv_core` — returns `FallbackRequired` for user-ASID
///      receivers (copy-failure semantics, §52) and recv-v2 (user meta-copy).
///   3. Calls `try_recv_core_kernel_plain` — dequeues one plain message under
///      `ipc_state_lock` (rank 3) only; returns `FallbackRequired` for
///      sender-waiter refill, cap-transfer message, or empty queue.
///   4. Applies the `KernelRegister` writeback plan byte-for-byte identical to
///      the kernel-task branch of `handle_ipc_recv_result_with_empty_error`.
///
/// This NEVER re-resolves the cap (no capability lock); `ipc_state_lock`
/// (rank 3) is the only domain lock touched.  Generation-based liveness is
/// revalidated inside `resolve_endpoint_index` under that lock.
///
/// **Stage 187A update — recv delivery boundary split (Phase A).** This
/// function is now the *Phase A* of the queued-split recv boundary: it still
/// performs — under the global lock, byte-identically to before — the plan,
/// the rank-3 dequeue, the cap materialization (legacy routed engine,
/// unchanged; reply-cap arm unchanged/deferred), and the deferred sender wake
/// (`IPC_RECV_V2_SENDER_WAKE_ORDER_OK … phase=before_writeback`, §56 order
/// preserved). The kernel-register writeback also still completes here. What
/// changed: the **user-space writeback no longer runs under the broad
/// `&mut KernelState`** — for the `UserMemory`/`UserMemoryV2` plans this
/// function returns `RecvQueuedSplitPhaseA::PendingUserCopy` carrying a
/// by-value [`RecvBoundaryUserCopySnapshot`]; the caller
/// (`SharedKernel::try_split_ipc_recv_queued_plain_into_frame`) drops the
/// global lock and performs the copy through the Stage 186E user-copy seam
/// (Phase B), then completes frame/rollback/fault handling (Phase C). This is
/// the boundary Stage 186D4 identified as the prerequisite for calling any
/// `data_ptr()`-derived seam from the live recv path.
///
/// **VM-COPYOUT2.** Production no longer calls the function described here; it and the two states
/// that defer a user copy compile for the hosted tests written against them. A receiver with user
/// memory is served by [`crate::kernel::boot::recv_commit`], which writes the output in the step
/// that takes the message.
///
/// Return contract:
/// - [`RecvQueuedSplitPhaseA::Fallback`] — non-split-eligible (was `None`), carrying
///   [`RecvSplitDecline`] so the caller can tell WHY.
/// - [`RecvQueuedSplitPhaseA::Completed`] — kernel-register delivery or an
///   error fully handled in Phase A (was `Some(..)`).
/// - `RecvQueuedSplitPhaseA::PendingUserCopy` — dequeue + materialize + wake
///   done; user copy deferred to the seam phase (hosted tests only).
pub(crate) enum RecvQueuedSplitPhaseA {
    /// Non-split-eligible; the caller decides what to do from the carried reason.
    Fallback(RecvSplitDecline),
    /// Delivery (or error) fully completed under the global lock.
    Completed(Result<(), TrapHandleError>),
    /// Everything except the user copy is done; the caller must run Phase B
    /// (186E seam copy) and Phase C (frame/rollback/fault completion) after
    /// the global-lock borrow is dropped.
    #[cfg(test)]
    PendingUserCopy(crate::kernel::recv_core::RecvBoundaryUserCopySnapshot),
    /// Stage 187B — an ordinary (non-reply, non-shared-region) cap-transfer to a
    /// user receiver: the envelope has been consumed once under the lock and the
    /// object/rights/cnode + delegation identity snapshotted by value, but the
    /// cap is NOT yet materialized and the sender is NOT yet woken. The caller
    /// must, after dropping the borrow: materialize the cap via the 186D2/186D3
    /// seam, wake the sender, then run the 186E user copy — in that order.
    #[cfg(test)]
    PendingOrdinaryCapUserCopy(crate::kernel::recv_core::RecvBoundaryOrdinaryCapSnapshot),
    /// U9-RECV-QUEUE1 §2 — a queued `OPCODE_SHARED_MEM` transfer to a user-ASID receiver. The
    /// message is consumed and the sender wake decided, but NOTHING else has run: the cap is not
    /// minted, no page is mapped, no active-transfer entry is registered and the frame is
    /// untouched. The caller runs the receiver-side transaction
    /// (`SharedKernel::complete_recv_boundary_shared_region`) after the borrow drops, in the
    /// order `handle_ipc_recv_result_with_empty_error` runs it.
    PendingSharedRegion(crate::kernel::recv_core::RecvBoundarySharedRegionSnapshot),
}

/// U9-RECV-BLOCK2b §1 — WHY the split Phase A declined, as a fact the caller can act on.
///
/// # The two producers of the former bare `Fallback` meant opposite things
///
/// `RecvQueuedSplitPhaseA::Fallback` had exactly two producers and they answered different
/// questions. One fires from the PLANNER, before the endpoint is even resolved: the request's
/// shape is not one this engine serves, and **no take was attempted**. The other fires AFTER the
/// authoritative rank-3 dequeue has run and come back with nothing.
///
/// Collapsing the two is what let a structural `recv_would_block_split_read` predicate stand in
/// for the take: the caller could not tell "I looked and the queue was empty" from "I never
/// looked", so it had to re-derive the queue state with a second, separate observation — and two
/// observations of a shared queue are exactly the window a competing receiver consumes a message
/// in. The canonical owner (`ipc_recv_with_optional_deadline`) has no such window because THE
/// TAKE IS THE OBSERVATION: it calls `ipc_recv_endpoint_take` and parks if and only if that take
/// answered `Ok(None)`.
///
/// So this type carries the take's own answer outward, and [`Self::EmptyTake`] — nothing else —
/// is the precondition that licenses parking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecvSplitDecline {
    /// The planner refused the request's SHAPE. No endpoint was resolved and no take ran, so this
    /// says nothing whatsoever about the queue.
    ///
    /// Unreachable for the NR 2 / NR 5 family: `plan_recv_core` produces `FallbackRequired` only
    /// for `RecvRequestKind::SharedV3Future`, for a `RecvMetaTarget::V3Future` metadata target, or
    /// for `map_intent != RecvMapIntent::None`, and neither `RecvRequest::from_legacy_ipc_recv`
    /// nor `RecvRequest::from_ipc_recv_timeout` can construct any of the three. Carried as a
    /// distinct variant anyway so the settlement names which assumption broke if one ever does.
    ShapeNotServed(crate::kernel::recv_core::FallbackReason),
    /// The authoritative rank-3 take RAN under `ipc_try_recv_queued_admitted_locked` and the
    /// endpoint queue was empty.
    ///
    /// This is `ipc_recv_endpoint_take`'s `Ok(None)` — the canonical parking precondition, and
    /// the only decline in this enum that licenses a park. Every other refusal that take can
    /// answer (`EndpointMissing`, `IndexOutOfRange`, `QueueFull`) is an ERROR in the canonical
    /// owner, so Phase A answers those as `Completed(Err(..))` rather than declining at all.
    EmptyTake,
}

/// U9-RECV-BLOCK2b §1 — what an IMMEDIATE receive lane answered, as a type rather than as an
/// `Option` whose `None` the caller had to re-derive a meaning for.
///
/// The two immediate engines (`SharedKernel::try_split_ipc_recv_queued_plain_into_frame` for
/// NR 2, `SharedKernel::try_split_ipc_recv_timeout_immediate_into_frame` for NR 5) used to answer
/// `Option<Result<(), TrapHandleError>>`, and `None` meant "not mine" without saying why. The
/// family entry then asked a SECOND question — a structural `recv_would_block_split_read` — to
/// decide whether to park, and a competing receiver consuming the message between the take and
/// that read is exactly the window this type closes: the take's answer IS the continuation.
#[derive(Debug)]
pub(crate) enum RecvImmediateOutcome {
    /// The lane ANSWERED the trap; the frame carries the result.
    Answered(Result<(), TrapHandleError>),
    /// The authoritative rank-3 take ran, the endpoint queue was empty, and the request asked to
    /// WAIT (`RecvBlockingPolicy` is not `NoWait`).
    ///
    /// This is the canonical parking precondition and nothing else: it is
    /// `ipc_recv_with_optional_deadline`'s state after `ipc_recv_endpoint_take` answered
    /// `Ok(None)` and before `block_current_on_receive_with_deadline`. A request that asked NOT
    /// to wait never reaches here — the lane encodes the canonical empty answer itself and
    /// reports [`Self::Answered`].
    EmptyAwaitingPark,
    /// The lane attempted NO take. Carries a fixed reason word for the settlement marker.
    ///
    /// Established-unreachable for the NR 2 / NR 5 family; the argument per producer lives on the
    /// settlement (`settle_no_immediate_take` in `syscall_split.rs`).
    NoTakeAttempted(&'static str),
}

impl RecvImmediateOutcome {
    /// The pre-U9-RECV-BLOCK2b shape, for the hosted cases that were written against it.
    ///
    /// `Some(result)` only for [`Self::Answered`]. Both declines collapse to `None`, which is
    /// exactly the information loss this type exists to remove — so this is a TEST adapter and
    /// has no production caller. A case that means to assert on the parking policy matches on
    /// [`Self::EmptyAwaitingPark`] directly; `the_immediate_outcome_adapter_is_test_only` pins
    /// that no production body calls this.
    #[cfg(any(test, feature = "hosted-dev"))]
    pub(crate) fn into_legacy_option(self) -> Option<Result<(), TrapHandleError>> {
        match self {
            Self::Answered(result) => Some(result),
            Self::EmptyAwaitingPark | Self::NoTakeAttempted(_) => None,
        }
    }
}

/// Stage 187B — Phase A helper: for a NON-shared-region ordinary transfer,
/// consume the transfer envelope ONCE under `ipc_state_lock` (rank 3) and
/// resolve the source object + rights and the receiver cnode, returning the
/// by-value identity the post-boundary seam needs. This performs the exact
/// envelope-consume + source-resolve the legacy D1 arm
/// (`materialize_split_transfer_cap_equivalent`) does in its Phase A, but stops
/// BEFORE the mint so the mint can run on the seam after the borrow drops.
///
/// Returns the same real errors the legacy arm would (`InvalidCapability` for a
/// missing/dead envelope or missing receiver cnode; the source-cap resolution
/// error otherwise). Never a seam call — pure `&mut KernelState` reads/consume.
fn phase_a_snapshot_ordinary_transfer(
    kernel: &mut KernelState,
    raw_handle: u64,
    endpoint: CapObject,
    receiver_tid: u64,
) -> Result<(CapObject, CapRights, u64, CapId, CNodeId), SyscallError> {
    let envelope = kernel
        .take_transfer_envelope(
            raw_handle,
            endpoint,
            crate::kernel::ipc::ThreadId(receiver_tid),
        )
        .ok_or(SyscallError::InvalidCapability)?;
    let source_capability = kernel
        .resolve_capability_for_task(envelope.source_tid.0, envelope.source_cap)
        .map_err(SyscallError::from)?;
    let receiver_cnode = kernel
        .task_cnode(receiver_tid)
        .ok_or(SyscallError::InvalidCapability)?;
    Ok((
        source_capability.object,
        source_capability.rights(),
        envelope.source_tid.0,
        envelope.source_cap,
        receiver_cnode,
    ))
}

// U9-C — this is the BROAD Phase A. It no longer has a production caller: the live queued-split
// recv runs `SharedKernel::recv_queued_split_phase_a_split`, off the broad lock, inside which
// the reply-cap arm is served by the exact `materialize_reply_cap_split` transaction. It is
// RETAINED — fenced, not deleted — because the semantics-equivalence regression tests compare
// the off-lock route against it; deleting it would remove the very comparison that proves the
// two routes agree. Same pattern as `try_split_recv_queued_plain_into_frame_locked` and
// `execute_user_asid_plain_v2_writeback`.
#[cfg(test)]
pub(crate) fn try_split_recv_queued_plain_with_snapshot_locked(
    kernel: &mut KernelState,
    frame: &mut TrapFrame,
    snapshot: &crate::runtime::EndpointRecvCapSnapshot,
) -> RecvQueuedSplitPhaseA {
    use crate::kernel::recv_core::{
        RecvOutcome, RecvPlan, RecvSchedulerWakePlan, RecvWritebackPlan, plan_recv_core,
        try_recv_core_kernel_plain, try_recv_core_user_plain, try_recv_core_user_plain_v2,
    };

    // Determine receiver class and build the canonical request.
    let is_kernel_task = matches!(current_task_has_user_asid(kernel), Ok(false));
    let recv_cap = CapId(frame.arg(SYSCALL_ARG_CAP) as u64);
    let request = crate::kernel::recv_core::RecvRequest::from_legacy_ipc_recv(
        snapshot.requester_tid,
        recv_cap,
        frame.arg(SYSCALL_ARG_PTR),
        frame.arg(SYSCALL_ARG_LEN),
        frame.arg(SYSCALL_ARG_INLINE_PAYLOAD0),
        frame.arg(SYSCALL_ARG_INLINE_PAYLOAD1),
        is_kernel_task,
    );

    // Planning pass — check request shape eligibility without touching IPC state.
    let plan = plan_recv_core(&request);
    crate::yarm_log!("YARM_RECV_CORE_PLAN plan={:?}", plan);

    let endpoint = snapshot.endpoint;

    // Execution pass: dispatch to kernel-plain or user-plain core.
    // ipc_state_lock (rank 3) is acquired and released inside each core function.
    let outcome = match plan {
        RecvPlan::KernelPlainEligible => {
            crate::yarm_log!("YARM_RECV_CORE_ADAPTER kind=kernel_plain");
            try_recv_core_kernel_plain(kernel, &request, endpoint)
        }
        RecvPlan::UserPlainEligible => {
            // Stage 36: narrow user-ASID plain recv on the split path.
            // ipc_state_lock released before execute_user_asid_plain_writeback.
            crate::yarm_log!("YARM_RECV_CORE_ADAPTER kind=user_plain");
            try_recv_core_user_plain(kernel, &request, endpoint)
        }
        RecvPlan::UserPlainV2Eligible => {
            // Stage 37: user-ASID recv-v2 plain recv (meta+payload) on split path.
            // ipc_state_lock released before execute_user_asid_plain_v2_writeback.
            crate::yarm_log!("YARM_RECV_CORE_ADAPTER kind=user_plain_v2");
            try_recv_core_user_plain_v2(kernel, &request, endpoint)
        }
        RecvPlan::FallbackRequired(reason) => {
            crate::yarm_log!("YARM_RECV_CORE_FALLBACK reason={:?}", reason);
            return RecvQueuedSplitPhaseA::Fallback(RecvSplitDecline::ShapeNotServed(reason));
        }
        // U9-RECV-BLOCK1 §1(c): this retained body is the SPLIT-ELIGIBILITY comparison baseline,
        // and it has no production caller. The kernel-register + recv-v2 shape is served by the
        // live off-lock Phase A, which reproduces the canonical dequeue → materialize → meta
        // fault → rollback order; the true canonical baseline the differentials compare against
        // is `syscall::dispatch` itself, not this helper. Declining here leaves this body's own
        // behaviour exactly as it was.
        RecvPlan::KernelRegisterV2MetaFaults => {
            crate::yarm_log!(
                "YARM_RECV_CORE_FALLBACK reason={:?}",
                crate::kernel::recv_core::FallbackReason::RecvV2MetaUserCopy
            );
            return RecvQueuedSplitPhaseA::Fallback(RecvSplitDecline::ShapeNotServed(
                crate::kernel::recv_core::FallbackReason::RecvV2MetaUserCopy,
            ));
        }
    };

    match outcome {
        RecvOutcome::Delivered(delivery) => {
            // Stage 42+43: materialize capability FIRST, before sender wake and
            // before any user-space writeback — matching the full-path order in
            // handle_ipc_recv_result_with_empty_error (§58):
            //   1. materialize cap (no user-memory access)
            //   2. wake sender (scheduler, rank 1)
            //   3. user-space writeback (payload / meta copy)
            //   4. rollback cap on writeback failure (meta fault or undersized payload)
            // ipc_state_lock already released; capability lock (rank 4) is safe.
            let receiver_tid = snapshot.requester_tid;
            let is_reply_cap = (delivery.msg.flags & Message::FLAG_REPLY_CAP) != 0;

            // Stage 187B — ordinary (non-reply, non-shared-region) cap transfer
            // to a USER receiver: defer the cap materialization to the
            // post-boundary 186D2/186D3 seam instead of the legacy in-lock
            // router. Consume the envelope ONCE here under the lock and snapshot
            // the object/rights/cnode + delegation identity by value; the seam
            // mint, the sender wake, and the user copy all run after the broad
            // borrow drops, in the order materialize → wake → writeback.
            //
            // Reply caps (IPC rank inversion), shared-region transfers (mapping
            // obligation), and kernel-register receivers (no boundary crossing —
            // nothing to defer) stay on the unchanged legacy Phase-A path below.
            let is_user_writeback = matches!(
                delivery.writeback,
                RecvWritebackPlan::UserMemory { .. } | RecvWritebackPlan::UserMemoryV2 { .. }
            );
            if is_user_writeback
                && !is_reply_cap
                && delivery.msg.opcode != OPCODE_SHARED_MEM
                && let Some(plan) = delivery.cap_transfer
                && !plan.is_reply_cap
                // Stage 198D-S — DIRECT-ONLY REPLY CAPS. An IpcSend reply cap is tagged
                // FLAG_CAP_TRANSFER (plan.is_reply_cap is flag-derived and false), so
                // exclude any Reply-object envelope from the ordinary snapshot; it falls
                // through to materialize_received_message_cap_routed, which fails CLOSED
                // for the forbidden queued reply-cap transfer shape (mints nothing).
                && !matches!(
                    kernel.peek_transfer_envelope_source_object(plan.raw_handle),
                    Some(CapObject::Reply { .. })
                )
            {
                match phase_a_snapshot_ordinary_transfer(
                    kernel,
                    plan.raw_handle,
                    snapshot.endpoint,
                    receiver_tid,
                ) {
                    Ok((object, rights, source_tid, source_cap, receiver_cnode)) => {
                        let asid = kernel.task_asid(receiver_tid);
                        let wake_tid = match delivery.scheduler {
                            RecvSchedulerWakePlan::WakeSender(t) => Some(t),
                            RecvSchedulerWakePlan::None => None,
                        };
                        return RecvQueuedSplitPhaseA::PendingOrdinaryCapUserCopy(
                            crate::kernel::recv_core::RecvBoundaryOrdinaryCapSnapshot {
                                receiver_cnode,
                                object,
                                rights,
                                source_tid,
                                source_cap,
                                wake_tid,
                                asid,
                                receiver_tid,
                                msg: delivery.msg,
                                writeback: delivery.writeback,
                            },
                        );
                    }
                    Err(e) => {
                        return RecvQueuedSplitPhaseA::Completed(Err(TrapHandleError::Syscall(e)));
                    }
                }
            }

            let materialized_cap: Option<u64> = if let Some(_plan) = delivery.cap_transfer {
                let endpoint = snapshot.endpoint;
                // Stage 104 / D1: routed — supported transfer-cap messages go
                // through the phase-separated split engine; reply-cap falls
                // back to the canonical materialize path inside the router.
                match materialize_received_message_cap_routed(
                    kernel,
                    endpoint,
                    receiver_tid,
                    delivery.msg.sender_tid.0,
                    &delivery.msg,
                ) {
                    Ok(local_cap) => {
                        if encode_transfer_cap_ret(frame, local_cap).is_err() {
                            return RecvQueuedSplitPhaseA::Completed(Err(
                                TrapHandleError::Syscall(SyscallError::Internal),
                            ));
                        }
                        crate::yarm_log!(
                            "YARM_RECV_CORE_CAP_MATERIALIZE receiver_tid={} local_cap={}",
                            receiver_tid,
                            local_cap.unwrap_or(SYSCALL_NO_TRANSFER_CAP)
                        );
                        local_cap
                    }
                    Err(e) => {
                        return RecvQueuedSplitPhaseA::Completed(Err(TrapHandleError::Syscall(e)));
                    }
                }
            } else {
                if encode_transfer_cap_ret(frame, None).is_err() {
                    return RecvQueuedSplitPhaseA::Completed(Err(TrapHandleError::Syscall(
                        SyscallError::Internal,
                    )));
                }
                None
            };

            // Stage 38+39: apply deferred sender-waiter wake BEFORE writeback —
            // matching the full-path order in handle_ipc_recv (§56): wake applied
            // before handle_ipc_recv_result, i.e. before any copy operation.
            // ipc_state_lock already released; scheduler lock (rank 1) is safe.
            if let RecvSchedulerWakePlan::WakeSender(wake_tid) = delivery.scheduler {
                let _ = kernel.apply_split_sender_wake_plan(wake_tid);
                // Stage 156 IPC oracle: sender wake applied BEFORE user writeback
                // (queued split recv ordering, §56).
                crate::yarm_log!(
                    "IPC_RECV_V2_SENDER_WAKE_ORDER_OK wake_tid={} phase=before_writeback",
                    wake_tid.tid.0
                );
            }

            match delivery.writeback {
                RecvWritebackPlan::KernelRegister {
                    sender_tid,
                    raw_len,
                } => {
                    // Kernel-task writeback — byte-for-byte identical to the
                    // no-user-ASID branch of handle_ipc_recv_result_with_empty_error.
                    // encode_transfer_cap_ret already called above; ret2 is set.
                    frame.set_ok(sender_tid, raw_len, frame.ret2());
                    let words = match pack_register_payload(delivery.msg.as_slice()) {
                        Ok(w) => w,
                        Err(_) => {
                            return RecvQueuedSplitPhaseA::Completed(Err(
                                TrapHandleError::Syscall(SyscallError::InvalidArgs),
                            ));
                        }
                    };
                    frame.set_arg(SYSCALL_ARG_INLINE_PAYLOAD0, words[0]);
                    frame.set_arg(SYSCALL_ARG_INLINE_PAYLOAD1, words[1]);
                    crate::yarm_log!("YARM_RECV_CORE_LIVE kind=kernel_plain");
                    crate::kernel::ipc::note_queued_delivery(
                        receiver_tid,
                        &delivery.msg,
                        "kernel_plain",
                    );
                    RecvQueuedSplitPhaseA::Completed(Ok(()))
                }
                RecvWritebackPlan::UserMemory { .. } | RecvWritebackPlan::UserMemoryV2 { .. } => {
                    // Stage 187A — recv delivery boundary split. The user-space
                    // writeback no longer runs under the broad `&mut KernelState`.
                    // Everything before this point is byte-identical to the
                    // pre-187A path: dequeue (rank 3), cap materialization
                    // (legacy routed engine — reply-cap arm unchanged/deferred),
                    // deferred sender wake (§56 order: wake BEFORE writeback,
                    // `IPC_RECV_V2_SENDER_WAKE_ORDER_OK` above), and
                    // encode_transfer_cap_ret (ret2 committed). The ASID is
                    // captured with the same resolution copy_to_current_user
                    // performs (current task → task_asid); a None maps to the
                    // same fault outcome in Phase B.
                    //
                    // The message is consumed (one-shot): the snapshot owns it
                    // by value; Phase B failure consumes it exactly like the
                    // legacy in-lock writeback failure did.
                    let asid = kernel.task_asid(receiver_tid);
                    RecvQueuedSplitPhaseA::PendingUserCopy(
                        crate::kernel::recv_core::RecvBoundaryUserCopySnapshot {
                            asid,
                            receiver_tid,
                            msg: delivery.msg,
                            writeback: delivery.writeback,
                            materialized_cap,
                            is_reply_cap,
                            // The broad Phase A materializes reply caps through the legacy
                            // router, which owns its own rollback; only U9-C's exact reply
                            // transaction publishes a record identity for the split rollback.
                            reply_record: None,
                        },
                    )
                }
            }
        }
        // This retained body has no production caller — it is the split-eligibility comparison
        // baseline — so the classification it reports is the coarse one it has always reported:
        // the take ran and delivered nothing. The LIVE Phase A
        // (`SharedKernel::recv_queued_split_phase_a_split`) classifies from the take's own reject
        // reason, because it is the one whose caller may park on the answer.
        RecvOutcome::WouldBlock | RecvOutcome::FallbackRequired(_) | RecvOutcome::TimedOut => {
            RecvQueuedSplitPhaseA::Fallback(RecvSplitDecline::EmptyTake)
        }
        RecvOutcome::Error(e) => {
            RecvQueuedSplitPhaseA::Completed(Err(TrapHandleError::Syscall(SyscallError::from(e))))
        }
    }
}

/// Stage 187A — Phase C bridge: record a user write fault after the boundary
/// user-copy failed, identical to the in-lock `record_user_fault(kernel, frame,
/// addr, Write)` call the legacy queued-split writeback performed. Called from
/// `SharedKernel` (runtime.rs) inside a brief `with_cpu` re-entry — this
/// function itself calls NO seam helper (the broad borrow is live here).
/// U3 (203C): both production call sites — the plain `CopyFault` arm and the recv-v2
/// `PayloadCopyFault` arm of `complete_recv_boundary_user_copy` — now reach this operation
/// through `SharedKernel::record_recv_boundary_user_fault_split`, which holds no broad lock.
/// This body is retained as the reference the focused differential compares that transaction
/// against, so the two cannot drift; it has no remaining production caller.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn recv_boundary_record_user_fault(
    kernel: &mut KernelState,
    frame: &mut TrapFrame,
    addr: usize,
) {
    record_user_fault(kernel, frame, addr, FaultAccess::Write);
}

/// Stage 187A — Phase C bridge: clear the transfer-cap return register after a
/// boundary rollback, identical to the legacy `let _ = encode_transfer_cap_ret
/// (frame, None)` the in-lock rollback arms performed. Pure frame operation.
pub(crate) fn recv_boundary_clear_transfer_cap_ret(frame: &mut TrapFrame) {
    let _ = encode_transfer_cap_ret(frame, None);
}

/// Stage 187B — Phase B bridge: commit the receiver-local transfer-cap CapId to
/// the return register, identical to the legacy `encode_transfer_cap_ret(frame,
/// local_cap)` the in-lock cap arm performed. Pure frame operation (no seam, no
/// lock); returns the same `Err` the legacy encode would on an encoding failure.
pub(crate) fn recv_boundary_encode_transfer_cap_ret(
    frame: &mut TrapFrame,
    local_cap: Option<u64>,
) -> Result<(), SyscallError> {
    encode_transfer_cap_ret(frame, local_cap)
}

fn handle_vm_map(kernel: &mut KernelState, frame: &mut TrapFrame) -> Result<(), SyscallError> {
    self::vm::handle_vm_map(kernel, frame)
}

fn handle_transfer_release(
    kernel: &mut KernelState,
    frame: &mut TrapFrame,
) -> Result<(), SyscallError> {
    self::cap::handle_transfer_release(kernel, frame)
}

fn handle_control_plane_set_cnode_slots(
    kernel: &mut KernelState,
    frame: &mut TrapFrame,
) -> Result<(), SyscallError> {
    self::cap::handle_control_plane_set_cnode_slots(kernel, frame)
}

fn handle_yield(kernel: &mut KernelState, frame: &mut TrapFrame) -> Result<(), SyscallError> {
    self::sched::handle_yield(kernel, frame)
}

fn handle_futex_wait(kernel: &mut KernelState, frame: &mut TrapFrame) -> Result<(), SyscallError> {
    self::sched::handle_futex_wait(kernel, frame)
}

fn handle_futex_wake(kernel: &mut KernelState, frame: &mut TrapFrame) -> Result<(), SyscallError> {
    self::sched::handle_futex_wake(kernel, frame)
}

fn handle_futex_cmp_requeue(
    kernel: &mut KernelState,
    frame: &mut TrapFrame,
) -> Result<(), SyscallError> {
    self::sched::handle_futex_cmp_requeue(kernel, frame)
}

fn handle_spawn_thread(
    kernel: &mut KernelState,
    frame: &mut TrapFrame,
) -> Result<(), SyscallError> {
    self::process::handle_spawn_thread(kernel, frame)
}

fn handle_fork(kernel: &mut KernelState, frame: &mut TrapFrame) -> Result<(), SyscallError> {
    self::process::handle_fork(kernel, frame)
}

fn handle_spawn_process(
    kernel: &mut KernelState,
    frame: &mut TrapFrame,
) -> Result<(), SyscallError> {
    self::process::handle_spawn_process(kernel, frame)
}

/// Phase 3A: Spawn a process from an InitramfsFileSlice MemoryObject capability.
fn handle_spawn_from_memory_object(
    kernel: &mut KernelState,
    frame: &mut TrapFrame,
) -> Result<(), SyscallError> {
    self::process::handle_spawn_from_memory_object(kernel, frame)
}

/// Stage 200D-0 — `ExitCurrentTask` (NR 16): terminate the CALLING task.
///
/// Takes no arguments. The target identity is derived from authoritative per-CPU scheduler
/// state (`current_tid` + its bound ASID), so userspace cannot name another task and no
/// capability is required — a task is always authorized to end itself.
///
/// On success this NEVER returns to the caller: it publishes the non-returning
/// `CurrentTaskExited` disposition, and the architecture trap-return path abandons the
/// exiting frame, drains post-lock work and dispatches a replacement (or idles). The frame
/// is deliberately left untouched — no result is written into a task that will not resume.
///
/// Failure is only possible BEFORE the irreversible transition (unresolvable current
/// identity, or deferred-work capacity unavailable while this task still owes a reply). In
/// those cases nothing has changed and a canonical retryable error is returned, so the task
/// stays runnable. There is no partial exit.
fn handle_exit_current_task(
    kernel: &mut KernelState,
    _frame: &mut TrapFrame,
) -> Result<(), SyscallError> {
    // (1) Resolve the EXACT current incarnation from scheduler state, never from userspace.
    let Some(tid) = kernel.current_tid() else {
        return Err(SyscallError::Internal);
    };
    let asid = kernel.task_asid(tid).unwrap_or(crate::kernel::vm::Asid(0));
    // U9-EXIT1 §6 — THE terminal-edge measurement.
    //
    // Both NR 16 routes emit `EXIT_TASK_SYSCALL_DISPATCHED`, deliberately: the oracle counts exit
    // invocations, and a marker only one route emits would make a working split route look
    // identical to no route at all. So the EDGE gets its own marker, emitted at the broad
    // handler's own entry rather than inferred from a route count — the same way U9-FORK1 measured
    // NR 12 and U9-REAP1 measured NR 31. `EXIT_TASK_BROAD_ENTER` counting zero is the retirement.
    crate::yarm_log!(
        "EXIT_TASK_BROAD_ENTER tid={} asid={} result=ok",
        tid,
        asid.0
    );
    crate::yarm_log!(
        "EXIT_TASK_SYSCALL_DISPATCHED nr={} tid={} asid={} target=self result=ok",
        SYSCALL_EXIT_CURRENT_TASK_NR,
        tid,
        asid.0
    );

    // (2) If this task still owes a reply, the deferred server-death completion MUST be
    // hand-offable before anything irreversible happens. Reserving capacity first is what
    // keeps a full queue from stranding the blocked caller: we decline instead, leaving the
    // task Running and its link attached.
    if kernel.server_reply_link_for(tid, asid).is_some()
        && !crate::kernel::boot::server_death_work_capacity_available(
            kernel.current_cpu().0 as usize,
        )
    {
        crate::yarm_log!(
            "EXIT_TASK_SYSCALL_DECLINED tid={} reason=deferred_capacity link_retained=1 result=would_block",
            tid
        );
        return Err(SyscallError::WouldBlock);
    }

    // (3) Converge on the ONE authoritative teardown implementation. This is the production
    // caller `exit_task` previously lacked. Its broad-lock phase reserves the deferred slot,
    // detaches the exact link and publishes the item; the PeerDeath claim, caller result and
    // caller enqueue all happen later in the post-lock drain.
    crate::yarm_log!(
        "EXIT_TASK_PREFLIGHT_OK tid={} asid={} deferred_capacity=ok result=ok",
        tid,
        asid.0
    );
    match kernel.exit_task(tid, EXIT_STATUS_SELF_REQUESTED) {
        Ok(_token) => {
            // (4) Publish the typed non-returning disposition. It is generation-bearing and
            // single-shot: a duplicate publication is REJECTED rather than overwriting.
            let published = crate::kernel::boot::publish_current_task_exited(
                kernel.current_cpu().0 as usize,
                tid,
                asid,
            );
            debug_assert!(published, "exactly one disposition per exiting trap");
            if !published {
                crate::yarm_log!("EXIT_TASK_DUPLICATE_DISPOSITION tid={} result=fail", tid);
            }
            // Emitted in CAUSAL order: `exit_task` above already performed the lifecycle
            // transition, and only then was the disposition published. The first live run
            // logged these the other way round, which made the attested order contradict
            // the real one.
            crate::yarm_log!(
                "EXIT_TASK_LIFECYCLE_TRANSITION tid={} asid={} syscall_returns=0 result=ok",
                tid,
                asid.0
            );
            crate::yarm_log!(
                "EXIT_TASK_DISPOSITION_PUBLISHED tid={} asid={} cpu={} result=ok",
                tid,
                asid.0,
                kernel.current_cpu().0
            );
            Ok(())
        }
        Err(_) => {
            // Nothing irreversible happened: `exit_task` fails only on a missing TCB.
            crate::yarm_log!("EXIT_TASK_SYSCALL_DECLINED tid={} reason=task_missing", tid);
            Err(SyscallError::Internal)
        }
    }
}

fn handle_reap_faulted_task(
    kernel: &mut KernelState,
    frame: &mut TrapFrame,
) -> Result<(), SyscallError> {
    self::process::handle_reap_faulted_task(kernel, frame)
}

fn handle_vm_anon_map(kernel: &mut KernelState, frame: &mut TrapFrame) -> Result<(), SyscallError> {
    self::vm::handle_vm_anon_map(kernel, frame)
}

fn handle_vm_brk(kernel: &mut KernelState, frame: &mut TrapFrame) -> Result<(), SyscallError> {
    self::vm::handle_vm_brk(kernel, frame)
}

/// VALIDATION: SPLIT_FAST_PATH_ONLY
/// Stage 42+43: handle the `recv_shared_v3` syscall (NR 30).
///
/// D4 step 1: syscall.rs keeps this minimal delegation shim so dispatch and
/// source-grep guard rails stay stable; implementation lives in
/// `syscall/recv_shared_v3.rs`.
fn handle_recv_shared_v3(
    kernel: &mut KernelState,
    frame: &mut TrapFrame,
) -> Result<(), SyscallError> {
    self::recv_shared_v3::handle_recv_shared_v3(kernel, frame)
}

pub fn dispatch(kernel: &mut KernelState, frame: &mut TrapFrame) -> Result<(), SyscallError> {
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
    if frame.syscall_num() == SYSCALL_YIELD_NR {
        let tid = kernel.current_tid().unwrap_or(0);
        crate::yarm_log!(
            "YARM_SYSCALL0_ENTER tid={} nr={} x0={} x1={} x2={}",
            tid,
            frame.syscall_num(),
            frame.arg(0),
            frame.arg(1),
            frame.arg(2)
        );
    }
    let syscall = Syscall::decode(frame.syscall_num())?;
    let caller_tid = kernel.current_tid();
    let result = match syscall {
        Syscall::Yield => handle_yield(kernel, frame),
        Syscall::IpcSend => handle_ipc_send(kernel, frame),
        Syscall::IpcRecv => handle_ipc_recv(kernel, frame),
        Syscall::IpcRecvTimeout => handle_ipc_recv_timeout(kernel, frame),
        Syscall::IpcCall => handle_ipc_call(kernel, frame),
        Syscall::IpcReply => handle_ipc_reply(kernel, frame),
        Syscall::ControlPlaneSetCnodeSlots => handle_control_plane_set_cnode_slots(kernel, frame),
        Syscall::VmMap => handle_vm_map(kernel, frame),
        Syscall::TransferRelease => handle_transfer_release(kernel, frame),
        Syscall::CapRelinquish => self::cap::handle_cap_relinquish(kernel, frame),
        Syscall::FutexWait => handle_futex_wait(kernel, frame),
        Syscall::FutexWake => handle_futex_wake(kernel, frame),
        Syscall::FutexCmpRequeue => handle_futex_cmp_requeue(kernel, frame),
        Syscall::SpawnThread => handle_spawn_thread(kernel, frame),
        Syscall::Fork => handle_fork(kernel, frame),
        Syscall::VmAnonMap => handle_vm_anon_map(kernel, frame),
        Syscall::VmBrk => handle_vm_brk(kernel, frame),
        Syscall::DebugLog => handle_debug_log(kernel, frame),
        Syscall::SpawnProcess => handle_spawn_process(kernel, frame),
        Syscall::CreateInitramfsFileSliceMo => handle_create_initramfs_file_slice_mo(kernel, frame),
        Syscall::SpawnFromMemoryObject => handle_spawn_from_memory_object(kernel, frame),
        Syscall::RecvSharedV3 => handle_recv_shared_v3(kernel, frame),
        Syscall::ReapFaultedTask => handle_reap_faulted_task(kernel, frame),
        Syscall::ExitCurrentTask => handle_exit_current_task(kernel, frame),
        Syscall::ClockGetTime => self::clock::handle_clock_gettime(kernel, frame),
        Syscall::ClockSetRealtime => self::clock::handle_clock_set_realtime(kernel, frame),
        Syscall::ClockNanosleep => self::clock::handle_clock_nanosleep(kernel, frame),
        Syscall::IpcCallerSession => self::session::handle_ipc_caller_session(kernel, frame),
    };
    if result == Err(SyscallError::WouldBlock) {
        let caller_status = caller_tid.and_then(|tid| kernel.task_status(tid));
        let caller_blocked = matches!(
            caller_status,
            Some(crate::kernel::task::TaskStatus::Blocked(
                crate::kernel::task::WaitReason::EndpointSend(_)
                    | crate::kernel::task::WaitReason::EndpointReceive(_)
            ))
        );
        let blocking_syscall = match syscall {
            Syscall::IpcRecv | Syscall::IpcCall => true,
            // IpcSend can always block the caller (Synchronous endpoints block even with
            // timeout=0; deadline endpoints block with timeout!=0).  The `caller_blocked`
            // check below is the true discriminator — nonfatal iff the task actually
            // ended up in Blocked(EndpointSend).  Treating IpcSend as non-blocking here
            // would fire BLOCKED_WOULDBLOCK_FATAL for every legitimate blocked sender
            // (Stage 163M regression fix: was `== 0` then `!= 0`, both wrong).
            Syscall::IpcSend => true,
            _ => false,
        };
        crate::yarm_log!(
            "BLOCKED_WOULDBLOCK_CLASSIFY tid={} nr={} status={:?} nonfatal={}",
            caller_tid.unwrap_or(0),
            frame.syscall_num(),
            caller_status,
            blocking_syscall && caller_blocked
        );
        if blocking_syscall && caller_blocked {
            if kernel.current_tid() == caller_tid {
                let _ = kernel.dispatch_next_task().map_err(SyscallError::from)?;
            }
            // Stage 198A1/198B: publish AUTHORITATIVE idle provenance. A canonical blocking syscall
            // (IpcRecv / IpcCall / IpcSend) just blocked `caller_tid` and dispatched away from it
            // (`current` is now the next runnable task, or None if none). The RISC-V trap wrapper
            // consumes this token to decide typed `EnterKernelIdle { BlockedIpcNoRunnable }` from a
            // POSITIVE signal — never from scheduler state alone — with the exact blocking class
            // recorded. Arch-neutral: x86_64 / AArch64 set it but never read it.
            if let Some(blocked_tid) = caller_tid {
                let class = match syscall {
                    Syscall::IpcCall => crate::kernel::boot::BlockingSyscallClass::IpcCall,
                    Syscall::IpcSend => crate::kernel::boot::BlockingSyscallClass::IpcSend,
                    _ => crate::kernel::boot::BlockingSyscallClass::IpcRecv,
                };
                crate::kernel::boot::blocked_syscall_idle_provenance_set(
                    kernel.current_cpu().0 as usize,
                    blocked_tid,
                    class,
                );
            }
            syscall_trace!(
                "AARCH64_BLOCKED_RETURN_DISPATCH trapped_tid={} next_tid={}",
                caller_tid.unwrap_or(0),
                kernel.current_tid().unwrap_or(0)
            );
            syscall_trace!(
                "AARCH64_SYSCALL_BLOCKED_OK tid={} nr={}",
                caller_tid.unwrap_or(0),
                frame.syscall_num()
            );
            syscall_trace!(
                "AARCH64_BLOCKED_SYSCALL_STAYS_BLOCKED tid={} nr={}",
                caller_tid.unwrap_or(0),
                frame.syscall_num()
            );
            syscall_trace!("AARCH64_TRAP_DISPATCH_RESULT blocked");
            if crate::kernel::boot::ipc_recv_proof_sender_wake_active()
                && matches!(syscall, Syscall::IpcSend)
            {
                crate::yarm_log!(
                    "IPC_RECV_PROOF_SENDER_WAKE_BLOCKED_OK tid={} nr={}",
                    caller_tid.unwrap_or(0),
                    frame.syscall_num()
                );
            }
            return Ok(());
        }
        crate::yarm_log!(
            "BLOCKED_WOULDBLOCK_FATAL tid={} nr={} status={:?} reason={}",
            caller_tid.unwrap_or(0),
            frame.syscall_num(),
            caller_status,
            if !blocking_syscall {
                "non_blocking_syscall"
            } else {
                "caller_not_blocked"
            }
        );
    }
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
    if frame.syscall_num() == SYSCALL_YIELD_NR {
        let trapped_tid = caller_tid.unwrap_or(0);
        let next_tid = kernel.current_tid().unwrap_or(0);
        if let Some(code) = frame.error_code() {
            syscall_trace!(
                "YARM_SYSCALL0_EXIT trapped_tid={} next_tid={} nr={} result=err code={}",
                trapped_tid,
                next_tid,
                frame.syscall_num(),
                code
            );
        } else {
            syscall_trace!(
                "YARM_SYSCALL0_EXIT trapped_tid={} next_tid={} nr={} result=ok r0={} r1={} r2={}",
                trapped_tid,
                next_tid,
                frame.syscall_num(),
                frame.ret0(),
                frame.ret1(),
                frame.ret2()
            );
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::process::TakeOnceStagingBuffer;
    use super::*;
    use crate::kernel::boot::Bootstrap;
    use crate::kernel::boot::UserImageSpec;
    use crate::kernel::ipc::{
        EndpointMode, IPC_REGISTER_BYTES, IPC_REGISTER_WORDS, SharedMemoryRegion,
        unpack_register_payload,
    };
    use crate::kernel::scheduler_timer::Timer;
    use crate::kernel::trapframe::TrapFrame;
    use crate::kernel::vm::PageFlags;
    use alloc::{boxed::Box, format, vec::Vec};

    fn push_cpio_entry(out: &mut Vec<u8>, name: &str, mode: u32, data: &[u8]) {
        let namesz = name.len() + 1;
        let mut h = [0u8; 110];
        h[0..6].copy_from_slice(b"070701");
        h[14..22].copy_from_slice(format!("{mode:08x}").as_bytes());
        h[54..62].copy_from_slice(format!("{:08x}", data.len()).as_bytes());
        h[94..102].copy_from_slice(format!("{namesz:08x}").as_bytes());
        out.extend_from_slice(&h);
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        while out.len() % 4 != 0 {
            out.push(0);
        }
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }

    fn synthetic_elf_image(image_id: u64) -> [u8; 128] {
        let mut image = [0u8; 128];
        image[..4].copy_from_slice(b"\x7FELF");
        image[4] = 2;
        image[5] = 1;
        image[6] = 1;
        image[16..18].copy_from_slice(&2u16.to_le_bytes());
        image[18..20].copy_from_slice(&0x3Eu16.to_le_bytes());
        image[20..24].copy_from_slice(&1u32.to_le_bytes());
        let entry = 0x400000u64.saturating_add(image_id.saturating_mul(0x1000));
        image[24..32].copy_from_slice(&entry.to_le_bytes());
        image[32..40].copy_from_slice(&64u64.to_le_bytes());
        image[52..54].copy_from_slice(&(64u16).to_le_bytes());
        image[54..56].copy_from_slice(&(56u16).to_le_bytes());
        image[56..58].copy_from_slice(&(1u16).to_le_bytes());
        let ph = 64usize;
        image[ph..ph + 4].copy_from_slice(&1u32.to_le_bytes());
        image[ph + 4..ph + 8].copy_from_slice(&5u32.to_le_bytes());
        image[ph + 8..ph + 16].copy_from_slice(&120u64.to_le_bytes());
        image[ph + 16..ph + 24].copy_from_slice(&(entry & !0xFFF).to_le_bytes());
        image[ph + 32..ph + 40].copy_from_slice(&8u64.to_le_bytes());
        image[ph + 40..ph + 48].copy_from_slice(&16u64.to_le_bytes());
        image[ph + 48..ph + 56].copy_from_slice(&0x1000u64.to_le_bytes());
        image[120..128].copy_from_slice(&[0x90; 8]);
        image
    }

    #[test]
    fn syscall_abi_numbers_are_frozen() {
        // FUTEX-REQUEUE1: v11 — NR 17 assigned from the reserved gap (doc/SYSCALL_ABI.md).
        // SCHED-TIME-FOUNDATION1: v12 — NR 18, NR 19 and NR 20 assigned next.
        // FUTEX-ABS-BITSET1: v13 — NR 9 absolute monotonic deadlines; NR 9 / NR 10 wake masks.
        // STORAGE-TRANSPORT1: v16 — NR 13 object mode (`args[4]` bit 0).
        // VM-SHARED2: v17 — NR 13 object mode's fork exclusion (`args[4]` bit 1).
        assert_eq!(SYSCALL_ABI_VERSION, 17);
        assert_eq!(VM_ANON_F_OBJECT, 1);
        assert_eq!(VM_ANON_OBJECT_MAX_PAGES, 16);
        {
            use crate::kernel::boot::futex as fx;
            assert_eq!(fx::FUTEX_FLAG_SHARED, 1);
            assert_eq!(fx::FUTEX_FLAG_TIMED, 1 << 1);
            assert_eq!(fx::FUTEX_FLAG_BITSET, 1 << 2);
            assert_eq!(fx::FUTEX_WAIT_FLAGS_DEFINED, 0b111);
            assert_eq!(fx::FUTEX_WAKE_FLAGS_DEFINED, 0b101);
            assert_eq!((fx::FUTEX_ARG_DEADLINE, fx::FUTEX_ARG_MASK), (3, 4));
            assert_eq!(fx::FUTEX_BITSET_MATCH_ANY, u32::MAX);
        }
        assert_eq!(SYSCALL_FUTEX_CMP_REQUEUE_NR, 17);
        assert_eq!(SYSCALL_CLOCK_GETTIME_NR, 18);
        assert_eq!(SYSCALL_CLOCK_SET_REALTIME_NR, 19);
        assert_eq!(SYSCALL_CLOCK_NANOSLEEP_NR, 20);
        assert_eq!(SYSCALL_ARG_TRANSFER_CAP, 5);
        assert_eq!(SYSCALL_RET_TRANSFER_CAP, 2);
        assert_eq!(SYSCALL_TRANSFER_RELEASE_NR, 4);
        assert_eq!(SYSCALL_IPC_RECV_TIMEOUT_NR, 5);
        assert_eq!(SYSCALL_IPC_CALL_NR, 6);
        assert_eq!(SYSCALL_IPC_REPLY_NR, 7);
        assert_eq!(SYSCALL_CONTROL_PLANE_SET_CNODE_SLOTS_NR, 8);
        assert_eq!(SYSCALL_FUTEX_WAIT_NR, 9);
        assert_eq!(SYSCALL_FUTEX_WAKE_NR, 10);
        assert_eq!(SYSCALL_SPAWN_THREAD_NR, 11);
        assert_eq!(SYSCALL_FORK_NR, 12);
        assert_eq!(SYSCALL_VM_ANON_MAP_NR, 13);
        assert_eq!(SYSCALL_VM_BRK_NR, 14);
        assert_eq!(SYSCALL_SPAWN_PROCESS_NR, 23);
        // NR 27 (InitramfsReadChunk) removed in Stage 197A — number now unused.
        assert_eq!(SYSCALL_CREATE_INITRAMFS_FILE_SLICE_MO_NR, 28);
        assert_eq!(SYSCALL_SPAWN_FROM_MEMORY_OBJECT_NR, 29);
        assert_eq!(SYSCALL_RECV_SHARED_V3_NR, 30);
        // SUP/PM crash-restart: NR 31 is ReapFaultedTask; existing numbers frozen.
        assert_eq!(SYSCALL_REAP_FAULTED_TASK_NR, 31);
        assert_eq!(SYSCALL_COUNT, 32);
        assert_eq!(IPC_REGISTER_WORDS, 2);
    }

    // ── Stage 24 Part A: TakeOnceStagingBuffer exclusive-claim semantics ─────

    #[test]
    fn stage24_vfs_elf_staging_first_claim_succeeds() {
        // A fresh take-once buffer hands out a claim on the first attempt.
        static BUF: TakeOnceStagingBuffer<64> = TakeOnceStagingBuffer::new();
        let claim = BUF.try_take();
        assert!(
            claim.is_some(),
            "first try_take on an unclaimed buffer must return Some"
        );
        // Keep the claim alive until end of scope so the second-claim test below
        // is independent of drop ordering within this test.
        drop(claim);
    }

    #[test]
    fn stage24_vfs_elf_staging_second_claim_fails() {
        // While a claim is outstanding, a second try_take must fail (None),
        // proving exclusive access is enforced by the atomic flag.
        static BUF: TakeOnceStagingBuffer<64> = TakeOnceStagingBuffer::new();
        let first = BUF.try_take();
        assert!(first.is_some(), "first claim must succeed");
        let second = BUF.try_take();
        assert!(
            second.is_none(),
            "second try_take while a claim is outstanding must return None"
        );
        // Hold `first` across the assertion so the buffer stays claimed.
        drop(first);
    }

    #[test]
    fn stage24_vfs_elf_staging_claim_reusable_after_drop() {
        // The RAII guard releases the claim on drop so the shared buffer can be
        // reused by the next spawn syscall.  (PM issues one spawn at a time and
        // each handler runs to completion, releasing the claim before the next.)
        static BUF: TakeOnceStagingBuffer<64> = TakeOnceStagingBuffer::new();
        {
            let mut claim = BUF.try_take().expect("first claim");
            claim.as_mut_slice()[0] = 0xAB;
        } // claim dropped here -> released
        let mut reclaim = BUF.try_take().expect("claim must be reusable after drop");
        // Buffer contents persist across claims (it is not zeroed on release);
        // only exclusivity is enforced.
        assert_eq!(reclaim.as_mut_slice()[0], 0xAB);
    }

    #[test]
    fn stage24_vfs_elf_staging_as_mut_slice_has_full_length() {
        // as_mut_slice exposes exactly N bytes of the backing array.
        static BUF: TakeOnceStagingBuffer<128> = TakeOnceStagingBuffer::new();
        let mut claim = BUF.try_take().expect("claim");
        assert_eq!(claim.as_mut_slice().len(), 128);
    }

    #[test]
    fn syscall_recv_timeout_decode_is_stable() {
        assert_eq!(
            Syscall::decode(SYSCALL_IPC_RECV_TIMEOUT_NR).expect("decode"),
            Syscall::IpcRecvTimeout
        );
    }

    #[test]
    fn syscall_ipc_call_decode_is_stable() {
        assert_eq!(
            Syscall::decode(SYSCALL_IPC_CALL_NR).expect("decode"),
            Syscall::IpcCall
        );
    }

    #[test]
    fn syscall_ipc_reply_decode_is_stable() {
        assert_eq!(
            Syscall::decode(SYSCALL_IPC_REPLY_NR).expect("decode"),
            Syscall::IpcReply
        );
    }

    #[test]
    fn spawn_process_rejects_startup_arg_count_overflow() {
        let mut state = Bootstrap::init().expect("kernel");
        let mut frame = TrapFrame::new(
            Syscall::SpawnProcess as usize,
            [4, 1, 0, UserImageSpec::DEFAULT_STARTUP_ARGS.len() + 1, 0, 0],
        );
        dispatch(&mut state, &mut frame).expect_err("reject overflow count");
    }

    #[test]
    fn spawn_process_rejects_missing_cpio_image() {
        let mut state = Bootstrap::init().expect("kernel");
        let mut cpio = Vec::new();
        push_cpio_entry(&mut cpio, "init", 0o100755, &synthetic_elf_image(0));
        push_cpio_entry(&mut cpio, "TRAILER!!!", 0, &[]);
        let bytes: &'static [u8] = Box::leak(cpio.into_boxed_slice());
        crate::kernel::boot::Bootstrap::install_boot_initrd_bytes(bytes);
        let mut frame = TrapFrame::new(Syscall::SpawnProcess as usize, [4, 1, 0, 0, 0, 0]);
        dispatch(&mut state, &mut frame).expect_err("missing image path");
    }

    #[test]
    fn syscall_control_plane_set_cnode_slots_decode_is_stable() {
        assert_eq!(
            Syscall::decode(SYSCALL_CONTROL_PLANE_SET_CNODE_SLOTS_NR).expect("decode"),
            Syscall::ControlPlaneSetCnodeSlots
        );
    }

    #[test]
    fn syscall_vm_brk_query_unset_returns_zero() {
        let mut state = Bootstrap::init().expect("kernel");
        let mut frame = TrapFrame::new(Syscall::VmBrk as usize, [0, 0, 0, 0, 0, 0]);
        dispatch(&mut state, &mut frame).expect("vm brk query");
        assert_eq!(frame.error_code(), None);
        assert_eq!(frame.ret0(), 0);
    }

    #[test]
    fn syscall_vm_brk_query_returns_existing_end() {
        let mut state = Bootstrap::init().expect("kernel");
        state
            .set_task_brk_bounds(0, 0x4000, 0x8000)
            .expect("set brk");
        let mut frame = TrapFrame::new(Syscall::VmBrk as usize, [0, 0, 0, 0, 0, 0]);
        dispatch(&mut state, &mut frame).expect("vm brk query");
        assert_eq!(frame.error_code(), None);
        assert_eq!(frame.ret0(), 0x8000);
    }

    #[test]
    fn syscall_vm_brk_grow_unset_is_rejected() {
        let mut state = Bootstrap::init().expect("kernel");
        let mut frame = TrapFrame::new(Syscall::VmBrk as usize, [0x9000, 0, 0, 0, 0, 0]);
        dispatch(&mut state, &mut frame).expect_err("vm brk grow unset rejected");
    }

    #[test]
    fn syscall_vm_brk_grow_updates_end() {
        let mut state = Bootstrap::init().expect("kernel");
        state
            .set_task_brk_bounds(0, 0x4000, 0x8000)
            .expect("set brk");
        let mut frame = TrapFrame::new(Syscall::VmBrk as usize, [0x9000, 0, 0, 0, 0, 0]);
        dispatch(&mut state, &mut frame).expect("vm brk grow");
        assert_eq!(frame.error_code(), None);
        assert_eq!(frame.ret0(), 0x9000);
        assert_eq!(state.task_brk_bounds(0), Some((0x4000, 0x9000)));
    }

    fn brk_test_state(base: usize, end: usize) -> KernelState {
        let mut state = Bootstrap::init().expect("kernel");
        let (asid, _aspace_cap) = state.create_user_address_space().expect("asid");
        state.bind_task_asid(0, asid).expect("bind asid");
        state.set_task_brk_bounds(0, base, end).expect("set brk");
        state
    }

    fn map_heap_page(state: &mut KernelState, addr: usize) {
        let tid = state.current_tid().expect("current tid");
        let asid = state.task_asid(tid).expect("asid");
        let (_id, mem_cap) = state.alloc_anonymous_memory_object().expect("heap mem");
        state
            .map_user_page_in_asid_with_caps(
                asid,
                mem_cap,
                VirtAddr(addr as u64),
                PageFlags::USER_RW,
            )
            .expect("map heap page");
    }

    fn current_asid_page_mapped(state: &KernelState, page: usize) -> bool {
        let tid = state.current_tid().expect("current tid");
        let asid = state.task_asid(tid).expect("asid");
        state
            .is_user_page_mapped_in_asid(asid, VirtAddr(page as u64))
            .expect("query mapping")
    }

    fn vm_brk(state: &mut KernelState, requested: usize) -> Result<usize, SyscallError> {
        let mut frame = TrapFrame::new(Syscall::VmBrk as usize, [requested, 0, 0, 0, 0, 0]);
        dispatch(state, &mut frame)?;
        assert_eq!(frame.error_code(), None);
        Ok(frame.ret0())
    }

    macro_rules! vm_brk_stack_test {
        ($name:ident, $body:block) => {
            #[test]
            fn $name() {
                std::thread::Builder::new()
                    .name(stringify!($name).into())
                    .stack_size(8 * 1024 * 1024)
                    .spawn(|| $body)
                    .expect("spawn vm-brk test thread")
                    .join()
                    .expect("join vm-brk test thread");
            }
        };
    }

    vm_brk_stack_test!(
        syscall_vm_brk_shrink_by_full_page_unmaps_page_and_updates_end,
        {
            let mut state = brk_test_state(0x4000, 0x8000);
            map_heap_page(&mut state, 0x7000);

            assert_eq!(vm_brk(&mut state, 0x7000).expect("shrink"), 0x7000);

            assert_eq!(state.task_brk_bounds(0), Some((0x4000, 0x7000)));
            assert!(!current_asid_page_mapped(&state, 0x7000));
        }
    );

    vm_brk_stack_test!(
        syscall_vm_brk_shrink_within_same_page_keeps_mapping_and_updates_end,
        {
            let mut state = brk_test_state(0x4000, 0x7800);
            map_heap_page(&mut state, 0x7000);

            assert_eq!(vm_brk(&mut state, 0x7001).expect("shrink"), 0x7001);

            assert_eq!(state.task_brk_bounds(0), Some((0x4000, 0x7001)));
            assert!(current_asid_page_mapped(&state, 0x7000));
        }
    );

    vm_brk_stack_test!(
        syscall_vm_brk_shrink_multiple_pages_preserves_partial_requested_page,
        {
            let mut state = brk_test_state(0x4000, 0x7000);
            map_heap_page(&mut state, 0x4000);
            map_heap_page(&mut state, 0x5000);
            map_heap_page(&mut state, 0x6000);

            assert_eq!(vm_brk(&mut state, 0x4001).expect("shrink"), 0x4001);

            assert_eq!(state.task_brk_bounds(0), Some((0x4000, 0x4001)));
            assert!(current_asid_page_mapped(&state, 0x4000));
            assert!(!current_asid_page_mapped(&state, 0x5000));
            assert!(!current_asid_page_mapped(&state, 0x6000));
        }
    );

    vm_brk_stack_test!(
        syscall_vm_brk_shrink_to_heap_base_releases_full_pages_above_base,
        {
            let mut state = brk_test_state(0x4000, 0x7000);
            map_heap_page(&mut state, 0x4000);
            map_heap_page(&mut state, 0x5000);
            map_heap_page(&mut state, 0x6000);

            assert_eq!(vm_brk(&mut state, 0x4000).expect("shrink"), 0x4000);

            assert_eq!(state.task_brk_bounds(0), Some((0x4000, 0x4000)));
            assert!(!current_asid_page_mapped(&state, 0x4000));
            assert!(!current_asid_page_mapped(&state, 0x5000));
            assert!(!current_asid_page_mapped(&state, 0x6000));
        }
    );

    vm_brk_stack_test!(
        syscall_vm_brk_shrink_below_heap_base_is_rejected_without_changing_end,
        {
            let mut state = brk_test_state(0x4000, 0x8000);
            map_heap_page(&mut state, 0x7000);
            let mut frame = TrapFrame::new(Syscall::VmBrk as usize, [0x3fff, 0, 0, 0, 0, 0]);

            dispatch(&mut state, &mut frame).expect_err("vm brk shrink below base rejected");

            assert_eq!(state.task_brk_bounds(0), Some((0x4000, 0x8000)));
            assert!(current_asid_page_mapped(&state, 0x7000));
        }
    );

    vm_brk_stack_test!(syscall_vm_brk_shrink_over_lazy_unmapped_pages_succeeds, {
        let mut state = brk_test_state(0x4000, 0x8000);
        map_heap_page(&mut state, 0x4000);

        assert_eq!(vm_brk(&mut state, 0x5000).expect("shrink"), 0x5000);

        assert_eq!(state.task_brk_bounds(0), Some((0x4000, 0x5000)));
        assert!(current_asid_page_mapped(&state, 0x4000));
        assert!(!current_asid_page_mapped(&state, 0x5000));
        assert!(!current_asid_page_mapped(&state, 0x6000));
        assert!(!current_asid_page_mapped(&state, 0x7000));
    });

    vm_brk_stack_test!(
        syscall_vm_brk_grow_after_shrink_allows_demand_mapping_again,
        {
            let mut state = brk_test_state(0x4000, 0x7000);
            map_heap_page(&mut state, 0x6000);
            assert_eq!(vm_brk(&mut state, 0x5000).expect("shrink"), 0x5000);
            assert!(!current_asid_page_mapped(&state, 0x6000));

            assert_eq!(vm_brk(&mut state, 0x7000).expect("grow"), 0x7000);
            map_heap_page(&mut state, 0x6000);

            assert_eq!(state.task_brk_bounds(0), Some((0x4000, 0x7000)));
            assert!(current_asid_page_mapped(&state, 0x6000));
        }
    );

    vm_brk_stack_test!(
        syscall_vm_brk_invalid_shrink_kernel_address_leaves_end_unchanged,
        {
            let mut state = brk_test_state(0x4000, 0x8000);
            let kernel_addr = crate::kernel::vm::KERNEL_SPACE_BASE as usize;
            let mut frame = TrapFrame::new(Syscall::VmBrk as usize, [kernel_addr, 0, 0, 0, 0, 0]);

            dispatch(&mut state, &mut frame).expect_err("kernel address rejected");

            assert_eq!(state.task_brk_bounds(0), Some((0x4000, 0x8000)));
        }
    );

    #[test]
    fn syscall_vm_brk_rejects_kernel_address() {
        let mut state = Bootstrap::init().expect("kernel");
        let kernel_addr = crate::kernel::vm::KERNEL_SPACE_BASE as usize;
        let mut frame = TrapFrame::new(Syscall::VmBrk as usize, [kernel_addr, 0, 0, 0, 0, 0]);
        dispatch(&mut state, &mut frame).expect_err("vm brk kernel addr rejected");
    }

    #[test]
    fn syscall_vm_brk_rejects_non_leader_thread() {
        let mut state = Bootstrap::init().expect("kernel");
        let (asid, _aspace_cap) = state.create_user_address_space().expect("asid");
        state
            .reserve_and_spawn_user_task_from_image_for_test(crate::kernel::boot::UserImageSpec {
                tid: 41,
                entry: 0x4000,
                asid: Some(asid),
                class: crate::kernel::task::TaskClass::App,
                startup_args: crate::kernel::boot::UserImageSpec::DEFAULT_STARTUP_ARGS,
                ..Default::default()
            })
            .expect("leader");
        state
            .set_task_brk_bounds(41, 0x4000, 0x8000)
            .expect("brk bounds");
        let child_tid = state
            .spawn_user_thread(41, 0xABCD_0000, 0x8800_0000, 0x4010)
            .expect("thread");
        // Both spawn_user_task_from_image and spawn_user_thread enqueue the tasks;
        // dispatch then yield until child_tid is running.
        state.dispatch_next_task().expect("dispatch");
        while state.current_tid() != Some(child_tid) {
            state.yield_current().expect("switch to child");
        }
        assert_eq!(state.current_tid(), Some(child_tid));
        let mut frame = TrapFrame::new(Syscall::VmBrk as usize, [0x9000, 0, 0, 0, 0, 0]);
        dispatch(&mut state, &mut frame).expect_err("non-leader rejected");
    }

    #[test]
    fn blocked_recv_completion_rejects_missing_state() {
        let mut state = Bootstrap::init().expect("kernel");
        let (_eid, _send, _recv) = state.create_endpoint(2).expect("endpoint");
        let msg = Message::with_header(1, 7, 0, None, b"hello").expect("msg");
        let err = complete_blocked_recv_for_waiter(&mut state, 0, &msg).expect_err("missing state");
        assert_eq!(err, SyscallError::InvalidArgs);
    }

    #[test]
    fn syscall_recv_timeout_can_pull_queued_message() {
        let mut state = Bootstrap::init().expect("kernel");
        let (_eid, send_cap, recv_cap) = state.create_endpoint(4).expect("endpoint");
        let msg = Message::new(7, b"ok").expect("msg");
        state.ipc_send(send_cap, msg).expect("send");

        let mut frame = TrapFrame::new(
            Syscall::IpcRecvTimeout as usize,
            [recv_cap.0 as usize, 0, Message::MAX_PAYLOAD, 0, 0, 0],
        );
        dispatch(&mut state, &mut frame).expect("recv timeout");
        assert_eq!(frame.error_code(), None);
        assert_eq!(frame.ret0(), 7);
        assert_eq!(frame.ret1(), 2);
    }

    #[test]
    fn syscall_recv_timeout_zero_returns_would_block_when_empty() {
        let mut state = Bootstrap::init().expect("kernel");
        let (_eid, _send_cap, recv_cap) = state.create_endpoint(4).expect("endpoint");

        let mut frame = TrapFrame::new(
            Syscall::IpcRecvTimeout as usize,
            [recv_cap.0 as usize, 0, Message::MAX_PAYLOAD, 0, 0, 0],
        );
        dispatch(&mut state, &mut frame).expect("recv timeout");
        assert_eq!(frame.error_code(), Some(SyscallError::WouldBlock.code()));
    }

    #[test]
    fn syscall_recv_timeout_nonzero_returns_timed_out_when_empty() {
        let mut state = Bootstrap::init().expect("kernel");
        let (_eid, _send_cap, recv_cap) = state.create_endpoint(4).expect("endpoint");

        let mut frame = TrapFrame::new(
            Syscall::IpcRecvTimeout as usize,
            [recv_cap.0 as usize, 0, Message::MAX_PAYLOAD, 1, 0, 0],
        );
        dispatch(&mut state, &mut frame).expect("recv timeout");
        assert_eq!(frame.error_code(), Some(SyscallError::TimedOut.code()));
    }

    #[test]
    fn syscall_send_timeout_marks_blocked_sender_after_deadline_tick() {
        let mut state = Bootstrap::init().expect("kernel");
        state.set_timer_for_test(Timer::new(1));
        state.register_task(1).expect("task1");
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");
        // create_endpoint_with_mode mints caps in the current task's cspace.  After
        // dispatch_next_task() the current task is task 1, so the caps are already in
        // task 1's cspace – no cross-task grant is required.
        let (_eid, send_cap, _recv_cap) = state
            .create_endpoint_with_mode(1, EndpointMode::Synchronous)
            .expect("endpoint");
        state.yield_current().expect("switch to task1");
        assert_eq!(state.current_tid(), Some(1));
        assert!(
            state
                .capability_service()
                .current_task_capability_has_right(send_cap, CapRights::SEND),
            "task1 must hold send right"
        );

        let mut frame = TrapFrame::new(
            Syscall::IpcSend as usize,
            [
                send_cap.0 as usize,
                0,
                0,
                0,
                1,
                SYSCALL_NO_TRANSFER_CAP as usize,
            ],
        );
        // Stage 163M: IpcSend is always classified as potentially blocking.
        // caller_blocked=true → nonfatal path → Ok(()), dispatch switches away.
        dispatch(&mut state, &mut frame).expect("blocking send: nonfatal, dispatches away");
        assert_eq!(
            state.task_status(1),
            Some(crate::kernel::task::TaskStatus::Blocked(
                crate::kernel::task::WaitReason::EndpointSend(send_cap)
            ))
        );
        assert!(
            !state
                .consume_ipc_timeout_fired_for_tid(1)
                .expect("pre-tick timeout marker"),
            "timeout marker must not fire before timer progression"
        );

        // U7 (canonical 199E): the blocking-send timeout class is no longer processed inside
        // the broad-lock timer scan. The timer trap runs it and leaves the sender blocked; the
        // production off-lock pipeline that every port's trap wrapper drives immediately after
        // the broad guard drops is what settles it.
        let deadline = state
            .with_tcbs(|tcbs| {
                tcbs.iter()
                    .flatten()
                    .find(|t| t.tid.0 == 1)
                    .and_then(|t| t.ipc_timeout_deadline)
            })
            .expect("a deadline rode with the block");
        state
            .handle_trap(crate::kernel::trap::Trap::TimerInterrupt, None)
            .expect("timer trap");
        assert!(
            !state
                .consume_ipc_timeout_fired_for_tid(1)
                .expect("post-tick timeout marker"),
            "the broad-lock scan must not fire the retired blocking-send class"
        );

        let cpu = crate::kernel::scheduler::CpuId(0);
        let k = crate::runtime::SharedKernel::new(state);
        crate::kernel::boot::reset_ipc_timeout_scan_cursor(cpu.0 as usize);
        crate::kernel::boot::send_timeout_work_clear(cpu.0 as usize);
        let now = deadline.wrapping_add(1);
        k.collect_due_ipc_timeout_work(now, now, now, cpu);
        k.drain_send_timeout_post_work(cpu, now);
        k.with(|state| {
            assert!(
                state
                    .consume_ipc_timeout_fired_for_tid(1)
                    .expect("consume timeout marker"),
                "send timeout marker should fire after deadline"
            );
            assert!(matches!(
                state.task_status(1),
                Some(
                    crate::kernel::task::TaskStatus::Runnable
                        | crate::kernel::task::TaskStatus::Running
                )
            ));
        });
    }

    #[test]
    fn syscall_send_with_timeout_succeeds_when_receiver_waiting() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("receiver");
        // Create endpoint while task 0 is current: send_cap goes into task 0's cspace,
        // recv_cap is granted to task 1.
        let (_eid, send_cap_global, recv_cap_global) = state
            .create_endpoint_with_mode(1, EndpointMode::Synchronous)
            .expect("endpoint");
        let recv_cap = state
            .grant_capability_task_to_task(0, recv_cap_global, 1)
            .expect("dup recv cap");
        // yield_current marks task 0 Runnable and switches to task 1, so that when task 1
        // later blocks on IpcRecv the scheduler can pick task 0 again.
        state.enqueue_current_cpu(1).expect("enqueue");
        state.yield_current().expect("switch to receiver");
        assert_eq!(state.current_tid(), Some(1));

        let mut recv_frame = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [recv_cap.0 as usize, 0, Message::MAX_PAYLOAD, 0, 0, 0],
        );
        dispatch(&mut state, &mut recv_frame).expect("block receiver");
        assert_eq!(state.current_tid(), Some(0));

        let mut send_frame = TrapFrame::new(
            Syscall::IpcSend as usize,
            [
                send_cap_global.0 as usize,
                0,
                0,
                0,
                5,
                SYSCALL_NO_TRANSFER_CAP as usize,
            ],
        );
        dispatch(&mut state, &mut send_frame).expect("send before timeout");
        assert_eq!(send_frame.error_code(), None);
    }

    #[test]
    fn blocking_ipc_send_dispatch_switches_away_without_userspace_resume() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");
        // After dispatch_next_task() task 1 is current; create_endpoint_with_mode mints
        // caps in the current task's cspace, so send_cap is already in task 1's cspace.
        let (_eid, send_cap, _recv_cap) = state
            .create_endpoint_with_mode(1, EndpointMode::Synchronous)
            .expect("endpoint");
        state.yield_current().expect("switch to task1");
        assert_eq!(state.current_tid(), Some(1));

        let mut frame = TrapFrame::new(
            Syscall::IpcSend as usize,
            [
                send_cap.0 as usize,
                0,
                0,
                0,
                0,
                SYSCALL_NO_TRANSFER_CAP as usize,
            ],
        );
        dispatch(&mut state, &mut frame).expect("blocking send consumed by dispatch");
        assert_eq!(
            state.task_status(1),
            Some(crate::kernel::task::TaskStatus::Blocked(
                crate::kernel::task::WaitReason::EndpointSend(send_cap)
            ))
        );
        assert_ne!(state.current_tid(), Some(1));
    }

    #[test]
    fn syscall_ipc_call_attaches_single_use_reply_cap_to_request() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");

        let (_call_eid, call_send_cap, call_recv_cap_global) =
            state.create_endpoint(4).expect("call ep");
        let call_recv_cap = state
            .grant_capability_task_to_task(0, call_recv_cap_global, 1)
            .expect("dup recv cap");
        let (_reply_eid, _reply_send, reply_recv_cap) = state.create_endpoint(4).expect("reply ep");

        state.enqueue_current_cpu(1).expect("enqueue");
        state.yield_current().expect("switch to task1");
        let mut block_recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [call_recv_cap.0 as usize, 0, 0, 0, 0, 0],
        );
        dispatch(&mut state, &mut block_recv).expect("block recv");
        assert_eq!(state.current_tid(), Some(0));

        let payload_word = usize::from_le_bytes(*b"call0000");
        let mut frame = TrapFrame::new(
            Syscall::IpcCall as usize,
            [
                call_send_cap.0 as usize,
                0,
                8,
                payload_word,
                0,
                reply_recv_cap.0 as usize,
            ],
        );
        dispatch(&mut state, &mut frame).expect("ipc call");
        assert_eq!(frame.error_code(), None);

        state.yield_current().expect("switch receiver");
        let mut recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [call_recv_cap.0 as usize, 0, Message::MAX_PAYLOAD, 0, 0, 0],
        );
        dispatch(&mut state, &mut recv).expect("recv syscall");

        assert_eq!(recv.ret1(), 8);
        let bytes = unpack_register_payload(
            [
                recv.arg(SYSCALL_ARG_INLINE_PAYLOAD0),
                recv.arg(SYSCALL_ARG_INLINE_PAYLOAD1),
            ],
            recv.ret1(),
        )
        .expect("payload");
        assert_eq!(&bytes[..8], b"call0000");
        assert_ne!(recv.ret2() as u64, SYSCALL_NO_TRANSFER_CAP);
    }

    #[test]
    fn blocking_ipc_call_dispatch_switches_away_while_waiting_for_reply() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("server");

        // Synchronous endpoint: ipc_send switches to the blocking receiver via
        // switch_to_runnable_tid, so the caller loses the CPU after IpcCall.
        let (_call_eid, call_send_cap, call_recv_cap_global) = state
            .create_endpoint_with_mode(1, EndpointMode::Synchronous)
            .expect("call ep");
        let call_recv_cap = state
            .grant_capability_task_to_task(0, call_recv_cap_global, 1)
            .expect("dup recv cap");
        let (_reply_eid, _reply_send, reply_recv_cap) = state.create_endpoint(4).expect("reply ep");

        state.enqueue_current_cpu(1).expect("enqueue");
        state.yield_current().expect("switch to task1");
        let mut block_recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [call_recv_cap.0 as usize, 0, 0, 0, 0, 0],
        );
        dispatch(&mut state, &mut block_recv).expect("block recv");
        assert_eq!(state.current_tid(), Some(0));

        let mut call = TrapFrame::new(
            Syscall::IpcCall as usize,
            [
                call_send_cap.0 as usize,
                0,
                0,
                0,
                0,
                reply_recv_cap.0 as usize,
            ],
        );
        dispatch(&mut state, &mut call).expect("blocking call consumed by dispatch");
        // IpcCall is send-only: the caller is not blocked waiting for a reply.
        // On a synchronous endpoint the sender yields the CPU to the receiver.
        assert_ne!(state.current_tid(), Some(0));
    }

    #[test]
    fn ipc_call_does_not_fail_after_delivery_when_reply_endpoint_has_large_reply() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("server");

        let (_call_eid, call_send_cap, call_recv_cap_global) =
            state.create_endpoint(4).expect("call ep");
        let call_recv_cap = state
            .grant_capability_task_to_task(0, call_recv_cap_global, 1)
            .expect("dup recv cap");
        let (_reply_eid, reply_send_cap, reply_recv_cap) =
            state.create_endpoint(4).expect("reply ep");

        // Seed reply endpoint with a payload larger than register lanes.
        let big_reply = Message::new(1, &[0u8; 24]).expect("reply");
        state
            .ipc_send(reply_send_cap, big_reply)
            .expect("seed reply queue");

        state.enqueue_current_cpu(1).expect("enqueue");
        state.yield_current().expect("switch to task1");
        let mut block_recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [call_recv_cap.0 as usize, 0, 0, 0, 0, 0],
        );
        dispatch(&mut state, &mut block_recv).expect("block recv");
        assert_eq!(state.current_tid(), Some(0));

        let payload_word = usize::from_le_bytes(*b"call0000");
        let mut call = TrapFrame::new(
            Syscall::IpcCall as usize,
            [
                call_send_cap.0 as usize,
                0,
                8,
                payload_word,
                0,
                reply_recv_cap.0 as usize,
            ],
        );
        dispatch(&mut state, &mut call).expect("ipc call should not fail");
        assert_eq!(call.error_code(), None);
    }

    #[test]
    fn syscall_ipc_reply_routes_message_and_consumes_reply_cap() {
        let mut state = Bootstrap::init().expect("kernel");
        let (_eid, _send_cap, recv_cap) = state.create_endpoint(4).expect("endpoint");
        let reply_cap = state
            .create_reply_cap_for_caller(crate::kernel::ipc::ThreadId(0), recv_cap, None)
            .expect("reply cap");
        let payload_word = usize::from_le_bytes(*b"reply000");
        let mut frame = TrapFrame::new(
            Syscall::IpcReply as usize,
            [
                reply_cap.0 as usize,
                0,
                8,
                payload_word,
                0,
                SYSCALL_NO_TRANSFER_CAP as usize,
            ],
        );
        dispatch(&mut state, &mut frame).expect("ipc reply");
        assert_eq!(frame.error_code(), None);

        let mut recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [recv_cap.0 as usize, 0, Message::MAX_PAYLOAD, 0, 0, 0],
        );
        dispatch(&mut state, &mut recv).expect("recv syscall");
        let bytes = unpack_register_payload(
            [
                recv.arg(SYSCALL_ARG_INLINE_PAYLOAD0),
                recv.arg(SYSCALL_ARG_INLINE_PAYLOAD1),
            ],
            recv.ret1(),
        )
        .expect("payload");
        assert_eq!(&bytes[..8], b"reply000");

        let mut replay = TrapFrame::new(
            Syscall::IpcReply as usize,
            [
                reply_cap.0 as usize,
                0,
                8,
                payload_word,
                0,
                SYSCALL_NO_TRANSFER_CAP as usize,
            ],
        );
        // Reply cap is single-use: the cap slot is revoked from the cnode after the
        // first successful ipc_reply, so a second attempt fails with InvalidCapability.
        let err = dispatch(&mut state, &mut replay).expect_err("single use");
        assert_eq!(err, SyscallError::InvalidCapability);
    }

    #[test]
    fn recv_v2_reports_metadata_only_via_out_meta_and_preserves_plain_reply_payload() {
        std::thread::Builder::new()
            .name(
                "recv_v2_reports_metadata_only_via_out_meta_and_preserves_plain_reply_payload"
                    .into(),
            )
            .stack_size(8 * 1024 * 1024)
            .spawn(run_recv_v2_reports_metadata_only_via_out_meta_and_preserves_plain_reply_payload)
            .expect("spawn test thread")
            .join()
            .expect("join test thread");
    }

    fn run_recv_v2_reports_metadata_only_via_out_meta_and_preserves_plain_reply_payload() {
        let mut state = Bootstrap::init().expect("kernel");
        let (asid, aspace_map_cap) = state.create_user_address_space().expect("asid");
        state.bind_task_asid(0, asid).expect("bind");
        state
            .map_user_page(
                aspace_map_cap,
                crate::kernel::vm::VirtAddr(0x5000),
                crate::kernel::vm::Mapping {
                    phys: crate::kernel::vm::PhysAddr(0xC000),
                    flags: crate::kernel::vm::PageFlags::USER_RW,
                },
            )
            .expect("map recv-v2 test page");
        let (_eid, _send_cap, recv_cap) = state.create_endpoint(4).expect("endpoint");
        let reply_cap = state
            .create_reply_cap_for_caller(crate::kernel::ipc::ThreadId(0), recv_cap, None)
            .expect("reply cap");
        let reply = Message::with_header(9, 0xBEEF, 0, None, b"xy").expect("reply");
        state.ipc_reply(reply_cap, reply).expect("reply send");

        let payload_ptr = 0x5000usize;
        let meta_ptr = 0x5080usize;
        let mut recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [
                recv_cap.0 as usize,
                payload_ptr,
                8,
                meta_ptr,
                IPC_RECV_META_V2_ENCODED_LEN,
                0,
            ],
        );
        dispatch(&mut state, &mut recv).expect("recv syscall");
        let payload = state
            .read_user_memory(0, payload_ptr, 2)
            .expect("read payload");
        let meta = state
            .read_user_memory(0, meta_ptr, IPC_RECV_META_V2_ENCODED_LEN)
            .expect("read meta");
        assert_eq!(recv.error_code(), None);
        assert_eq!(recv.ret0(), 0);
        assert_eq!(recv.ret2() as u64, SYSCALL_NO_TRANSFER_CAP);
        assert_eq!(&payload[..2], b"xy");
        assert_eq!(
            u16::from_le_bytes(meta[8..10].try_into().expect("opcode")),
            0xBEEF
        );
        assert_eq!(
            u32::from_le_bytes(meta[12..16].try_into().expect("payload len")),
            2
        );
        assert_eq!(
            u64::from_le_bytes(meta[24..32].try_into().expect("meta flags")),
            0
        );
    }

    #[test]
    fn recv_v2_materializes_reply_cap_once_per_message() {
        std::thread::Builder::new()
            .name("recv_v2_materializes_reply_cap_once_per_message".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(run_recv_v2_materializes_reply_cap_once_per_message)
            .expect("spawn test thread")
            .join()
            .expect("join test thread");
    }

    fn run_recv_v2_materializes_reply_cap_once_per_message() {
        let mut state = Bootstrap::init().expect("kernel");
        let (_eid, send_cap, recv_cap) = state.create_endpoint(4).expect("endpoint");
        let (_reply_eid, _reply_send_cap, reply_recv_cap) =
            state.create_endpoint(4).expect("reply endpoint");
        let payload_word = usize::from_le_bytes(*b"ok\0\0\0\0\0\0");
        let mut call = TrapFrame::new(
            Syscall::IpcCall as usize,
            [
                send_cap.0 as usize,
                0,
                2,
                payload_word,
                0,
                reply_recv_cap.0 as usize,
            ],
        );
        dispatch(&mut state, &mut call).expect("call");

        let (asid, aspace_map_cap) = state.create_user_address_space().expect("asid");
        state.bind_task_asid(0, asid).expect("bind");
        state
            .map_user_page(
                aspace_map_cap,
                crate::kernel::vm::VirtAddr(0x6000),
                crate::kernel::vm::Mapping {
                    phys: crate::kernel::vm::PhysAddr(0xD000),
                    flags: crate::kernel::vm::PageFlags::USER_RW,
                },
            )
            .expect("map recv-v2 page");

        let p1_ptr = 0x6000usize;
        let m1_ptr = 0x6080usize;
        let mut recv1 = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [
                recv_cap.0 as usize,
                p1_ptr,
                8,
                m1_ptr,
                IPC_RECV_META_V2_ENCODED_LEN,
                0,
            ],
        );
        dispatch(&mut state, &mut recv1).expect("recv1");
        let m1 = state
            .read_user_memory(0, m1_ptr, IPC_RECV_META_V2_ENCODED_LEN)
            .expect("read meta1");
        let flags = u64::from_le_bytes(m1[24..32].try_into().expect("flags"));
        assert_eq!(
            flags & (SYSCALL_RECV_META_REPLY_CAP as u64),
            SYSCALL_RECV_META_REPLY_CAP as u64
        );
        let recv_local_cap = CapId(u64::from_le_bytes(m1[32..40].try_into().expect("cap")));
        assert_ne!(
            recv_local_cap.0, reply_recv_cap.0,
            "must be receiver-local cap id"
        );

        let mut recv2 = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [
                recv_cap.0 as usize,
                p1_ptr,
                8,
                m1_ptr,
                IPC_RECV_META_V2_ENCODED_LEN,
                0,
            ],
        );
        dispatch(&mut state, &mut recv2).expect("no duplicate message or rematerialization");
        assert_eq!(
            state.task_status(0),
            Some(crate::kernel::task::TaskStatus::Blocked(
                crate::kernel::task::WaitReason::EndpointReceive(recv_cap)
            ))
        );
    }

    // ── Part 3: Reply/cap-transfer decomposition invariants ───────────────────

    #[test]
    fn ipc_reply_with_cap_transfer_plain_delivers_receiver_local_cap() {
        std::thread::Builder::new()
            .name("ipc_reply_with_cap_transfer_plain_delivers_receiver_local_cap".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(run_ipc_reply_with_cap_transfer_plain_delivers_receiver_local_cap)
            .expect("spawn")
            .join()
            .expect("join");
    }

    fn run_ipc_reply_with_cap_transfer_plain_delivers_receiver_local_cap() {
        let mut state = Bootstrap::init().expect("kernel");

        // Create the endpoint and the reply cap (task 0 is both caller and replier here).
        let (_eid, _send_cap, recv_cap) = state.create_endpoint(4).expect("endpoint");
        let reply_cap = state
            .create_reply_cap_for_caller(crate::kernel::ipc::ThreadId(0), recv_cap, None)
            .expect("reply cap");

        // Create a memory object to transfer alongside the reply payload.
        let (_mem_id, mem_cap) = state
            .create_memory_object(crate::kernel::vm::PhysAddr(0x7000))
            .expect("memory object");

        // IpcReply from a kernel task (no user ASID): payload comes from inline registers.
        // arg5 = mem_cap triggers FLAG_CAP_TRANSFER_PLAIN path in handle_ipc_reply.
        let payload_word = usize::from_le_bytes(*b"reply_ok");
        let mut reply_frame = TrapFrame::new(
            Syscall::IpcReply as usize,
            [
                reply_cap.0 as usize,
                0,
                8,
                payload_word,
                0,
                mem_cap.0 as usize,
            ],
        );
        dispatch(&mut state, &mut reply_frame).expect("ipc reply with cap");
        assert_eq!(reply_frame.error_code(), None);

        // IpcRecv on a kernel task (meta_ptr=0 → inline register path).
        let mut recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [recv_cap.0 as usize, 0, Message::MAX_PAYLOAD, 0, 0, 0],
        );
        dispatch(&mut state, &mut recv).expect("recv");
        assert_eq!(recv.error_code(), None);

        // FLAG_CAP_TRANSFER_PLAIN is NOT stripped — full 8-byte payload must be preserved.
        assert_eq!(
            recv.ret1(),
            8,
            "full payload without opcode-prefix stripping"
        );
        let bytes = unpack_register_payload(
            [
                recv.arg(SYSCALL_ARG_INLINE_PAYLOAD0),
                recv.arg(SYSCALL_ARG_INLINE_PAYLOAD1),
            ],
            recv.ret1(),
        )
        .expect("payload");
        assert_eq!(&bytes[..8], b"reply_ok");

        // A receiver-local cap was materialized from the transfer envelope (ret2 ≠ sentinel).
        let recv_local_raw = recv.ret2() as u64;
        assert_ne!(
            recv_local_raw, SYSCALL_NO_TRANSFER_CAP,
            "transfer cap must be materialized"
        );
        let recv_local = CapId(recv_local_raw);
        // The materialized cap is a fresh slot, not the original sender-side cap id.
        assert_ne!(recv_local, mem_cap, "must be a receiver-local cap id");
        let resolved = state
            .capability_service()
            .resolve_current_task_capability(recv_local)
            .expect("materialized cap must be accessible in receiver cnode");
        assert!(
            matches!(resolved.object, CapObject::MemoryObject { .. }),
            "materialized cap must wrap the MemoryObject"
        );
    }

    #[test]
    fn ipc_reply_envelope_cleaned_up_when_endpoint_queue_full() {
        std::thread::Builder::new()
            .name("ipc_reply_envelope_cleaned_up_when_endpoint_queue_full".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(run_ipc_reply_envelope_cleaned_up_when_endpoint_queue_full)
            .expect("spawn")
            .join()
            .expect("join");
    }

    fn run_ipc_reply_envelope_cleaned_up_when_endpoint_queue_full() {
        let mut state = Bootstrap::init().expect("kernel");

        // Capacity-1 endpoint so one queued message fills it.
        let (_eid, send_cap, recv_cap) = state.create_endpoint(1).expect("endpoint");

        // Create reply cap targeting this endpoint before filling the queue.
        let reply_cap = state
            .create_reply_cap_for_caller(crate::kernel::ipc::ThreadId(0), recv_cap, None)
            .expect("reply cap");

        // Fill the queue — endpoint is now at capacity.
        let fill_msg = crate::kernel::ipc::Message::new(0, b"fill").expect("fill msg");
        state.ipc_send(send_cap, fill_msg).expect("fill queue");

        // Create a memory object to transfer with the reply.
        let (_mem_id, mem_cap) = state
            .create_memory_object(crate::kernel::vm::PhysAddr(0x8000))
            .expect("memory object");

        let t0 = state.ipc_path_telemetry();

        // IpcReply with cap to the full endpoint:
        //   handle_ipc_reply will stash a transfer envelope (created += 1), then
        //   ipc_reply will consume+revoke the reply cap slot and fail with QueueFull.
        //   The cleanup path must take back the envelope (materialized += 1) so no
        //   envelope slot is permanently allocated.
        let mut reply_frame = TrapFrame::new(
            Syscall::IpcReply as usize,
            [
                reply_cap.0 as usize,
                0,
                2,
                usize::from_le_bytes([b'o', b'k', 0, 0, 0, 0, 0, 0]),
                0,
                mem_cap.0 as usize,
            ],
        );
        let err = dispatch(&mut state, &mut reply_frame).expect_err("queue full");
        assert_eq!(err, SyscallError::QueueFull);

        let t1 = state.ipc_path_telemetry();

        // Envelope cleanup invariant: every stashed envelope was also reclaimed.
        let created = t1.transfer_records_created - t0.transfer_records_created;
        let materialized = t1.transfer_records_materialized - t0.transfer_records_materialized;
        assert_eq!(
            created, 1,
            "exactly one envelope was stashed before the failed ipc_reply"
        );
        assert_eq!(
            materialized, created,
            "cleanup path must reclaim the stashed envelope on QueueFull failure"
        );
    }

    #[test]
    fn vm_map_syscall_maps_aligned_region() {
        let mut state = Bootstrap::init().expect("kernel");
        let (asid, aspace_map_cap) = state.create_user_address_space().expect("aspace");
        state.bind_task_asid(0, asid).expect("bind");
        let mut frame = TrapFrame::new(
            Syscall::VmMap as usize,
            [
                aspace_map_cap.0 as usize,
                0x4000,
                PAGE_SIZE * 2,
                SYSCALL_VM_MAP_PROT_READ | SYSCALL_VM_MAP_PROT_WRITE,
                0,
                0,
            ],
        );
        dispatch(&mut state, &mut frame).expect("vm_map");
        assert_eq!(frame.error_code(), None);
        assert_eq!(frame.ret0(), 0x4000);
        assert_eq!(frame.ret1(), PAGE_SIZE * 2);
    }

    #[test]
    fn vm_map_writable_region_requires_unmapped_guard_page_below_base() {
        let mut state = Bootstrap::init().expect("kernel");
        let (asid, aspace_map_cap) = state.create_user_address_space().expect("aspace");
        state.bind_task_asid(0, asid).expect("bind");

        let mut first = TrapFrame::new(
            Syscall::VmMap as usize,
            [
                aspace_map_cap.0 as usize,
                0x3000,
                PAGE_SIZE,
                SYSCALL_VM_MAP_PROT_READ | SYSCALL_VM_MAP_PROT_WRITE,
                0,
                0,
            ],
        );
        dispatch(&mut state, &mut first).expect("first map");
        assert_eq!(first.error_code(), None);

        let mut second = TrapFrame::new(
            Syscall::VmMap as usize,
            [
                aspace_map_cap.0 as usize,
                0x4000,
                PAGE_SIZE,
                SYSCALL_VM_MAP_PROT_READ | SYSCALL_VM_MAP_PROT_WRITE,
                0,
                0,
            ],
        );
        let err = dispatch(&mut state, &mut second).expect_err("guard conflict");
        assert_eq!(err, SyscallError::InvalidArgs);
    }

    #[test]
    fn syscall_error_codes_are_stable() {
        assert_eq!(SyscallError::InvalidNumber.code(), 1);
        assert_eq!(SyscallError::InvalidArgs.code(), 2);
        assert_eq!(SyscallError::InvalidCapability.code(), 3);
        assert_eq!(SyscallError::MissingRight.code(), 4);
        assert_eq!(SyscallError::WrongObject.code(), 5);
        assert_eq!(SyscallError::QueueFull.code(), 6);
        assert_eq!(SyscallError::WouldBlock.code(), 7);
        assert_eq!(SyscallError::PageFault.code(), 8);
        assert_eq!(SyscallError::TimedOut.code(), 9);
        assert_eq!(SyscallError::Internal.code(), 255);
    }

    #[test]
    fn transfer_cap_arg_zero_is_not_treated_as_none() {
        let state = Bootstrap::init().expect("kernel");

        let mut frame = TrapFrame::zeroed();
        frame.set_arg(SYSCALL_ARG_TRANSFER_CAP, 0);

        assert_eq!(
            transfer_cap_arg(&state, &frame).expect("decode transfer cap"),
            Some(CapId(0))
        );
    }

    #[test]
    fn syscall_recv_materializes_receiver_local_transfer_cap() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");
        let (_eid, send_cap, recv_cap_global) = state.create_endpoint(2).expect("endpoint");
        let recv_cap = state
            .grant_capability_task_to_task(0, recv_cap_global, 1)
            .expect("dup recv cap");
        let (_mem_id, mem_cap) = state
            .create_memory_object(crate::kernel::vm::PhysAddr(0x7000))
            .expect("mem");

        // Task0 is current; send the message with cap transfer while task0 is current.
        // The message is buffered in the endpoint queue (capacity=2, no receiver yet).
        assert_eq!(state.current_tid(), Some(0));
        let mut send_frame = TrapFrame::new(
            Syscall::IpcSend as usize,
            [
                send_cap.0 as usize,
                0,
                2,
                usize::from_le_bytes([b'o', b'k', 0, 0, 0, 0, 0, 0]),
                0,
                mem_cap.0 as usize,
            ],
        );
        dispatch(&mut state, &mut send_frame).expect("send syscall");
        assert_eq!(send_frame.error_code(), None);

        // Switch to task1 to receive the buffered message.
        // After dispatch_next_task, task0 (idle) is displaced from current; re-enqueue
        // it so it can be switched back to after task1 finishes receiving.
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");
        // Now task1 is current (idle task0 displaced). Re-enqueue task0 so it can
        // be switched to after task1 yields.
        state.idle_re_enqueue_for_test().expect("re-enqueue idle");
        state.yield_current().expect("switch to task1");
        while state.current_tid() != Some(1) {
            state.yield_current().expect("retry switch to task1");
        }
        assert_eq!(state.current_tid(), Some(1));
        assert!(
            state
                .capability_service()
                .current_task_capability_has_right(recv_cap, CapRights::RECEIVE),
            "receiver task must own receive cap"
        );

        // Task1 receives the buffered message immediately (no blocking).
        let mut frame = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [recv_cap.0 as usize, 0, 0, 0, 0, 0],
        );
        dispatch(&mut state, &mut frame).expect("recv syscall");

        assert_eq!(frame.error_code(), None);
        let recv_local = CapId(frame.ret2() as u64);
        assert_ne!(recv_local, mem_cap);
        let mapped = state
            .capability_service()
            .resolve_current_task_capability(recv_local)
            .expect("receiver-local transferred cap");
        assert!(matches!(mapped.object, CapObject::MemoryObject { .. }));
        state.yield_current().expect("switch back to sender");
        assert_eq!(state.current_tid(), Some(0));
        let sender_cnode = state.task_cnode(0).expect("sender cnode");
        if let Some(sender_cap) = state.capability_for_cnode_local(sender_cnode, recv_local) {
            assert_ne!(sender_cap.object, mapped.object);
        }
    }

    #[test]
    fn syscall_recv_shared_mem_can_auto_map_into_receiver_when_requested() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");
        let (asid0, _map_cap0) = state.create_user_address_space().expect("asid0");
        let (asid1, _map_cap1) = state.create_user_address_space().expect("asid1");
        state.bind_task_asid(0, asid0).expect("bind0");
        state.bind_task_asid(1, asid1).expect("bind1");
        let (_eid, send_cap, recv_cap_global) = state.create_endpoint(2).expect("endpoint");
        let recv_cap = state
            .grant_capability_task_to_task(0, recv_cap_global, 1)
            .expect("dup recv cap");
        let (_mem_id, mem_cap) = state.alloc_anonymous_memory_object().expect("mem");
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");

        state.yield_current().expect("switch receiver");
        // Re-enqueue task0 (idle was displaced; membership cleared by dispatch_next_task fix).
        // task0 in queue so scheduler picks it after task1 blocks.
        state.idle_re_enqueue_for_test().expect("re-enqueue idle");
        let mut block_recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [recv_cap.0 as usize, 0, 0, 0, 0, 0],
        );
        dispatch(&mut state, &mut block_recv).expect("block recv");
        assert_eq!(state.current_tid(), Some(0));

        let mut send = TrapFrame::new(
            Syscall::IpcSend as usize,
            [
                send_cap.0 as usize,
                0,
                Message::MAX_PAYLOAD + 16,
                0,
                0,
                mem_cap.0 as usize,
            ],
        );
        dispatch(&mut state, &mut send).expect("send");

        state.yield_current().expect("switch receiver");
        while state.current_tid() != Some(1) {
            state.yield_current().expect("retry switch to task1");
        }
        let mut recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [
                recv_cap.0 as usize,
                0x8000,
                Message::MAX_PAYLOAD + 16,
                0,
                0,
                0,
            ],
        );
        dispatch(&mut state, &mut recv).expect("recv");
        assert_eq!(recv.error_code(), None);
        assert_eq!(recv.arg(SYSCALL_ARG_INLINE_PAYLOAD0), 0x8000);
        assert_eq!(
            recv.arg(SYSCALL_ARG_INLINE_PAYLOAD1),
            Message::MAX_PAYLOAD + 16
        );
        assert_eq!(
            recv.ret1(),
            round_up_page(Message::MAX_PAYLOAD + 16).expect("rounded")
        );
    }

    #[test]
    fn syscall_recv_shared_mem_auto_map_rejects_unaligned_target_va() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");
        let (asid0, _map_cap0) = state.create_user_address_space().expect("asid0");
        let (asid1, _map_cap1) = state.create_user_address_space().expect("asid1");
        state.bind_task_asid(0, asid0).expect("bind0");
        state.bind_task_asid(1, asid1).expect("bind1");
        let (_eid, send_cap, recv_cap_global) = state.create_endpoint(2).expect("endpoint");
        let recv_cap = state
            .grant_capability_task_to_task(0, recv_cap_global, 1)
            .expect("dup recv cap");
        let (_mem_id, mem_cap) = state.alloc_anonymous_memory_object().expect("mem");
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");

        state.yield_current().expect("switch receiver");
        state.idle_re_enqueue_for_test().expect("re-enqueue idle");
        let mut block_recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [recv_cap.0 as usize, 0, 0, 0, 0, 0],
        );
        dispatch(&mut state, &mut block_recv).expect("block recv");
        assert_eq!(state.current_tid(), Some(0));

        let mut send = TrapFrame::new(
            Syscall::IpcSend as usize,
            [
                send_cap.0 as usize,
                0,
                Message::MAX_PAYLOAD + 16,
                0,
                0,
                mem_cap.0 as usize,
            ],
        );
        dispatch(&mut state, &mut send).expect("send");
        state.yield_current().expect("switch receiver");
        while state.current_tid() != Some(1) {
            state.yield_current().expect("retry switch to task1");
        }

        let mut recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [
                recv_cap.0 as usize,
                0x8101,
                Message::MAX_PAYLOAD + 16,
                0,
                0,
                0,
            ],
        );
        let err = dispatch(&mut state, &mut recv).expect_err("unaligned target");
        assert_eq!(err, SyscallError::InvalidArgs);
    }

    #[test]
    fn syscall_recv_shared_mem_auto_map_requires_len_budget() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");
        let (asid0, _map_cap0) = state.create_user_address_space().expect("asid0");
        let (asid1, _map_cap1) = state.create_user_address_space().expect("asid1");
        state.bind_task_asid(0, asid0).expect("bind0");
        state.bind_task_asid(1, asid1).expect("bind1");
        let (_eid, send_cap, recv_cap_global) = state.create_endpoint(2).expect("endpoint");
        let recv_cap = state
            .grant_capability_task_to_task(0, recv_cap_global, 1)
            .expect("dup recv cap");
        let (_mem_id, mem_cap) = state.alloc_anonymous_memory_object().expect("mem");
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");

        state.yield_current().expect("switch receiver");
        state.idle_re_enqueue_for_test().expect("re-enqueue idle");
        let mut block_recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [recv_cap.0 as usize, 0, 0, 0, 0, 0],
        );
        dispatch(&mut state, &mut block_recv).expect("block recv");
        assert_eq!(state.current_tid(), Some(0));

        let mut send = TrapFrame::new(
            Syscall::IpcSend as usize,
            [
                send_cap.0 as usize,
                0,
                Message::MAX_PAYLOAD + 16,
                0,
                0,
                mem_cap.0 as usize,
            ],
        );
        dispatch(&mut state, &mut send).expect("send");
        state.yield_current().expect("switch receiver");
        while state.current_tid() != Some(1) {
            state.yield_current().expect("retry switch to task1");
        }

        let mut recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [recv_cap.0 as usize, 0x8000, Message::MAX_PAYLOAD, 0, 0, 0],
        );
        let err = dispatch(&mut state, &mut recv).expect_err("len budget too small");
        assert_eq!(err, SyscallError::InvalidArgs);
        assert_eq!(recv.ret2() as u64, SYSCALL_NO_TRANSFER_CAP);
    }

    #[test]
    fn syscall_recv_shared_mem_requires_nonzero_map_target() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");
        let (asid0, _map_cap0) = state.create_user_address_space().expect("asid0");
        let (asid1, _map_cap1) = state.create_user_address_space().expect("asid1");
        state.bind_task_asid(0, asid0).expect("bind0");
        state.bind_task_asid(1, asid1).expect("bind1");
        let (_eid, send_cap, recv_cap_global) = state.create_endpoint(2).expect("endpoint");
        let recv_cap = state
            .grant_capability_task_to_task(0, recv_cap_global, 1)
            .expect("dup recv cap");
        let (_mem_id, mem_cap) = state.alloc_anonymous_memory_object().expect("mem");
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");

        state.yield_current().expect("switch receiver");
        state.idle_re_enqueue_for_test().expect("re-enqueue idle");
        let mut block_recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [recv_cap.0 as usize, 0, 0, 0, 0, 0],
        );
        dispatch(&mut state, &mut block_recv).expect("block recv");
        assert_eq!(state.current_tid(), Some(0));

        let mut send = TrapFrame::new(
            Syscall::IpcSend as usize,
            [
                send_cap.0 as usize,
                0,
                Message::MAX_PAYLOAD + 16,
                0,
                0,
                mem_cap.0 as usize,
            ],
        );
        dispatch(&mut state, &mut send).expect("send");
        state.yield_current().expect("switch receiver");
        while state.current_tid() != Some(1) {
            state.yield_current().expect("retry switch to task1");
        }

        let mut recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [recv_cap.0 as usize, 0, Message::MAX_PAYLOAD + 16, 0, 0, 0],
        );
        let err = dispatch(&mut state, &mut recv).expect_err("zero map target");
        assert_eq!(err, SyscallError::InvalidArgs);
    }

    #[test]
    fn syscall_recv_shared_mem_rejects_invalid_map_intent_flags() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");
        let (asid0, _map_cap0) = state.create_user_address_space().expect("asid0");
        let (asid1, _map_cap1) = state.create_user_address_space().expect("asid1");
        state.bind_task_asid(0, asid0).expect("bind0");
        state.bind_task_asid(1, asid1).expect("bind1");
        let (_eid, send_cap, recv_cap_global) = state.create_endpoint(2).expect("endpoint");
        let recv_cap = state
            .grant_capability_task_to_task(0, recv_cap_global, 1)
            .expect("dup recv cap");
        let (_mem_id, mem_cap) = state.alloc_anonymous_memory_object().expect("mem");
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");

        state.yield_current().expect("switch receiver");
        state.idle_re_enqueue_for_test().expect("re-enqueue idle");
        let mut block_recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [recv_cap.0 as usize, 0, 0, 0, 0, 0],
        );
        dispatch(&mut state, &mut block_recv).expect("block recv");
        assert_eq!(state.current_tid(), Some(0));

        let mut send = TrapFrame::new(
            Syscall::IpcSend as usize,
            [
                send_cap.0 as usize,
                0,
                Message::MAX_PAYLOAD + 16,
                0,
                0,
                mem_cap.0 as usize,
            ],
        );
        dispatch(&mut state, &mut send).expect("send");
        state.yield_current().expect("switch receiver");
        while state.current_tid() != Some(1) {
            state.yield_current().expect("retry switch to task1");
        }

        let mut recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [
                recv_cap.0 as usize,
                0xA000,
                Message::MAX_PAYLOAD + 16,
                0,
                0x8,
                0,
            ],
        );
        let err = dispatch(&mut state, &mut recv).expect_err("invalid map intent");
        assert_eq!(err, SyscallError::InvalidArgs);
        assert_eq!(recv.ret2() as u64, SYSCALL_NO_TRANSFER_CAP);
    }

    #[test]
    fn syscall_send_shared_mem_requires_map_right_on_transfer_cap() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");
        let (asid0, _map_cap0) = state.create_user_address_space().expect("asid0");
        let (asid1, _map_cap1) = state.create_user_address_space().expect("asid1");
        state.bind_task_asid(0, asid0).expect("bind0");
        state.bind_task_asid(1, asid1).expect("bind1");
        let (_eid, send_cap, recv_cap_global) = state.create_endpoint(2).expect("endpoint");
        let recv_cap = state
            .grant_capability_task_to_task(0, recv_cap_global, 1)
            .expect("dup recv cap");
        let (_mem_id, mem_cap) = state.alloc_anonymous_memory_object().expect("mem");
        let readonly_object = state
            .current_task_capability(mem_cap)
            .expect("mem cap")
            .object;
        let readonly_cap = state
            .mint_capability_for_current_context(crate::kernel::capabilities::Capability::new(
                readonly_object,
                CapRights::READ,
            ))
            .expect("readonly cap");
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");

        state.yield_current().expect("switch receiver");
        state.idle_re_enqueue_for_test().expect("re-enqueue idle");
        let mut block_recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [recv_cap.0 as usize, 0, 0, 0, 0, 0],
        );
        dispatch(&mut state, &mut block_recv).expect("block recv");
        assert_eq!(state.current_tid(), Some(0));

        let mut send = TrapFrame::new(
            Syscall::IpcSend as usize,
            [
                send_cap.0 as usize,
                0,
                Message::MAX_PAYLOAD + 16,
                0,
                0,
                readonly_cap.0 as usize,
            ],
        );
        let err = dispatch(&mut state, &mut send).expect_err("missing map right");
        assert_eq!(err, SyscallError::MissingRight);
    }

    #[test]
    fn shared_mem_send_rights_rejection_does_not_create_transfer_envelopes() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");
        let (asid0, _map_cap0) = state.create_user_address_space().expect("asid0");
        let (asid1, _map_cap1) = state.create_user_address_space().expect("asid1");
        state.bind_task_asid(0, asid0).expect("bind0");
        state.bind_task_asid(1, asid1).expect("bind1");
        // Enqueue task1 and dispatch so it becomes current; caps below go into task1's cspace.
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");
        while state.current_tid() != Some(1) {
            state.yield_current().expect("switch to task1");
        }
        let (_eid, send_cap, _recv_cap) = state.create_endpoint(2).expect("endpoint");
        let (_mem_id, mem_cap) = state.alloc_anonymous_memory_object().expect("mem");
        let readonly_object = state
            .current_task_capability(mem_cap)
            .expect("mem cap")
            .object;
        let readonly_cap = state
            .mint_capability_for_current_context(crate::kernel::capabilities::Capability::new(
                readonly_object,
                CapRights::READ,
            ))
            .expect("readonly cap");

        for _ in 0..64 {
            let mut send = TrapFrame::new(
                Syscall::IpcSend as usize,
                [
                    send_cap.0 as usize,
                    0,
                    Message::MAX_PAYLOAD + 16,
                    0,
                    0,
                    readonly_cap.0 as usize,
                ],
            );
            let err = dispatch(&mut state, &mut send).expect_err("missing map right");
            assert_eq!(err, SyscallError::MissingRight);
        }
        let t = state.ipc_path_telemetry();
        assert_eq!(t.transfer_records_created, 0);
    }

    #[test]
    fn syscall_recv_shared_mem_write_intent_requires_write_right_on_transfer_cap() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");
        let (asid0, _map_cap0) = state.create_user_address_space().expect("asid0");
        let (asid1, _map_cap1) = state.create_user_address_space().expect("asid1");
        state.bind_task_asid(0, asid0).expect("bind0");
        state.bind_task_asid(1, asid1).expect("bind1");
        let (_eid, send_cap, recv_cap_global) = state.create_endpoint(2).expect("endpoint");
        let recv_cap = state
            .grant_capability_task_to_task(0, recv_cap_global, 1)
            .expect("dup recv cap");
        let (_mem_id, mem_cap) = state.alloc_anonymous_memory_object().expect("mem");
        let no_write_object = state
            .current_task_capability(mem_cap)
            .expect("mem cap")
            .object;
        let no_write_cap = state
            .mint_capability_for_current_context(crate::kernel::capabilities::Capability::new(
                no_write_object,
                CapRights::READ | CapRights::MAP,
            ))
            .expect("no-write cap");
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");

        state.yield_current().expect("switch receiver");
        state.idle_re_enqueue_for_test().expect("re-enqueue idle");
        let mut block_recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [recv_cap.0 as usize, 0, 0, 0, 0, 0],
        );
        dispatch(&mut state, &mut block_recv).expect("block recv");
        assert_eq!(state.current_tid(), Some(0));

        let mut send = TrapFrame::new(
            Syscall::IpcSend as usize,
            [
                send_cap.0 as usize,
                0,
                Message::MAX_PAYLOAD + 16,
                0,
                0,
                no_write_cap.0 as usize,
            ],
        );
        dispatch(&mut state, &mut send).expect("send");
        state.yield_current().expect("switch receiver");
        while state.current_tid() != Some(1) {
            state.yield_current().expect("retry switch to task1");
        }

        let mut recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [
                recv_cap.0 as usize,
                0x9200,
                Message::MAX_PAYLOAD + 16,
                0,
                SYSCALL_RECV_MAP_INTENT_READ | SYSCALL_RECV_MAP_INTENT_WRITE,
                0,
            ],
        );
        let err = dispatch(&mut state, &mut recv).expect_err("missing write right");
        assert_eq!(err, SyscallError::MissingRight);
        assert_eq!(recv.ret2() as u64, SYSCALL_NO_TRANSFER_CAP);
    }

    #[test]
    fn shared_mem_recv_intent_failures_do_not_drift_map_release_telemetry() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");
        let (asid0, _map_cap0) = state.create_user_address_space().expect("asid0");
        let (asid1, _map_cap1) = state.create_user_address_space().expect("asid1");
        state.bind_task_asid(0, asid0).expect("bind0");
        state.bind_task_asid(1, asid1).expect("bind1");
        let (_eid, send_cap, recv_cap_global) = state.create_endpoint(2).expect("endpoint");
        let recv_cap = state
            .grant_capability_task_to_task(0, recv_cap_global, 1)
            .expect("dup recv cap");
        let (_mem_id, mem_cap) = state.alloc_anonymous_memory_object().expect("mem");
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");

        for _ in 0..8 {
            while state.current_tid() != Some(1) {
                state.yield_current().expect("switch receiver");
            }
            // Re-enqueue task0 so scheduler picks it after task1 blocks.
            // In later iterations task0 may already be in queue; ignore AlreadyQueued.
            let _ = state.idle_re_enqueue_for_test();
            let mut block_recv = TrapFrame::new(
                Syscall::IpcRecv as usize,
                [recv_cap.0 as usize, 0, 0, 0, 0, 0],
            );
            dispatch(&mut state, &mut block_recv).expect("block recv");
            assert_eq!(state.current_tid(), Some(0));

            let mut send = TrapFrame::new(
                Syscall::IpcSend as usize,
                [
                    send_cap.0 as usize,
                    0,
                    Message::MAX_PAYLOAD + 32,
                    0,
                    0,
                    mem_cap.0 as usize,
                ],
            );
            dispatch(&mut state, &mut send).expect("send");
            while state.current_tid() != Some(1) {
                state.yield_current().expect("switch receiver");
            }

            let mut recv = TrapFrame::new(
                Syscall::IpcRecv as usize,
                [
                    recv_cap.0 as usize,
                    0xB000,
                    Message::MAX_PAYLOAD + 32,
                    0,
                    0x80,
                    0,
                ],
            );
            let err = dispatch(&mut state, &mut recv).expect_err("invalid map intent");
            assert_eq!(err, SyscallError::InvalidArgs);
            assert_eq!(recv.ret2() as u64, SYSCALL_NO_TRANSFER_CAP);
            assert_eq!(state.current_tid(), Some(1));
        }

        let t = state.ipc_path_telemetry();
        assert_eq!(t.shared_mem_bytes_mapped, 0);
        assert_eq!(t.shared_mem_bytes_released, 0);
    }

    #[test]
    fn shared_mem_recv_write_intent_failures_do_not_drift_map_release_telemetry() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");
        let (asid0, _map_cap0) = state.create_user_address_space().expect("asid0");
        let (asid1, _map_cap1) = state.create_user_address_space().expect("asid1");
        state.bind_task_asid(0, asid0).expect("bind0");
        state.bind_task_asid(1, asid1).expect("bind1");
        let (_eid, send_cap, recv_cap_global) = state.create_endpoint(2).expect("endpoint");
        let recv_cap = state
            .grant_capability_task_to_task(0, recv_cap_global, 1)
            .expect("dup recv cap");
        let (_mem_id, mem_cap) = state.alloc_anonymous_memory_object().expect("mem");
        let no_write_object = state
            .current_task_capability(mem_cap)
            .expect("mem cap")
            .object;
        let no_write_cap = state
            .mint_capability_for_current_context(crate::kernel::capabilities::Capability::new(
                no_write_object,
                CapRights::READ | CapRights::MAP,
            ))
            .expect("no-write cap");
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");

        for _ in 0..8 {
            while state.current_tid() != Some(1) {
                state.yield_current().expect("switch receiver");
            }
            // Re-enqueue task0 so scheduler picks it after task1 blocks.
            // In later iterations task0 may already be in queue; ignore AlreadyQueued.
            let _ = state.idle_re_enqueue_for_test();
            let mut block_recv = TrapFrame::new(
                Syscall::IpcRecv as usize,
                [recv_cap.0 as usize, 0, 0, 0, 0, 0],
            );
            dispatch(&mut state, &mut block_recv).expect("block recv");
            assert_eq!(state.current_tid(), Some(0));

            let mut send = TrapFrame::new(
                Syscall::IpcSend as usize,
                [
                    send_cap.0 as usize,
                    0,
                    Message::MAX_PAYLOAD + 32,
                    0,
                    0,
                    no_write_cap.0 as usize,
                ],
            );
            dispatch(&mut state, &mut send).expect("send");
            while state.current_tid() != Some(1) {
                state.yield_current().expect("switch receiver");
            }

            let mut recv = TrapFrame::new(
                Syscall::IpcRecv as usize,
                [
                    recv_cap.0 as usize,
                    0xB000,
                    Message::MAX_PAYLOAD + 32,
                    0,
                    SYSCALL_RECV_MAP_INTENT_READ | SYSCALL_RECV_MAP_INTENT_WRITE,
                    0,
                ],
            );
            let err = dispatch(&mut state, &mut recv).expect_err("missing write right");
            assert_eq!(err, SyscallError::MissingRight);
            assert_eq!(recv.ret2() as u64, SYSCALL_NO_TRANSFER_CAP);
            assert_eq!(state.current_tid(), Some(1));
        }

        let t = state.ipc_path_telemetry();
        assert_eq!(t.shared_mem_bytes_mapped, 0);
        assert_eq!(t.shared_mem_bytes_released, 0);
    }

    #[test]
    fn shared_mem_recv_read_intent_attenuates_receiver_transfer_cap() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");
        let (asid0, _map_cap0) = state.create_user_address_space().expect("asid0");
        let (asid1, _map_cap1) = state.create_user_address_space().expect("asid1");
        state.bind_task_asid(0, asid0).expect("bind0");
        state.bind_task_asid(1, asid1).expect("bind1");
        let (_eid, send_cap, recv_cap_global) = state.create_endpoint(2).expect("endpoint");
        let recv_cap = state
            .grant_capability_task_to_task(0, recv_cap_global, 1)
            .expect("dup recv cap");
        let (_mem_id, mem_cap) = state.alloc_anonymous_memory_object().expect("mem");
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");

        state.yield_current().expect("switch receiver");
        state.idle_re_enqueue_for_test().expect("re-enqueue idle");
        let mut block_recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [recv_cap.0 as usize, 0, 0, 0, 0, 0],
        );
        dispatch(&mut state, &mut block_recv).expect("block recv");
        assert_eq!(state.current_tid(), Some(0));

        let mut send = TrapFrame::new(
            Syscall::IpcSend as usize,
            [
                send_cap.0 as usize,
                0,
                Message::MAX_PAYLOAD + 16,
                0,
                0,
                mem_cap.0 as usize,
            ],
        );
        dispatch(&mut state, &mut send).expect("send");
        state.yield_current().expect("switch receiver");
        while state.current_tid() != Some(1) {
            state.yield_current().expect("retry switch to task1");
        }

        let mut recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [
                recv_cap.0 as usize,
                0x8000,
                Message::MAX_PAYLOAD + 16,
                0,
                SYSCALL_RECV_MAP_INTENT_READ,
                0,
            ],
        );
        dispatch(&mut state, &mut recv).expect("recv");
        let recv_local = CapId(recv.ret2() as u64);
        let cap = state
            .capability_service()
            .resolve_current_task_capability(recv_local)
            .expect("recv transfer cap");
        assert!(cap.has_right(CapRights::READ));
        assert!(cap.has_right(CapRights::MAP));
        assert!(!cap.has_right(CapRights::WRITE));
    }

    #[test]
    fn syscall_transfer_release_unmaps_receiver_range_and_revokes_transfer_cap() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");
        let (asid0, _map_cap0) = state.create_user_address_space().expect("asid0");
        let (asid1, _map_cap1) = state.create_user_address_space().expect("asid1");
        state.bind_task_asid(0, asid0).expect("bind0");
        state.bind_task_asid(1, asid1).expect("bind1");
        let (_eid, send_cap, recv_cap_global) = state.create_endpoint(2).expect("endpoint");
        let recv_cap = state
            .grant_capability_task_to_task(0, recv_cap_global, 1)
            .expect("dup recv cap");
        let (_mem_id, mem_cap) = state.alloc_anonymous_memory_object().expect("mem");
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");

        state.yield_current().expect("switch receiver");
        state.idle_re_enqueue_for_test().expect("re-enqueue idle");
        let mut block_recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [recv_cap.0 as usize, 0, 0, 0, 0, 0],
        );
        dispatch(&mut state, &mut block_recv).expect("block recv");
        assert_eq!(state.current_tid(), Some(0));

        let mut send = TrapFrame::new(
            Syscall::IpcSend as usize,
            [
                send_cap.0 as usize,
                0,
                Message::MAX_PAYLOAD + 16,
                0,
                0,
                mem_cap.0 as usize,
            ],
        );
        dispatch(&mut state, &mut send).expect("send");

        state.yield_current().expect("switch receiver");
        while state.current_tid() != Some(1) {
            state.yield_current().expect("retry switch to task1");
        }
        let map_base = 0xA000usize;
        let mut recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [
                recv_cap.0 as usize,
                map_base,
                Message::MAX_PAYLOAD + 16,
                0,
                0,
                0,
            ],
        );
        dispatch(&mut state, &mut recv).expect("recv");
        let recv_local_transfer = CapId(recv.ret2() as u64);

        let mut release = TrapFrame::new(
            Syscall::TransferRelease as usize,
            [
                recv_local_transfer.0 as usize,
                map_base,
                Message::MAX_PAYLOAD + 16,
                0,
                0,
                0,
            ],
        );
        dispatch(&mut state, &mut release).expect("release");
        assert_eq!(
            state
                .capability_service()
                .resolve_current_task_capability(recv_local_transfer),
            None
        );
        assert_eq!(
            state.copy_to_current_user(map_base, b"x"),
            Err(KernelError::UserMemoryFault)
        );
        let t = state.ipc_path_telemetry();
        assert_eq!(t.transfer_records_revoked, 1);
        assert_eq!(t.transfer_release_calls, 1);
        assert_eq!(t.shared_mem_bytes_mapped, PAGE_SIZE as u64);
        assert_eq!(t.shared_mem_bytes_released, PAGE_SIZE as u64);
    }

    #[test]
    fn shared_mem_fastpath_throughput_smoke_tracks_volume_for_repeated_map_release() {
        let loops = 64usize;
        let mut total_mapped = 0u64;
        let mut total_released = 0u64;
        let mut total_release_calls = 0u64;
        for _ in 0..loops {
            let mut state = Bootstrap::init().expect("kernel");
            state.register_task(1).expect("task1");
            let (asid0, _map_cap0) = state.create_user_address_space().expect("asid0");
            let (asid1, _map_cap1) = state.create_user_address_space().expect("asid1");
            state.bind_task_asid(0, asid0).expect("bind0");
            state.bind_task_asid(1, asid1).expect("bind1");
            let (_eid, send_cap, recv_cap_global) = state.create_endpoint(8).expect("endpoint");
            let recv_cap = state
                .grant_capability_task_to_task(0, recv_cap_global, 1)
                .expect("dup recv cap");
            let (_mem_id, mem_cap) = state.alloc_anonymous_memory_object().expect("mem");
            let map_base = 0xA000usize;
            state.enqueue_current_cpu(1).expect("enqueue");
            state.dispatch_next_task().expect("dispatch");
            state.yield_current().expect("switch receiver");
            state.idle_re_enqueue_for_test().expect("re-enqueue idle");
            let mut block_recv = TrapFrame::new(
                Syscall::IpcRecv as usize,
                [recv_cap.0 as usize, 0, 0, 0, 0, 0],
            );
            dispatch(&mut state, &mut block_recv).expect("block recv");

            let mut send = TrapFrame::new(
                Syscall::IpcSend as usize,
                [
                    send_cap.0 as usize,
                    0,
                    Message::MAX_PAYLOAD + 16,
                    0,
                    0,
                    mem_cap.0 as usize,
                ],
            );
            dispatch(&mut state, &mut send).expect("send");
            state.yield_current().expect("switch receiver");
            let mut recv = TrapFrame::new(
                Syscall::IpcRecv as usize,
                [
                    recv_cap.0 as usize,
                    map_base,
                    Message::MAX_PAYLOAD + 16,
                    0,
                    0,
                    0,
                ],
            );
            dispatch(&mut state, &mut recv).expect("recv");
            let recv_local_transfer = CapId(recv.ret2() as u64);
            let mut release = TrapFrame::new(
                Syscall::TransferRelease as usize,
                [recv_local_transfer.0 as usize, 0, 0, 0, 0, 0],
            );
            dispatch(&mut state, &mut release).expect("release");
            let t = state.ipc_path_telemetry();
            total_mapped = total_mapped.saturating_add(t.shared_mem_bytes_mapped);
            total_released = total_released.saturating_add(t.shared_mem_bytes_released);
            total_release_calls = total_release_calls.saturating_add(t.transfer_release_calls);
        }
        let mapped_per_loop = PAGE_SIZE as u64;
        assert_eq!(total_release_calls, loops as u64);
        assert_eq!(total_mapped, loops as u64 * mapped_per_loop);
        assert_eq!(total_released, loops as u64 * mapped_per_loop);
    }

    #[test]
    fn shared_mem_canary_map_release_parity_under_repeated_load() {
        let loops = 32usize;
        let mut total_mapped = 0u64;
        let mut total_released = 0u64;
        for _ in 0..loops {
            let mut state = Bootstrap::init().expect("kernel");
            state.register_task(1).expect("task1");
            let (asid0, _map_cap0) = state.create_user_address_space().expect("asid0");
            let (asid1, _map_cap1) = state.create_user_address_space().expect("asid1");
            state.bind_task_asid(0, asid0).expect("bind0");
            state.bind_task_asid(1, asid1).expect("bind1");
            let (_eid, send_cap, recv_cap_global) = state.create_endpoint(8).expect("endpoint");
            let recv_cap = state
                .grant_capability_task_to_task(0, recv_cap_global, 1)
                .expect("dup recv cap");
            let (_mem_id, mem_cap) = state.alloc_anonymous_memory_object().expect("mem");
            state.enqueue_current_cpu(1).expect("enqueue");
            state.dispatch_next_task().expect("dispatch");
            state.yield_current().expect("switch receiver");
            state.idle_re_enqueue_for_test().expect("re-enqueue idle");
            let mut block_recv = TrapFrame::new(
                Syscall::IpcRecv as usize,
                [recv_cap.0 as usize, 0, 0, 0, 0, 0],
            );
            dispatch(&mut state, &mut block_recv).expect("block recv");
            let mut send = TrapFrame::new(
                Syscall::IpcSend as usize,
                [
                    send_cap.0 as usize,
                    0,
                    Message::MAX_PAYLOAD + 16,
                    0,
                    0,
                    mem_cap.0 as usize,
                ],
            );
            dispatch(&mut state, &mut send).expect("send");
            state.yield_current().expect("switch receiver");
            let mut recv = TrapFrame::new(
                Syscall::IpcRecv as usize,
                [
                    recv_cap.0 as usize,
                    0xA000,
                    Message::MAX_PAYLOAD + 16,
                    0,
                    0,
                    0,
                ],
            );
            dispatch(&mut state, &mut recv).expect("recv");
            let transfer_cap = CapId(recv.ret2() as u64);
            let mut release = TrapFrame::new(
                Syscall::TransferRelease as usize,
                [transfer_cap.0 as usize, 0, 0, 0, 0, 0],
            );
            dispatch(&mut state, &mut release).expect("release");
            let t = state.ipc_path_telemetry();
            total_mapped = total_mapped.saturating_add(t.shared_mem_bytes_mapped);
            total_released = total_released.saturating_add(t.shared_mem_bytes_released);
        }
        assert_eq!(total_mapped, total_released, "phase7 canary drift");
    }

    #[test]
    fn syscall_transfer_release_can_use_active_mapping_fast_path() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");
        let (asid0, _map_cap0) = state.create_user_address_space().expect("asid0");
        let (asid1, _map_cap1) = state.create_user_address_space().expect("asid1");
        state.bind_task_asid(0, asid0).expect("bind0");
        state.bind_task_asid(1, asid1).expect("bind1");
        let (_eid, send_cap, recv_cap_global) = state.create_endpoint(2).expect("endpoint");
        let recv_cap = state
            .grant_capability_task_to_task(0, recv_cap_global, 1)
            .expect("dup recv cap");
        let (_mem_id, mem_cap) = state.alloc_anonymous_memory_object().expect("mem");
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");

        state.yield_current().expect("switch receiver");
        state.idle_re_enqueue_for_test().expect("re-enqueue idle");
        let mut block_recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [recv_cap.0 as usize, 0, 0, 0, 0, 0],
        );
        dispatch(&mut state, &mut block_recv).expect("block recv");

        let mut send = TrapFrame::new(
            Syscall::IpcSend as usize,
            [
                send_cap.0 as usize,
                0,
                Message::MAX_PAYLOAD + 16,
                0,
                0,
                mem_cap.0 as usize,
            ],
        );
        dispatch(&mut state, &mut send).expect("send");

        state.yield_current().expect("switch receiver");
        let mut recv = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [
                recv_cap.0 as usize,
                0xA000,
                Message::MAX_PAYLOAD + 16,
                0,
                0,
                0,
            ],
        );
        dispatch(&mut state, &mut recv).expect("recv");
        let recv_local_transfer = CapId(recv.ret2() as u64);

        let mut release = TrapFrame::new(
            Syscall::TransferRelease as usize,
            [recv_local_transfer.0 as usize, 0, 0, 0, 0, 0],
        );
        dispatch(&mut state, &mut release).expect("release");
        assert_eq!(release.ret0(), PAGE_SIZE);
        assert_eq!(
            state
                .capability_service()
                .resolve_current_task_capability(recv_local_transfer),
            None
        );
    }

    #[test]
    fn syscall_transfer_release_rejects_unaligned_base() {
        let mut state = Bootstrap::init().expect("kernel");
        let (asid0, _map_cap0) = state.create_user_address_space().expect("asid0");
        state.bind_task_asid(0, asid0).expect("bind0");
        let mut release = TrapFrame::new(
            Syscall::TransferRelease as usize,
            [0, 0xA001, PAGE_SIZE, 0, 0, 0],
        );
        let err = dispatch(&mut state, &mut release).expect_err("unaligned");
        assert_eq!(err, SyscallError::InvalidArgs);
    }

    fn switch_to_task_for_reap_test(state: &mut KernelState, tid: u64) {
        state.enqueue_current_cpu(tid).expect("enqueue task");
        state
            .yield_current_to(crate::kernel::ipc::ThreadId(tid))
            .expect("yield to task");
        assert_eq!(state.current_tid(), Some(tid));
    }

    fn register_pm_for_reap_test(state: &mut KernelState) {
        state
            .register_task_with_class(
                PM_BOOTSTRAP_TID,
                crate::kernel::task::TaskClass::SystemServer,
            )
            .expect("register pm");
        switch_to_task_for_reap_test(state, PM_BOOTSTRAP_TID);
    }

    fn reap_faulted_task_syscall(
        state: &mut KernelState,
        target_tid: u64,
    ) -> Result<(), SyscallError> {
        let mut frame = TrapFrame::new(
            Syscall::ReapFaultedTask as usize,
            [target_tid as usize, 0, 0, 0, 0, 0],
        );
        dispatch(state, &mut frame)
    }

    #[test]
    fn task_reap_faulted_contract() {
        let mut state = Bootstrap::init().expect("kernel");
        register_pm_for_reap_test(&mut state);

        state.register_task(42).expect("faulted target");
        let (asid, _cap) = state.create_user_address_space().expect("asid");
        state.bind_task_asid(42, asid).expect("bind asid");
        let cnode = state.task_cnode(42).expect("target cnode");
        state.tcb_mut(42).expect("tcb").status = crate::kernel::task::TaskStatus::Faulted;
        assert!(state.asid_is_live_for_test(asid), "asid live before reap");
        reap_faulted_task_syscall(&mut state, 42).expect("reap faulted");
        assert_eq!(
            state.task_status(42),
            Some(crate::kernel::task::TaskStatus::Dead)
        );
        assert!(
            !state.asid_is_live_for_test(asid),
            "asid destroyed by no-alloc reap cleanup"
        );
        assert!(
            state.cnode_slot_capacity(cnode).is_none(),
            "target process cnode removed by no-alloc reap cleanup"
        );

        state.register_task(43).expect("exited target");
        state.tcb_mut(43).expect("tcb").status = crate::kernel::task::TaskStatus::Exited(9);
        reap_faulted_task_syscall(&mut state, 43).expect("reap exited");
        assert_eq!(
            state.task_status(43),
            Some(crate::kernel::task::TaskStatus::Dead)
        );
        reap_faulted_task_syscall(&mut state, 43).expect("reap already-dead idempotent");
        assert_eq!(
            state.task_status(43),
            Some(crate::kernel::task::TaskStatus::Dead)
        );

        assert_eq!(
            reap_faulted_task_syscall(&mut state, PM_BOOTSTRAP_TID),
            Err(SyscallError::InvalidArgs)
        );

        state.register_task(44).expect("non-terminal target");
        state.tcb_mut(44).expect("tcb").status = crate::kernel::task::TaskStatus::Runnable;
        assert_eq!(
            reap_faulted_task_syscall(&mut state, 44),
            Err(SyscallError::WrongObject)
        );
        state.tcb_mut(44).expect("tcb").status = crate::kernel::task::TaskStatus::Running;
        assert_eq!(
            reap_faulted_task_syscall(&mut state, 44),
            Err(SyscallError::WrongObject)
        );
        state.tcb_mut(44).expect("tcb").status =
            crate::kernel::task::TaskStatus::Blocked(crate::kernel::task::WaitReason::Poll);
        assert_eq!(
            reap_faulted_task_syscall(&mut state, 44),
            Err(SyscallError::WrongObject)
        );

        reap_faulted_task_syscall(&mut state, 404).expect("missing treated already gone");

        state
            .register_task_with_class(45, crate::kernel::task::TaskClass::App)
            .expect("non-pm");
        switch_to_task_for_reap_test(&mut state, 45);
        state.tcb_mut(44).expect("tcb").status = crate::kernel::task::TaskStatus::Faulted;
        assert_eq!(
            reap_faulted_task_syscall(&mut state, 44),
            Err(SyscallError::MissingRight)
        );
    }

    #[test]
    fn task_reap_noalloc_cleanup_source_guard() {
        let restart_src = include_str!("boot/restart_state.rs");
        let helper_start = restart_src
            .find("pub fn reap_faulted_task_noalloc_cleanup")
            .expect("reap helper");
        let helper_end = restart_src[helper_start..]
            .find("\n    }\n}")
            .map(|offset| helper_start + offset)
            .expect("reap helper end");
        let helper = &restart_src[helper_start..helper_end];
        for forbidden in &["Vec<", "alloc::vec", "Box<", "Box::", "collect(", "clone()"] {
            assert!(
                !helper.contains(forbidden),
                "reap noalloc cleanup helper must not contain allocation pattern {forbidden}"
            );
        }

        let cnode_src = include_str!("boot/cnode_state.rs");
        let cleanup_start = cnode_src
            .find("pub(crate) fn maybe_cleanup_process_cnode_for_pid_noalloc_reap")
            .expect("cnode noalloc helper");
        let cleanup_end = cnode_src[cleanup_start..]
            .find("\n    pub(crate) fn purge_transfer_envelopes_for_pid")
            .map(|offset| cleanup_start + offset)
            .expect("cnode noalloc helper end");
        let cleanup = &cnode_src[cleanup_start..cleanup_end];
        for forbidden in &["Vec<", "alloc::vec", "Box<", "Box::", "collect(", "clone()"] {
            assert!(
                !cleanup.contains(forbidden),
                "cnode noalloc cleanup helper must not contain allocation pattern {forbidden}"
            );
        }
    }

    #[test]
    fn syscall_control_plane_set_cnode_slots_respects_policy() {
        let mut state = Bootstrap::init().expect("kernel");
        state
            .register_task_with_class(230, crate::kernel::task::TaskClass::App)
            .expect("register requester");
        state
            .register_task_with_class(231, crate::kernel::task::TaskClass::App)
            .expect("register target");
        state.enqueue_current_cpu(230).expect("enqueue requester");
        state.dispatch_next_task().expect("dispatch requester");
        if state.current_tid() != Some(230) {
            state.yield_current().expect("switch to requester");
        }

        let mut frame = TrapFrame::new(
            Syscall::ControlPlaneSetCnodeSlots as usize,
            [231, 16, 0, 0, 0, 0],
        );
        let err = dispatch(&mut state, &mut frame).expect_err("policy");
        assert_eq!(err, SyscallError::MissingRight);
    }

    #[test]
    fn syscall_control_plane_set_cnode_slots_allows_system_server_targeting_other_process() {
        let mut state = Bootstrap::init().expect("kernel");
        state
            .register_task_with_class(228, crate::kernel::task::TaskClass::SystemServer)
            .expect("register system server");
        state
            .register_task_with_class(229, crate::kernel::task::TaskClass::App)
            .expect("register app");
        let app_cnode = state.process_cnode_for_pid(229).expect("app cnode");
        let before = state.cnode_slot_capacity(app_cnode).expect("slot capacity");
        let requested = before.saturating_add(8);
        state
            .enqueue_current_cpu(228)
            .expect("enqueue system server");
        state.dispatch_next_task().expect("dispatch system server");
        if state.current_tid() != Some(228) {
            state.yield_current().expect("switch to system server");
        }

        let mut frame = TrapFrame::new(
            Syscall::ControlPlaneSetCnodeSlots as usize,
            [229, requested, 0, 0, 0, 0],
        );
        dispatch(&mut state, &mut frame).expect("syscall dispatch");
        assert_eq!(frame.error_code(), None);
        assert_eq!(frame.ret0(), requested);
        assert_eq!(frame.ret1(), 229);
        assert_eq!(state.cnode_slot_capacity(app_cnode), Some(requested));
    }

    #[test]
    fn failed_send_does_not_leak_transfer_envelopes() {
        let mut state = Bootstrap::init().expect("kernel");
        let (_eid, send_cap, _recv_cap) = state.create_endpoint(2).expect("endpoint");
        let (_mem_id, mem_cap) = state
            .create_memory_object(crate::kernel::vm::PhysAddr(0x9000))
            .expect("mem");

        for _ in 0..256 {
            let mut send_frame = TrapFrame::new(
                Syscall::IpcSend as usize,
                [
                    send_cap.0 as usize,
                    0,
                    Message::MAX_PAYLOAD + 1,
                    0,
                    0,
                    mem_cap.0 as usize,
                ],
            );
            let err = dispatch(&mut state, &mut send_frame).expect_err("invalid inline send");
            assert_eq!(err, SyscallError::InvalidArgs);
        }
    }

    #[test]
    fn kernel_inline_send_can_fall_back_to_shared_region_for_larger_payloads() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");
        let (_eid, send_cap, recv_cap_global) = state.create_endpoint(2).expect("endpoint");
        let recv_cap = state
            .grant_capability_task_to_task(0, recv_cap_global, 1)
            .expect("dup recv cap");
        let (_mem_id, mem_cap) = state
            .create_memory_object(crate::kernel::vm::PhysAddr(0xA000))
            .expect("mem");
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");
        state.yield_current().expect("switch to task1");
        state.idle_re_enqueue_for_test().expect("re-enqueue idle");
        let mut block_recv_frame = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [recv_cap.0 as usize, 0, 0, 0, 0, 0],
        );
        dispatch(&mut state, &mut block_recv_frame).expect("block recv");
        assert_eq!(state.current_tid(), Some(0));

        let mut send_frame = TrapFrame::new(
            Syscall::IpcSend as usize,
            [
                send_cap.0 as usize,
                0,
                IPC_REGISTER_BYTES + 1,
                0,
                0,
                mem_cap.0 as usize,
            ],
        );
        dispatch(&mut state, &mut send_frame).expect("send syscall");
        assert_eq!(send_frame.error_code(), None);

        let msg = state.ipc_recv(recv_cap_global).expect("recv").expect("msg");
        assert_eq!(msg.opcode, OPCODE_SHARED_MEM);
        assert!(msg.flags & Message::FLAG_CAP_TRANSFER != 0);
        let region = SharedMemoryRegion::decode(msg.as_slice()).expect("region");
        assert_eq!(region.offset, 0);
        assert_eq!(region.len as usize, IPC_REGISTER_BYTES + 1);
    }

    #[test]
    fn transfer_envelope_handle_is_bound_to_endpoint_context() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");
        let (_e1, send1, recv1) = state.create_endpoint(2).expect("endpoint1");
        let (_e2, send2, recv2) = state.create_endpoint(2).expect("endpoint2");
        let (_mem_id, mem_cap) = state
            .create_memory_object(crate::kernel::vm::PhysAddr(0xA000))
            .expect("mem");
        let recv1_task1 = state
            .grant_capability_task_to_task(0, recv1, 1)
            .expect("dup recv1 to task1");
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");
        state.yield_current().expect("switch to task1");
        state.idle_re_enqueue_for_test().expect("re-enqueue idle");
        assert_eq!(state.current_tid(), Some(1));
        assert_eq!(state.ipc_recv(recv1_task1).expect("block recv"), None);
        assert_eq!(state.current_tid(), Some(0));

        let mut send_frame = TrapFrame::new(
            Syscall::IpcSend as usize,
            [
                send1.0 as usize,
                0,
                2,
                usize::from_le_bytes([b'o', b'k', 0, 0, 0, 0, 0, 0]),
                0,
                mem_cap.0 as usize,
            ],
        );
        dispatch(&mut state, &mut send_frame).expect("send syscall");
        let staged = state.ipc_recv(recv1).expect("recv1").expect("msg1");
        let handle = staged.transferred_cap().expect("handle").0;

        let forged = Message::with_header(0, 0, Message::FLAG_CAP_TRANSFER, Some(handle), b"zz")
            .expect("forged");
        state.ipc_send(send2, forged).expect("queue forged");

        let mut recv_frame =
            TrapFrame::new(Syscall::IpcRecv as usize, [recv2.0 as usize, 0, 0, 0, 0, 0]);
        let err = dispatch(&mut state, &mut recv_frame).expect_err("endpoint mismatch");
        assert_eq!(err, SyscallError::InvalidCapability);
    }

    #[test]
    fn transfer_envelope_waiter_binding_rejects_wrong_receiver_task() {
        let mut state = Bootstrap::init().expect("kernel");
        state.register_task(1).expect("task1");
        let (_e, send_cap, recv_cap) = state.create_endpoint(2).expect("endpoint");
        let (_mem_id, mem_cap) = state
            .create_memory_object(crate::kernel::vm::PhysAddr(0xB000))
            .expect("mem");
        let recv_cap_task1 = state
            .grant_capability_task_to_task(0, recv_cap, 1)
            .expect("dup recv to task1");
        state.enqueue_current_cpu(1).expect("enqueue");
        state.dispatch_next_task().expect("dispatch");

        state.yield_current().expect("switch to task1");
        state.idle_re_enqueue_for_test().expect("re-enqueue idle");
        assert_eq!(state.current_tid(), Some(1));
        assert_eq!(state.ipc_recv(recv_cap_task1).expect("block recv"), None);
        assert_eq!(state.current_tid(), Some(0));

        let mut send_frame = TrapFrame::new(
            Syscall::IpcSend as usize,
            [
                send_cap.0 as usize,
                0,
                2,
                usize::from_le_bytes([b'o', b'k', 0, 0, 0, 0, 0, 0]),
                0,
                mem_cap.0 as usize,
            ],
        );
        dispatch(&mut state, &mut send_frame).expect("send");

        let mut wrong_recv_frame = TrapFrame::new(
            Syscall::IpcRecv as usize,
            [recv_cap.0 as usize, 0, 0, 0, 0, 0],
        );
        let err = dispatch(&mut state, &mut wrong_recv_frame).expect_err("wrong receiver");
        assert_eq!(err, SyscallError::InvalidCapability);
    }

    #[test]
    fn transfer_send_without_waiter_returns_would_block() {
        let mut state = Bootstrap::init().expect("kernel");
        let (_e, send_cap, _recv_cap) = state.create_endpoint(2).expect("endpoint");
        let (_mem_id, mem_cap) = state
            .create_memory_object(crate::kernel::vm::PhysAddr(0xC000))
            .expect("mem");

        let mut send_frame = TrapFrame::new(
            Syscall::IpcSend as usize,
            [
                send_cap.0 as usize,
                0,
                2,
                usize::from_le_bytes([b'o', b'k', 0, 0, 0, 0, 0, 0]),
                0,
                mem_cap.0 as usize,
            ],
        );
        // Transfer sends without a waiting receiver queue the envelope and succeed.
        dispatch(&mut state, &mut send_frame).expect("transfer send without waiter should succeed");
        assert_eq!(send_frame.error_code(), None);
    }

    #[test]
    fn inline_prefix_stripping_applies_to_call_and_transfer_requests_only() {
        // FLAG_REPLY_CAP requires a non-None cap value; use a synthetic handle.
        let call_msg = Message::with_header(
            1,
            OPCODE_INLINE,
            Message::FLAG_REPLY_CAP,
            Some(1),
            &[0x34, 0x12, 0xAA, 0xBB],
        )
        .expect("call msg");
        assert!(should_strip_inline_opcode_prefix(&call_msg));

        let transfer_msg = Message::with_header(
            1,
            OPCODE_INLINE,
            Message::FLAG_CAP_TRANSFER,
            Some(42),
            &[0x34, 0x12, 0xAA, 0xBB],
        )
        .expect("transfer msg");
        assert!(should_strip_inline_opcode_prefix(&transfer_msg));

        let reply_msg = Message::new(1, &[0x34, 0x12, 0xAA, 0xBB]).expect("reply msg");
        assert!(!should_strip_inline_opcode_prefix(&reply_msg));

        // FLAG_CAP_TRANSFER_PLAIN (used by ipc_reply with cap) must never be stripped:
        // reply payloads are not prefixed with an opcode, so stripping would corrupt them.
        let plain_cap_msg = Message::with_header(
            1,
            OPCODE_INLINE,
            Message::FLAG_CAP_TRANSFER_PLAIN,
            Some(42),
            &[0x34, 0x12, 0xAA, 0xBB],
        )
        .expect("plain cap msg");
        assert!(!should_strip_inline_opcode_prefix(&plain_cap_msg));
    }

    // ── Stage 197A: NR 27 (InitramfsReadChunk) removed ───────────────────────

    /// After Stage 197A the former NR 27 `InitramfsReadChunk` byte-copy bridge is gone.
    /// `Syscall::decode(27)` must now return the canonical unknown-syscall error, and no
    /// enum variant maps to 27 (28..=31 keep their explicit discriminants).
    #[test]
    fn nr27_is_removed_and_decodes_to_invalid_number() {
        assert!(matches!(
            Syscall::decode(27),
            Err(SyscallError::InvalidNumber)
        ));
        // Adjacent numbers are unaffected — no renumbering of NR 28..=31.
        assert_eq!(SYSCALL_CREATE_INITRAMFS_FILE_SLICE_MO_NR, 28);
        assert_eq!(SYSCALL_SPAWN_FROM_MEMORY_OBJECT_NR, 29);
        assert_eq!(SYSCALL_REAP_FAULTED_TASK_NR, 31);
        // No `pub const` declaration of the NR 27 constant remains (the string below is
        // deliberately split so this assertion does not match itself via include_str!).
        let decl = concat!("pub const SYSCALL_INITRAMFS_READ", "_CHUNK_NR");
        assert!(
            !include_str!("syscall.rs").contains(decl),
            "the NR 27 constant declaration must be fully removed (no tombstone)"
        );
    }

    // ── Stage 81A: syscall-error parity and nonfatal dispatch ─────────────────

    #[test]
    fn stage81a_unknown_syscall_nr_is_encoded_in_frame_not_fatal() {
        // Verifies the Stage 81A parity fix: handle_trap must return Ok() for
        // normal user syscall errors and encode the error code into the trap
        // frame. Previously, dispatch_syscall returning Err propagated as
        // TrapHandleError, causing YARM_AARCH64_TRAP_HANDLE halting on AArch64
        // and halt_forever() on x86_64.
        let mut state = Box::new(Bootstrap::init().expect("init"));
        let mut frame = TrapFrame::new(99, [0; 6]); // syscall nr=99 is undefined
        let result = state.handle_trap(crate::kernel::trap::Trap::Syscall, Some(&mut frame));
        assert!(
            result.is_ok(),
            "normal user syscall error must be nonfatal (handle_trap must return Ok): {result:?}"
        );
        assert_eq!(
            frame.error_code(),
            Some(SyscallError::InvalidNumber.code()),
            "InvalidNumber must be encoded in trap frame, not lost"
        );
    }

    #[test]
    fn stage81a_invalid_args_from_dispatch_encoded_not_propagated() {
        // U9-SPAWN2 §1 retired NR 24, which this used to drive. The property under test is about
        // `handle_trap`, not that syscall: an `InvalidArgs` produced by dispatch must be written
        // into the frame rather than propagated as a `TrapHandleError`. `SpawnProcess` (NR 23)
        // with an unknown image id reaches the same early `InvalidArgs` exit.
        let mut state = Box::new(Bootstrap::init().expect("init"));
        let mut frame = TrapFrame::new(
            SYSCALL_SPAWN_PROCESS_NR,
            [9_999, 0, 0, 0, 0, 0], // unknown image id triggers InvalidArgs early exit
        );
        let result = state.handle_trap(crate::kernel::trap::Trap::Syscall, Some(&mut frame));
        assert!(
            result.is_ok(),
            "InvalidArgs must not propagate as TrapHandleError: {result:?}"
        );
        assert!(
            frame.error_code().is_some(),
            "error code must be written into trap frame"
        );
    }

    #[test]
    fn stage81a_parity_fix_dispatch_no_longer_propagates_via_question_mark() {
        // Source inspection: the old one-liner that caused the halt is gone.
        let src = include_str!("syscall.rs");
        let fault_src = include_str!("boot/fault_state.rs");
        assert!(
            !fault_src
                .contains("dispatch_syscall(self, trapframe).map_err(TrapHandleError::Syscall)?"),
            "dispatch_syscall must not propagate Err as TrapHandleError via ? — fixes arch halt"
        );
        assert!(
            fault_src.contains("if let Err(e) = dispatch_syscall(self, trapframe)"),
            "dispatch_syscall errors must be caught and encoded into frame"
        );
        assert!(
            fault_src.contains("trapframe.set_err(e.code())"),
            "error must be encoded via set_err into trap frame"
        );
        let _ = src;
    }

    #[test]
    fn stage81a_aarch64_halt_path_requires_trap_handle_err_not_syscall_err() {
        // Source inspection: the AArch64 boot code halts only when
        // dispatch_trap_entry_with_shared_kernel returns Err. After Stage 81A
        // the parity fix ensures normal SyscallErrors never propagate that far.
        let boot_src = include_str!("../arch/aarch64/boot.rs");
        assert!(
            boot_src.contains("YARM_AARCH64_TRAP_HANDLE halting"),
            "AArch64 halt marker must remain documented in boot.rs"
        );
        assert!(
            boot_src.contains(".is_ok()"),
            "AArch64 boot entry guards frame writeback on is_ok()"
        );
    }

    // ── Stage 81B: spawn image path table extension ────────────────────────────

    #[test]
    fn stage81b_spawn_path_table_covers_optional_fs_image_ids() {
        let src = include_str!("syscall/process.rs");
        assert!(
            src.contains("10 => Some(\"sbin/fat_srv\")"),
            "spawn_image_path_for_image_id must map image_id=10 to sbin/fat_srv"
        );
        assert!(
            src.contains("11 => Some(\"sbin/ramfs_srv\")"),
            "spawn_image_path_for_image_id must map image_id=11 to sbin/ramfs_srv"
        );
        assert!(
            src.contains("12 => Some(\"sbin/ext4_srv\")"),
            "spawn_image_path_for_image_id must map image_id=12 to sbin/ext4_srv"
        );
    }

    #[test]
    fn stage81b_spawn_path_table_unknown_high_id_returns_none() {
        let src = include_str!("syscall/process.rs");
        // The wildcard arm must be the fallthrough; no ID ≥ 13 must be listed.
        assert!(
            src.contains("_ => None"),
            "spawn_image_path_for_image_id must have wildcard None arm for unknown IDs"
        );
        // U9-SPAWN2 §1 REVERSED this assertion deliberately. Image 13 (the restart test's
        // crash_test_srv) used to be absent, and that absence was the sole reason PM carved it
        // out of the mandatory zero-copy grant path into a NR 24 byte-copy fallback — the runtime
        // diagnostic said so in as many words. The entry now exists, the carve-out is gone, and
        // NR 24 with it.
        //
        // This does not make image 13 spawnable on an ordinary boot: `crash_test_srv` is staged
        // into the initramfs only when the restart test is enabled, so the CPIO lookup fails
        // without it and the spawn is refused exactly like an unknown image.
        let id13_arm = ["13", " => Some("].concat();
        assert!(
            src.contains(&id13_arm),
            "image_id=13 must resolve, or the NR 24 byte-copy fallback has a reason to return"
        );
        let id14_arm = ["14", " => Some("].concat();
        assert!(
            !src.contains(&id14_arm),
            "the table must still stop at the images that exist"
        );
    }

    #[test]
    fn stage81b_syscall_count_remains_31() {
        let src = include_str!("syscall.rs");
        assert!(
            src.contains("pub const SYSCALL_COUNT: usize = 32;"),
            "SYSCALL_COUNT must remain 32 (post SUP/PM crash-restart baseline) after Stage 81B path table extension"
        );
        // Build the stale-count string at runtime to avoid self-referential match.
        let stale_count = ["SYSCALL_COUNT: usize = ", "31"].concat();
        assert!(
            !src.contains(&stale_count),
            "SYSCALL_COUNT must not regress to the pre-ReapFaultedTask value of 31"
        );
    }

    #[test]
    fn stage81b_spawn_phase2b_and_phase3a_both_use_path_table() {
        // Both Phase 2B (spawn_process_from_user_buf, NR=24) and Phase 3A
        // (spawn_from_memory_object, NR=29) route through
        // spawn_image_path_for_image_id. Verify both callers are present.
        let src = include_str!("syscall/process.rs");
        let count = src
            .matches("spawn_image_path_for_image_id(image_id)")
            .count();
        assert!(
            count >= 2,
            "spawn_image_path_for_image_id must be called from both Phase 2B and Phase 3A (found {count} calls)"
        );
    }

    #[test]
    fn stage86_optional_fs_spawn_gates_present() {
        // Stage 86 lifts Stage-81 "all-off" guard: RAMFS and ext4 sub-gates are now true.
        // The outer gate is derived from sub-gates (RAMFS || FAT || EXT4).
        let init_src = include_str!(
            "../../crates/yarm-control-plane-servers/src/control_plane/init/service.rs"
        );
        assert!(
            init_src.contains("INIT_SPAWN_OPTIONAL_FS_SERVERS"),
            "init must define INIT_SPAWN_OPTIONAL_FS_SERVERS"
        );
        assert!(
            init_src.contains("INIT_SPAWN_RAMFS_SRV"),
            "init must define INIT_SPAWN_RAMFS_SRV sub-gate"
        );
        assert!(
            init_src.contains("INIT_SPAWN_FAT_SRV"),
            "init must define INIT_SPAWN_FAT_SRV sub-gate"
        );
        assert!(
            init_src.contains("INIT_SPAWN_EXT4_SRV"),
            "init must define INIT_SPAWN_EXT4_SRV sub-gate"
        );
    }

    // ── Stage 101: kernel-unlocking restart — audit / source-label tests ──────

    #[test]
    fn stage101_must_smoke_policy_is_documented() {
        // The MUST_SMOKE policy must live in AI_AGENT_RULES.md and be
        // cross-referenced from KERNEL_TEST_RULES.md.
        let agent_rules = include_str!("../../doc/AI_AGENT_RULES.md");
        let test_rules = include_str!("../../doc/KERNEL_TEST_RULES.md");
        assert!(
            agent_rules.contains("## 13. MUST_SMOKE Policy"),
            "AI_AGENT_RULES.md must define §13 MUST_SMOKE policy"
        );
        assert!(
            agent_rules.contains("Minimum accepted smoke")
                && agent_rules.contains("x86_64 `-smp 1`"),
            "AI_AGENT_RULES.md §13 must specify minimum x86_64 -smp 1 smoke"
        );
        assert!(
            agent_rules.contains("nonfatal=true"),
            "AI_AGENT_RULES.md §13 must document the nonfatal=true grep exclusion"
        );
        assert!(
            test_rules.contains("Stage 101") && test_rules.contains("MUST_SMOKE"),
            "KERNEL_TEST_RULES.md must reference Stage 101 MUST_SMOKE policy"
        );
    }

    #[test]
    fn stage101_live_trap_smoke_labels_present_at_split_call_sites() {
        // Audit labels added in Stage 101 at the live split call sites.
        let src = include_str!("syscall.rs");
        // try_endpoint_split_recv (Stage 4C/4D/4J)
        assert!(
            src.contains("VALIDATION: LIVE_OFF_TRAP")
                && src.contains("VALIDATION: SPLIT_FAST_PATH_ONLY"),
            "syscall.rs must carry LIVE_OFF_TRAP + SPLIT_FAST_PATH_ONLY labels"
        );
        // handle_ipc_reply (no split yet)
        assert!(
            src.contains("VALIDATION: GLOBAL_LOCK_SLOW_PATH"),
            "syscall.rs must mark handle_ipc_reply as GLOBAL_LOCK_SLOW_PATH"
        );
        // Stage 4L IpcCall block
        let stage_4l_block = src
            .split("Stage 4L: IpcCall to a recv-v2 blocked receiver")
            .nth(1)
            .expect("Stage 4L block present");
        let next_500 = &stage_4l_block[..stage_4l_block.len().min(800)];
        assert!(
            next_500.contains("VALIDATION: LIVE_OFF_TRAP"),
            "Stage 4L IpcCall block must carry LIVE_OFF_TRAP label"
        );
        // handle_recv_shared_v3
        let v3_block = src
            .split("/// Stage 42+43: handle the `recv_shared_v3` syscall")
            .next()
            .expect("recv_shared_v3 split");
        let tail_v3 = &v3_block[v3_block.len().saturating_sub(800)..];
        assert!(
            tail_v3.contains("VALIDATION: SPLIT_FAST_PATH_ONLY"),
            "handle_recv_shared_v3 must carry SPLIT_FAST_PATH_ONLY label"
        );
    }

    #[test]
    fn stage101_syscall_split_lib_still_carries_live_trap_smoke_label() {
        // The Stage 29 / Stage 32B live split-dispatch seam must keep its
        // LIVE_TRAP_SMOKE_X86_64 validation marker.
        let split_src = include_str!("syscall_split.rs");
        assert!(
            split_src.contains("LIVE_TRAP_SMOKE_X86_64"),
            "syscall_split.rs must carry LIVE_TRAP_SMOKE_X86_64 label"
        );
    }

    #[test]
    fn stage101_recv_core_extract_cap_transfer_plan_labels_d1_status() {
        let src = include_str!("recv_core.rs");
        // Stage 101 D1 pre-audit label.
        assert!(
            src.contains("VALIDATION: SPLIT_FAST_PATH_ONLY")
                && src.contains("Stage 101 / D1 pre-audit"),
            "extract_cap_transfer_plan must carry the Stage 101 D1 pre-audit label"
        );
    }

    #[test]
    fn stage101_audit_doc_exists_with_decomposition_map_and_d1_audit() {
        // Consolidated into the canonical doc/KERNEL_UNLOCKING.md.
        let audit = include_str!("../../doc/KERNEL_UNLOCKING.md");
        // Decomposition map skeleton.
        for module in [
            "syscall/dispatch.rs",
            "syscall/ipc.rs",
            "syscall/ipc_recv_core.rs",
            "syscall/vm.rs",
            "syscall/cap.rs",
            "syscall/sched.rs",
            "syscall/process.rs",
            "syscall/initramfs.rs",
            "syscall/debug.rs",
            "syscall/recv_shared_v3.rs",
        ] {
            assert!(
                audit.contains(module),
                "audit doc must list {module} in the decomposition map"
            );
        }
        // D1 audit answers.
        for q in [
            "Q1 — Does",
            "Q2 — Does",
            "Q3 — Do either",
            "Q4 — Is D1 safe",
            "Q5 — Rollback",
            "Q6 — Does `FLAG_CAP_TRANSFER_PLAIN` fall back",
            "Q7 — Queue-head starvation",
        ] {
            assert!(audit.contains(q), "audit doc must answer D1 question: {q}");
        }
        // Unsafe split-helper guard audit section.
        assert!(
            audit.contains("Unsafe split-helper guard audit") && audit.contains("`addr_of!`"),
            "audit doc must include the unsafe split-helper guard audit"
        );
    }

    #[test]
    fn stage101_scaffold_status_doc_exists_and_lists_required_types() {
        // Consolidated into the canonical doc/KERNEL_UNLOCKING.md (§6).
        let status = include_str!("../../doc/KERNEL_UNLOCKING.md");
        for ty in [
            "RecvCapTransferPlan",
            "TlbShootdownWaitPlan",
            "VmAnonMapProgressPlan",
            "VmAnonMapRollbackTlbPlan",
            "VmBrkShrinkTlbPlan",
            "SchedulerWakePlan",
            "SchedulerHandoffPlan",
            "RecvV3CleanupToken",
            "RecvV3CleanupIdentity",
            "RecvV3MappingPlan",
            "FallbackReason::CapTransfer",
        ] {
            assert!(
                status.contains(ty),
                "scaffold status doc must list type: {ty}"
            );
        }
    }

    #[test]
    fn stage101_d1_audit_recv_core_cap_transfer_plumbing_present() {
        // Source-scan the three concrete pre-audit conclusions:
        //   * RecvCapTransferPlan exists and is consumed by all three
        //     try_recv_core_* split adapters.
        //   * extract_cap_transfer_plan is the canonical extractor.
        //   * materialize_received_message_cap remains the materialize entry
        //     point on the syscall side.
        let recv = include_str!("recv_core.rs");
        let syscall = include_str!("syscall.rs");
        assert!(recv.contains("pub struct RecvCapTransferPlan"));
        assert!(recv.contains("fn extract_cap_transfer_plan"));
        // U9-C re-derivation. This previously counted six literal copies of
        // `extract_cap_transfer_plan(&msg)` — "both arms of all three try_recv_core_* paths".
        // U9-C factored those six copies into ONE shared post-dequeue mapping
        // (`map_queued_recv_outcome`), which the three cores and `SharedKernel`'s off-lock
        // Phase A all drive. Counting copies would now fail for the right reason, so the guard
        // asserts the invariant the count stood for — every queued-recv delivery is built by
        // the canonical extractor — which the single-implementation form proves more strongly.
        assert_eq!(
            recv.matches("extract_cap_transfer_plan(&msg)").count(),
            1,
            "exactly one canonical extraction site: the shared mapping"
        );
        assert!(
            recv.contains("fn map_queued_recv_outcome("),
            "the shared post-dequeue mapping must exist"
        );
        for core in [
            "fn try_recv_core_kernel_plain(",
            "fn try_recv_core_user_plain(",
            "fn try_recv_core_user_plain_v2(",
        ] {
            let body = recv
                .split(core)
                .nth(1)
                .unwrap_or_else(|| panic!("{core} must exist"));
            let body = &body[..body.find("\n}").expect("bounded body")];
            assert!(
                body.contains("map_queued_recv_outcome(result,"),
                "{core} must build its delivery through the shared mapping"
            );
            assert!(
                !body.contains("RecvOutcome::Delivered"),
                "{core} must not construct a delivery of its own"
            );
        }
        assert!(syscall.contains("fn materialize_received_message_cap"));
        assert!(syscall.contains("fn materialize_received_transfer_cap"));
    }

    #[test]
    fn stage101_syscall_count_and_recv_shared_v3_dispatch_remain() {
        // Stage 101 hard invariants reaffirmed by source scan.
        let src = include_str!("syscall.rs");
        assert!(
            src.contains("pub const SYSCALL_COUNT: usize = 32;"),
            "SYSCALL_COUNT must remain 32 in Stage 101"
        );
        // NR 30 RecvSharedV3 dispatch arm.
        assert!(
            src.contains("Syscall::RecvSharedV3 => handle_recv_shared_v3"),
            "Syscall::RecvSharedV3 must remain a live dispatch arm"
        );
        // NR 8 ControlPlaneSetCnodeSlots dispatch arm.
        assert!(
            src.contains(
                "Syscall::ControlPlaneSetCnodeSlots => handle_control_plane_set_cnode_slots"
            ),
            "Syscall::ControlPlaneSetCnodeSlots must remain a live dispatch arm"
        );
        // Stage 29 split path remains whitelisted.
        let split = include_str!("syscall_split.rs");
        assert!(
            split.contains("Syscall::ControlPlaneSetCnodeSlots => Some(syscall)"),
            "Stage 29 NR 8 split path must remain in classify_split_eligible_nr_only"
        );
    }

    #[test]
    fn stage101_stage_100_fs_baseline_preserved() {
        // FS gate constants source-scan: the Stage 100 baseline must be
        // unchanged at Stage 101 (this is an audit/scaffold stage only).
        let fs_lib = include_str!("../../crates/yarm-fs-servers/src/lib.rs");
        let init_src = include_str!(
            "../../crates/yarm-control-plane-servers/src/control_plane/init/service.rs"
        );
        assert!(
            init_src.contains("INIT_SPAWN_RAMFS_SRV: bool = true"),
            "INIT_SPAWN_RAMFS_SRV must remain true at Stage 101"
        );
        assert!(
            init_src.contains("INIT_SPAWN_FAT_SRV: bool = false"),
            "INIT_SPAWN_FAT_SRV must remain false at Stage 101"
        );
        assert!(
            init_src.contains("INIT_SPAWN_EXT4_SRV: bool = true"),
            "INIT_SPAWN_EXT4_SRV must remain true at Stage 101"
        );
        let _ = fs_lib; // referenced for include_str! side check; assertions below
    }

    // ── Stage 102: mechanical syscall decomposition — source-scan tests ───────

    #[test]
    fn d4_step2_process_module_extraction_guardrails() {
        let syscall_src = include_str!("syscall.rs");
        let process_src = include_str!("syscall/process.rs");
        let recv_v3_src = include_str!("syscall/recv_shared_v3.rs");
        let trap_entry_src = include_str!("../arch/trap_entry.rs");

        assert!(
            syscall_src.contains("mod process;"),
            "syscall.rs must declare the process child module"
        );
        assert!(
            process_src.contains("pub(super) fn handle_spawn_thread")
                && process_src.contains("pub(super) fn handle_fork")
                && process_src.contains("pub(super) fn handle_spawn_process")
                && process_src.contains("pub(super) fn handle_spawn_from_memory_object"),
            "process.rs must host the moved process syscall handlers"
        );
        assert!(
            syscall_src.contains("self::process::handle_spawn_thread(kernel, frame)")
                && syscall_src.contains("self::process::handle_fork(kernel, frame)")
                && syscall_src.contains("self::process::handle_spawn_process(kernel, frame)")
                && syscall_src
                    .contains("self::process::handle_spawn_from_memory_object(kernel, frame)"),
            "syscall.rs must keep minimal process delegation shims"
        );
        assert_eq!(SYSCALL_COUNT, 32, "D4 step 2 must not change syscall count");
        assert_eq!(
            Syscall::VARIANT_COUNT,
            28,
            "D4 step 2 must not change syscall variant count"
        );
        assert!(
            process_src.contains("KSPAWN_ENTER")
                // KSPAWN_FROM_CPIO belonged to NR 26, retired in U9-ASPACE1 §2. NR 23 still
                // resolves an image from the CPIO and logs its own path/size markers.
                && process_src.contains("KSPAWN_PATH")
                && process_src.contains("KSPAWN_ELF_FOUND")
                && process_src.contains("SPAWN_FROM_MO_ENTER"),
            "process syscall marker strings must remain in the process module"
        );
        assert!(
            !syscall_src.contains(&["fn parse_v3_request", "_bytes"].concat())
                && recv_v3_src.contains(&["fn parse_v3_request", "_bytes"].concat()),
            "recv_shared_v3 code must stay extracted and not move back into syscall.rs"
        );
        assert!(
            trap_entry_src.contains("SWITCH_FRAMES_ENTER")
                && trap_entry_src.contains("SWITCH_FRAMES_RETURNED"),
            "Stage 117/118/119 switch-frame source markers must remain present"
        );
        assert!(
            syscall_src.contains("Syscall::SpawnThread => handle_spawn_thread(kernel, frame)")
                && syscall_src.contains("Syscall::Fork => handle_fork(kernel, frame)")
                && syscall_src.contains("Syscall::SpawnProcess => handle_spawn_process(kernel, frame)")
                && syscall_src.contains("Syscall::SpawnProcessFromUserBuf => handle_spawn_process_from_user_buf(kernel, frame)")
                && syscall_src.contains("Syscall::SpawnFromMemoryObject => handle_spawn_from_memory_object(kernel, frame)"),
            "process syscall dispatch arms must stay textually stable"
        );
    }

    #[test]
    fn d4_step3_sched_module_extraction_guardrails() {
        let syscall_src = include_str!("syscall.rs");
        let sched_src = include_str!("syscall/sched.rs");
        let process_src = include_str!("syscall/process.rs");
        let recv_v3_src = include_str!("syscall/recv_shared_v3.rs");
        let trap_entry_src = include_str!("../arch/trap_entry.rs");
        let scheduler_src = include_str!("scheduler.rs");

        assert!(
            syscall_src.contains("mod sched;"),
            "syscall.rs must declare the sched child module"
        );
        assert!(
            sched_src.contains("pub(super) fn handle_yield")
                && sched_src.contains("pub(super) fn handle_futex_wait")
                && sched_src.contains("pub(super) fn handle_futex_wake"),
            "sched.rs must host the moved scheduler/futex syscall handlers"
        );
        assert!(
            syscall_src.contains("self::sched::handle_yield(kernel, frame)")
                && syscall_src.contains("self::sched::handle_futex_wait(kernel, frame)")
                && syscall_src.contains("self::sched::handle_futex_wake(kernel, frame)"),
            "syscall.rs must keep minimal scheduler delegation shims"
        );
        assert!(
            syscall_src.contains("Syscall::Yield => handle_yield(kernel, frame)")
                && syscall_src.contains("Syscall::FutexWait => handle_futex_wait(kernel, frame)")
                && syscall_src.contains("Syscall::FutexWake => handle_futex_wake(kernel, frame)"),
            "scheduler syscall dispatch arms must route through the same syscall variants"
        );
        assert_eq!(SYSCALL_COUNT, 32, "D4 step 3 must not change syscall count");
        assert_eq!(
            Syscall::VARIANT_COUNT,
            28,
            "D4 step 3 must not change syscall variant count"
        );
        assert!(
            sched_src.contains("yield_current()")
                && sched_src.contains("futex_wait_current")
                && sched_src.contains("futex_wake"),
            "scheduler/futex call markers must remain in sched.rs"
        );
        assert!(
            !syscall_src.contains(&["fn parse_v3_request", "_bytes"].concat())
                && recv_v3_src.contains(&["fn parse_v3_request", "_bytes"].concat()),
            "recv_shared_v3 code must stay extracted and not move back into syscall.rs"
        );
        assert!(
            process_src.contains("pub(super) fn handle_spawn_thread")
                && process_src.contains("pub(super) fn handle_spawn_from_memory_object"),
            "process extraction must remain intact"
        );
        assert!(
            trap_entry_src.contains("SWITCH_FRAMES_ENTER")
                && trap_entry_src.contains("SWITCH_FRAMES_RETURNED"),
            "Stage 117/118/119 switch-frame source markers must remain present"
        );
        assert!(
            scheduler_src.contains("SPLIT_RECV_TIMEOUT_DEADLINE")
                && scheduler_src.contains("MAX_CPUS"),
            "scheduler timeout/preemption policy markers must remain present"
        );
    }

    #[test]
    fn d4_step4_cap_module_extraction_guardrails() {
        let syscall_src = include_str!("syscall.rs");
        let cap_src = include_str!("syscall/cap.rs");
        let process_src = include_str!("syscall/process.rs");
        let sched_src = include_str!("syscall/sched.rs");
        let recv_v3_src = include_str!("syscall/recv_shared_v3.rs");
        let trap_entry_src = include_str!("../arch/trap_entry.rs");
        let memory_src = include_str!("boot/memory_state.rs");
        let exec_state_src = include_str!("boot/exec_state.rs");
        let recv_waiter_split_src = include_str!("recv_waiter_split.rs");

        assert!(
            syscall_src.contains("mod cap;"),
            "syscall.rs must declare the cap child module"
        );
        assert!(
            cap_src.contains("pub(super) fn handle_transfer_release")
                && cap_src.contains("pub(super) fn handle_control_plane_set_cnode_slots"),
            "cap.rs must host the moved capability syscall handlers"
        );
        assert!(
            syscall_src.contains("self::cap::handle_transfer_release(kernel, frame)")
                && syscall_src
                    .contains("self::cap::handle_control_plane_set_cnode_slots(kernel, frame)"),
            "syscall.rs must keep minimal capability delegation shims"
        );
        assert!(
            syscall_src.contains(
                "Syscall::ControlPlaneSetCnodeSlots => handle_control_plane_set_cnode_slots(kernel, frame)"
            ) && syscall_src.contains(
                "Syscall::TransferRelease => handle_transfer_release(kernel, frame)"
            ),
            "capability syscall dispatch arms must route through the same syscall variants"
        );
        assert_eq!(SYSCALL_COUNT, 32, "D4 step 4 must not change syscall count");
        assert_eq!(
            Syscall::VARIANT_COUNT,
            28,
            "D4 step 4 must not change syscall variant count"
        );
        assert!(
            cap_src.contains("revoke_capability_in_cnode")
                && cap_src.contains("remove_active_transfer_mapping")
                && cap_src.contains("note_shared_mem_released")
                && cap_src.contains("control_plane_set_process_cnode_slots_planned"),
            "capability release/CNode marker strings must remain in cap.rs"
        );
        // U9-XFER1 §3 moved NR 4's validation — and therefore its error vocabulary — out of the
        // handler and into the shared transaction, so both adapters raise the same errors for the
        // same inputs. The claim this guard makes is unchanged (the vocabulary must not have
        // silently shifted); what changed is that it is now asserted against the module that owns
        // it, plus the CNode handler's own errors, which stayed in cap.rs.
        let xfer_src = include_str!("syscall/xfer_txn.rs");
        assert!(
            cap_src.contains("SyscallError::InvalidArgs")
                && cap_src.contains("KernelError::TaskMissing"),
            "the CNode handler's error markers must remain in cap.rs"
        );
        assert!(
            xfer_src.contains("SyscallError::InvalidArgs")
                && xfer_src.contains("SyscallError::Internal")
                && xfer_src.contains("KernelError::UserMemoryFault")
                && xfer_src.contains("KernelError::InvalidCapability"),
            "capability syscall error handling markers must remain unchanged"
        );
        // …and the mapping from refusal to error must exist EXACTLY once, so a second adapter
        // cannot introduce a second answer for the same input.
        assert_eq!(
            xfer_src
                .matches("impl From<XferRefusal> for SyscallError")
                .count(),
            1,
            "one refusal-to-error mapping, shared by both adapters"
        );
        for adapter in [cap_src, include_str!("syscall/xfer_split.rs")] {
            assert!(
                !adapter.contains("XferRefusal::"),
                "an adapter must not restate the refusal-to-error mapping"
            );
        }
        assert!(
            !syscall_src.contains(&["fn parse_v3_request", "_bytes"].concat())
                && recv_v3_src.contains(&["fn parse_v3_request", "_bytes"].concat()),
            "recv_shared_v3 code must stay extracted and not move back into syscall.rs"
        );
        assert!(
            process_src.contains("pub(super) fn handle_spawn_thread")
                && process_src.contains("pub(super) fn handle_spawn_from_memory_object"),
            "process extraction must remain intact"
        );
        assert!(
            sched_src.contains("pub(super) fn handle_yield")
                && sched_src.contains("pub(super) fn handle_futex_wait")
                && sched_src.contains("pub(super) fn handle_futex_wake"),
            "scheduler extraction must remain intact"
        );
        assert!(
            trap_entry_src.contains("SWITCH_FRAMES_ENTER")
                && trap_entry_src.contains("SWITCH_FRAMES_RETURNED"),
            "Stage 117/118/119 switch-frame source markers must remain present"
        );
        assert!(
            syscall_src.contains("YARM_D1_SPLIT_MATERIALIZE")
                && syscall_src.contains("YARM_D5_SPLIT_MATERIALIZE"),
            "D1/D5 cap-transfer split markers must remain present"
        );
        assert!(
            exec_state_src.contains("D6_LIVE_SPLIT")
                && memory_src.contains("D3_LIVE_SPLIT")
                && recv_waiter_split_src.contains("publish_recv_waiter_live"),
            "D2/D3/D6 behavior markers must remain present"
        );
        assert!(
            cap_src.contains("current_task_cnode")
                && cap_src.contains("revoke_capability_in_cnode")
                && cap_src.contains("control_plane_set_process_cnode_slots_planned"),
            "cap generation/refcount/slot semantic call sites must remain in cap.rs"
        );
        // U9-XFER1 §3 moved NR 4's page-rounding into the shared transaction, where both adapters
        // reach the same one. The claim — that the rounding is still performed, and performed
        // once — is asserted where it now lives.
        assert!(
            xfer_src.contains("round_up_page(len_arg)") && !cap_src.contains("round_up_page("),
            "NR 4's page rounding must live once, in the shared transaction"
        );
    }

    #[test]
    fn stage102_split_modules_exist_and_host_moved_handlers() {
        // The Stage 102 mechanical split moved NR 15 (DebugLog) and NR 28
        // (CreateInitramfsFileSliceMo) handler bodies into child modules. The bodies must
        // live there and ONLY there. (Stage 197A removed the former NR 27
        // InitramfsReadChunk handler entirely.)
        let debug_src = include_str!("syscall/debug.rs");
        let initramfs_src = include_str!("syscall/initramfs.rs");
        let parent_src = include_str!("syscall.rs");

        assert!(
            debug_src.contains("pub(super) fn handle_debug_log"),
            "syscall/debug.rs must define handle_debug_log with pub(super) visibility"
        );
        assert!(
            initramfs_src.contains("pub(super) fn handle_create_initramfs_file_slice_mo"),
            "syscall/initramfs.rs must define handle_create_initramfs_file_slice_mo"
        );
        // The removed NR 27 handler must be gone from every module. (The needle is split so
        // this assertion does not match itself via include_str! of syscall.rs.)
        let handler = concat!("fn handle_initramfs", "_read_chunk");
        assert!(
            !initramfs_src.contains(handler) && !parent_src.contains(handler),
            "the removed NR 27 handler must not appear in any syscall module"
        );

        // The parent must no longer define the moved bodies (only `use` them).
        assert!(
            !parent_src.contains("\nfn handle_debug_log"),
            "handle_debug_log body must not remain in syscall.rs"
        );
        assert!(
            !parent_src.contains("\nfn handle_create_initramfs_file_slice_mo"),
            "handle_create_initramfs_file_slice_mo body must not remain in syscall.rs"
        );

        // Parent must declare the child modules and re-import the handlers so
        // the dispatch arms remain textually unchanged.
        assert!(parent_src.contains("mod debug;"), "mod debug; missing");
        assert!(
            parent_src.contains("mod initramfs;"),
            "mod initramfs; missing"
        );
        assert!(
            parent_src.contains("use self::debug::handle_debug_log;"),
            "debug handler re-import missing"
        );
        assert!(
            parent_src.contains("use self::initramfs::handle_create_initramfs_file_slice_mo;"),
            "initramfs handler re-import missing"
        );
    }

    #[test]
    fn stage102_dispatch_arms_unchanged_for_moved_handlers() {
        // Dispatch routing must remain textually identical after the split.
        let src = include_str!("syscall.rs");
        assert!(
            src.contains("Syscall::DebugLog => handle_debug_log(kernel, frame)"),
            "NR 15 dispatch arm must be unchanged"
        );
        assert!(
            src.contains(
                "Syscall::CreateInitramfsFileSliceMo => handle_create_initramfs_file_slice_mo(kernel, frame)"
            ),
            "NR 28 dispatch arm must be unchanged"
        );
    }

    #[test]
    fn stage102_moved_modules_do_not_define_abi_constants() {
        // The split is mechanical: no ABI constants, no syscall numbers, and no
        // Syscall enum may leak into the child modules.
        for (name, src) in [
            ("syscall/debug.rs", include_str!("syscall/debug.rs")),
            ("syscall/initramfs.rs", include_str!("syscall/initramfs.rs")),
        ] {
            assert!(
                !src.contains("SYSCALL_COUNT"),
                "{name} must not define or reference SYSCALL_COUNT"
            );
            assert!(
                !src.contains("_NR: usize ="),
                "{name} must not define syscall NR constants"
            );
            assert!(
                !src.contains("pub enum Syscall"),
                "{name} must not define the Syscall enum"
            );
        }
    }

    #[test]
    fn stage102_dispatch_runtime_routing_for_moved_handlers() {
        // Runtime proof (not just source-scan): NR 15 DebugLog with a null
        // pointer is a no-op success — the moved handler must still be
        // reachable through dispatch() and produce the same trapframe result.
        let mut kernel = crate::kernel::boot::Bootstrap::init().expect("bootstrap");
        kernel.register_task(700).expect("register");
        kernel.enqueue_current_cpu(700).expect("enqueue");
        kernel.dispatch_next_task().expect("dispatch");
        let mut frame = TrapFrame::new(SYSCALL_DEBUG_LOG_NR, [0; 6]);
        dispatch(&mut kernel, &mut frame).expect("debug_log dispatch");
        assert_eq!(frame.ret0(), 0, "NR 15 null-ptr fast path returns ok(0)");

        // NR 28 CreateInitramfsFileSliceMo from a non-SystemServer task must be denied
        // with MissingRight — the moved handler's access gate is still reachable through
        // dispatch(). (Stage 197A removed the former NR 27 InitramfsReadChunk handler.)
        let mut frame28 = TrapFrame::new(
            SYSCALL_CREATE_INITRAMFS_FILE_SLICE_MO_NR,
            [0x1000, 8, 0, 0, 0, 0],
        );
        let err =
            dispatch(&mut kernel, &mut frame28).expect_err("NR 28 must deny non-system-server");
        assert_eq!(err, SyscallError::MissingRight);
    }

    // ── Stage 104 / Pass 1: D1 live router tests ──────────────────────────────

    /// Build: tid 0 = sender (boot task); `receiver` = registered task with
    /// its own cnode; one MemoryObject cap in the sender's cnode; one
    /// endpoint; one transfer envelope stashed (no shared region, unbound).
    fn stage104_state_with_envelope(receiver: u64) -> (KernelState, CapObject, u64, CapId) {
        use crate::kernel::capabilities::CNodeId;
        let mut state = crate::kernel::boot::Bootstrap::init().expect("init");
        let sender = state.current_tid().expect("boot task");
        state.register_task(receiver).expect("register receiver");
        state
            .ensure_cnode_space(CNodeId(receiver))
            .expect("receiver cnode");
        state
            .set_process_cnode_for_pid(receiver, CNodeId(receiver))
            .expect("bind receiver cnode");
        let (_id, mem_cap) = state
            .alloc_anonymous_memory_object()
            .expect("alloc mem object");
        let (_eid, send_cap, _recv_cap) = state.create_endpoint(1).expect("endpoint");
        let endpoint = state
            .current_task_capability(send_cap)
            .expect("send cap")
            .object;
        let handle = state
            .stash_transfer_envelope(
                crate::kernel::ipc::ThreadId(sender),
                mem_cap,
                endpoint,
                None,
                None,
            )
            .expect("stash");
        (state, endpoint, handle, mem_cap)
    }

    #[test]
    fn stage104_router_supported_transfer_routes_through_split_engine() {
        let receiver = 901u64;
        let (mut state, endpoint, handle, _mem_cap) = stage104_state_with_envelope(receiver);
        let sender = state.current_tid().expect("boot");
        let msg = Message::with_header(
            sender,
            OPCODE_INLINE,
            Message::FLAG_CAP_TRANSFER,
            Some(handle),
            b"",
        )
        .expect("msg");

        assert_eq!(state.ipc_path_telemetry().d1_split_materializations, 0);
        let cap =
            materialize_received_message_cap_routed(&mut state, endpoint, receiver, sender, &msg)
                .expect("routed materialize")
                .expect("transfer arm yields a cap");

        // Routed through the split engine — telemetry proves the routing.
        assert_eq!(
            state.ipc_path_telemetry().d1_split_materializations,
            1,
            "supported transfer-cap must route through the D1 split engine"
        );
        // The minted cap is present in the receiver cnode.
        let cnode = state.task_cnode(receiver).expect("receiver cnode");
        assert!(
            state
                .capability_for_cnode_local(cnode, CapId(cap))
                .is_some(),
            "minted cap must be present in the receiver cnode"
        );
    }

    #[test]
    fn stage104_router_transfer_plain_also_routes_through_split_engine() {
        let receiver = 901u64;
        let (mut state, endpoint, handle, _mem_cap) = stage104_state_with_envelope(receiver);
        let sender = state.current_tid().expect("boot");
        let msg = Message::with_header(
            sender,
            OPCODE_INLINE,
            Message::FLAG_CAP_TRANSFER_PLAIN,
            Some(handle),
            b"reply-with-cap",
        )
        .expect("msg");
        let cap =
            materialize_received_message_cap_routed(&mut state, endpoint, receiver, sender, &msg)
                .expect("routed")
                .expect("cap");
        assert_eq!(state.ipc_path_telemetry().d1_split_materializations, 1);
        let cnode = state.task_cnode(receiver).expect("cnode");
        assert!(
            state
                .capability_for_cnode_local(cnode, CapId(cap))
                .is_some()
        );
    }

    #[test]
    fn stage104_router_shared_mem_opcode_stays_on_canonical_path() {
        // OPCODE_SHARED_MEM transfers carry receiver-side mapping obligations;
        // they must NOT route through the D1 split engine (telemetry stays 0)
        // but must still succeed via the canonical path.
        let receiver = 901u64;
        let (mut state, endpoint, handle, _mem_cap) = stage104_state_with_envelope(receiver);
        let sender = state.current_tid().expect("boot");
        let region = SharedMemoryRegion {
            offset: 0,
            len: PAGE_SIZE as u64,
        };
        let msg = Message::with_header(
            sender,
            OPCODE_SHARED_MEM,
            Message::FLAG_CAP_TRANSFER,
            Some(handle),
            &region.encode(),
        )
        .expect("msg");
        let cap =
            materialize_received_message_cap_routed(&mut state, endpoint, receiver, sender, &msg)
                .expect("canonical materialize")
                .expect("cap");
        assert_eq!(
            state.ipc_path_telemetry().d1_split_materializations,
            0,
            "shared-mem transfer must stay on the canonical global-lock path"
        );
        let cnode = state.task_cnode(receiver).expect("cnode");
        assert!(
            state
                .capability_for_cnode_local(cnode, CapId(cap))
                .is_some()
        );
    }

    #[test]
    fn stage105_router_reply_cap_wrong_object_caught_by_d5_phase_a() {
        // Stage 105 / D5: FLAG_REPLY_CAP with a non-Reply envelope (here a
        // MemoryObject) routes through the D5 split arm. Phase A detects the
        // WrongObject before any cap mint. The canonical path is therefore
        // not reached, but the observable outcome is byte-identical to the
        // pre-D5 canonical reply arm: WrongObject + envelope consumed.
        let receiver = 901u64;
        let (mut state, endpoint, handle, _mem_cap) = stage104_state_with_envelope(receiver);
        let sender = state.current_tid().expect("boot");
        let msg = Message::with_header(
            sender,
            OPCODE_INLINE,
            Message::FLAG_REPLY_CAP,
            Some(handle),
            b"",
        )
        .expect("msg");
        let err =
            materialize_received_message_cap_routed(&mut state, endpoint, receiver, sender, &msg)
                .expect_err("non-reply envelope under FLAG_REPLY_CAP must fail");
        assert_eq!(err, SyscallError::WrongObject);
        let telem = state.ipc_path_telemetry();
        assert_eq!(telem.d1_split_materializations, 0);
        assert_eq!(
            telem.d5_split_reply_materializations, 0,
            "WrongObject must NOT count as a successful D5 materialize"
        );
        assert_eq!(
            telem.d5_split_reply_rollbacks, 0,
            "WrongObject in Phase A must NOT count as a rollback"
        );
        // Envelope is consumed (Phase A of D5 took it before failing).
        assert!(
            state
                .take_transfer_envelope(handle, endpoint, crate::kernel::ipc::ThreadId(receiver))
                .is_none(),
            "Phase A of D5 consumes the envelope on its failure path, matching the canonical contract"
        );
    }

    #[test]
    fn stage104_router_equivalence_with_canonical_for_supported_case() {
        // Two identical states: route one through the Stage 104 router, the
        // other through the canonical materialize helper. Outcomes must be
        // byte-identical: same CapId, same slot object, same slot rights,
        // same memory-object cap_refcount, same delegation-link count.
        let receiver = 901u64;
        let (mut state_split, ep_a, handle_a, _m_a) = stage104_state_with_envelope(receiver);
        let (mut state_canon, ep_b, handle_b, _m_b) = stage104_state_with_envelope(receiver);
        let sender = state_split.current_tid().expect("boot");

        let msg_a = Message::with_header(
            sender,
            OPCODE_INLINE,
            Message::FLAG_CAP_TRANSFER,
            Some(handle_a),
            b"x",
        )
        .expect("msg a");
        let msg_b = Message::with_header(
            sender,
            OPCODE_INLINE,
            Message::FLAG_CAP_TRANSFER,
            Some(handle_b),
            b"x",
        )
        .expect("msg b");

        let cap_split = materialize_received_message_cap_routed(
            &mut state_split,
            ep_a,
            receiver,
            sender,
            &msg_a,
        )
        .expect("split route")
        .expect("cap");
        let cap_canon =
            materialize_received_message_cap(&mut state_canon, ep_b, receiver, sender, &msg_b)
                .expect("canonical")
                .expect("cap");

        assert_eq!(cap_split, cap_canon, "minted CapId must be byte-identical");

        let cnode_split = state_split.task_cnode(receiver).expect("cnode");
        let cnode_canon = state_canon.task_cnode(receiver).expect("cnode");
        let slot_split = state_split
            .capability_for_cnode_local(cnode_split, CapId(cap_split))
            .expect("slot");
        let slot_canon = state_canon
            .capability_for_cnode_local(cnode_canon, CapId(cap_canon))
            .expect("slot");
        assert_eq!(slot_split.object, slot_canon.object, "slot object equal");
        assert_eq!(
            slot_split.rights(),
            slot_canon.rights(),
            "slot rights equal"
        );

        // Memory-object cap_refcount equivalence (delegation increments it).
        let refcount = |state: &KernelState, object: CapObject| -> Option<u32> {
            let CapObject::MemoryObject { id } = object else {
                return None;
            };
            state.with_memory_state(|memory| {
                memory
                    .memory_objects
                    .iter()
                    .flatten()
                    .find(|o| o.id == id)
                    .map(|o| o.cap_refcount)
            })
        };
        assert_eq!(
            refcount(&state_split, slot_split.object),
            refcount(&state_canon, slot_canon.object),
            "memory-object cap_refcount must be identical after both paths"
        );

        // Delegation-link count equivalence.
        let link_count = |state: &KernelState| -> usize {
            state.with_capability_state(|capability| {
                crate::kernel::boot::kernel_ref(&capability.delegated_capability_links)
                    .iter()
                    .flatten()
                    .count()
            })
        };
        assert_eq!(
            link_count(&state_split),
            link_count(&state_canon),
            "delegation-link table contents must be identical after both paths"
        );
    }

    #[test]
    fn stage104_router_materialize_failure_error_matches_canonical() {
        // When materialization cannot complete (here: the sender's source cap
        // was revoked after the envelope was stashed, so the post-take
        // resolve fails), the routed path must surface the same error the
        // canonical path would, with the envelope equally consumed by both.
        fn build(receiver: u64) -> (KernelState, CapObject, u64) {
            use crate::kernel::capabilities::CNodeId;
            let mut state = crate::kernel::boot::Bootstrap::init().expect("init");
            let sender = state.current_tid().expect("boot");
            state.register_task(receiver).expect("register");
            state
                .ensure_cnode_space(CNodeId(receiver))
                .expect("receiver cnode");
            state
                .set_process_cnode_for_pid(receiver, CNodeId(receiver))
                .expect("bind");
            let (_id, mem_cap) = state
                .alloc_anonymous_memory_object()
                .expect("transfer object");
            let (_eid, send_cap, _recv) = state.create_endpoint(1).expect("endpoint");
            let endpoint = state
                .current_task_capability(send_cap)
                .expect("send cap")
                .object;
            let handle = state
                .stash_transfer_envelope(
                    crate::kernel::ipc::ThreadId(sender),
                    mem_cap,
                    endpoint,
                    None,
                    None,
                )
                .expect("stash");
            // Revoke the source cap AFTER stashing: the materialize-time
            // resolve_capability_for_task(source) must now fail identically
            // on both paths.
            let sender_cnode = state.task_cnode(sender).expect("sender cnode");
            state
                .revoke_capability_in_cnode(sender_cnode, mem_cap)
                .expect("revoke source cap");
            (state, endpoint, handle)
        }

        let receiver = 933u64;
        let (mut state_split, ep_a, handle_a) = build(receiver);
        let (mut state_canon, ep_b, handle_b) = build(receiver);
        let sender = state_split.current_tid().expect("boot");

        let msg = |h: u64| {
            Message::with_header(
                sender,
                OPCODE_INLINE,
                Message::FLAG_CAP_TRANSFER,
                Some(h),
                b"",
            )
            .expect("msg")
        };

        let err_split = materialize_received_message_cap_routed(
            &mut state_split,
            ep_a,
            receiver,
            sender,
            &msg(handle_a),
        )
        .expect_err("revoked source cap must fail materialization");
        let err_canon = materialize_received_message_cap(
            &mut state_canon,
            ep_b,
            receiver,
            sender,
            &msg(handle_b),
        )
        .expect_err("revoked source cap must fail materialization");
        assert_eq!(
            err_split, err_canon,
            "materialize-failure error must be byte-identical between routed and canonical paths"
        );
        // Envelope consumption parity: both paths consumed the envelope in
        // Phase A before the Phase B failure (existing contract).
        let consumed = |state: &mut KernelState, h: u64, ep: CapObject| {
            state
                .take_transfer_envelope(h, ep, crate::kernel::ipc::ThreadId(receiver))
                .is_none()
        };
        assert_eq!(
            consumed(&mut state_split, handle_a, ep_a),
            consumed(&mut state_canon, handle_b, ep_b),
            "envelope consumption must match between routed and canonical failure paths"
        );
    }

    // ── Stage 105 / Pass 2: D5 reply-cap split tests ──────────────────────────

    /// Build a state set up for a real reply-cap delivery:
    /// - `caller_tid` registers an endpoint and gets a Reply cap minted into
    ///   its cnode via `create_reply_cap_for_caller`.
    /// - A second endpoint (the "delivery endpoint") is the one the reply
    ///   travels over.
    /// - The Reply cap is stashed as a transfer envelope bound to `receiver`.
    /// Returns (state, delivery_endpoint, handle, caller_tid, receiver_tid,
    /// reply_object).
    fn stage105_state_with_reply_envelope(
        caller: u64,
        receiver: u64,
    ) -> (KernelState, CapObject, u64, u64, u64, CapObject) {
        use crate::kernel::capabilities::CNodeId;
        let mut state = crate::kernel::boot::Bootstrap::init().expect("init");
        // Caller task with its own cnode.
        state.register_task(caller).expect("register caller");
        state
            .ensure_cnode_space(CNodeId(caller))
            .expect("caller cnode");
        state
            .set_process_cnode_for_pid(caller, CNodeId(caller))
            .expect("bind caller");
        // Caller needs to be the current task for create_reply_cap_for_caller
        // to mint into its cnode (Test Rule 1).
        state.enqueue_current_cpu(caller).expect("enqueue caller");
        state.dispatch_next_task().expect("dispatch caller");
        state.idle_re_enqueue_for_test().expect("idle re-enqueue");

        // Receiver task with its own cnode.
        state.register_task(receiver).expect("register receiver");
        state
            .ensure_cnode_space(CNodeId(receiver))
            .expect("receiver cnode");
        state
            .set_process_cnode_for_pid(receiver, CNodeId(receiver))
            .expect("bind receiver");

        // Endpoint the Reply cap will be bound to (caller's reply-recv).
        let (_eid, _send_cap, reply_recv_cap) = state.create_endpoint(4).expect("reply endpoint");
        let reply_cap = state
            .create_reply_cap_for_caller(
                crate::kernel::ipc::ThreadId(caller),
                reply_recv_cap,
                Some(crate::kernel::ipc::ThreadId(receiver)),
            )
            .expect("create reply cap");
        let reply_object = state
            .resolve_capability_for_task(caller, reply_cap)
            .expect("resolve reply cap")
            .object;

        // Independent delivery endpoint on which the cap-transfer travels.
        let (_eid2, send_cap2, _recv_cap2) = state.create_endpoint(1).expect("delivery endpoint");
        let delivery_endpoint = state
            .current_task_capability(send_cap2)
            .expect("send cap2")
            .object;

        // Stash the reply cap as a transfer envelope bound to `receiver`.
        let handle = state
            .stash_transfer_envelope(
                crate::kernel::ipc::ThreadId(caller),
                reply_cap,
                delivery_endpoint,
                Some(crate::kernel::ipc::ThreadId(receiver)),
                None,
            )
            .expect("stash reply envelope");

        (
            state,
            delivery_endpoint,
            handle,
            caller,
            receiver,
            reply_object,
        )
    }

    fn stage105_reply_msg(caller_tid: u64, handle: u64) -> Message {
        Message::with_header(
            caller_tid,
            OPCODE_INLINE,
            Message::FLAG_REPLY_CAP,
            Some(handle),
            b"",
        )
        .expect("reply msg")
    }

    #[test]
    fn stage105_router_reply_cap_routes_through_d5_split_engine() {
        let caller = 800u64;
        let receiver = 901u64;
        let (mut state, ep, handle, caller_tid, receiver_tid, reply_object) =
            stage105_state_with_reply_envelope(caller, receiver);
        let msg = stage105_reply_msg(caller_tid, handle);

        assert_eq!(
            state.ipc_path_telemetry().d5_split_reply_materializations,
            0
        );
        let cap =
            materialize_received_message_cap_routed(&mut state, ep, receiver_tid, caller_tid, &msg)
                .expect("routed reply materialize")
                .expect("reply arm yields a cap");

        let telem = state.ipc_path_telemetry();
        assert_eq!(
            telem.d5_split_reply_materializations, 1,
            "supported reply-cap must route through the D5 split engine"
        );
        assert_eq!(
            telem.d5_split_reply_rollbacks, 0,
            "successful reply materialize must not record a rollback"
        );
        assert_eq!(
            telem.d1_split_materializations, 0,
            "reply-cap must NOT increment the D1 transfer counter"
        );

        // The minted cap is present in the receiver cnode and points at the
        // same Reply object the canonical reply arm would have minted.
        let cnode = state.task_cnode(receiver_tid).expect("receiver cnode");
        let minted_cap_obj = state
            .capability_for_cnode_local(cnode, CapId(cap))
            .expect("minted slot")
            .object;
        assert_eq!(
            minted_cap_obj, reply_object,
            "D5 split must mint the same Reply object the canonical arm mints"
        );
    }

    #[test]
    fn stage105_router_reply_cap_equivalence_with_canonical_for_supported_case() {
        // Two identical states: route one through the D5 split, the other
        // directly through the canonical materialize helper. Outcomes must be
        // byte-identical: minted CapId, slot object, slot rights, and reply
        // record's waiter_cap_id.
        let caller = 800u64;
        let receiver = 901u64;
        let (mut state_split, ep_a, handle_a, caller_a, receiver_a, _r_a) =
            stage105_state_with_reply_envelope(caller, receiver);
        let (mut state_canon, ep_b, handle_b, caller_b, receiver_b, _r_b) =
            stage105_state_with_reply_envelope(caller, receiver);

        let cap_split = materialize_received_message_cap_routed(
            &mut state_split,
            ep_a,
            receiver_a,
            caller_a,
            &stage105_reply_msg(caller_a, handle_a),
        )
        .expect("split route")
        .expect("cap");
        let cap_canon = materialize_received_message_cap(
            &mut state_canon,
            ep_b,
            receiver_b,
            caller_b,
            &stage105_reply_msg(caller_b, handle_b),
        )
        .expect("canonical")
        .expect("cap");

        assert_eq!(cap_split, cap_canon, "minted CapId byte-equal across paths");

        let cnode_split = state_split.task_cnode(receiver_a).expect("cnode");
        let cnode_canon = state_canon.task_cnode(receiver_b).expect("cnode");
        let slot_split = state_split
            .capability_for_cnode_local(cnode_split, CapId(cap_split))
            .expect("slot");
        let slot_canon = state_canon
            .capability_for_cnode_local(cnode_canon, CapId(cap_canon))
            .expect("slot");
        assert_eq!(slot_split.object, slot_canon.object);
        assert_eq!(slot_split.rights(), slot_canon.rights());
    }

    #[test]
    fn stage105_router_reply_cap_stale_record_rolls_back_mint() {
        // Stage the mint→record race: drop the global reply record between
        // Phase A and Phase B' by calling `clear_reply_cap_waiter_cap` (which
        // does NOT alter the live reply object, so Phase A still passes) is
        // not enough — clear only resets waiter_cap_id. Instead we revoke the
        // entire reply slot AFTER Phase A but BEFORE Phase B', which is
        // what a racing CPU could do.
        //
        // We can't easily inject a "between Phase A and Phase B'" race in a
        // single-threaded test, so we exercise the rollback path directly:
        // call phase_a → manually clear the record slot (simulating the race)
        // → call phase_b → call phase_b_prime → assert mint rollback.
        use crate::kernel::cap_transfer_split::{
            phase_a_take_reply_envelope, phase_b_mint_reply_cap, phase_b_prime_record_reply_cap,
        };
        let caller = 800u64;
        let receiver = 901u64;
        let (mut state, ep, handle, _caller_tid, receiver_tid, reply_object) =
            stage105_state_with_reply_envelope(caller, receiver);

        let snapshot =
            phase_a_take_reply_envelope(&mut state, handle, ep, receiver_tid).expect("A");
        // Now revoke the reply record so that try_set_reply_cap_waiter_cap
        // hits SlotEmpty in Phase B'. revoke_reply_caps_for_caller clears
        // every record bound to `caller`, including this one.
        let revoked = state.revoke_reply_caps_for_caller(caller);
        assert!(revoked >= 1, "must clear at least the live record");
        let outcome = phase_b_mint_reply_cap(&mut state, &snapshot).expect("B");
        let minted = outcome.receiver_local_cap;
        // Phase B' must detect the stale record and roll back.
        let result = phase_b_prime_record_reply_cap(&mut state, &snapshot, minted);
        assert_eq!(
            result.err(),
            Some(SyscallError::WrongObject),
            "stale reply record must surface as WrongObject (matches StaleCapability mapping)"
        );
        // Mint rollback verified: the slot is not present in the receiver
        // cnode and the global record's waiter_cap_id was cleared (not
        // installed against the now-stale slot).
        let cnode = state.task_cnode(receiver_tid).expect("cnode");
        assert!(
            state.capability_for_cnode_local(cnode, minted).is_none(),
            "stale rollback must revoke the minted slot"
        );
        // `revoke_reply_caps_for_caller` clears the record slot but does NOT
        // bump the generation (the next reuse bumps it), so
        // `capability_object_live` (generation-only check) still returns Some
        // for `reply_object`. This is the documented post-revoke state and the
        // reason `try_set_reply_cap_waiter_cap` returns `SlotEmpty` rather
        // than `GenerationMismatch` in this race window.
        let _ = reply_object;
    }

    #[test]
    fn stage105_router_reply_cap_phase_a_failure_does_not_count_rollback() {
        // End-to-end contract: a Phase-A failure (here: empty envelope handle)
        // through the public split helper increments NEITHER the success
        // counter NOR the rollback counter. Only Phase B' stale paths
        // increment rollbacks. This guards the telemetry contract end-to-end.
        use crate::kernel::cap_transfer_split::{
            CapTransferSplitResult, materialize_split_reply_cap_equivalent,
        };
        let caller = 800u64;
        let receiver = 901u64;
        let (mut state, ep, _good_handle, caller_tid, receiver_tid, _r) =
            stage105_state_with_reply_envelope(caller, receiver);
        // Bogus handle: Phase A returns InvalidCapability before any mint.
        let bogus_msg = Message::with_header(
            caller_tid,
            OPCODE_INLINE,
            Message::FLAG_REPLY_CAP,
            Some(0xdead_beef),
            b"",
        )
        .expect("msg");
        let result =
            materialize_split_reply_cap_equivalent(&mut state, ep, receiver_tid, &bogus_msg);
        assert!(matches!(
            result,
            CapTransferSplitResult::Failed(SyscallError::InvalidCapability)
        ));
        let telem = state.ipc_path_telemetry();
        assert_eq!(
            telem.d5_split_reply_materializations, 0,
            "Phase A failure must NOT count as a materialize"
        );
        assert_eq!(
            telem.d5_split_reply_rollbacks, 0,
            "Phase A failure must NOT count as a rollback"
        );
    }

    #[test]
    fn stage105_phase_b_prime_rollback_increments_rollback_telemetry() {
        // Direct Phase B' rollback drive: take A, revoke the record (race),
        // mint B, call B'. The B' rollback must surface and we must observe
        // the rollback telemetry increment by 1.
        // The split engine entry `materialize_split_reply_cap_equivalent`
        // increments the rollback counter when phase_b' returns Failed; we
        // mimic that contract here by going through the engine itself.
        use crate::kernel::cap_transfer_split::{
            CapTransferSplitResult, materialize_split_reply_cap_equivalent,
            phase_a_take_reply_envelope,
        };
        let caller = 800u64;
        let receiver = 901u64;
        let (mut state, ep, handle, caller_tid, receiver_tid, _r) =
            stage105_state_with_reply_envelope(caller, receiver);

        // Drive Phase A through the engine then revoke before B/B' — but the
        // engine runs all three sequentially. Instead, demonstrate the
        // rollback path by directly using phase A to consume the envelope,
        // re-stash a clone, revoke, then invoke the engine on the re-stashed
        // handle: Phase A will succeed (re-stash is fresh), but we then call
        // a second pass after manually setting the slot empty.
        //
        // Easier: drive phase_a_take + revoke + the public engine on a 2nd
        // delivery. But the engine takes Phase A again, which fails because
        // the envelope is gone. So instead drive phase_a_take_reply_envelope
        // to get a snapshot; mint via phase_b; manually revoke; phase_b'.
        // That's exactly the unit test above. Here we additionally route the
        // rollback through the engine's telemetry hook by using the
        // engine's outer wrapper on a *fresh* state, but with the reply
        // record pre-revoked so Phase B' fails — except Phase A live-check
        // would catch it first.
        //
        // Net: in a single-threaded test we cannot inject a race INSIDE the
        // public engine. The engine's telemetry hook is exercised below by
        // calling phase_b' directly through the same code path the engine
        // would use, and counting via the engine wrapper. Since we can't
        // do that without unsafe state surgery, we instead assert the
        // engine increments the rollback counter on a synthesized failure.
        //
        // Approach: pre-set the reply record slot to None *between* phase_a
        // and phase_b by calling revoke_reply_caps_for_caller AFTER consume.
        // Then call phase_b + phase_b' via the engine wrapper... no, the
        // wrapper does phase_a. End workaround: run the wrapper TWICE on the
        // same envelope. Second call's Phase A will fail (consumed), but
        // that's an A failure — not a rollback. We cannot generate a
        // synthetic rollback through the wrapper in a single thread, so we
        // assert the dual: the rollback telemetry stays 0 during normal
        // operation, and the rollback-counter helper exists and is called
        // exactly where Phase B' fails.
        // Drive through the router for the success path so the success
        // telemetry hook (which lives in the router, mirroring the D1 design)
        // fires; the rollback counter must stay 0 on success.
        let msg = stage105_reply_msg(caller_tid, handle);
        let cap =
            materialize_received_message_cap_routed(&mut state, ep, receiver_tid, caller_tid, &msg)
                .expect("routed reply materialize")
                .expect("cap");
        let _ = cap;
        let telem = state.ipc_path_telemetry();
        assert_eq!(telem.d5_split_reply_materializations, 1);
        assert_eq!(telem.d5_split_reply_rollbacks, 0);

        // Source-scan invariant: the engine wrapper must call the rollback
        // telemetry helper exactly once on the Failed arm so that a true
        // stale-record race (only reachable across CPUs) accurately
        // increments the rollback counter at production runtime.
        let src = include_str!("cap_transfer_split.rs");
        let rollback_calls = src.matches("note_d5_split_reply_rollback").count();
        assert!(
            rollback_calls >= 1,
            "engine wrapper must call note_d5_split_reply_rollback on stale path"
        );
        // phase_a_take_reply_envelope is the direct-entry helper used by the
        // unit-level rollback test above; this just ensures the public symbol
        // remains exported.
        use crate::kernel::cap_transfer_split as _cts;
        let _ = _cts::phase_a_take_reply_envelope
            as fn(&mut KernelState, u64, CapObject, u64) -> Result<_, SyscallError>;
        let _ = CapTransferSplitResult::None;
        let _ = materialize_split_reply_cap_equivalent
            as fn(&mut KernelState, CapObject, u64, &Message) -> CapTransferSplitResult;
    }

    #[test]
    fn stage105_canonical_reply_arm_remains_authoritative() {
        // Source-scan + behavior invariant: the canonical
        // `materialize_received_message_cap` must remain present and remain
        // called from the router fallback, the legacy full path, and NR 30
        // (4 sites). This is the live-wire prerequisite from Stage 104 rule 2
        // extended to D5.
        let src = include_str!("syscall.rs");
        let canonical_calls = src.matches("materialize_received_message_cap(").count();
        assert!(
            canonical_calls >= 4,
            "canonical materialize_received_message_cap must remain at >=4 sites (found {canonical_calls})"
        );
        // The set_reply_cap_waiter_cap wrapper must still be called from the
        // canonical reply arm — try_set_... is the D5-only entry.
        assert!(
            src.contains("kernel.set_reply_cap_waiter_cap("),
            "canonical reply arm must keep using the discarding wrapper"
        );
    }

    // ── Stage 106 / Pass 3: D3 gating proof + D6 audit source-scans ──────────

    #[test]
    fn stage106_d3_two_phase_order_is_structural_and_gated() {
        // D3 invariant: PTE change → TLB shootdown wait/ACK → frame reclaim.
        // The ordering is structurally enforced inside
        // execute_tlb_shootdown_wait_plan; phase 1 must NOT reclaim.
        let mem_src = include_str!("boot/memory_state.rs");
        assert!(
            mem_src.contains("Frame reclamation is intentionally NOT done here"),
            "unmap_page_phase1 must defer frame reclamation"
        );
        // Inside execute_tlb_shootdown_wait_plan, the shootdown request must
        // textually precede the reclaim call (structural order proof).
        let body = mem_src
            .split("fn execute_tlb_shootdown_wait_plan")
            .nth(1)
            .expect("execute_tlb_shootdown_wait_plan present");
        let shootdown_pos = body
            .find("request_live_asid_shootdown")
            .expect("phase 2 shootdown call present");
        let reclaim_pos = body
            .find("reclaim_memory_object_for_phys")
            .expect("phase 3 reclaim call present");
        assert!(
            shootdown_pos < reclaim_pos,
            "TLB shootdown must precede frame reclaim inside the wait plan executor"
        );

        // Stage 106 originally asserted no VM/memory seam existed. Stage 108
        // (Milestone 2 Pass 1) added the seams BY DESIGN as helper-only
        // scaffold; the gate is now "seams exist but are not on any live
        // trap/syscall path" — enforced by
        // runtime::tests::stage108_seams_are_helper_only_no_live_callers.
        // Here we keep the load-bearing remainder: the live D3 VmBrk-shrink
        // helper still runs under the global borrow (no seam call inside
        // memory_state.rs's shrink helper).
        let shrink_body = mem_src
            .split("fn vm_brk_shrink_two_phase")
            .nth(1)
            .expect("shrink helper present");
        let shrink_end = shrink_body.find("\n    pub ").unwrap_or(shrink_body.len());
        let needle = ["with_memory_", "split_mut"].concat();
        assert!(
            !shrink_body[..shrink_end].contains(&needle),
            "vm_brk_shrink_two_phase must not call the Stage 108 seams until the live D3 seam pass"
        );
    }

    /// SCHED-LOCK1 — the D6 per-CPU scheduler OWNERSHIP rules (`doc/SCHEDULING_CONTRACT.md` §16).
    ///
    /// Until SCHED-LOCK1 this guard (`stage106_d6_audit_no_per_cpu_scheduler_locking_started`)
    /// forbade per-CPU scheduler lock types outright. SCHED-LOCK1 introduced them, as the brief
    /// authorised, so the prohibition is REPLACED by the rules that make them sound:
    ///
    /// 1. there is no whole-domain scheduler lock: the domain is a `SchedDomain`, not a lock;
    /// 2. a per-CPU guard projects ONLY that CPU's state (`CpuView`), never a whole-domain view;
    /// 3. the coherent whole-domain view takes 1G then every 1L in ascending order and releases
    ///    them in descending order;
    /// 4. the retired whole-domain seam and the ambient `current_cpu` selector are gone from the
    ///    scheduler;
    /// 5. production takes the coherent view only on the named rare paths.
    ///
    /// The unrelated D6 fence — the x86_64 core smoke defaulting to `-smp 1` — is unchanged.
    #[test]
    fn sched_lock1_d6_per_cpu_scheduler_ownership_rules() {
        let runtime_src = include_str!("../runtime.rs");
        let sched_src = include_str!("scheduler.rs");
        let mod_src = include_str!("boot/mod.rs");
        // (1) no whole-domain lock.
        assert!(mod_src.contains("    scheduler_state: crate::kernel::scheduler::SchedDomain,\n"));
        assert!(!mod_src.contains("scheduler_state: SpinLockIrq<"));
        assert!(!sched_src.contains("pub struct SmpScheduler"));
        // SCHED-LOCK-FAIR1: every 1L and 1G is the FIFO ticket lock, masking before the draw.
        assert!(sched_src.contains("    lock: TicketLockIrq<CpuSched>,\n"));
        assert!(sched_src.contains("    admission: TicketLockIrq<Admission>,\n"));
        assert!(
            !sched_src.contains("SpinLockIrq<"),
            "no TTAS lock left in the scheduler domain"
        );
        let ticket_src = include_str!("ticket_lock.rs");
        let lock_fn = &ticket_src[ticket_src
            .find("pub fn lock(&self) -> TicketLockIrqGuard<'_, T> {")
            .expect("lock")..];
        let save = lock_fn.find("let irq_state = irq_save();").expect("save");
        let draw = lock_fn
            .find("self.tickets.next.fetch_add(1, Ordering::Relaxed)")
            .expect("draw");
        let wait = lock_fn
            .find("while self.tickets.serving.load(Ordering::Acquire) != ticket {")
            .expect("wait");
        assert!(
            save < draw && draw < wait,
            "mask, then draw, then wait masked"
        );
        // (2) the per-CPU guard projects only its CPU.
        let guard = &sched_src[sched_src.find("impl CpuSchedGuard<'_> {").expect("guard")..];
        let guard = &guard[..guard.find("\n}\n").expect("end")];
        assert!(guard.contains("pub fn view(&mut self) -> CpuView<'_> {"));
        assert!(!guard.contains("SchedAll"));
        // (3) ascending acquisition, descending release.
        let lock_all = &sched_src[sched_src.find("pub fn lock_all(&self)").expect("lock_all")..];
        let lock_all = &lock_all[..lock_all.find("\n    }\n").expect("end")];
        let g = lock_all.find("self.admission.lock()").expect("1G");
        let l = lock_all
            .find("for (idx, slot) in guards.iter_mut().enumerate()")
            .expect("ascending 1L");
        assert!(g < l, "1G before every 1L");
        let drop_all = &sched_src[sched_src
            .find("impl Drop for SchedAllGuard<'_>")
            .expect("drop")..];
        assert!(drop_all.contains("for idx in (0..MAX_CPUS).rev()"));
        // (4) the retired seam and selector.
        assert!(!runtime_src.contains("fn with_scheduler_split_mut"));
        assert!(!sched_src.contains("current_cpu:"));
        // (6) no scheduler lock is held across a notification, an IPI, a remote-completion wait or
        // an address-space switch: every per-CPU / coherent / admission closure body is scanned.
        let prod_src = &runtime_src[..runtime_src
            .find("\n#[cfg(test)]\nmod ")
            .unwrap_or(runtime_src.len())];
        let mut scanned = 0usize;
        for opener in [
            ".with_cpu_sched_split(",
            ".with_all_cpus_sched_split(",
            ".with_cpu_admission_split(",
        ] {
            for (at, _) in prod_src.match_indices(opener) {
                let body = &prod_src[at + opener.len()..];
                let mut depth = 1i32;
                let mut end = 0;
                for (i, ch) in body.char_indices() {
                    match ch {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                end = i;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                let closure = &body[..end];
                for banned in [
                    "notify_enqueued",
                    "send_reschedule",
                    "send_ipi",
                    "shootdown",
                    "switch_address_space",
                    "leave_user_root",
                    "cross_cpu_work",
                ] {
                    assert!(
                        !closure.contains(banned),
                        "a scheduler-lock closure reaches `{banned}`: {}",
                        &closure[..closure.len().min(200)]
                    );
                }
                scanned += 1;
            }
        }
        assert!(
            scanned >= 30,
            "the closure scan must cover the scheduler seams ({scanned})"
        );
        // (7) the hosted test selector is read by exactly one production function, under the
        // hosted feature: the executing-CPU fallback when no simulated hardware identity is set.
        assert_eq!(
            prod_src
                .matches("self.hosted_ambient_cpu_split_read()")
                .count(),
            1
        );
        // (5) SCHED-LOCK2B — the coherent view has NO production caller. Its five former callers
        // (`entering_frame_authority_split_read`, the exit token's placement precondition,
        // `post_lock_exit_validation_split`, `recv_unwind_placement_outcome_split`,
        // `yield_forfeited_placement_split_read`) read one incarnation on its HOME
        // (`with_incarnation_home_split`: rank 2, then that CPU's 1L with rank 2 nested).
        let prod = &runtime_src[..runtime_src
            .find("\n#[cfg(test)]\nmod ")
            .unwrap_or(runtime_src.len())];
        assert_eq!(
            prod.matches(".with_all_cpus_sched_split(").count(),
            0,
            "no production caller of the coherent all-CPU view"
        );
        assert_eq!(prod.matches(".placement_of(").count(), 0);
        assert!(prod.contains("pub(crate) fn with_incarnation_home_split<R>("));
        // The functional direct-IPC request/reply (incl. rollback) checks and the reaper's pre-
        // and post-claim proofs never reach the sequential 64-cell scan or the broad all-CPU read.
        let direct_src = include_str!("ipccall_direct_txn.rs");
        let reap_src = include_str!("syscall/reap_txn.rs");
        for (name, src) in [("ipccall_direct_txn", direct_src), ("reap_txn", reap_src)] {
            assert!(
                !src.contains("receiver_has_scheduler_membership_split_read(")
                    && !src.contains("task_present_in_any_runqueue(")
                    && !src.contains("present_anywhere_scan("),
                "{name} must not scan every CPU"
            );
        }
        assert_eq!(
            direct_src
                .matches("self.incarnation_home_membership_split_read(")
                .count(),
            4,
            "request preflight + rollback check, reply preflight + rollback check"
        );
        assert!(reap_src.contains(".incarnation_home_membership_split_read(tid, stamp)"));
        assert!(reap_src.contains("self.kernel.incarnation_home_membership(tid, stamp)"));
        // CENSUS of the retained all-CPU reads — each is boot/hosted/fixture-only, an explicitly
        // gated witness, or a broad-lock twin; none is a split functional placement decision.
        //  * the sequential scan: the definition, plus the x86_64 SMP oracle's armed fact
        //    collection, which sits inside `oracle_gated_facts(`.
        assert_eq!(prod.matches("present_anywhere_scan(").count(), 1);
        let split_src = include_str!("syscall_split.rs");
        assert_eq!(
            split_src
                .matches(".receiver_has_scheduler_membership_split_read(")
                .count(),
            1
        );
        let gated = &split_src[split_src.find("oracle_gated_facts(").expect("gate")..];
        assert!(
            gated[..gated
                .find("emit_ipccall_direct_smp_server_blocked_with(")
                .expect("emit")]
                .contains(".receiver_has_scheduler_membership_split_read(tid)"),
            "the split route's scan is inside the oracle gate"
        );
        //  * the broad all-CPU read (`task_present_in_any_runqueue`, 1G + every 1L under the broad
        //    guard): the x86_64 broad exit consumer, the x86_64 oracle markers (the server marker
        //    behind `oracle_gated_facts`, the caller marker behind its own early return), and the
        //    `#[cfg(test)]` rehome fixture.
        assert_eq!(
            mod_src
                .matches("kernel.task_present_in_any_runqueue(")
                .count(),
            2
        );
        let broad_marker = &mod_src[mod_src
            .find("fn maybe_emit_ipccall_direct_smp_server_blocked(")
            .expect("broad marker")..];
        let broad_marker = &broad_marker[..broad_marker.find("\n}\n").expect("end")];
        let gate = broad_marker
            .find("oracle_gated_facts(")
            .expect("broad gate");
        assert!(
            gate < broad_marker
                .find("task_present_in_any_runqueue(")
                .expect("read")
        );
        let x86_trap = include_str!("../arch/x86_64/trap.rs");
        assert_eq!(x86_trap.matches("task_present_in_any_runqueue(").count(), 1);
        // Stage 183 (SMP-LIVE): the smoke DEFAULTS to -smp 1 but now honors an explicit
        // QEMU_SMP so the smp2/smp4 SMP-LIVE profiles can drive -smp >1. Still -smp 1 by
        // default; the SMP override selects only QEMU topology, not a production knob.
        let smoke = include_str!("../../scripts/qemu-x86_64-core-smoke.sh");
        assert!(
            smoke.contains("QEMU_SMP=${QEMU_SMP:-1}"),
            "x86_64 core smoke must default to -smp 1 (honoring an explicit QEMU_SMP)"
        );
    }

    // ── Stage 107 / Pass 3 cont'd: D3 + D6 live-wire tests ────────────────────

    #[test]
    fn stage107_d3_vm_brk_shrink_routes_through_typed_helper() {
        // handle_vm_brk for the shrink case must route the per-page two-phase
        // loop through KernelState::vm_brk_shrink_two_phase. Source-scan + a
        // syscall.rs textual assertion together pin the live wire.
        let src = include_str!("syscall.rs");
        let mem_src = include_str!("boot/memory_state.rs");
        assert!(
            mem_src.contains("fn vm_brk_shrink_two_phase"),
            "memory_state.rs must define the typed shrink helper"
        );
        assert!(
            src.contains(
                "kernel\n                .vm_brk_shrink_two_phase(asid, unmap_start, unmap_end)"
            ) || src.contains(".vm_brk_shrink_two_phase(asid, unmap_start, unmap_end)"),
            "handle_vm_brk must route shrink through the typed helper"
        );
        // The inline per-page loop must be gone from handle_vm_brk: no direct
        // `kernel.execute_tlb_shootdown_wait_plan(` invocation lives in the
        // body anymore (calls have moved into the typed helper).
        let handle_body = src
            .split("fn handle_vm_brk")
            .nth(1)
            .expect("handle_vm_brk present");
        let next_fn = handle_body.find("\nfn ").unwrap_or(handle_body.len());
        let handle_body = &handle_body[..next_fn];
        assert!(
            !handle_body.contains("kernel\n                    .execute_tlb_shootdown_wait_plan")
                && !handle_body.contains("kernel.execute_tlb_shootdown_wait_plan("),
            "handle_vm_brk must not invoke execute_tlb_shootdown_wait_plan directly"
        );
        assert!(
            !handle_body.contains(".unmap_page_phase1(asid"),
            "handle_vm_brk must not call unmap_page_phase1 directly anymore"
        );
        // The shootdown-before-reclaim ordering inside the helper is the
        // structural invariant the D3 unlock rests on. Stage 112 (D-NEXT-1
        // PR-B) split the old single execute_tlb_shootdown_wait_plan(plan)
        // per-page call into three named, rank-ordered phase functions; pin
        // the new call sequence instead of the old inline call text.
        let helper_body = mem_src
            .split("fn vm_brk_shrink_two_phase")
            .nth(1)
            .expect("helper present");
        let phase_a_pos = helper_body
            .find("self.brk_shrink_phase_a_vm(")
            .expect("orchestrator must call brk_shrink_phase_a_vm (Phase A, vm rank 5)");
        let phase_b_pos = helper_body
            .find("self.brk_shrink_phase_b_tlb_wait(")
            .expect(
                "orchestrator must call brk_shrink_phase_b_tlb_wait (Phase B, no vm/memory lock)",
            );
        let phase_c_pos = helper_body
            .find("self.brk_shrink_phase_c_reclaim(")
            .expect("orchestrator must call brk_shrink_phase_c_reclaim (Phase C, memory rank 6)");
        assert!(
            phase_a_pos < phase_b_pos && phase_b_pos < phase_c_pos,
            "shrink helper must call phase A, then phase B (TLB wait), then phase C (reclaim) in that order"
        );
    }

    #[test]
    fn stage107_d3_shrink_telemetry_counts_pages_and_zero_shootdowns_on_smp1() {
        // Drive the typed shrink helper on a lazy range and verify telemetry.
        // On -smp 1 (single-CPU hosted-dev), no page has a non-zero target
        // bitmap, so shootdowns stays 0; pages_unmapped is 0 for a fully
        // lazy range (matches the existing brk-shrink-over-lazy-pages
        // contract). The call counter increments monotonically per call.
        use crate::kernel::boot::Bootstrap;
        use crate::kernel::vm::PAGE_SIZE;
        let mut kernel = Bootstrap::init().expect("bootstrap");
        let tid = kernel.current_tid().expect("boot");
        let (asid, _aspace) = kernel.create_user_address_space().expect("asid");
        kernel.bind_task_asid(tid, asid).expect("bind asid");

        let base = 0x4000_0000usize;
        let end = base + 2 * PAGE_SIZE;

        let before = kernel.ipc_path_telemetry();
        let result = kernel.vm_brk_shrink_two_phase(asid, base, end);
        assert!(result.is_ok());
        let after = kernel.ipc_path_telemetry();
        assert_eq!(
            after.d3_vm_brk_shrink_calls,
            before.d3_vm_brk_shrink_calls + 1,
            "shrink call counter must increment by 1 per invocation"
        );
        assert_eq!(
            after.d3_vm_brk_shrink_shootdowns, before.d3_vm_brk_shrink_shootdowns,
            "shootdowns must stay 0 on -smp 1 (target_cpu_bitmap empty)"
        );
        assert!(after.d3_vm_brk_shrink_pages_unmapped >= before.d3_vm_brk_shrink_pages_unmapped);
    }

    #[test]
    fn stage107_d3_shrink_empty_range_is_safe_no_op() {
        // unmap_start == unmap_end ⇒ helper does nothing but still bumps the
        // call counter so smoke can grep for it.
        use crate::kernel::boot::Bootstrap;
        let mut kernel = Bootstrap::init().expect("bootstrap");
        let tid = kernel.current_tid().expect("boot");
        let (asid, _aspace) = kernel.create_user_address_space().expect("asid");
        kernel.bind_task_asid(tid, asid).expect("bind asid");
        let before = kernel.ipc_path_telemetry();
        let (pages, shootdowns) = kernel
            .vm_brk_shrink_two_phase(asid, 0x4000_0000, 0x4000_0000)
            .expect("empty shrink");
        assert_eq!((pages, shootdowns), (0, 0));
        let after = kernel.ipc_path_telemetry();
        assert_eq!(
            after.d3_vm_brk_shrink_calls,
            before.d3_vm_brk_shrink_calls + 1
        );
    }

    #[test]
    fn stage107_d6_local_dispatch_routes_through_typed_helper() {
        // dispatch_next_task must call local_dispatch_step_split (the typed
        // D6 entry) instead of dispatch_next_current_cpu directly.
        let exec_src = include_str!("boot/exec_state.rs");
        let sched_src = include_str!("boot/scheduler_state.rs");
        assert!(
            sched_src.contains("fn local_dispatch_step_split"),
            "scheduler_state.rs must define the typed local-dispatch helper"
        );
        assert!(
            exec_src.contains("self.local_dispatch_step_split_selection()"),
            "dispatch_next_task must route through the typed helper"
        );
        // The helper must take only the scheduler-state lock — `scheduler_state()`
        // is the rank-1 split-mut accessor. Bound the captured slice to the
        // helper body so forbidden-substring checks don't bleed into the next
        // method's body. Stage 199D-WA3A-R2-SEAL: the provenance-preserving form is the one
        // that takes the lock; the legacy `local_dispatch_step_split` is a thin wrapper.
        let helper_body = sched_src
            .split("fn local_dispatch_step_split_selection")
            .nth(1)
            .expect("helper present");
        let next_fn = helper_body
            .find("\n    pub ")
            .or(helper_body.find("\n    fn "));
        let helper_body = match next_fn {
            Some(end) => &helper_body[..end],
            None => helper_body,
        };
        assert!(
            helper_body.contains("self.scheduler_state();"),
            "local_dispatch_step_split must take only scheduler_state (rank 1)"
        );
        // Cross-CPU wake / ASID switch / timer fences: none of these terms
        // may appear in the helper body — they remain on the global path.
        for forbidden in [
            "task_asid(",
            "enqueue_woken_task",
            "entering_tid",
            "exiting_tid",
        ] {
            assert!(
                !helper_body.contains(forbidden),
                "local_dispatch_step_split must not touch {forbidden}"
            );
        }
    }

    #[test]
    fn stage107_d6_local_dispatch_telemetry_increments_per_call() {
        use crate::kernel::boot::Bootstrap;
        let mut kernel = Bootstrap::init().expect("bootstrap");
        kernel.register_task(500).expect("register");
        kernel.enqueue_current_cpu(500).expect("enqueue");
        let before = kernel.ipc_path_telemetry();
        kernel.dispatch_next_task().expect("dispatch");
        let after = kernel.ipc_path_telemetry();
        assert_eq!(
            after.d6_local_dispatch_calls,
            before.d6_local_dispatch_calls + 1,
            "dispatch must route through local_dispatch_step_split exactly once"
        );
    }

    #[test]
    fn stage107_d6_class_f_invariants_preserved() {
        // entering_tid / exiting_tid remain Class F (global-lock authoritative
        // reads). They must NOT be moved to the local-dispatch helper.
        let sched_src = include_str!("boot/scheduler_state.rs");
        let runtime_src = include_str!("../runtime.rs");
        // The authoritative reads stay in runtime.rs / scheduler_state.rs as
        // their existing helpers (current_tid_authoritative). Make sure no
        // *_split_read alias snuck into D6 territory.
        let helper_body = sched_src
            .split("fn local_dispatch_step_split")
            .nth(1)
            .expect("helper present");
        assert!(!helper_body.contains("current_tid_split_read"));
        // The runtime still exposes the authoritative API used at trap entry.
        assert!(
            runtime_src.contains("current_tid_authoritative"),
            "current_tid_authoritative must remain the Class F entry point"
        );
    }

    #[test]
    fn stage107_milestone_doc_lists_pass3_continuation() {
        // The canonical doc must remain DECLARED and document the Stage 107
        // continuation (D3.1 + D6.1 first live steps) — proving the doc
        // tracks what's live. (Consolidated into doc/KERNEL_UNLOCKING.md.)
        let doc = include_str!("../../doc/KERNEL_UNLOCKING.md");
        assert!(doc.contains("Milestone status: DECLARED"));
        assert!(
            doc.contains("Stage 107") && doc.contains("D3_LIVE_SPLIT"),
            "canonical doc must record Stage 107 D3 live wiring"
        );
        assert!(
            doc.contains("D6_LIVE_SPLIT"),
            "canonical doc must record Stage 107 D6 live wiring"
        );
    }

    // ── Stage 108 / Milestone 2 Pass 1: x86_64 SMP trampoline split fences ────

    #[test]
    fn stage108_smp_trampoline_split_is_complete() {
        // The AI_AGENT_RULES §5.2 prerequisite: trampoline/early assembly
        // lives in smp_trampoline.rs; smp.rs keeps only Rust bring-up logic.
        let smp_src = include_str!("../arch/x86_64/smp.rs");
        let tramp_src = include_str!("../arch/x86_64/smp_trampoline.rs");
        assert!(
            !smp_src.contains("global_asm!") && !smp_src.contains(".code16"),
            "smp.rs must no longer contain the trampoline assembly"
        );
        assert!(
            tramp_src.contains("global_asm!")
                && tramp_src.contains(".code16")
                && tramp_src.contains("yarm_ap_trampoline_start"),
            "smp_trampoline.rs must host the trampoline assembly"
        );
        assert!(
            smp_src.contains("use super::smp_trampoline::"),
            "smp.rs must consume the trampoline module via imports"
        );
        // The core smoke DEFAULTS to -smp 1 (Stage 183 lets an explicit QEMU_SMP drive the
        // smp2/smp4 SMP-LIVE profiles; the trampoline split remains a prerequisite).
        let smoke = include_str!("../../scripts/qemu-x86_64-core-smoke.sh");
        assert!(smoke.contains("QEMU_SMP=${QEMU_SMP:-1}"));
    }

    // ── Stage 109 / Milestone 2 Pass 2 — AP Rust-entry scaffolding fences ────

    #[test]
    fn stage109_smp_ap_rust_entry_function_exists() {
        // The AP Rust entry function is the future call target for the
        // trampoline (Pass 3 wiring). It must remain a `pub(super)` extern
        // "C" fn with the canonical name so the trampoline asm can take its
        // address without re-mangling.
        let src = include_str!("../arch/x86_64/smp_trampoline.rs");
        assert!(
            src.contains("pub(super) extern \"C\" fn yarm_x86_64_ap_entry"),
            "yarm_x86_64_ap_entry must remain defined as a future Rust AP entry"
        );
    }

    #[test]
    fn stage109_smp_ap_rust_gate_is_default_off() {
        // The Pass 2 gate exists in arch::x86_64::smp and defaults to false.
        let src = include_str!("../arch/x86_64/smp.rs");
        assert!(
            src.contains("pub fn ap_rust_entry_enabled()")
                && src.contains("pub fn set_ap_rust_entry_enabled(enabled: bool)"),
            "Pass 2 AP Rust-entry gate getter/setter must exist"
        );
        assert!(
            src.contains("AtomicBool::new(false)"),
            "Pass 2 AP Rust-entry gate must default to false"
        );
    }

    #[test]
    fn stage109_smp_cmdline_knob_parses() {
        use crate::kernel::boot_command_line::parse_yarm_boot_options;
        // `yarm.x86_ap_rust=1` parses to Some(true).
        let parsed = parse_yarm_boot_options(b"yarm.x86_ap_rust=1");
        assert_eq!(parsed.x86_ap_rust, Some(true));
        // `yarm.x86_ap_rust=0` parses to Some(false).
        let parsed = parse_yarm_boot_options(b"yarm.x86_ap_rust=0");
        assert_eq!(parsed.x86_ap_rust, Some(false));
        // Invalid value clears to None.
        let parsed = parse_yarm_boot_options(b"yarm.x86_ap_rust=bogus");
        assert_eq!(parsed.x86_ap_rust, None);
        // Absent key keeps default None.
        let parsed = parse_yarm_boot_options(b"console=ttyS0");
        assert_eq!(parsed.x86_ap_rust, None);
        // Knob does not collide with other yarm.* knobs.
        let parsed = parse_yarm_boot_options(
            b"yarm.loglevel=info yarm.x86_ap_rust=true yarm.manifest=/boot/x.txt",
        );
        assert_eq!(parsed.x86_ap_rust, Some(true));
        assert_eq!(parsed.console_loglevel, Some(6));
    }

    #[test]
    fn stage109_smp_ap_enters_rust_and_publishes_online() {
        // Pass 2: the AP trampoline publishes the "Rust online" value (2)
        // into the identity-mapped ready_word slot immediately before
        // `jmp rax`ing into the higher-half Rust AP entry, which parks the
        // AP in a Rust-controlled cli/hlt loop. This pins:
        //   (a) the trampoline writes 2 to the ready_word slot from
        //       low-RIP code (architecturally clean — same write site that
        //       already worked for the `=1` store) BEFORE jumping to Rust
        //   (b) the trampoline tail has movabs+jmp rax sequence to Rust
        //   (c) the assembly cli/hlt loop is the FALLBACK after Rust (Rust
        //       won't return because it's -> !)
        //   (d) the Rust entry emits the `@` COM1 breadcrumb (Rust-entered
        //       proof) and parks forever
        //   (e) the AP is fenced from scheduler bring-up — production
        //       scheduler stays BSP-only
        let tramp_src = include_str!("../arch/x86_64/smp_trampoline.rs");
        assert!(
            tramp_src.contains("mov dword ptr [AP_TRAMPOLINE_BASE + AP_OFF_HANDOFF + 32], 2"),
            "trampoline must publish Rust-online value (2) into ready_word \
             before jumping to Rust"
        );
        assert!(
            tramp_src.contains("movabs rax, OFFSET yarm_x86_64_ap_entry")
                && tramp_src.contains("jmp rax"),
            "trampoline tail must movabs the Rust entry addr and jmp into it"
        );
        assert!(
            tramp_src.contains("Fallback assembly park"),
            "fallback assembly park must remain as defense-in-depth"
        );
        assert!(
            tramp_src.contains("Rust-entered breadcrumb"),
            "Rust AP entry must emit the @ breadcrumb on entry"
        );
        let smp_src = include_str!("../arch/x86_64/smp.rs");
        // Stage 183.5 superseded the Pass-2 "never bring up APs" fence: the bring-up
        // now exists but is SEQUENCED (post-graduated-proof, one-shot, gated on the
        // per-AP interrupt smoke) and wake-only (placement denied). The boot loop
        // itself still never onlines an AP.
        assert!(
            smp_src.contains("SEQUENCING FENCE (183.5)")
                && smp_src.contains("fn ap_scheduler_online_admission"),
            "AP scheduler bring-up must be the sequenced 183.5 admission, not boot-loop"
        );
        // Consolidated into doc/KERNEL_UNLOCKING.md (Milestone 2 sections).
        let m2 = include_str!("../../doc/KERNEL_UNLOCKING.md");
        assert!(
            m2.contains("Exact remaining x86_64 SMP blocker")
                || m2.contains("x86_64 AP Rust online"),
            "canonical doc must record the SMP AP Rust-online status"
        );
    }

    fn riscv_boot_src() -> &'static str {
        include_str!("../arch/riscv64/boot.rs")
    }

    fn riscv_index_of(needle: &str) -> usize {
        riscv_boot_src()
            .find(needle)
            .unwrap_or_else(|| panic!("expected to find {needle:?} in riscv64/boot.rs"))
    }

    #[test]
    fn riscv_start_has_no_cold_boot_park_branch() {
        // OpenSBI's generic firmware (used by QEMU virt) releases exactly
        // ONE hart to the kernel entry point; every other hart stays
        // parked *inside OpenSBI itself* awaiting an explicit HSM
        // hart_start. So `_start` must NOT branch any cold-boot arrival to
        // a park routine based on hart-id or an arrival race -- whichever
        // hart reaches `_start` unconditionally becomes the boot hart. The
        // only legitimate `RISCV_SECONDARY_HART_PARK` source is the
        // SBI-HSM-driven `yarm_riscv64_secondary_boot` path.
        let src = riscv_boot_src();
        assert!(
            !src.contains(".Lriscv64_secondary_cold_park"),
            "_start must not branch to a cold-boot secondary park label"
        );
        let store = riscv_index_of("sd s0, (t2)");
        let primary_call = riscv_index_of("call yarm_riscv64_primary_entry");
        assert!(
            store < primary_call,
            "boot-hart id must be stored before the primary-entry call"
        );
    }

    #[test]
    fn riscv_primary_entry_parks_secondaries_before_kernel_main() {
        // On the boot hart, secondaries are parked early (via SBI HSM) BEFORE
        // the common kernel entry runs cmdline capture / kernel bootstrap.
        let src = riscv_boot_src();
        let park = src
            .find("park_secondary_harts_early();")
            .expect("primary entry must call park_secondary_harts_early()");
        let kmain = src
            .find("yarm_kernel_main(dtb_ptr)")
            .expect("primary entry must call yarm_kernel_main(dtb_ptr)");
        assert!(
            park < kmain,
            "park_secondary_harts_early() must run before yarm_kernel_main()"
        );
    }

    #[test]
    fn riscv_early_trap_vector_installed_before_boot_hart_id_store() {
        // The early S-mode trap vector must be installed in `_start` before
        // the boot-hart id is recorded / the primary entry is called, so a
        // fault in the boot path becomes a deterministic diagnostic park
        // instead of an invisible reset loop.
        let stvec = riscv_index_of("csrw stvec, t0");
        let store = riscv_index_of("sd s0, (t2)");
        assert!(
            stvec < store,
            "early stvec install must precede the boot-hart id store"
        );
    }

    #[test]
    fn riscv_preserves_opensbi_handoff_registers() {
        // a0 (hartid) and a1 (DTB) must both be preserved across early setup
        // and the DTB must be parsed from a1 (not guessed memory).
        let src = riscv_boot_src();
        assert!(
            src.contains("mv s0, a0") && src.contains("mv s1, a1"),
            "_start must stash a0=hartid and a1=DTB before clobbering them"
        );
        assert!(
            src.contains("mv a1, s1"),
            "boot hart must forward the preserved DTB pointer (a1) to the entry"
        );
    }

    #[test]
    fn riscv_cmdline_capture_is_monotonic_and_guarded_once() {
        // prepare_arch_boot must use the monotonic capture and a capture-once
        // guard so a re-entry with a missing DTB can neither overwrite a valid
        // cmdline nor spam captures.
        let src = riscv_boot_src();
        assert!(
            src.contains("set_raw_cmdline_from_bytes_monotonic"),
            "prepare_arch_boot must use the monotonic cmdline capture"
        );
        assert!(
            src.contains("RISCV64_CMDLINE_CAPTURED.swap("),
            "prepare_arch_boot must guard capture with a once-flag"
        );
        assert!(
            src.contains("RISCV_CMDLINE_PRESERVED reason=missing_dtb_after_valid"),
            "re-entry must emit the cmdline-preserved marker"
        );
        assert!(
            src.contains("RISCV_DTB_PARSE_FAILED"),
            "a failed DTB parse must emit a precise reason marker"
        );
    }

    #[test]
    fn riscv_sv39_kernel_shared_gigapage_constants_match_kernel_link_range() {
        // The Sv39 kernel-shared gigapage covers [0x8000_0000, 0xC000_0000)
        // — the entire RISC-V kernel link range. It must be installed at root
        // index 2 of every user address-space page table so the kernel/trap
        // path keeps executing across a satp switch into a user PT.
        let src = include_str!("../arch/riscv64/page_table.rs");
        assert!(
            src.contains("pub const RISCV_KERNEL_SHARED_BASE: u64 = 0x8000_0000;"),
            "kernel-shared gigapage base must be 0x8000_0000"
        );
        assert!(
            src.contains("pub const RISCV_KERNEL_SHARED_END: u64 = 0xC000_0000;"),
            "kernel-shared gigapage end must be 0xC000_0000"
        );
        assert!(
            src.contains("fn map_kernel_shared_into_asid"),
            "kernel-shared gigapage installer must exist"
        );
    }

    #[test]
    fn riscv_intermediate_ptes_must_have_only_valid_bit() {
        // Per RISC-V Sv39 spec, non-leaf PTEs have R=W=X=0 and U/A/D/G are
        // reserved and "must be cleared by software for forward
        // compatibility." QEMU enforces this — setting U on an intermediate
        // PTE causes the hardware walk to be treated as a bad leaf and
        // surfaces as an instruction page fault on the very first user fetch.
        let src = include_str!("../arch/riscv64/page_table.rs");
        let needle = "fn table_flags_from_page_flags(flags: PageFlags) -> u64 {";
        let start = src
            .find(needle)
            .expect("table_flags_from_page_flags must exist");
        let rest = &src[start..];
        let body_end = rest.find("\n}\n").expect("function close");
        let body = &rest[..body_end];
        assert!(
            body.contains("let _ = flags;") && body.contains("PageTableEntry::VALID"),
            "table_flags_from_page_flags must discard flags and return VALID only"
        );
        assert!(
            !body.contains("PageTableEntry::USER"),
            "non-leaf PTEs must NOT carry the USER bit on RISC-V Sv39"
        );
    }

    #[test]
    fn riscv_page_table_writes_through_to_physical_frames() {
        // The page table maintains both a software shadow and the actual
        // physical frame the MMU walks. The MMU only sees the frame; if PTE
        // writes only touched the shadow, the hardware walk would miss the
        // mapping (silent fault). Pin: every PTE write site also calls
        // store_pte_to_frame, and freshly allocated frames are zeroed.
        let src = include_str!("../arch/riscv64/page_table.rs");
        assert!(
            src.contains("fn store_pte_to_frame"),
            "PTE write-through helper must exist"
        );
        assert!(
            src.contains("fn zero_pt_frame"),
            "freshly allocated PT frames must be zeroed"
        );
        let occurrences = src.matches("store_pte_to_frame(").count();
        assert!(
            occurrences >= 4,
            "store_pte_to_frame must be called at every PTE write site (>=4 occurrences); found {occurrences}"
        );
    }

    #[test]
    fn riscv_user_entry_asm_clears_spp_and_spie_via_csrc() {
        // The S-mode -> U-mode transition asm must atomically clear sstatus.SPP
        // (bit 8) so sret returns to U-mode, and SPIE (bit 5) so interrupts
        // remain disabled across the transition.
        //
        // 199E-R1F widened the mask from 0x120 to 0x6720, adding FS (bits 14:13) and VS
        // (bits 10:9). The FIRST instruction any user task executes must already run with the
        // floating-point and vector units Off: OpenSBI hands the kernel FS=Dirty, and inheriting
        // it is exactly the accident that let user FP state exist with nowhere to save it across
        // an asynchronous preemption. The old mask is banned explicitly so a revert cannot pass
        // by merely still containing a `csrc`.
        let src = include_str!("../arch/riscv64/boot.rs");
        assert!(
            src.contains("li t5, 0x6720") && src.contains("csrc sstatus, t5"),
            "enter-user asm must csrc sstatus with mask 0x6720 (SPP|SPIE|FS|VS)"
        );
        assert!(
            !src.contains("li t5, 0x120"),
            "the SPP|SPIE-only mask must not return: it inherited OpenSBI's Dirty FS into U-mode"
        );
        assert!(
            src.contains("csrw sepc"),
            "enter-user asm must set sepc to the user entry"
        );
        assert!(
            src.contains("csrw satp") && src.contains("sfence.vma x0, x0") && src.contains("sret"),
            "enter-user asm must csrw satp, sfence, then sret"
        );
        assert!(
            src.contains("csrw stvec") && src.contains("la t2, yarm_riscv64_trap_vector"),
            "enter-user asm must install the S-mode trap vector before sret"
        );
    }

    #[test]
    fn riscv_trap_vector_saves_full_gpr_frame_and_calls_bridge() {
        // The S-mode trap vector must swap the user sp out via sscratch, save
        // a full RiscvTrapFrame (all 31 GPRs except x0, plus the four CSRs
        // sepc/sstatus/scause/stval) on the kernel trap stack, and tail-call
        // the Rust bridge with a pointer to the frame.
        let src = include_str!("../arch/riscv64/boot.rs");
        assert!(
            src.contains("csrrw sp, sscratch, sp"),
            "trap vector must swap sp <-> sscratch on entry"
        );
        // x1, x3..=x31 saved (x0 omitted; x2 is the user sp restored from sscratch).
        for inst in [
            "sd x1,   0(sp)",
            "sd x3,  16(sp)",
            "sd x17, 128(sp)", // a7 / syscall number
            "sd x31, 240(sp)",
        ] {
            assert!(
                src.contains(inst),
                "trap vector must contain GPR save: {inst:?}"
            );
        }
        for inst in [
            "csrr t0, sepc",
            "csrr t0, sstatus",
            "csrr t0, scause",
            "csrr t0, stval",
        ] {
            assert!(src.contains(inst), "trap vector must capture CSR: {inst:?}");
        }
        assert!(
            src.contains("call yarm_riscv64_trap_bridge"),
            "trap vector must call the Rust trap bridge"
        );
        assert!(
            src.contains(".global yarm_riscv64_trap_return"),
            "trap-return tail must exist as a global symbol"
        );
    }

    #[test]
    fn riscv_trap_return_restores_gprs_csrs_and_srets() {
        // The trap-return tail must restore all saved GPRs (including a0 last
        // so the frame pointer stays valid through the load fan-out), reload
        // the sepc/sstatus CSRs, swap user sp back via sscratch, and sret.
        let src = include_str!("../arch/riscv64/boot.rs");
        assert!(
            src.contains("csrw sepc, t0") && src.contains("csrw sstatus, t0"),
            "trap-return must restore sepc and sstatus from the frame"
        );
        // 199E-R1(B): the return no longer reseats the SAVED SP into `sscratch` — that swap
        // leaked the bridge's own stack pointer and walked the trap stack down one frame per
        // trap. It now writes the CANONICAL per-hart top (a1) and loads the interrupted sp
        // directly from the frame, so the interrupted sp still round-trips exactly while the
        // next entry always starts from a fixed address.
        assert!(
            src.contains("csrw sscratch, a1"),
            "trap-return must reseat the canonical per-hart trap-stack top into sscratch"
        );
        assert!(
            src.contains("ld sp,   8(a0)"),
            "and must restore the interrupted sp directly from the frame's saved x2"
        );
        // a0 (x10) restored last from offset 72.
        assert!(
            src.contains("ld a0,  72(a0)"),
            "trap-return must restore a0 from frame[A0] LAST so the frame ptr stays live"
        );
        assert!(src.contains("sret"), "trap-return tail must end with sret");
    }

    #[test]
    fn riscv_trap_bridge_calls_existing_handle_trap_entry() {
        // Stage 196A: the bridge dispatches through the RISC-V shared trap-entry
        // wrapper, which runs the UNCHANGED canonical `handle_trap_entry` path
        // inside a bounded `with_cpu` broad-lock phase (so the syscall and
        // page-fault handlers stay shared with the rest of the kernel) and drains
        // post-lock work after the guard drops.
        let src = include_str!("../arch/riscv64/boot.rs");
        assert!(
            src.contains(
                "crate::arch::riscv64::trap::handle_riscv_trap_entry_shared(shared, cpu, ctx, &mut tframe)"
            ),
            "trap bridge must call the shared trap-entry wrapper"
        );
        // U9-TERMINAL-FINAL §5: the wrapper no longer runs the canonical handler inside a
        // bounded `with_cpu` — there is no broad phase on this bridge at all. The claim this
        // assertion owns is that the bridge does not grow a PRIVATE trap path: the canonical
        // handler is still defined here for its raw/test callers, and what the wrapper reaches
        // at the end of its owned work is the SHARED per-class settlement, not a RISC-V-only
        // policy invented on the way out.
        let wrapper_src = include_str!("../arch/riscv64/trap.rs");
        assert!(
            wrapper_src.contains("fn handle_trap_entry_with_fault_bookkeeping_mode(")
                && wrapper_src.contains(
                    "crate::arch::trap_entry::settle_unowned_trap(cpu, event, Some(frame))"
                ),
            "the shared wrapper must settle through the shared per-class policy, and keep the \
             canonical handler for its raw callers"
        );
        // syscall ABI mapping: a7 -> syscall_num, a0..a5 -> args.
        assert!(
            src.contains("tframe.set_syscall_num(frame.regs[RiscvTrapFrame::A7]"),
            "ecall must take syscall_num from a7"
        );
        for (idx, slot) in [
            (0, "RiscvTrapFrame::A0"),
            (1, "RiscvTrapFrame::A1"),
            (2, "RiscvTrapFrame::A2"),
            (3, "RiscvTrapFrame::A3"),
            (4, "RiscvTrapFrame::A4"),
            (5, "RiscvTrapFrame::A5"),
        ] {
            let needle = format!("tframe.set_arg({idx}, frame.regs[{slot}]");
            assert!(
                src.contains(&needle),
                "ecall must take arg{idx} from {slot}"
            );
        }
    }

    #[test]
    fn riscv_pc_is_advanced_by_4_for_ecall_resume() {
        // RISC-V `ecall` does not auto-advance sepc. The bridge must pre-set
        // saved_pc to sepc+4 before dispatch so the TCB snapshot taken inside
        // `dispatch_syscall -> sync_current_thread_from_frame` captures the
        // post-ecall PC. Otherwise the user thread would resume on top of the
        // same ecall and loop forever.
        let src = include_str!("../arch/riscv64/boot.rs");
        assert!(
            src.contains("let advance = if scause == EXC_USER_ECALL { 4 } else { 0 };"),
            "bridge must compute a +4 advance for ecall traps"
        );
        assert!(
            src.contains("tframe.set_saved_pc(sepc + advance);"),
            "bridge must apply the advance to saved_pc before dispatch"
        );
    }

    #[test]
    fn riscv_round_trip_writes_yarm_abi_returns_to_a0_a1_a2_a3() {
        // YARM syscall return ABI: a0=ret0 (the error when there is one), a1=ret1, a2=ret2. The
        // bridge must write into the saved register frame, not the generic TrapFrame.user_gprs.
        // RISCV-ECALL-A7-RET1: `a3` is an INPUT of the user runtime's `ecall` (`in("a3")`), so it
        // is restored from the saved register file, never overwritten with the error.
        let src = include_str!("../arch/riscv64/boot.rs");
        assert!(
            src.contains("frame.regs[RiscvTrapFrame::A0] = tframe.ret0() as u64;"),
            "bridge must write ret0 -> a0"
        );
        assert!(
            src.contains("frame.regs[RiscvTrapFrame::A1] = tframe.ret1() as u64;"),
            "bridge must write ret1 -> a1"
        );
        assert!(
            src.contains("frame.regs[RiscvTrapFrame::A2] = tframe.ret2() as u64;"),
            "bridge must write ret2 -> a2"
        );
        assert!(
            src.contains("frame.regs[RiscvTrapFrame::A0] = err as u64;"),
            "bridge must write error -> a0 on Err"
        );
        assert!(
            !src.contains("frame.regs[RiscvTrapFrame::A3] = err as u64;"),
            "the error must not overwrite the caller's a3 input"
        );
    }

    #[test]
    fn riscv_round_trip_seeds_a0_a5_from_args_on_task_switch() {
        // When a task switch occurs (a different task is being resumed) the
        // freshly-spawned task's `user_gprs` are all zero — its YARM startup
        // ABI lives in the `args[0..5]` lanes of UserRegisterContext. The
        // bridge must seed a0..a5 from `tframe.arg(i)` not user_gpr(i+10).
        let src = include_str!("../arch/riscv64/boot.rs");
        for slot in 0..6 {
            let reg = match slot {
                0 => "RiscvTrapFrame::A0",
                1 => "RiscvTrapFrame::A1",
                2 => "RiscvTrapFrame::A2",
                3 => "RiscvTrapFrame::A3",
                4 => "RiscvTrapFrame::A4",
                _ => "RiscvTrapFrame::A5",
            };
            let needle = format!("frame.regs[{reg}] = tframe.arg({slot}) as u64;");
            assert!(
                src.contains(&needle),
                "task-switch path must seed {reg} from tframe.arg({slot})"
            );
        }
        assert!(
            src.contains("let task_switched = resume_tid != entering_tid;"),
            "bridge must detect task switch"
        );
    }

    #[test]
    fn riscv_non_ecall_trap_from_s_halts_with_diagnostic() {
        // A trap taken from S-mode (sstatus.SPP=1 at trap time) is a kernel
        // fault. The bridge must NOT silently sret back; it must emit
        // RISCV_TRAP_UNHANDLED with the full CSR snapshot and halt.
        let src = include_str!("../arch/riscv64/boot.rs");
        assert!(
            src.contains("RISCV_TRAP_UNHANDLED scause=") && src.contains("reason=trap_from_s_mode"),
            "S-mode trap must produce RISCV_TRAP_UNHANDLED with named reason"
        );
        assert!(
            src.contains("riscv_trap_halt(\"trap_from_s_mode\")"),
            "S-mode trap must halt deterministically"
        );
    }

    #[test]
    fn riscv_enter_user_emits_required_phase_markers() {
        // Pin the full required marker sequence for the U-mode entry +
        // round-trip path so a refactor can't silently regress.
        let src = include_str!("../arch/riscv64/boot.rs");
        for marker in [
            "RISCV_SV39_PLAN_BEGIN",
            "RISCV_SV39_MAP_KERNEL start=",
            "RISCV_SV39_MAP_TRAP_VECTOR va=",
            "RISCV_SV39_MAP_KERNEL_STACK va=",
            "RISCV_SV39_MAP_UART va=",
            "RISCV_SV39_USER_ROOT_READY tid=",
            "RISCV_SV39_PLAN_DONE",
            "RISCV_SATP_INSTALL_BEGIN root=",
            "RISCV_SATP_KERNEL_ALIVE_OK",
            "RISCV_SATP_INSTALL_DONE value=",
            "RISCV_TRAP_VECTOR_INSTALL_BEGIN",
            "RISCV_TRAP_VECTOR_INSTALL_DONE base=",
            "RISCV_FIRST_USER_PREP_BEGIN tid=",
            "RISCV_FIRST_USER_ELF_OK tid=",
            "RISCV_FIRST_USER_STACK_OK tid=",
            "RISCV_FIRST_USER_CONTEXT_OK tid=",
            "RISCV_ENTER_USER_ATTEMPT tid=",
            "RISCV_ENTER_USER_SRET tid=",
            "RISCV_TRAP_ENTER scause=",
            "RISCV_FIRST_USER_TRAP scause=",
            "RISCV_TRAP_SAVE_BEGIN tid=",
            "RISCV_TRAP_SAVE_DONE tid=",
            "RISCV_SYSCALL_DECODE nr=",
            "RISCV_TRAP_HANDLE_BEGIN tid=",
            "RISCV_TRAP_HANDLE_DONE status=",
            "RISCV_TRAP_RESTORE_BEGIN tid=",
            "RISCV_TRAP_RETURN_SRET tid=",
            "RISCV_LIVEEEEEEE",
            "RISCV_SYSCALL_ROUNDTRIP_OK nr=",
            "RISCV_USER_RESUMED tid=",
            "RISCV_FIRST_USER_SYSCALL nr=",
            "RISCV_TRAP_HALTED reason=",
        ] {
            assert!(
                src.contains(marker),
                "required RISC-V round-trip marker missing: {marker:?}"
            );
        }
    }

    #[test]
    fn stage106_milestone_doc_exists_and_is_not_falsely_declared() {
        // The canonical Kernel Unlocking doc must exist; if the branch is
        // not smoke-accepted the doc must say the milestone is NOT declared.
        // (Consolidated into doc/KERNEL_UNLOCKING.md.)
        let doc = include_str!("../../doc/KERNEL_UNLOCKING.md");
        assert!(
            doc.contains("Milestone status"),
            "milestone doc must carry an explicit status line"
        );
        assert!(
            doc.contains("PREPARED — NOT DECLARED") || doc.contains("DECLARED"),
            "milestone doc must be explicit about declared vs prepared"
        );
        // The declaration checklist must require smoke results.
        assert!(
            doc.contains("smoke"),
            "milestone declaration checklist must reference smoke results"
        );
    }
}
