// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! Stage 188A — typed dispatch-return delivery channel.
//!
//! Stage 187D established the architectural blocker: the shared blocked-waiter
//! delivery engine (`complete_blocked_recv_for_waiter`) and the other IPC
//! delivery paths run inside the single main-dispatch `with_cpu` closure with no
//! `SharedKernel`-level owner, so they cannot drop the broad `&mut KernelState`
//! borrow to call the Stage 186E / 186D2 / 186D3 seams. This module introduces
//! the prerequisite: a **typed, by-value channel** by which a syscall/IPC handler
//! running under the broad borrow can hand *post-boundary work* back to runtime,
//! which executes it **after** the borrow is dropped, through `&SharedKernel`
//! seams.
//!
//! The channel reuses the proven Stage 117 per-CPU stash idiom
//! (`PerCpuSwitchPlanStash`): a handler stashes a [`DispatchPostWork`] under the
//! broad borrow; the trap entry drains it right after `with_cpu` returns (the
//! same post-`with_cpu` execution point the D2/D6 drains already use).
//!
//! # Stage 188A scope — infrastructure only
//!
//! No live handler produces post-work in this stage: every syscall path leaves
//! the stash empty, so the drain is a no-op and there is **zero runtime behavior
//! change** (the drain emits only a one-shot `DISPATCH_RETURN_CHANNEL_READY
//! mode=helper_only`). The [`DispatchPostWork::BlockedWaiterPlainDelivery`]
//! variant and its executor are complete and unit-tested (via the 186E copy
//! seam) but are **produced by nothing live** — a future stage wires the
//! blocked-waiter call sites to produce it. Reply-cap materialization stays
//! blocked by `reply_cap_ipc_rank_inversion`; cap-transfer / fault delivery
//! variants are future extensions.
//!
//! # Invariants
//!
//! [`DispatchPostWork`] is **by value only**: no `&mut KernelState`, no borrowed
//! subsystem references, and no sender-local `CapId` as receiver authority (the
//! only wired variant is a *plain, no-cap* delivery, so it carries no cap at
//! all).

use super::capabilities::{CNodeId, CapId, CapObject, CapRights};
use super::ipc::{Message, ThreadId};
use super::task::RecvAbiVariant;
use super::vm::Asid;

/// DIRECT3-CAP-FINAL — the reply lifecycle a cap-bearing direct reply still owes when its
/// delivery is deferred to the drain.
///
/// A cap-bearing reply cannot settle its terminal under the syscall. Materializing the
/// transferred capability and copying the caller's payload and metadata are the last steps
/// that may still fail, and both run in the executor; committing the terminal, revoking the
/// one-shot authority or releasing the record before them would make a failure unrecoverable
/// — the reply would be spent with nothing delivered.
///
/// So the syscall claims the terminal and hands the REST of the lifecycle here, by value,
/// exactly like every other snapshot in this module. Holding a [`TerminalOwner`] across the
/// drain is what makes the deferral safe rather than merely late: the token is minted only by
/// a winning `try_claim_*`, cannot be forged outside `terminal_ownership`, and carries the
/// exact epoch — so no competitor can settle this record while the continuation is in flight,
/// and a stale token cannot settle it afterwards.
///
/// Present only on a reply-origin delivery. An `IpcSend`-origin ordinary-cap delivery carries
/// `None` and behaves exactly as before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReplyTerminalContinuation {
    /// The exact reply-record incarnation this reply owns.
    pub(crate) record_index: usize,
    pub(crate) record_generation: u64,
    /// The exclusive terminal claim the syscall won and did NOT settle. The executor
    /// commits it on success and releases it on a retryable failure.
    pub(crate) terminal_owner: crate::kernel::terminal_ownership::TerminalOwner,
    /// The one-shot reply authority (both CNode slots), snapshotted before any mutation so a
    /// recycled record can never hand out another transaction's identities.
    pub(crate) authority: crate::kernel::boot::ReplyAuthoritySlots,
    /// The replying server incarnation — the reverse-link owner and revoke subject.
    pub(crate) replier: crate::kernel::boot::ReceiverWaiterIdentity,
    /// The blocked caller incarnation this reply settles.
    pub(crate) caller: crate::kernel::boot::ReceiverWaiterIdentity,
}

/// Encoded recv-v2 metadata length (mirrors `IPC_RECV_META_V2_ENCODED_LEN`).
pub(crate) const DISPATCH_POST_WORK_META_LEN: usize = 40;

/// Typed post-dispatch work returned (via the per-CPU stash) by a syscall/IPC
/// handler running under the broad `with_cpu` / `&mut KernelState` borrow, to be
/// executed by runtime **after** that borrow is dropped, through `&SharedKernel`
/// seams.
///
/// By value only — see module docs. `#[non_exhaustive]`-style extension is
/// expressed by the documented future variants; new variants are added together
/// with their live producer and executor arm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DispatchPostWork {
    /// No post-boundary work — the syscall completed entirely under the broad
    /// borrow. This is the ONLY variant any live path produces in Stage 188A, so
    /// the channel is inert (zero behavior change).
    None,
    /// A plain (no-cap, no-reply) blocked-waiter payload+meta delivery deferred
    /// past the broad borrow. **Produced by no live handler in Stage 188A**
    /// (infrastructure only); the executor is exercised by unit tests through the
    /// 186E copy seam. A future stage wires the blocked-waiter call sites to
    /// produce this instead of copying under the broad borrow.
    #[cfg_attr(not(test), allow(dead_code))]
    BlockedWaiterPlainDelivery(BlockedWaiterPlainDeliverySnapshot),
    /// An ordinary (non-reply, non-shared-region) single-cap-transfer
    /// blocked-waiter delivery deferred past the broad borrow (Stage 188C). The
    /// executor materializes the receiver-local cap through the 186D2/186D3 seam
    /// (atomic mint + delegation link + rollback), encodes the recv-v2 meta with
    /// that fresh receiver-local CapId, copies payload+meta through the 186E seam,
    /// then clears the waiter and wakes it once. **Reply caps are excluded** — the
    /// snapshot's `object` is never a `Reply` (`reply_cap_ipc_rank_inversion`
    /// keeps reply-cap materialization deferred).
    #[cfg_attr(not(test), allow(dead_code))]
    BlockedWaiterOrdinaryCapDelivery(BlockedWaiterOrdinaryCapDeliverySnapshot),
    /// A reply-cap blocked-waiter delivery deferred past the broad borrow (Stage
    /// 188D). The executor mints the receiver-local reply cap through the rank-4
    /// mint seam (Phase B, no IPC lock), records the waiter-cap metadata through
    /// the rank-3 IPC seam (Phase C), rolling the mint back on a stale record or
    /// user-copy fault. The reply object is identified by `(reply_index,
    /// reply_generation)` — **no sender-local CapId is carried as authority**; the
    /// receiver-local CapId is minted fresh. Solves `reply_cap_ipc_rank_inversion`
    /// by phase separation (disjoint rank-4 then rank-3 critical sections).
    #[cfg_attr(not(test), allow(dead_code))]
    BlockedWaiterReplyCapDelivery(BlockedWaiterReplyCapDeliverySnapshot),
    /// A shared-region (MemoryObject / DmaRegion) blocked-receiver OR queued-dequeue delivery
    /// deferred past the broad borrow (Stage 198E3). The executor runs the accepted origin-neutral
    /// post-lock transaction `shared_region_execute` (fresh receiver-local cap mint, region map,
    /// user meta copy, final revalidation, single wake, single idempotent rollback). The producer
    /// already consumed the transfer envelope ONCE and transferred its object pin into the carried
    /// `RecvBoundarySharedRegionSnapshot` (no reference gap); `origin_direct` on that snapshot
    /// selects the class (direct vs enqueue) for the retirement/attestation markers only — it never
    /// changes security, classification, mapping, rollback, lifecycle, or wake semantics.
    #[cfg_attr(not(test), allow(dead_code))]
    BlockedWaiterSharedRegionDelivery(BlockedWaiterSharedRegionDeliverySnapshot),
    /// U6 §4 — a BLOCKING-SEND COMMIT deferred past the broad borrow.
    ///
    /// Structurally different from every variant above, and deliberately so. The others
    /// complete work for a blocked THIRD PARTY (a waiting receiver) and never touch the
    /// caller's own syscall result; this one commits the CALLER's own transition from running
    /// to `Blocked(EndpointSend)`, which is why the drain had to grow a typed disposition the
    /// trap wrapper acts on (see `DispatchPostWorkDisposition`).
    ///
    /// It carries everything the off-lock transaction needs and nothing it does not — by
    /// value, like every other variant, with no `&mut KernelState` and no borrowed subsystem:
    /// the CPU the commit is authorised for, the exact `{tid, asid}` sender incarnation, the
    /// `{endpoint index, generation}` the producer resolved, the send capability, the OWNED
    /// message, the optional deadline, and the envelope-cleanup authority for a refusal.
    BlockingSendCommit(BlockingSendCommitSnapshot),
}

impl DispatchPostWork {
    /// True for the inert [`DispatchPostWork::None`].
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    /// Stable kind slug for markers/telemetry.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn kind(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::BlockedWaiterPlainDelivery(_) => "blocked_waiter_plain",
            Self::BlockedWaiterOrdinaryCapDelivery(_) => "blocked_waiter_ordinary_cap",
            Self::BlockedWaiterReplyCapDelivery(_) => "blocked_waiter_reply_cap",
            Self::BlockedWaiterSharedRegionDelivery(_) => "blocked_waiter_shared_region",
            Self::BlockingSendCommit(_) => "blocking_send_commit",
        }
    }
}

/// U6 §4 — by-value snapshot of a blocking-send commit deferred past the broad borrow.
///
/// The producer resolved every coordinate under the broad lock and mutated NOTHING; the
/// consumer re-validates each of them under the ranked split seams before it mutates anything.
/// That is what makes the deferral safe: the snapshot is a *proposal*, never a promise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BlockingSendCommitSnapshot {
    /// The CPU whose broad lock the producer held. The transaction refuses unless this is
    /// still the authoritative dispatch CPU and still runs the sender.
    pub(crate) cpu: crate::kernel::scheduler::CpuId,
    /// The exact sender thread id.
    pub(crate) sender_tid: u64,
    /// The exact sender incarnation. A replacement task that reused the numeric TID carries a
    /// different ASID and is refused.
    pub(crate) sender_asid: Asid,
    /// Endpoint slot the sender is parking on.
    pub(crate) endpoint_idx: usize,
    /// The endpoint slot's generation at proposal time. A destroyed-and-reused slot advances
    /// it, so the waiter can never be published into a different endpoint's queue.
    pub(crate) endpoint_generation: u64,
    /// The capability the block reason records (`WaitReason::EndpointSend`).
    pub(crate) send_cap: CapId,
    /// The message, owned. It rides with the waiter exactly as the in-lock route's does.
    pub(crate) msg: Message,
    /// Absolute deadline tick, or `None` for an untimed block.
    pub(crate) deadline: Option<u64>,
    /// U6 §4 — ENVELOPE CLEANUP AUTHORITY for the refusal path.
    ///
    /// `Some` iff the message carries a transferred capability, in which case a refusal owes
    /// the same envelope cleanup the in-lock error path performs before returning a canonical
    /// error. Carrying the handle and the bound receiver explicitly is what lets the off-lock
    /// refusal be exactly as complete as the in-lock one, instead of leaking a stashed
    /// envelope on a path the producer can no longer reach.
    pub(crate) transfer_envelope: Option<BlockingSendEnvelopeCleanup>,
    /// U9-IPC-RESIDUAL2 §3 — REPLY-AUTHORITY CLEANUP for the refusal path.
    ///
    /// `None` for every pre-existing producer, whose messages carry no reply authority of their
    /// own: `handle_ipc_send` and NR 1's split route stash at most a transfer envelope, so
    /// taking that envelope back is the whole of their refusal debt.
    ///
    /// NR 6's buffered lane is different. Before it can park a sender it has already reserved a
    /// reply record and minted the caller's one-shot `Reply` capability — two resources the
    /// envelope cleanup knows nothing about. A refused commit that settled only the envelope
    /// would leave the caller holding a `Reply` cap for a request that was never sent and one of
    /// `MAX_REPLY_CAPS` permanently consumed, once per refusal. Carrying the two identities here
    /// lets the refusal be exactly as complete as the lane's own pre-publication compensation,
    /// through the same two owners.
    pub(crate) reply_authority: Option<BlockingSendReplyAuthorityCleanup>,
    /// IPC-SEAL2 / IPC-SF08 — whose attempt this park settles. The producer's proposal decides
    /// nothing; the attempt gets its terminal from the drain, once, when the outcome is known.
    /// Until then it stays an attempt without a terminal, which no settled observation accepts.
    pub(crate) attempt: BlockingSendAttempt,
}

/// IPC-SEAL2 / IPC-SF08 — the direct-path attempt a deferred blocking send belongs to.
///
/// Explicit, because NR 1 and NR 6 park through the same machinery and only NR 6 opened an
/// attempt. `reply_authority` is a cleanup debt, not an identity, and is never read as one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockingSendAttempt {
    /// A plain send (NR 1, or the broad producer): no direct-path attempt was counted.
    Uncounted,
    /// An `IpcCall` (NR 6) counted by `REQUEST.note_attempt`; its terminal is still owed.
    Nr6Request,
}

impl BlockingSendAttempt {
    /// Charge the one terminal this park's final outcome owes: `None` for a published sender
    /// waiter, `Some` for the error its still-running caller receives.
    pub(crate) fn settle(self, refused: Option<crate::kernel::syscall::SyscallError>) {
        use crate::kernel::direct_disposition::DirectDisposition;
        match self {
            Self::Uncounted => {}
            Self::Nr6Request => crate::kernel::direct_ipc_counters::note_disposition(
                &crate::kernel::direct_ipc_counters::REQUEST,
                refused.map_or(DirectDisposition::Completed, DirectDisposition::Failed),
            ),
        }
    }
}

/// U9-IPC-RESIDUAL2 §3 — the reply authority a refused blocking-send commit must give back.
///
/// Deliberately carries the record's GENERATION as well as its index: a refusal that raced a
/// recycle must free the incarnation it reserved and no other, which is the same exactness
/// `free_reserved_reply_record_split` already enforces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BlockingSendReplyAuthorityCleanup {
    /// The caller's cnode, the mint target.
    pub(crate) caller_cnode: crate::kernel::capabilities::CNodeId,
    /// The minted caller-local `Reply` capability id.
    pub(crate) reply_cap_id: CapId,
    /// The `Reply` object that capability names.
    pub(crate) reply_object: crate::kernel::capabilities::CapObject,
    /// The reserved reply-record slot.
    pub(crate) record_index: usize,
    /// The exact record incarnation reserved.
    pub(crate) record_generation: u64,
}

/// U6 §4 — the envelope a refused blocking-send commit must take back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BlockingSendEnvelopeCleanup {
    /// The transferred capability handle stashed by the producer.
    pub(crate) handle: u64,
    /// The endpoint the envelope was stashed against.
    pub(crate) endpoint_idx: usize,
    /// The bound receiver the envelope was stashed for (the sender itself when unbound),
    /// matching the in-lock cleanup's `stash_bound_receiver_tid.unwrap_or(sender)` choice.
    pub(crate) cleanup_tid: ThreadId,
}

/// U6 §4 — what a drained [`DispatchPostWork`] item requires of the TRAP WRAPPER that drained
/// it.
///
/// Before U6 the drain was `Result<(), TrapHandleError>`: every variant finished its own work
/// and the wrapper had nothing to decide. `BlockingSendCommit` breaks that, because the
/// transaction's outcome determines what the CALLER's syscall returns — and the caller is the
/// task whose frame the wrapper is holding. Encoding that as a typed disposition keeps the
/// decision explicit and total, rather than smuggling it through an error code or a flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DispatchPostWorkDisposition {
    /// Nothing is asked of the caller. Every pre-U6 variant produces this, as does an empty
    /// stash, so the wrapper's behaviour on every existing path is unchanged.
    NoCallerAction,
    /// The sender was committed `Blocked(EndpointSend)` and is no longer this CPU's current
    /// task. The wrapper must NOT write a syscall result into the frame: the frame belongs to
    /// a parked task now, and its result will be supplied by the completion its waker
    /// publishes. The queue-advancing dispatch is performed by the D2-send drain, which the
    /// transaction armed.
    SenderCommittedBlocked {
        /// The committed sender, for the wrapper's telemetry only.
        tid: u64,
    },
    /// The commit was refused before any mutation. The caller is still running and still owns
    /// its frame, so the wrapper encodes this canonical error and returns immediately — the
    /// same error, in the same lane, the in-lock route would have returned.
    ImmediateReturn {
        /// The canonical error to encode — the SAME `KernelError` the in-lock route returns
        /// for the same condition, converted at the frame boundary exactly as every other
        /// syscall error is.
        error: crate::kernel::boot::KernelError,
    },
}

/// By-value snapshot of a shared-region blocked-receiver / queued-dequeue delivery (Stage 198E3).
///
/// Wraps the accepted owned, `Copy` post-lock transaction snapshot
/// (`RecvBoundarySharedRegionSnapshot` — frozen object identity, attenuated rights, descriptor,
/// receiver generation-bearing authority, mapping intent, transferred pin ownership, recv-v2 meta
/// source message, and the `origin_direct` class marker) plus the endpoint index whose
/// receiver-waiter slot the executor clears after a successful direct delivery. No `&mut
/// KernelState`, no borrows, no sender-local `CapId` as authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BlockedWaiterSharedRegionDeliverySnapshot {
    /// The accepted post-lock transaction snapshot (executed by `shared_region_execute`).
    ///
    /// Stage 199G-B §1: the waiter's own `RecvAbiVariant` rides INSIDE this snapshot
    /// (`RecvBoundarySharedRegionSnapshot::recv_abi`), not beside it — the shared-region
    /// transaction is the thing that performs the metadata copy and the completion, so the
    /// variant that selects those projections belongs to the same by-value record. One carrier,
    /// captured from the waiter's saved blocked-receive state in Phase A, never re-derived.
    pub(crate) snapshot: crate::kernel::boot::shared_region_txn::RecvBoundarySharedRegionSnapshot,
    /// Endpoint index whose receiver-waiter slot the executor clears in Phase C (direct path).
    pub(crate) endpoint_idx: usize,
}

/// By-value snapshot of a plain (no-cap, no-reply) blocked-waiter delivery.
///
/// Contains ONLY owned values — no `&mut KernelState`, no borrows, and **no
/// `CapId` at all** (a plain delivery transfers no capability, so there is
/// nothing that could be mistaken for sender-local authority). The receiver's
/// payload/meta are captured by value under the broad borrow (Phase A); the
/// executor writes them to the waiter's user buffers through the 186E seam
/// (Phase B), then clears the waiter's return registers and wakes it (Phase C).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BlockedWaiterPlainDeliverySnapshot {
    /// Stage 199G-B §1 — which receive ABI the WAITER issued, read from its saved
    /// blocked-receive state in Phase A and never re-derived later.
    ///
    /// It selects the final register/meta projection and nothing else: payload copy, cap
    /// materialization, rollback, waiter claim, completion and wake are shared by both
    /// variants. Carrying it here rather than inferring it at the drain is what keeps that
    /// true — the message shape and the syscall number cannot tell you which ABI the *receiver*
    /// asked for, and guessing from either is how a legacy receiver would get a meta write it
    /// never provided a buffer for.
    pub(crate) recv_abi: RecvAbiVariant,
    /// The blocked waiter (delivery target).
    pub(crate) waiter_tid: u64,
    /// The waiter's ASID (resolved in Phase A; the copy target address space).
    pub(crate) waiter_asid: Asid,
    /// User pointer for the payload buffer.
    pub(crate) payload_user_ptr: usize,
    /// Number of valid payload bytes in `payload`.
    pub(crate) payload_len: usize,
    /// Payload bytes, by value.
    pub(crate) payload: [u8; Message::MAX_PAYLOAD],
    /// User pointer for the recv-v2 meta buffer.
    pub(crate) meta_user_ptr: usize,
    /// Pre-encoded 40-byte recv-v2 meta, by value.
    pub(crate) meta: [u8; DISPATCH_POST_WORK_META_LEN],
    /// Stage 199G-B §1 — the sending thread, for the `LegacyTimeout` projection's `ret0`.
    ///
    /// The recv-v2 projection does not use it (its meta status word carries 0 on this class,
    /// byte-identically to before), but the legacy one returns the sender in `ret0` exactly as
    /// the broad `handle_ipc_recv_result_with_empty_error` success arm does.
    pub(crate) sender_tid: u64,
    /// Endpoint index whose receiver-waiter slot the executor clears in Phase C
    /// (the legacy `ipc_clear_plain_receiver_waiter_only` step).
    pub(crate) endpoint_idx: usize,
    /// Optional task to wake exactly once after delivery completes.
    pub(crate) wake_tid: Option<ThreadId>,
}

/// By-value snapshot of an ordinary (non-reply, non-shared-region) single
/// cap-transfer blocked-waiter delivery (Stage 188C).
///
/// Contains ONLY owned values — no `&mut KernelState`, no borrowed subsystem
/// references. It carries the transferred **object identity + rights** (the
/// authority the receiver actually gets, freshly minted by the seam) plus the
/// source `(source_tid, source_cap)` **as a delegation-link parent edge only**
/// (bookkeeping): `source_cap` is NEVER resolved-to-mint and NEVER handed to the
/// receiver as authority — the receiver-local CapId is minted fresh by the
/// executor's 186D2/186D3 seam. The `object` is guaranteed non-`Reply` by the
/// producer (reply caps stay deferred by `reply_cap_ipc_rank_inversion`).
///
/// Unlike the plain snapshot, the recv-v2 meta is NOT pre-encoded: the
/// receiver-local CapId is only known after the seam mint, so the executor
/// encodes the meta in Phase B (after materialization) from `app_opcode`,
/// `payload_len`, and `sender_tid`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BlockedWaiterOrdinaryCapDeliverySnapshot {
    /// Stage 199G-B §1 — which receive ABI the WAITER issued, read from its saved
    /// blocked-receive state in Phase A and never re-derived later.
    ///
    /// It selects the final register/meta projection and nothing else: payload copy, cap
    /// materialization, rollback, waiter claim, completion and wake are shared by both
    /// variants. Carrying it here rather than inferring it at the drain is what keeps that
    /// true — the message shape and the syscall number cannot tell you which ABI the *receiver*
    /// asked for, and guessing from either is how a legacy receiver would get a meta write it
    /// never provided a buffer for.
    pub(crate) recv_abi: RecvAbiVariant,
    /// The blocked waiter (delivery target + delegation child owner).
    pub(crate) waiter_tid: u64,
    /// The waiter's ASID (resolved in Phase A; the copy target address space).
    pub(crate) waiter_asid: Asid,
    /// User pointer for the payload buffer.
    pub(crate) payload_user_ptr: usize,
    /// Number of valid payload bytes in `payload`.
    pub(crate) payload_len: usize,
    /// Payload bytes, by value.
    pub(crate) payload: [u8; Message::MAX_PAYLOAD],
    /// User pointer for the recv-v2 meta buffer.
    pub(crate) meta_user_ptr: usize,
    /// Application opcode for the recv-v2 meta (encoded in Phase B).
    pub(crate) app_opcode: u16,
    /// Sender TID for the recv-v2 meta (encoded in Phase B).
    pub(crate) sender_tid: u64,
    /// Receiver's destination cnode (resolved in Phase A). Seam mint target.
    pub(crate) receiver_cnode: CNodeId,
    /// The transferred object identity (resolved from the consumed envelope's
    /// source capability). Never a `Reply` object on this path.
    pub(crate) object: CapObject,
    /// Attenuated rights the receiver-local cap is minted with (byte-identical
    /// to the legacy grant's `derive(source_rights)`).
    pub(crate) rights: CapRights,
    /// Source task TID — delegation-link parent owner (bookkeeping only).
    pub(crate) source_tid: u64,
    /// Source CapId — delegation-link parent edge (bookkeeping only; NEVER
    /// receiver authority, NEVER resolved-to-mint by the executor).
    pub(crate) source_cap: CapId,
    /// Endpoint index whose receiver-waiter slot the executor clears in Phase C.
    pub(crate) endpoint_idx: usize,
    /// Optional task to wake exactly once after delivery completes.
    pub(crate) wake_tid: Option<ThreadId>,
    /// DIRECT3-CAP-FINAL — the reply lifecycle still owed, for a REPLY-origin delivery.
    ///
    /// `None` for the `IpcSend`-origin deliveries this snapshot has always carried: they own
    /// no reply record and no terminal, so the executor's behaviour for them is unchanged.
    /// `Some` makes the executor responsible for settling the reply, and it may only do so
    /// AFTER the materialize and both user copies have succeeded.
    pub(crate) reply_continuation: Option<ReplyTerminalContinuation>,
}

/// By-value snapshot of a reply-cap blocked-waiter delivery (Stage 188D).
///
/// Contains ONLY owned values — no `&mut KernelState`, no borrows, and **no
/// sender-local CapId as authority**. The reply object is identified solely by
/// `(reply_index, reply_generation)` (its registry coordinates, captured from
/// the consumed one-shot transfer envelope); the receiver-local reply CapId is
/// minted fresh by the executor's rank-4 seam and recorded into the reply-cap
/// registry through the rank-3 IPC seam. Like the ordinary-cap snapshot, the
/// recv-v2 meta is encoded in the executor after the mint (the receiver-local
/// CapId is only known then).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BlockedWaiterReplyCapDeliverySnapshot {
    /// Stage 199G-B §1 — which receive ABI the WAITER issued, read from its saved
    /// blocked-receive state in Phase A and never re-derived later.
    ///
    /// It selects the final register/meta projection and nothing else: payload copy, cap
    /// materialization, rollback, waiter claim, completion and wake are shared by both
    /// variants. Carrying it here rather than inferring it at the drain is what keeps that
    /// true — the message shape and the syscall number cannot tell you which ABI the *receiver*
    /// asked for, and guessing from either is how a legacy receiver would get a meta write it
    /// never provided a buffer for.
    pub(crate) recv_abi: RecvAbiVariant,
    /// The blocked waiter (delivery target + reply-cap owner).
    pub(crate) waiter_tid: u64,
    /// The waiter's ASID (resolved in Phase A; the copy target address space).
    pub(crate) waiter_asid: Asid,
    /// User pointer for the payload buffer.
    pub(crate) payload_user_ptr: usize,
    /// Number of valid payload bytes in `payload`.
    pub(crate) payload_len: usize,
    /// Payload bytes, by value.
    pub(crate) payload: [u8; Message::MAX_PAYLOAD],
    /// User pointer for the recv-v2 meta buffer.
    pub(crate) meta_user_ptr: usize,
    /// Application opcode for the recv-v2 meta (encoded in Phase B).
    pub(crate) app_opcode: u16,
    /// Sender TID for the recv-v2 meta (encoded in Phase B).
    pub(crate) sender_tid: u64,
    /// Receiver's destination cnode (resolved in Phase A). Rank-4 mint target.
    pub(crate) receiver_cnode: CNodeId,
    /// Reply object registry index (from the consumed one-shot envelope). Used
    /// to mint the `Reply` object cap and to record the waiter-cap under rank 3.
    pub(crate) reply_index: usize,
    /// Reply object generation captured in Phase A (stale-detection guard for
    /// the rank-3 record; a mismatch rolls the rank-4 mint back).
    pub(crate) reply_generation: u64,
    /// Endpoint index whose receiver-waiter slot the executor clears in Phase C.
    pub(crate) endpoint_idx: usize,
    /// Optional task to wake exactly once after delivery completes.
    pub(crate) wake_tid: Option<ThreadId>,
}
