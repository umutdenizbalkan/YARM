// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

use super::EndpointWaiterRecord;
use super::{
    EndpointTakeOutcome, IpcEndpointPeekResult, IpcEndpointRecvResult, IpcEndpointSendResult,
    IpcEndpointSplitRejectReason, IpcFastpathResult, IpcSubsystem, KernelError, KernelState,
    MAX_ENDPOINT_SENDER_WAITERS, NotificationObject, ReceiverWaiterIdentity, ReplyCapRecord,
    ReplyRecordSetOutcome, SenderWaiter, kernel_mut, kernel_ref, map_ipc_error,
};
use crate::kernel::boot::irq_binding::{IrqRoute, routed_notification_locked};
use crate::kernel::capabilities::{CapId, CapObject, CapRights, Capability};
use crate::kernel::ipc::{EndpointMode, Message, ThreadId};
use crate::kernel::syscall::complete_blocked_recv_for_waiter;
use crate::kernel::task::{RecvAbiVariant, TaskStatus, WaitReason};
use crate::kernel::vm::Asid;
use yarm_ipc_abi::process_abi::{
    ExecuteRestartReply, ExecuteRestartRequest, PROC_OP_EXECUTE_RESTART,
};

/// D-NEXT-1 PR-A (Stage 111): rank-ordered phase plan threaded through the
/// `block_current_on_receive_with_deadline` sequence. Carrying a typed plan
/// instead of a bare `ThreadId` makes each phase's pre/post condition
/// explicit at the type level and gives tests a stable seam to assert phase
/// completion independently of the final outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RecvBlockPhasePlan {
    blocked_tid: ThreadId,
    endpoint_idx: usize,
    recv_cap: CapId,
    /// Stage 198E3B2B2: the blocking receiver's captured ASID, threaded from the task phase (rank 2)
    /// so the ipc phase (rank 3) can publish the COMPLETE generation-bearing waiter identity.
    receiver_asid: Asid,
    /// Stage 199D-WA3C1: the FRESH blocked-recv generation minted in Phase B under task rank 2.
    ///
    /// The receiver ASID above is captured in Phase A (it is a pre-existing property of the
    /// task); the wait generation is *created* in Phase B, in the same acquisition that marks the
    /// task Blocked. It is threaded into Phase C so the publisher stores a complete record —
    /// never re-read later by bare TID.
    wait_generation: u64,
}

/// Stage 200C2B — a reserved-but-not-committed reply win. Minted by
/// `reserve_reply_win_before_copy` BEFORE the winning reply's fallible caller copy;
/// it carries the reversible `Reserved(Reply)` terminal claim and (when a deadline
/// was registered) the reversible `ClaimedByReply` deadline lease. Exactly one of
/// `commit_reply_win_after_delivery` (copy succeeded) or `rollback_reply_win` (copy
/// faulted) consumes it, so an irreversible terminal completion never precedes a
/// fallible caller copy and the deadline is never permanently lost by a faulting copy.
/// Stage 200C2C2C-R2B — why a reply-win reservation declined. TERMINAL OWNERSHIP is the single
/// authority; deadline registration is subordinate bookkeeping and can NEVER appear here as a
/// decline reason (a token that cannot be leased leaves the reply's terminal claim intact).
#[cfg(feature = "ipc-reply-timeout-oracle-core")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplyReserveDecline {
    /// The reply capability did not resolve to a present reply record.
    RecordMissing,
    /// The record is not the oracle's confined reply endpoint (a strict no-op for this hook).
    RecordNotLive,
    /// The reply record's caller `{tid, asid}` no longer resolves.
    CallerIdentityMismatch,
    /// The terminal identity could not be constructed (endpoint/record generation drift).
    EndpointGenerationMismatch,
    /// A timeout (or other) terminal claimant already owns the terminal cell.
    TimeoutAlreadyClaimed,
}

#[cfg(feature = "ipc-reply-timeout-oracle-core")]
#[derive(Debug)]
pub(crate) struct ReplyWinLease {
    record_index: usize,
    terminal_owner: crate::kernel::terminal_ownership::TerminalOwner,
    deadline_lease: Option<(
        usize,
        crate::kernel::deadline_token::DeadlineReplyLeaseOwner,
    )>,
}

// ── Stage 200C2B: the SINGLE reply-timeout completion transaction, factored over a
// per-domain access abstraction so it runs identically on the broad hosted path
// (`&mut KernelState`, per-domain sub-locks) AND the OFF-LOCK production drain
// (`OffLockReplyTimeout`, per-domain split-mut seams). There is exactly ONE
// transaction body (`complete_reply_timeout_over`); the off-lock path NEVER forms a
// broad `&mut KernelState` and NEVER takes the broad runtime lock. ──────────────────

/// Per-domain access abstraction for the reply-timeout completion transaction. Each
/// primitive is a SHORT bounded claim of exactly one domain (ipc / task / scheduler)
/// that is released before the next — so the composed transaction holds no broad lock
/// and never nests two domain locks.
pub(crate) trait ReplyTimeoutDomains {
    /// Run `f` under a short exclusive claim of the IPC domain (terminal cells,
    /// deadline tokens, reply records, endpoint waiters).
    fn rtd_ipc<R>(&mut self, f: impl FnOnce(&mut IpcSubsystem) -> R) -> R;
    /// Run `f` under a short exclusive claim of the task (TCB) domain.
    fn rtd_tcbs<R>(
        &mut self,
        f: impl FnOnce(&mut [Option<crate::kernel::task::ThreadControlBlock>]) -> R,
    ) -> R;
    /// SCHED-TIME-FOUNDATION1 A (IPC-TIMEOUT-CAP1) — a run-queue slot promised to the caller.
    type Placement;
    /// Promise the caller a slot on its home run queue BEFORE any claim, with no ipc/task lock
    /// held. `None`: no room — the transaction claims nothing and returns `PlacementDeferred`.
    fn rtd_reserve(&mut self, tid: u64) -> Option<Self::Placement>;
    /// Fill the promise: the transaction's LAST step, taken with NO ipc/task lock held. It cannot
    /// be refused for capacity.
    fn rtd_enqueue_reserved(&mut self, placement: Self::Placement);
    /// Give back a promise whose claim did not commit.
    fn rtd_release(&mut self, placement: Self::Placement);
}

/// The broad/hosted path: per-domain sub-locks on `&mut KernelState`. Used by
/// [`KernelState::run_reply_timeout_completion_locked`] (U1 deleted the obsolete
/// `SharedKernel` broad-lock wrapper that used to call it).
impl ReplyTimeoutDomains for KernelState {
    fn rtd_ipc<R>(&mut self, f: impl FnOnce(&mut IpcSubsystem) -> R) -> R {
        self.with_ipc_state_mut(f)
    }
    fn rtd_tcbs<R>(
        &mut self,
        f: impl FnOnce(&mut [Option<crate::kernel::task::ThreadControlBlock>]) -> R,
    ) -> R {
        self.with_tcbs_mut(|arr| f(arr.as_mut_slice()))
    }
    type Placement = crate::kernel::task_enqueue::EnqueuePlan;
    fn rtd_reserve(&mut self, tid: u64) -> Option<Self::Placement> {
        use crate::kernel::task_enqueue::{self as te, EnqueueTarget};
        let cpu = self.current_cpu();
        let mut plan = self
            .with_task_enqueue_policy_mut(|tcbs, classes| {
                te::plan_balanced_enqueue_locked(tcbs, classes, tid, cpu)
            })
            .ok()?;
        self.fix_plan_home(&mut plan, cpu);
        let EnqueueTarget::Pinned(home) = plan.target else {
            return None;
        };
        let mut guard = self.scheduler_state();
        let mut all = guard.view();
        let mut view = all.cpu(home).ok()?;
        self.with_tcbs(|tcbs| te::reserve_enqueue_on_cpu_locked(&mut view, &plan, tcbs.as_slice()))
            .ok()?;
        Some(plan)
    }
    fn rtd_enqueue_reserved(&mut self, plan: Self::Placement) {
        use crate::kernel::task_enqueue::{self as te, EnqueueTarget};
        let EnqueueTarget::Pinned(home) = plan.target else {
            return;
        };
        let mut guard = self.scheduler_state();
        let mut all = guard.view();
        if let Ok(mut view) = all.cpu(home)
            && let Err(err) = self.with_tcbs(|tcbs| {
                te::commit_reserved_enqueue_on_cpu_locked(&mut view, &plan, tcbs.as_slice())
            })
        {
            crate::yarm_log!(
                "IPC_WAKE_RESERVED_COMMIT_REFUSED tid={} cpu={} err={:?}",
                plan.tid,
                home.0,
                err
            );
        }
    }
    fn rtd_release(&mut self, plan: Self::Placement) {
        use crate::kernel::task_enqueue::{self as te, EnqueueTarget};
        let EnqueueTarget::Pinned(home) = plan.target else {
            return;
        };
        let mut guard = self.scheduler_state();
        let mut all = guard.view();
        if let Ok(mut view) = all.cpu(home) {
            te::release_enqueue_reservation_on_cpu_locked(&mut view, &plan);
        }
    }
}

// ── Reply-timeout completion STEPS (each a single short domain claim) ───────────────
// Every step's logic lives here EXACTLY ONCE; both domain impls reuse it verbatim.

fn rt_claim_deadline_fire<D: ReplyTimeoutDomains>(
    d: &mut D,
    handle: &crate::kernel::deadline_token::DeadlineTokenHandle,
) -> Option<crate::kernel::deadline_token::DeadlineFireOwner> {
    d.rtd_ipc(|ipc| {
        ipc.reply_deadline_tokens
            .get(handle.token_index())
            .and_then(|t| t.claim_fire(handle))
    })
}

fn rt_try_claim_timeout_terminal<D: ReplyTimeoutDomains>(
    d: &mut D,
    index: usize,
    identity: &crate::kernel::terminal_ownership::TerminalIdentity,
) -> Option<crate::kernel::terminal_ownership::TerminalOwner> {
    d.rtd_ipc(|ipc| {
        ipc.reply_terminal_ownership
            .get(index)
            .and_then(|cell| cell.try_claim_timeout_terminal(identity))
    })
}

fn rt_disarm_deadline_fire<D: ReplyTimeoutDomains>(
    d: &mut D,
    token_index: usize,
    owner: &crate::kernel::deadline_token::DeadlineFireOwner,
) -> bool {
    d.rtd_ipc(|ipc| {
        ipc.reply_deadline_tokens
            .get(token_index)
            .is_some_and(|t| t.disarm_fire(owner))
    })
}

fn rt_complete_deadline_fire<D: ReplyTimeoutDomains>(
    d: &mut D,
    token_index: usize,
    owner: &crate::kernel::deadline_token::DeadlineFireOwner,
) -> bool {
    d.rtd_ipc(|ipc| {
        ipc.reply_deadline_tokens
            .get(token_index)
            .is_some_and(|t| t.complete_fire(owner))
    })
}

fn rt_commit_reply_terminal<D: ReplyTimeoutDomains>(
    d: &mut D,
    index: usize,
    owner: &crate::kernel::terminal_ownership::TerminalOwner,
) -> bool {
    d.rtd_ipc(|ipc| {
        ipc.reply_terminal_ownership
            .get(index)
            .is_some_and(|cell| cell.commit_terminal(owner))
    })
}

fn rt_endpoint_generation_read<D: ReplyTimeoutDomains>(d: &mut D, index: usize) -> Option<u64> {
    d.rtd_ipc(|ipc| ipc.endpoint_generations.get(index).copied())
}

/// Claim (remove) the EXACT endpoint waiter `{eidx, egen, receiver}`. `true` iff the
/// slot held the complete identity at the generation and was taken.
fn rt_claim_endpoint_waiter_exact<D: ReplyTimeoutDomains>(
    d: &mut D,
    eidx: usize,
    egen: u64,
    receiver: ReceiverWaiterIdentity,
) -> bool {
    d.rtd_ipc(|ipc| {
        if eidx < ipc.endpoint_waiters.len()
            && ipc.endpoint_generations[eidx] == egen
            && ipc.endpoint_waiter_identity(eidx) == Some(receiver)
        {
            ipc.take_endpoint_waiter(eidx);
            true
        } else {
            false
        }
    })
}

/// Invalidate a reply record because Timeout won the terminal cell: `Available` /
/// `Reserved` → `Cancelled` (non-invokable), so a late `ipc_reply` alias fails closed.
/// Stage 200D-1 — detach the reverse link for a record that is being finalized, through
/// the narrow per-domain seams (rank-3 ipc read for the bound replier, then rank-2 task
/// write). Exact on both identities, so a stale or different link is never touched.
///
/// This is the narrow-transaction counterpart of
/// `KernelState::finalize_server_reply_link_for_record`; both close the SAME single
/// lifecycle edge, so no terminal path can complete a record and leave its link live.
// `pub(crate)` so the fourth closing path has a direct behavioural test rather than only a
// structural one; it stays a narrow-domain helper with no callers outside this module.
pub(crate) fn rt_detach_server_link<D: ReplyTimeoutDomains>(
    d: &mut D,
    index: usize,
    generation: u64,
) -> bool {
    let bound = d.rtd_ipc(|ipc| {
        if ipc.reply_cap_generations.get(index).copied() != Some(generation) {
            return None;
        }
        ipc.reply_caps
            .get(index)
            .and_then(|s| s.as_ref())
            .and_then(|r| r.responder_tid.zip(r.replier_asid))
    });
    let Some((tid, asid)) = bound else {
        return false;
    };
    d.rtd_tcbs(|tcbs| {
        let Some(tcb) = tcbs
            .iter_mut()
            .flatten()
            .find(|t| t.tid.0 == tid.0 && t.asid == Some(asid))
        else {
            return false;
        };
        // Stage 199D: the reply-timeout domain's close, on the SAME shared decision as the
        // other three. It used to remove the link and count nothing.
        crate::kernel::boot::close_server_reply_link(
            tcb,
            crate::kernel::boot::LinkCloseSelector::Exact {
                record_index: index,
                record_generation: generation,
            },
        )
        .closed()
        .is_some()
    })
}

fn rt_invalidate_reply_record<D: ReplyTimeoutDomains>(
    d: &mut D,
    index: usize,
    generation: u64,
) -> bool {
    // Stage 200D-1: close the reverse link on the SAME edge that retires the record's
    // reply authority. Done FIRST, while the record is still readable — the bound replier
    // identity is read off the record itself.
    let _ = rt_detach_server_link(d, index, generation);
    d.rtd_ipc(|ipc| match ipc.reply_caps.get_mut(index) {
        Some(Some(record))
            if ipc.reply_cap_generations[index] == generation
                && matches!(
                    record.reservation,
                    super::ReplyRecordReservation::Available
                        | super::ReplyRecordReservation::Reserved
                ) =>
        {
            record.reservation = super::ReplyRecordReservation::Cancelled;
            true
        }
        _ => false,
    })
}

/// `true` iff the exact `{tid, asid}` task is still `Blocked(EndpointReceive)`.
fn rt_is_blocked_receiver_exact<D: ReplyTimeoutDomains>(d: &mut D, tid: u64, asid: Asid) -> bool {
    d.rtd_tcbs(|tcbs| {
        tcbs.iter().flatten().any(|t| {
            t.tid.0 == tid
                && t.asid == Some(asid)
                && matches!(
                    t.status,
                    TaskStatus::Blocked(WaitReason::EndpointReceive(_))
                )
        })
    })
}

/// Read a task's current blocked-receive generation (revalidation), matched by the
/// exact `{tid, asid}` incarnation.
fn rt_blocked_recv_generation_for<D: ReplyTimeoutDomains>(
    d: &mut D,
    tid: u64,
    asid: Asid,
) -> Option<u64> {
    d.rtd_tcbs(|tcbs| {
        tcbs.iter()
            .flatten()
            .find(|t| t.tid.0 == tid && t.asid == Some(asid))
            .map(|t| t.blocked_recv_generation)
    })
}

/// Prepare the canonical recv-v2 TIMEOUT result on a still-blocked caller: set
/// `ipc_timeout_fired`, clear the deadline + reply-timeout token reference. Succeeds
/// ONLY while the EXACT `{tid, asid}` caller is still `Blocked(EndpointReceive)`.
fn rt_prepare_timeout_result<D: ReplyTimeoutDomains>(d: &mut D, tid: u64, asid: Asid) -> bool {
    d.rtd_tcbs(|tcbs| {
        let Some(tcb) = tcbs
            .iter_mut()
            .flatten()
            .find(|t| t.tid.0 == tid && t.asid == Some(asid))
        else {
            return false;
        };
        if !matches!(
            tcb.status,
            TaskStatus::Blocked(WaitReason::EndpointReceive(_))
        ) {
            return false;
        }
        tcb.ipc_timeout_fired = true;
        tcb.ipc_timeout_deadline = None;
        tcb.reply_timeout_token = None;
        true
    })
}

/// Commit a still-blocked exact receiver to `Runnable`, installing a canonical recv-v2
/// ERROR return into the saved frame. Returns the captured CPU affinity, or `None` if the
/// task is no longer the exact blocked receiver. This is a completion WAKE, not a reply
/// delivery: no user memory is copied on any path through this function.
///
/// Stage 200D parameterizes the result code so SERVER DEATH publishes through this exact
/// function rather than introducing a second resume path. `error_code` is the canonical
/// `SyscallError` discriminant to deliver — `TimedOut` for a fired deadline, `ServerDied`
/// for a dead replier — and it is the ONLY thing that differs between the two outcomes.
/// Stage 199G-B §A — **the ONE blocked-receive completion publication**, for every class that
/// completes a parked receiver remotely: reply timeout, server death, and (new in 199G-B) the
/// ordinary NR 2 / NR 5 receive-timeout drain.
///
/// It writes the result and nothing else — no status change, no wake, no enqueue, no user copy.
/// The caller owns the transition and performs it after this returns, which is what keeps the
/// `TimedOut` fact visible strictly before the receiver becomes `Runnable`.
///
/// # Why one body, and why it is architecture-shaped
///
/// The three ports deliver a remote completion by three different mechanisms, and getting any of
/// them wrong is silent:
///
/// * **x86_64** resumes a blocked recv by SAVED-FRAME return with no syscall re-run, so the
///   canonical result is installed straight into the saved result registers — `ret0` (RAX) = 0
///   and `err` (RCX) = the code, with RDX/R8 cleared. That is exactly the two writes the broad
///   `handle_ipc_recv_result_with_empty_error` empty arm performs (`set_err` +
///   `encode_transfer_cap_ret(None)`).
/// * **RISC-V** publishes through the canonical return helper, which owns the saved-continuation
///   mirror synchronization (`user_gprs` a0/a1 *and* their argument lanes).
/// * **AArch64** must NOT write a result register: its resume boundary mirrors `arg0..arg5` into
///   `x0..x5`, so any `user_gprs` write is overwritten — the defect Stage 200C2C2C fixed. It is
///   served by the parked record below.
///
/// The generation-bearing [`BlockedSyscallCompletion`](crate::kernel::task::BlockedSyscallCompletion)
/// is parked UNCONDITIONALLY on every port: it is the arch-neutral record of "this blocked
/// receiver was completed remotely, with this exact outcome and identity". AArch64 consumes it
/// at its resume boundary; x86_64 and RISC-V have already installed the equivalent saved result
/// and simply never consume it — a later receive bumps `blocked_recv_generation`, which
/// invalidates it.
///
/// `error_code` is the canonical `SyscallError` discriminant: `TimedOut` for an expired deadline,
/// `ServerDied` for a dead replier. It is the only thing that differs between the outcomes.
pub(crate) fn publish_blocked_recv_timeout_result_with_identity(
    tcb: &mut crate::kernel::task::ThreadControlBlock,
    error_code: u64,
    tid: u64,
    asid: Asid,
) {
    let timed_out = error_code;
    #[cfg(target_arch = "x86_64")]
    {
        tcb.user_context.arg0 = 0;
        tcb.user_context.user_gprs[0] = 0; // RAX = ret0
        tcb.user_context.user_gprs[2] = timed_out as usize; // RCX = error
        tcb.user_context.user_gprs[3] = 0; // RDX
        tcb.user_context.user_gprs[7] = 0; // R8
    }
    #[cfg(target_arch = "riscv64")]
    {
        tcb.publish_riscv_user_return(0, 0, timed_out as usize);
        // Stage 200C2C2C-R2C: attest the STORED TCB lanes — the middle link of the RISC-V return
        // chain (kernel final a0 at the resume boundary, stored TCB a0 here, first userspace a0
        // in the caller). Reporting them from the TCB *after* publication is what makes the three
        // independently observed values comparable.
        crate::yarm_log!(
            "RISCV_BLOCKED_RETURN_PUBLISHED tid={} code={} stored_a0={} stored_a1={} stored_arg0={} stored_arg1={} result=ok",
            tid,
            error_code,
            tcb.user_context.user_gprs[10],
            tcb.user_context.user_gprs[11],
            tcb.user_context.arg0,
            tcb.user_context.arg1
        );
    }
    tcb.pending_syscall_completion = Some(crate::kernel::task::BlockedSyscallCompletion {
        syscall_class: crate::kernel::task::BlockedSyscallClass::IpcRecv,
        result: timed_out,
        tid,
        asid,
        blocked_generation: tcb.blocked_recv_generation,
    });
    let _ = (timed_out, tid);
}

/// Stage 199G-B §A — [`publish_blocked_recv_timeout_result_with_identity`] for a caller that
/// already holds the exact TCB and needs the identity read back off it.
///
/// The ordinary receive-timeout drain has matched `{tid, asid, blocked_recv_generation}` before
/// reaching here, so taking the identity from the TCB names the same incarnation the claim
/// validated. A TCB with no bound ASID cannot be a user receiver awaiting a saved-frame resume,
/// so it publishes nothing rather than inventing an ASID for the parked record.
pub(crate) fn publish_blocked_recv_timeout_result(
    tcb: &mut crate::kernel::task::ThreadControlBlock,
    error_code: u64,
) {
    let tid = tcb.tid.0;
    let Some(asid) = tcb.asid else {
        return;
    };
    publish_blocked_recv_timeout_result_with_identity(tcb, error_code, tid, asid);
}

pub(crate) fn rt_commit_receiver_runnable<D: ReplyTimeoutDomains>(
    d: &mut D,
    tid: u64,
    asid: Asid,
    error_code: u64,
) -> Option<Option<crate::kernel::scheduler::CpuId>> {
    let timed_out = error_code;
    d.rtd_tcbs(|tcbs| {
        let tcb = tcbs.iter_mut().flatten().find(|t| {
            t.tid.0 == tid
                && t.asid == Some(asid)
                && matches!(
                    t.status,
                    TaskStatus::Blocked(WaitReason::EndpointReceive(_))
                )
        })?;
        // Stage 199G-B §A — ONE publication owner, shared with the ordinary-receive timeout
        // drain. The body moved to `publish_blocked_recv_timeout_result` so both callers write
        // the identical three-architecture shape instead of one of them re-deriving it.
        publish_blocked_recv_timeout_result_with_identity(tcb, timed_out, tid, asid);
        tcb.status = TaskStatus::Runnable;
        Some(tcb.cpu_affinity)
    })
}

/// Stage 200C1/200C2A/200C2B — the SINGLE reply-timeout completion transaction,
/// generic over the per-domain access `D`. Ordering (each a short bounded domain
/// claim, released before the next; enqueue LAST and non-fallible; no user copy):
/// (1) claim the exact due token — stale/duplicate fires fail here; (2) claim Timeout
/// terminal ownership — Reply/peer/exit/endpoint may have won; (3–5) revalidate exact
/// caller / endpoint gen / blocked-recv gen and claim the exact waiter; (6) install
/// the canonical TimedOut result on the still-blocked caller; (7) invalidate reply
/// authority; (8–9) Complete the terminal + token; (10–11) commit the caller
/// Runnable; (12) enqueue LAST.
pub(crate) fn complete_reply_timeout_over<D: ReplyTimeoutDomains>(
    d: &mut D,
    handle: &crate::kernel::deadline_token::DeadlineTokenHandle,
    _now_tick: u64,
) -> crate::runtime::ReplyTimeoutOutcome {
    use crate::runtime::ReplyTimeoutOutcome;
    let identity = handle.identity().terminal_identity;
    let record_index = identity.reply_record_index;
    let record_generation = identity.reply_record_generation;
    let token_index = handle.token_index();
    // SCHED-TIME-FOUNDATION1 A (IPC-TIMEOUT-CAP1): the caller's slot, promised BEFORE any claim.
    // No room: nothing is claimed and the obligation stays armed for a later pass, so the caller
    // can never be made `Runnable` without a placement.
    let Some(placement) = d.rtd_reserve(identity.caller_tid.0) else {
        return ReplyTimeoutOutcome::PlacementDeferred;
    };

    // (1) Claim the exact due token. Stale/duplicate fires fail HERE.
    let Some(fire_owner) = rt_claim_deadline_fire(d, handle) else {
        d.rtd_release(placement);
        return ReplyTimeoutOutcome::StaleToken;
    };
    // (2) Claim Timeout terminal ownership. Reply/peer/exit/endpoint may have won.
    let Some(terminal_owner) = rt_try_claim_timeout_terminal(d, record_index, &identity) else {
        rt_disarm_deadline_fire(d, token_index, &fire_owner);
        d.rtd_release(placement);
        return ReplyTimeoutOutcome::LostToTerminal;
    };
    // (3–5) Revalidate exact caller / endpoint gen / blocked-recv gen; claim waiter.
    let caller = ReceiverWaiterIdentity::new(identity.caller_tid, identity.caller_asid);
    let caller_ok = rt_is_blocked_receiver_exact(d, caller.tid.0, caller.asid);
    let endpoint_ok = rt_endpoint_generation_read(d, identity.reply_endpoint_index)
        == Some(identity.reply_endpoint_generation);
    let brg_ok = rt_blocked_recv_generation_for(d, caller.tid.0, caller.asid)
        == Some(identity.blocked_recv_generation);
    let waiter_ok = caller_ok
        && endpoint_ok
        && brg_ok
        && rt_claim_endpoint_waiter_exact(
            d,
            identity.reply_endpoint_index,
            identity.reply_endpoint_generation,
            caller,
        );
    if !waiter_ok {
        // Timeout owns the terminal but the caller/endpoint/waiter changed:
        // cleanup (invalidate + Complete terminal + token), wake NOBODY.
        let _ = rt_invalidate_reply_record(d, record_index, record_generation);
        let _ = rt_commit_reply_terminal(d, record_index, &terminal_owner);
        let _ = rt_complete_deadline_fire(d, token_index, &fire_owner);
        d.rtd_release(placement);
        return ReplyTimeoutOutcome::CleanupNoWake;
    }
    // (6) Prepare the canonical recv-v2 TIMEOUT result on the still-blocked caller.
    let _ = rt_prepare_timeout_result(d, caller.tid.0, caller.asid);
    // (7) Invalidate reply authority — late reply aliases become non-invokable.
    let _ = rt_invalidate_reply_record(d, record_index, record_generation);
    // (8) Complete the TerminalCell as Timeout. (9) Complete the token.
    let _ = rt_commit_reply_terminal(d, record_index, &terminal_owner);
    let _ = rt_complete_deadline_fire(d, token_index, &fire_owner);
    // (10–11) Commit the caller → Runnable.
    let Some(affinity) = rt_commit_receiver_runnable(
        d,
        caller.tid.0,
        caller.asid,
        crate::kernel::syscall::SyscallError::TimedOut as u64,
    ) else {
        d.rtd_release(placement);
        return ReplyTimeoutOutcome::CleanupNoWake;
    };
    // (12) Scheduler enqueue LAST — the sole externally visible action, no lock held.
    d.rtd_enqueue_reserved(placement);
    let _ = affinity;
    ReplyTimeoutOutcome::Woken
}

/// Stage 200D — the SINGLE server-death completion transaction, generic over the same
/// per-domain access `D` the reply-timeout transaction uses.
///
/// This is deliberately the timeout transaction's sibling, not a new mechanism: it claims
/// the SAME terminal cell through the SAME compare-exchange, revalidates the SAME caller /
/// endpoint / blocked-receive generations, and publishes its result through the SAME
/// `rt_commit_receiver_runnable` — differing only in the claimant (`PeerDeath`) and the
/// canonical code (`ServerDied`). There is no second authority store and no second resume
/// path.
///
/// The deadline is SUBORDINATE here. Death does not need a token to win: if one is armed
/// it simply becomes stale work, and a later scan loses at its own terminal claim. That is
/// the correct direction — deadline bookkeeping must never gate terminal ownership.
///
/// Ordering (each a short bounded domain claim, released before the next; enqueue LAST and
/// non-fallible; NO user-memory copy anywhere):
/// (1) claim `PeerDeath` terminal — Reply/Timeout/CallerExit/EndpointGone may have won;
/// (2–4) revalidate exact caller / endpoint generation / blocked-recv generation;
/// (5) claim the exact endpoint waiter; (6) prepare the canonical result;
/// (7) invalidate reply authority so late reply aliases are non-invokable;
/// (8) commit the terminal; (9) publish the caller's return state + `Runnable`;
/// (10) enqueue exactly once.
pub(crate) fn complete_server_death_over<D: ReplyTimeoutDomains>(
    d: &mut D,
    identity: &crate::kernel::terminal_ownership::TerminalIdentity,
) -> crate::runtime::ReplyTimeoutOutcome {
    use crate::runtime::ReplyTimeoutOutcome;
    let record_index = identity.reply_record_index;
    let record_generation = identity.reply_record_generation;
    // SCHED-TIME-FOUNDATION1 A (IPC-TIMEOUT-CAP1): the caller's slot, promised BEFORE any claim.
    // No room: nothing is claimed and the obligation stays armed for a later pass, so the caller
    // can never be made `Runnable` without a placement.
    let Some(placement) = d.rtd_reserve(identity.caller_tid.0) else {
        return ReplyTimeoutOutcome::PlacementDeferred;
    };

    // (1) The SINGLE authority. A reply that already reserved, a timeout that already
    // claimed, or a caller that already exited all make this fail — death then loses,
    // exactly as the accepted one-winner model requires.
    let Some(terminal_owner) = d.rtd_ipc(|ipc| {
        ipc.reply_terminal_ownership
            .get(record_index)
            .and_then(|cell| cell.try_claim_peer_death_terminal(identity))
    }) else {
        d.rtd_release(placement);
        return ReplyTimeoutOutcome::LostToTerminal;
    };
    // (2–5) Revalidate the exact caller incarnation, endpoint generation and blocked
    // receive generation, then claim the exact waiter. A restarted caller reusing the
    // numeric TID fails here, so death can never wake a replacement incarnation.
    let caller = ReceiverWaiterIdentity::new(identity.caller_tid, identity.caller_asid);
    let caller_ok = rt_is_blocked_receiver_exact(d, caller.tid.0, caller.asid);
    let endpoint_ok = rt_endpoint_generation_read(d, identity.reply_endpoint_index)
        == Some(identity.reply_endpoint_generation);
    let brg_ok = rt_blocked_recv_generation_for(d, caller.tid.0, caller.asid)
        == Some(identity.blocked_recv_generation);
    let waiter_ok = caller_ok
        && endpoint_ok
        && brg_ok
        && rt_claim_endpoint_waiter_exact(
            d,
            identity.reply_endpoint_index,
            identity.reply_endpoint_generation,
            caller,
        );
    if !waiter_ok {
        // Stage 200D-2B1B-i: the caller/endpoint incarnation that was armed is no longer the
        // one present. Both literals name the same real revalidation failure from the two
        // angles the checklist distinguishes — a changed caller {tid, asid} and a changed
        // reply-endpoint incarnation — and NOTHING is woken or enqueued on this path.
        crate::yarm_log!(
            "IPC_SERVER_DEATH_WRONG_CALLER_IDENTITY caller_tid={} caller_asid={} record_index={} record_generation={} waker=none result=fail",
            caller.tid.0,
            caller.asid.0,
            record_index,
            record_generation
        );
        crate::yarm_log!(
            "IPC_SERVER_DEATH_WRONG_ENDPOINT_GENERATION record_index={} record_generation={} caller_tid={} caller_asid={} waker=none result=fail",
            record_index,
            record_generation,
            caller.tid.0,
            caller.asid.0
        );
        // Death owns the terminal but the caller/endpoint/waiter changed: invalidate and
        // complete the terminal, wake NOBODY. (The caller-exit case lands here, which is
        // why caller exit yields `caller wake = 0`.)
        let _ = rt_invalidate_reply_record(d, record_index, record_generation);
        let _ = rt_commit_reply_terminal(d, record_index, &terminal_owner);
        d.rtd_release(placement);
        return ReplyTimeoutOutcome::CleanupNoWake;
    }
    // (6) Mark the blocked receive as completed-by-error, reusing the timeout path's
    // preparation step (it sets no result register of its own).
    let _ = rt_prepare_timeout_result(d, caller.tid.0, caller.asid);
    // (7) Late reply aliases become non-invokable.
    let _ = rt_invalidate_reply_record(d, record_index, record_generation);
    // (8) Complete the TerminalCell as PeerDeath — one-shot, terminal.
    let _ = rt_commit_reply_terminal(d, record_index, &terminal_owner);
    // Stage 200D-2B1A (§2): PeerDeath has WON the single terminal cell. Post-lock by
    // construction — the whole transaction runs from the deferred drain, which every port
    // invokes after its broad guard has dropped.
    // Stage 200D-2B1B-i (class 6): the terminal cell has really been committed to
    // PeerDeath. Recorded after `rt_commit_reply_terminal`, so a claim that lost the CAS
    // never reaches this counter.
    #[cfg(feature = "ipc-reply-timeout-oracle-core")]
    crate::kernel::boot::server_dies_counters::record(
        crate::kernel::boot::server_dies_counters::Transition::PeerDeathWinner,
    );
    crate::yarm_log!(
        "IPC_SERVER_DEATH_TERMINAL_CLAIM terminal=PeerDeath result=won record_index={} record_generation={} caller_tid={} caller_asid={} broad_lock=0",
        record_index,
        record_generation,
        caller.tid.0,
        caller.asid.0
    );
    // (9) Publish the canonical ServerDied return into the caller's saved context and
    // make it Runnable — the SAME publication the timeout path uses.
    let Some(affinity) = rt_commit_receiver_runnable(
        d,
        caller.tid.0,
        caller.asid,
        crate::kernel::syscall::SyscallError::ServerDied as u64,
    ) else {
        d.rtd_release(placement);
        return ReplyTimeoutOutcome::CleanupNoWake;
    };
    // Stage 200D-2B1B-i (classes 7 and 8): `rt_commit_receiver_runnable` performs BOTH the
    // canonical result publication and the Runnable transition, and returns `Some` only when
    // both committed — the `else` arm above returns without counting either. They are two
    // distinct classes because a future split of that seam must not silently collapse them,
    // and the stamps below prove the publication precedes the enqueue.
    #[cfg(feature = "ipc-reply-timeout-oracle-core")]
    {
        crate::kernel::boot::server_dies_counters::record(
            crate::kernel::boot::server_dies_counters::Transition::ResultPublication,
        );
        crate::kernel::boot::server_dies_counters::record(
            crate::kernel::boot::server_dies_counters::Transition::RunnableTransition,
        );
    }
    // Stage 200D-2B1A (§2): the canonical ServerDied is now in the caller's saved context
    // and the caller is Runnable — publication strictly BEFORE the enqueue below, so no
    // scheduler can select the caller before its result exists.
    crate::yarm_log!(
        "IPC_SERVER_DEATH_COMPLETION_COMMITTED code={} caller_tid={} caller_asid={} record_index={} record_generation={} runnable=1 broad_lock=0 result=ok",
        crate::kernel::syscall::SyscallError::ServerDied as u64,
        caller.tid.0,
        caller.asid.0,
        record_index,
        record_generation
    );
    // (10) Scheduler enqueue LAST — the sole externally visible action, exactly once.
    d.rtd_enqueue_reserved(placement);
    // Stage 200D-2B1B-i (class 9): stamped after the real enqueue, so
    // `result_before_enqueue()` compares two stamps taken at the two real operations.
    #[cfg(feature = "ipc-reply-timeout-oracle-core")]
    crate::kernel::boot::server_dies_counters::record(
        crate::kernel::boot::server_dies_counters::Transition::CallerEnqueue,
    );
    crate::yarm_log!(
        "IPC_SERVER_DEATH_CALLER_ENQUEUED caller_tid={} caller_asid={} enqueues=1 broad_lock=0 result=ok",
        caller.tid.0,
        caller.asid.0
    );
    let _ = affinity;
    crate::yarm_log!(
        "IPC_SERVER_DEATH_OK arch={} terminal=PeerDeath death_result=ServerDied caller_wakes=1 reply_aliases_invalid=1 reply_copies=0 result=ok",
        crate::kernel::boot::REPLY_TIMEOUT_ARCH
    );
    // Stage 200D-2B1B-i: audit the instance HERE — the one point where all nine transitions
    // have happened for this record. This is the production caller that makes the leak and
    // count literals reachable in a real image; without it `audit_success_path` would be a
    // hosted-only declaration and the linker would strip its literals out of the boot binary,
    // which is precisely the "declaration without a use site" defect this project keeps
    // finding. Read-only: it emits markers and returns a verdict, and nothing downstream
    // branches on it.
    #[cfg(feature = "ipc-reply-timeout-oracle-core")]
    if crate::kernel::boot::x86_ipc_reply_timeout_oracle_mode()
        == crate::kernel::boot::IPC_REPLY_TIMEOUT_MODE_SERVER_DIES
    {
        let ok = crate::kernel::boot::server_dies_counters::audit_success_path();
        crate::yarm_log!(
            "IPC_SERVER_DEATH_TRANSITION_AUDIT vector={:?} result_before_enqueue={} result={}",
            crate::kernel::boot::server_dies_counters::vector(),
            u32::from(crate::kernel::boot::server_dies_counters::result_before_enqueue()),
            if ok { "ok" } else { "fail" }
        );
    }
    ReplyTimeoutOutcome::Woken
}

impl IpcSubsystem {
    /// Stage 198E3B2B2 — endpoint RECEIVE-waiter slot accessors. The slot stores a complete
    /// [`ReceiverWaiterIdentity`]; every authority operation (claim / clear / cleanup / restore) goes
    /// through these, so numeric TID alone can never authorize a waiter mutation.

    /// The present receiver waiter's TID (for waking / telemetry only — never an authority check).
    pub(crate) fn endpoint_waiter_tid(&self, idx: usize) -> Option<ThreadId> {
        self.endpoint_waiter_record(idx).map(|r| r.tid())
    }

    /// The present receiver waiter's COMPLETE identity, or `None`.
    ///
    /// Stage 199D-WA3C1: a narrow projection of the authoritative record, so the many callers
    /// that only need `{tid, asid}` never have to know the slot's storage layout — and never
    /// silently discard the generation the record now carries.
    pub(crate) fn endpoint_waiter_identity(&self, idx: usize) -> Option<ReceiverWaiterIdentity> {
        self.endpoint_waiter_record(idx).map(|r| r.receiver)
    }

    /// Stage 199D-WA3C1: the AUTHORITATIVE published waiter record, generation and all.
    pub(crate) fn endpoint_waiter_record(&self, idx: usize) -> Option<EndpointWaiterRecord> {
        self.endpoint_waiters.get(idx).copied().flatten()
    }

    /// IPC-LEASE1: the waiter at `idx` and the wait generation of the receive it is blocked in.
    pub(crate) fn endpoint_waiter_receive(
        &self,
        idx: usize,
    ) -> Option<(ReceiverWaiterIdentity, u64)> {
        self.endpoint_waiter_record(idx)
            .map(|r| (r.receiver, r.wait_generation))
    }

    /// Whether a receiver waiter is present at `idx` (no identity comparison).
    pub(crate) fn endpoint_waiter_present(&self, idx: usize) -> bool {
        self.endpoint_waiters.get(idx).map(Option::is_some) == Some(true)
    }

    /// Publish the complete record at `idx`, returning the superseded record, if any.
    ///
    /// IPC-DISPLACE1: one live receiver per endpoint. A record for a DIFFERENT `{tid, asid}`, or
    /// for the same receiver without a strictly newer wait generation, is refused with no
    /// mutation and `None` is returned; only the same receiver blocking again supersedes its own
    /// record. (Stage 199D-WA3C1 had kept last-receiver-wins, which stranded the replaced task.)
    ///
    /// Stage 199D-WA3C2: [`Self::publish_endpoint_waiter`] is **the one place an arriving
    /// incarnation is armed** in the ownership table, for the same structural reason the
    /// direct-ack lease and the waiter census live in these two bodies — a new publication path
    /// inherits ownership rather than having to remember it. This shim keeps the many call sites
    /// that only need the displaced record unchanged.
    pub(crate) fn set_endpoint_waiter(
        &mut self,
        idx: usize,
        record: EndpointWaiterRecord,
    ) -> Option<EndpointWaiterRecord> {
        self.publish_endpoint_waiter(idx, record).0
    }

    /// [`Self::set_endpoint_waiter`] with its ownership verdict.
    ///
    /// The verdict is what a publication policy needs and the plain shim cannot express: whether
    /// the arriving incarnation actually took ownership of the endpoint, or whether an in-flight
    /// owner still holds the previous one. `permits_publication()` is false in exactly the cases
    /// where a caller must unwind rather than proceed.
    pub(crate) fn publish_endpoint_waiter(
        &mut self,
        idx: usize,
        record: EndpointWaiterRecord,
    ) -> (
        Option<EndpointWaiterRecord>,
        crate::kernel::boot::waiter_ownership::WaiterOwnershipTransition,
    ) {
        use crate::kernel::boot::waiter_ownership::WaiterOwnershipTransition;
        let displaced = self.endpoint_waiters.get(idx).copied().flatten();
        // IPC-DISPLACE1 — ONE LIVE RECEIVER PER ENDPOINT, decided before any mutation.
        //
        // A LIVE record — its exact incarnation armed and unclaimed at the current endpoint
        // generation — names a receiver that is still `Blocked` on this endpoint: every path
        // that ends a receive wait takes or clears its record (delivery, direct claim, timeout,
        // destroy, death, reap, every unwind). Replacing it with a DIFFERENT receiver would
        // leave that task blocked with no record for any wake to find — only a deadline could
        // ever release it. So a different `{tid, asid}` is refused, and so is the same receiver
        // unless its wait generation is strictly newer (it blocked again; the old record is
        // superseded below). The refusal returns before the superseded-generation retirement,
        // the ownership pre-flight and the census, so the live record, its ownership slot, its
        // direct-ack lease and the census are exactly as found. A record left over from a
        // superseded endpoint generation is not live and keeps the stale-retirement path below.
        let refused_by = displaced
            .filter(|old| self.waiter_ownership_record_is_live(idx, *old))
            .filter(|live| {
                live.receiver != record.receiver || record.wait_generation <= live.wait_generation
            });
        if let Some(live) = refused_by {
            crate::yarm_log!(
                "WA3C2_WAITER_PUBLISH_REFUSED endpoint={} new_tid={} new_wait_gen={} reason=live_receiver_armed live_tid={} live_wait_gen={}",
                idx,
                record.tid().0,
                record.wait_generation,
                live.tid().0,
                live.wait_generation
            );
            return (
                None,
                WaiterOwnershipTransition::LiveReceiverArmed {
                    holding: live.receiver,
                },
            );
        }
        // A recycled endpoint index may still name an incarnation of the generation that was
        // destroyed. That incarnation is unclaimable and unretirable by key, so reclaim it here
        // — otherwise a destroyed-and-recreated endpoint would refuse every future receiver.
        if let Some(stale) = self.waiter_ownership_retire_superseded(idx) {
            crate::yarm_log!(
                "WA3C2_WAITER_SUPERSEDED_RETIRED endpoint={} holding={:?}",
                idx,
                stale
            );
        }
        // Stage 199D-WA3C2 — PRE-FLIGHT, before any mutation whatsoever.
        //
        // Ownership is asked first because it is the only step that can refuse, and a refusal
        // must leave the waiter table, the direct-ack lease and the waiter census exactly as
        // found so the publisher's unwind is a true no-op.
        //
        // It asks the ownership SLOT, not the displaced record. The direct transactions remove
        // the waiter as part of claiming it, so the common conflict is precisely the one with
        // no displaced record to look at: an empty waiter slot whose incarnation an owner is
        // still driving.
        let admission = self.waiter_ownership_publication_admits(idx, displaced, record);
        if !admission.permits_publication() {
            crate::yarm_log!(
                "WA3C2_WAITER_PUBLISH_REFUSED endpoint={} new_tid={} new_wait_gen={} reason={}",
                idx,
                record.tid().0,
                record.wait_generation,
                admission.as_str()
            );
            return (None, admission);
        }
        // The DISPLACED-RECEIVER TRANSITION. The pre-flight already proved the departing
        // incarnation is not under a live claim, so this cannot refuse — but it is still
        // checked rather than assumed, because an unsettled departure would wedge the index.
        let departure = match displaced {
            Some(old) => self.waiter_ownership_displace(idx, old),
            None => WaiterOwnershipTransition::AlreadyConsistent,
        };
        if let WaiterOwnershipTransition::HeldByOwner { owner } = departure {
            crate::yarm_log!(
                "WA3C2_WAITER_PUBLISH_REFUSED endpoint={} new_tid={} new_wait_gen={} reason=departing_held_by owner={}",
                idx,
                record.tid().0,
                record.wait_generation,
                owner.as_str()
            );
            return (None, departure);
        }
        // A displacement removes the old waiter, so its direct-ack lease must retire with it —
        // exactly as any other removal would. Without this a replaced waiter's lease would
        // outlive its waiter, which is the leak the central removal body exists to prevent.
        if let Some(old) = displaced {
            self.release_direct_ack_lease(idx, old.receiver, old.wait_generation, None);
        }
        self.endpoint_waiters[idx] = Some(record);
        // Stage 199D independent census: the waiter table's own publisher maintains the
        // count, so it cannot drift by a path forgetting to report. A displacement is net
        // zero — one waiter left as another arrived — and is recorded as both (IPC-SEAL2), so
        // that an observer of the table sees it change.
        if displaced.is_some() {
            crate::kernel::direct_ack_census::note_waiter_unlinked();
        }
        crate::kernel::direct_ack_census::note_waiter_linked();
        let arrival = self.waiter_ownership_reconcile_arrival(idx, record);
        if let WaiterOwnershipTransition::ArmRefused { holding } = arrival {
            // The pre-flight admitted this publication, so reaching here means the slot moved
            // underneath it — impossible inside one rank-3 section. Report it loudly rather
            // than silently leaving an unowned waiter behind.
            crate::yarm_log!(
                "WA3C2_WAITER_ARM_REFUSED endpoint={} tid={} wait_gen={} holding={:?}",
                idx,
                record.tid().0,
                record.wait_generation,
                holding
            );
        }
        (displaced, arrival)
    }

    /// Stage 199D — **the one place a departing endpoint receive-waiter retires its
    /// direct-IPC acknowledgement lease.**
    ///
    /// A direct-IPC acknowledgement is published when a task commits a blocking recv-v2, and
    /// it names that exact waiter's `{tid, asid}` together with the userspace payload and
    /// metadata pointers the delivery would write to. The lease is therefore only meaningful
    /// for as long as the waiter is linked: the moment the slot is cleared, any pair still
    /// holding that identity is stale, and a direct delivery that claimed it would copy into
    /// the buffers of a task that is no longer waiting.
    ///
    /// Before this hook the only way to retire a pair was a direct delivery's `consume`, so
    /// **publication was driven by blocking and consumption by delivery, and the two were
    /// never paired**: every waiter satisfied by the legacy path, a timeout, a cancellation,
    /// task or server death, endpoint destruction or stale cleanup orphaned a committed slot
    /// permanently.
    ///
    /// It lives *inside* the waiter accessors rather than at the terminal branches on purpose.
    /// Every canonical removal edge in the kernel — `take_endpoint_waiter`,
    /// `clear_endpoint_waiter_if_identity`, `clear_endpoint_waiters_for_identity` — funnels
    /// through these three primitives, so hooking them makes the lease structurally owned by
    /// the waiter lifecycle. Scattering `release` calls across the terminal branches would
    /// make coverage a matter of vigilance; here a new removal path gets it for free, and a
    /// guard test pins that no caller releases a lease directly.
    ///
    /// Both stores are asked, because the same endpoint-index space carries blocked *servers*
    /// (a request endpoint) and blocked *callers* (a reply endpoint). Each release is exact in
    /// all four components — endpoint index, endpoint generation, waiter TID, waiter ASID — so
    /// the store that does not hold this pair mutates nothing and is not even counted.
    ///
    /// IPC-LEASE1 — `held` names the consumed acknowledgement of the direct transaction whose own
    /// waiter claim is performing this removal. That store's release is the deferring
    /// `release_holding`: the transaction still owns the receive, so its acknowledgement is
    /// retired by the claim's settlement (see [`Self::retire_held_direct_ack_lease`]), never here.
    /// Every other removal passes `None` and ends the lease exactly as before.
    ///
    /// IPC-LEASE1 — `receive_generation` is the removed record's wait generation: the exact
    /// receive this removal ends. The transitions do not depend on it (the endpoint has one
    /// waiter record, so its removal is authoritative for whatever this waiter's slot holds);
    /// it lets each store classify and report a release that met something other than that
    /// receive's own live publication (IPC-SF05 evidence).
    fn release_direct_ack_lease(
        &self,
        idx: usize,
        waiter: ReceiverWaiterIdentity,
        receive_generation: u64,
        held: Option<crate::kernel::boot::HeldDirectAckLease>,
    ) {
        use crate::kernel::boot::DirectAckStoreKind;
        // The endpoint GENERATION is what makes the release safe against slot recycling: a
        // pair published for an earlier incarnation of this index must survive untouched.
        let Some(&generation) = self.endpoint_generations.get(idx) else {
            return;
        };
        let held_seq = |store| held.filter(|h| h.store == store).map(|h| h.seq);
        let _ = crate::kernel::boot::ipccall_direct_ack::release_receive(
            idx,
            generation,
            waiter,
            receive_generation,
            held_seq(DirectAckStoreKind::Request),
        );
        let _ = crate::kernel::boot::ipcreply_direct_ack::release_receive(
            idx,
            generation,
            waiter,
            receive_generation,
            held_seq(DirectAckStoreKind::Reply),
        );
    }

    /// IPC-LEASE1 — the deferred half of a held lease: retire the transaction's consumed
    /// acknowledgement once its waiter claim settles as delivered (consume) or abandoned (cancel).
    /// A claim settled by restore never reaches here — the same receive is republished and its
    /// acknowledgement stays restorable by its owner. Called only from those two settlements.
    pub(crate) fn retire_held_direct_ack_lease(
        &self,
        held: crate::kernel::boot::HeldDirectAckLease,
    ) -> bool {
        use crate::kernel::boot::DirectAckStoreKind;
        match held.store {
            DirectAckStoreKind::Request => {
                crate::kernel::boot::ipccall_direct_ack::retire_consumed(held.seq)
            }
            DirectAckStoreKind::Reply => {
                crate::kernel::boot::ipcreply_direct_ack::retire_consumed(held.seq)
            }
        }
    }

    /// Report one endpoint receive-waiter removal to the independent census.
    ///
    /// Separate from [`Self::release_direct_ack_lease`] on purpose: the census must stay a
    /// measurement of the WAITER TABLE, independent of whether the acknowledgement store had
    /// a lease for that waiter — otherwise it could not detect a store that failed to issue
    /// one. It is called from the same three primitives for the same reason: coverage should
    /// be structural, not remembered.
    fn note_waiter_removed(&self) {
        crate::kernel::direct_ack_census::note_waiter_unlinked();
    }

    /// Stage 199D-WA3C1 — **the ONE place an endpoint waiter slot is cleared.**
    ///
    /// Every removal family below delegates here, so the three things that must happen exactly
    /// once per departing waiter — slot clear, direct-ack lease release, census unlink — are one
    /// step that cannot half-happen and cannot be forgotten by a new caller.
    ///
    /// `expected` is the exact record a caller already knows it is removing; `None` means
    /// "whatever is there". A mismatch removes nothing and reports `None`.
    ///
    /// `held` is `None` for every removal except a direct transaction's own waiter claim, which
    /// names the acknowledgement it holds (IPC-LEASE1, see [`Self::release_direct_ack_lease`]).
    fn remove_endpoint_waiter_at(
        &mut self,
        idx: usize,
        expected: Option<EndpointWaiterRecord>,
        held: Option<crate::kernel::boot::HeldDirectAckLease>,
    ) -> Option<EndpointWaiterRecord> {
        let record = self.endpoint_waiter_record(idx)?;
        if let Some(expected) = expected
            && expected != record
        {
            return None;
        }
        self.endpoint_waiters[idx] = None;
        // The lease identity contract is `{endpoint index, endpoint generation, receiver}` and is
        // deliberately NOT re-keyed on `wait_generation`: WA3C1 changes the waiter record, not the
        // direct-ack contract.
        self.release_direct_ack_lease(idx, record.receiver, record.wait_generation, held);
        self.note_waiter_removed();
        // Stage 199D-WA3C2 — **the one place a departing incarnation is retired** in the
        // ownership table. Every removal family funnels here, so timeout, notification wake,
        // legacy delivery, endpoint destruction and task death all retire without a single
        // scattered call.
        //
        // `HeldByOwner` is the EXPECTED report on the direct/shared-region claim paths: those
        // claim the incarnation and *then* remove the waiter, and the whole point of the claim
        // is that the slot stays occupied across the lock release until its owner settles. So
        // it is deliberately silent — it is the mechanism working, not an anomaly.
        let _ = self.waiter_ownership_reconcile_departure(idx, record);
        Some(record)
    }

    /// Remove the EXACT record at `idx`, discarding nothing. Returns whether it was removed.
    ///
    /// Preferred over the identity-only clears wherever the caller already holds the record, so a
    /// stale incarnation cannot remove a replacement that reused the same `{tid, asid}`.
    pub(crate) fn remove_endpoint_waiter_exact(
        &mut self,
        idx: usize,
        record: EndpointWaiterRecord,
    ) -> bool {
        self.remove_endpoint_waiter_at(idx, Some(record), None)
            .is_some()
    }

    /// Unconditionally take (remove + return) the waiter at `idx`.
    pub(crate) fn take_endpoint_waiter(&mut self, idx: usize) -> Option<ReceiverWaiterIdentity> {
        self.remove_endpoint_waiter_at(idx, None, None)
            .map(|r| r.receiver)
    }

    /// Unconditionally take the complete record at `idx`.
    pub(crate) fn take_endpoint_waiter_record(
        &mut self,
        idx: usize,
    ) -> Option<EndpointWaiterRecord> {
        self.remove_endpoint_waiter_at(idx, None, None)
    }

    /// IPC-LEASE1 — take the waiter at `idx` on behalf of the direct transaction that holds
    /// `held` (its consumed acknowledgement for this receive). Identical to
    /// [`Self::take_endpoint_waiter`] except that the held acknowledgement's retirement is deferred
    /// to the transaction's claim settlement.
    pub(crate) fn take_endpoint_waiter_holding(
        &mut self,
        idx: usize,
        held: crate::kernel::boot::HeldDirectAckLease,
    ) -> Option<ReceiverWaiterIdentity> {
        self.remove_endpoint_waiter_at(idx, None, Some(held))
            .map(|r| r.receiver)
    }

    /// Clear the slot at `idx` iff it EXACTLY matches `identity` (full generation-bearing compare).
    /// Returns true iff a waiter was cleared. Never removes a replacement task's waiter.
    pub(crate) fn clear_endpoint_waiter_if_identity(
        &mut self,
        idx: usize,
        identity: ReceiverWaiterIdentity,
    ) -> bool {
        // Identity-keyed by design: a REBLOCKED waiter (same `{tid, asid}`, new wait generation)
        // is still this receiver, and the accepted semantics of this API are that it clears it.
        // What it must never do is clear a DIFFERENT receiver — that protection is the identity
        // compare, and it is unchanged.
        let Some(record) = self.endpoint_waiter_record(idx) else {
            return false;
        };
        if record.receiver != identity {
            return false;
        }
        self.remove_endpoint_waiter_at(idx, Some(record), None)
            .is_some()
    }

    /// Clear EVERY endpoint receive-waiter slot whose complete identity matches `identity`
    /// (task-teardown / timeout cleanup — identity-keyed, so a replacement waiter is never removed).
    pub(crate) fn clear_endpoint_waiters_for_identity(&mut self, identity: ReceiverWaiterIdentity) {
        // Indexed rather than iterator-based so the lease release — which reads the endpoint
        // generation table — can run per slot without holding a mutable borrow across it.
        for idx in 0..self.endpoint_waiters.len() {
            let Some(record) = self.endpoint_waiter_record(idx) else {
                continue;
            };
            if record.receiver == identity {
                self.remove_endpoint_waiter_at(idx, Some(record), None);
            }
        }
    }

    /// Whether any endpoint receive-waiter slot still holds the complete `identity`.
    pub(crate) fn any_endpoint_waiter_is(&self, identity: ReceiverWaiterIdentity) -> bool {
        self.endpoint_waiters
            .iter()
            .flatten()
            .any(|r| r.receiver == identity)
    }
}

/// Stage 200D-1 — the outcome of an exact reverse-link detach. Production callers
/// collapse every non-`Detached` value to "nothing to do"; the distinction exists so the
/// hosted lifecycle tests can tell "the link was never there" apart from "a DIFFERENT link
/// is live", which are very different bugs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DetachOutcome {
    /// The exact link was present and has been removed. This is the only mutating result.
    Detached,
    /// No link is registered on that server incarnation — the idempotent repeat case.
    AlreadyAbsent,
    /// The server `{tid, asid}` does not resolve to a live task incarnation.
    StaleServerIdentity,
    /// A link is present for this record SLOT, but at a different record generation:
    /// the slot was reclaimed and reused since registration.
    StaleRecordGeneration,
    /// A link is present and live, but for a DIFFERENT record. Never removed — removing
    /// it would silently strip a valid outstanding authority.
    DifferentLiveLink,
}

impl DetachOutcome {
    /// `true` only when this call actually removed the link.
    #[must_use]
    pub(crate) fn detached(self) -> bool {
        matches!(self, Self::Detached)
    }
}

/// U6 §5 — which of the two blocking-send origins a commit came from. Telemetry only: both
/// origins share one body and one contract, and this names which caller reached it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockingSendOrigin {
    /// A `Synchronous` endpoint with no receiver waiting.
    SynchronousNoWaiter,
    /// A `Buffered` endpoint whose queue is full.
    BufferedFull,
}

impl BlockingSendOrigin {
    pub(crate) const fn slug(self) -> &'static str {
        match self {
            Self::SynchronousNoWaiter => "synchronous_no_waiter",
            Self::BufferedFull => "buffered_full",
        }
    }
}

/// U6 §5 — which contract the caller of the send body is able to honour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockingSendRoute {
    /// The caller needs the pre-U6 contract: on a blocking origin, commit in-lock and return
    /// `Err(WouldBlock)`. Every in-kernel send entry uses this.
    Legacy,
    /// The caller is on the trap path and will run the post-lock drain, so a blocking origin
    /// may publish a commit instead of performing one.
    PublicationEligible,
}

/// U6 §5 — the private typed outcome of the publishing send entry.
///
/// It is a THIRD state, not a boolean and not an error overload, because "the caller is not
/// blocked, has not completed, and must not have a syscall result written yet" is genuinely
/// distinct from both success and failure. Encoding it as `Err(WouldBlock)` (the pre-U6 shape)
/// is precisely what would make the producer's caller run the readback that U6 must bypass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockingSendProducerOutcome {
    /// The send finished under the broad lock — delivered, queued, or handed off.
    CompletedImmediately,
    /// A blocking-send commit is STASHED and not yet performed. The caller must leave the
    /// frame alone and let the post-lock drain decide; the drain's typed disposition is what
    /// finally determines the syscall's result.
    PublicationPending,
    /// SEND-TIMEOUT-ARB1: the in-lock route PARKED the sender — its waiter is published and owns
    /// the message and any transfer envelope. The caller reports `WouldBlock` but must not
    /// release the envelope: the cycle's winner (a receiver or a timeout) owns it.
    BlockedInLock,
}

/// U9-RX2 — THE one recv-waiter publication policy: an atomic queue-recheck and
/// last-receiver-wins publish, performed entirely inside a caller-supplied rank-3 (IPC)
/// critical section.
///
/// Both forms call this and neither re-derives it: the broad
/// [`KernelState::publish_recv_waiter_live`] runs it under `with_ipc_state_mut`, and the
/// off-lock `SharedKernel::publish_recv_waiter_split` runs the identical body under
/// `with_ipc_split_mut`. Last-receiver-wins replacement is PRESERVED deliberately — whether YARM
/// should keep replacement at all is WA3C2's question, and this must not answer it by accident.
/// 199E-DL — the typed outcome of arming a committed reply wait.
///
/// Distinguishes the three cases the caller must treat differently, so "not a reply wait" can
/// never be confused with "a reply wait whose deadline could not be reserved".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplyWaitArm {
    /// Not a reply/call wait at all — an ordinary receive, which owns no reply record. Nothing
    /// was armed and nothing is owed.
    NotAReplyWait,
    /// Armed. `token` is `Some` only for a finite wait that reserved its deadline; the caller
    /// still owes that token a rank-2 publication.
    Armed {
        identity: crate::kernel::terminal_ownership::TerminalIdentity,
        token: Option<crate::kernel::deadline_token::DeadlineTokenHandle>,
    },
    /// A finite reply wait whose terminal armed but whose deadline could not be reserved. The
    /// caller must unwind the block rather than park with a deadline it cannot own.
    DeadlineRefused {
        identity: crate::kernel::terminal_ownership::TerminalIdentity,
    },
}

/// 199E-DL — reserve one exact generation-bearing deadline token. Rank 3 only.
///
/// This is THE reservation policy; `KernelState::arm_deadline_token` is a thin broad-lock
/// adapter over it, so the split route and the broad route cannot drift.
///
/// A reservation is NOT yet claimable. The timeout collector reaches a token only through the
/// caller's TCB — it scans TCBs, requires `ipc_timeout_deadline`, and then follows
/// `tcb.reply_timeout_token` — and every other touch of `reply_deadline_tokens` is keyed by a
/// handle already read from a TCB. There is no free scan of the store. So the interval between
/// this reservation and the TCB publication is one in which nothing can find the token, which is
/// exactly the window a `Pending` state would otherwise have to close.
pub(crate) fn arm_deadline_token_locked(
    ipc: &mut IpcSubsystem,
    record_index: usize,
    record_generation: u64,
    token_generation: u64,
    terminal_epoch: u64,
    terminal_identity: crate::kernel::terminal_ownership::TerminalIdentity,
) -> Result<
    crate::kernel::deadline_token::DeadlineTokenHandle,
    crate::kernel::deadline_token::DeadlineArmError,
> {
    use crate::kernel::deadline_token::{DeadlineArmError, DeadlineTokenIdentity};
    // Part 5 — validate the CURRENT terminal identity/epoch (Open, exact).
    let terminal_ok = ipc
        .reply_terminal_ownership
        .get(record_index)
        .is_some_and(|cell| {
            cell.is_open()
                && *cell.identity() == terminal_identity
                && cell.current_epoch() == terminal_epoch
                && terminal_identity.reply_record_index == record_index
                && terminal_identity.reply_record_generation == record_generation
        });
    if !terminal_ok {
        return Err(DeadlineArmError::TerminalNotOpen);
    }
    // One active registration per reply record (no silent overwrite).
    let already = ipc.reply_deadline_tokens.iter().any(|t| {
        (t.is_armed() || t.is_fire_claimed())
            && t.identity().terminal_identity.reply_record_index == record_index
            && t.identity().terminal_identity.reply_record_generation == record_generation
    });
    if already {
        return Err(DeadlineArmError::AlreadyArmed);
    }
    // Reserve a free slot; bounded failure when the store is full.
    let free = ipc.reply_deadline_tokens.iter().position(|t| t.is_free());
    let Some(slot) = free else {
        return Err(DeadlineArmError::StoreFull);
    };
    let identity = DeadlineTokenIdentity {
        token_index: slot,
        token_generation,
        terminal_epoch,
        terminal_identity,
    };
    ipc.reply_deadline_tokens[slot]
        .arm(identity)
        .ok_or(DeadlineArmError::AlreadyArmed)
}

/// 199E-ARM — arm the reply-terminal ownership cell for a COMMITTED blocking receive.
///
/// This is THE arming policy, and it is rank 3 only: everything it reads and writes lives in
/// `IpcSubsystem`. It is called from inside the same rank-3 scope that publishes the endpoint
/// waiter, so the waiter and its terminal owner become visible together and there is no window
/// in which a committed reply wait exists with no owner to claim.
///
/// ## Why this had to move
///
/// `arm_reply_terminal` had exactly one production caller, `arm_production_reply_deadline`, and
/// that had exactly one call site: the IN-LOCK `block_current_on_receive_with_deadline`. Blocking
/// receives are serviced by the pre-lock split route, which publishes its own waiter and armed
/// nothing — so in production NOTHING was ever armed. Server death then could not settle: the
/// post-lock drain revalidates its work item against the ARMED identity and found the cell at its
/// default `{tid 0, asid 0, generation 0}`, reported
/// `IPC_SERVER_DEATH_WRONG_SERVER_IDENTITY armed_tid=0 armed_asid=0`, took
/// `outcome=stale_identity`, and the blocked caller was never woken with `ServerGone`.
///
/// ## Exactly which waits arm
///
/// Only a genuine reply/call wait: a live reply record whose reservation is `Available` must
/// already name this exact `{caller_tid, caller_asid}` at this exact reply endpoint. An ordinary
/// receive owns no such record and is untouched, so NR 2 / NR 5 timeout semantics are unchanged.
/// A finite deadline is NOT required — the cell is the single authority for reply, timeout, peer
/// death, caller exit and endpoint destruction, and only one of those five is a timeout.
///
/// ## Duplicate arming
///
/// An identity already armed EXACTLY is left alone rather than re-armed: `arm` bumps the cell's
/// epoch, which would invalidate a deadline token keyed on the old epoch. A different identity is
/// a different record incarnation and is armed normally.
///
/// Returns a typed [`ReplyWaitArm`].
pub(crate) fn arm_reply_terminal_for_committed_block_locked(
    ipc: &mut IpcSubsystem,
    caller: ReceiverWaiterIdentity,
    reply_eidx: usize,
    wait_generation: u64,
    has_finite_deadline: bool,
) -> ReplyWaitArm {
    // (1) The reply record this caller is waiting on, by EXACT incarnation and reply endpoint.
    let mut found = None;
    for idx in 0..super::MAX_REPLY_CAPS {
        let Some(Some(record)) = ipc.reply_caps.get(idx) else {
            continue;
        };
        if record.reservation != super::ReplyRecordReservation::Available {
            continue;
        }
        if record.caller_tid != caller.tid || record.caller_asid != caller.asid {
            continue;
        }
        if let CapObject::Endpoint { index, .. } = record.reply_endpoint
            && index == reply_eidx
        {
            found = Some((idx, ipc.reply_cap_generations[idx], *record));
            break;
        }
    }
    let Some((record_index, record_generation, record)) = found else {
        return ReplyWaitArm::NotAReplyWait;
    };

    // (2) The generation-bearing identity, built from the live record exactly as
    // `reply_terminal_identity` builds it. The deadline-token generation is `Some` only for a
    // finite wait, so an unregistered deadline is never implied.
    let CapObject::Endpoint {
        index: reply_endpoint_index,
        generation: reply_endpoint_generation,
    } = record.reply_endpoint
    else {
        return ReplyWaitArm::NotAReplyWait;
    };
    let identity = crate::kernel::terminal_ownership::TerminalIdentity {
        reply_record_index: record_index,
        reply_record_generation: record_generation,
        caller_tid: record.caller_tid,
        caller_asid: record.caller_asid,
        replier_tid: record.responder_tid.unwrap_or(ThreadId(0)),
        replier_asid: record.replier_asid.unwrap_or(Asid(0)),
        reply_endpoint_index,
        reply_endpoint_generation,
        blocked_recv_generation: wait_generation,
        deadline_token_generation: has_finite_deadline.then_some(wait_generation),
    };

    // (3) Arm, idempotently.
    let Some(cell) = ipc.reply_terminal_ownership.get_mut(record_index) else {
        return ReplyWaitArm::NotAReplyWait;
    };
    if *cell.identity() != identity {
        cell.arm(identity);
    }
    let terminal_epoch = cell.current_epoch();

    // (4) 199E-DL — for a FINITE wait, reserve the deadline token in this same rank-3 scope, so
    // the terminal cell and its registration are decided together and cannot disagree. The token
    // is not claimable yet: the collector reaches a token only through the caller's TCB, which
    // the caller publishes next under rank 2. A refused reservation leaves the terminal armed and
    // is reported to the caller, which unwinds the whole block.
    let token = if has_finite_deadline {
        match arm_deadline_token_locked(
            ipc,
            record_index,
            record_generation,
            wait_generation,
            terminal_epoch,
            identity,
        ) {
            Ok(handle) => Some(handle),
            Err(_) => return ReplyWaitArm::DeadlineRefused { identity },
        }
    } else {
        None
    };
    ReplyWaitArm::Armed { identity, token }
}

/// AP-SCHED4 §A1 — what an arming did with a server death parked on its record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParkedDeathHandoff {
    /// Nothing parked for this record incarnation.
    NothingParked,
    /// The parked item is now claimable; it stays owned by the park until a drain takes it.
    MarkedClaimable,
    /// It was already claimable — this is the same handoff again, not a second one.
    AlreadyClaimable,
    /// The park held an item for an EARLIER incarnation of this record slot (the record was
    /// reclaimed and reused before its caller ever armed). It names a record that no longer
    /// exists, so it is discarded here, where the new incarnation proves it stale.
    StaleDiscarded { generation: u64 },
}

impl ParkedDeathHandoff {
    pub(crate) const fn marker(self) -> &'static str {
        match self {
            Self::NothingParked => "nothing_parked",
            Self::MarkedClaimable => "marked_claimable",
            Self::AlreadyClaimable => "already_claimable",
            Self::StaleDiscarded { .. } => "stale_discarded",
        }
    }
}

/// AP-SCHED3 / AP-SCHED4 §A1 — hand back a server death that was drained before this wait armed
/// (rank 3, inside the scope that armed the cell).
///
/// The post-lock drain parks an item in `reply_death_unclaimed` when the record it names is live
/// at its generation but the record's terminal cell is not yet armed for that incarnation: the
/// server took the call and exited before its caller blocked for the reply. The arming of that
/// exact incarnation — matched on record slot, record generation and the exact exiting replier
/// incarnation the armed identity names — marks it claimable IN PLACE and sets its claim bit, so
/// the next post-lock drain (this CPU's own trap tail at the latest) takes it and claims
/// `PeerDeath` through the cell. Nothing here can be refused: the item never leaves the slot until
/// a drain accepts it.
pub(crate) fn claim_parked_server_death_on_arm_locked(
    ipc: &mut IpcSubsystem,
    identity: &crate::kernel::terminal_ownership::TerminalIdentity,
) -> ParkedDeathHandoff {
    let Some(slot) = ipc
        .reply_death_unclaimed
        .get_mut(identity.reply_record_index)
    else {
        return ParkedDeathHandoff::NothingParked;
    };
    let Some(parked) = slot.as_mut() else {
        return ParkedDeathHandoff::NothingParked;
    };
    let work = parked.work;
    if work.reply_record_index != identity.reply_record_index {
        return ParkedDeathHandoff::NothingParked;
    }
    if work.reply_record_generation != identity.reply_record_generation {
        // The arming names the slot's CURRENT generation; an item for any other is stale.
        *slot = None;
        return ParkedDeathHandoff::StaleDiscarded {
            generation: work.reply_record_generation,
        };
    }
    if work.exiting_server.tid != identity.replier_tid
        || work.exiting_server.asid != identity.replier_asid
    {
        // Same record incarnation, different replier: not this wait's death. It stays parked;
        // the drain's identity check would refuse it anyway.
        return ParkedDeathHandoff::NothingParked;
    }
    if parked.claimable {
        return ParkedDeathHandoff::AlreadyClaimable;
    }
    parked.claimable = true;
    crate::kernel::boot::server_death_claimable_note(identity.reply_record_index);
    ParkedDeathHandoff::MarkedClaimable
}

/// AP-SCHED4 §A1 — a drain accepting a claimable parked death (rank 3). `None` when the slot holds
/// nothing claimable: another drain took it, or it is still waiting for its caller to arm.
pub(crate) fn take_claimable_server_death_locked(
    ipc: &mut IpcSubsystem,
    index: usize,
) -> Option<crate::kernel::boot::DeferredServerDeathCompletion> {
    let slot = ipc.reply_death_unclaimed.get_mut(index)?;
    if !slot.is_some_and(|p| p.claimable) {
        return None;
    }
    let work = slot.take()?.work;
    // The item's one real consumption: a drain now owns it (its take from the queue was
    // un-counted when it was parked). Scoped by the item's own record identity.
    #[cfg(feature = "ipc-reply-timeout-oracle-core")]
    crate::kernel::boot::server_dies_counters::note_deferred_consumed(
        work.reply_record_index,
        work.reply_record_generation,
    );
    Some(work)
}

/// AP-SCHED4 §A1 — the arming's handoff marker. Silent when nothing was parked, which is every
/// ordinary reply wait.
pub(crate) fn log_parked_death_handoff(
    identity: &crate::kernel::terminal_ownership::TerminalIdentity,
    handoff: ParkedDeathHandoff,
) {
    if handoff == ParkedDeathHandoff::NothingParked {
        return;
    }
    let stale_generation = match handoff {
        ParkedDeathHandoff::StaleDiscarded { generation } => generation,
        _ => 0,
    };
    crate::yarm_log!(
        "IPC_SERVER_DEATH_HANDED_BACK_AT_WAIT record_index={} record_generation={} server_tid={} server_asid={} handoff={} stale_generation={} result=ok",
        identity.reply_record_index,
        identity.reply_record_generation,
        identity.replier_tid.0,
        identity.replier_asid.0,
        handoff.marker(),
        stale_generation
    );
}

/// 199D-TRC — the ONE terminal-arbitration policy for a direct (NR7) reply, rank 3 only.
///
/// ## Why this exists
///
/// Production reply waits now arm their terminal cell (199E-ARM). Before that, nothing in a
/// production boot was ever armed, so the direct reply route could ask a boolean — "is this
/// record's terminal arbitrated at all?" — and treat any `true` as "the legacy path owns this".
/// Once arming became live that boolean answered `true` for every reply, and 41 direct NR7
/// transactions per x86_64 boot silently fell back onto the terminal broad dispatcher.
///
/// Being armed is the NORMAL state of a live reply wait, and the reply is one of the cell's five
/// legitimate claimants — alongside timeout, peer death, caller exit and endpoint destruction.
/// So a direct reply neither declines because the cell is armed nor proceeds without claiming
/// it: it competes, exclusively, through the same `TerminalCell` every other claimant uses.
///
/// ## Exactness
///
/// The cell's published identity is compared field-by-field against the LIVE record — the same
/// construction `arm_reply_terminal_for_committed_block_locked` used to build it — plus the
/// reply-endpoint incarnation this transaction is actually servicing. `blocked_recv_generation`
/// and `deadline_token_generation` are the cell's own and are carried forward into the claim
/// rather than re-derived, so a claim can never be authorized by a reconstructed approximation.
/// An armed cell is never sufficient on its own.
/// 199A2D-RR — rank 3: PREPARE a vacant reply-record slot for reuse, then allocate it.
///
/// The single owner of reply-record allocation, driven by both the broad
/// `KernelState::reserve_direct_reply_record` and the split
/// `SharedKernel::reserve_direct_reply_record_split`. One implementation, two owners: the
/// terminal-cell preparation below cannot be present on one route and missing on the other.
///
/// Since the reply-record slot became physically reclaimable, an allocation is usually a
/// REUSE. The slot's terminal cell still names the previous incarnation, so preparing it is
/// not optional — without it every recycled slot's next occupant is an identity mismatch
/// forever, and the queued (unblocked-caller) reply mode, which requires an unarmed
/// terminal, can never be selected again.
///
/// The preparation happens ATOMICALLY with the allocation: same rank-3 claim, before the new
/// record is installed, so no observer ever sees a live record whose cell still names its
/// predecessor. A cell that refuses to vacate still holds a live claimant or an unsettled
/// arming; that slot is SKIPPED rather than taken, because recycling it would discard a
/// claim or deadline that may still legitimately win.
pub(crate) fn reserve_direct_reply_record_locked(
    ipc: &mut IpcSubsystem,
    caller: ReceiverWaiterIdentity,
    replier: ReceiverWaiterIdentity,
    reply_endpoint: CapObject,
) -> Result<(usize, u64), KernelError> {
    for idx in 0..super::MAX_REPLY_CAPS {
        if ipc.reply_caps[idx].is_some() {
            continue;
        }
        if !ipc
            .reply_terminal_ownership
            .get_mut(idx)
            .is_some_and(|cell| cell.vacate_for_reuse())
        {
            continue;
        }
        let mut generation = ipc.reply_cap_generations[idx].wrapping_add(1);
        if generation == 0 {
            generation = 1;
        }
        ipc.reply_cap_generations[idx] = generation;
        ipc.reply_caps[idx] = Some(ReplyCapRecord {
            reservation: super::ReplyRecordReservation::Reserved,
            caller_tid: caller.tid,
            caller_asid: caller.asid,
            reply_endpoint,
            responder_tid: Some(replier.tid),
            replier_asid: Some(replier.asid),
            caller_cap_id: CapId(0),
            waiter_cap_id: None,
        });
        return Ok((idx, generation));
    }
    Err(KernelError::CapabilityFull)
}

/// IPC-ROLLBACK1 — what [`reclaim_undelivered_direct_reply_record_locked`] found. Only
/// `Reclaimed` freed the slot; every other outcome left it exactly as it was, because some other
/// owner (or nobody's record at all) now stands where the publication's record stood.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UndeliveredRecordReclaim {
    /// The exact undelivered record was retired (`Available → Cancelled → Vacant`).
    Reclaimed,
    /// The slot is empty or holds another incarnation: already released, or reused.
    Gone,
    /// The record is no longer `Available`: an NR 7 reply reserved or consumed it (or a terminal
    /// path retired it into a state it now owns). The reply's owner releases it.
    ClaimedByReply,
    /// The record's terminal cell is armed for it, claimed, or completed: the caller's reply wait
    /// (and the deadline, peer-death or caller-exit claimant it admits) owns it.
    TerminalArmed,
    /// A server death for this exact incarnation is parked on the slot; its drain owns it.
    DeathParked,
    /// The live incarnation names a different caller, replier or server capability. Never ours.
    Foreign,
}

/// IPC-ROLLBACK1 — rank 3: retire the reply record of an NR 6 direct-request publication that
/// committed it (`Reserved → Available`, step 11) and then failed before delivery (reverse link
/// refused at 11b, or the final enqueue refused at 12).
///
/// `cancel_direct_reply_record_split` cannot do this: it retires only a `Reserved` record, and
/// after step (11) `Reserved` means an NR 7 reply OWNS the record — so broadening it would destroy
/// legitimate replies. Retiring by index alone would destroy a reused slot. Instead every
/// condition under which the failed transaction is still the record's sole owner is checked, and
/// the slot is cleared, in ONE rank-3 section, so no other actor can acquire the record between
/// the validation and the reclamation:
///
/// * the slot holds the exact incarnation `(index, generation)` — a recycled slot is `Gone`;
/// * it is still `Available` — an NR 7 reservation or consumption (`Reserved`/`Consumed`) is the
///   reply's, never the rollback's;
/// * it names this transaction's caller, replier and provisional server capability — never a
///   different call sharing the slot index;
/// * its terminal cell is `Open` and names no record — the caller has not armed a reply wait on
///   it, so no reply, timeout, peer-death, caller-exit or endpoint-gone claimant can be holding
///   or racing for it;
/// * no server death for this incarnation is parked on the slot.
///
/// Nothing else is touched: the reverse link and the provisional cap are the caller's to settle
/// (before this, so no authority still resolves to the record when it disappears), and the cell
/// is left `Open`-naming-nothing, which is exactly the state allocation recycles from.
pub(crate) fn reclaim_undelivered_direct_reply_record_locked(
    ipc: &mut IpcSubsystem,
    index: usize,
    generation: u64,
    caller: ReceiverWaiterIdentity,
    replier: ReceiverWaiterIdentity,
    server_cap: CapId,
) -> UndeliveredRecordReclaim {
    use UndeliveredRecordReclaim as R;
    if ipc.reply_cap_generations.get(index).copied() != Some(generation) {
        return R::Gone;
    }
    let Some(Some(record)) = ipc.reply_caps.get(index) else {
        return R::Gone;
    };
    if record.reservation != super::ReplyRecordReservation::Available {
        return R::ClaimedByReply;
    }
    if record.caller_tid != caller.tid
        || record.caller_asid != caller.asid
        || record.responder_tid != Some(replier.tid)
        || record.replier_asid != Some(replier.asid)
        || record.waiter_cap_id != Some(server_cap)
    {
        return R::Foreign;
    }
    if !ipc
        .reply_terminal_ownership
        .get(index)
        .is_some_and(|cell| cell.is_open() && cell.names_no_record())
    {
        return R::TerminalArmed;
    }
    if ipc
        .reply_death_unclaimed
        .get(index)
        .is_some_and(|p| p.is_some_and(|p| p.work.reply_record_generation == generation))
    {
        return R::DeathParked;
    }
    if let Some(Some(record)) = ipc.reply_caps.get_mut(index) {
        record.reservation = super::ReplyRecordReservation::Cancelled;
    }
    ipc.reply_caps[index] = None;
    R::Reclaimed
}

pub(crate) fn classify_direct_reply_terminal_locked(
    ipc: &IpcSubsystem,
    record_index: usize,
    record_generation: u64,
    replier: ReceiverWaiterIdentity,
    reply_endpoint_index: usize,
    reply_endpoint_generation: u64,
) -> crate::kernel::direct_eligibility::DirectReplyTerminal {
    use crate::kernel::direct_eligibility::DirectReplyTerminal as T;
    // The record incarnation must be current: a recycled slot is a different reply entirely.
    if ipc.reply_cap_generations.get(record_index).copied() != Some(record_generation) {
        return T::IdentityMismatch;
    }
    let Some(cell) = ipc.reply_terminal_ownership.get(record_index) else {
        return T::IdentityMismatch;
    };
    // A cell that names NO record is unarmed: never armed for any incarnation (epoch 0), or
    // explicitly vacated by the allocation owner when this slot was recycled. Nothing can be
    // racing this reply in either case, because a timeout, peer-death or caller-exit claimant
    // reaches a record only through a token minted against an armed, open cell NAMING it.
    //
    // This is deliberately not `current_epoch() == 0`: vacating keeps the epoch monotonic on
    // purpose, so that stale tokens fail on the epoch. Nor does it weaken the mismatch arm —
    // a cell naming a DIFFERENT record still falls through to the exact comparison below and
    // is still reported as `IdentityMismatch`.
    if cell.names_no_record() {
        return T::Unarmed;
    }
    let Some(Some(record)) = ipc.reply_caps.get(record_index) else {
        return T::IdentityMismatch;
    };
    let CapObject::Endpoint {
        index: bound_eidx,
        generation: bound_egen,
    } = record.reply_endpoint
    else {
        return T::IdentityMismatch;
    };
    // The transaction must be servicing the very endpoint incarnation the record binds.
    if bound_eidx != reply_endpoint_index || bound_egen != reply_endpoint_generation {
        return T::IdentityMismatch;
    }
    let id = cell.identity();
    // DIRECT3 §1 — the replier fields of an armed identity are a SNAPSHOT of the record as it
    // stood when the caller blocked, not a live view of it. For a QUEUED request the record is
    // still unbound at that moment (the message was buffered before any receiver existed), so
    // the arm records the unbound sentinel `{tid 0, asid 0}`; the responder is bound later, when
    // the receiver materializes the one-shot cap. That `None → Some` step is the record's ONE
    // legitimate identity advance, and comparing a snapshot taken before it against the record
    // after it would reject the very reply the binding exists to enable.
    //
    // It is admitted here and nowhere else, and it weakens no authorization: whether this
    // replier may claim at all is decided independently below, against the record's CURRENT
    // binding. Any other difference — a different bound replier, a different caller, a different
    // endpoint incarnation — is still an exact mismatch.
    let replier_snapshot_ok = match (record.responder_tid, record.replier_asid) {
        (Some(tid), Some(asid)) => {
            (id.replier_tid == tid && id.replier_asid == asid)
                || (id.replier_tid == ThreadId(0) && id.replier_asid == Asid(0))
        }
        _ => id.replier_tid == ThreadId(0) && id.replier_asid == Asid(0),
    };
    let exact = id.reply_record_index == record_index
        && id.reply_record_generation == record_generation
        && id.caller_tid == record.caller_tid
        && id.caller_asid == record.caller_asid
        && replier_snapshot_ok
        && id.reply_endpoint_index == bound_eidx
        && id.reply_endpoint_generation == bound_egen;
    if !exact {
        return T::IdentityMismatch;
    }
    // The record must additionally authorize THIS replier where it binds one. An unbound
    // record is authorized by the one-shot capability the caller already resolved, which is
    // why an absent binding is not a mismatch.
    if let Some(bound) = record.responder_tid
        && bound != replier.tid
    {
        return T::IdentityMismatch;
    }
    if cell.is_open() {
        T::AvailableExact
    } else if cell.committed_winner().is_some() {
        T::Settled
    } else if cell.reserved_claimant().is_some() {
        T::OwnedByCompetitor
    } else {
        // No other phase exists; fail closed rather than assume claimability.
        T::Settled
    }
}

/// The outcome of a direct reply's exclusive terminal claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectReplyTerminalClaim {
    /// No terminal was armed for this record: there is nothing to claim and nothing racing.
    NotArmed,
    /// This reply now holds the exclusive `Reserved(Reply)` claim at the cell's exact epoch.
    Won(crate::kernel::terminal_ownership::TerminalOwner),
    /// The claim was refused. The classification says why, re-read after the attempt so a
    /// competitor that won between the advisory read and the compare-exchange is reported as
    /// what it is rather than as the state we hoped for.
    Lost(crate::kernel::direct_eligibility::DirectReplyTerminal),
}

/// 199D-TRC — classify and CLAIM in ONE rank-3 acquisition.
///
/// The preflight classification is advisory by construction: the cell can change phase between
/// the read and the attempt. That is exactly why the attempt is a compare-exchange on the
/// published `{epoch, phase}` word and not a re-check — a competitor that wins in between makes
/// this CAS fail, and a losing claimant mutates nothing.
pub(crate) fn claim_direct_reply_terminal_locked(
    ipc: &IpcSubsystem,
    record_index: usize,
    record_generation: u64,
    replier: ReceiverWaiterIdentity,
    reply_endpoint_index: usize,
    reply_endpoint_generation: u64,
) -> DirectReplyTerminalClaim {
    use crate::kernel::direct_eligibility::DirectReplyTerminal as T;
    let class = classify_direct_reply_terminal_locked(
        ipc,
        record_index,
        record_generation,
        replier,
        reply_endpoint_index,
        reply_endpoint_generation,
    );
    match class {
        T::Unarmed => DirectReplyTerminalClaim::NotArmed,
        T::AvailableExact => {
            let Some(cell) = ipc.reply_terminal_ownership.get(record_index) else {
                return DirectReplyTerminalClaim::Lost(T::IdentityMismatch);
            };
            // The identity was just verified against the live record above, in this same
            // acquisition. Claim with that verified identity — `try_claim` re-compares it and
            // then CASes `Open → Reserved(Reply)` at the epoch it read, so neither a changed
            // identity nor a changed epoch can be claimed through.
            let expect = *cell.identity();
            match cell.try_claim_reply_terminal(&expect) {
                Some(owner) => DirectReplyTerminalClaim::Won(owner),
                None => DirectReplyTerminalClaim::Lost(classify_direct_reply_terminal_locked(
                    ipc,
                    record_index,
                    record_generation,
                    replier,
                    reply_endpoint_index,
                    reply_endpoint_generation,
                )),
            }
        }
        other => DirectReplyTerminalClaim::Lost(other),
    }
}

/// Commit a reply-record terminal claim after delivery succeeded. Only the exact owner
/// wins. THE commit policy: the broad `KernelState::commit_reply_terminal_slot` delegates here
/// too, so the split and broad reply paths cannot drift into contradictory arbitration rules.
pub(crate) fn commit_reply_terminal_locked(
    ipc: &IpcSubsystem,
    record_index: usize,
    owner: &crate::kernel::terminal_ownership::TerminalOwner,
) -> bool {
    ipc.reply_terminal_ownership
        .get(record_index)
        .is_some_and(|cell| cell.commit_terminal(owner))
}

/// DIRECT3-QUEUECAP §2 — THE endpoint-queue mutation for a reply whose caller is NOT blocked.
///
/// This is legacy `ipc_reply`'s Phase 3, extracted verbatim so the broad and split routes share
/// one owner rather than growing a second reply implementation. Rank 3 only.
///
/// Three things happen together, under one acquisition, because they are one decision:
/// the endpoint incarnation must still be live, the message must be admitted by the queue's own
/// capacity rule, and any receiver that has appeared in the meantime is taken so the caller
/// resuming becomes this transaction's responsibility. A queue refusal mutates nothing.
///
/// The returned identity is the waiter to wake, if any — the wake itself is the caller's, and
/// happens outside every lock.
pub(crate) fn enqueue_reply_into_endpoint_locked(
    ipc: &mut IpcSubsystem,
    endpoint_idx: usize,
    msg: Message,
) -> Result<Option<ReceiverWaiterIdentity>, KernelError> {
    let ep_storage = ipc.endpoints[endpoint_idx]
        .as_mut()
        .ok_or(KernelError::WrongObject)?;
    kernel_mut(ep_storage)
        .send(msg)
        .map_err(|_| KernelError::EndpointQueueFull)?;
    Ok(ipc.take_endpoint_waiter(endpoint_idx))
}

/// DIRECT3-QUEUECAP §2 — the atomic QUEUED-REPLY commit, rank 3 only.
///
/// The split route reaches the queued mode having consumed nothing, so it can be strictly safer
/// than the legacy ordering: legacy consumes the reply record and revokes both authority slots
/// BEFORE its Phase 3, which means an `EndpointQueueFull` there leaves the reply unsendable.
/// Here every refusal happens before any mutation, and the consume is bound to the enqueue in
/// one acquisition — so a full queue leaves the reply exactly re-sendable.
///
/// `Unarmed` alone never authorizes this mode. The full precondition is checked here, against
/// live state, in the same acquisition that mutates:
///
///   * the reply record still names this exact `{index, generation}` and is `Available`;
///   * it is bound to THIS replier incarnation;
///   * the reply endpoint it names is the one being serviced, at the same generation;
///   * the endpoint incarnation is live and admits the message.
///
/// The absence of a claimable blocked-caller acknowledgement is the caller's to check before
/// entering this owner — it lives in a different store. A caller that blocks between
/// classification and commit is named here as the waiter to wake.
///
/// VM-COPYOUT3A: named, not taken. This hold cannot see whether a delivery has claimed that receive
/// (rank 2), and a waiter taken here was woken later by identity alone.
pub(crate) fn commit_queued_reply_locked(
    ipc: &mut IpcSubsystem,
    record_index: usize,
    record_generation: u64,
    replier: ReceiverWaiterIdentity,
    reply_endpoint_index: usize,
    reply_endpoint_generation: u64,
    msg: Message,
) -> Result<Option<ReceiverWaiterIdentity>, KernelError> {
    if ipc.reply_cap_generations.get(record_index).copied() != Some(record_generation) {
        return Err(KernelError::WrongObject);
    }
    let Some(Some(record)) = ipc.reply_caps.get(record_index) else {
        return Err(KernelError::WrongObject);
    };
    if record.reservation != super::ReplyRecordReservation::Available {
        return Err(KernelError::WrongObject);
    }
    if record.responder_tid != Some(replier.tid) || record.replier_asid != Some(replier.asid) {
        return Err(KernelError::WrongObject);
    }
    let CapObject::Endpoint {
        index: bound_eidx,
        generation: bound_egen,
    } = record.reply_endpoint
    else {
        return Err(KernelError::WrongObject);
    };
    if bound_eidx != reply_endpoint_index || bound_egen != reply_endpoint_generation {
        return Err(KernelError::WrongObject);
    }
    if ipc.endpoint_generations.get(reply_endpoint_index).copied()
        != Some(reply_endpoint_generation)
    {
        return Err(KernelError::WrongObject);
    }
    // VM-COPYOUT3A: the caller may be asleep with a deadline, or with a server that can die, and its
    // wake comes after this hold, much later if it has no place to run. The reply wins that wait
    // here, with its place on the queue. Otherwise the caller could still be told `TimedOut` for a
    // call whose one reply was accepted, and find that reply in a later call.
    let terminal = match claim_direct_reply_terminal_locked(
        ipc,
        record_index,
        record_generation,
        replier,
        reply_endpoint_index,
        reply_endpoint_generation,
    ) {
        DirectReplyTerminalClaim::NotArmed => None,
        DirectReplyTerminalClaim::Won(owner) => Some(owner),
        DirectReplyTerminalClaim::Lost(_) => return Err(KernelError::WrongObject),
    };
    // Admission decided first: a refused enqueue must leave the record `Available`.
    let queued = match ipc.endpoints.get_mut(reply_endpoint_index) {
        Some(Some(ep)) => kernel_mut(ep)
            .send(msg)
            .map_err(|_| KernelError::EndpointQueueFull),
        _ => Err(KernelError::WrongObject),
    };
    if let (Some(owner), Some(cell)) = (&terminal, ipc.reply_terminal_ownership.get(record_index)) {
        let _ = match queued {
            Ok(_) => cell.commit_terminal(owner),
            Err(_) => cell.release_terminal_if_retryable(owner),
        };
    }
    queued?;
    let woken = ipc
        .endpoint_waiter_record(reply_endpoint_index)
        .map(|r| r.receiver);
    // The one-shot is spent only now, bound to the enqueue that succeeded. The record is left
    // `Consumed` — PRESENT, not freed — which is the same post-state the blocked transaction
    // leaves, so both reply modes end in one shape and share one release owner.
    //
    // The slot must still be freed: `MAX_REPLY_CAPS == MAX_TASKS` and the allocator reuses only
    // absent slots, so a record left `Consumed` forever occupies its slot forever. But freeing
    // it HERE is too early. The reverse link on the server TCB is closed by resolving the bound
    // responder FROM this record; clearing the slot first makes that resolution find nothing,
    // the link is never detached, and the server keeps a live link it does not owe. The very
    // next `ipc_call` to that server then fails `install_server_reply_link` with a different
    // live link, rolls the record allocation back, and surfaces as
    // `IPC_CALL_FAIL stage=reply_cap_alloc err=CapabilityFull` — losing a request and its reply.
    //
    // So the caller closes the link while the record still resolves its replier, and only then
    // releases the `Consumed` record through `release_consumed_reply_record_split`.
    if let Some(Some(record)) = ipc.reply_caps.get_mut(record_index) {
        record.reservation = super::ReplyRecordReservation::Consumed;
    }
    Ok(woken)
}

/// DIRECT3-CAP §2 — the exact identities of the ONE-SHOT reply authority for one record
/// incarnation, snapshotted BEFORE any mutation.
///
/// The reply authority is exactly two CNode slots: the one-shot the replier holds and the alias
/// `create_reply_cap_for_caller` minted into the caller's CNode. There is no third, and there
/// are no delegation links to walk — a Reply cap is never delegated, which is why the legacy
/// path uses the narrow `fast_revoke_reply_slot` rather than a delegation-tree revoke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReplyAuthoritySlots {
    /// The reply object both slots must still name for a revoke to be authorized.
    pub(crate) reply_object: CapObject,
    /// The replier's one-shot slot: the kernel-recorded `waiter_cap_id` when the record has one.
    pub(crate) replier_cap: Option<CapId>,
    /// The caller's alias slot. `CapId(0)` is the "never set" sentinel and is not reclaimed.
    pub(crate) caller_cap: CapId,
    pub(crate) caller_tid: ThreadId,
}

/// The outcome of reclaiming one record incarnation's reply authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct ReplyAuthorityReclaim {
    pub(crate) replier_revoked: bool,
    pub(crate) caller_revoked: bool,
    pub(crate) replier_attempted: bool,
    pub(crate) caller_attempted: bool,
}

/// DIRECT3-CAP §2 — THE one-shot reply-authority reclamation policy.
///
/// ## Why this exists
///
/// The legacy `ipc_reply` reclaims both authority slots; the direct reply transaction did not.
/// It relied on the record's `Consumed` barrier, which does revoke the AUTHORITY — a stale cap
/// resolving to the same `{index, generation}` fails through the consumed record — but leaves
/// the physical CNode slots occupied. That is a slot leak, and it pre-existed for every reply
/// already taking the direct route: a boot showed 12 fast-revokes against 42 direct replies.
/// `Consumed` is NOT physical reclamation and is not treated as such here.
///
/// ## One policy, two seams
///
/// The DECISION — which two slots, in which CNodes, against which expected object, and which
/// sentinels mean "nothing to reclaim" — lives here once. Only the revoke SEAM differs: the
/// broad path reaches `fast_revoke_reply_slot` through
/// `KernelState::fast_revoke_reply_cap_in_cnode` (rank 4 directly), the direct path through
/// `SharedKernel::sr_revoke_split` (rank 4 acquired and released on its own, never while an
/// IPC rank-3 lock is held). Both end in the SAME `fast_revoke_reply_slot`, so there is no
/// second capability-revocation implementation.
///
/// ## Exactness
///
/// `fast_revoke_reply_slot` refuses unless the slot's generation equals the CapId's generation
/// AND the slot's entry names `expected_object`. A recycled slot therefore revokes nothing —
/// an unrelated capability that happens to occupy the same index can never be destroyed — and a
/// repeated reclamation is harmless, because the first bumped the slot generation past the
/// CapId's.
pub(crate) fn reclaim_reply_authority_with(
    slots: ReplyAuthoritySlots,
    replier_cnode: Option<crate::kernel::capabilities::CNodeId>,
    caller_cnode: Option<crate::kernel::capabilities::CNodeId>,
    mut revoke: impl FnMut(crate::kernel::capabilities::CNodeId, CapId, CapObject) -> bool,
) -> ReplyAuthorityReclaim {
    let mut out = ReplyAuthorityReclaim::default();
    if let (Some(cap), Some(cnode)) = (slots.replier_cap, replier_cnode) {
        out.replier_attempted = true;
        out.replier_revoked = revoke(cnode, cap, slots.reply_object);
    }
    // `CapId(0)` is the "not yet set" sentinel `create_reply_cap_for_caller` starts from; it
    // names no slot, so reclaiming it would be a revoke against an arbitrary index.
    if slots.caller_cap.0 != 0
        && let Some(cnode) = caller_cnode
    {
        out.caller_attempted = true;
        out.caller_revoked = revoke(cnode, slots.caller_cap, slots.reply_object);
    }
    out
}

/// DIRECT3 §1 — THE reply-record waiter-cap/responder priming policy, rank 3 only.
///
/// There used to be two copies of this: `KernelState::try_set_reply_cap_waiter_cap` for the
/// broad path and `SharedKernel::try_record_reply_waiter_cap_split` for the rank-3 seam, each
/// re-implementing the same range, generation and slot checks. Both now delegate here, so the
/// responder binding below cannot exist on one path and not the other — which is exactly how
/// the live gap arose: production takes the split seam, and a repair applied only to the broad
/// copies changed nothing.
///
/// ## The responder binding
///
/// A reply record minted for a QUEUED request carries no responder: the message is buffered
/// before any receiver exists, so `create_reply_cap_for_caller` is called with `None`. The
/// direct request transaction binds its receiver because it delivers straight into one; the
/// queued path had no equivalent, so such a record reached the replier still unbound and
/// `reserve_existing_reply_record_split` refused it — `responder_tid=None` fails
/// `== Some(replier.tid)`. The direct reply then released its terminal claim and the legacy
/// broad path completed the reply.
///
/// The receiver materializing the one-shot capability IS the responder: this is the moment the
/// authority becomes exercisable, and by whom. Nothing is invented — it is the same fact
/// `create_reply_cap_for_caller_in_cnode` records when the responder is known up front.
///
/// BIND-ONCE. An already-bound record is never re-bound: a second binding would be a different
/// task acquiring an authority the first already holds, which is a defect to report rather than
/// a state to overwrite.
pub(crate) fn record_reply_waiter_cap_locked(
    ipc: &mut IpcSubsystem,
    reply_index: usize,
    reply_generation: u64,
    cap: CapId,
    responder: Option<ReceiverWaiterIdentity>,
) -> ReplyRecordSetOutcome {
    let (outcome, binding) =
        record_reply_waiter_cap_quiet_locked(ipc, reply_index, reply_generation, cap, responder);
    if outcome == ReplyRecordSetOutcome::Set {
        log_reply_waiter_cap_set(reply_index, reply_generation, cap, responder, binding);
    }
    outcome
}

/// What recording a call's capability did to the record's responder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResponderBinding {
    /// It is the offered one already, or none was offered.
    Unchanged,
    Bound,
    /// Another one is bound, and stays.
    Conflict(Option<ThreadId>, Option<Asid>),
}

/// [`record_reply_waiter_cap_locked`] without its log lines, for a caller that holds more than
/// rank 3. It logs with [`log_reply_waiter_cap_set`] once its locks are released.
pub(crate) fn record_reply_waiter_cap_quiet_locked(
    ipc: &mut IpcSubsystem,
    reply_index: usize,
    reply_generation: u64,
    cap: CapId,
    responder: Option<ReceiverWaiterIdentity>,
) -> (ReplyRecordSetOutcome, ResponderBinding) {
    let mut binding = ResponderBinding::Unchanged;
    if reply_index >= super::MAX_REPLY_CAPS {
        return (ReplyRecordSetOutcome::IndexOutOfRange, binding);
    }
    if ipc.reply_cap_generations[reply_index] != reply_generation {
        return (ReplyRecordSetOutcome::GenerationMismatch, binding);
    }
    let Some(record) = &mut ipc.reply_caps[reply_index] else {
        return (ReplyRecordSetOutcome::SlotEmpty, binding);
    };
    record.waiter_cap_id = Some(cap);
    if let Some(responder) = responder {
        match (record.responder_tid, record.replier_asid) {
            (None, None) => {
                record.responder_tid = Some(responder.tid);
                record.replier_asid = Some(responder.asid);
                binding = ResponderBinding::Bound;
            }
            (Some(tid), _) if tid == responder.tid => {}
            (tid, asid) => binding = ResponderBinding::Conflict(tid, asid),
        }
    }
    (ReplyRecordSetOutcome::Set, binding)
}

pub(crate) fn log_reply_waiter_cap_set(
    reply_index: usize,
    reply_generation: u64,
    cap: CapId,
    responder: Option<ReceiverWaiterIdentity>,
    binding: ResponderBinding,
) {
    if let Some(responder) = responder {
        match binding {
            ResponderBinding::Unchanged => {}
            ResponderBinding::Bound => crate::yarm_log!(
                "IPC_RECV_REPLY_CAP_RESPONDER_BOUND reply_index={} reply_gen={} responder_tid={} responder_asid={} result=ok",
                reply_index,
                reply_generation,
                responder.tid.0,
                responder.asid.0
            ),
            ResponderBinding::Conflict(tid, asid) => crate::yarm_log!(
                "IPC_RECV_REPLY_CAP_RESPONDER_CONFLICT reply_index={} reply_gen={} bound_tid={:?} bound_asid={:?} offered_tid={} result=fail",
                reply_index,
                reply_generation,
                tid.map(|t| t.0),
                asid.map(|a| a.0),
                responder.tid.0
            ),
        }
    }
    crate::yarm_log!(
        "IPC_RECV_REPLY_CAP_WAITER_CAP_SET reply_index={} reply_gen={} cap={}",
        reply_index,
        reply_generation,
        cap.0
    );
}

/// Release a reply-record terminal claim back to `Open` after a PRE-DELIVERY failure.
///
/// THE release policy; the broad `KernelState::release_reply_terminal_slot_if_retryable`
/// delegates here too.
///
/// Exact by the owner token, so a stale release mutates nothing: `release_terminal_if_retryable`
/// compares the full `{epoch, claimant, Reserved}` word, and a cell some competitor has since
/// won is left exactly as it is.
pub(crate) fn release_reply_terminal_locked(
    ipc: &IpcSubsystem,
    record_index: usize,
    owner: &crate::kernel::terminal_ownership::TerminalOwner,
) -> bool {
    ipc.reply_terminal_ownership
        .get(record_index)
        .is_some_and(|cell| cell.release_terminal_if_retryable(owner))
}

pub(crate) fn publish_recv_waiter_locked(
    ipc: &mut IpcSubsystem,
    endpoint_idx: usize,
    record: EndpointWaiterRecord,
    recv_cap: CapId,
) -> crate::kernel::recv_waiter_split::PublishWaiterOutcome {
    use crate::kernel::recv_waiter_split::PublishWaiterOutcome;
    let receiver = record.receiver;
    let receiver_tid = receiver.tid;

    if endpoint_idx >= ipc.endpoints.len() {
        return PublishWaiterOutcome::InvalidEndpoint;
    }
    let endpoint = match ipc.endpoints[endpoint_idx].as_ref() {
        Some(e) => e,
        None => return PublishWaiterOutcome::InvalidEndpoint,
    };
    if endpoint.queued() > 0 {
        return PublishWaiterOutcome::QueueNonEmpty;
    }
    // Stage 199D-WA3C1: store the COMPLETE generation-bearing RECORD.
    //
    // IPC-DISPLACE1: one live receiver per endpoint. A second receiver is refused with
    // `ReceiverAlreadyWaiting` and NOTHING mutated, and the caller unwinds its own block; the
    // live receiver keeps its record, so delivery and teardown still reach it. Only the same
    // receiver blocking again (a strictly newer wait generation) supersedes its own record,
    // through the CLAIM(Teardown) → CANCEL → RETIRE transition WA3C2 introduced. A publication
    // over an in-flight direct transaction's claim is still `WaiterOwnershipBusy`.
    let (displaced, ownership) = ipc.publish_endpoint_waiter(endpoint_idx, record);
    if let crate::kernel::boot::waiter_ownership::WaiterOwnershipTransition::LiveReceiverArmed {
        holding,
    } = ownership
    {
        crate::yarm_log!(
            "D2_RECV_WAITER_REFUSED endpoint={} tid={} asid={} wait_gen={} live_tid={} live_asid={} reason=receiver_already_waiting",
            endpoint_idx,
            receiver_tid.0,
            receiver.asid.0,
            record.wait_generation,
            holding.tid.0,
            holding.asid.0
        );
        return PublishWaiterOutcome::ReceiverAlreadyWaiting;
    }
    if !ownership.permits_publication() {
        crate::yarm_log!(
            "D2_RECV_WAITER_OWNERSHIP_BUSY endpoint={} tid={} wait_gen={} reason={}",
            endpoint_idx,
            receiver_tid.0,
            record.wait_generation,
            ownership.as_str()
        );
        return PublishWaiterOutcome::WaiterOwnershipBusy;
    }
    if let Some(displaced) = displaced {
        // IPC-DISPLACE1: only ever the SAME receiver superseding its own older record.
        crate::yarm_log!(
            "D2_RECV_WAITER_DISPLACED endpoint={} old_tid={} old_asid={} old_wait_gen={} new_tid={} new_asid={} new_wait_gen={}",
            endpoint_idx,
            displaced.tid().0,
            displaced.receiver.asid.0,
            displaced.wait_generation,
            receiver_tid.0,
            receiver.asid.0,
            record.wait_generation
        );
    }
    crate::yarm_log!(
        "D2_RECV_WAITER_PUBLISH endpoint={} tid={} asid={} recv_cap={}",
        endpoint_idx,
        receiver_tid.0,
        receiver.asid.0,
        recv_cap.0
    );
    // VR1-F2 witness (`nr6-settle-witness`, default-off): the endpoint's receiver, for the
    // receiver-blocking hold (atomics only; nothing is decided here).
    #[cfg(feature = "nr6-settle-witness")]
    crate::kernel::nr6_settle_witness::note_receiver(endpoint_idx, receiver_tid.0, receiver.asid.0);
    // Stage 193B: if this is the send-plain oracle loopback E1, push a
    // deterministic "receiver blocked" signal into the coordination
    // endpoint E2 WITHIN this same `ipc_state_lock` section (atomic with
    // the waiter publish) so init plain-sends only after the receiver is
    // provably a waiter — no enqueue race. Strict no-op off the sub-knob.
    if let Some(e2_idx) = super::proof_send_plain_oracle_coordination_target(endpoint_idx) {
        super::proof_send_plain_oracle_push_coordination_locked(ipc, e2_idx, receiver_tid.0);
    }
    PublishWaiterOutcome::Published
}

impl KernelState {
    fn wake_tid_to_runnable(&mut self, tid: ThreadId) -> Result<(), KernelError> {
        let old_status = self.task_status(tid.0).ok_or(KernelError::TaskMissing)?;
        crate::yarm_log!("SCHED_WAKE_BEGIN tid={} old_status={:?}", tid.0, old_status);
        if !matches!(
            old_status,
            TaskStatus::Blocked(_) | TaskStatus::Runnable | TaskStatus::Running
        ) {
            crate::yarm_log!(
                "SCHED_WAKE_FAIL tid={} reason=unexpected_status:{:?}",
                tid.0,
                old_status
            );
            return Err(KernelError::WouldBlock);
        }
        if !matches!(old_status, TaskStatus::Runnable) {
            self.with_tcbs_mut(|tcbs| {
                let tcb = tcbs
                    .iter_mut()
                    .flatten()
                    .find(|tcb| tcb.tid.0 == tid.0)
                    .ok_or(KernelError::TaskMissing)?;
                tcb.status = TaskStatus::Runnable;
                Ok::<_, KernelError>(())
            })?;
        }
        crate::yarm_log!("SCHED_WAKE_SET_RUNNABLE tid={} new_status=Runnable", tid.0);
        self.clear_ipc_timeout_for_tid(tid.0)?;
        if self.current_tid() == Some(tid.0) && matches!(old_status, TaskStatus::Running) {
            crate::yarm_log!("SCHED_WAKE_ALREADY_RUNNABLE tid={}", tid.0);
        } else {
            let (cpu, reason) = self.enqueue_woken_task(tid.0)?;
            let queue_len = self.with_scheduler_state(|sched| sched.runnable_count_on(cpu));
            crate::yarm_log!(
                "SCHED_WAKE_ENQUEUE tid={} cpu={} queue_len={} reason={}",
                tid.0,
                cpu.0,
                queue_len,
                reason
            );
        }
        Ok(())
    }

    /// Store the waiter-local Reply cap CapId in the matching global ReplyCapRecord.
    ///
    /// Called by the materialization path after it mints a Reply cap directly into
    /// the waiter's cnode (without delegation tracking).  `ipc_reply` later reads
    /// this value to fast-revoke the exact cnode slot using a kernel-controlled
    /// CapId rather than the user-supplied argument.
    pub(crate) fn set_reply_cap_waiter_cap(
        &mut self,
        reply_index: usize,
        reply_generation: u64,
        cap: CapId,
        responder: Option<ReceiverWaiterIdentity>,
    ) {
        // Stage 105 / D5: thin wrapper over try_set_reply_cap_waiter_cap that
        // discards the stale signal. The canonical reply arm of
        // materialize_received_message_cap holds the global lock for the
        // duration of the reply materialization, so a stale outcome here is
        // unreachable on that path. The D5 split path uses the fallible form
        // directly to drive its mint rollback.
        let _ = self.try_set_reply_cap_waiter_cap(reply_index, reply_generation, cap, responder);
    }

    /// Stage 105 / D5: fallible variant of [`set_reply_cap_waiter_cap`].
    ///
    /// Returns [`ReplyRecordSetOutcome::Set`] when the record was updated, or
    /// a typed stale-outcome variant when the index, generation, or slot no
    /// longer matches what the caller minted against. Callers driving the D5
    /// reply-cap split (`cap_transfer_split::phase_b_prime_record_reply_cap`)
    /// translate any non-`Set` outcome into a mint rollback so a stale record
    /// can never leave a freshly-minted reply cap orphaned in the receiver
    /// cnode.
    ///
    /// Locks: rank 3 (IPC) only — identical to the wrapper above. The marker
    /// `IPC_RECV_REPLY_CAP_WAITER_CAP_SET` is emitted on success; the new
    /// `D5_REPLY_RECORD_SET_STALE` marker is emitted on each stale path with
    /// a `reason=` tag so smoke logs distinguish the three stale modes.
    pub(crate) fn try_set_reply_cap_waiter_cap(
        &mut self,
        reply_index: usize,
        reply_generation: u64,
        cap: CapId,
        responder: Option<ReceiverWaiterIdentity>,
    ) -> ReplyRecordSetOutcome {
        let outcome = self.with_ipc_state_mut(|ipc| {
            record_reply_waiter_cap_locked(ipc, reply_index, reply_generation, cap, responder)
        });
        if !matches!(outcome, ReplyRecordSetOutcome::Set) {
            let reason = match outcome {
                ReplyRecordSetOutcome::IndexOutOfRange => "index_out_of_range",
                ReplyRecordSetOutcome::GenerationMismatch => "generation_mismatch",
                ReplyRecordSetOutcome::SlotEmpty => "slot_empty",
                ReplyRecordSetOutcome::Set => unreachable!(),
            };
            crate::yarm_log!(
                "D5_REPLY_RECORD_SET_STALE reply_index={} reply_gen={} cap={} reason={}",
                reply_index,
                reply_generation,
                cap.0,
                reason
            );
        }
        outcome
    }

    /// Stage 20: clear a previously-set waiter Reply CapId in the global record.
    ///
    /// Called by `rollback_materialized_recv_cap` when a recv-delivery copy fails
    /// after the Reply cap was materialized: the receiver-cnode slot is being
    /// fast-revoked, so the global record must no longer reference it.  Leaves the
    /// `ReplyCapRecord` itself intact (the reply is still live and re-deliverable);
    /// only the stale waiter_cap_id is dropped.  Generation-guarded so a stale call
    /// cannot disturb a record that was already reused.
    pub(crate) fn clear_reply_cap_waiter_cap(&mut self, reply_index: usize, reply_generation: u64) {
        self.with_ipc_state_mut(|ipc| {
            if reply_index >= super::MAX_REPLY_CAPS {
                return;
            }
            if ipc.reply_cap_generations[reply_index] != reply_generation {
                return;
            }
            if let Some(record) = &mut ipc.reply_caps[reply_index] {
                record.waiter_cap_id = None;
            }
        });
    }

    /// Stage 199A2B1 — AUTHORITATIVE caller-side reply-record cleanup keyed on the
    /// complete exiting identity supplied by the caller. The exit site captures the
    /// exiting task's `{tid, asid}` while its TCB is still live (the authoritative
    /// moment), and this entry point matches records on that EXACT identity — it does
    /// NOT re-resolve an ASID from the numeric TID. A replacement task that reuses the
    /// numeric TID always carries a different ASID, so its records are untouched.
    /// `caller_asid == Asid(0)` is the no-address-space sentinel captured at creation
    /// and compared verbatim (both sides use `Asid(0)` for an ASID-less task).
    pub(crate) fn revoke_reply_caps_for_caller_identity(
        &mut self,
        caller: ReceiverWaiterIdentity,
    ) -> usize {
        // Stage 200D-1: caller exit is a terminal outcome for every record the caller
        // owns, so each retired record's reverse link closes on the same edge. The bound
        // replier identities are SNAPSHOT under the ipc claim (bounded, allocation-free)
        // and the TCB writes happen after it is released — the two ranks never nest.
        let mut closing: [Option<(u64, Asid, usize, u64)>; super::MAX_REPLY_CAPS] =
            [None; super::MAX_REPLY_CAPS];
        let revoked = self.with_ipc_state_mut(|ipc| {
            let mut revoked = 0usize;
            for (idx, slot) in ipc.reply_caps.iter_mut().enumerate() {
                if slot.is_some_and(|record| {
                    record.caller_tid == caller.tid && record.caller_asid == caller.asid
                }) {
                    if let Some((stid, sasid)) = slot
                        .as_ref()
                        .and_then(|r| r.responder_tid.zip(r.replier_asid))
                    {
                        closing[idx] = Some((stid.0, sasid, idx, ipc.reply_cap_generations[idx]));
                    }
                    *slot = None;
                    revoked += 1;
                }
            }
            revoked
        });
        for entry in closing.iter().flatten() {
            let (stid, sasid, idx, gen_) = *entry;
            let _ = self.detach_server_reply_link_exact(stid, sasid, idx, gen_);
        }
        revoked
    }

    /// Numeric-TID convenience wrapper (tests / non-authoritative callers). Resolves
    /// the ASID once and delegates to the authoritative identity entry point. NOT used
    /// as the production cleanup authority — the exit sites call
    /// `revoke_reply_caps_for_caller_identity` with the identity they captured while
    /// the exiting task was live.
    pub(crate) fn revoke_reply_caps_for_caller(&mut self, caller_tid: u64) -> usize {
        let asid = self.task_asid(caller_tid).unwrap_or(Asid(0));
        self.revoke_reply_caps_for_caller_identity(ReceiverWaiterIdentity::new(
            ThreadId(caller_tid),
            asid,
        ))
    }

    /// Clear every global `ReplyCapRecord` whose `responder_tid` (the replier) is
    /// `tid`.  Mirror of `revoke_reply_caps_for_caller` but keyed on the *replier*
    /// side so that a record involving a torn-down replier is freed proactively at
    /// the replier's own exit/death — not only when the (possibly long-lived)
    /// caller eventually exits.
    ///
    /// Lock-rank: runs under `ipc_state_lock` (rank 3), identical to
    /// `revoke_reply_caps_for_caller`.  Clears matching slots in place; no wake,
    /// no scheduler mutation, no further lock acquisition.
    ///
    /// Generation: like the caller-side revoke, the slot is set to `None` (not
    /// generation-bumped).  An empty slot already invalidates any outstanding
    /// Reply cap — `resolve_reply_index` returns `StaleCapability` when the slot
    /// is `None`, before the generation is consulted; the generation is bumped on
    /// the next slot reuse by `create_reply_cap_for_caller`.
    ///
    /// Idempotent: a slot already cleared by a prior caller- or replier-side
    /// revoke is `None` and is skipped, so repeated/interleaved teardown is a
    /// no-op past the first clear.
    /// Stage 199A2B1 — AUTHORITATIVE replier-side reply-record cleanup keyed on the
    /// complete exiting identity supplied by the caller (captured while the replier's
    /// TCB was live). Matches records on the EXACT `{responder_tid, replier_asid}`
    /// identity — no ASID is re-resolved from the numeric TID here. A record is
    /// SKIPPED only when it stored a concrete `replier_asid` that DIFFERS from the
    /// supplied identity (a prior incarnation at the same numeric TID); a record with
    /// no stored replier ASID (`None`, an ASID-less responder at creation) carries no
    /// incarnation evidence and is matched on the numeric TID (the safe, never-leak
    /// direction).
    pub(crate) fn revoke_reply_caps_for_replier_identity(
        &mut self,
        replier: ReceiverWaiterIdentity,
    ) -> usize {
        self.revoke_reply_caps_for_replier_identity_except(replier, None)
    }

    /// Stage 200D — the replier-side revoke sweep, with an EXCLUSION for the record whose
    /// server-death terminal has just been completed.
    ///
    /// Teardown completes the linked record through the terminal authority (which
    /// invalidates it as part of the commit). Clearing the slot here as well would either
    /// destroy the authority before the claim, or drop a record whose outcome another
    /// claimant legitimately won. The exclusion is generation-bearing: a slot that was
    /// reclaimed and reused since the link was taken does NOT match, so a reused slot is
    /// still swept normally.
    pub(crate) fn revoke_reply_caps_for_replier_identity_except(
        &mut self,
        replier: ReceiverWaiterIdentity,
        except: Option<crate::kernel::task::ServerReplyLink>,
    ) -> usize {
        // Stage 200D-1: same lifecycle edge as the caller sweep — each record this
        // removes is terminal, so its reverse link closes with it. Snapshot under the ipc
        // claim, detach after it is released.
        let mut closing: [Option<(u64, Asid, usize, u64)>; super::MAX_REPLY_CAPS] =
            [None; super::MAX_REPLY_CAPS];
        let revoked = self.with_ipc_state_mut(|ipc| {
            let mut revoked = 0usize;
            for (idx, slot) in ipc.reply_caps.iter_mut().enumerate() {
                if except
                    .is_some_and(|link| link.matches_record(idx, ipc.reply_cap_generations[idx]))
                {
                    continue;
                }
                if slot.is_some_and(|record| {
                    record.responder_tid == Some(replier.tid)
                        && record
                            .replier_asid
                            .is_none_or(|stored| stored == replier.asid)
                }) {
                    if let Some((stid, sasid)) = slot
                        .as_ref()
                        .and_then(|r| r.responder_tid.zip(r.replier_asid))
                    {
                        closing[idx] = Some((stid.0, sasid, idx, ipc.reply_cap_generations[idx]));
                    }
                    *slot = None;
                    revoked += 1;
                }
            }
            revoked
        });
        for entry in closing.iter().flatten() {
            let (stid, sasid, idx, gen_) = *entry;
            let _ = self.detach_server_reply_link_exact(stid, sasid, idx, gen_);
        }
        revoked
    }

    /// Stage 200D — complete the blocked caller of `link` with the canonical server-death
    /// result, through the single terminal authority.
    ///
    /// Builds the generation-bearing terminal identity from the LIVE record (so a slot
    /// that was reclaimed since registration yields no identity and nothing happens), then
    /// runs the shared `complete_server_death_over` transaction. Returns the outcome.
    ///
    /// **HOSTED-ONLY as of Stage 200D-2A.** This takes `&mut KernelState`, i.e. it runs
    /// under the broad lock — exactly what that stage removed from the production path.
    /// `exit_task` now only reserves a slot, detaches the exact link and publishes a
    /// deferred item; `SharedKernel::drain_server_death_post_work` does all authority work
    /// after the broad lock is released. This entry is retained, `cfg`-gated out of
    /// freestanding builds, as the SINGLE-STEP entry the Stage 200D-1 lifecycle proofs
    /// drive. Because it cannot be linked into a production kernel, no production path can
    /// claim PeerDeath under the broad lock.
    #[cfg(any(test, feature = "hosted-dev"))]
    pub(crate) fn complete_server_death_for_link(
        &mut self,
        link: crate::kernel::task::ServerReplyLink,
    ) -> crate::runtime::ReplyTimeoutOutcome {
        use crate::runtime::ReplyTimeoutOutcome;
        let idx = link.reply_record_index;
        let gen_ = link.reply_record_generation;
        // The slot must still be THIS record incarnation; a reused slot is a stale link.
        if self.with_ipc_state(|ipc| ipc.reply_cap_generations.get(idx).copied()) != Some(gen_) {
            return ReplyTimeoutOutcome::StaleToken;
        }
        let Some((caller_tid, caller_asid)) = self.with_ipc_state(|ipc| {
            ipc.reply_caps
                .get(idx)
                .and_then(|s| s.as_ref())
                .map(|r| (r.caller_tid.0, r.caller_asid))
        }) else {
            return ReplyTimeoutOutcome::StaleToken;
        };
        // Claim against the identity the cell was ARMED with (see
        // `reply_terminal_armed_identity`). Falling back to a reconstruction only covers
        // the un-armed case, where no other claimant can exist either.
        let identity = match self.reply_terminal_armed_identity(idx) {
            Some(id) if id.reply_record_index == idx && id.reply_record_generation == gen_ => id,
            _ => {
                let brg = self
                    .blocked_recv_generation_for(caller_tid, caller_asid)
                    .unwrap_or(0);
                match self.reply_terminal_identity(idx, gen_, brg, None) {
                    Some(id) => id,
                    None => return ReplyTimeoutOutcome::StaleToken,
                }
            }
        };
        crate::yarm_log!(
            "IPC_SERVER_DEATH_CLAIM server_tid={} server_asid={} record_index={} record_generation={} caller_tid={} caller_asid={} result=ok",
            link.server_tid,
            link.server_asid.0,
            idx,
            gen_,
            caller_tid,
            caller_asid.0
        );
        complete_server_death_over(self, &identity)
    }

    /// Numeric-TID convenience wrapper (tests / non-authoritative callers). Resolves
    /// the ASID once and delegates to the authoritative identity entry point.
    pub(crate) fn revoke_reply_caps_for_replier(&mut self, tid: u64) -> usize {
        let asid = self.task_asid(tid).unwrap_or(Asid(0));
        self.revoke_reply_caps_for_replier_identity(ReceiverWaiterIdentity::new(
            ThreadId(tid),
            asid,
        ))
    }

    // ── Stage 199A2B2: direct reply-record reservation lifecycle (single-authority) ──
    //
    // These operate the reservation lifecycle of ONE existing `reply_caps` slot (see
    // `ReplyRecordReservation`). They are the record-side primitives the off-lock NR6
    // direct request transaction composes (the live transaction wraps them via the
    // rank-3 `with_ipc_split_mut` seam). There is NO second reply-record table and NO
    // second authoritative generation — a reserved slot is a normal `reply_caps[idx]`
    // record marked `Reserved`, invisible to `ipc_reply` until committed `Available`.

    /// Reserve a vacant reply-record slot for an in-flight direct NR6 request. The
    /// record is installed `Reserved` (NOT externally invokable) with both bound
    /// `{tid, asid}` identities and the reply endpoint (index+generation carried in
    /// `CapObject::Endpoint`). Returns the slot `(index, generation)` — the sole
    /// record authority — or `CapabilityFull` when no slot is vacant.
    pub(crate) fn reserve_direct_reply_record(
        &mut self,
        caller: ReceiverWaiterIdentity,
        replier: ReceiverWaiterIdentity,
        reply_endpoint: CapObject,
    ) -> Result<(usize, u64), KernelError> {
        self.with_ipc_state_mut(|ipc| {
            reserve_direct_reply_record_locked(ipc, caller, replier, reply_endpoint)
        })
    }

    /// Commit a `Reserved` direct record → `Available` (externally invokable). Runs as
    /// the LAST record mutation, only after server delivery + reply-cap materialization
    /// are consistent. Returns `false` (no mutation) on slot/generation mismatch or a
    /// non-`Reserved` state.
    pub(crate) fn commit_direct_reply_record(&mut self, index: usize, generation: u64) -> bool {
        self.with_ipc_state_mut(|ipc| match ipc.reply_caps.get_mut(index) {
            Some(slot) => match slot {
                Some(record)
                    if ipc.reply_cap_generations[index] == generation
                        && record.reservation == super::ReplyRecordReservation::Reserved =>
                {
                    record.reservation = super::ReplyRecordReservation::Available;
                    true
                }
                _ => false,
            },
            None => false,
        })
    }

    // ── Stage 200D: bounded, generation-bearing REVERSE registration ─────────────
    //
    // Teardown must find the reply records a dying server owed a reply to WITHOUT
    // scanning the whole reply-record store: the cost of a task exit must not depend on
    // unrelated IPC traffic. The link therefore lives on the exact server TCB and is read
    // by index. It is NOT a second authority — the terminal cell still decides every
    // outcome; the link only says *which cell to look at*.

    /// Register the reverse link on the exact server incarnation. Returns `false` — with
    /// NO mutation — when the server TCB is absent, its incarnation does not match, or a
    /// DIFFERENT live link is already registered. Capacity is one outstanding record (the
    /// honest single-pair contract): a second registration never silently overwrites the
    /// first, so the caller must roll the reply-record publication back.
    ///
    /// Re-registering the IDENTICAL link is idempotent and succeeds, so a retried commit
    /// cannot fail spuriously.
    pub(crate) fn register_server_reply_link(
        &mut self,
        server_tid: u64,
        server_asid: Asid,
        record_index: usize,
        record_generation: u64,
    ) -> bool {
        let link = crate::kernel::task::ServerReplyLink {
            server_tid,
            server_asid,
            reply_record_index: record_index,
            reply_record_generation: record_generation,
        };
        self.with_tcbs_mut(|tcbs| {
            let Some(tcb) = tcbs
                .iter_mut()
                .flatten()
                .find(|t| t.tid.0 == server_tid && t.asid == Some(server_asid))
            else {
                return false;
            };
            // Stage 199D: the status gate, the match arms and the creation stamp all live in
            // the ONE shared decision, so the legacy and split installation edges cannot drift
            // apart again — they did, and the ServerDies leak accounting went blind.
            crate::kernel::boot::install_server_reply_link(tcb, link)
        })
    }

    /// Stage 200D-1 — THE single reverse-link finalization seam.
    ///
    /// Every terminal outcome (reply, timeout, server death, caller exit, endpoint
    /// destruction, explicit record cancellation, NR6 publication rollback, and a
    /// permanently-cancelling reply-copy rollback) funnels through here, so the link's
    /// lifecycle has exactly one closing edge rather than scattered TCB field writes.
    ///
    /// The detach is EXACT on both identities. A link is removed only when it still
    /// names this server incarnation AND this record incarnation; anything else is
    /// reported and left untouched. That is what makes the call safe to make
    /// unconditionally from every terminal path, including the ones that lose a race.
    pub(crate) fn detach_server_reply_link_exact(
        &mut self,
        server_tid: u64,
        server_asid: Asid,
        record_index: usize,
        record_generation: u64,
    ) -> DetachOutcome {
        self.with_tcbs_mut(|tcbs| {
            let Some(tcb) = tcbs
                .iter_mut()
                .flatten()
                .find(|t| t.tid.0 == server_tid && t.asid == Some(server_asid))
            else {
                return DetachOutcome::StaleServerIdentity;
            };
            // Stage 199D: the ORDINARY terminal close — reply, timeout, caller exit, endpoint
            // destruction, cancellation, rollback. The match arms and the close stamp live in
            // the ONE shared decision, so this path and the three others cannot drift apart
            // again; two of them used to remove links without counting them at all.
            use crate::kernel::boot::{LinkCloseOutcome, LinkCloseSelector};
            match crate::kernel::boot::close_server_reply_link(
                tcb,
                LinkCloseSelector::Exact {
                    record_index,
                    record_generation,
                },
            ) {
                LinkCloseOutcome::Closed(_) => DetachOutcome::Detached,
                LinkCloseOutcome::AlreadyAbsent => DetachOutcome::AlreadyAbsent,
                LinkCloseOutcome::StaleRecordGeneration => DetachOutcome::StaleRecordGeneration,
                LinkCloseOutcome::DifferentLiveLink => DetachOutcome::DifferentLiveLink,
            }
        })
    }

    /// Backwards-compatible boolean wrapper: `true` iff the exact link was removed.
    pub(crate) fn unregister_server_reply_link(
        &mut self,
        server_tid: u64,
        server_asid: Asid,
        record_index: usize,
        record_generation: u64,
    ) -> bool {
        self.detach_server_reply_link_exact(
            server_tid,
            server_asid,
            record_index,
            record_generation,
        )
        .detached()
    }

    /// Stage 200D-1 — finalize the reverse link for a record whose terminal outcome just
    /// became irrevocable, WITHOUT the caller having to know the server identity.
    ///
    /// The bound replier `{tid, asid}` is read from the record itself (the same identity
    /// registration used), so a terminal path only needs the record it just completed.
    /// Returns the detach outcome; `StaleServerIdentity` when the record is gone or was
    /// never bound to a replier, which is the normal, harmless repeat case.
    pub(crate) fn finalize_server_reply_link_for_record(
        &mut self,
        record_index: usize,
        record_generation: u64,
    ) -> DetachOutcome {
        let bound = self.with_ipc_state(|ipc| {
            if ipc.reply_cap_generations.get(record_index).copied() != Some(record_generation) {
                return None;
            }
            ipc.reply_caps
                .get(record_index)
                .and_then(|s| s.as_ref())
                .and_then(|r| r.responder_tid.zip(r.replier_asid))
        });
        match bound {
            Some((tid, asid)) => {
                self.detach_server_reply_link_exact(tid.0, asid, record_index, record_generation)
            }
            None => DetachOutcome::StaleServerIdentity,
        }
    }

    /// Read the link registered on the exact server incarnation (no mutation).
    pub(crate) fn server_reply_link_for(
        &self,
        server_tid: u64,
        server_asid: Asid,
    ) -> Option<crate::kernel::task::ServerReplyLink> {
        self.with_tcbs(|tcbs| {
            tcbs.iter()
                .flatten()
                .find(|t| t.tid.0 == server_tid && t.asid == Some(server_asid))
                .and_then(|t| t.server_reply_link)
        })
    }

    /// Drop whatever link the exact server incarnation holds, whatever it points at.
    /// Used ONLY by teardown after it has already snapshot the link — so a TCB that is
    /// about to be reclaimed cannot leave a dangling reference behind. Returns the link
    /// that was removed.
    pub(crate) fn take_server_reply_link(
        &mut self,
        server_tid: u64,
        server_asid: Asid,
    ) -> Option<crate::kernel::task::ServerReplyLink> {
        // Stage 199D: the EXIT-PATH close, and the ONLY user of the `Any` selector — this is
        // not finalizing one record, the whole incarnation is going away, so any authority it
        // still holds must go with it. The removal and its stamp are the shared decision's;
        // the lookup is exact on {tid, asid}, so a reused numeric TID with a different ASID
        // matches nothing, detaches nothing and records nothing.
        self.with_tcbs_mut(|tcbs| {
            let tcb = tcbs
                .iter_mut()
                .flatten()
                .find(|t| t.tid.0 == server_tid && t.asid == Some(server_asid))?;
            crate::kernel::boot::close_server_reply_link(
                tcb,
                crate::kernel::boot::LinkCloseSelector::Any,
            )
            .closed()
        })
    }

    /// Total live reverse links (hosted leak accounting only).
    pub(crate) fn live_server_reply_link_count(&self) -> usize {
        self.with_tcbs(|tcbs| {
            tcbs.iter()
                .flatten()
                .filter(|t| t.server_reply_link.is_some())
                .count()
        })
    }

    /// Cancel a `Reserved` direct record (rollback): mark `Cancelled` then clear the
    /// slot to `Vacant`, so the reserved authority is reclaimed atomically and a
    /// partially-built record can never be resolved. Returns `false` on mismatch.
    pub(crate) fn cancel_direct_reply_record(&mut self, index: usize, generation: u64) -> bool {
        // Stage 200D-1: cancellation is a terminal outcome for the record, so it closes the
        // reverse link on the same edge. Done FIRST, while the record still resolves its
        // bound replier. Exact on both identities, so a reused slot is untouched.
        let _ = self.finalize_server_reply_link_for_record(index, generation);
        self.with_ipc_state_mut(|ipc| {
            let matches = matches!(
                ipc.reply_caps.get(index),
                Some(Some(record))
                    if ipc.reply_cap_generations[index] == generation
                        && record.reservation == super::ReplyRecordReservation::Reserved
            );
            if matches {
                // Transient `Cancelled` marker then clear to Vacant — the slot's
                // reclaim is a single atomic ipc-state mutation.
                if let Some(Some(record)) = ipc.reply_caps.get_mut(index) {
                    record.reservation = super::ReplyRecordReservation::Cancelled;
                }
                ipc.reply_caps[index] = None;
                true
            } else {
                false
            }
        })
    }

    /// Bind the server-local materialized reply CapId into a `Reserved` direct record
    /// (the `waiter_cap_id`), so `ipc_reply`/cleanup can fast-revoke the exact slot.
    /// Returns `false` on slot/generation mismatch or non-`Reserved` state.
    pub(crate) fn bind_direct_reply_record_server_cap(
        &mut self,
        index: usize,
        generation: u64,
        server_cap: CapId,
    ) -> bool {
        self.with_ipc_state_mut(|ipc| match ipc.reply_caps.get_mut(index) {
            Some(Some(record))
                if ipc.reply_cap_generations[index] == generation
                    && record.reservation == super::ReplyRecordReservation::Reserved =>
            {
                record.waiter_cap_id = Some(server_cap);
                true
            }
            _ => false,
        })
    }

    // ── Stage 200A: terminal-ownership authority governing the reply record ──────
    //
    // The `reply_terminal_ownership` cell for slot `index` is the SINGLE authority
    // through which every terminal outcome (reply / timeout / peer death / caller
    // exit / endpoint destruction) of the blocked caller funnels — NOT a second
    // store. These seams arm the cell FROM the existing reply record's identity and
    // drive the bounded claim/commit/release primitives. No production path calls
    // them yet (Stage 200A is a hosted mechanism); later stages wire the live
    // reserve / reply / timeout / exit paths onto them.

    /// Build the generation-bearing terminal identity of a present reply-record
    /// slot, tying it to the record's caller/replier incarnations, reply endpoint,
    /// and the given blocked-recv / deadline-token generations. `None` when the
    /// slot is vacant or generation-mismatched.
    /// Stage 200D-1 — the identity the terminal cell for `index` was ARMED with.
    ///
    /// Server death must claim against exactly that identity, not a reconstructed one: the
    /// armed identity carries the blocked-receive generation and deadline-token generation
    /// captured when the caller blocked, and reconstructing them at teardown time would
    /// produce a different key and fail the compare-exchange for the wrong reason. The
    /// death transaction still revalidates caller / endpoint / blocked-receive generation
    /// against LIVE state afterwards, so using the armed identity widens nothing.
    pub(crate) fn reply_terminal_armed_identity(
        &self,
        index: usize,
    ) -> Option<crate::kernel::terminal_ownership::TerminalIdentity> {
        self.with_ipc_state(|ipc| {
            ipc.reply_terminal_ownership
                .get(index)
                .map(|cell| *cell.identity())
        })
    }

    pub(crate) fn reply_terminal_identity(
        &self,
        index: usize,
        generation: u64,
        blocked_recv_generation: u64,
        deadline_token_generation: Option<u64>,
    ) -> Option<crate::kernel::terminal_ownership::TerminalIdentity> {
        self.with_ipc_state(|ipc| {
            let record = ipc.reply_caps.get(index)?.as_ref()?;
            if ipc.reply_cap_generations[index] != generation {
                return None;
            }
            let (reply_endpoint_index, reply_endpoint_generation) = match record.reply_endpoint {
                CapObject::Endpoint {
                    index: eidx,
                    generation: egen,
                } => (eidx, egen),
                _ => return None,
            };
            Some(crate::kernel::terminal_ownership::TerminalIdentity {
                reply_record_index: index,
                reply_record_generation: generation,
                caller_tid: record.caller_tid,
                caller_asid: record.caller_asid,
                replier_tid: record.responder_tid.unwrap_or(ThreadId(0)),
                replier_asid: record.replier_asid.unwrap_or(Asid(0)),
                reply_endpoint_index,
                reply_endpoint_generation,
                blocked_recv_generation,
                deadline_token_generation,
            })
        })
    }

    /// Arm the terminal-ownership cell co-located with reply-record slot `index`
    /// for the given identity (bumps the cell's internal epoch, publishes `Open`).
    ///
    /// AP-SCHED4 §A1: every arming through here — the production in-lock arm and the oracle's
    /// confined arm alike — hands back a server death parked on this exact incarnation, in the
    /// same rank-3 scope that armed the cell.
    pub(crate) fn arm_reply_terminal(
        &mut self,
        index: usize,
        identity: crate::kernel::terminal_ownership::TerminalIdentity,
    ) -> ParkedDeathHandoff {
        let handoff = self.with_ipc_state_mut(|ipc| {
            let Some(cell) = ipc.reply_terminal_ownership.get_mut(index) else {
                return ParkedDeathHandoff::NothingParked;
            };
            cell.arm(identity);
            claim_parked_server_death_on_arm_locked(ipc, &identity)
        });
        log_parked_death_handoff(&identity, handoff);
        handoff
    }

    /// Stage 200B — re-arm the terminal cell of reply-record slot `index` for a
    /// REUSED slot (a fresh record incarnation). Succeeds only when the reply-cap
    /// generation has strictly ADVANCED past `previous_record_generation` (the slot
    /// is recycled) and `new_identity` names this slot at the advanced generation.
    /// Delegates to the exclusive `TerminalCell::try_rearm` (which additionally
    /// refuses a `Reserved`/live-owner cell). Returns the new terminal epoch, or
    /// `None`. Publication order: reply-cap generation advances → complete new
    /// identity installed → new epoch installed → `Open` published with Release.
    pub(crate) fn rearm_terminal_for_reply_record(
        &mut self,
        index: usize,
        previous_record_generation: u64,
        new_identity: crate::kernel::terminal_ownership::TerminalIdentity,
    ) -> Option<u64> {
        self.with_ipc_state_mut(|ipc| {
            // The reply-cap generation must have strictly ADVANCED (slot recycled).
            let cur_gen = *ipc.reply_cap_generations.get(index)?;
            if cur_gen <= previous_record_generation {
                return None;
            }
            // The new identity must name THIS slot at the advanced generation.
            if new_identity.reply_record_index != index
                || new_identity.reply_record_generation != cur_gen
            {
                return None;
            }
            let cell = ipc.reply_terminal_ownership.get_mut(index)?;
            cell.try_rearm(previous_record_generation, new_identity)
        })
    }

    /// Advance the reply-cap generation of slot `index` (simulates a recycled reply
    /// slot); returns the new generation. Test-only reuse driver.
    #[cfg(test)]
    pub(crate) fn bump_reply_cap_generation_for_test(&mut self, index: usize) -> u64 {
        self.with_ipc_state_mut(|ipc| {
            let mut g = ipc.reply_cap_generations[index].wrapping_add(1);
            if g == 0 {
                g = 1;
            }
            ipc.reply_cap_generations[index] = g;
            g
        })
    }

    /// The current terminal epoch of reply-record slot `index`.
    pub(crate) fn reply_terminal_epoch(&self, index: usize) -> Option<u64> {
        self.with_ipc_state(|ipc| {
            ipc.reply_terminal_ownership
                .get(index)
                .map(|cell| cell.current_epoch())
        })
    }

    /// Try to claim the terminal outcome of a blocked caller's reply record via the
    /// single authority cell for slot `index`. Exactly one claimant across all
    /// terminal kinds can win. `expect` must match the armed identity exactly
    /// (generation-bearing; numeric TID alone never authorizes).
    pub(crate) fn try_claim_reply_terminal_slot(
        &self,
        index: usize,
        kind: crate::kernel::terminal_ownership::TerminalClaimant,
        expect: &crate::kernel::terminal_ownership::TerminalIdentity,
    ) -> Option<crate::kernel::terminal_ownership::TerminalOwner> {
        use crate::kernel::terminal_ownership::TerminalClaimant;
        self.with_ipc_state(|ipc| {
            let cell = ipc.reply_terminal_ownership.get(index)?;
            match kind {
                TerminalClaimant::Reply => cell.try_claim_reply_terminal(expect),
                TerminalClaimant::Timeout => cell.try_claim_timeout_terminal(expect),
                TerminalClaimant::PeerDeath => cell.try_claim_peer_death_terminal(expect),
                TerminalClaimant::CallerExit => cell.try_claim_caller_exit_terminal(expect),
                TerminalClaimant::EndpointGone => cell.try_claim_endpoint_gone_terminal(expect),
            }
        })
    }

    /// Commit the owner's terminal outcome on slot `index` (one-shot, terminal).
    /// Only the exact owner succeeds. Returns `false` on a non-owner / stale token.
    pub(crate) fn commit_reply_terminal_slot(
        &self,
        index: usize,
        owner: &crate::kernel::terminal_ownership::TerminalOwner,
    ) -> bool {
        // 199D-TRC: a thin broad adapter over the ONE commit policy, so the broad reply path
        // and the split direct-reply route can never disagree about what committing means.
        self.with_ipc_state(|ipc| commit_reply_terminal_locked(ipc, index, owner))
    }

    /// Release the owner's claim on slot `index` back to `Open` for a retryable
    /// rollback. Fails closed if any competing terminal claimant already won.
    pub(crate) fn release_reply_terminal_slot_if_retryable(
        &self,
        index: usize,
        owner: &crate::kernel::terminal_ownership::TerminalOwner,
    ) -> bool {
        // 199D-TRC: a thin broad adapter over the ONE release policy — see the commit twin.
        self.with_ipc_state(|ipc| release_reply_terminal_locked(ipc, index, owner))
    }

    /// The committed terminal winner of slot `index`, if any (for assertions).
    #[cfg(test)]
    pub(crate) fn reply_terminal_committed_winner(
        &self,
        index: usize,
    ) -> Option<crate::kernel::terminal_ownership::TerminalClaimant> {
        self.with_ipc_state(|ipc| {
            ipc.reply_terminal_ownership
                .get(index)
                .and_then(|cell| cell.committed_winner())
        })
    }

    /// Whether slot `index`'s terminal cell is still `Open` (no claimant owns it).
    #[cfg(test)]
    pub(crate) fn reply_terminal_is_open(&self, index: usize) -> bool {
        self.with_ipc_state(|ipc| {
            ipc.reply_terminal_ownership
                .get(index)
                .is_some_and(|cell| cell.is_open())
        })
    }

    /// The claimant currently holding a `Reserved` claim on slot `index`, if any.
    #[cfg(test)]
    pub(crate) fn reply_terminal_reserved_claimant(
        &self,
        index: usize,
    ) -> Option<crate::kernel::terminal_ownership::TerminalClaimant> {
        self.with_ipc_state(|ipc| {
            ipc.reply_terminal_ownership
                .get(index)
                .and_then(|cell| cell.reserved_claimant())
        })
    }

    // ── Stage 200B: bounded deadline-registration store (one authority per reg) ──
    //
    // These seams operate the SINGLE `reply_deadline_tokens` store. A registration
    // is keyed by the reply record `(index, generation)`; at most one active
    // (Armed / ClaimedForFire) registration may exist per key. The store tracks
    // registration OWNERSHIP only — a fire owner must still win the co-located
    // terminal cell's timeout claim to make timeout the terminal outcome.

    /// Arm a deadline registration for a blocked reply receive. Enforces Stage 200B
    /// Part 5 arm-ordering: the co-located terminal cell must be `Open`, its identity
    /// must match `terminal_identity` exactly, and its epoch must equal
    /// `terminal_epoch`. Enforces one active registration per reply record (a second
    /// arm ⇒ `AlreadyArmed`) and a bounded store (`StoreFull`). On success returns a
    /// generation-bearing [`DeadlineTokenHandle`]; the token slot is published
    /// `Armed` only after validation, so no partially armed token is visible.
    pub(crate) fn arm_deadline_token(
        &mut self,
        record_index: usize,
        record_generation: u64,
        token_generation: u64,
        terminal_epoch: u64,
        terminal_identity: crate::kernel::terminal_ownership::TerminalIdentity,
    ) -> Result<
        crate::kernel::deadline_token::DeadlineTokenHandle,
        crate::kernel::deadline_token::DeadlineArmError,
    > {
        self.with_ipc_state_mut(|ipc| {
            arm_deadline_token_locked(
                ipc,
                record_index,
                record_generation,
                token_generation,
                terminal_epoch,
                terminal_identity,
            )
        })
    }

    /// Claim the synthetic fire for an armed deadline token (`Armed →
    /// ClaimedForFire`). Exactly one fire owner wins; a duplicate/stale fire gets
    /// `None`. The owner MUST then attempt the timeout terminal claim.
    pub(crate) fn claim_deadline_fire_exact(
        &self,
        handle: &crate::kernel::deadline_token::DeadlineTokenHandle,
    ) -> Option<crate::kernel::deadline_token::DeadlineFireOwner> {
        self.with_ipc_state(|ipc| {
            ipc.reply_deadline_tokens
                .get(handle.token_index())
                .and_then(|t| t.claim_fire(handle))
        })
    }

    /// Exact cancellation of an armed token (`Armed → Disarmed`). Requires the exact
    /// slot + generation/epoch; a late fire after cancellation mutates nothing.
    pub(crate) fn cancel_deadline_exact(
        &self,
        handle: &crate::kernel::deadline_token::DeadlineTokenHandle,
    ) -> bool {
        self.with_ipc_state(|ipc| {
            ipc.reply_deadline_tokens
                .get(handle.token_index())
                .is_some_and(|t| t.cancel_exact(handle))
        })
    }

    /// Disarm the exact armed token bound to a reply record because a NON-timeout
    /// terminal won ownership. A stale disarm (wrong epoch/identity) mutates nothing
    /// — it can never cancel a newer registration.
    pub(crate) fn disarm_deadline_after_terminal_completion(
        &self,
        handle: &crate::kernel::deadline_token::DeadlineTokenHandle,
    ) -> bool {
        self.with_ipc_state(|ipc| {
            ipc.reply_deadline_tokens
                .get(handle.token_index())
                .is_some_and(|t| {
                    t.disarm_after_terminal_completion(handle.identity(), handle.epoch())
                })
        })
    }

    /// Complete a fire that WON the timeout terminal claim (`ClaimedForFire →
    /// Completed`). Only the exact fire owner succeeds.
    pub(crate) fn complete_deadline_fire(
        &self,
        token_index: usize,
        owner: &crate::kernel::deadline_token::DeadlineFireOwner,
    ) -> bool {
        self.with_ipc_state(|ipc| {
            ipc.reply_deadline_tokens
                .get(token_index)
                .is_some_and(|t| t.complete_fire(owner))
        })
    }

    /// Disarm a fire that LOST the timeout terminal claim (`ClaimedForFire →
    /// Disarmed`). No terminal release, no result copy, no wake.
    pub(crate) fn disarm_deadline_fire(
        &self,
        token_index: usize,
        owner: &crate::kernel::deadline_token::DeadlineFireOwner,
    ) -> bool {
        self.with_ipc_state(|ipc| {
            ipc.reply_deadline_tokens
                .get(token_index)
                .is_some_and(|t| t.disarm_fire(owner))
        })
    }

    /// Stage 200C2B — take a REVERSIBLE reply lease on the exact armed token
    /// (`Armed → ClaimedByReply`) BEFORE a winning reply's fallible caller copy, so
    /// the deadline is never permanently lost if the copy later faults. Exactly one
    /// lease owner wins; a stale handle / already-fired token gets `None`.
    pub(crate) fn claim_deadline_reply_lease(
        &self,
        handle: &crate::kernel::deadline_token::DeadlineTokenHandle,
    ) -> Option<crate::kernel::deadline_token::DeadlineReplyLeaseOwner> {
        self.with_ipc_state(|ipc| {
            ipc.reply_deadline_tokens
                .get(handle.token_index())
                .and_then(|t| t.claim_reply_lease(handle))
        })
    }

    /// Complete a reply lease whose delivery succeeded (`ClaimedByReply →
    /// Completed`) — the deadline is now permanently retired. Only the exact owner
    /// succeeds.
    pub(crate) fn complete_deadline_reply_lease(
        &self,
        token_index: usize,
        owner: &crate::kernel::deadline_token::DeadlineReplyLeaseOwner,
    ) -> bool {
        self.with_ipc_state(|ipc| {
            ipc.reply_deadline_tokens
                .get(token_index)
                .is_some_and(|t| t.complete_reply_lease(owner))
        })
    }

    /// Restore a reply lease after a retryable reply-copy fault (`ClaimedByReply →
    /// Armed`) — the EXACT deadline registration is restored so a later timeout scan
    /// can still fire it. Only the exact owner succeeds.
    pub(crate) fn restore_deadline_reply_lease(
        &self,
        token_index: usize,
        owner: &crate::kernel::deadline_token::DeadlineReplyLeaseOwner,
    ) -> bool {
        let restored = self.with_ipc_state(|ipc| {
            ipc.reply_deadline_tokens
                .get(token_index)
                .is_some_and(|t| t.restore_reply_lease(owner))
        });
        // Stage 200D-2B1B-i: restoring a reversible reply lease after the ServerDies path has
        // taken the terminal would put a superseded authority back in play. Emitted from the
        // real restore result, so it names an operation that actually succeeded.
        #[cfg(feature = "ipc-reply-timeout-oracle-core")]
        if restored
            && crate::kernel::boot::x86_ipc_reply_timeout_oracle_mode()
                == crate::kernel::boot::IPC_REPLY_TIMEOUT_MODE_SERVER_DIES
        {
            crate::yarm_log!(
                "IPC_SERVER_DEATH_STALE_AUTHORITY_RESTORED token_index={} authority=reply_lease result=fail",
                token_index
            );
        }
        restored
    }

    // ── Stage 200C1: production reply-receive deadline completion support ────────

    /// Stage 200C1 — REGISTER a reply-receive deadline at the committed block point.
    /// Adapts the existing per-TCB timeout "queue" to REFERENCE the exact Stage 200B
    /// token (never a second queue / terminal authority). Validates the committed
    /// blocked state, arms the token (Part 5 ordering), then — LAST — publishes the
    /// blocked receive as timeout-capable (per-TCB deadline + token reference +
    /// blocked-recv generation). On any failure it mutates NOTHING (no TCB deadline,
    /// no token, no reply-authority change), so the block path rolls back cleanly.
    pub(crate) fn register_reply_receive_deadline(
        &mut self,
        record_index: usize,
        record_generation: u64,
        blocked_recv_generation: u64,
        token_generation: u64,
        deadline_tick: u64,
        clock: crate::kernel::deadline_token::ReplyDeadlineClock,
    ) -> Result<
        crate::kernel::deadline_token::DeadlineTokenHandle,
        crate::kernel::deadline_token::ReplyDeadlineRegError,
    > {
        use crate::kernel::deadline_token::ReplyDeadlineRegError as E;
        use crate::kernel::task::{TaskStatus, WaitReason};
        if deadline_tick == 0 {
            return Err(E::DeadlineInvalid);
        }
        // Build the terminal identity from the live reply record + captured gens.
        let Some(identity) = self.reply_terminal_identity(
            record_index,
            record_generation,
            blocked_recv_generation,
            Some(token_generation),
        ) else {
            return Err(E::TerminalNotOpen);
        };
        let caller = ReceiverWaiterIdentity::new(identity.caller_tid, identity.caller_asid);
        // Caller must be committed-blocked on recv-v2.
        let blocked = self.with_tcbs(|tcbs| {
            tcbs.iter().flatten().any(|t| {
                t.tid == caller.tid
                    && t.asid == Some(caller.asid)
                    && matches!(
                        t.status,
                        TaskStatus::Blocked(WaitReason::EndpointReceive(_))
                    )
            })
        });
        if !blocked {
            return Err(E::CallerNotBlocked);
        }
        // Exact endpoint waiter installed at the reply endpoint generation.
        let waiter_ok = self.with_ipc_state(|ipc| {
            ipc.endpoint_generations
                .get(identity.reply_endpoint_index)
                .copied()
                == Some(identity.reply_endpoint_generation)
                && ipc.endpoint_waiter_identity(identity.reply_endpoint_index) == Some(caller)
        });
        if !waiter_ok {
            return Err(E::WaiterMissing);
        }
        // Terminal cell epoch (Open + identity exact are re-checked inside arm).
        let Some(epoch) = self.with_ipc_state(|ipc| {
            ipc.reply_terminal_ownership
                .get(record_index)
                .map(|c| c.current_epoch())
        }) else {
            return Err(E::TerminalNotOpen);
        };
        // Arm the token (validates terminal Open/identity/epoch, one-registration,
        // store-full) — reserve + publish Armed BEFORE publishing the TCB deadline.
        let handle = self
            .arm_deadline_token(
                record_index,
                record_generation,
                token_generation,
                epoch,
                identity,
            )
            .map_err(E::Arm)?;
        // Publish the blocked receive as timeout-capable (LAST).
        self.with_tcbs_mut(|tcbs| {
            if let Some(tcb) = tcbs
                .iter_mut()
                .flatten()
                .find(|t| t.tid == caller.tid && t.asid == Some(caller.asid))
            {
                tcb.ipc_timeout_deadline = Some(deadline_tick);
                tcb.reply_timeout_token = Some(handle);
                // Canonical 199E: deadline and clock domain are published together, here only.
                tcb.reply_timeout_clock = clock;
                tcb.blocked_recv_generation = blocked_recv_generation;
            }
        });
        // Stage 200D-2B1A (§5): record the EXACT token this caller armed, so the later
        // collector scan can prove it examined the same one. This is the real arm site —
        // the token is already in the caller's TCB and in the deadline store above; nothing
        // is fabricated here and nothing is removed. Strictly ServerDies-mode-only and
        // behind the oracle-core feature; it records, it never claims.
        #[cfg(feature = "ipc-reply-timeout-oracle-core")]
        crate::kernel::boot::record_server_dies_stale_token(
            handle.identity().token_index,
            handle.identity().token_generation,
            caller.tid.0,
            caller.asid.0,
        );
        // Stage 199D: this is also where the ServerDies transaction first becomes
        // IDENTIFIABLE, and therefore where the transition counters can be scoped to it.
        // The reverse link was installed earlier, when the reply record was created, so the
        // creation edge cannot scope itself; here the record `{index, generation}` is known
        // and the server has not exited yet.
        #[cfg(feature = "ipc-reply-timeout-oracle-core")]
        self.arm_server_dies_link_scope(record_index, record_generation);
        Ok(handle)
    }

    /// Stage 199D — arm the ServerDies transition counters to exactly one reply record and
    /// attribute that record's reverse-link creation edge.
    ///
    /// Runs only in ServerDies oracle mode and only behind the oracle-core feature. It
    /// observes; it never installs, removes or repairs a link.
    ///
    /// The creation edge is attributed by READING LIVE STATE — the record's bound replier
    /// is resolved and its TCB link is read back and required to name this exact record.
    /// That is a real observation, not an inference from the later detach: if the armed
    /// record owns no reverse link, nothing is counted, `LinkCreated` stays 0 and
    /// `audit_success_path` fails on the exact-1 check. That is the honest report for
    /// "armed a record with no link", which is precisely the defect Stage 200D-2B1D-x86
    /// hit live (`DEFERRED_RESERVED` reached, `LINK_CAPTURED` absent).
    #[cfg(feature = "ipc-reply-timeout-oracle-core")]
    pub(crate) fn arm_server_dies_link_scope(
        &mut self,
        record_index: usize,
        record_generation: u64,
    ) {
        use crate::kernel::boot::server_dies_counters as c;
        if crate::kernel::boot::x86_ipc_reply_timeout_oracle_mode()
            != crate::kernel::boot::IPC_REPLY_TIMEOUT_MODE_SERVER_DIES
        {
            return;
        }
        if !c::arm_record(record_index, record_generation) {
            return;
        }
        let bound = self.with_ipc_state(|ipc| {
            if ipc.reply_cap_generations.get(record_index).copied() != Some(record_generation) {
                return None;
            }
            ipc.reply_caps
                .get(record_index)
                .and_then(|s| s.as_ref())
                .and_then(|r| r.responder_tid.zip(r.replier_asid))
        });
        let Some((server_tid, server_asid)) = bound else {
            crate::yarm_log!(
                "IPC_SERVER_DEATH_SCOPE_ARMED record_index={} record_generation={} link_present=0 reason=unbound_record result=ok",
                record_index,
                record_generation
            );
            return;
        };
        // 199D-SD3 (§4): the record's bound replier IS the scenario's dying server, resolved
        // from live state here. Arming it is what lets the deferred RESERVATION — which has
        // no record identity of its own — be attributed to this transaction instead of to
        // whichever task happened to exit first in the boot.
        let _ = c::arm_scenario_server(server_tid.0, server_asid.0);
        let present = self
            .server_reply_link_for(server_tid.0, server_asid)
            .is_some_and(|link| link.matches_record(record_index, record_generation));
        if present {
            c::note_armed_link_present(record_index, record_generation);
        }
        crate::yarm_log!(
            "IPC_SERVER_DEATH_SCOPE_ARMED record_index={} record_generation={} server_tid={} server_asid={} link_present={} result=ok",
            record_index,
            record_generation,
            server_tid.0,
            server_asid.0,
            u32::from(present)
        );
    }

    /// The reply-timeout token handle referenced by a blocked caller's TCB (the NR7
    /// disarm hook reads it to cancel the exact deadline on a reply win). Matched by
    /// the exact `{tid, asid}` incarnation.
    pub(crate) fn reply_timeout_token_for_caller(
        &self,
        tid: u64,
        asid: Asid,
    ) -> Option<crate::kernel::deadline_token::DeadlineTokenHandle> {
        self.with_tcbs(|tcbs| {
            tcbs.iter()
                .flatten()
                .find(|t| t.tid.0 == tid && t.asid == Some(asid))
                .and_then(|t| t.reply_timeout_token)
        })
    }

    /// Read a task's current blocked-receive generation (revalidation), matched by
    /// the exact `{tid, asid}` incarnation. `None` if the task is absent or its ASID
    /// differs (a replacement incarnation).
    pub(crate) fn blocked_recv_generation_for(&self, tid: u64, asid: Asid) -> Option<u64> {
        self.with_tcbs(|tcbs| {
            tcbs.iter()
                .flatten()
                .find(|t| t.tid.0 == tid && t.asid == Some(asid))
                .map(|t| t.blocked_recv_generation)
        })
    }

    /// Stage 200C2C1B — CONSUME the exact pending blocked-syscall completion for `tid`, if one
    /// is parked and still valid. This is the SINGLE consumer (the resume boundary): it matches
    /// the EXACT `{tid, asid}` incarnation and the `blocked_generation` captured when the caller
    /// blocked, then takes the completion (so it can never be observed twice) and clears the
    /// exact residue that belongs to it. A stale generation, a replacement ASID, or a caller that
    /// re-blocked with a NEW receive is refused and the parked entry is dropped without effect.
    ///
    /// Returns the canonical syscall result to encode, or `None` when nothing applies. The caller
    /// encodes the result FIRST and only then observes the cleared state — this function performs
    /// no register or ELR mutation of its own.
    ///
    /// U6 §2: the take is CLASS-SCOPED. A parked completion of a different class is left
    /// exactly where it is — see [`Self::take_blocked_syscall_completion_of_class`], which
    /// this delegates to for the `IpcRecv` class.
    pub(crate) fn take_blocked_syscall_completion(
        &mut self,
        tid: u64,
    ) -> Option<crate::kernel::task::BlockedSyscallCompletion> {
        self.take_blocked_syscall_completion_of_class(
            tid,
            crate::kernel::task::BlockedSyscallClass::IpcRecv,
        )
    }

    /// U6 §2 — CONSUME the pending completion for `tid` **of exactly one class**.
    ///
    /// Two consumers now exist at each resume boundary, and they must not eat each other's
    /// work: the `IpcRecv` consumer is compiled only under the reply-timeout oracle feature,
    /// while the `IpcSend` consumer is production-live on every build. A single unscoped take
    /// would let whichever consumer ran first discard the other's completion, so the class is
    /// checked FIRST and a non-matching entry is left parked, untouched.
    ///
    /// Within the requested class the pre-U6 discipline is unchanged and deliberately so: the
    /// entry is TAKEN either way (a stale one must never linger to be seen by a later block),
    /// it is RETURNED only on an exact `{tid, asid, generation}` match — with the generation
    /// selected by class via [`crate::kernel::task::BlockedSyscallCompletion::matches_tcb`] —
    /// and an exact take clears the residue belonging to that completion alone. Exactly-once
    /// consumption follows from the take: there is one slot and it is emptied here.
    pub(crate) fn take_blocked_syscall_completion_of_class(
        &mut self,
        tid: u64,
        class: crate::kernel::task::BlockedSyscallClass,
    ) -> Option<crate::kernel::task::BlockedSyscallCompletion> {
        // U3 (canonical 203C): the decision itself lives in ONE place —
        // `crate::kernel::task::take_blocked_syscall_completion_for` — so the in-lock consumer
        // here and the off-lock post-exit restore transaction can never drift apart. `None` for
        // `expect_asid` preserves this consumer's resolution exactly: it is called with a TID
        // already read under the same guard, and exactness still comes from `matches_tcb`.
        self.with_tcbs_mut(|tcbs| {
            crate::kernel::task::take_blocked_syscall_completion_for(tcbs, tid, None, class)
        })
    }

    /// FUTEX-TIME1 — the in-lock take of the completion a RESUME consumes on every port: a parked
    /// `IpcSend` completion, else a parked timed-`FutexWait` one (the two never coexist). Each by
    /// [`Self::take_blocked_syscall_completion_of_class`]'s exact-identity rule.
    pub(crate) fn take_resume_completion(
        &mut self,
        tid: u64,
    ) -> Option<crate::kernel::task::BlockedSyscallCompletion> {
        use crate::kernel::task::BlockedSyscallClass;
        self.take_blocked_syscall_completion_of_class(tid, BlockedSyscallClass::IpcSend)
            .or_else(|| {
                self.take_blocked_syscall_completion_of_class(tid, BlockedSyscallClass::FutexWait)
            })
            .or_else(|| {
                self.take_blocked_syscall_completion_of_class(tid, BlockedSyscallClass::Sleep)
            })
    }

    /// U6 §2 — PUBLISH the completion of a blocked send, for the exact cycle a
    /// [`SenderWaiter`] was parked with. The single producer for
    /// [`crate::kernel::task::BlockedSyscallClass::IpcSend`].
    ///
    /// Every caller is a site that has just taken a sender waiter out of an endpoint's waiter
    /// queue and is about to wake it, and each must call this BEFORE the wake. That ordering
    /// is the contract, not a preference: once woken, the sender is a dispatch candidate on
    /// this or another CPU, and its resume boundary consumes whatever is parked at that
    /// moment. Publishing after the wake would race the consumer and could deliver
    /// `WouldBlock` — the value its saved frame still carries — for a message the receiver has
    /// already taken.
    ///
    /// The publication is refused, with no mutation at all, unless the waiter's recorded
    /// `{tid, asid, send_generation}` still names a live incarnation blocked in
    /// `EndpointSend`. A replacement task that reused the numeric TID, a sender that has
    /// already been completed by another site, or one that has since been woken and re-blocked
    /// under a newer generation are all different cycles, and none of them is this waiter's.
    ///
    /// IPC-SENDER-ID1: the publication IS the claim of the cycle
    /// (`sender_waiter::claim_blocked_send_cycle_locked`): on success the sender is also made
    /// `Runnable` and its deadline disarmed, in the same acquisition. An ASID-less sender is
    /// claimed without a completion.
    ///
    /// Returns `true` iff this caller claimed the cycle. Only then may it wake the sender.
    pub(crate) fn publish_blocking_send_completion(
        &mut self,
        target: crate::kernel::ipc::SenderWakeTarget,
        result: u64,
    ) -> bool {
        // IPC-SENDER-ID1: THE claim of this exact cycle (`sender_waiter`), the same one the
        // timeout drain makes. Claiming also makes the sender `Runnable`, so a timeout that runs
        // after this can no longer claim the cycle and overwrite the completion.
        let published = self.with_tcbs_mut(|tcbs| {
            super::sender_waiter::claim_blocked_send_cycle_locked(
                tcbs,
                target,
                super::sender_waiter::SendCycleEnding::Consumed { result },
            )
        });
        let asid_log = target.asid.map_or(0, |a| a.0);
        if published {
            crate::yarm_log!(
                "U6_SEND_COMPLETION_PUBLISHED tid={} asid={} send_generation={} result={} result=ok",
                target.tid.0,
                asid_log,
                target.send_generation,
                result
            );
        } else {
            crate::yarm_log!(
                "U6_SEND_COMPLETION_REFUSED_STALE tid={} asid={} send_generation={}",
                target.tid.0,
                asid_log,
                target.send_generation
            );
        }
        published
    }

    /// U6 §2 — the canonical "a receiver consumed this sender's message" completion result:
    /// success, encoded exactly as a non-blocking `ipc_send` success is.
    pub(crate) const SEND_COMPLETION_OK: u64 = 0;

    /// U6 §2 — the canonical "this sender's deadline expired first" completion result.
    pub(crate) const SEND_COMPLETION_TIMED_OUT: u64 =
        crate::kernel::syscall::SyscallError::TimedOut.code() as u64;

    /// U6 §2 — apply the blocked-SENDER wake that [`Self::ipc_recv_endpoint_take`] returned.
    ///
    /// The single applier for the FULL receive path, and the sibling of
    /// [`Self::apply_split_sender_wake_plan`] on the split path. It exists so the full path
    /// cannot express "wake this sender" without also publishing its completion: there is no
    /// bare-TID wake left on this route to reach for.
    pub(crate) fn apply_blocked_sender_wake(
        &mut self,
        target: Option<crate::kernel::ipc::SenderWakeTarget>,
    ) -> Result<(), KernelError> {
        let Some(target) = target else {
            return Ok(());
        };
        self.complete_and_wake_blocked_sender(target, Self::SEND_COMPLETION_OK)
    }

    /// U6/199C — settle the transfer envelope a BLOCKED SENDER's waiter still owns, exactly
    /// once, on every terminal path that removes that waiter without delivering its message
    /// (timeout, endpoint destruction, sender exit).
    ///
    /// While a sender is parked, the envelope named by its message's transfer handle is still
    /// live and — for a shared-region transfer — still holds one `pin_refcount`. Removing the
    /// waiter makes that envelope unreachable: nothing else can ever consume it, so the terminal
    /// path that removed the waiter owes exactly one settle. Without this the pin and the
    /// envelope slot leak for the lifetime of the system.
    ///
    /// This adds no second release implementation. It resolves the envelope's OWN endpoint
    /// object and bound receiver from the store, then calls the canonical
    /// [`Self::take_transfer_envelope`], which performs the `Released` transition, drops the
    /// shared-region pin exactly once, and clears the slot. Reclaim is never invoked — see
    /// `SharedKernel::settle_blocked_send_envelope_split` for the full no-reclaim derivation;
    /// this in-lock sibling inherits it, and additionally runs under the broad lock where the
    /// D3 split-seam fence does not apply at all.
    ///
    /// Idempotent: the consume clears the slot, so a second settle for the same waiter finds no
    /// envelope and returns `false` without dropping a second pin.
    ///
    /// Returns `true` iff an envelope was settled.
    pub(crate) fn settle_blocked_sender_envelope(
        &mut self,
        waiter: &SenderWaiter,
        endpoint_idx: usize,
    ) -> bool {
        let Some(handle) = waiter.msg.transferred_cap() else {
            return false;
        };
        let Ok(idx) = usize::try_from(handle.0 & 0xFFFF) else {
            return false;
        };
        // Resolve the envelope's own identity under the IPC lock, then release the lock before
        // the canonical consume (which itself takes the domain locks it needs, in order).
        let resolved = self.with_ipc_state(|ipc| {
            let envelope = (*ipc.transfer_envelopes.get(idx)?)?;
            if ipc.transfer_envelope_generations.get(idx).copied()? != (handle.0 >> 16) {
                return None;
            }
            // The envelope must name the endpoint this waiter was parked on — never settle an
            // envelope belonging to a different endpoint because a handle index collided.
            if !matches!(envelope.endpoint,
                CapObject::Endpoint { index, .. } if index == endpoint_idx)
            {
                return None;
            }
            Some((envelope.endpoint, envelope.receiver_tid))
        });
        let Some((endpoint_object, bound_receiver)) = resolved else {
            return false;
        };
        let cleanup_tid = bound_receiver.unwrap_or(waiter.tid);
        let settled = self
            .take_transfer_envelope(handle.0, endpoint_object, cleanup_tid)
            .is_some();
        if settled {
            crate::yarm_log!(
                "U6_BLOCKED_SEND_ENVELOPE_SETTLED tid={} endpoint={} handle={} result=ok",
                waiter.tid.0,
                endpoint_idx,
                handle.0
            );
        }
        settled
    }

    /// U6 §2/§7 — complete and then wake one blocked sender, in that order.
    ///
    /// The SINGLE seam every receiver-side sender-waiter consumption path calls. It exists so
    /// the publish-before-wake ordering is a property of one function rather than a convention
    /// repeated at each call site: the completion is parked first, and only then is the sender
    /// made a dispatch candidate. Reversing the two would let the sender's resume boundary run
    /// on another CPU before anything was parked, and return the `WouldBlock` its saved frame
    /// still carries for a message that has already been delivered.
    ///
    /// The wake itself is the ordinary `wake_tid_to_runnable` seam — this adds no second wake
    /// implementation and no new status writer.
    pub(crate) fn complete_and_wake_blocked_sender(
        &mut self,
        target: crate::kernel::ipc::SenderWakeTarget,
        result: u64,
    ) -> Result<(), KernelError> {
        // IPC-SENDER-ID1: wake only the cycle this call claimed. A refused claim means the
        // cycle already ended (or was replaced by a newer one); waking the bare TID then would
        // wake whatever the task is doing now.
        if self.publish_blocking_send_completion(target, result) {
            self.wake_tid_to_runnable(target.tid)
        } else {
            Ok(())
        }
    }

    /// `true` iff a pending blocked-syscall completion is parked for `tid` (assertions).
    #[cfg(test)]
    /// Stage 200D-1 — the parked completion's canonical result code for `tid`, if any.
    /// Read-only; used by the hosted lifecycle proofs to assert exactly-once publication.
    pub(crate) fn pending_syscall_completion_result(&self, tid: u64) -> Option<u64> {
        self.with_tcbs(|tcbs| {
            tcbs.iter()
                .flatten()
                .find(|t| t.tid.0 == tid)
                .and_then(|t| t.pending_syscall_completion.map(|c| c.result))
        })
    }

    /// Stage 200D-1 — the live generation of reply-record slot `index`.
    pub(crate) fn reply_record_slot_generation(&self, index: usize) -> Option<u64> {
        self.with_ipc_state(|ipc| ipc.reply_cap_generations.get(index).copied())
    }

    /// Stage 200D-2A — hosted-only: install a parked completion result directly, so the
    /// "a late drain must not overwrite a committed result" case can be stepped.
    #[cfg(any(test, feature = "hosted-dev"))]
    pub(crate) fn set_pending_syscall_completion_for_test(&mut self, tid: u64, result: u64) {
        self.set_pending_syscall_completion_of_class_for_test(
            tid,
            crate::kernel::task::BlockedSyscallClass::IpcRecv,
            result,
        );
    }

    /// QEMU-SMP3 — [`Self::set_pending_syscall_completion_for_test`] for an explicit class.
    #[cfg(any(test, feature = "hosted-dev"))]
    pub(crate) fn set_pending_syscall_completion_of_class_for_test(
        &mut self,
        tid: u64,
        class: crate::kernel::task::BlockedSyscallClass,
        result: u64,
    ) {
        self.with_tcbs_mut(|tcbs| {
            if let Some(tcb) = tcbs.iter_mut().flatten().find(|t| t.tid.0 == tid) {
                let asid = tcb.asid.unwrap_or(Asid(0));
                // A send record's generation is the send generation; a receive's, the receive's.
                let blocked_generation = match class {
                    crate::kernel::task::BlockedSyscallClass::IpcRecv => {
                        tcb.blocked_recv_generation
                    }
                    crate::kernel::task::BlockedSyscallClass::IpcSend => {
                        tcb.blocked_send_generation
                    }
                    crate::kernel::task::BlockedSyscallClass::FutexWait
                    | crate::kernel::task::BlockedSyscallClass::Sleep => tcb.futex_wait_generation,
                };
                tcb.pending_syscall_completion =
                    Some(crate::kernel::task::BlockedSyscallCompletion {
                        syscall_class: class,
                        result,
                        tid,
                        asid,
                        blocked_generation,
                    });
            }
        });
    }

    /// Stage 200D-1 — hosted-only: drive a task's status directly, so the
    /// registration-versus-exit race can be stepped deterministically instead of raced.
    /// Stage 199D — read a task's `blocked_recv_generation`.
    ///
    /// Exists so a test can DEMONSTRATE that this coordinate never advances: nothing in the
    /// tree increments it, so it is always 0 and could never have distinguished one dispatch
    /// cycle from another. That is why the post-lock dispatch item carries a real per-CPU
    /// dispatch lease instead.
    #[cfg(any(test, feature = "hosted-dev"))]
    pub(crate) fn blocked_recv_generation_for_test(&self, tid: u64) -> Option<u64> {
        self.with_tcbs(|tcbs| {
            tcbs.iter()
                .flatten()
                .find(|t| t.tid.0 == tid)
                .map(|t| t.blocked_recv_generation)
        })
    }

    #[cfg(any(test, feature = "hosted-dev"))]
    /// U9-RECV-BLOCK2b §3 — give `tid` the RESUMABLE user context a production task has.
    ///
    /// A task reaches a run queue in production only through `spawn_user_task_from_image`, whose
    /// publication installs a full startup context: a real entry instruction pointer, a real
    /// stack pointer, and `arg0 = tid != 0`. That is what makes
    /// `classify_incoming_resume_convention` — the predicate the exact-token APPLY asks, and now
    /// the one the SELECTION filter asks with it — accept the task.
    ///
    /// Fixtures that build a dispatchable task out of `register_task` + `bind_task_asid` +
    /// `set_task_status_for_test` skip that publication, so they model a shape production never
    /// constructs: queued, ASID-bound and with a zero continuation. This restores the missing
    /// half rather than weakening the predicate that caught it.
    pub(crate) fn seed_resumable_user_context_for_test(&mut self, tid: u64) {
        self.with_tcbs_mut(|tcbs| {
            if let Some(tcb) = tcbs.iter_mut().flatten().find(|t| t.tid.0 == tid) {
                tcb.user_context.instruction_ptr = crate::kernel::vm::VirtAddr(0x40_0000);
                tcb.user_context.stack_ptr = crate::kernel::vm::VirtAddr(0x7fff_0000);
                tcb.user_context.arg0 = tid as usize;
            }
        });
    }

    pub(crate) fn set_task_status_for_test(&mut self, tid: u64, status: TaskStatus) {
        self.with_tcbs_mut(|tcbs| {
            if let Some(tcb) = tcbs.iter_mut().flatten().find(|t| t.tid.0 == tid) {
                tcb.status = status;
            }
        });
    }

    pub(crate) fn has_pending_syscall_completion(&self, tid: u64) -> bool {
        self.with_tcbs(|tcbs| {
            tcbs.iter()
                .flatten()
                .find(|t| t.tid.0 == tid)
                .is_some_and(|t| t.pending_syscall_completion.is_some())
        })
    }

    /// Publish a fresh blocked-receive generation on a task (registration/test
    /// driver): bumps the monotonic per-task counter and returns the new value.
    pub(crate) fn bump_blocked_recv_generation(&mut self, tid: u64) -> Option<u64> {
        self.with_tcbs_mut(|tcbs| {
            let tcb = tcbs.iter_mut().flatten().find(|t| t.tid.0 == tid)?;
            tcb.blocked_recv_generation = tcb.blocked_recv_generation.wrapping_add(1);
            Some(tcb.blocked_recv_generation)
        })
    }

    /// Canonical 199E — the PRODUCTION reply/call deadline registration.
    ///
    /// Runs at the committed reply-receive block point, on every build and every boot, for the
    /// ONE input that already exists: the caller's own `timeout_ticks`. There is no new syscall,
    /// no new ABI field and no invented deadline — if the caller asked for no timeout, this is a
    /// strict no-op.
    ///
    /// It registers only for a genuine CALL/REPLY receive: a live reply record must already be
    /// bound to this exact `{caller_tid, caller_asid}` at this exact reply endpoint. An ordinary
    /// receive has no such record, so it is left to the ordinary receive-timeout class. The
    /// registration reuses the existing exact token end to end — `reply_terminal_identity` +
    /// `arm_reply_terminal` + `register_reply_receive_deadline` — so TID, ASID/incarnation, the
    /// reply record index+generation, the blocked-receive generation and the deadline-token
    /// generation are all carried unchanged.
    ///
    /// The deadline-token generation IS the blocked-receive generation. That generation is minted
    /// fresh under task rank 2 by the recv-block task phase for every block, so it is unique per
    /// registration by construction and needs no counter of its own.
    ///
    /// Fails CLOSED and silently in every degenerate case — no record, no ASID, a token already
    /// registered for this caller, a terminal that is not Open, or a full bounded store. A caller
    /// whose registration fails keeps its `ipc_timeout_deadline` and is therefore still served by
    /// the ordinary receive-timeout class; it never loses its timeout, it only loses the exact
    /// reply terminal claim.
    ///
    /// ## 199D-SD — ARMING is not the same decision as REGISTERING A DEADLINE
    ///
    /// This used to return immediately when the caller supplied no finite `timeout_ticks`, which
    /// skipped `arm_reply_terminal` as well. But the terminal-ownership cell is documented as
    /// "the SINGLE authority through which every terminal outcome (reply / timeout / peer death /
    /// caller exit / endpoint destruction) of the blocked caller funnels", and only ONE of those
    /// five is a timeout. A caller that blocks on a reply receive without a deadline left its cell
    /// at the default identity `{tid 0, asid 0, generation 0}`.
    ///
    /// Server death then could not settle. `exit_task` captures the exact reverse reply link and
    /// publishes a generation-bearing work item regardless of any deadline, and the post-lock
    /// drain revalidates that item against the ARMED identity. Against an unarmed cell the compare
    /// failed as `IPC_SERVER_DEATH_WRONG_SERVER_IDENTITY armed_tid=0 armed_asid=0` and
    /// `IPC_SERVER_DEATH_WRONG_RECORD_GENERATION armed_generation=0`, the drain took
    /// `outcome=stale_identity`, and the blocked caller was never woken with `ServerGone` —
    /// `caller_wakes=0`, `PeerDeath winners=0`. The item was not stale at all: the record was live
    /// at the generation it named and the exiting incarnation was exact. The arming was missing.
    ///
    /// So the two decisions are now separate. The cell is armed for EVERY genuine reply receive,
    /// which is what makes death, caller exit and endpoint destruction claimable. A deadline is
    /// registered only when the caller actually asked for one, exactly as before — and the
    /// `deadline_token_generation` carried in the armed identity is `Some(brg)` only in that case,
    /// `None` otherwise, so an unarmed deadline is never implied. The death transaction does not
    /// read that field (it revalidates endpoint generation, blocked-receive generation and the
    /// exact waiter), so a `None` there widens nothing.
    pub(crate) fn arm_production_reply_deadline(
        &mut self,
        caller_tid: u64,
        reply_eidx: usize,
        deadline: Option<u64>,
    ) {
        let Some(caller_asid) = self.task_asid(caller_tid) else {
            return;
        };
        // One registration per blocked receive. On an oracle boot the confined arm above has
        // already installed its own token for its own endpoint AND armed the cell from the same
        // identity, so this must neither double-register nor re-arm over it.
        if self
            .reply_timeout_token_for_caller(caller_tid, caller_asid)
            .is_some()
        {
            return;
        }
        let caller = ReceiverWaiterIdentity::new(ThreadId(caller_tid), caller_asid);
        let Some((record_index, record_generation)) =
            self.find_reply_record_for_caller_endpoint(caller, reply_eidx)
        else {
            // Not a reply receive — an ordinary one. It owns no reply record, so there is nothing
            // to arm and its deadline stays on the ordinary class.
            return;
        };
        let Some(brg) = self.blocked_recv_generation_for(caller_tid, caller_asid) else {
            return;
        };
        // A finite, non-zero deadline is what distinguishes "also register a timeout" from
        // "arm the terminal only".
        let finite_deadline = deadline.filter(|tick| *tick != 0);
        let Some(identity) = self.reply_terminal_identity(
            record_index,
            record_generation,
            brg,
            finite_deadline.map(|_| brg),
        ) else {
            return;
        };
        // AP-SCHED4 §A1: the arming also hands back a server death already drained before this
        // wait armed; the post-lock drain at this trap's tail (or any earlier one) claims it.
        let _ = self.arm_reply_terminal(record_index, identity);
        // Armed. Everything below is the DEADLINE half and runs only for a caller that asked.
        let Some(deadline_tick) = finite_deadline else {
            return;
        };
        match self.register_reply_receive_deadline(
            record_index,
            record_generation,
            brg,
            brg,
            deadline_tick,
            // The caller's own `timeout_ticks` was added to `scheduler_tick_now()`, so this
            // registration is a scheduler-tick deadline on every architecture and every boot,
            // including a boot where the oracle selector is armed for its own confined workload.
            crate::kernel::deadline_token::ReplyDeadlineClock::ProductionTick,
        ) {
            Ok(handle) => {
                crate::yarm_log!(
                    "IPC_REPLY_TIMEOUT_ARMED arch={} caller_tid={} caller_asid={} record_index={} record_generation={} terminal_epoch={} token_slot={} token_generation={} deadline={} result=ok",
                    crate::kernel::boot::REPLY_TIMEOUT_ARCH,
                    caller_tid,
                    caller_asid.0,
                    record_index,
                    record_generation,
                    self.reply_terminal_epoch(record_index).unwrap_or(0),
                    handle.token_index(),
                    handle.token_generation(),
                    deadline_tick
                );
            }
            Err(e) => {
                // Bounded store exhausted or the terminal moved under us. The caller keeps its
                // deadline and is served by the ordinary class; nothing is left half-armed.
                crate::yarm_log!(
                    "IPC_REPLY_TIMEOUT_ARM_FAIL caller_tid={} err={:?}",
                    caller_tid,
                    e
                );
            }
        }
    }

    /// Canonical 199E — RETIRE the exact reply deadline a caller still holds, exactly once.
    ///
    /// The single in-lock release seam. It is keyed on the handle stored in the caller's own TCB,
    /// so it can only ever cancel THAT registration: a newer one installed by a later block
    /// carries a different handle, and a caller with no registration is a no-op. Both the
    /// bounded-store slot and the TCB reference are cleared, which is what stops the 4-slot
    /// registry leaking a slot per completed call.
    ///
    /// Returns `true` iff a live registration was retired here.
    pub(crate) fn retire_reply_deadline_for_tid(&mut self, tid: u64) -> bool {
        // The handle is read off the LIVE TCB at this TID and then re-validated against its own
        // terminal identity: the registration must name this exact `{tid, asid}` incarnation.
        // A bare-TID match would let a replacement incarnation that reused the number retire a
        // registration that is not its own, so the ASID is part of the key, not context.
        let Some(handle) = self.with_tcbs(|tcbs| {
            tcbs.iter()
                .flatten()
                .find(|t| t.tid.0 == tid)
                .and_then(|t| {
                    let h = t.reply_timeout_token?;
                    let owner = h.identity().terminal_identity;
                    (owner.caller_tid.0 == tid && Some(owner.caller_asid) == t.asid).then_some(h)
                })
        }) else {
            return false;
        };
        let disarmed = self.with_ipc_state_mut(|ipc| {
            ipc.reply_deadline_tokens
                .get_mut(handle.token_index())
                .is_some_and(|t| {
                    t.disarm_after_terminal_completion(handle.identity(), handle.epoch())
                })
        });
        self.with_tcbs_mut(|tcbs| {
            if let Some(tcb) = tcbs.iter_mut().flatten().find(|t| t.tid.0 == tid)
                && tcb.reply_timeout_token == Some(handle)
            {
                tcb.reply_timeout_token = None;
            }
        });
        disarmed
    }

    /// Stage 200C2A — oracle-gated: at the committed reply-receive block point, arm
    /// the terminal cell for the caller's reply record and register a reply-timeout
    /// deadline referencing the exact token. Fires ONLY for the oracle's confined
    /// reply endpoint with a finite deadline; every ordinary receive is untouched.
    #[cfg(feature = "ipc-reply-timeout-oracle-core")]
    pub(crate) fn maybe_arm_reply_timeout_oracle(
        &mut self,
        caller_tid: u64,
        reply_eidx: usize,
        deadline: Option<u64>,
    ) {
        let mode = crate::kernel::boot::x86_ipc_reply_timeout_oracle_mode();
        if mode == 0 || !crate::kernel::boot::ipc_reply_timeout_oracle_reply_endpoint_is(reply_eidx)
        {
            return;
        }
        // The deadline is armed in the SAME monotonic units the off-lock collector scans in
        // (`reply_timeout_now`): x86_64 uses the LAPIC-advanced scheduler tick; AArch64 uses the
        // generic-timer physical counter (no periodic scheduler tick on the cooperative port). On
        // x86_64, timeout-wins arrives via recv-timeout (a finite user deadline is supplied) and
        // reply-wins via infinite recv-v2 (deadline `None`), so the kernel injects a fixed later
        // deadline. On AArch64 BOTH scenarios inject a hw-counter-relative deadline (the supplied
        // recv-timeout deadline is in the stuck scheduler-tick base and is not comparable).
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        let now = crate::kernel::boot::reply_timeout_hw_now();
        let deadline_tick = match mode {
            crate::kernel::boot::IPC_REPLY_TIMEOUT_MODE_TIMEOUT_WINS => {
                #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
                {
                    let _ = deadline;
                    now.wrapping_add(4)
                }
                #[cfg(not(any(target_arch = "aarch64", target_arch = "riscv64")))]
                match deadline {
                    Some(d) => d,
                    None => return,
                }
            }
            crate::kernel::boot::IPC_REPLY_TIMEOUT_MODE_REPLY_WINS => {
                #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
                let d = now.wrapping_add(20);
                #[cfg(not(any(target_arch = "aarch64", target_arch = "riscv64")))]
                let d = self.scheduler_tick_now().wrapping_add(8);
                // Record it so the scan can prove it later ran PAST this deadline
                // harmlessly (the reply disarms the token before it is reached).
                crate::kernel::boot::set_ipc_reply_timeout_rw_deadline(d);
                // Stage 200C2C2C-R2B: arm the CAUSAL collector gate HERE — strictly before the
                // terminal cell is armed below, so no timeout claimant can ever reach it while
                // the reply is in flight. Reply-wins only; released by userspace validation.
                crate::kernel::boot::hold_reply_timeout_collector();
                d
            }
            // Stage 200D-2B1D3 — the ServerDies arm.
            //
            // Everything downstream of this `match` is already the production path the other
            // two scenarios use: it arms the REAL terminal cell from
            // `reply_terminal_identity` (full caller AND replier incarnations, the record's
            // own index+generation, the blocked-recv generation and the deadline token
            // generation), registers the REAL deadline token, and — inside
            // `register_reply_receive_deadline` — records the stale token at its existing arm
            // site so the later scan can prove it examined the SAME registration.
            //
            // Until now `SERVER_DIES` fell into the `_ => return` below, so none of that ran:
            // the terminal cell stayed `TerminalIdentity::ZERO`, and Stage 200D-2B1D2's live
            // boot saw the death drain correctly reject a correct item against a vacant cell
            // (`armed_tid=0 armed_asid=0 armed_generation=0`).
            //
            // The deadline is FINITE and deliberately later than the request round-trip, for
            // the same reason reply-wins' is: the scenario's winner must be decided by the
            // real claim path, never by the deadline firing first. This arm therefore only
            // supplies a registration for the late scan to find already-invalidated — it does
            // NOT select PeerDeath, fabricate a completion, or touch the ordinary IPC path.
            //
            // The collector hold/release policy is preserved exactly: the gate is armed here,
            // strictly before the terminal cell, and released only by the caller's own
            // userspace validation (`IPC_SERVER_DEATH_USER_VALIDATED ... code=10`). While held
            // no timeout claimant can reach the terminal, which is what makes the PeerDeath
            // win CAUSAL rather than a timing race. `hold_reply_timeout_collector` already
            // admits this mode.
            //
            // `set_ipc_reply_timeout_rw_deadline` is deliberately NOT called: that record
            // drives the reply-wins-only late-scan attestation, which is gated on
            // `mode == REPLY_WINS`. ServerDies' analogue is the stale token recorded below,
            // scanned by `server_dies_stale_scan_once`.
            crate::kernel::boot::IPC_REPLY_TIMEOUT_MODE_SERVER_DIES => {
                #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
                let d = now.wrapping_add(20);
                #[cfg(not(any(target_arch = "aarch64", target_arch = "riscv64")))]
                let d = self.scheduler_tick_now().wrapping_add(8);
                crate::kernel::boot::hold_reply_timeout_collector();
                d
            }
            _ => return,
        };
        let Some(caller_asid) = self.task_asid(caller_tid) else {
            return;
        };
        let caller = ReceiverWaiterIdentity::new(ThreadId(caller_tid), caller_asid);
        let Some((record_index, record_generation)) =
            self.find_reply_record_for_caller_endpoint(caller, reply_eidx)
        else {
            crate::yarm_log!(
                "IPC_REPLY_TIMEOUT_ARM_SKIP reason=no_record caller_tid={}",
                caller_tid
            );
            return;
        };
        let token_gen = 1u64;
        let brg = self.bump_blocked_recv_generation(caller_tid).unwrap_or(1);
        let Some(identity) =
            self.reply_terminal_identity(record_index, record_generation, brg, Some(token_gen))
        else {
            return;
        };
        let _ = self.arm_reply_terminal(record_index, identity);
        let epoch = self.reply_terminal_epoch(record_index).unwrap_or(0);
        match self.register_reply_receive_deadline(
            record_index,
            record_generation,
            brg,
            token_gen,
            deadline_tick,
            // The confined oracle scenario is the ONLY registration in the hardware-counter
            // domain: on AArch64/RISC-V `deadline_tick` was computed as `reply_timeout_hw_now() +
            // delta` just above, because those ports have no advancing scheduler tick under a
            // user workload. On x86_64 that domain IS the scheduler tick (there is no hardware
            // branch to read), so the tag is uniform while the value it selects stays per-port.
            crate::kernel::deadline_token::ReplyDeadlineClock::OracleHardware,
        ) {
            Ok(handle) => {
                crate::yarm_log!(
                    "IPC_REPLY_TIMEOUT_ARMED arch={} caller_tid={} caller_asid={} record_index={} record_generation={} terminal_epoch={} token_slot={} token_generation={} deadline={} result=ok",
                    crate::kernel::boot::REPLY_TIMEOUT_ARCH,
                    caller_tid,
                    caller_asid.0,
                    record_index,
                    record_generation,
                    epoch,
                    handle.token_index(),
                    handle.token_generation(),
                    deadline_tick
                );
            }
            Err(e) => {
                crate::yarm_log!(
                    "IPC_REPLY_TIMEOUT_ARM_FAIL caller_tid={} err={:?}",
                    caller_tid,
                    e
                );
            }
        }
    }

    /// Stage 200C2B — oracle-gated NR7 reply-win RESERVE, taken BEFORE the winning
    /// reply's fallible caller copy/delivery. It takes only REVERSIBLE holds: a
    /// `Reserved(Reply)` terminal claim and a `ClaimedByReply` deadline lease. No
    /// irreversible terminal completion, no permanent deadline disarm, and no user
    /// copy happens here — so if the subsequent caller copy faults the whole reply
    /// win rolls back exactly (terminal → `Open`, deadline → `Armed`, record stays
    /// `Available`, caller stays blocked). A strict no-op off the oracle, off the
    /// confined reply endpoint, or when timeout already won (then the frozen
    /// reply-authority check rejects the late reply). This is the ONLY NR7
    /// integration. `commit_reply_win_after_delivery` / `rollback_reply_win`
    /// resolve the reservation.
    #[cfg(feature = "ipc-reply-timeout-oracle-core")]
    pub(crate) fn reserve_reply_win_before_copy(
        &mut self,
        reply_cap: CapId,
    ) -> Option<ReplyWinLease> {
        if !crate::kernel::boot::x86_ipc_reply_timeout_oracle_enabled() {
            return None;
        }
        match self.try_reserve_reply_win_before_copy(reply_cap) {
            Ok(lease) => {
                // Stage 200C2C2C-R2B: the reply won the terminal. `token_lease` is the
                // SUBORDINATE deadline bookkeeping result and is deliberately reported
                // separately from the outcome — 0 is a normal, non-declining value.
                crate::yarm_log!(
                    "IPC_REPLY_WIN_RESERVE arch={} outcome=ok terminal=Reserved(Reply) token_lease={} result=ok",
                    crate::kernel::boot::REPLY_TIMEOUT_ARCH,
                    u32::from(lease.deadline_lease.is_some())
                );
                // Stage 200D-2B1B-i: in the ServerDies scenario the server never replies —
                // it exits. A reply that nevertheless RESERVED the terminal is a late reply
                // that was accepted, which is the inversion this literal names. Emitted from
                // the real reserve success, not from marker absence.
                #[cfg(feature = "ipc-reply-timeout-oracle-core")]
                if crate::kernel::boot::x86_ipc_reply_timeout_oracle_mode()
                    == crate::kernel::boot::IPC_REPLY_TIMEOUT_MODE_SERVER_DIES
                {
                    crate::yarm_log!(
                        "IPC_SERVER_DEATH_LATE_REPLY_ACCEPTED terminal=Reserved(Reply) expected=PeerDeath result=fail"
                    );
                }
                Some(lease)
            }
            // The two confinement outcomes are strict, SILENT no-ops: every ordinary NR7
            // in the system takes them, and they are not oracle events.
            Err(ReplyReserveDecline::RecordMissing) | Err(ReplyReserveDecline::RecordNotLive) => {
                None
            }
            Err(reason) => {
                crate::yarm_log!(
                    "IPC_REPLY_WIN_RESERVE arch={} outcome=decline reason={:?} result=ok",
                    crate::kernel::boot::REPLY_TIMEOUT_ARCH,
                    reason
                );
                None
            }
        }
    }

    /// Stage 200C2C2C-R2B — the reservation body, with the decline reason made EXPLICIT
    /// and typed. `ReplyReserveDecline` has no deadline-bookkeeping variant by
    /// construction: once the terminal claim succeeds this function cannot fail, so a
    /// deadline registration (present, absent, far, unreachable, re-armed, or already
    /// detached) can never decide reply eligibility.
    #[cfg(feature = "ipc-reply-timeout-oracle-core")]
    pub(crate) fn try_reserve_reply_win_before_copy(
        &mut self,
        reply_cap: CapId,
    ) -> Result<ReplyWinLease, ReplyReserveDecline> {
        use crate::kernel::terminal_ownership::TerminalClaimant;
        let (idx, generation) = self
            .reply_cap_record_index_generation(reply_cap)
            .ok_or(ReplyReserveDecline::RecordMissing)?;
        let reply_eidx = self.with_ipc_state(|ipc| match ipc.reply_caps.get(idx) {
            Some(Some(record)) => match record.reply_endpoint {
                CapObject::Endpoint { index, .. } => Some(index),
                _ => None,
            },
            _ => None,
        });
        if reply_eidx.map(crate::kernel::boot::ipc_reply_timeout_oracle_reply_endpoint_is)
            != Some(true)
        {
            return Err(ReplyReserveDecline::RecordNotLive);
        }
        let (caller_tid, caller_asid) = self
            .with_ipc_state(|ipc| {
                ipc.reply_caps
                    .get(idx)
                    .and_then(|s| s.as_ref())
                    .map(|r| (r.caller_tid.0, r.caller_asid))
            })
            .ok_or(ReplyReserveDecline::CallerIdentityMismatch)?;
        let brg = self
            .blocked_recv_generation_for(caller_tid, caller_asid)
            .unwrap_or(1);
        let identity = self
            .reply_terminal_identity(idx, generation, brg, Some(1))
            .ok_or(ReplyReserveDecline::EndpointGenerationMismatch)?;
        // (1) Owned reply source snapshot is the caller of this hook (handle_ipc_reply
        // has already snapshot the server payload). (2) Claim the terminal REVERSIBLY.
        // This is the SINGLE authority deciding reply eligibility — the LAST fallible
        // step of the reservation.
        let terminal_owner = self
            .try_claim_reply_terminal_slot(idx, TerminalClaimant::Reply, &identity)
            .ok_or(ReplyReserveDecline::TimeoutAlreadyClaimed)?;
        // (3) OPTIONALLY obtain REVERSIBLE ownership of the exact deadline registration — a lease,
        // NOT a permanent disarm — so a subsequent copy fault can restore it exactly.
        //
        // Stage 200C2C2C-R2B: this is SUBORDINATE BOOKKEEPING, never terminal authority. Reaching
        // this point means the reply already WON the terminal cell above, which is the single
        // authority: a competing timeout/cancellation claimant could only have won by making that
        // claim fail. Previously a token that could not be leased (missing, re-armed, far, or
        // already detached) caused this hook to RELEASE the terminal it legitimately owned and
        // decline — letting deadline-queue bookkeeping veto a valid reply. It no longer can.
        //
        // When the token cannot be leased we simply take no lease: we mutate no token (so a stale
        // or re-armed generation is never touched), and the reply keeps terminal ownership. Any
        // later timeout fire then loses at its own terminal claim, which is the correct authority.
        let lease = self
            .reply_timeout_token_for_caller(caller_tid, caller_asid)
            .and_then(|handle| {
                self.claim_deadline_reply_lease(&handle)
                    .map(|owner| (handle.token_index(), owner))
            });
        Ok(ReplyWinLease {
            record_index: idx,
            terminal_owner,
            deadline_lease: lease,
        })
    }

    /// Stage 200C2B — commit a reserved reply win AFTER the caller copy/delivery
    /// succeeded: complete the deadline lease (`ClaimedByReply → Completed`, the
    /// deadline is now permanently retired) and commit the terminal
    /// (`Reserved(Reply) → Completed(Reply)`). Both are non-fallible bookkeeping by
    /// the exact owner; the caller has already been delivered + enqueued by the
    /// frozen reply flow. Emits the reply-win marker.
    #[cfg(feature = "ipc-reply-timeout-oracle-core")]
    pub(crate) fn commit_reply_win_after_delivery(&mut self, lease: ReplyWinLease) {
        if let Some((token_index, owner)) = lease.deadline_lease {
            let _ = self.complete_deadline_reply_lease(token_index, &owner);
        }
        let _ = self.commit_reply_terminal_slot(lease.record_index, &lease.terminal_owner);
        crate::yarm_log!(
            "IPC_REPLY_BEATS_TIMEOUT_OK arch={} terminal=Reply reply_copies=1 deadline_disarmed=1 late_timeout_claims=0 caller_wakes=1 result=ok",
            crate::kernel::boot::REPLY_TIMEOUT_ARCH
        );
    }

    /// Stage 200C2B — roll a reserved reply win back after a retryable caller-copy
    /// fault: restore the deadline lease (`ClaimedByReply → Armed`, the exact
    /// registration is retryable again) and release the terminal
    /// (`Reserved(Reply) → Open`). The reply record was never consumed and the caller
    /// never woken, so a later timeout scan (or a retried reply) still sees a clean,
    /// claimable state.
    #[cfg(feature = "ipc-reply-timeout-oracle-core")]
    pub(crate) fn rollback_reply_win(&mut self, lease: ReplyWinLease) {
        if let Some((token_index, owner)) = lease.deadline_lease {
            let _ = self.restore_deadline_reply_lease(token_index, &owner);
        }
        let _ = self
            .release_reply_terminal_slot_if_retryable(lease.record_index, &lease.terminal_owner);
        crate::yarm_log!(
            "IPC_REPLY_WIN_ROLLBACK arch={} terminal=Open deadline=Armed reply_copies=0 caller_wakes=0 result=ok",
            crate::kernel::boot::REPLY_TIMEOUT_ARCH
        );
    }

    /// Resolve a reply cap in the current task's CNode to its `(record index,
    /// generation)`. `None` if the cap is absent or not a `Reply` object.
    #[cfg(feature = "ipc-reply-timeout-oracle-core")]
    pub(crate) fn reply_cap_record_index_generation(
        &self,
        reply_cap: CapId,
    ) -> Option<(usize, u64)> {
        let cnode = self.current_task_cnode()?;
        let cap = self.capability_for_cnode_local(cnode, reply_cap)?;
        match cap.object {
            CapObject::Reply { index, generation } => Some((index, generation)),
            _ => None,
        }
    }

    /// Find the present, `Available` reply record whose caller `{tid, asid}` and
    /// reply endpoint slot match — the record a blocked reply receive registers a
    /// deadline against. `None` when no unique match exists.
    pub(crate) fn find_reply_record_for_caller_endpoint(
        &self,
        caller: ReceiverWaiterIdentity,
        reply_eidx: usize,
    ) -> Option<(usize, u64)> {
        self.with_ipc_state(|ipc| {
            for idx in 0..super::MAX_REPLY_CAPS {
                let Some(Some(record)) = ipc.reply_caps.get(idx) else {
                    continue;
                };
                if record.reservation != super::ReplyRecordReservation::Available {
                    continue;
                }
                if record.caller_tid != caller.tid || record.caller_asid != caller.asid {
                    continue;
                }
                if let CapObject::Endpoint { index, .. } = record.reply_endpoint {
                    if index == reply_eidx {
                        return Some((idx, ipc.reply_cap_generations[idx]));
                    }
                }
            }
            None
        })
    }

    /// Stage 200C1/200C2A/200C2B — run the SINGLE reply-timeout completion body on a
    /// broad `&mut KernelState`. Callers already hold the broad lock (the in-lock timer
    /// scan; hosted tests enter it via `SharedKernel::with`). U1 deleted the obsolete
    /// `SharedKernel::run_reply_timeout_completion` wrapper, which had no production
    /// caller; this body is unchanged. It delegates to the arch-neutral generic transaction
    /// [`complete_reply_timeout_over`], the SAME body the Stage 200C2B OFF-LOCK drain
    /// runs through `OffLockReplyTimeout` — so there is exactly ONE completion
    /// transaction, and neither path holds the broad lock across a user copy.
    pub(crate) fn run_reply_timeout_completion_locked(
        &mut self,
        handle: &crate::kernel::deadline_token::DeadlineTokenHandle,
        now_tick: u64,
    ) -> crate::runtime::ReplyTimeoutOutcome {
        complete_reply_timeout_over(self, handle, now_tick)
    }

    /// Fill EVERY deadline-registration slot with a distinct synthetic
    /// registration so the next real `arm_deadline_token` observes a full store.
    #[cfg(test)]
    pub(crate) fn test_fill_deadline_store(&mut self) {
        use crate::kernel::deadline_token::DeadlineTokenIdentity;
        self.with_ipc_state_mut(|ipc| {
            for slot in 0..super::MAX_DEADLINE_TOKENS {
                let mut id = DeadlineTokenIdentity::ZERO;
                id.token_index = slot;
                id.token_generation = 1;
                // Distinct registration key per slot (out of the real record range).
                id.terminal_identity.reply_record_index = 10_000 + slot;
                id.terminal_identity.reply_record_generation = 1;
                let _ = ipc.reply_deadline_tokens[slot].arm(id);
            }
        });
    }

    /// Count of active (Armed / ClaimedForFire) deadline registrations (assertions).
    #[cfg(test)]
    pub(crate) fn active_deadline_registrations(&self) -> usize {
        self.with_ipc_state(|ipc| {
            ipc.reply_deadline_tokens
                .iter()
                .filter(|t| t.is_armed() || t.is_fire_claimed())
                .count()
        })
    }

    /// Deadline-token phase probes (Stage 200C2B assertions).
    #[cfg(test)]
    pub(crate) fn deadline_token_is_armed(&self, token_index: usize) -> bool {
        self.with_ipc_state(|ipc| {
            ipc.reply_deadline_tokens
                .get(token_index)
                .is_some_and(|t| t.is_armed())
        })
    }
    #[cfg(test)]
    pub(crate) fn deadline_token_is_completed(&self, token_index: usize) -> bool {
        self.with_ipc_state(|ipc| {
            ipc.reply_deadline_tokens
                .get(token_index)
                .is_some_and(|t| t.is_completed())
        })
    }
    #[cfg(test)]
    pub(crate) fn deadline_token_is_reply_leased(&self, token_index: usize) -> bool {
        self.with_ipc_state(|ipc| {
            ipc.reply_deadline_tokens
                .get(token_index)
                .is_some_and(|t| t.is_reply_leased())
        })
    }

    /// Read the reservation lifecycle of a reply-record slot (`None` when vacant).
    #[cfg(test)]
    pub(crate) fn reply_cap_record_reservation(
        &self,
        index: usize,
    ) -> Option<super::ReplyRecordReservation> {
        self.with_ipc_state(|ipc| {
            ipc.reply_caps
                .get(index)
                .and_then(|slot| slot.as_ref())
                .map(|record| record.reservation)
        })
    }

    /// The CURRENT generation of a reply-record slot (`None` when vacant). Stage 200D-2B1D1
    /// uses it to prove the ordinary path's reverse link names the record's own generation
    /// rather than a stale one.
    #[cfg(test)]
    pub(crate) fn reply_cap_record_generation_for_test(&self, index: usize) -> Option<u64> {
        self.with_ipc_state(|ipc| {
            ipc.reply_caps
                .get(index)
                .and_then(|slot| slot.as_ref())
                .map(|_| ipc.reply_cap_generations[index])
        })
    }

    /// Whether a `CapObject::Reply { index, generation }` currently resolves for
    /// invocation (i.e. `ipc_reply` would accept it): present, generation-matched,
    /// and `Available`. A `Reserved` record is NOT invokable.
    #[cfg(test)]
    pub(crate) fn direct_reply_record_is_invokable(&self, index: usize, generation: u64) -> bool {
        self.resolve_reply_index(CapObject::Reply { index, generation })
            .is_ok()
    }

    /// Read a reserved record's bound `{caller, replier}` identities + reply endpoint
    /// for identity-binding assertions.
    #[cfg(test)]
    pub(crate) fn direct_reply_record_identities(
        &self,
        index: usize,
    ) -> Option<(ReceiverWaiterIdentity, ReceiverWaiterIdentity, CapObject)> {
        self.with_ipc_state(|ipc| {
            ipc.reply_caps
                .get(index)
                .and_then(|slot| slot.as_ref())
                .map(|r| {
                    (
                        ReceiverWaiterIdentity::new(r.caller_tid, r.caller_asid),
                        ReceiverWaiterIdentity::new(
                            r.responder_tid.unwrap_or(ThreadId(0)),
                            r.replier_asid.unwrap_or(Asid(0)),
                        ),
                        r.reply_endpoint,
                    )
                })
        })
    }

    /// Remove `tid` from all IPC waiter slots.
    ///
    /// Must be called on task exit and death so a dead task cannot be found as
    /// a pending receiver, sender, or notification waiter.  The IPC timeout
    /// path (`process_ipc_timeout_deadlines`) performs the same clearance for
    /// timed-out tasks; this helper applies the same logic unconditionally.
    pub(crate) fn clear_ipc_waiters_for_tid(&mut self, tid: u64) {
        let tid_id = crate::kernel::ipc::ThreadId(tid);
        // Stage 198E3B2B2: the endpoint RECEIVE-waiter is cleared by the exiting task's COMPLETE
        // identity (tid + its captured ASID), so a sweep can never remove a replacement task's
        // waiter (a reused numeric TID always carries a different ASID). Task exit runs synchronously
        // under the global lock while this is still the task at `tid`, so its current ASID IS the one
        // it published with. NOTIF-WAITER1 clears the notification waiter by the same identity; the
        // sender waiters are removed by numeric TID through `sender_waiter`, which states why that
        // is the task-incarnation predicate (a TID names one TCB for the life of the system).
        let identity = ReceiverWaiterIdentity::new(tid_id, self.task_asid(tid).unwrap_or(Asid(0)));
        // U6/199C: a removed SENDER waiter may still own a transfer envelope (and, for a
        // shared-region transfer, one transient pin). Collect them under the rank-3 sweep and
        // settle each exactly once after the lock releases — sequential, never nested.
        let mut orphaned: [Option<(SenderWaiter, usize)>; MAX_ENDPOINT_SENDER_WAITERS] =
            [const { None }; MAX_ENDPOINT_SENDER_WAITERS];
        let mut orphaned_n = 0usize;
        self.with_ipc_state_mut(|ipc| {
            ipc.clear_endpoint_waiters_for_identity(identity);
            // IPC-SENDER-ID1: the task-scoped removal owner (numeric TID by proof — see
            // `sender_waiter`), compacting each queue it touches.
            orphaned_n = super::sender_waiter::remove_sender_waiters_for_task_locked(
                ipc,
                tid_id,
                &mut orphaned,
            );
            // NOTIF-WAITER1: the notification waiter too, by complete identity.
            ipc.clear_notification_waiters_for_identity(identity);
        });
        for slot in orphaned.iter().take(orphaned_n).flatten() {
            let _ = self.settle_blocked_sender_envelope(&slot.0, slot.1);
        }
    }

    /// Return the `waiter_cap_id` recorded in the global `ReplyCapRecord` at
    /// `reply_index`, or `None` if the slot is empty or the field is unset.
    #[cfg(test)]
    pub(crate) fn reply_cap_record_waiter_cap(&self, reply_index: usize) -> Option<CapId> {
        self.with_ipc_state(|ipc| {
            ipc.reply_caps
                .get(reply_index)
                .and_then(|slot| slot.as_ref())
                .and_then(|record| record.waiter_cap_id)
        })
    }

    /// Stage 199A2A: read the caller/replier INCARNATION ASIDs captured in the
    /// global `ReplyCapRecord` at `reply_index` (`None` if the slot is empty).
    #[cfg(test)]
    pub(crate) fn reply_cap_record_caller_asid(&self, reply_index: usize) -> Option<Asid> {
        self.with_ipc_state(|ipc| {
            ipc.reply_caps
                .get(reply_index)
                .and_then(|slot| slot.as_ref())
                .map(|record| record.caller_asid)
        })
    }

    #[cfg(test)]
    pub(crate) fn reply_cap_record_replier_asid(&self, reply_index: usize) -> Option<Asid> {
        self.with_ipc_state(|ipc| {
            ipc.reply_caps
                .get(reply_index)
                .and_then(|slot| slot.as_ref())
                .and_then(|record| record.replier_asid)
        })
    }

    /// Stage 199A2A test-only mutators: overwrite the captured incarnation ASIDs on a
    /// live record to simulate a numeric-TID-reused REPLACEMENT task holding the same
    /// slot under a DIFFERENT address space, so the authority/cleanup gates can be
    /// exercised without physically recycling a TID. Returns `true` if a live record
    /// was present at `reply_index`.
    #[cfg(test)]
    pub(crate) fn force_reply_cap_record_replier_asid(
        &mut self,
        reply_index: usize,
        asid: Option<Asid>,
    ) -> bool {
        self.with_ipc_state_mut(|ipc| {
            if let Some(Some(record)) = ipc.reply_caps.get_mut(reply_index) {
                record.replier_asid = asid;
                true
            } else {
                false
            }
        })
    }

    #[cfg(test)]
    pub(crate) fn force_reply_cap_record_caller_asid(
        &mut self,
        reply_index: usize,
        asid: Asid,
    ) -> bool {
        self.with_ipc_state_mut(|ipc| {
            if let Some(Some(record)) = ipc.reply_caps.get_mut(reply_index) {
                record.caller_asid = asid;
                true
            } else {
                false
            }
        })
    }

    /// Return whether the global `ReplyCapRecord` at `reply_index` is present.
    ///
    /// Stage 198D2A: used in production by the queued reply-cap materialize as the
    /// record-present half of the finalization revalidation (paired with the
    /// generation check in `capability_object_live`). Caller exit clears the record
    /// slot WITHOUT bumping the object generation, so this presence check is
    /// load-bearing across the queue interval.
    pub(crate) fn reply_cap_record_present(&self, reply_index: usize) -> bool {
        self.with_ipc_state(|ipc| {
            ipc.reply_caps
                .get(reply_index)
                .map(|slot| slot.is_some())
                .unwrap_or(false)
        })
    }

    /// Stage 198E3C1B rollback accessor: the number of live (allocated) endpoint slots. A leak-free
    /// provisioning rollback must leave this UNCHANGED versus the pre-attempt count.
    #[cfg(test)]
    pub(crate) fn live_endpoint_count_for_test(&self) -> usize {
        self.with_ipc_state(|ipc| ipc.endpoints.iter().flatten().count())
    }

    /// Count non-None endpoint_waiters slots for test assertions.
    #[cfg(test)]
    pub(crate) fn endpoint_waiter_count(&self, endpoint_idx: usize) -> usize {
        self.with_ipc_state(|ipc| {
            if ipc.endpoint_waiter_present(endpoint_idx) {
                1
            } else {
                0
            }
        })
    }

    /// Count non-None sender_waiter slots for a given endpoint for test assertions.
    #[cfg(test)]
    pub(crate) fn sender_waiter_count(&self, endpoint_idx: usize) -> usize {
        self.with_ipc_state(|ipc| {
            ipc.endpoint_sender_waiters
                .get(endpoint_idx)
                .map_or(0, |q| q.iter().filter(|s| s.is_some()).count())
        })
    }

    /// Count LIVE futex waiters that named `addr` (any key), for test assertions.
    #[cfg(test)]
    pub(crate) fn futex_waiter_count(&mut self, addr: usize) -> usize {
        self.with_task_futex_mut(|tcbs, table| {
            super::futex::live_futex_waiters_at_va_locked(tcbs.as_slice(), table, addr as u64)
        })
    }

    /// Count non-None notification_waiters slots for a given notification index.
    #[cfg(test)]
    pub(crate) fn notification_waiter_count(&self, notification_idx: usize) -> usize {
        self.with_ipc_state(|ipc| {
            if ipc
                .notification_waiters
                .get(notification_idx)
                .and_then(|w| *w)
                .is_some()
            {
                1
            } else {
                0
            }
        })
    }

    /// Return 1 if `tid` has a non-None `ipc_timeout_deadline`, else 0.
    #[cfg(test)]
    pub(crate) fn ipc_deadline_count_for_tid(&self, tid: u64) -> usize {
        self.with_tcbs(|tcbs| {
            tcbs.iter()
                .flatten()
                .find(|tcb| tcb.tid.0 == tid)
                .map_or(0, |tcb| {
                    if tcb.ipc_timeout_deadline.is_some() {
                        1
                    } else {
                        0
                    }
                })
        })
    }

    /// Count tasks blocked with WaitReason::Join(target_tid) for test assertions.
    #[cfg(test)]
    pub(crate) fn join_waiter_count(&self, target_tid: u64) -> usize {
        use crate::kernel::task::{TaskStatus, WaitReason};
        self.with_tcbs(|tcbs| {
            tcbs.iter()
                .flatten()
                .filter(|tcb| {
                    tcb.status
                        == TaskStatus::Blocked(WaitReason::Join(crate::kernel::ipc::ThreadId(
                            target_tid,
                        )))
                })
                .count()
        })
    }

    /// Return the number of pending cross-CPU work items queued for `cpu`.
    ///
    /// Returns 0 for an out-of-range `cpu` rather than propagating an error, so
    /// tests can call this unconditionally as a queue-depth probe.
    #[cfg(test)]
    pub(crate) fn cross_cpu_work_count_for_cpu(
        &self,
        cpu: crate::kernel::scheduler::CpuId,
    ) -> usize {
        self.with_ipc_state(|ipc| ipc.cross_cpu_work.pending_for_cpu(cpu).unwrap_or(0))
    }

    fn clear_ipc_timeout_for_tid(&mut self, tid: u64) -> Result<(), KernelError> {
        // Canonical 199E: a wake is a terminal outcome for this receive — a delivered reply, a
        // destroyed endpoint, a dead peer or an exit. Whatever caused it, the caller's reply
        // deadline is over, so its bounded-store slot is returned HERE, at the single in-lock
        // wake seam, rather than at each of the several delivery paths that reach it. Keyed on
        // the TCB's own handle, so it retires that registration and no other, exactly once.
        self.retire_reply_deadline_for_tid(tid);
        self.with_tcbs_mut(|tcbs| {
            let tcb = tcbs
                .iter_mut()
                .flatten()
                .find(|tcb| tcb.tid.0 == tid)
                .ok_or(KernelError::TaskMissing)?;
            tcb.ipc_timeout_deadline = None;
            tcb.ipc_timeout_fired = false;
            Ok::<_, KernelError>(())
        })
    }

    /// Read `ipc_timeout_fired` without consuming it (assertions).
    #[cfg(test)]
    pub(crate) fn ipc_timeout_fired_read(&self, tid: u64) -> bool {
        self.with_tcbs(|tcbs| {
            tcbs.iter()
                .flatten()
                .find(|t| t.tid.0 == tid)
                .is_some_and(|t| t.ipc_timeout_fired)
        })
    }

    pub(crate) fn consume_ipc_timeout_fired_for_tid(
        &mut self,
        tid: u64,
    ) -> Result<bool, KernelError> {
        self.with_tcbs_mut(|tcbs| {
            let tcb = tcbs
                .iter_mut()
                .flatten()
                .find(|tcb| tcb.tid.0 == tid)
                .ok_or(KernelError::TaskMissing)?;
            let fired = tcb.ipc_timeout_fired;
            tcb.ipc_timeout_fired = false;
            Ok::<_, KernelError>(fired)
        })
        .inspect(|fired| {
            // Canonical 199E: THE delivery point for a receive timeout. If an off-lock settle
            // armed the class-retirement seal, this is where it becomes true — a resumed
            // receiver has now consumed the exact `TimedOut` fact it published. Arming alone
            // never emits, so a committed-but-undelivered timeout cannot claim the class retired.
            if *fired {
                crate::kernel::boot::maybe_emit_recv_timeout_class_retired();
            }
        })
    }

    fn enqueue_sender_waiter(
        &mut self,
        endpoint_idx: usize,
        waiter: SenderWaiter,
    ) -> Result<(), KernelError> {
        let waiter_tid = waiter.tid.0;
        self.with_ipc_state_mut(|ipc| {
            // Defence-in-depth: verify endpoint still exists.
            ipc.endpoints
                .get(endpoint_idx)
                .and_then(Option::as_ref)
                .ok_or(KernelError::WrongObject)?;
            let queue = &mut ipc.endpoint_sender_waiters[endpoint_idx];
            if let Some(slot) = queue[..MAX_ENDPOINT_SENDER_WAITERS]
                .iter_mut()
                .find(|s| s.is_none())
            {
                *slot = Some(waiter);
                // Stage 163 (sub-knob-gated, no-op otherwise): the sender is now a
                // real waiter on this endpoint. If this is the proof loopback E1,
                // push the deterministic waiter-present signal into the proof
                // coordination endpoint E2 WITHIN this same `ipc_state_lock`
                // critical section, so init (which non-blocking-polls E2) drains E1
                // only after the sender is provably blocked — race-free on SMP.
                // No scheduler/cap/user-copy work here (init polls; no wake needed),
                // so no lock-order hazard.
                if let Some(e2_idx) = super::proof_sender_wake_coordination_target(endpoint_idx) {
                    super::proof_sender_wake_push_coordination_locked(ipc, e2_idx, waiter_tid);
                    crate::yarm_log!(
                        "IPC_RECV_PROOF_SENDER_WAKE_WAITER_PRESENT endpoint={} tid={}",
                        endpoint_idx,
                        waiter_tid
                    );
                }
                return Ok(());
            }
            Err(KernelError::EndpointQueueFull)
        })
    }

    fn resolve_send_cap_task_local(&self, send_cap: CapId) -> Result<Capability, KernelError> {
        let cnode = self.current_task_cnode().ok_or(KernelError::TaskMissing)?;
        self.capability_for_cnode_local(cnode, send_cap)
            .ok_or(KernelError::InvalidCapability)
    }

    fn resolve_recv_cap_task_local(&self, recv_cap: CapId) -> Result<Capability, KernelError> {
        let cnode = self.current_task_cnode().ok_or(KernelError::TaskMissing)?;
        self.capability_for_cnode_local(cnode, recv_cap)
            .ok_or(KernelError::InvalidCapability)
    }

    fn mint_capability_for_active_cnode(
        &mut self,
        capability: Capability,
    ) -> Result<CapId, KernelError> {
        let cnode = self.current_task_cnode().ok_or(KernelError::TaskMissing)?;
        self.mint_capability_in_cnode(cnode, capability)
    }

    /// D-NEXT-1 PR-A Phase A — scheduler domain, rank 1: make the
    /// block-current-task scheduling decision. Acquires and releases only
    /// the scheduler's embedded lock (`block_current_cpu` →
    /// `scheduler_state()`), the same field `SharedKernel::
    /// with_scheduler_split_mut` (§6.6) guards — never the task or ipc lock.
    fn recv_block_phase_a_scheduler(
        &mut self,
        endpoint_idx: usize,
        recv_cap: CapId,
    ) -> Result<RecvBlockPhasePlan, KernelError> {
        crate::yarm_log!(
            "D2_RECV_WAITER_SPLIT_BEGIN endpoint={} recv_cap={}",
            endpoint_idx,
            recv_cap.0
        );
        let blocked_tid = self.block_current_cpu().ok_or(KernelError::TaskMissing)?;
        crate::yarm_log!("SCHED_BLOCK tid={}", blocked_tid);
        // Stage 198E3B2B2: capture the receiver's ASID now (task rank 2, no lock held) so the ipc
        // publish (rank 3) stores the COMPLETE generation-bearing waiter identity. An address-space-
        // less task (kernel/test context) falls back to Asid(0) — such tasks are not the numeric-TID
        // reuse surface (real user receivers always carry a distinct ASID).
        let receiver_asid = self.task_asid(blocked_tid).unwrap_or(Asid(0));
        Ok(RecvBlockPhasePlan {
            blocked_tid: ThreadId(blocked_tid),
            endpoint_idx,
            recv_cap,
            receiver_asid,
            // Phase B mints the real generation; 0 is never published.
            wait_generation: 0,
        })
    }

    /// D-NEXT-1 PR-A Phase B — task/TCB domain, rank 2: transition the
    /// blocked thread's TCB to `Blocked(EndpointReceive)` and stage the
    /// deadline. Acquires and releases only the task lock (`with_tcbs_mut`),
    /// the same field `SharedKernel::with_task_tcbs_split_mut` (§6.6)
    /// guards — never the scheduler or ipc lock. Entered strictly after
    /// Phase A has released the scheduler lock (rank 1 → rank 2, never
    /// reversed).
    fn recv_block_phase_b_task(
        &mut self,
        plan: RecvBlockPhasePlan,
        deadline: Option<u64>,
    ) -> Result<RecvBlockPhasePlan, KernelError> {
        // Stage 199D-WA3C1: mint the FRESH blocked-recv generation here, under task rank 2, in
        // the same acquisition that marks the task Blocked — so a task cannot be Blocked for a
        // receive whose generation was never advanced.
        //
        // CHECKED advancement: wrapping back to an earlier generation would let a stale record
        // compare equal to a newer one, which is exactly the confusion the generation exists to
        // prevent. On exhaustion this fails closed and the caller unwinds the block.
        let wait_generation = self.with_tcbs_mut(|tcbs| {
            let tcb = tcbs
                .iter_mut()
                .flatten()
                .find(|tcb| tcb.tid.0 == plan.blocked_tid.0)
                .ok_or(KernelError::TaskMissing)?;
            let next = tcb
                .blocked_recv_generation
                .checked_add(1)
                .ok_or(KernelError::WouldBlock)?;
            tcb.blocked_recv_generation = next;
            tcb.status = TaskStatus::Blocked(WaitReason::EndpointReceive(plan.recv_cap));
            tcb.ipc_timeout_deadline = deadline;
            tcb.ipc_timeout_fired = false;
            Ok::<_, KernelError>(next)
        })?;
        crate::yarm_log!(
            "D2_RECV_WAITER_TASK_BLOCKED tid={} wait_gen={}",
            plan.blocked_tid.0,
            wait_generation
        );
        Ok(RecvBlockPhasePlan {
            wait_generation,
            ..plan
        })
    }

    /// D-NEXT-1 PR-A Phase C — ipc domain, rank 3: atomically recheck the
    /// endpoint queue and publish the waiter under `ipc_state_lock`, via the
    /// unchanged Stage 106 live primitive. Entered strictly after Phase B
    /// has released the task lock (rank 2 → rank 3, never reversed). On
    /// `QueueNonEmpty` the caller drives the no-lost-wakeup unwind back
    /// through ranks 2 and 1 (`recv_block_unwind_race`).
    fn recv_block_phase_c_ipc_publish(
        &mut self,
        plan: RecvBlockPhasePlan,
    ) -> crate::kernel::recv_waiter_split::PublishWaiterOutcome {
        let outcome = self.publish_recv_waiter_live(
            plan.endpoint_idx,
            EndpointWaiterRecord::new(
                ReceiverWaiterIdentity::new(plan.blocked_tid, plan.receiver_asid),
                plan.wait_generation,
            ),
            plan.recv_cap,
        );
        if matches!(
            outcome,
            crate::kernel::recv_waiter_split::PublishWaiterOutcome::Published
        ) {
            crate::yarm_log!("D2_RECV_WAITER_PUBLISHED tid={}", plan.blocked_tid.0);
        }
        outcome
    }

    /// D-NEXT-1 PR-A: no-lost-wakeup unwind for the Phase C `QueueNonEmpty`
    /// race — a sender enqueued between the caller's Phase-1 empty dequeue
    /// and the Phase C publish. Unreachable under the serialized global
    /// lock (Phase A/B/C run in the same `&mut KernelState` borrow today);
    /// REQUIRED for correctness once a future pass genuinely exits the
    /// global lock for this path (see the module-level deferral note above
    /// `block_current_on_receive_with_deadline`). Reverses Phase B (task →
    /// Runnable, rank 2) then re-enters the scheduler (rank 1) to
    /// redispatch — byte-identical to the Stage 106 unwind, only extracted
    /// into a named call boundary.
    fn recv_block_unwind_race(
        &mut self,
        plan: RecvBlockPhasePlan,
    ) -> Result<ThreadId, KernelError> {
        crate::yarm_log!(
            "D2_PUBLISH_RACE_UNWIND endpoint={} tid={}",
            plan.endpoint_idx,
            plan.blocked_tid.0
        );
        crate::yarm_log!("D2_RECV_WAITER_RACE_UNWIND tid={}", plan.blocked_tid.0);
        self.note_d2_publish_race_unwind();
        self.wake_tid_to_runnable(plan.blocked_tid)?;
        if crate::kernel::boot::d2_recv_genuine_enabled() {
            // Stage 168 (D2-GENUINE-RECV): no-lost-wakeup rollback — Phase B was
            // reversed (task → Runnable) and the scheduler re-entered before the
            // redispatch below.
            crate::yarm_log!("D2_RECV_GENUINE_ROLLBACK_OK tid={}", plan.blocked_tid.0);
        }
        let _ = self.dispatch_next_task()?;
        Ok(plan.blocked_tid)
    }

    /// VALIDATION: D2_LIVE_SPLIT (Stage 106 / Pass 3; phase-named Stage 111)
    ///
    /// D-NEXT-1 PR-A note (Stage 111): this orchestrator now calls three
    /// named, rank-ordered phase functions (`recv_block_phase_a_scheduler`
    /// rank 1 → `recv_block_phase_b_task` rank 2 →
    /// `recv_block_phase_c_ipc_publish` rank 3) instead of inlining the
    /// scheduler/task/ipc steps. Each phase still acquires its domain lock
    /// through the existing `KernelState` alias method (`block_current_cpu`
    /// / `with_tcbs_mut` / `publish_recv_waiter_live`) rather than through
    /// `SharedKernel::with_scheduler_split_mut` /
    /// `with_task_tcbs_split_mut` (§6.6) directly: those seams derive their
    /// pointer via `self.state.data_ptr()` on `SharedKernel`, and this
    /// method runs nested inside an already-held `&mut KernelState` borrow
    /// (`SharedKernel::with`/`with_cpu`) reached from the trap dispatcher —
    /// calling back into a sibling raw-pointer projection of the *same*
    /// backing storage while that exclusive borrow is alive would alias it,
    /// and would not actually shrink the global-lock hold time since the
    /// outer borrow remains live for the whole call. Genuinely exiting the
    /// global lock for this path requires relocating the IpcRecv-block
    /// entry point to before `SharedKernel::with_cpu` in trap dispatch —
    /// mirroring `SharedKernel::try_split_ipc_recv_queued_plain_into_frame`,
    /// the existing non-blocking split precedent — which is deferred to a
    /// follow-on PR (see `doc/KERNEL_UNLOCKING.md` §D-NEXT-1 PR-A). The
    /// `M2_SEAM_HELPER_ONLY` fence for the scheduler/task seams is therefore
    /// kept as-is; behavior, lock order, and the no-lost-wakeup contract are
    /// byte-identical to Stage 106.
    fn block_current_on_receive_with_deadline(
        &mut self,
        endpoint_idx: usize,
        recv_cap: CapId,
        deadline: Option<u64>,
    ) -> Result<ThreadId, KernelError> {
        // Phase order: scheduler (rank 1) → task/TCB (rank 2) → ipc (rank
        // 3) → dispatch. Sequential acquire/release, never nested — each
        // phase function below acquires and releases its own domain lock
        // before the next phase begins. Because the TCB is Blocked (Phase
        // B) BEFORE the publish becomes visible (Phase C), any sender that
        // observes the published waiter also observes a Blocked TCB — wake
        // cannot be lost on that edge (audit doc §15.2 / §18).
        // Phase A (scheduler rank 1) → Phase B (task rank 2): block + Blocked TCB.
        let plan = self.recv_block_phase_a_scheduler(endpoint_idx, recv_cap)?;
        let plan = self.recv_block_phase_b_task(plan, deadline)?;
        if crate::kernel::boot::d2_recv_genuine_enabled() {
            // Stage 168 (D2-GENUINE-RECV): scheduler+task phases complete.
            crate::yarm_log!(
                "D2_RECV_GENUINE_PHASE_TASK_BLOCK tid={}",
                plan.blocked_tid.0
            );
        }
        // Phase C (ipc rank 3): publish waiter, with the no-lost-wakeup unwind.
        match self.recv_block_phase_c_ipc_publish(plan) {
            crate::kernel::recv_waiter_split::PublishWaiterOutcome::Published => {}
            crate::kernel::recv_waiter_split::PublishWaiterOutcome::QueueNonEmpty => {
                return self.recv_block_unwind_race(plan);
            }
            // Stage 199D-WA3C2 — THE ONE OWNER of the ownership-busy policy, for both routes.
            //
            // An in-flight direct transaction still holds this endpoint's previous receive
            // incarnation. Nothing was published, so reversing ranks 2 and 1 restores the exact
            // pre-block state; the receiver then observes `WouldBlock` and retries. It is
            // deliberately NOT the `QueueNonEmpty` answer: that one means "a message is waiting,
            // dequeue it now", and here the queue is empty — returning it would send the recv
            // loop back for a dequeue that finds nothing and re-blocks into the same claim.
            //
            // The window is bounded by the OWNER's settle, which happens on that transaction's
            // own commit or rollback and never depends on this receiver making progress, so the
            // retry cannot livelock against itself.
            crate::kernel::recv_waiter_split::PublishWaiterOutcome::WaiterOwnershipBusy => {
                crate::yarm_log!(
                    "D2_RECV_WAITER_BUSY_UNWIND endpoint={} tid={}",
                    plan.endpoint_idx,
                    plan.blocked_tid.0
                );
                self.wake_tid_to_runnable(plan.blocked_tid)?;
                let _ = self.dispatch_next_task()?;
                return Err(KernelError::WouldBlock);
            }
            // IPC-DISPLACE1 — a REFUSED publication, unwound exactly like the busy arm above:
            // nothing was published, so reversing ranks 2 (Runnable, deadline cleared) and 1
            // (re-placed, redispatched) restores the pre-block state. `ReceiverAlreadyWaiting`
            // means another live receiver holds this endpoint; it answers `QueueFull`
            // (`EndpointQueueFull`), never `WouldBlock`, which user-rt reads as "no message" and
            // would retry into the same refusal. `InvalidEndpoint` is defensively unreachable
            // (`resolve_endpoint_index` validated the index) and keeps its `WrongObject` answer,
            // now also with the unwind it used to skip.
            outcome @ (crate::kernel::recv_waiter_split::PublishWaiterOutcome::ReceiverAlreadyWaiting
            | crate::kernel::recv_waiter_split::PublishWaiterOutcome::InvalidEndpoint) => {
                let already_waiting = matches!(
                    outcome,
                    crate::kernel::recv_waiter_split::PublishWaiterOutcome::ReceiverAlreadyWaiting
                );
                crate::yarm_log!(
                    "D2_RECV_WAITER_REFUSED_UNWIND endpoint={} tid={} reason={}",
                    plan.endpoint_idx,
                    plan.blocked_tid.0,
                    if already_waiting {
                        "receiver_already_waiting"
                    } else {
                        "invalid_endpoint"
                    }
                );
                self.wake_tid_to_runnable(plan.blocked_tid)?;
                let _ = self.dispatch_next_task()?;
                return Err(if already_waiting {
                    KernelError::EndpointQueueFull
                } else {
                    KernelError::WrongObject
                });
            }
        }
        crate::yarm_log!(
            "IPC_RECV_BLOCK_REGISTER endpoint={} tid={}",
            plan.endpoint_idx,
            plan.blocked_tid.0
        );
        // Stage 200C2A: the committed reply-receive block is now published (Blocked
        // TCB + deadline + waiter). Oracle-gated, this arms the terminal + registers
        // the reply-timeout token; a strict no-op off the oracle / off the confined
        // reply endpoint / with no finite deadline, so ordinary receives are unchanged.
        #[cfg(feature = "ipc-reply-timeout-oracle-core")]
        self.maybe_arm_reply_timeout_oracle(plan.blocked_tid.0, plan.endpoint_idx, deadline);
        // Canonical 199E: the PRODUCTION registration, ungated. A strict no-op unless the caller
        // supplied a finite timeout AND a live reply record is bound to this exact caller at
        // this exact reply endpoint, so an ordinary receive is untouched. On an oracle boot the
        // confined arm above has already registered and this refuses.
        self.arm_production_reply_deadline(plan.blocked_tid.0, plan.endpoint_idx, deadline);
        if crate::kernel::boot::d2_recv_genuine_enabled() {
            // Stage 168 (D2-GENUINE-RECV): ipc publish done; enter dispatch.
            crate::yarm_log!("D2_RECV_GENUINE_PHASE_IPC_LOCK tid={}", plan.blocked_tid.0);
            crate::yarm_log!("D2_RECV_GENUINE_PHASE_DISPATCH tid={}", plan.blocked_tid.0);
        }
        // Stage 168B (D2-GENUINE-RECV completion): defer the queue-advancing
        // dispatch OUT of the global KernelState lock. Phase A (`block_current`)
        // removed the recv task from `current`, so the dispatch that follows
        // genuinely advances the run queue — the case Stage 168A had to fall
        // back on (reason=switch_required). When eligible, record a per-CPU
        // deferral drained by the trap entry after the global guard drops and
        // SKIP the in-lock authoritative dispatch entirely; the trap-entry drain
        // runs the single authoritative `dispatch_next_on` under only the
        // scheduler seam and the arch thread-state restore via the hardened
        // D6-SWITCH-A path. Ineligible cases keep the in-lock dispatch fallback.
        // U4: the publication is architecture-neutral. `d2_recv_genuine_enabled()` is the
        // canonical `queue_advancing_dispatch_enabled()`, which admits x86_64, AArch64 and
        // RISC-V; each has a post-lock drain that consumes this deferral. The per-CPU
        // eligibility below (trap drainer active, single dispatching CPU) is unchanged.
        #[cfg(any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64"
        ))]
        if crate::kernel::boot::d2_recv_genuine_enabled()
            && !crate::kernel::boot::d6_controlled_switch_proof_enabled()
            && !crate::kernel::boot::d6_switch_a_enabled()
        {
            let cpu_idx = self.current_cpu().0 as usize;
            let trap_path = cpu_idx < crate::kernel::scheduler::MAX_CPUS
                && crate::kernel::boot::GLOBAL_LOCK_DROP_TRAP_PATH_ACTIVE[cpu_idx]
                    .load(core::sync::atomic::Ordering::Relaxed);
            // Stage 183.6: single-DISPATCHER predicate — wake-only APs run no
            // dispatcher, so the accepted out-of-lock recv dispatch stays live
            // under real SMP (online>1) with no in-lock multi_cpu fallback.
            let single_cpu = self.dispatching_cpu_count() <= 1;
            let already = crate::kernel::boot::d2_recv_dispatch_is_deferred(cpu_idx);
            if trap_path
                && single_cpu
                && !already
                && crate::kernel::boot::d2_recv_dispatch_try_defer(cpu_idx, plan.blocked_tid.0)
            {
                crate::yarm_log!(
                    "D2_RECV_GENUINE_DISPATCH_DEFERRED tid={} cpu={}",
                    plan.blocked_tid.0,
                    cpu_idx
                );
                crate::yarm_log!(
                    "D2_RECV_GENUINE_NO_INLOCK_DISPATCH tid={}",
                    plan.blocked_tid.0
                );
                // The out-of-lock trap-entry drain performs the authoritative
                // queue-advancing dispatch; do NOT dispatch in-lock here.
                return Ok(plan.blocked_tid);
            }
            let reason = if !trap_path {
                "no_trap_drainer"
            } else if !single_cpu {
                "multi_cpu"
            } else {
                "already_deferred"
            };
            crate::yarm_log!(
                "D2_RECV_GENUINE_FALLBACK reason={} tid={}",
                reason,
                plan.blocked_tid.0
            );
        }
        // Stage 199D (AARCH64 BLOCKER 3): publish the typed, generation-bearing post-lock
        // dispatch work item for the NR6 direction.
        //
        // THIS is the exact point the classification names: Phase A removed the caller from
        // `current`, Phase B committed it to `Blocked(EndpointReceive(reply_cap))`, and Phase C
        // published its waiter. The caller has genuinely left `current` AND committed to its
        // canonical reply-blocked state — the run queue now needs advancing, and until it is
        // advanced no task is running on this CPU. Publishing anywhere earlier would name a
        // block that had not happened yet.
        //
        // NR7 is the other direction and is absent here BY CONSTRUCTION: a reply never reaches
        // this commit (the replying server stays `current`), and `direct_dispatch::try_publish`
        // independently refuses `IpcReply` so the contract cannot be violated even by mistake.
        //
        // Confinement: `offlock_authoritative_dispatch_enabled()` resolves to the armed
        // proof/oracle gate (since WA1-GATE production is `false` everywhere), so an ordinary boot
        // publishes nothing and reaches the unchanged in-lock `dispatch_next_task()` below.
        // Declining publication is always safe for exactly that reason.
        #[cfg(target_arch = "aarch64")]
        if crate::kernel::boot::offlock_authoritative_dispatch_enabled() {
            let cpu = self.current_cpu();
            let cpu_idx = cpu.0 as usize;
            let trap_path = cpu_idx < crate::kernel::scheduler::MAX_CPUS
                && crate::kernel::boot::GLOBAL_LOCK_DROP_TRAP_PATH_ACTIVE[cpu_idx]
                    .load(core::sync::atomic::Ordering::Relaxed);
            // Single-DISPATCHER, exactly as the x86_64 sibling above: the out-of-lock dequeue
            // is the accepted slice only while one CPU dispatches user tasks.
            let single_cpu = self.dispatching_cpu_count() <= 1;
            if trap_path && single_cpu {
                // Open the dispatch lease HERE — bound to this exact `current`-clear, and to no
                // other. The lease is what makes the debt identifiable: a drain holding an item
                // whose lease is no longer this CPU's current one knows a later cycle already
                // owns settlement. It is opened only on the path that actually publishes, so
                // the lease counter and the debt cannot drift apart.
                //
                // (This replaces `tcb.blocked_recv_generation`, which is declared and read but
                // never incremented anywhere in the tree — always zero, and therefore incapable
                // of distinguishing one cycle from another.)
                let lease = crate::kernel::direct_dispatch::open_dispatch_lease(cpu);
                let work = crate::kernel::direct_dispatch::DirectDispatchWork {
                    outgoing_tid: plan.blocked_tid.0,
                    outgoing_asid: plan.receiver_asid.0,
                    lease,
                    cpu: cpu.0,
                    class: crate::kernel::direct_dispatch::DirectDispatchClass::IpcCall,
                };
                let published = crate::kernel::direct_dispatch::try_publish(work);
                if published == crate::kernel::direct_dispatch::PublishOutcome::Published {
                    crate::yarm_log!(
                        "AARCH64_DIRECT_DISPATCH_PUBLISHED tid={} asid={} lease={} cpu={} class=IpcCall",
                        work.outgoing_tid,
                        work.outgoing_asid,
                        work.lease,
                        cpu.0
                    );
                    // The out-of-lock trap-entry drain performs the single authoritative
                    // queue-advancing dispatch; do NOT dispatch in-lock here.
                    return Ok(plan.blocked_tid);
                }
                // Publication was declined (the slot is busy). The in-lock dispatch below
                // settles this cycle instead, and the lease we just opened supersedes any
                // older outstanding item — which is exactly the signal its drain needs to
                // know that its debt has been taken over.
                crate::yarm_log!(
                    "AARCH64_DIRECT_DISPATCH_FALLBACK reason=slot_busy tid={} lease={} observed={:?}",
                    plan.blocked_tid.0,
                    lease,
                    published
                );
            }
            if !trap_path || !single_cpu {
                crate::yarm_log!(
                    "AARCH64_DIRECT_DISPATCH_FALLBACK reason={} tid={}",
                    if !trap_path {
                        "no_trap_drainer"
                    } else {
                        "multi_cpu"
                    },
                    plan.blocked_tid.0
                );
            }
        }
        let _ = self.dispatch_next_task()?;
        Ok(plan.blocked_tid)
    }

    /// U6 §5/§6 — the SINGLE shared body of both blocking-send origins.
    ///
    /// Before U6 the two origins (`Synchronous` with no waiter, and `Buffered` whose queue is
    /// full) each open-coded the same three statements. They now share one body, which is what
    /// makes "both origins produce the same waiter, the same completion contract and the same
    /// deferral" a property of the code rather than of two copies staying in step.
    ///
    /// The route decides only where the commit happens:
    ///
    /// * `Legacy` — commit in-lock through `block_current_on_send_with_deadline` and return
    ///   `Err(WouldBlock)`, byte-identical to the pre-U6 behaviour;
    /// * `PublicationEligible` — if this send is eligible, mutate NOTHING and stash a
    ///   [`crate::kernel::dispatch_post_work::BlockingSendCommitSnapshot`] for the post-lock
    ///   drain, returning `PublicationPending`. Otherwise fall through to the legacy commit,
    ///   so ineligibility is always a routing decision and never a behaviour change.
    fn block_or_publish_send(
        &mut self,
        endpoint_idx: usize,
        send_cap: CapId,
        msg: Message,
        deadline: Option<u64>,
        route: BlockingSendRoute,
        origin: BlockingSendOrigin,
    ) -> Result<BlockingSendProducerOutcome, KernelError> {
        if route == BlockingSendRoute::PublicationEligible
            && let Some(snapshot) = self.blocking_send_publication_snapshot(
                endpoint_idx,
                send_cap,
                msg,
                deadline,
                origin,
            )
        {
            let cpu_idx = snapshot.cpu.0 as usize;
            // SAFETY: local-CPU trap path, interrupts disabled, no concurrent access —
            // identical discipline to every other producer of this stash.
            unsafe {
                crate::kernel::boot::DISPATCH_POST_WORK_STASH[cpu_idx].store(
                    crate::kernel::dispatch_post_work::DispatchPostWork::BlockingSendCommit(
                        snapshot,
                    ),
                );
            }
            self.with_ipc_state_mut(|ipc| {
                ipc.telemetry.blocked_sends = ipc.telemetry.blocked_sends.saturating_add(1);
            });
            crate::yarm_log!(
                "U6_BLOCKING_SEND_PUBLISHED origin={} endpoint={} cpu={} result=ok",
                origin.slug(),
                endpoint_idx,
                cpu_idx
            );
            return Ok(BlockingSendProducerOutcome::PublicationPending);
        }
        crate::yarm_log!(
            "U6_BLOCKING_SEND_INLOCK origin={} endpoint={}",
            origin.slug(),
            endpoint_idx
        );
        let _ = self.block_current_on_send_with_deadline(endpoint_idx, send_cap, msg, deadline)?;
        self.with_ipc_state_mut(|ipc| {
            ipc.telemetry.blocked_sends = ipc.telemetry.blocked_sends.saturating_add(1);
        });
        Ok(BlockingSendProducerOutcome::BlockedInLock)
    }

    /// U6 §5 — resolve the publication snapshot for this blocking send, or `None` when the send
    /// is not eligible and must take the in-lock route.
    ///
    /// Resolves coordinates only; it mutates nothing. Eligibility is deliberately narrow, and
    /// every exclusion routes to the unchanged in-lock commit rather than to a new behaviour:
    ///
    /// * the queue-advancing dispatch must be enabled and this must be a trap-path CPU with a
    ///   live post-lock drainer — otherwise nothing would ever run the transaction;
    /// * this CPU must be the only dispatcher, matching the U4 D2 deferral's own predicate;
    /// * the stash must be empty, so publication never displaces another handler's post-work;
    /// * the sender must have a bound ASID — without one there is no incarnation to name, and
    ///   the commit's `{tid, asid}` identity could not be formed;
    ///
    /// U6/199C: shared-region transfers are NO LONGER excluded. The refusal path settles the
    /// envelope and its single transient pin through a sequential rank-3 → rank-6 no-reclaim
    /// transaction (`SharedKernel::settle_blocked_send_envelope_split`), reusing the existing
    /// production `sr_release_pin_split` seam rather than adding a `with_memory_split_mut` call
    /// site, so the D3 fence (`doc/AI_AGENT_RULES.md §14.4`) is respected rather than bypassed.
    /// Every legal blocking-send class — plain, ordinary-cap and shared-region — now takes this
    /// path; only reply caps stay out, and they cannot block at all.
    fn blocking_send_publication_snapshot(
        &mut self,
        endpoint_idx: usize,
        send_cap: CapId,
        msg: Message,
        deadline: Option<u64>,
        origin: BlockingSendOrigin,
    ) -> Option<crate::kernel::dispatch_post_work::BlockingSendCommitSnapshot> {
        if !crate::kernel::boot::queue_advancing_dispatch_enabled() {
            return None;
        }
        let cpu = self.current_cpu();
        let cpu_idx = cpu.0 as usize;
        if cpu_idx >= crate::kernel::scheduler::MAX_CPUS {
            return None;
        }
        if !crate::kernel::boot::GLOBAL_LOCK_DROP_TRAP_PATH_ACTIVE[cpu_idx]
            .load(core::sync::atomic::Ordering::Relaxed)
        {
            return None;
        }
        // Same single-DISPATCHER predicate the U4 D2 deferral uses.
        if self.dispatching_cpu_count() > 1 {
            return None;
        }
        // A deferral already pending on this CPU means an earlier commit has not been drained;
        // never nest.
        if crate::kernel::boot::d2_send_dispatch_is_deferred(cpu_idx) {
            return None;
        }
        // SAFETY: local-CPU trap path, interrupts disabled — the same discipline as the store.
        if unsafe { crate::kernel::boot::DISPATCH_POST_WORK_STASH[cpu_idx].is_occupied() } {
            return None;
        }
        let sender_tid = self.current_tid()?;
        let sender_asid = self.task_asid(sender_tid)?;
        let endpoint_generation =
            self.with_ipc_state(|ipc| ipc.endpoint_generations.get(endpoint_idx).copied())?;
        // Reply caps are DIRECT-ONLY: materializing one needs a rank-4 mint followed by a
        // rank-3 waiter-cap record, the unsolved `reply_cap_ipc_rank_inversion`. U6 does not
        // become the first path to attempt that off-lock — a blocking reply-cap send takes the
        // unchanged in-lock route.
        if (msg.flags & Message::FLAG_REPLY_CAP) != 0 {
            return None;
        }
        let transfer_envelope = match msg.transferred_cap() {
            None => None,
            Some(handle) => {
                let shared = self.with_ipc_state(|ipc| {
                    let Ok(idx) = usize::try_from(handle.0 & 0xFFFF) else {
                        return None;
                    };
                    ipc.transfer_envelopes
                        .get(idx)
                        .and_then(|slot| slot.map(|e| (e.shared_region.is_some(), e.receiver_tid)))
                });
                // U6/199C: shared-region envelopes are carried like every other class. The
                // refusal settle releases the transient pin through the sequential rank-3 →
                // rank-6 no-reclaim transaction, so this class no longer needs an exclusion.
                // `None` means no live envelope for this handle — nothing to settle.
                shared.map(|(_shared_region, bound_receiver)| {
                    crate::kernel::dispatch_post_work::BlockingSendEnvelopeCleanup {
                        handle: handle.0,
                        endpoint_idx,
                        cleanup_tid: bound_receiver.unwrap_or(ThreadId(sender_tid)),
                    }
                })
            }
        };
        let _ = origin;
        Some(
            crate::kernel::dispatch_post_work::BlockingSendCommitSnapshot {
                cpu,
                sender_tid,
                sender_asid,
                endpoint_idx,
                endpoint_generation,
                send_cap,
                msg,
                deadline,
                transfer_envelope,
                // U9-IPC-RESIDUAL2 §3: the broad producer mints no reply authority of its own —
                // it excludes FLAG_REPLY_CAP messages a few lines above — so it owes none back.
                reply_authority: None,
                attempt: crate::kernel::dispatch_post_work::BlockingSendAttempt::Uncounted,
            },
        )
    }

    fn block_current_on_send_with_deadline(
        &mut self,
        endpoint_idx: usize,
        send_cap: CapId,
        msg: Message,
        deadline: Option<u64>,
    ) -> Result<ThreadId, KernelError> {
        // Phase A (scheduler rank 1) → Phase B (task rank 2): block + Blocked TCB.
        let blocked_tid = self.block_current_cpu().ok_or(KernelError::TaskMissing)?;
        crate::yarm_log!("SCHED_BLOCK tid={}", blocked_tid);
        // U6 §2/§7: Phase B also mints the blocking cycle's identity. The legacy in-lock route
        // and the off-lock transaction must produce the SAME waiter shape and the same
        // completion contract — a sender parked by either route is completed by the same
        // receiver-side and timeout-side publication points — so the generation is minted here
        // too, with the same `checked_add` refusal.
        let (blocked_asid, send_generation) = self.with_tcbs_mut(|tcbs| {
            let tcb = tcbs
                .iter_mut()
                .flatten()
                .find(|tcb| tcb.tid.0 == blocked_tid)
                .ok_or(KernelError::TaskMissing)?;
            let next_generation = tcb
                .blocked_send_generation
                .checked_add(1)
                .ok_or(KernelError::WouldBlock)?;
            tcb.status = TaskStatus::Blocked(WaitReason::EndpointSend(send_cap));
            tcb.ipc_timeout_deadline = deadline;
            tcb.ipc_timeout_fired = false;
            tcb.blocked_send_generation = next_generation;
            Ok::<_, KernelError>((tcb.asid, next_generation))
        })?;
        if crate::kernel::boot::d2_send_genuine_enabled() {
            crate::yarm_log!("D2_SEND_GENUINE_PHASE_TASK_BLOCK tid={}", blocked_tid);
        }
        #[cfg(test)]
        super::sender_waiter::send_arb_phase_hook::run_between_block_and_publish(self);
        // Phase C (ipc rank 3): publish the sender-waiter (its message rides with
        // it, so the receiver-side wake/handoff and the Stage 163P sender-wake
        // oracle are unchanged).
        //
        // SEND-TIMEOUT-ARB1: between Phase B and here no actor can end this cycle — every ending
        // needs its waiter — so the waiter is always published for a live cycle. If it cannot be
        // published, no waiter will ever exist and nothing else can end the cycle: this blocker
        // owns it, ends it with the refusal's own error, and puts the sender back to run.
        if let Err(err) = self.enqueue_sender_waiter(
            endpoint_idx,
            SenderWaiter {
                tid: ThreadId(blocked_tid),
                msg,
                asid: blocked_asid,
                send_generation,
            },
        ) {
            let target = crate::kernel::ipc::SenderWakeTarget {
                tid: ThreadId(blocked_tid),
                asid: blocked_asid,
                send_generation,
            };
            let result = crate::kernel::syscall::SyscallError::from(err).code() as u64;
            crate::yarm_log!(
                "SEND_ARB_PUBLICATION_REFUSED_UNWIND tid={} send_generation={} err={:?}",
                blocked_tid,
                send_generation,
                err
            );
            self.complete_and_wake_blocked_sender(target, result)?;
            let _ = self.dispatch_next_task()?;
            return Err(err);
        }
        if crate::kernel::boot::d2_send_genuine_enabled() {
            crate::yarm_log!("D2_SEND_GENUINE_PHASE_IPC_LOCK tid={}", blocked_tid);
            crate::yarm_log!("D2_SEND_GENUINE_PHASE_DISPATCH tid={}", blocked_tid);
        }
        // Stage 169 (D2-GENUINE-SEND): defer the queue-advancing dispatch OUT of
        // the global lock, exactly as Stage 168B did for recv. Phase A
        // (`block_current`) removed the sender from `current`, so the dispatch
        // that follows genuinely advances the run queue. When eligible, record a
        // per-CPU deferral drained by the trap entry after the global guard drops
        // and SKIP the in-lock authoritative dispatch entirely.
        // U4: architecture-neutral, exactly as the recv sibling above.
        #[cfg(any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64"
        ))]
        if crate::kernel::boot::d2_send_genuine_enabled()
            && !crate::kernel::boot::d6_controlled_switch_proof_enabled()
            && !crate::kernel::boot::d6_switch_a_enabled()
        {
            let cpu_idx = self.current_cpu().0 as usize;
            let trap_path = cpu_idx < crate::kernel::scheduler::MAX_CPUS
                && crate::kernel::boot::GLOBAL_LOCK_DROP_TRAP_PATH_ACTIVE[cpu_idx]
                    .load(core::sync::atomic::Ordering::Relaxed);
            // Stage 183.6: single-DISPATCHER predicate (see recv-side note).
            let single_cpu = self.dispatching_cpu_count() <= 1;
            let already = crate::kernel::boot::d2_send_dispatch_is_deferred(cpu_idx);
            if trap_path
                && single_cpu
                && !already
                && crate::kernel::boot::d2_send_dispatch_try_defer(cpu_idx, blocked_tid)
            {
                crate::yarm_log!(
                    "D2_SEND_GENUINE_DISPATCH_DEFERRED tid={} cpu={}",
                    blocked_tid,
                    cpu_idx
                );
                crate::yarm_log!("D2_SEND_GENUINE_NO_INLOCK_DISPATCH tid={}", blocked_tid);
                crate::yarm_log!("D2_SEND_GENUINE_BLOCKED_OK tid={}", blocked_tid);
                crate::yarm_log!("D2_SEND_GENUINE_DONE result=blocked tid={}", blocked_tid);
                // The out-of-lock trap-entry drain performs the authoritative
                // queue-advancing dispatch; do NOT dispatch in-lock here.
                return Ok(ThreadId(blocked_tid));
            }
            let reason = if !trap_path {
                "no_trap_drainer"
            } else if !single_cpu {
                "multi_cpu"
            } else {
                "already_deferred"
            };
            crate::yarm_log!(
                "D2_SEND_GENUINE_FALLBACK reason={} tid={}",
                reason,
                blocked_tid
            );
        }
        let _ = self.dispatch_next_task()?;
        Ok(ThreadId(blocked_tid))
    }

    pub(crate) fn wake_waiter_for_endpoint(
        &mut self,
        endpoint_idx: usize,
    ) -> Result<(), KernelError> {
        let waiter = self.with_ipc_state_mut(|ipc| ipc.take_endpoint_waiter(endpoint_idx));
        if let Some(waiter) = waiter {
            crate::yarm_log!("SCHED_WAKE tid={}", waiter.tid.0);
            self.wake_tid_to_runnable(waiter.tid)?;
        }
        Ok(())
    }

    /// 199G-C4 §3 — THE authoritative endpoint enqueue, over `&mut IpcSubsystem` (rank 3 only).
    ///
    /// This is the enqueue `ipc_send_routed` reaches when the conservative Stage-4E screen
    /// declines: unconditional, so a send queues behind existing sender-waiters exactly as
    /// before, and answering `false` — not an error — when the endpoint is full, because a full
    /// endpoint is the blocking origin rather than a failure. A missing endpoint IS an error,
    /// as it always was.
    ///
    /// The conservative screen and this are deliberately different questions with different
    /// answers; extracting this one is what lets an off-lock route reach the same conclusion the
    /// broad fallback reaches instead of stopping at the screen.
    /// U9-IPC-RESIDUAL1 §3 — **THE linearization point of NR 6's pre-lock queued lane**, rank 3.
    ///
    /// Re-asks the admission question and enqueues in the SAME acquisition. That pairing is the
    /// whole point: the pre-lock lane read the endpoint's waiter state earlier, without a lock
    /// held, so a receiver may have parked in between. Enqueueing unconditionally there would
    /// leave the message in the queue with the receiver asleep — a lost wakeup the broad path
    /// cannot suffer, because it holds one acquisition across both steps.
    ///
    /// Composed from the two owners that already decide these questions
    /// (`endpoint_send_admission_locked` and `ipc_endpoint_enqueue_authoritative_locked`), so it
    /// adds an ordering guarantee and no new policy.
    ///
    /// U9-IPC-RESIDUAL2 §3 — **and the exact endpoint INCARNATION is validated here too**, in
    /// this same acquisition, ahead of the admission question.
    ///
    /// Carrying the generation only as far as a log line was not a validation. Between the
    /// pre-lock preparation (which resolved the send capability, reserved a reply record, minted
    /// the caller's `Reply` cap and stashed an envelope against endpoint incarnation
    /// `expected_generation`) and this publication, the endpoint can be destroyed and its slot
    /// reallocated to an unrelated endpoint. `ipc.endpoints[idx]` would then be `Some` and the
    /// admission question would answer `NoWaiters` about the NEW endpoint — so the enqueue would
    /// publish this caller's request, carrying a live reply capability, into a queue belonging to
    /// somebody else entirely.
    ///
    /// Checking the generation earlier cannot fix that: any check outside this acquisition is a
    /// check of a value that may change before the enqueue. The comparison has to be a term of
    /// the same critical section that mutates, which is why it lives here and not at the call
    /// site — the same discipline `commit_blocking_send_split` applies to its own rank-3 section.
    pub(crate) fn enqueue_request_if_no_waiter_locked(
        ipc: &mut IpcSubsystem,
        endpoint_idx: usize,
        expected_generation: u64,
        msg: Message,
    ) -> super::QueuedRequestOutcome {
        // The incarnation term, FIRST: an admission answer about a different endpoint is not an
        // answer about this request at all.
        if ipc
            .endpoints
            .get(endpoint_idx)
            .and_then(Option::as_ref)
            .is_none()
        {
            return super::QueuedRequestOutcome::EndpointMissing;
        }
        let observed = ipc.endpoint_generations.get(endpoint_idx).copied();
        if observed != Some(expected_generation) {
            return super::QueuedRequestOutcome::EndpointIncarnationChanged {
                expected: expected_generation,
                observed,
            };
        }
        match Self::endpoint_send_admission_locked(ipc, endpoint_idx) {
            super::EndpointSendAdmission::NoWaiters => {}
            // Someone parked (or queued to send) since the pre-lock read: this send belongs to
            // another arm now, and NOTHING has been enqueued. The caller compensates and hands
            // the request to the owner of that arm.
            _ => return super::QueuedRequestOutcome::WaiterAppeared,
        }
        match Self::ipc_endpoint_enqueue_authoritative_locked(ipc, endpoint_idx, msg) {
            Ok(true) => super::QueuedRequestOutcome::Enqueued,
            Ok(false) => super::QueuedRequestOutcome::QueueFull,
            Err(_) => super::QueuedRequestOutcome::EndpointMissing,
        }
    }

    /// F3 — THE claim of one blocked receive (see [`super::ClaimedReceive`]). Rank 2 with rank 3
    /// nested: the endpoint's waiter record names the receive (`expected_tid`, and
    /// `expected_asid` when the caller knows the incarnation; `expected_generation` when the
    /// caller holds the endpoint incarnation), and the receive is taken only if its task is that
    /// incarnation, still `Blocked(EndpointReceive)`, at the record's wait generation, with its
    /// state still present. `None`: no such receive is claimable here — another delivery took it,
    /// it ended, or it is not this endpoint's — and NOTHING was consumed.
    ///
    /// VM-COPYOUT3A: nor is one beside a queued message. Its wake is on the way or owed, and a
    /// delivery now would pass the older message. The new one follows it onto the queue.
    pub(crate) fn claim_endpoint_receive_locked(
        tcbs: &mut [Option<crate::kernel::task::ThreadControlBlock>],
        ipc: &IpcSubsystem,
        endpoint_idx: usize,
        expected_generation: Option<u64>,
        expected_tid: u64,
        expected_asid: Option<crate::kernel::vm::Asid>,
        expected_wait_generation: Option<u64>,
    ) -> Option<super::ClaimedReceive> {
        use crate::kernel::task::{TaskStatus, WaitReason};
        if let Some(generation) = expected_generation
            && ipc.endpoint_generations.get(endpoint_idx).copied() != Some(generation)
        {
            return None;
        }
        let record = ipc.endpoint_waiter_record(endpoint_idx)?;
        // IPC-LEASE1: a claimant that carries authority for ONE receive (a direct transaction's
        // acknowledgement) names it, and a later receive by the same waiter is not it.
        if record.receiver.tid.0 != expected_tid
            || expected_asid.is_some_and(|asid| asid != record.receiver.asid)
            || expected_wait_generation.is_some_and(|g| g != record.wait_generation)
        {
            return None;
        }
        let tcb = tcbs.iter_mut().flatten().find(|t| {
            t.tid == record.receiver.tid
                && t.asid.unwrap_or(crate::kernel::vm::Asid(0)) == record.receiver.asid
        })?;
        let TaskStatus::Blocked(WaitReason::EndpointReceive(recv_cap)) = tcb.status else {
            return None;
        };
        if tcb.blocked_recv_generation != record.wait_generation {
            return None;
        }
        if ipc
            .endpoints
            .get(endpoint_idx)
            .and_then(Option::as_ref)
            .is_some_and(|ep| kernel_ref(ep).queued() > 0)
        {
            return None;
        }
        let state = tcb.blocked_recv_state.take()?;
        tcb.claimed_recv_generation = Some(record.wait_generation);
        Some(super::ClaimedReceive {
            tid: tcb.tid,
            asid: tcb.asid,
            wait_generation: record.wait_generation,
            recv_cap,
            state,
        })
    }

    /// F3 — is the receive this waiter record names CLAIMED by an in-flight delivery? Its task
    /// is still `Blocked(EndpointReceive)` at the record's wait generation, and that generation is
    /// the claimed one. That delivery completes the receive — result, waiter clear, wake — or
    /// returns it; nobody else may take the record or wake the task meanwhile.
    ///
    /// VM-COPYOUT3: a missing state says nothing. A register-only NR 2 sleeps without any, and a
    /// sender that took it for claimed left it asleep with the message in its queue.
    pub(crate) fn endpoint_receive_claimed_locked(
        tcbs: &[Option<crate::kernel::task::ThreadControlBlock>],
        record: &EndpointWaiterRecord,
    ) -> bool {
        use crate::kernel::task::{TaskStatus, WaitReason};
        tcbs.iter().flatten().any(|t| {
            t.tid == record.receiver.tid
                && t.asid.unwrap_or(crate::kernel::vm::Asid(0)) == record.receiver.asid
                && matches!(
                    t.status,
                    TaskStatus::Blocked(WaitReason::EndpointReceive(_))
                )
                && t.blocked_recv_generation == record.wait_generation
                && t.claimed_recv_generation == Some(record.wait_generation)
        })
    }

    /// F3 — return a claimed receive that was NOT delivered, only while it is still exactly that
    /// receive: the same incarnation, still `Blocked(EndpointReceive)` on the same capability, at
    /// the same wait generation, still claimed. Anything else — it ended, was woken,
    /// blocked again, or was claimed anew — leaves the TCB untouched. `true` iff restored.
    pub(crate) fn restore_claimed_receive_locked(
        tcbs: &mut [Option<crate::kernel::task::ThreadControlBlock>],
        claimed: &super::ClaimedReceive,
    ) -> bool {
        use crate::kernel::task::{TaskStatus, WaitReason};
        let Some(tcb) = tcbs
            .iter_mut()
            .flatten()
            .find(|t| t.tid == claimed.tid && t.asid == claimed.asid)
        else {
            return false;
        };
        let same_wait = matches!(
            tcb.status,
            TaskStatus::Blocked(WaitReason::EndpointReceive(cap)) if cap == claimed.recv_cap
        ) && tcb.blocked_recv_generation == claimed.wait_generation;
        // A direct delivery that has to undo its commit finds the claim ended by it.
        if !same_wait || tcb.blocked_recv_state.is_some() {
            return false;
        }
        tcb.claimed_recv_generation = None;
        tcb.blocked_recv_state = Some(claimed.state);
        true
    }

    /// VR1-F2 — **the settlement of NR 6's queued lane after `WaiterAppeared`**, decided with the
    /// receiver's task state (rank 2) and the endpoint (rank 3, nested: ascending order, as in
    /// `commit_blocking_send_split`) held together.
    ///
    /// # Why the lane cannot refuse here
    ///
    /// Before VR1-F2 the lane compensated and answered `WouldBlock` for every state but one (a
    /// recv-v2 blocked receiver). `IpcCall` has no such answer: the broad `ipc_send_routed`
    /// never refuses a buffered endpoint because a receiver is changing state — it delivers to a
    /// blocked recv-v2 receiver, otherwise enqueues (and wakes the waiter), and parks the sender
    /// when the queue is full. The user runtime returns the refusal to its caller, so a request
    /// that was never accepted read as a failed call, and a refused READ on a shared-cursor file
    /// left every later read of that client at the wrong offset (VFS-RING1 qual-1z Z2).
    ///
    /// The state the publication lost to is transient and owned by somebody else. Live, it was a
    /// receiver whose blocked receive another CPU's delivery had just CLAIMED — the producer
    /// takes `blocked_recv_state` at rank 2, and its executor clears the waiter record and wakes
    /// the receiver later, after the locks are dropped — or the same receiver a moment later,
    /// with the record already cleared.
    ///
    /// # The decision, in one section, so none of the inputs can move under it
    ///
    /// * incarnation first, exactly as the first publication validates it;
    /// * **older sender waiters** → `BehindSenders`: the request parks behind them (FIFO), the
    ///   park owning its envelope, capability and reply record;
    /// * otherwise the request is ENQUEUED (a refused enqueue is `QueueFull`, the blocking origin):
    ///   - **waiter gone** — nothing else to do: a receiver that publishes after this section
    ///     re-checks the queue in its own rank-3 publication and finds the request;
    ///   - **receiver not claimable** — the record is left alone: it belongs to the delivery
    ///     that claimed it (whose executor clears it and wakes the receiver), and waking it here
    ///     could let the receiver run before that delivery has published its result. The
    ///     receiver's next receive finds the request;
    ///   - **receiver blocked** (the exact receive the record names, unclaimed) — it is named to
    ///     the caller, which wakes it after release (`wake_waiter_for_endpoint_split`: told
    ///     `WouldBlock`, it receives again). No delivery can claim it meanwhile: the queue is not
    ///     empty (`claim_endpoint_receive_locked`).
    ///
    /// A receiver is only ever blocked on an empty queue, so the request becomes the head.
    pub(crate) fn settle_request_after_waiter_appeared_locked(
        tcbs: &[Option<crate::kernel::task::ThreadControlBlock>],
        ipc: &mut IpcSubsystem,
        endpoint_idx: usize,
        expected_generation: u64,
        msg: Message,
    ) -> super::WaiterAppearedSettlement {
        use super::{WaiterAppearedSettlement as S, WaiterAppearedState as F};
        if ipc
            .endpoints
            .get(endpoint_idx)
            .and_then(Option::as_ref)
            .is_none()
        {
            return S::EndpointMissing;
        }
        let observed = ipc.endpoint_generations.get(endpoint_idx).copied();
        if observed != Some(expected_generation) {
            return S::EndpointIncarnationChanged {
                expected: expected_generation,
                observed,
            };
        }
        let senders = ipc.endpoint_sender_waiters[endpoint_idx]
            .iter()
            .any(Option::is_some);
        let record = ipc.endpoint_waiter_record(endpoint_idx);
        // VM-COPYOUT3: whatever form that receive has. One that saved no recv-v2 state was passed
        // over here and slept on beside the message.
        let blocked_at =
            record.and_then(|r| super::queued_wake::unclaimed_receive_at_locked(tcbs, &r));
        let found = match (record, blocked_at) {
            (None, _) => F::WaiterGone,
            (Some(_), None) => F::ReceiverNotClaimable,
            (Some(_), Some(_)) => F::ReceiverBlocked,
        };

        // NEGATIVE CONTROL: the pre-repair policy, over the same live inputs.
        #[cfg(feature = "nc-nr6-waiter-refuse")]
        {
            let _ = (senders, msg);
            return match (found, record) {
                (F::ReceiverBlocked, Some(r)) if !senders => S::OriginalDeliver(r.receiver.tid),
                _ => S::OriginalRefuse(found),
            };
        }

        #[cfg(not(feature = "nc-nr6-waiter-refuse"))]
        {
            if senders {
                return S::BehindSenders;
            }
            match Self::ipc_endpoint_enqueue_authoritative_locked(ipc, endpoint_idx, msg) {
                Ok(true) => {}
                Ok(false) => return S::QueueFull { found },
                Err(_) => return S::EndpointMissing,
            }
            // VM-COPYOUT3A: its wait is ended by the wake of every queued message, all of it in one
            // step. Here only its result was written and its record taken; a deadline could still
            // end it, and the thread could sleep again before the rest of the wake came.
            let woken = record.filter(|_| blocked_at.is_some()).map(|r| r.receiver);
            S::Enqueued { found, woken }
        }
    }

    pub(crate) fn ipc_endpoint_enqueue_authoritative_locked(
        ipc: &mut IpcSubsystem,
        endpoint_idx: usize,
        msg: Message,
    ) -> Result<bool, KernelError> {
        let Some(endpoint_storage) = ipc.endpoints.get_mut(endpoint_idx).and_then(Option::as_mut)
        else {
            return Err(KernelError::WrongObject);
        };
        let endpoint = kernel_mut(endpoint_storage);
        Ok(endpoint.send(msg).is_ok())
    }

    /// VM-COPYOUT3 — can a message be delivered into this sleeping thread's memory? It saved what
    /// it asked for, in either form that has a destination: recv-v2, or NR 5 with registers.
    pub(crate) fn task_takes_delivery_locked(
        tcbs: &[Option<crate::kernel::task::ThreadControlBlock>],
        tid: u64,
    ) -> bool {
        tcbs.iter()
            .flatten()
            .find(|tcb| tcb.tid.0 == tid)
            .is_some_and(|tcb| tcb.blocked_recv_state.is_some() && tcb.asid.is_some())
    }

    /// 199G-C4 §3 — THE recv-v2 blocked-waiter question, over `&[Option<TCB>]` (rank 2 only).
    ///
    /// `ipc_send_routed` asks it three times in three spellings; it is one question — does this
    /// exact thread hold a saved blocked-receive state whose ABI variant is `RecvV2` — and the
    /// answer decides whether a send delivers directly or enqueues. An off-lock route that asked
    /// it differently would route the same send differently.
    #[must_use]
    pub(crate) fn task_is_recv_v2_blocked_locked(
        tcbs: &[Option<crate::kernel::task::ThreadControlBlock>],
        tid: u64,
    ) -> bool {
        tcbs.iter()
            .flatten()
            .find(|tcb| tcb.tid.0 == tid)
            .and_then(|tcb| tcb.blocked_recv_state.as_ref())
            .is_some_and(|state| state.recv_abi == RecvAbiVariant::RecvV2)
    }

    /// Enqueue `msg` into the endpoint at `endpoint_idx` and wake any waiter.
    ///
    /// This is the canonical "supervisor notify" pattern used by fault reporting,
    /// task-exit, transfer-revoke, and TLB-shootdown escalation.  It enforces the
    /// lock ordering:
    ///
    /// - Enqueue under `ipc_state_lock` (rank 3) so the message is visible before
    ///   the lock is released.
    /// - Wake the waiter **after** releasing `ipc_state_lock` — `wake_tid_to_runnable`
    ///   acquires `task_state_lock` (rank 2), which ranks below IPC (rank 3) and
    ///   must therefore not be acquired while the IPC lock is held.
    pub(crate) fn send_message_to_endpoint_and_wake(
        &mut self,
        endpoint_idx: usize,
        msg: crate::kernel::ipc::Message,
    ) -> Result<(), KernelError> {
        self.with_ipc_state_mut(|ipc| {
            let Some(ep_storage) = ipc.endpoints.get_mut(endpoint_idx).and_then(Option::as_mut)
            else {
                return Err(KernelError::WrongObject);
            };
            kernel_mut(ep_storage)
                .send(msg)
                .map_err(|_| KernelError::EndpointQueueFull)?;
            Ok(())
        })?;
        let _ = self.wake_waiter_for_endpoint(endpoint_idx);
        Ok(())
    }

    pub(crate) fn process_ipc_timeout_deadlines(
        &mut self,
        now_tick: u64,
    ) -> Result<usize, KernelError> {
        // Stage 171 (SCHED-TIMEOUT), Task F: bounded-stack chunked scan. The
        // historical MAX_TASKS-wide `Option<ThreadId>` scratch array (512 entries,
        // ~8 KiB) was allocated on EVERY timer-tick trap frame; this
        // processes expirations in fixed `TIMEOUT_SCAN_CHUNK` batches so the stack
        // frame is O(CHUNK) regardless of `MAX_TASKS`. Behavior-equivalent: returns
        // the TOTAL expired count, clears every waiter slot for each expired task,
        // and enqueues each expired task exactly once. Each expired task's deadline
        // is cleared in the pass that wakes it, so no task is selected twice across
        // passes (the loop terminates once a pass finds zero expirations).
        //
        // Rank order per batch: task (rank 2, mark Runnable + clear deadline) ->
        // ipc (rank 3, clear waiter slots) -> scheduler (rank 1, enqueue OUTSIDE
        // the task/ipc locks). Locks are acquired and released per phase, never
        // nested, so no lower-rank lock is ever taken while a higher-rank lock is
        // held.
        const TIMEOUT_SCAN_CHUNK: usize = 32;
        // U7 (canonical 199E) — BOTH retired classes are gone from this broad-lock scan.
        //
        // Neither a token-bearing REPLY-receive deadline nor a blocking-SEND deadline is
        // completed here any more. They are collected and settled by the production
        // arch-neutral pipeline at the post-lock area of every port's trap wrapper
        // (`SharedKernel::run_due_ipc_timeout_work` → `collect_due_ipc_timeout_work` →
        // `drain_reply_timeout_post_work` / `drain_send_timeout_post_work`), with the broad
        // `SpinLock<KernelState>` already dropped. Both are SKIPPED below, so what remains
        // here is exactly one class — the ORDINARY receive-timeout deadline — and its behavior
        // is byte-for-byte what it was.
        //
        // The skips are unconditional. Under Stage 200C2B the reply skip was gated on the
        // oracle feature, because without the feature nothing off-lock would have completed a
        // token-bearing deadline; the pipeline is production now, so gating the skip would
        // hand one class to two owners.
        let proof = crate::kernel::boot::sched_timeout_enabled();
        let mut total = 0usize;
        let mut scan_announced = false;
        loop {
            // `(tid, asid)` — `asid` is the timed-out task's captured ASID (Stage 198E3B2B2), so
            // the endpoint receive-waiter is cleared by COMPLETE identity, never numeric TID
            // alone. U7 (199E) dropped the `is_send` discriminant with the class: every entry
            // this scan can now select is an ORDINARY receive timeout.
            let mut expired: [Option<(ThreadId, Asid)>; TIMEOUT_SCAN_CHUNK] =
                [None; TIMEOUT_SCAN_CHUNK];
            let mut n = 0usize;
            // Phase 1 (task rank 2): mark up to CHUNK expired tasks Runnable.
            self.with_tcbs_mut(|tcbs| {
                for tcb in tcbs.iter_mut().flatten() {
                    if n >= TIMEOUT_SCAN_CHUNK {
                        break;
                    }
                    // Canonical 199E: this binding is retained deliberately. Every class the loop
                    // once compared now belongs to the off-lock pipeline and is skipped
                    // unconditionally below, which makes the comparison further down unreachable —
                    // so clippy reports the binding unused while rustc still resolves the use. The
                    // retired body is preserved verbatim rather than deleted, so the warning is
                    // ACCEPTED rather than silenced: removing the binding would require editing the
                    // preserved body, and an `_` prefix would not compile against that same use.
                    let Some(deadline) = tcb.ipc_timeout_deadline else {
                        continue;
                    };
                    // A token-bearing REPLY-receive deadline belongs to the off-lock reply
                    // pipeline (the shared terminal transaction), never to this loop.
                    if tcb.reply_timeout_token.is_some() {
                        continue;
                    }
                    // U7 §3B/§4: a blocking-SEND deadline belongs to the off-lock send
                    // pipeline. It is skipped here for the same reason and by the same rule —
                    // one class, one owner. The U6 `TimedOut` completion publication that used
                    // to live in this loop moved WITH the class to
                    // `SharedKernel::drain_send_timeout_post_work`, where it is published in
                    // the same rank-2 acquisition that makes the sender `Runnable`, so
                    // publish-before-wake still holds and the receiver/timeout race is still
                    // decided by whichever of the two claims the blocked sender first.
                    if matches!(tcb.status, TaskStatus::Blocked(WaitReason::EndpointSend(_))) {
                        continue;
                    }
                    // Canonical 199E — the LAST class leaves. The ordinary RECEIVE deadline is
                    // now collected by `SharedKernel::collect_due_ipc_timeout_work` and settled
                    // by `drain_recv_timeout_post_work`, off the broad lock, exactly as the
                    // reply and blocking-send classes already were. With it gone this scan owns
                    // NO timeout class at all: every remaining arm below is unreachable by
                    // construction and is kept only so the phase sequence, its markers and its
                    // rank order stay a single reviewable body rather than being deleted and
                    // re-derived elsewhere.
                    continue;
                    #[allow(unreachable_code)]
                    if !matches!(
                        tcb.status,
                        TaskStatus::Blocked(WaitReason::EndpointReceive(_))
                    ) {
                        continue;
                    }
                    if now_tick.wrapping_sub(deadline) > 0 || now_tick == deadline {
                        tcb.status = TaskStatus::Runnable;
                        tcb.ipc_timeout_deadline = None;
                        tcb.ipc_timeout_fired = true;
                        expired[n] = Some((tcb.tid, tcb.asid.unwrap_or(Asid(0))));
                        n += 1;
                    }
                }
                Ok::<_, KernelError>(())
            })?;
            if n == 0 {
                break;
            }
            if proof {
                if !scan_announced {
                    crate::yarm_log!("SCHED_TIMEOUT_SCAN_BEGIN now={}", now_tick);
                    scan_announced = true;
                }
                for entry in expired.iter().take(n).flatten() {
                    // U7 (199E): `kind` is now invariably `recv` — the blocking-SEND class is
                    // retired from this scan and reports through its own off-lock markers
                    // (`U7_SEND_TIMEOUT_SETTLED`). The field is kept so the phase sequence and
                    // its exactly-once EXPIRED == RUNQUEUE_ENQUEUE accounting are unchanged.
                    crate::yarm_log!("SCHED_TIMEOUT_EXPIRED tid={} kind=recv", entry.0.0);
                }
                crate::yarm_log!("SCHED_TIMEOUT_TASK_WAKE_BEGIN count={}", n);
            }
            // Phase 2 (ipc rank 3): remove every timed-out waiter from ALL waiter
            // structures, then re-check none of the batch tids remain (Task D).
            //
            // U6/199C: a removed SENDER waiter may still own a transfer envelope (and, for a
            // shared-region transfer, one `pin_refcount`). Nothing can consume it once the
            // waiter is gone, so each removed sender waiter is collected here and settled in
            // Phase 2b — AFTER this rank-3 section releases, so the settle's own domain
            // acquisitions are sequential rather than nested.
            let mut stranded_in_batch = false;
            let mut orphaned: [Option<(SenderWaiter, usize)>; TIMEOUT_SCAN_CHUNK] =
                [const { None }; TIMEOUT_SCAN_CHUNK];
            let mut orphaned_n = 0usize;
            self.with_ipc_state_mut(|ipc| {
                for entry in expired.iter().take(n).flatten() {
                    let tid = entry.0;
                    let identity = ReceiverWaiterIdentity::new(tid, entry.1);
                    // Endpoint receive-waiter: cleared by COMPLETE identity (never numeric TID alone).
                    ipc.clear_endpoint_waiters_for_identity(identity);
                    for (endpoint_idx, queue) in ipc.endpoint_sender_waiters.iter_mut().enumerate()
                    {
                        for slot in queue.iter_mut() {
                            if slot.as_ref().is_some_and(|w| w.tid == tid) {
                                if let Some(removed) = slot.take()
                                    && removed.msg.transferred_cap().is_some()
                                    && orphaned_n < TIMEOUT_SCAN_CHUNK
                                {
                                    orphaned[orphaned_n] = Some((removed, endpoint_idx));
                                    orphaned_n += 1;
                                }
                                *slot = None;
                            }
                        }
                    }
                    // NOTIF-WAITER1: the notification waiter by the same complete identity.
                    ipc.clear_notification_waiters_for_identity(identity);
                }
                // Task D re-check (single-lock, cheap): a stranded waiter would be a
                // batch tid still referenced after the clear — provably impossible
                // unless the clear loop has a bug.
                for entry in expired.iter().take(n).flatten() {
                    let tid = entry.0;
                    let identity = ReceiverWaiterIdentity::new(tid, entry.1);
                    let remains = ipc.any_endpoint_waiter_is(identity)
                        || ipc
                            .endpoint_sender_waiters
                            .iter()
                            .any(|q| q.iter().any(|s| s.as_ref().is_some_and(|w| w.tid == tid)))
                        || ipc.any_notification_waiter_is(identity);
                    if remains {
                        stranded_in_batch = true;
                    }
                }
            });
            if stranded_in_batch {
                crate::yarm_log!("SCHED_TIMEOUT_STRANDED_WAITER now={}", now_tick);
            }
            // Phase 2b (U6/199C, rank 3 released): settle the transfer envelope each removed
            // SENDER waiter still owned, exactly once. For a shared-region transfer this is also
            // where its single transient `pin_refcount` is released — no reclaim, no shootdown
            // (see `settle_blocked_sender_envelope`). Runs BEFORE Phase 3's enqueue, so the
            // sender never becomes runnable while its envelope is still half-owned.
            for slot in orphaned.iter().take(orphaned_n).flatten() {
                let _ = self.settle_blocked_sender_envelope(&slot.0, slot.1);
            }
            // Phase 3 (scheduler rank 1, OUTSIDE task/ipc locks): enqueue each once.
            for entry in expired.iter().take(n).flatten() {
                let _ = self.enqueue_task(entry.0.0)?;
                if proof {
                    crate::yarm_log!("SCHED_TIMEOUT_RUNQUEUE_ENQUEUE tid={}", entry.0.0);
                }
            }
            if proof {
                crate::yarm_log!("SCHED_TIMEOUT_TASK_WAKE_DONE count={}", n);
            }
            total += n;
        }
        if proof && total > 0 {
            crate::yarm_log!("SCHED_TIMEOUT_NO_STRANDED_WAITERS woken={}", total);
            crate::yarm_log!("SCHED_TIMEOUT_SCAN_DONE expired={}", total);
        }
        Ok(total)
    }

    /// Stage 171 (SCHED-TIMEOUT), Task E: the earliest pending IPC timeout
    /// deadline across all `Blocked(EndpointReceive|EndpointSend)` tasks, or
    /// `None` when no IPC timeout is armed. Read-only (task rank 2); used only by
    /// the diagnostic idle-entry markers (knob-gated + rate-limited), never on the
    /// hot path.
    pub(crate) fn sched_timeout_earliest_pending(&self) -> Option<u64> {
        self.with_tcbs(|tcbs| {
            let mut earliest: Option<u64> = None;
            for tcb in tcbs.iter().flatten() {
                let Some(deadline) = tcb.ipc_timeout_deadline else {
                    continue;
                };
                let blocked_ipc = matches!(
                    tcb.status,
                    TaskStatus::Blocked(WaitReason::EndpointReceive(_))
                        | TaskStatus::Blocked(WaitReason::EndpointSend(_))
                );
                if !blocked_ipc {
                    continue;
                }
                earliest = Some(match earliest {
                    Some(e) if e <= deadline => e,
                    _ => deadline,
                });
            }
            earliest
        })
    }

    pub(crate) fn resolve_endpoint_index(&self, object: CapObject) -> Result<usize, KernelError> {
        let limits = self.runtime_capacity_config();
        match object {
            CapObject::Endpoint { index, generation } => self.with_ipc_state(|ipc| {
                if index >= limits.max_endpoints {
                    return Err(KernelError::WrongObject);
                }
                if ipc.endpoints[index].is_none() {
                    return Err(KernelError::WrongObject);
                }
                if ipc.endpoint_generations[index] != generation {
                    return Err(KernelError::StaleCapability);
                }
                Ok(index)
            }),
            CapObject::Kernel
            | CapObject::AddressSpace { .. }
            | CapObject::IovaSpace { .. }
            | CapObject::MemoryObject { .. }
            | CapObject::DmaRegion { .. }
            | CapObject::Notification { .. }
            | CapObject::Reply { .. }
            | CapObject::Irq { .. } => Err(KernelError::WrongObject),
        }
    }

    /// Stage 4C/4D endpoint-domain split receive helper.
    ///
    /// Preconditions: the caller has already validated the receive capability and
    /// endpoint generation. This helper mutates only the selected buffered endpoint
    /// queue under `ipc_state_lock`.
    ///
    /// Stage 4C: no sender waiter — dequeue the plain message and return Received.
    ///
    /// Stage 4D: plain sender waiter at queue head — two-phase refill:
    ///   Phase 1 (here): dequeue receiver message, dequeue first sender waiter,
    ///   enqueue sender's message into the newly-freed slot.
    ///   Phase 2 (caller, outside lock): wake sender via apply_split_sender_wake_plan.
    ///   Returns ReceivedWithSenderWake so the caller can apply the wake plan outside
    ///   any lock.
    ///
    /// Falls back (Ineligible) for every case that requires scheduler/TCB mutation,
    /// capability operations, user-memory access, TrapFrame writes, complex (flagged)
    /// messages, non-buffered endpoints, or sender waiters with complex messages.
    #[allow(dead_code)]
    pub(crate) fn ipc_try_recv_queued_plain_endpoint_only(
        &mut self,
        endpoint_idx: usize,
    ) -> IpcEndpointRecvResult {
        self.with_ipc_state_mut(|ipc| {
            ipc_try_recv_queued_plain_endpoint_only_locked(ipc, endpoint_idx)
        })
    }

    /// Stage 42+43: like [`ipc_try_recv_queued_plain_endpoint_only`] but allows
    /// cap-transfer and reply-cap flagged messages at the receiver side.
    ///
    /// The receiver's message is dequeued regardless of `FLAG_CAP_TRANSFER`,
    /// `FLAG_CAP_TRANSFER_PLAIN`, or `FLAG_REPLY_CAP` flags.  The caller must
    /// call `materialize_received_message_cap` BEFORE the user-space writeback.
    ///
    /// Sender-waiter guard is unchanged: if the sender's refill message has any
    /// of those flags, the function still returns
    /// `Ineligible(SenderWaiterPresent)` — cap-transfer refill on the split path
    /// is deferred to a future stage.
    #[allow(dead_code)]
    pub(crate) fn ipc_try_recv_queued_with_cap_transfer(
        &mut self,
        endpoint_idx: usize,
    ) -> IpcEndpointRecvResult {
        self.with_ipc_state_mut(|ipc| {
            ipc_try_recv_queued_with_cap_transfer_locked(ipc, endpoint_idx)
        })
    }

    /// U9-XFER1 §3 — the broad wrapper for the NON-CONSUMING head read (NR 30).
    pub(crate) fn peek_queued_with_cap_transfer(
        &mut self,
        endpoint_idx: usize,
    ) -> IpcEndpointPeekResult {
        self.with_ipc_state_mut(|ipc| ipc_peek_queued_with_cap_transfer_locked(ipc, endpoint_idx))
    }

    /// U9-XFER1 §3 — the broad wrapper for the identity-checked commit (NR 30): consume the
    /// message that was peeked, and only that one.
    pub(crate) fn commit_peeked_recv_with_cap_transfer(
        &mut self,
        endpoint_idx: usize,
        expected: &Message,
    ) -> IpcEndpointRecvResult {
        self.with_ipc_state_mut(|ipc| {
            commit_peeked_recv_with_cap_transfer_locked(ipc, endpoint_idx, expected)
        })
    }

    /// Apply a deferred scheduler wake plan returned by the Stage 4D split recv helper.
    ///
    /// Must be called outside `ipc_state_lock`. Wakes the sender whose message was
    /// already refilled into the endpoint queue under ipc_state_lock.
    ///
    /// U6 §2/§7: this is the receiver-side completion point for a blocked sender. The
    /// sender's message HAS been consumed by the time we get here — the refill happened under
    /// `ipc_state_lock` above — so the sender's send succeeded, and the success completion is
    /// published against its exact blocking cycle BEFORE the wake. Without it the woken sender
    /// would return the `WouldBlock` its saved frame still carries for a message that was
    /// already delivered, and a caller that retried on `WouldBlock` would deliver it twice.
    pub(crate) fn apply_split_sender_wake_plan(
        &mut self,
        target: crate::kernel::ipc::SenderWakeTarget,
    ) -> Result<(), KernelError> {
        crate::yarm_log!(
            "IPC_RECV_SPLIT_REFILL_WAKE_APPLY tid={} send_generation={}",
            target.tid.0,
            target.send_generation
        );
        // IPC-SENDER-ID1: wake only the cycle this call claimed.
        if self.publish_blocking_send_completion(target, Self::SEND_COMPLETION_OK) {
            self.apply_scheduler_wake_plan(super::SchedulerWakePlan::Wake(target.tid))
        } else {
            Ok(())
        }
    }

    pub(crate) fn ipc_try_send_queued_plain_endpoint_only(
        &mut self,
        endpoint_idx: usize,
        msg: Message,
    ) -> IpcEndpointSendResult {
        // 199G-C4 §3: the body is THE endpoint-only enqueue policy, extracted so the broad entry
        // here and the off-lock `SharedKernel` entry call one implementation. Only the
        // acquisition wrapper differs — `with_ipc_state_mut` here, `with_ipc_split_mut` there.
        self.with_ipc_state_mut(|ipc| {
            Self::ipc_try_send_queued_plain_endpoint_only_locked(ipc, endpoint_idx, msg)
        })
    }

    /// 199G-C4 §3 — THE endpoint-only enqueue policy, over `&mut IpcSubsystem` (rank 3 only).
    ///
    /// Extracted verbatim from the broad entry above so there is one implementation of: the
    /// waiter/sender-waiter classification and its `Ineligible` reasons, the reply-cap exclusion,
    /// the endpoint-missing and non-`Buffered` refusals, and the bounded `endpoint.send(msg)`
    /// with its queue-full refusal. FIFO order, sparse-slot behaviour, message framing and every
    /// refusal code are the endpoint primitive's, unchanged.
    /// U9-IPC-RESIDUAL1 §2 — **THE endpoint send-admission classification**, rank 3 only.
    ///
    /// Extracted, not re-derived: `ipc_try_send_queued_plain_endpoint_only_locked` used to
    /// compute this pair inline and match on it, and it still reaches exactly the same three
    /// verdicts through this function. NR6's pre-lock queued lane has to ask the same question
    /// before it mints or stashes anything, and asking it a second way is precisely how two
    /// routes come to disagree about which broad arm a send belongs to.
    ///
    /// The verdicts map one-to-one onto the broad `handle_ipc_call` arms:
    ///
    /// | verdict | what the broad path does |
    /// |---|---|
    /// | `ReceiverWaiter` | direct delivery into the parked receiver (`ReceiverWaiterFound`) |
    /// | `SenderWaiters` | the full `ipc_send`, which preserves sender-queue ordering |
    /// | `BothWaiters` | the full `ipc_send`, which owns the combined ordering state |
    /// | `NoWaiters` | enqueue onto the endpoint — the buffered shape |
    #[must_use]
    pub(crate) fn endpoint_send_admission_locked(
        ipc: &IpcSubsystem,
        endpoint_idx: usize,
    ) -> super::EndpointSendAdmission {
        if endpoint_idx >= ipc.endpoints.len() {
            return super::EndpointSendAdmission::NoWaiters;
        }
        let receiver_waiter = ipc.endpoint_waiter_identity(endpoint_idx);
        let has_sender_waiters = ipc.endpoint_sender_waiters[endpoint_idx]
            .iter()
            .any(Option::is_some);
        match (receiver_waiter, has_sender_waiters) {
            (Some(_), true) => super::EndpointSendAdmission::BothWaiters,
            (Some(receiver), false) => super::EndpointSendAdmission::ReceiverWaiter(receiver),
            (None, true) => super::EndpointSendAdmission::SenderWaiters,
            (None, false) => super::EndpointSendAdmission::NoWaiters,
        }
    }

    pub(crate) fn ipc_try_send_queued_plain_endpoint_only_locked(
        ipc: &mut IpcSubsystem,
        endpoint_idx: usize,
        msg: Message,
    ) -> IpcEndpointSendResult {
        if endpoint_idx >= ipc.endpoints.len() {
            return IpcEndpointSendResult::Ineligible(
                IpcEndpointSplitRejectReason::EndpointIndexOutOfRange,
            );
        }
        match Self::endpoint_send_admission_locked(ipc, endpoint_idx) {
            super::EndpointSendAdmission::BothWaiters => {
                // Both receiver and sender waiters present: complex ordering state.
                // Fall back to the full IPC send path which handles this correctly.
                return IpcEndpointSendResult::Ineligible(
                    IpcEndpointSplitRejectReason::SenderWaiterPresent,
                );
            }
            super::EndpointSendAdmission::ReceiverWaiter(receiver) => {
                // Receiver waiter present, no sender waiters.
                // TID comes from a locked ipc_state_lock read — no unlocked access needed.
                // Caller must check is_task_recv_v2_blocked (task_state_lock rank 3) before
                // calling ipc_try_send_to_plain_receiver_endpoint_only (ipc_state_lock rank 4).
                return IpcEndpointSendResult::ReceiverWaiterFound(receiver);
            }
            super::EndpointSendAdmission::SenderWaiters => {
                return IpcEndpointSendResult::Ineligible(
                    IpcEndpointSplitRejectReason::SenderWaiterPresent,
                );
            }
            super::EndpointSendAdmission::NoWaiters => {
                // No waiters: fall through to Stage 4E queue-enqueue logic below.
            }
        }

        // Stage 4E: FLAG_REPLY_CAP messages carry a kernel reply-cap handle and
        // must use the full send path (reply-cap semantics require endpoint-side
        // tracking not present here).
        //
        // FLAG_CAP_TRANSFER and FLAG_CAP_TRANSFER_PLAIN are safe for Stage 4E:
        // stash_transfer_handle already moved the cap into the transfer-envelope
        // table before this call, so the message's transferred_cap field is merely
        // a numeric envelope handle.  For the no-receiver buffered-enqueue case,
        // ipc_send_with_optional_deadline does an identical endpoint.send(msg),
        // making Stage 4E a strict behavioural subset of the full path.
        // The receiver's ipc_recv (or ipc_recv_timeout) falls through to the full
        // path to materialise the cap, since Stage 4C/4D still rejects cap-transfer
        // messages on the recv side.
        if (msg.flags & Message::FLAG_REPLY_CAP) != 0 {
            return IpcEndpointSendResult::Ineligible(
                IpcEndpointSplitRejectReason::TransferOrReplyCapMessage,
            );
        }

        let Some(endpoint_storage) = ipc.endpoints[endpoint_idx].as_mut() else {
            return IpcEndpointSendResult::Ineligible(
                IpcEndpointSplitRejectReason::EndpointMissing,
            );
        };
        let endpoint = kernel_mut(endpoint_storage);
        if endpoint.mode() != EndpointMode::Buffered {
            return IpcEndpointSendResult::Ineligible(
                IpcEndpointSplitRejectReason::NonBufferedEndpoint,
            );
        }

        if endpoint.send(msg).is_err() {
            return IpcEndpointSendResult::Ineligible(
                IpcEndpointSplitRejectReason::EndpointQueueFull,
            );
        }

        IpcEndpointSendResult::Enqueued
    }

    /// Stage 193E (BROAD-IPC DECOMPOSITION): the IpcSend PLAIN no-waiter enqueue boundary
    /// split. Thin instrumentation wrapper over the Stage 4E endpoint-only enqueue
    /// [`Self::ipc_try_send_queued_plain_endpoint_only`]: for a PLAIN message (no cap
    /// transfer, no reply cap, no shared-region, no transferred cap) it emits the enqueue
    /// boundary markers around the endpoint-only enqueue and, on a successful `Enqueued`
    /// with no blocked receiver, fires the one-shot IpcSendPlainEnqueue retirement. The
    /// enqueue itself is UNCHANGED — the same rank-4 IPC-lock endpoint enqueue (NO user
    /// copy, NO cap materialization, NO receiver wake, NO sender block): there is no
    /// deferred Phase B/C work, so the sender returns the legacy result directly.
    ///
    /// Non-plain messages (cap-transfer / reply-cap) skip the markers entirely and go
    /// straight to the unchanged Stage 4E path (which still enqueues cap-transfer messages);
    /// the `ReceiverWaiterFound` / `Ineligible` (queue-full, non-buffered, …) outcomes emit a
    /// DEFERRED marker and return unchanged so the caller's legacy fallback runs. Byte-
    /// identical to the Stage 4E enqueue in every case; only additive markers differ.
    pub(crate) fn ipc_try_send_enqueue_boundary_split_plain(
        &mut self,
        endpoint_idx: usize,
        msg: Message,
    ) -> IpcEndpointSendResult {
        // PLAIN only: any cap-transfer / reply-cap / plain-cap flag or non-`None`
        // transferred cap is NOT the 193E slice — route it to the 193F ordinary-cap
        // enqueue boundary, which retires the ordinary-object case and defers reply-cap /
        // shared / Reply-object transfers to the unchanged Stage 4E path.
        let plain = (msg.flags
            & (Message::FLAG_CAP_TRANSFER
                | Message::FLAG_CAP_TRANSFER_PLAIN
                | Message::FLAG_REPLY_CAP))
            == 0
            && msg.transferred_cap().is_none();
        if !plain {
            return self.ipc_try_send_enqueue_boundary_split_ordinary_cap(endpoint_idx, msg);
        }
        crate::yarm_log!(
            "IPC_SEND_ENQUEUE_BOUNDARY_SPLIT_BEGIN endpoint={} len={}",
            endpoint_idx,
            msg.as_slice().len()
        );
        // Phase A: the payload/meta are snapshotted by value (msg is Copy, passed by
        // value into the endpoint enqueue) — no user copy, no cap materialization.
        crate::yarm_log!(
            "IPC_SEND_ENQUEUE_BOUNDARY_SNAPSHOT_OK endpoint={}",
            endpoint_idx
        );
        let result = self.ipc_try_send_queued_plain_endpoint_only(endpoint_idx, msg);
        match result {
            IpcEndpointSendResult::Enqueued => {
                // Enqueued exactly once into the endpoint queue (no blocked receiver).
                crate::yarm_log!(
                    "IPC_SEND_ENQUEUE_BOUNDARY_ENQUEUE_OK endpoint={}",
                    endpoint_idx
                );
                // Sender state matches legacy: a plain non-blocking send that enqueues does
                // NOT block the sender and is NOT published as a sender-waiter — it returns
                // Ok and continues.
                crate::yarm_log!(
                    "IPC_SEND_ENQUEUE_BOUNDARY_SENDER_STATE_OK endpoint={} sender_blocked=0",
                    endpoint_idx
                );
                crate::yarm_log!(
                    "IPC_SEND_ENQUEUE_BOUNDARY_SPLIT_DONE result=ok endpoint={}",
                    endpoint_idx
                );
                crate::kernel::boot::maybe_log_ipc_send_plain_enqueue_retired();
            }
            IpcEndpointSendResult::ReceiverWaiterFound(_) => {
                // A receiver waiter is present — this is the blocked-waiter deliver slice
                // (193A/legacy), NOT the no-waiter enqueue. Defer unchanged.
                crate::yarm_log!(
                    "IPC_SEND_ENQUEUE_BOUNDARY_SPLIT_DEFERRED reason=receiver_waiter_present endpoint={}",
                    endpoint_idx
                );
            }
            IpcEndpointSendResult::Ineligible(_) => {
                // Queue full / non-buffered / etc. — the legacy send path handles capacity
                // + blocking semantics. Defer unchanged (nothing was mutated wrongly).
                crate::yarm_log!(
                    "IPC_SEND_ENQUEUE_BOUNDARY_SPLIT_DEFERRED reason=ineligible endpoint={}",
                    endpoint_idx
                );
            }
            IpcEndpointSendResult::EnqueuedWakeReceiver(_) => {
                // The endpoint-only enqueue never returns this for the no-waiter path.
                crate::yarm_log!(
                    "IPC_SEND_ENQUEUE_BOUNDARY_SPLIT_DEFERRED reason=wake_receiver endpoint={}",
                    endpoint_idx
                );
            }
        }
        result
    }

    /// Stage 193F (BROAD-IPC DECOMPOSITION): the IpcSend ORDINARY-CAP no-waiter enqueue
    /// boundary split. Thin instrumentation wrapper over the SAME Stage 4E endpoint-only
    /// enqueue seam, for a cap-transfer message whose transferred OBJECT is ORDINARY (not a
    /// Reply, not a shared-region). The transfer envelope is PRESERVED at enqueue (the queued
    /// message carries only its numeric handle) — NO receiver cap materialization, NO user
    /// copy, NO receiver wake, NO sender block. The receiver's LATER recv_v2 consumes the
    /// envelope + materializes a fresh receiver-local cap (`IPC_TRANSFER_CAP_MATERIALIZE_OK`).
    ///
    /// Object-based routing (mirrors the 193D blocked-waiter reply-cap split): the userspace
    /// IpcSend ABI has no reply flag, so a Reply-typed transfer is identified by peeking the
    /// envelope's source object (read-only, non-consuming). Reply objects, shared-region
    /// transfers (`OPCODE_SHARED_MEM`), and `FLAG_REPLY_CAP` messages are DEFERRED to the
    /// unchanged Stage 4E path BEFORE any marker/mutation (they are NOT retired under this
    /// ordinary-cap class). Byte-identical to the Stage 4E enqueue in every case; only
    /// additive markers differ.
    fn ipc_try_send_enqueue_boundary_split_ordinary_cap(
        &mut self,
        endpoint_idx: usize,
        msg: Message,
    ) -> IpcEndpointSendResult {
        // ORDINARY cap-transfer only: a cap-transfer flag set, NOT a reply-cap flag, exactly
        // one transferred cap, NOT a shared-region opcode, and the transferred OBJECT is not a
        // Reply. Anything else → the unchanged Stage 4E path (no ordinary-cap markers).
        let is_reply_flag = (msg.flags & Message::FLAG_REPLY_CAP) != 0;
        let is_transfer =
            (msg.flags & (Message::FLAG_CAP_TRANSFER | Message::FLAG_CAP_TRANSFER_PLAIN)) != 0;
        let is_shared = msg.opcode == crate::kernel::syscall::OPCODE_SHARED_MEM;
        let handle = msg.transferred_cap();
        let is_reply_object = match handle {
            Some(h) => matches!(
                self.peek_transfer_envelope_source_object(h.0),
                Some(CapObject::Reply { .. })
            ),
            None => false,
        };
        let ordinary =
            is_transfer && !is_reply_flag && !is_shared && handle.is_some() && !is_reply_object;
        if !ordinary {
            // reply-cap / shared-region / Reply object → Stage 4E unchanged (NOT retired here).
            return self.ipc_try_send_queued_plain_endpoint_only(endpoint_idx, msg);
        }
        crate::yarm_log!(
            "IPC_SEND_CAP_ENQUEUE_BOUNDARY_SPLIT_BEGIN endpoint={} len={}",
            endpoint_idx,
            msg.as_slice().len()
        );
        // Phase A: the payload/meta + the numeric envelope handle are snapshotted by value
        // (msg is Copy) — no user copy, no cap materialization.
        crate::yarm_log!(
            "IPC_SEND_CAP_ENQUEUE_BOUNDARY_SNAPSHOT_OK endpoint={}",
            endpoint_idx
        );
        let result = self.ipc_try_send_queued_plain_endpoint_only(endpoint_idx, msg);
        match result {
            IpcEndpointSendResult::Enqueued => {
                // Enqueued exactly once into the endpoint queue (no blocked receiver).
                crate::yarm_log!(
                    "IPC_SEND_CAP_ENQUEUE_BOUNDARY_ENQUEUE_OK endpoint={}",
                    endpoint_idx
                );
                // Transfer state matches legacy: the envelope is PRESERVED in the envelope
                // table (NOT consumed, NO cap materialized at enqueue). The queued message
                // carries only the numeric handle; the receiver's later recv_v2 consumes the
                // envelope + materializes a fresh receiver-local cap.
                crate::yarm_log!(
                    "IPC_SEND_CAP_ENQUEUE_BOUNDARY_TRANSFER_STATE_OK endpoint={} envelope=preserved",
                    endpoint_idx
                );
                // Sender state matches legacy: a non-blocking send that enqueues does NOT
                // block the sender and is NOT published as a sender-waiter.
                crate::yarm_log!(
                    "IPC_SEND_CAP_ENQUEUE_BOUNDARY_SENDER_STATE_OK endpoint={} sender_blocked=0",
                    endpoint_idx
                );
                crate::yarm_log!(
                    "IPC_SEND_CAP_ENQUEUE_BOUNDARY_SPLIT_DONE result=ok endpoint={}",
                    endpoint_idx
                );
                crate::kernel::boot::maybe_log_ipc_send_ordinary_cap_enqueue_retired();
            }
            IpcEndpointSendResult::ReceiverWaiterFound(_) => {
                // A receiver waiter is present — the blocked-waiter deliver slice (193C /
                // legacy), NOT the no-waiter enqueue. Defer unchanged.
                crate::yarm_log!(
                    "IPC_SEND_CAP_ENQUEUE_BOUNDARY_SPLIT_DEFERRED reason=receiver_waiter_present endpoint={}",
                    endpoint_idx
                );
            }
            IpcEndpointSendResult::Ineligible(_) => {
                // Queue full / non-buffered / etc. — the legacy send path handles capacity +
                // blocking semantics + the envelope disposition. Defer unchanged.
                crate::yarm_log!(
                    "IPC_SEND_CAP_ENQUEUE_BOUNDARY_SPLIT_DEFERRED reason=ineligible endpoint={}",
                    endpoint_idx
                );
            }
            IpcEndpointSendResult::EnqueuedWakeReceiver(_) => {
                crate::yarm_log!(
                    "IPC_SEND_CAP_ENQUEUE_BOUNDARY_SPLIT_DEFERRED reason=wake_receiver endpoint={}",
                    endpoint_idx
                );
            }
        }
        result
    }

    /// Return true if the task identified by `tid` is blocked on a recv-v2 operation.
    /// Acquires task_state_lock (rank 3). Must be called before ipc_state_lock (rank 4).
    pub(crate) fn is_task_recv_v2_blocked(&self, tid: u64) -> bool {
        // 199G-C4 §3: one owner for the recv-v2 blocked question; this entry supplies the
        // broad acquisition, the off-lock entry supplies the rank-2 seam.
        self.with_tcbs(|tcbs| Self::task_is_recv_v2_blocked_locked(tcbs, tid))
    }

    /// Stage 4F: plain send to a waiting legacy (non-recv-v2) receiver on a buffered endpoint.
    ///
    /// Preconditions (caller must verify before this call):
    ///   - `expected_receiver_tid` is not recv-v2 blocked (checked under task_state_lock rank 3)
    ///   - message has no cap-transfer or reply-cap flags
    ///
    /// Under ipc_state_lock:
    ///   - re-verifies receiver slot still holds expected_receiver_tid
    ///   - enqueues msg into the endpoint queue
    ///   - clears endpoint_waiters slot
    ///
    /// Returns EnqueuedWakeReceiver(tid) on success; caller must call
    /// apply_split_receiver_wake_plan outside the lock.
    pub(crate) fn ipc_try_send_to_plain_receiver_endpoint_only(
        &mut self,
        endpoint_idx: usize,
        expected_receiver: ReceiverWaiterIdentity,
        msg: Message,
    ) -> IpcEndpointSendResult {
        // 199G-C4 §3: the body is THE waiting-receiver enqueue policy, extracted so the broad
        // entry here and the off-lock `SharedKernel` entry call one implementation. Only the
        // acquisition wrapper differs.
        self.with_ipc_state_mut(|ipc| {
            Self::ipc_try_send_to_plain_receiver_endpoint_only_locked(
                ipc,
                endpoint_idx,
                expected_receiver,
                msg,
            )
        })
    }

    /// 199G-C4 §3 — THE waiting-receiver enqueue policy, over `&mut IpcSubsystem` (rank 3 only).
    ///
    /// Extracted so there is one implementation of the decisions that make this send safe: the
    /// re-verification of the receiver slot by COMPLETE identity (a timeout may have cleared it,
    /// or a replacement task may have reused the numeric TID with a different ASID, since the
    /// pre-check — numeric TID alone must never authorize the clear), the defence-in-depth
    /// sender-waiter re-check, the split-unsafe flag exclusion, the endpoint refusals, the
    /// bounded send, and the slot clear keyed on that same re-verified identity.
    ///
    /// The wake is REPORTED, not performed: it is a rank-1 action the caller takes outside this
    /// acquisition.
    pub(crate) fn ipc_try_send_to_plain_receiver_endpoint_only_locked(
        ipc: &mut IpcSubsystem,
        endpoint_idx: usize,
        expected_receiver: ReceiverWaiterIdentity,
        msg: Message,
    ) -> IpcEndpointSendResult {
        if endpoint_idx >= ipc.endpoints.len() {
            return IpcEndpointSendResult::Ineligible(
                IpcEndpointSplitRejectReason::EndpointIndexOutOfRange,
            );
        }
        // Re-verify receiver slot by COMPLETE identity (Stage 198E3B2B2): a timeout may have
        // cleared it, or a replacement task may have reused the numeric TID with a different ASID,
        // between the pre-check and this lock — numeric TID alone must not authorize the clear.
        if ipc.endpoint_waiter_identity(endpoint_idx) != Some(expected_receiver) {
            return IpcEndpointSendResult::Ineligible(
                IpcEndpointSplitRejectReason::ReceiverWaiterPresent,
            );
        }
        // Defense-in-depth: sender waiters should have been screened out by
        // ipc_try_send_queued_plain_endpoint_only returning ReceiverWaiterFound only when
        // no sender waiters are present. Re-check under lock for safety.
        if ipc.endpoint_sender_waiters[endpoint_idx]
            .iter()
            .any(Option::is_some)
        {
            return IpcEndpointSendResult::Ineligible(
                IpcEndpointSplitRejectReason::SenderWaiterPresent,
            );
        }
        let split_unsafe_flags =
            Message::FLAG_CAP_TRANSFER | Message::FLAG_CAP_TRANSFER_PLAIN | Message::FLAG_REPLY_CAP;
        if (msg.flags & split_unsafe_flags) != 0 || msg.transferred_cap().is_some() {
            return IpcEndpointSendResult::Ineligible(
                IpcEndpointSplitRejectReason::TransferOrReplyCapMessage,
            );
        }
        let Some(endpoint_storage) = ipc.endpoints[endpoint_idx].as_mut() else {
            return IpcEndpointSendResult::Ineligible(
                IpcEndpointSplitRejectReason::EndpointMissing,
            );
        };
        let endpoint = kernel_mut(endpoint_storage);
        if endpoint.mode() != EndpointMode::Buffered {
            return IpcEndpointSendResult::Ineligible(
                IpcEndpointSplitRejectReason::NonBufferedEndpoint,
            );
        }
        if endpoint.send(msg).is_err() {
            return IpcEndpointSendResult::Ineligible(
                IpcEndpointSplitRejectReason::EndpointQueueFull,
            );
        }
        // Clear receiver from waiters by the EXACT identity re-verified above; wake outside lock.
        ipc.clear_endpoint_waiter_if_identity(endpoint_idx, expected_receiver);
        crate::yarm_log!(
            "IPC_SEND_SPLIT_ENQUEUED_WAKE_RECEIVER receiver_tid={}",
            expected_receiver.tid.0
        );
        IpcEndpointSendResult::EnqueuedWakeReceiver(expected_receiver.tid)
    }

    /// Apply the deferred receiver-wake plan returned by ipc_try_send_to_plain_receiver_endpoint_only.
    /// Must be called outside ipc_state_lock.
    pub(crate) fn apply_split_receiver_wake_plan(
        &mut self,
        receiver_tid: ThreadId,
    ) -> Result<(), KernelError> {
        crate::yarm_log!("IPC_SEND_SPLIT_RECEIVER_WAKE_APPLY tid={}", receiver_tid.0);
        self.apply_scheduler_wake_plan(super::SchedulerWakePlan::Wake(receiver_tid))
    }

    /// Apply a general-purpose deferred wake plan produced by any kernel domain.
    ///
    /// Callers compute the plan while holding a domain-specific lock, then release
    /// that lock before calling this function.  The function itself acquires only
    /// scheduler-internal state (rank 1–2) which is below all IPC/task/capability
    /// locks, so no lock-ordering violation is possible.
    ///
    /// See `doc/KERNEL_LOCKING.md §SchedulerWakePlan` for the full protocol.
    pub(crate) fn apply_scheduler_wake_plan(
        &mut self,
        plan: super::SchedulerWakePlan,
    ) -> Result<(), KernelError> {
        match plan {
            super::SchedulerWakePlan::None => Ok(()),
            super::SchedulerWakePlan::Wake(tid) => self.wake_tid_to_runnable(tid),
        }
    }

    /// Apply a deferred cooperative-handoff plan.
    ///
    /// `YieldTo(tid)` calls `yield_current_to(tid)` — a one-shot preempt that removes
    /// `tid` from the run-queue and makes it current directly, bypassing FIFO order.
    /// Returns `true` when `tid` became the current task, `false` otherwise.
    ///
    /// Callers that guarantee `tid` was just enqueued (e.g. via `wake_waiter_for_endpoint`)
    /// will always get `true` back.
    ///
    /// Must be called outside all IPC/cap/VM/memory domain locks.
    pub(crate) fn apply_scheduler_handoff_plan(
        &mut self,
        plan: super::SchedulerHandoffPlan,
    ) -> Result<bool, KernelError> {
        match plan {
            super::SchedulerHandoffPlan::None => Ok(false),
            super::SchedulerHandoffPlan::YieldTo(tid) => self.yield_current_to(tid),
        }
    }

    /// VFS-SESSION1 (F16) — **free the replier's slot for a dead reply authority.**
    ///
    /// A reply refused because its record incarnation is permanently dead (`reply_incarnation_dead`:
    /// vacant, recycled, consumed or cancelled — a caller's deadline, a caller's exit, an endpoint
    /// destruction, or a reply that already completed) used to leave the capability in the
    /// replier's CNode for the replier's lifetime, and no user syscall could remove it (NR 22
    /// takes MemoryObjects only). That slot is now freed here, through the same exact
    /// `fast_revoke_reply_slot` the successful reply uses: it removes the slot only if the slot's
    /// generation equals `reply_cap`'s AND the slot names `object`, so a recycled slot or an
    /// already-freed one is never touched, and a repeat is a no-op. A record that may still
    /// become invokable (`Available`, `Reserved`) frees nothing. Returns whether a slot was freed.
    pub(crate) fn reclaim_dead_reply_slot(
        &mut self,
        replier_tid: u64,
        reply_cap: CapId,
        object: CapObject,
    ) -> bool {
        let CapObject::Reply { index, generation } = object else {
            return false;
        };
        // The `vfs-nc-f16-leak` control keeps the dead slot (the behaviour before the repair).
        if cfg!(feature = "vfs-nc-f16-leak") {
            return false;
        }
        let dead = self.with_ipc_state(|ipc| {
            match (
                ipc.reply_caps.get(index),
                ipc.reply_cap_generations.get(index),
            ) {
                (Some(record), Some(slot_generation)) => {
                    super::reply_incarnation_dead(record.as_ref(), *slot_generation, generation)
                }
                _ => false,
            }
        });
        if !dead {
            return false;
        }
        // The replier's own CNode, found as the successful reply finds it (`current_task_cnode`
        // is `task_cnode(current_tid)`).
        let freed = match self.task_cnode(replier_tid) {
            Some(cnode) => self.fast_revoke_reply_cap_in_cnode(cnode, reply_cap, object),
            None => false,
        };
        if freed {
            super::DEAD_REPLY_SLOTS_RECLAIMED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            crate::yarm_log!(
                "IPCREPLY_DEAD_SLOT_RECLAIMED route=broad replier_tid={} cap={} record_index={} record_generation={}",
                replier_tid,
                reply_cap.0,
                index,
                generation
            );
        }
        freed
    }

    fn resolve_reply_index(&self, object: CapObject) -> Result<usize, KernelError> {
        match object {
            CapObject::Reply { index, generation } => self.with_ipc_state(|ipc| {
                if index >= super::MAX_REPLY_CAPS {
                    return Err(KernelError::WrongObject);
                }
                // Stage 199A2B2: only an `Available` (committed / legacy) record is
                // externally invokable. A `Reserved` record held by an in-flight
                // direct NR6 transaction — or a `Consumed`/`Cancelled` one — resolves
                // to `StaleCapability`, so a reply can never be delivered against a
                // record whose server delivery + reply-cap materialization have not
                // committed consistently.
                match ipc.reply_caps[index] {
                    Some(record)
                        if ipc.reply_cap_generations[index] == generation
                            && record.reservation.is_invokable() =>
                    {
                        Ok(index)
                    }
                    _ => Err(KernelError::StaleCapability),
                }
            }),
            _ => Err(KernelError::WrongObject),
        }
    }

    /// U9-IPC-RESIDUAL1 §2 — **THE reply-record reservation**, rank 3 only.
    ///
    /// Phase 1 of `create_reply_cap_for_caller_in_cnode`, extracted so NR 6's pre-lock queued
    /// lane reserves through the same body rather than a second implementation of the same
    /// free-slot scan, generation bump and `Available` stamp.
    pub(crate) fn reserve_reply_record_locked(
        ipc: &mut IpcSubsystem,
        caller_tid: ThreadId,
        caller_asid: Asid,
        reply_endpoint: CapObject,
        responder_tid: Option<ThreadId>,
        replier_asid: Option<Asid>,
    ) -> Result<(usize, u64), KernelError> {
        for idx in 0..super::MAX_REPLY_CAPS {
            if ipc.reply_caps[idx].is_none() {
                // U9-IPC-RESIDUAL1 §3 — PREPARE THE TERMINAL CELL, atomically with the
                // allocation, exactly as `reserve_direct_reply_record_locked` does.
                //
                // This was missing here, and its absence is a defect that owner's own
                // documentation predicts word for word: "without it every recycled slot's next
                // occupant is an identity mismatch forever, and the queued (unblocked-caller)
                // reply mode, which requires an unarmed terminal, can never be selected again."
                // A live boot showed exactly that — a reply on a recycled slot classified
                // `TerminalUnavailable(IdentityMismatch)` and fell to the terminal broad
                // dispatcher, with the cell still naming the slot's previous occupant.
                //
                // A cell that refuses to vacate still holds a live claimant or an unsettled
                // arming, so that slot is SKIPPED rather than taken — recycling it would
                // discard a claim or deadline that may still legitimately win.
                if !ipc
                    .reply_terminal_ownership
                    .get_mut(idx)
                    .is_some_and(|cell| cell.vacate_for_reuse())
                {
                    continue;
                }
                let mut next_generation = ipc.reply_cap_generations[idx].wrapping_add(1);
                if next_generation == 0 {
                    next_generation = 1;
                }
                ipc.reply_cap_generations[idx] = next_generation;
                ipc.reply_caps[idx] = Some(ReplyCapRecord {
                    // Legacy create path: the record is immediately invokable.
                    reservation: super::ReplyRecordReservation::Available,
                    caller_tid,
                    caller_asid,
                    reply_endpoint,
                    responder_tid,
                    replier_asid,
                    caller_cap_id: CapId(0), // placeholder; updated by the persist below
                    waiter_cap_id: None,     // filled in when cap is materialized
                });
                return Ok((idx, next_generation));
            }
        }
        Err(KernelError::CapabilityFull)
    }

    /// U9-IPC-RESIDUAL1 §2 — **THE minted-CapId persist**, rank 3 only (Phase 3, extracted).
    ///
    /// Generation-exact, which the inline form was not: a record recycled between the mint and
    /// this write would otherwise have another transaction's caller cap stamped onto it. On the
    /// broad path the window does not exist (one acquisition throughout), so this is a
    /// strengthening the split lane needs and the broad lane is unaffected by.
    pub(crate) fn persist_reply_caller_cap_locked(
        ipc: &mut IpcSubsystem,
        slot: usize,
        generation: u64,
        cap_id: CapId,
    ) -> bool {
        if ipc.reply_cap_generations.get(slot).copied() != Some(generation) {
            return false;
        }
        match ipc.reply_caps.get_mut(slot).and_then(Option::as_mut) {
            Some(record) => {
                record.caller_cap_id = cap_id;
                true
            }
            None => false,
        }
    }

    /// U9-IPC-RESIDUAL1 §2 — **free an unpublished reply record**, rank 3 only.
    ///
    /// The compensation twin of the reservation, for a queued request that fails between the
    /// reservation and the enqueue. Generation-exact so a recycled slot is never freed.
    pub(crate) fn free_reserved_reply_record_locked(
        ipc: &mut IpcSubsystem,
        slot: usize,
        generation: u64,
    ) -> bool {
        if ipc.reply_cap_generations.get(slot).copied() != Some(generation) {
            return false;
        }
        match ipc.reply_caps.get_mut(slot) {
            Some(entry @ Some(_)) => {
                *entry = None;
                true
            }
            _ => false,
        }
    }

    pub fn create_reply_cap_for_caller(
        &mut self,
        caller_tid: ThreadId,
        caller_reply_recv_cap: CapId,
        responder_tid: Option<ThreadId>,
    ) -> Result<CapId, KernelError> {
        self.create_reply_cap_for_caller_in_cnode(
            caller_tid,
            caller_reply_recv_cap,
            responder_tid,
            None,
        )
    }

    /// Stage 193D: `create_reply_cap_for_caller` with an explicit destination cnode
    /// for the minted Reply cap. `dest_cnode == None` mints into the ACTIVE cnode
    /// (byte-identical to the historical behavior every existing caller relies on);
    /// `Some(cnode)` mints into that cnode instead (used to provision a transferable
    /// reply cap into init's cnode at boot for the reply-cap live oracle). The
    /// one-shot reply record reservation / rollback / Phase-3 persist is UNCHANGED —
    /// only the mint target is parameterized.
    pub fn create_reply_cap_for_caller_in_cnode(
        &mut self,
        caller_tid: ThreadId,
        caller_reply_recv_cap: CapId,
        responder_tid: Option<ThreadId>,
        dest_cnode: Option<crate::kernel::capabilities::CNodeId>,
    ) -> Result<CapId, KernelError> {
        let reply_capability =
            self.resolve_capability_for_task(caller_tid.0, caller_reply_recv_cap)?;
        if !reply_capability.has_right(CapRights::RECEIVE) {
            return Err(KernelError::MissingRight);
        }
        let reply_endpoint = match reply_capability.object {
            CapObject::Endpoint { .. } => reply_capability.object,
            _ => return Err(KernelError::WrongObject),
        };

        crate::yarm_log!(
            "IPC_CALL_REPLY_CAP_ALLOC_BEGIN caller_tid={} responder={}",
            caller_tid.0,
            responder_tid.map(|t| t.0).unwrap_or(u64::MAX)
        );

        // Stage 199A2A: capture the INCARNATION discriminators (ASIDs) for the caller
        // and (if bound) the responder BEFORE the mutable ipc-state borrow. These are
        // stored in the record so every downstream authority/cleanup decision uses the
        // complete `{tid, asid}` identity — a numeric TID reused by a replacement task
        // (different ASID) can never authorize a reply or clear a fresh incarnation's
        // record. `task_asid` returns `None` for a task with no address space (kernel
        // task); the caller then records `Asid(0)` and the responder records `None`.
        let caller_asid = self.task_asid(caller_tid.0).unwrap_or(Asid(0));
        let replier_asid = responder_tid.and_then(|t| self.task_asid(t.0));

        // Phase 1: Reserve a global reply slot with a placeholder caller_cap_id.
        // The real CapId is filled in after the mint succeeds (Phase 3).
        let (slot, generation) = self
            .with_ipc_state_mut(|ipc| {
                Self::reserve_reply_record_locked(
                    ipc,
                    caller_tid,
                    caller_asid,
                    reply_endpoint,
                    responder_tid,
                    replier_asid,
                )
            })
            .map_err(|err| {
                crate::yarm_log!(
                    "IPC_CALL_REPLY_RECORD_ALLOC_FAIL caller_tid={} err={:?}",
                    caller_tid.0,
                    err
                );
                err
            })?;

        // Phase 2: Mint the Reply cap into the destination cnode (the caller's active
        // cnode when dest_cnode is None — the historical default; an explicit cnode
        // for the Stage 193D reply-cap oracle provisioning).
        let reply_capability_to_mint = Capability::new(
            CapObject::Reply {
                index: slot,
                generation,
            },
            CapRights::SEND,
        );
        let mint_result = match dest_cnode {
            Some(cnode) => self.mint_capability_in_cnode(cnode, reply_capability_to_mint),
            None => self.mint_capability_for_active_cnode(reply_capability_to_mint),
        };
        let cap_id = match mint_result {
            Ok(id) => id,
            Err(err) => {
                let active_cnode = self.current_task_cnode().map(|c| c.0).unwrap_or(u64::MAX);
                crate::yarm_log!(
                    "IPC_CALL_MINT_REPLY_CAP_FAIL caller_tid={} slot={} cnode={} err={:?}",
                    caller_tid.0,
                    slot,
                    active_cnode,
                    err
                );
                // Rollback: free the slot reserved in Phase 1 so it can be reused.
                self.with_ipc_state_mut(|ipc| {
                    ipc.reply_caps[slot] = None;
                });
                return Err(err);
            }
        };

        // Phase 3: Persist the minted CapId in the record so that ipc_reply can revoke
        // it from the caller's cnode when the reply is eventually delivered.
        self.with_ipc_state_mut(|ipc| {
            Self::persist_reply_caller_cap_locked(ipc, slot, generation, cap_id);
        });

        // Stage 200D-2B1D1 — register the BOUNDED reverse link on the ORDINARY queued path.
        //
        // Until now the only production creator of a `ServerReplyLink` was the IpcCall-DIRECT
        // transaction (`ipccall_direct_txn.rs`). The ordinary queued path created reply
        // records with no link at all, so when a bound server exited, `exit_task` reserved a
        // deferred slot, found nothing to detach, and the entire server-death chain — PeerDeath
        // claim, canonical `ServerDied`, caller wake — could never begin. Stage 200D-2B1D-x86
        // caught this live: the boot reached `IPC_SERVER_DEATH_DEFERRED_RESERVED` and stopped,
        // with `LINK_CAPTURED` absent.
        //
        // The contract mirrors the direct transaction exactly:
        //
        //   position   the record is already `Available` (Phase 1) and its minted CapId is
        //              persisted (Phase 3), so it is fully authoritative here; and the
        //              responder has NOT been enqueued — the ordinary path's wake happens
        //              later, in the caller's `handle_ipc_call`. The link therefore cannot
        //              miss a window in either direction.
        //   identity   the FULL `{tid, asid}` server incarnation recorded with the record, so
        //              a numeric TID reused by a replacement task cannot detach this record's
        //              authority; and the record's own `{index, generation}`, so a stale
        //              generation cannot either.
        //   capacity   one outstanding record per server. A second registration FAILS rather
        //              than silently overwriting.
        //   rollback   on failure the whole publication is unwound — the minted Reply cap is
        //              revoked and the record slot freed — BEFORE the reply cap is returned to
        //              the caller, so userspace observes nothing and neither a link nor a
        //              record leaks.
        //
        // Only a call with a BOUND responder registers: `responder_tid`/`replier_asid` are
        // `None` for the boot provisioning seam and for unbound reply caps, which own no
        // server incarnation to link. This is ordinary production code — it is not gated on
        // any oracle feature, and server death is not an oracle behavior.
        if let (Some(server), Some(server_asid)) = (responder_tid, replier_asid)
            && !self.register_server_reply_link(server.0, server_asid, slot, generation)
        {
            crate::yarm_log!(
                "IPC_SERVER_REPLY_LINK_REGISTER_FAIL server_tid={} server_asid={} record_index={} record_generation={} path=ordinary reason=capacity result=rolled_back",
                server.0,
                server_asid.0,
                slot,
                generation
            );
            let reply_object = CapObject::Reply {
                index: slot,
                generation,
            };
            // Revoke from exactly where Phase 2 minted: the explicit destination cnode when
            // one was given, otherwise the ACTIVE cnode (`mint_capability_for_active_cnode`).
            // Using the caller's cnode instead would miss the mint whenever the caller is not
            // the current task, and leak the cap.
            if let Some(dest) = dest_cnode.or_else(|| self.current_task_cnode()) {
                let _ = self.fast_revoke_reply_cap_in_cnode(dest, cap_id, reply_object);
            }
            self.with_ipc_state_mut(|ipc| {
                ipc.reply_caps[slot] = None;
            });
            return Err(KernelError::CapabilityFull);
        }

        crate::yarm_log!(
            "IPC_CALL_REPLY_CAP_ALLOC_DONE caller_tid={} slot={} cap={}",
            caller_tid.0,
            slot,
            cap_id.0
        );
        Ok(cap_id)
    }

    /// VFS-CORRECT1C (NR 21 `IpcCallerSession`, op 0) — the PROCESS waiting on `reply_cap`.
    ///
    /// `reply_cap` must be a reply capability in the CURRENT task's CNode whose record is still
    /// `Available`: its caller is then blocked in this exact NR 6 call, alive, and cannot have had
    /// its numeric TID reused. Returns `(thread_group_id, process_incarnation, caller_tid)`. A
    /// record already consumed, cancelled or reserved, or a caller whose incarnation no longer
    /// matches (`caller_asid`), is `InvalidCapability`; a capability that is not a reply
    /// capability is `WrongObject`.
    pub(crate) fn reply_cap_caller_session(
        &self,
        reply_cap: CapId,
    ) -> Result<(u64, u64, u64), KernelError> {
        let capability = self.resolve_send_cap_task_local(reply_cap)?;
        // The split route's order: the object kind, then the right.
        if !matches!(capability.object, CapObject::Reply { .. }) {
            return Err(KernelError::WrongObject);
        }
        if !capability.has_right(CapRights::SEND) {
            return Err(KernelError::MissingRight);
        }
        let slot = self
            .resolve_reply_index(capability.object)
            .map_err(|_| KernelError::InvalidCapability)?;
        let record = self
            .with_ipc_state(|ipc| ipc.reply_caps[slot])
            .ok_or(KernelError::InvalidCapability)?;
        if !record.reservation.is_invokable() {
            return Err(KernelError::InvalidCapability);
        }
        let caller = record.caller_tid.0;
        let caller_asid = record.caller_asid;
        self.with_tcbs(|tcbs| {
            tcbs.iter()
                .flatten()
                .find(|t| {
                    t.tid.0 == caller
                        && (caller_asid == crate::kernel::vm::Asid(0)
                            || t.asid == Some(caller_asid))
                })
                .map(|t| (t.thread_group_id.0, t.process_incarnation, caller))
                .ok_or(KernelError::InvalidCapability)
        })
    }

    /// VFS-CORRECT1C (NR 21, op 1) — how many threads of the process `(thread_group_id,
    /// process_incarnation)` are still live (not exited, dead, faulted or a bare reservation).
    /// 0 means the process is gone for good: an incarnation is never reused.
    pub(crate) fn session_live_threads(
        &self,
        thread_group_id: u64,
        process_incarnation: u64,
    ) -> u64 {
        self.with_tcbs(|tcbs| {
            tcbs.iter()
                .flatten()
                .filter(|t| {
                    t.thread_group_id.0 == thread_group_id
                        && t.process_incarnation == process_incarnation
                        && crate::kernel::task::session_thread_is_live(t.status)
                })
                .count() as u64
        })
    }

    /// Return the reply endpoint recorded in the `ReplyCapRecord` for `reply_cap`
    /// (resolved in the **current** task's cnode) without consuming or modifying the record.
    ///
    /// Used by `handle_ipc_reply` in syscall.rs to look up the reply endpoint so
    /// it can call `stash_transfer_handle` before committing to the reply.  The
    /// `ipc_reply` call itself would also validate and then consume the record, so
    /// we can safely peek here without any TOCTOU concern (both paths run single-
    /// threaded inside the kernel lock).
    pub fn reply_cap_peek_endpoint(&self, reply_cap: CapId) -> Result<CapObject, KernelError> {
        let capability = self.resolve_send_cap_task_local(reply_cap)?;
        if !capability.has_right(CapRights::SEND) {
            return Err(KernelError::MissingRight);
        }
        let slot = self.resolve_reply_index(capability.object)?;
        self.with_ipc_state(|ipc| {
            ipc.reply_caps[slot]
                .ok_or(KernelError::StaleCapability)
                .map(|rec| rec.reply_endpoint)
        })
    }

    /// Stage 188F — dispatch an `ipc_reply` delivery to a blocked recv-v2 caller
    /// through the existing 188B/188C/188D dispatch-return producers, in
    /// preference order plain → ordinary-cap → reply-cap. Runs entirely in Phase A
    /// (under the broad borrow): each producer consumes the blocked state + any
    /// transfer/reply envelope ONCE and stashes a by-value `DispatchPostWork`; the
    /// trap-entry drain then runs the seam mint + 186E copy + slot-clear + wake
    /// after the borrow drops. No seam / user-copy / cap-materialization happens
    /// here. Reuses the 188B/188C/188D producers — no duplicated delivery logic.
    ///
    /// Returns `Ok(true)` when a producer stashed post-work (caller returns Ok;
    /// Phase C does the slot-clear + wake), `Ok(false)` when no producer applied
    /// (shared-region reply, or no trap-entry drainer — caller uses the legacy
    /// path), or `Err` on a real producer error (mapped to `UserMemoryFault`,
    /// exactly as the legacy delivery failure).
    ///
    /// The replier's reply-cap record was already consumed once above (the
    /// `reply_caps[slot] = None` take), so the boundary is one-shot before any
    /// producer runs.
    fn try_ipc_reply_boundary_split(
        &mut self,
        waiter_tid: u64,
        endpoint_idx: usize,
        msg: &Message,
    ) -> Result<bool, KernelError> {
        use crate::kernel::syscall::{
            produce_blocked_waiter_ordinary_cap_delivery, produce_blocked_waiter_plain_delivery,
            produce_blocked_waiter_reply_cap_delivery,
        };
        crate::yarm_log!(
            "IPC_REPLY_BOUNDARY_SPLIT_BEGIN waiter_tid={} endpoint={}",
            waiter_tid,
            endpoint_idx
        );
        // The replier's reply-cap record was consumed once in Phase A above.
        crate::yarm_log!(
            "IPC_REPLY_BOUNDARY_REPLY_CAP_CONSUME_OK waiter_tid={}",
            waiter_tid
        );

        type Producer = fn(
            &mut KernelState,
            u64,
            usize,
            &Message,
        ) -> Result<bool, crate::kernel::syscall::SyscallError>;
        let producers: [(&str, Producer); 3] = [
            ("plain", produce_blocked_waiter_plain_delivery),
            ("ordinary_cap", produce_blocked_waiter_ordinary_cap_delivery),
            ("reply_cap", produce_blocked_waiter_reply_cap_delivery),
        ];
        for (kind, producer) in producers {
            match producer(self, waiter_tid, endpoint_idx, msg) {
                Ok(true) => {
                    crate::yarm_log!("IPC_REPLY_BOUNDARY_POST_WORK_STASH_OK kind={}", kind);
                    self.note_ipc_reply_split_delivery();
                    crate::yarm_log!(
                        "IPC_REPLY_DELIVER_TO_WAITER_CONSUMED tid={} endpoint={}",
                        waiter_tid,
                        endpoint_idx
                    );
                    crate::yarm_log!("IPC_REPLY_BOUNDARY_SPLIT_DONE result=ok kind={}", kind);
                    return Ok(true);
                }
                Ok(false) => continue,
                Err(e) => {
                    crate::yarm_log!(
                        "IPC_REPLY_BOUNDARY_SPLIT_FAIL reason=producer_error kind={} err={:?}",
                        kind,
                        e
                    );
                    return Err(KernelError::UserMemoryFault);
                }
            }
        }
        // No producer applied: shared-region reply, or no trap-entry drainer.
        crate::yarm_log!(
            "IPC_REPLY_BOUNDARY_SPLIT_DEFERRED reason=unsupported_or_no_drainer waiter_tid={}",
            waiter_tid
        );
        Ok(false)
    }

    /// Stage 193A (BROAD-IPC DECOMPOSITION): the IpcSend PLAIN waiting-receiver boundary
    /// split. Reuses the SAME 188 plain-delivery producer + trap-entry drain as
    /// [`try_ipc_reply_boundary_split`], but ONLY for the plain slice — the producer returns
    /// `Ok(false)` for any cap-transfer / reply-cap / shared-region message (those fall back
    /// to the legacy in-broad-lock `complete_blocked_recv_for_waiter`). Phase A here snapshots
    /// payload/meta by value (no user copy, no cap materialization, no `ipc_state_lock` across
    /// a copy); the drain does the copy + endpoint-slot-clear + wake AFTER the broad borrow
    /// drops. Tags the stash origin so the drain emits the IpcSend boundary markers.
    ///
    /// `Ok(true)` — snapshotted; the drain completes copy + wake (sender returns Ok).
    /// `Ok(false)` — not the plain slice / no drainer; caller uses the legacy path (the
    ///   producer consumed NOTHING before returning false).
    /// `Err(_)` — a real Phase-A error (undersized/unmapped waiter buffer) → `UserMemoryFault`,
    ///   exactly as the legacy delivery failure (the blocked state was already consumed).
    fn try_ipc_send_boundary_split_plain(
        &mut self,
        waiter_tid: u64,
        endpoint_idx: usize,
        msg: &Message,
    ) -> Result<bool, KernelError> {
        use crate::kernel::syscall::produce_blocked_waiter_plain_delivery;
        crate::yarm_log!(
            "IPC_SEND_BOUNDARY_SPLIT_BEGIN waiter_tid={} endpoint={}",
            waiter_tid,
            endpoint_idx
        );
        match produce_blocked_waiter_plain_delivery(self, waiter_tid, endpoint_idx, msg) {
            Ok(true) => {
                let cpu_idx = self.current_cpu().0 as usize;
                crate::kernel::boot::ipc_send_boundary_origin_set(cpu_idx);
                crate::yarm_log!(
                    "IPC_SEND_BOUNDARY_PLAIN_SNAPSHOT_OK waiter_tid={}",
                    waiter_tid
                );
                Ok(true)
            }
            Ok(false) => {
                crate::yarm_log!(
                    "IPC_SEND_BOUNDARY_SPLIT_DEFERRED reason=unsupported_or_no_drainer waiter_tid={}",
                    waiter_tid
                );
                Ok(false)
            }
            Err(e) => {
                crate::yarm_log!(
                    "IPC_SEND_BOUNDARY_SPLIT_FAIL reason=producer_error waiter_tid={} err={:?}",
                    waiter_tid,
                    e
                );
                Err(KernelError::UserMemoryFault)
            }
        }
    }

    /// Stage 193A: `pub(crate)` entry the IpcSend syscall handler calls for the plain
    /// waiting-receiver boundary split.
    pub(crate) fn try_ipc_send_boundary_split_plain_pub(
        &mut self,
        waiter_tid: u64,
        endpoint_idx: usize,
        msg: &Message,
    ) -> Result<bool, KernelError> {
        self.try_ipc_send_boundary_split_plain(waiter_tid, endpoint_idx, msg)
    }

    /// Stage 193C (BROAD-IPC DECOMPOSITION): the IpcSend ORDINARY cap-transfer
    /// waiting-receiver boundary split. Reuses the SAME 188C ordinary-cap producer +
    /// trap-entry executor as [`try_ipc_reply_boundary_split`], but ONLY for the ordinary
    /// cap-transfer slice — the producer returns `Ok(false)` for any plain / reply-cap /
    /// shared-region message (those fall back to the legacy in-broad-lock path). Phase A
    /// consumes the transfer envelope ONCE and snapshots object/rights/delegation-parent +
    /// payload/meta by value (NO mint, NO user copy, NO `ipc_state_lock` across a copy); the
    /// drain materializes the fresh receiver-local cap through the 186D2/186D3 seam, copies
    /// payload/meta through the 186E seam, and wakes the receiver once AFTER the broad borrow
    /// drops. Tags the stash origin so the drain emits the IpcSend-cap boundary markers.
    ///
    /// `Ok(true)` — snapshotted (envelope consumed once); the drain completes materialize +
    ///   copy + wake (sender returns Ok).
    /// `Ok(false)` — not the ordinary cap-transfer slice / no drainer; caller uses the legacy
    ///   path (the producer consumed NOTHING before returning false).
    /// `Err(_)` — a real Phase-A error (undersized/unmapped waiter buffer, missing/dead
    ///   envelope, source-cap resolution) → `UserMemoryFault`, exactly as the legacy delivery
    ///   failure (the envelope disposition matches the legacy arm).
    fn try_ipc_send_boundary_split_ordinary_cap(
        &mut self,
        waiter_tid: u64,
        endpoint_idx: usize,
        msg: &Message,
    ) -> Result<bool, KernelError> {
        use crate::kernel::syscall::produce_blocked_waiter_ordinary_cap_delivery;
        crate::yarm_log!(
            "IPC_SEND_CAP_BOUNDARY_SPLIT_BEGIN waiter_tid={} endpoint={}",
            waiter_tid,
            endpoint_idx
        );
        match produce_blocked_waiter_ordinary_cap_delivery(self, waiter_tid, endpoint_idx, msg) {
            Ok(true) => {
                let cpu_idx = self.current_cpu().0 as usize;
                crate::kernel::boot::ipc_send_cap_boundary_origin_set(cpu_idx);
                crate::yarm_log!(
                    "IPC_SEND_CAP_BOUNDARY_SNAPSHOT_OK waiter_tid={}",
                    waiter_tid
                );
                Ok(true)
            }
            Ok(false) => {
                crate::yarm_log!(
                    "IPC_SEND_CAP_BOUNDARY_SPLIT_DEFERRED reason=unsupported_or_no_drainer waiter_tid={}",
                    waiter_tid
                );
                Ok(false)
            }
            Err(e) => {
                crate::yarm_log!(
                    "IPC_SEND_CAP_BOUNDARY_SPLIT_FAIL reason=producer_error waiter_tid={} err={:?}",
                    waiter_tid,
                    e
                );
                Err(KernelError::UserMemoryFault)
            }
        }
    }

    /// Stage 193C: `pub(crate)` entry the IpcSend syscall handler calls for the ordinary
    /// cap-transfer waiting-receiver boundary split.
    pub(crate) fn try_ipc_send_boundary_split_ordinary_cap_pub(
        &mut self,
        waiter_tid: u64,
        endpoint_idx: usize,
        msg: &Message,
    ) -> Result<bool, KernelError> {
        self.try_ipc_send_boundary_split_ordinary_cap(waiter_tid, endpoint_idx, msg)
    }

    /// Stage 193D (BROAD-IPC DECOMPOSITION): the IpcSend REPLY-CAP transfer
    /// waiting-receiver boundary split. Reuses the SAME 188D reply-cap producer +
    /// trap-entry executor as [`try_ipc_reply_boundary_split`], but ONLY for the reply-cap
    /// slice — the producer returns `Ok(false)` for any plain / ordinary-cap / shared
    /// message (those fall back to the legacy in-broad-lock path). Phase A consumes the
    /// reply-cap transfer envelope ONCE and snapshots the reply object's registry
    /// coordinates (reply_index, reply_generation) + payload/meta by value (NO mint, NO IPC
    /// record, NO user copy, NO `ipc_state_lock` across a copy); the drain mints the fresh
    /// receiver-local one-shot reply cap through the rank-4 seam, records the waiter-cap
    /// through the rank-3 IPC seam, copies payload/meta through the 186E seam, and wakes the
    /// receiver once AFTER the broad borrow drops. Tags the stash origin so the drain emits
    /// the IpcSend-reply-cap boundary markers.
    ///
    /// `Ok(true)` — snapshotted (envelope consumed once); the drain completes mint + record
    ///   + copy + wake (sender returns Ok).
    /// `Ok(false)` — not the reply-cap slice / no drainer; caller uses the legacy path (the
    ///   producer consumed NOTHING before returning false).
    /// `Err(_)` — a real Phase-A error (undersized/unmapped waiter buffer, missing/dead
    ///   envelope, non-`Reply` object) → `UserMemoryFault`, exactly as the legacy delivery
    ///   failure (the envelope disposition matches the legacy arm).
    fn try_ipc_send_boundary_split_reply_cap(
        &mut self,
        waiter_tid: u64,
        endpoint_idx: usize,
        msg: &Message,
    ) -> Result<bool, KernelError> {
        use crate::kernel::syscall::produce_blocked_waiter_reply_cap_delivery;
        // OBJECT-BASED routing: the userspace IpcSend ABI carries no FLAG_REPLY_CAP
        // (handle_ipc_send tags every transfer as FLAG_CAP_TRANSFER), so a reply-cap
        // transfer is identified by the transferred cap's OBJECT being a `Reply`, not
        // by a message flag. Peek the envelope's source object WITHOUT consuming it;
        // anything but a Reply object declines (Ok(false)) so the ordinary-cap slice /
        // legacy path handles it. This runs BEFORE the ordinary-cap slice so a Reply
        // object is never mis-consumed by the ordinary producer.
        let Some(handle) = msg.transferred_cap() else {
            return Ok(false);
        };
        let is_reply_object = matches!(
            self.peek_transfer_envelope_source_object(handle.0),
            Some(CapObject::Reply { .. })
        );
        if !is_reply_object {
            return Ok(false);
        }
        crate::yarm_log!(
            "IPC_SEND_REPLY_CAP_BOUNDARY_SPLIT_BEGIN waiter_tid={} endpoint={}",
            waiter_tid,
            endpoint_idx
        );
        // The 188D producer gates on FLAG_REPLY_CAP; synthesize a reply-flagged view
        // of this message (same sender/opcode/payload/handle) so it takes the reply-cap
        // envelope + reply-object snapshot path. `Message::with_header` re-validates the
        // flag/handle pairing (a reply-cap flag requires a transfer handle — present).
        let reply_msg = match Message::with_header(
            msg.sender_tid.0,
            msg.opcode,
            Message::FLAG_REPLY_CAP,
            Some(handle.0),
            msg.as_slice(),
        ) {
            Ok(m) => m,
            Err(_) => {
                crate::yarm_log!(
                    "IPC_SEND_REPLY_CAP_BOUNDARY_SPLIT_FAIL reason=synth_msg waiter_tid={}",
                    waiter_tid
                );
                return Err(KernelError::UserMemoryFault);
            }
        };
        match produce_blocked_waiter_reply_cap_delivery(self, waiter_tid, endpoint_idx, &reply_msg)
        {
            Ok(true) => {
                let cpu_idx = self.current_cpu().0 as usize;
                crate::kernel::boot::ipc_send_reply_cap_boundary_origin_set(cpu_idx);
                crate::yarm_log!(
                    "IPC_SEND_REPLY_CAP_BOUNDARY_SNAPSHOT_OK waiter_tid={}",
                    waiter_tid
                );
                Ok(true)
            }
            Ok(false) => {
                crate::yarm_log!(
                    "IPC_SEND_REPLY_CAP_BOUNDARY_SPLIT_DEFERRED reason=unsupported_or_no_drainer waiter_tid={}",
                    waiter_tid
                );
                Ok(false)
            }
            Err(e) => {
                crate::yarm_log!(
                    "IPC_SEND_REPLY_CAP_BOUNDARY_SPLIT_FAIL reason=producer_error waiter_tid={} err={:?}",
                    waiter_tid,
                    e
                );
                Err(KernelError::UserMemoryFault)
            }
        }
    }

    /// Stage 193D: `pub(crate)` entry the IpcSend syscall handler calls for the reply-cap
    /// transfer waiting-receiver boundary split.
    pub(crate) fn try_ipc_send_boundary_split_reply_cap_pub(
        &mut self,
        waiter_tid: u64,
        endpoint_idx: usize,
        msg: &Message,
    ) -> Result<bool, KernelError> {
        self.try_ipc_send_boundary_split_reply_cap(waiter_tid, endpoint_idx, msg)
    }

    /// Stage 193D: try every IpcSend boundary split in the ONE correct order for a
    /// recv-v2-blocked receiver: plain (193A) → reply-cap object (193D) → ordinary
    /// cap (193C). Reply-cap runs BEFORE ordinary-cap because a transferred `Reply`
    /// object must not be mis-consumed by the ordinary producer (the object-based
    /// reply-cap split peeks WITHOUT consuming, so a non-Reply transfer declines and
    /// falls straight through to the ordinary slice). Returns `Ok(true)` if any slice
    /// produced a boundary snapshot (the drain completes copy/materialize + wake),
    /// `Ok(false)` if none applied (caller uses the legacy in-broad-lock path — the
    /// producers consumed NOTHING), or `Err` on a real Phase-A fault.
    pub(crate) fn try_ipc_send_boundary_split_any_pub(
        &mut self,
        waiter_tid: u64,
        endpoint_idx: usize,
        msg: &Message,
    ) -> Result<bool, KernelError> {
        match self.try_ipc_send_boundary_split_plain(waiter_tid, endpoint_idx, msg)? {
            true => return Ok(true),
            false => {}
        }
        match self.try_ipc_send_boundary_split_reply_cap(waiter_tid, endpoint_idx, msg)? {
            true => return Ok(true),
            false => {}
        }
        self.try_ipc_send_boundary_split_ordinary_cap(waiter_tid, endpoint_idx, msg)
    }

    pub fn ipc_reply(&mut self, reply_cap: CapId, msg: Message) -> Result<(), KernelError> {
        let current_tid = self.current_tid().ok_or(KernelError::TaskMissing)?;
        crate::yarm_log!("IPC_REPLY_ENTER tid={}", current_tid);
        let capability = self.resolve_send_cap_task_local(reply_cap)?;
        if !capability.has_right(CapRights::SEND) {
            return Err(KernelError::MissingRight);
        }
        let slot = match self.resolve_reply_index(capability.object) {
            Ok(slot) => slot,
            Err(err) => {
                // VFS-SESSION1 (F16): a refused reply whose record incarnation is dead frees the
                // replier's slot holding it; the refusal itself is unchanged.
                if err == KernelError::StaleCapability {
                    self.reclaim_dead_reply_slot(current_tid, reply_cap, capability.object);
                }
                return Err(err);
            }
        };
        let replier_tid = ThreadId(self.current_tid().ok_or(KernelError::TaskMissing)?);
        // Stage 199A2A: resolve the CURRENT replier's incarnation ASID before the
        // ipc-state borrow. Authorization requires the COMPLETE `{tid, asid}` identity
        // to match the identity captured when the record was created — a numeric
        // replier TID reused by a replacement task (different ASID) is rejected.
        // Numeric TID alone never authorizes a reply delivery/wake.
        let replier_asid_now = self.task_asid(replier_tid.0);
        let allowed = self.with_ipc_state(|ipc| {
            let rec = ipc.reply_caps[slot].ok_or(KernelError::StaleCapability)?;
            let tid_ok = rec.responder_tid.is_none_or(|tid| tid == replier_tid);
            // Incarnation gate: when the record bound a specific responder AND both
            // the stored and current ASIDs are known, they MUST match. A mismatch is
            // a reused-numeric-TID replacement task and is rejected. When either ASID
            // is unknown (kernel task / unresolved), the numeric-TID decision stands.
            let asid_ok = match rec.responder_tid {
                None => true,
                Some(_) => match (rec.replier_asid, replier_asid_now) {
                    (Some(stored), Some(now)) => stored == now,
                    _ => true,
                },
            };
            Ok::<_, KernelError>(tid_ok && asid_ok)
        })?;
        if !allowed {
            crate::yarm_log!(
                "IPC_REPLY_INCARNATION_REJECT replier_tid={} replier_asid={:?} record_responder={:?} record_replier_asid={:?}",
                replier_tid.0,
                replier_asid_now,
                self.with_ipc_state(|ipc| ipc.reply_caps[slot]
                    .and_then(|r| r.responder_tid)
                    .map(|t| t.0)),
                self.with_ipc_state(|ipc| ipc.reply_caps[slot].and_then(|r| r.replier_asid)),
            );
            return Err(KernelError::MissingRight);
        }
        // Stage 200D-1: the REPLY terminal outcome becomes irrevocable here (the record is
        // consumed). Close the reverse link on the same edge, using the bound replier
        // identity read off the record itself — exact on both identities, so a reused slot
        // or a replaced server incarnation is never touched.
        let record_generation = self.with_ipc_state(|ipc| ipc.reply_cap_generations[slot]);
        let _ = self.finalize_server_reply_link_for_record(slot, record_generation);
        let record = self.with_ipc_state_mut(|ipc| {
            let rec = ipc.reply_caps[slot].ok_or(KernelError::StaleCapability)?;
            ipc.reply_caps[slot] = None;
            Ok::<_, KernelError>(rec)
        })?;

        // ── No-alloc reply-cap cleanup ─────────────────────────────────────────
        // Replaces the previous revoke_capability_in_cnode() calls which allocated
        // up to 81920 bytes (Box<[Option<DelegatedCapabilityLink>; 2048]>) inside
        // collect_delegated_descendants() — causing a panic on freestanding AArch64
        // when the kernel heap was exhausted.
        //
        // The narrow fast-revoke path:
        // - performs no heap allocation
        // - does not traverse delegation trees (Reply caps are never delegated)
        // - clears exactly one cnode slot and bumps the generation
        // - returns bool for diagnostics only
        //
        // Failures are non-fatal: the global ReplyCapRecord is already consumed so
        // the reply is irrevocably committed. The worst case of a false return is a
        // leaked cnode slot, not a safety violation.
        let reply_object = capability.object;

        // Revoke the Reply cap from the replier's (current task's) cnode.
        //
        // Prefer `record.waiter_cap_id` (kernel-controlled CapId set during
        // materialization) over the user-supplied `reply_cap` argument. Both
        // should refer to the same slot, but using the kernel-recorded value
        // is more robust against a misbehaving replier passing a different CapId
        // that happens to resolve to the same Reply object.
        //
        // Fall back to `reply_cap` when `waiter_cap_id` is not set (e.g. the
        // receiver consumed the message via the legacy non-v2 recv path that
        // does not populate this field, or the materialization path was not the
        // direct-mint path).
        let replier_cap_to_revoke = record.waiter_cap_id.unwrap_or(reply_cap);
        let replier_ok = if let Some(replier_cnode) = self.current_task_cnode() {
            self.fast_revoke_reply_cap_in_cnode(replier_cnode, replier_cap_to_revoke, reply_object)
        } else {
            false
        };
        crate::yarm_log!(
            "IPC_REPLY_REPLIER_CAP_FAST_REVOKE caller_tid={} replier_tid={} cap={} waiter_cap={} expected={:?} ok={}",
            record.caller_tid.0,
            replier_tid.0,
            reply_cap.0,
            replier_cap_to_revoke.0,
            reply_object,
            replier_ok
        );
        if !replier_ok {
            // If waiter_cap_id revoke failed, attempt with user-supplied reply_cap as
            // a best-effort fallback (covers the case where waiter_cap_id wasn't set).
            if record.waiter_cap_id.is_some() && replier_cap_to_revoke.0 != reply_cap.0 {
                let fallback_ok = if let Some(replier_cnode) = self.current_task_cnode() {
                    self.fast_revoke_reply_cap_in_cnode(replier_cnode, reply_cap, reply_object)
                } else {
                    false
                };
                if fallback_ok {
                    crate::yarm_log!(
                        "IPC_REPLY_FAST_REVOKE_FAIL reason=waiter_cap_mismatch_used_fallback_reply_cap ok={}",
                        fallback_ok
                    );
                } else {
                    crate::yarm_log!(
                        "IPC_REPLY_FAST_REVOKE_FAIL reason=replier_cap_not_found_or_mismatch"
                    );
                }
            } else {
                crate::yarm_log!(
                    "IPC_REPLY_FAST_REVOKE_FAIL reason=replier_cap_not_found_or_mismatch"
                );
            }
        }

        // Revoke the Reply cap that create_reply_cap_for_caller minted into the
        // caller's cnode. record.caller_cap_id == 0 is the "not yet set" sentinel
        // (should never occur in practice; Phase-3 of create_reply_cap_for_caller
        // always updates it before returning to userspace).
        if record.caller_cap_id.0 != 0 {
            let caller_ok = if let Some(caller_cnode) = self.task_cnode(record.caller_tid.0) {
                self.fast_revoke_reply_cap_in_cnode(
                    caller_cnode,
                    record.caller_cap_id,
                    reply_object,
                )
            } else {
                false
            };
            crate::yarm_log!(
                "IPC_REPLY_CALLER_CAP_FAST_REVOKE caller_tid={} cap={} expected={:?} ok={}",
                record.caller_tid.0,
                record.caller_cap_id.0,
                reply_object,
                caller_ok
            );
            if !caller_ok {
                crate::yarm_log!(
                    "IPC_REPLY_FAST_REVOKE_FAIL reason=caller_cap_not_found_or_mismatch"
                );
            }
        }

        // ── Deliver the reply ──────────────────────────────────────────────────
        let endpoint_idx = match self.resolve_endpoint_index(record.reply_endpoint) {
            Ok(idx) => idx,
            Err(err) => return Err(err),
        };
        if let CapObject::Reply { index, generation } = capability.object {
            crate::yarm_log!(
                "IPC_REPLY_OBJECT_OK tid={} cap={} reply_index={} generation={} target_endpoint={}",
                current_tid,
                reply_cap.0,
                index,
                generation,
                endpoint_idx
            );
        }
        // Phase 1: snapshot waiter TID under ipc_state_lock — consistent with the
        // Stage 4K/4L Phase 1–5 discipline.  The lock is released before Phase 2–5
        // so it is never held across user-memory copy, cap ops, or scheduler mutation.
        let opt_waiter_tid: Option<ThreadId> =
            self.with_ipc_state(|ipc| ipc.endpoint_waiter_tid(endpoint_idx));
        if let Some(waiter_tid) = opt_waiter_tid {
            crate::yarm_log!(
                "IPC_REPLY_DELIVER_TO_WAITER tid={} endpoint={} len={}",
                waiter_tid.0,
                endpoint_idx,
                msg.len
            );
            // Phase 2: confirm recv-v2 under task_state_lock (rank 3) before
            // re-acquiring ipc_state_lock (rank 4) in Phase 4.
            // 199G-C4 §3: one owner for the recv-v2 blocked question.
            let waiter_recv_v2_blocked =
                self.with_tcbs(|tcbs| Self::task_is_recv_v2_blocked_locked(tcbs, waiter_tid.0));
            if waiter_recv_v2_blocked {
                // Stage 188F: dispatch the reply delivery to the blocked recv-v2
                // caller through the 188B/188C/188D dispatch-return producers
                // (plain → ordinary-cap → reply-cap). On a stash, the seam mint +
                // 186E user copy + slot-clear + wake all run in the trap-entry drain
                // AFTER the broad borrow drops — no seam/copy/materialization here.
                // Shared-region replies and the no-drainer case return Ok(false) and
                // fall through to the unchanged legacy path below.
                match self.try_ipc_reply_boundary_split(waiter_tid.0, endpoint_idx, &msg) {
                    Ok(true) => {
                        // Slot-clear + wake happen in Phase C (the executor),
                        // preserving the legacy order copy → clear → wake.
                        return Ok(());
                    }
                    Ok(false) => { /* unsupported / no drainer — use the legacy path */ }
                    Err(e) => return Err(e),
                }
                // Phase 3: complete delivery outside all locks (legacy path for
                // shared-region replies, or when no trap-entry drainer is active).
                match complete_blocked_recv_for_waiter(self, waiter_tid.0, &msg) {
                    Ok(()) => {
                        crate::yarm_log!(
                            "IPC_REPLY_DELIVER_TO_WAITER_CONSUMED tid={} endpoint={}",
                            waiter_tid.0,
                            endpoint_idx
                        );
                        self.note_ipc_reply_split_delivery();
                        // Phase 4: clear waiter slot under ipc_state_lock.
                        self.ipc_clear_plain_receiver_waiter_only(endpoint_idx, waiter_tid);
                        // Phase 5: wake receiver outside locks.
                        self.apply_scheduler_wake_plan(super::SchedulerWakePlan::Wake(waiter_tid))?;
                        return Ok(());
                    }
                    Err(err) => {
                        crate::yarm_log!(
                            "IPC_RECV_BLOCKED_COMPLETE_FAILED tid={} err={:?}",
                            waiter_tid.0,
                            err
                        );
                        return Err(KernelError::UserMemoryFault);
                    }
                }
            }
            crate::yarm_log!("IPC_REPLY_WAKE_CALLER tid={}", waiter_tid.0);
        }
        // Phase 3: enqueue reply and atomically snapshot receiver waiter under
        // ipc_state_lock (rank 3).  Lock released before Phase 4 scheduler mutation.
        // DIRECT3-QUEUECAP §2: delegate to the ONE queued-reply mutation owner, so the broad
        // and split routes cannot drift on what enqueueing a reply means.
        let wake_plan = self.with_ipc_state_mut(|ipc| {
            enqueue_reply_into_endpoint_locked(ipc, endpoint_idx, msg).map(|woken| {
                woken
                    .map(|w| super::SchedulerWakePlan::Wake(w.tid))
                    .unwrap_or(super::SchedulerWakePlan::None)
            })
        })?;
        // Phase 4: wake receiver outside all locks.
        self.apply_scheduler_wake_plan(wake_plan)?;
        Ok(())
    }

    pub fn destroy_endpoint(&mut self, endpoint_idx: usize) -> Result<(), KernelError> {
        let limits = self.runtime_capacity_config();
        // U6/199C: parked senders removed by the wipe below, so their envelopes can be settled
        // once after the rank-3 section releases.
        let mut orphaned_senders: [Option<SenderWaiter>; MAX_ENDPOINT_SENDER_WAITERS] =
            [const { None }; MAX_ENDPOINT_SENDER_WAITERS];
        let stranded = self.with_ipc_state_mut(|ipc| {
            if endpoint_idx >= limits.max_endpoints || ipc.endpoints[endpoint_idx].is_none() {
                return Err(KernelError::WrongObject);
            }
            ipc.endpoints[endpoint_idx] = None;
            // Stage 199D-WA3C1 (E) — REAL PRE-EXISTING BUG, fixed here.
            //
            // This used to be `ipc.endpoint_waiters[endpoint_idx] = None;`: a raw slot write that
            // bypassed the accessor family entirely, so it never released the direct-ack lease and
            // never unlinked the waiter census. The leak was permanent, because the lease is keyed
            // on the endpoint generation that the next lines advance — after which no release
            // could ever match it again.
            //
            // Order matters: remove through the central lifecycle while the OLD generation is
            // still authoritative, and only then advance it.
            let stranded = ipc.take_endpoint_waiter_record(endpoint_idx);
            // U6/199C: capture the parked SENDERS before wiping them. Each may still own a
            // transfer envelope (and a shared-region pin) that nothing can consume once the
            // endpoint is gone; they are settled once, after this rank-3 section releases.
            // SEND-TIMEOUT-ARB1: EVERY removed waiter is kept — removing it makes this
            // destruction the owner of its cycle, which it ends below.
            for (i, slot) in ipc.endpoint_sender_waiters[endpoint_idx]
                .iter_mut()
                .enumerate()
            {
                if let Some(removed) = slot.take()
                    && i < MAX_ENDPOINT_SENDER_WAITERS
                {
                    orphaned_senders[i] = Some(removed);
                }
            }
            ipc.endpoint_sender_waiters[endpoint_idx] = [None; MAX_ENDPOINT_SENDER_WAITERS];
            let mut next_generation = ipc.endpoint_generations[endpoint_idx].wrapping_add(1);
            if next_generation == 0 {
                next_generation = 1;
            }
            ipc.endpoint_generations[endpoint_idx] = next_generation;
            Ok(stranded)
        })?;
        // U6/199C: settle each removed sender's envelope exactly once, rank-3 already released.
        // Note this runs while the endpoint slot is already `None`, so the settle's endpoint
        // match is against the ENVELOPE's own recorded endpoint object — which still names this
        // index — not against a live endpoint entry.
        for removed in orphaned_senders.iter().flatten() {
            let _ = self.settle_blocked_sender_envelope(removed, endpoint_idx);
        }
        // SEND-TIMEOUT-ARB1: the waiters are gone, so no receiver or timeout can end their cycles;
        // this destruction does, after the settle, with the error a send to a destroyed endpoint
        // reports. A stale record (the cycle already over) is refused by the claim.
        let gone =
            crate::kernel::syscall::SyscallError::from(KernelError::WrongObject).code() as u64;
        for removed in orphaned_senders.iter().flatten() {
            let _ = self.complete_and_wake_blocked_sender(removed.wake_target(), gone);
        }
        // Stage 199D-WA3C1 (F) — the second half of the same defect: the parked receiver used to
        // be discarded silently, leaving it `Blocked(EndpointReceive)` on an endpoint that no
        // longer exists, with nothing that could ever wake it.
        //
        // Wake the EXACT incarnation the record named — never a numeric TID. A replacement task
        // that reused the TID under a different ASID, a receiver that already completed and is no
        // longer blocked, or one that has since re-blocked under a NEWER wait generation are all
        // different receivers, and none of them is the one this endpoint stranded.
        if let Some(record) = stranded {
            let exact = self.with_tcbs(|tcbs| {
                tcbs.iter().flatten().any(|tcb| {
                    tcb.tid == record.receiver.tid
                        && tcb.asid == Some(record.receiver.asid)
                        && tcb.blocked_recv_generation == record.wait_generation
                        && matches!(
                            tcb.status,
                            TaskStatus::Blocked(WaitReason::EndpointReceive(_))
                        )
                })
            });
            crate::yarm_log!(
                "ENDPOINT_DESTROY_WAITER_RELEASED endpoint={} tid={} asid={} wait_gen={} exact={}",
                endpoint_idx,
                record.receiver.tid.0,
                record.receiver.asid.0,
                record.wait_generation,
                u8::from(exact)
            );
            if exact {
                // The ordinary wake seam — not a new raw status writer.
                let _ = self.wake_tid_to_runnable(record.receiver.tid);
            }
        }
        self.with_fault_state_mut(|faults| {
            if faults.fault_handler_endpoint == Some(endpoint_idx) {
                faults.fault_handler_endpoint = None;
            }
        });
        Ok(())
    }

    pub fn create_endpoint(
        &mut self,
        max_depth: usize,
    ) -> Result<(usize, CapId, CapId), KernelError> {
        self.create_endpoint_with_mode(max_depth, EndpointMode::Buffered)
    }

    /// Create an endpoint and mint its send/receive capabilities into the CURRENT task's cspace.
    ///
    /// U9-SPAWN-IC1 moved the body to
    /// [`spawn_ipc_cap_txn::provision_service_endpoint_locked`], which holds IPC rank 3 and
    /// capability rank 4 together — the legal order — so the endpoint and its capabilities are now
    /// created together or not at all. Before that split this function installed the endpoint,
    /// released rank 3, and minted under rank 4; a `CapabilityFull` on either mint returned an
    /// error with the endpoint installed, named by nothing and removed by nobody.
    ///
    /// The current task's CNode is resolved HERE, under task rank 2, before either owner is
    /// acquired — the body takes it as a parameter and has no ambient current-task read of its own.
    pub fn create_endpoint_with_mode(
        &mut self,
        max_depth: usize,
        mode: EndpointMode,
    ) -> Result<(usize, CapId, CapId), KernelError> {
        let owner_cnode = self.current_task_cnode().ok_or(KernelError::TaskMissing)?;
        let limits = self.runtime_capacity_config();
        let grant =
            self.provision_service_endpoint(&super::spawn_ipc_cap_txn::ServiceEndpointRequest {
                owner_cnode,
                max_depth,
                mode,
                max_endpoints: limits.max_endpoints,
                cnode_limits: super::spawn_ipc_cap_txn::CnodeGrowthLimits {
                    slot_capacity: Self::normalize_requested_cnode_slots(
                        crate::kernel::capabilities::MAX_CAPABILITIES_PER_CSPACE,
                        limits,
                    )?,
                    max_total_cnode_slots: limits.max_total_cnode_slots,
                },
            })?;
        Ok((grant.endpoint_index, grant.send_cap, grant.recv_cap))
    }

    /// The broad acquisition wrapper for the endpoint transaction: rank 3 then rank 4, released
    /// together. Every field of the request is settled before this is called.
    pub(crate) fn provision_service_endpoint(
        &mut self,
        request: &super::spawn_ipc_cap_txn::ServiceEndpointRequest,
    ) -> Result<super::spawn_ipc_cap_txn::ServiceEndpointGrant, KernelError> {
        self.with_ipc_then_capability_mut(|ipc, capability| {
            super::spawn_ipc_cap_txn::provision_service_endpoint_locked(ipc, capability, request)
        })
    }

    pub fn create_notification(
        &mut self,
        max_depth: usize,
    ) -> Result<(usize, CapId, CapId), KernelError> {
        let max_notifications = self.runtime_capacity_config().max_notifications;
        // Slot selection, generation bump, and object storage are atomic under
        // ipc_state_lock. Capability minting happens outside the lock (cap rank
        // 4 > ipc rank 3; acquiring both simultaneously would invert lock order).
        //
        // NOTIF-LIFETIME1: the new incarnation starts with ONE reference — the creation's own
        // hold — so the object cannot vanish while its first capabilities are minted. Each mint
        // reserves its own reference through the ordinary path; the hold is given back last, so
        // the count ends equal to the capabilities that exist and a creation that minted none
        // destroys what it made.
        let (notification_idx, generation) = self.with_ipc_state_mut(|ipc| {
            let slot = ipc
                .notifications
                .iter()
                .take(max_notifications)
                .position(Option::is_none)
                .ok_or(KernelError::EndpointFull)?;
            let mut next_gen = ipc.notification_generations[slot].wrapping_add(1);
            if next_gen == 0 {
                next_gen = 1;
            }
            ipc.notification_generations[slot] = next_gen;
            // Defence-in-depth (Stage 21): a reused slot must start with no
            // stale waiter and no IRQ route inherited from a prior occupant.
            // The destruction owner already performs this teardown, but a slot
            // could also be freed by a future path that forgets to; sanitising
            // here guarantees the new notification cannot be targeted by a
            // route bound to the previous generation.
            ipc.notification_waiters[slot] = None;
            for route in ipc.irq_routes.iter_mut() {
                if route.is_some_and(|r| r.notification.index == slot) {
                    *route = None;
                }
            }
            ipc.notifications[slot] = Some(NotificationObject::new(max_depth)?);
            ipc.notification_refs[slot] = 1;
            Ok::<_, KernelError>((slot, next_gen))
        })?;
        let object = CapObject::Notification {
            index: notification_idx,
            generation,
        };

        let minted = self
            .mint_capability_for_active_cnode(Capability::new(object, CapRights::SIGNAL))
            .and_then(|signal| {
                self.mint_capability_for_active_cnode(Capability::new(object, CapRights::RECEIVE))
                    .map(|recv| (signal, recv))
            });
        // The creation hold goes back whatever happened: on success two capability references
        // remain; on a failed mint, only the capabilities that were minted keep the object.
        self.release_notification_ref(object);
        let (notification_cap, recv_cap) = minted?;
        Ok((notification_idx, notification_cap, recv_cap))
    }

    fn resolve_notification_index(&self, object: CapObject) -> Result<usize, KernelError> {
        let limits = self.runtime_capacity_config();
        match object {
            CapObject::Notification { index, generation } => self.with_ipc_state(|ipc| {
                if index >= limits.max_notifications || ipc.notifications[index].is_none() {
                    return Err(KernelError::WrongObject);
                }
                if ipc.notification_generations[index] != generation {
                    return Err(KernelError::StaleCapability);
                }
                Ok(index)
            }),
            _ => Err(KernelError::WrongObject),
        }
    }

    fn signal_notification(&mut self, route: IrqRoute, irq_line: u16) -> Result<(), KernelError> {
        // Phase 1: send signal and snapshot waiter TID under ipc_state_lock.
        // Lock released before Phase 2 (task_state_lock, rank 2) to preserve ordering.
        let opt_waiter_tid = self.with_ipc_state_mut(|ipc| {
            let notification_idx = route.notification.index;
            let notif = routed_notification_locked(ipc, route)?;
            // IRQ-DELIVERY1: saturation coalesces (never an error); only an invariant fails.
            let _signal = notif.send_irq(irq_line)?;
            Ok::<_, KernelError>(ipc.notification_waiters[notification_idx].take())
        })?;
        // Phase 2: wake waiter outside ipc_state_lock.
        //
        // Invariant (Stage 21): only a task that is still `Blocked(_)` may be
        // transitioned to `Runnable` and enqueued.  A waiter TID snapshotted
        // from `notification_waiters` can race against `exit_task` /
        // `mark_task_dead` (which clear the slot) or against a timeout that
        // already woke the task; if the slot was observed non-None but the TCB
        // is now Dead/Exited/Runnable/Running/Faulted, signalling must NOT
        // resurrect or double-enqueue it.  This mirrors the cross-CPU
        // `apply_cross_cpu_wake_task` guard and the WakeTask work-item policy.
        if let Some(record) = opt_waiter_tid {
            // U9-IRQ-UNKNOWN1 §2 — the wake now proves an IDENTITY, not a numeric TID.
            //
            // This used to find the TCB by `tid.0` and accept any `Blocked(_)`. Both halves were
            // too weak. A recycled TID names a different task entirely, and `Blocked(_)` matches
            // a futex wait, a join, a send and a receive on some other object — so a signal
            // could wake a task out of a wait nothing had completed, and the waiter this
            // notification actually had would sleep on.
            //
            // The record carries what the published block was: the exact `{tid, asid}`
            // incarnation and the `blocked_recv_generation` it committed under. All three are
            // checked, under the ONE rank-2 acquisition that performs the transition, so nothing
            // can move between the proof and the write.
            if self.wake_notification_waiter_exact(record)? {
                self.enqueue_task(record.receiver.tid.0)?;
            }
        }
        Ok(())
    }

    /// Stage 22: wake a waiter that was parked on a notification destroyed by a
    /// capability revoke / cnode teardown.
    ///
    /// `destroy_notification` snapshots and clears the waiter slot under
    /// `ipc_state_lock` (rank 3) and returns the TID so the caller can unblock it
    /// AFTER the lock is released. This must run outside both `ipc_state_lock`
    /// and `capability_state_lock` (rank 4) to preserve lock-rank ordering.
    ///
    /// Wake gating mirrors `signal_notification`: only a task still `Blocked(_)`
    /// is transitioned to `Runnable` and enqueued. A snapshotted TID can race
    /// against a timeout / exit that already moved the task out of `Blocked`, so
    /// a Dead/Exited/Runnable/Running/Faulted task must NOT be resurrected or
    /// double-enqueued. Once runnable, the woken task re-resolves its recv cap and
    /// observes the destroyed object (generation mismatch → stale error), so no
    /// extra cancellation signalling is needed here.
    pub(crate) fn wake_destroyed_notification_waiter(
        &mut self,
        record: EndpointWaiterRecord,
    ) -> Result<(), KernelError> {
        // U9-IRQ-UNKNOWN1 §2 — the SAME identity proof the signal path uses. The two wakes have
        // always had the same gating rule; they now share the owner that implements it, so the
        // rule cannot be strengthened in one and left weak in the other.
        if self.wake_notification_waiter_exact(record)? {
            self.enqueue_task(record.receiver.tid.0)?;
        }
        Ok(())
    }

    /// U9-IRQ-UNKNOWN1 §2 — prove a published notification waiter and move it to `Runnable`.
    ///
    /// ONE rank-2 acquisition performs the proof and the transition together, which is what
    /// makes it a proof rather than a precheck: nothing can move the TCB between them.
    ///
    /// Three facts are required, and each rules out a wake that the old bare-TID form allowed:
    ///
    /// * the **exact incarnation** — a recycled numeric TID is a different task;
    /// * the **exact blocked operation** — `Blocked(EndpointReceive(_))`, so a futex wait, a
    ///   join or a blocked send by the same task is not mistaken for this receive;
    /// * the **exact generation** — the same `{tid, asid}` may block on this notification,
    ///   unblock and block again, and only the block this record was published for may be woken
    ///   by it.
    ///
    /// Returns whether the caller owes an enqueue. The enqueue itself is rank 1 and is performed
    /// by the caller AFTER this acquisition has been released.
    pub(crate) fn wake_notification_waiter_exact(
        &mut self,
        record: EndpointWaiterRecord,
    ) -> Result<bool, KernelError> {
        self.with_tcbs_mut(|tcbs| {
            let Some(tcb) = tcbs
                .iter_mut()
                .flatten()
                .find(|tcb| tcb.tid == record.receiver.tid)
            else {
                // Missing TID (recycled away / never registered): silent no-op, as before.
                return Ok::<bool, KernelError>(false);
            };
            if tcb.asid.unwrap_or(crate::kernel::vm::Asid(0)) != record.receiver.asid {
                return Ok(false);
            }
            if tcb.blocked_recv_generation != record.wait_generation {
                return Ok(false);
            }
            if !matches!(
                tcb.status,
                TaskStatus::Blocked(WaitReason::EndpointReceive(_))
            ) {
                return Ok(false);
            }
            tcb.status = TaskStatus::Runnable;
            Ok(true)
        })
    }

    pub fn route_external_irq(&mut self, irq_line: u16) -> Result<(), KernelError> {
        let irq_idx = irq_line as usize;
        let route = self.with_ipc_state(|ipc| ipc.irq_routes.get(irq_idx).copied().flatten());
        let Some(route) = route else {
            return Ok(());
        };
        // Stage 21: a hardware IRQ that lands on a route whose target
        // notification was destroyed (object slot now None) is a benign no-op,
        // not an error — the IRQ simply has nowhere to be delivered. Without
        // this, a stale route surviving a destroy would turn every spurious
        // interrupt into a kernel error. `destroy_notification` clears matching
        // routes, so this is defence-in-depth for the destroy/deliver race.
        match self.signal_notification(route, irq_line) {
            Ok(()) => Ok(()),
            Err(KernelError::WrongObject) => Ok(()),
            Err(e) => Err(e),
        }
    }

    pub fn ipc_send(&mut self, send_cap: CapId, msg: Message) -> Result<(), KernelError> {
        self.ipc_send_with_optional_deadline(send_cap, msg, None)
    }

    /// U6 §5 — the send entry that can PUBLISH a blocking-send commit instead of performing it
    /// in-lock, used by the syscall producer (`handle_ipc_send`) and by nothing else.
    ///
    /// It is a separate entry rather than a flag on the existing one because the two have
    /// genuinely different contracts. `ipc_send_with_deadline` promises that when it returns,
    /// the send has either completed or the caller is already blocked — every in-kernel caller
    /// depends on that. This entry may instead return
    /// [`BlockingSendProducerOutcome::PublicationPending`], meaning "nothing is committed yet;
    /// the post-lock drain will decide", which is only meaningful to a caller that IS on the
    /// trap path and will run that drain. Making the route an explicit argument keeps a caller
    /// from accidentally acquiring a contract it cannot honour.
    pub(crate) fn ipc_send_with_deadline_publishing(
        &mut self,
        send_cap: CapId,
        msg: Message,
        timeout_ticks: u64,
    ) -> Result<BlockingSendProducerOutcome, KernelError> {
        let deadline = if timeout_ticks == 0 {
            None
        } else {
            Some(self.scheduler_tick_now().wrapping_add(timeout_ticks))
        };
        self.ipc_send_routed(
            send_cap,
            msg,
            deadline,
            BlockingSendRoute::PublicationEligible,
        )
    }

    pub fn ipc_send_with_deadline(
        &mut self,
        send_cap: CapId,
        msg: Message,
        timeout_ticks: u64,
    ) -> Result<(), KernelError> {
        let deadline = if timeout_ticks == 0 {
            None
        } else {
            Some(self.scheduler_tick_now().wrapping_add(timeout_ticks))
        };
        self.ipc_send_with_optional_deadline(send_cap, msg, deadline)
    }

    fn ipc_send_with_optional_deadline(
        &mut self,
        send_cap: CapId,
        msg: Message,
        deadline: Option<u64>,
    ) -> Result<(), KernelError> {
        // The legacy route: a blocking origin commits the block in-lock and returns
        // `Err(WouldBlock)`, exactly as before U6. `PublicationPending` is unreachable here.
        match self.ipc_send_routed(send_cap, msg, deadline, BlockingSendRoute::Legacy)? {
            BlockingSendProducerOutcome::CompletedImmediately => Ok(()),
            BlockingSendProducerOutcome::BlockedInLock => Err(KernelError::WouldBlock),
            BlockingSendProducerOutcome::PublicationPending => {
                debug_assert!(false, "the legacy send route never publishes");
                Err(KernelError::WouldBlock)
            }
        }
    }

    /// The shared body of both send entries. `route` decides ONLY what happens at the two
    /// blocking origins; every other path through this function is identical on both routes.
    fn ipc_send_routed(
        &mut self,
        send_cap: CapId,
        msg: Message,
        deadline: Option<u64>,
        route: BlockingSendRoute,
    ) -> Result<BlockingSendProducerOutcome, KernelError> {
        let capability = self.resolve_send_cap_task_local(send_cap)?;
        if !capability.has_right(CapRights::SEND) {
            return Err(KernelError::MissingRight);
        }
        if capability.object == CapObject::Kernel {
            return self
                .handle_restart_control_kernel_ipc(msg)
                .map(|()| BlockingSendProducerOutcome::CompletedImmediately);
        }

        let endpoint_idx = self.resolve_endpoint_index(capability.object)?;
        // Stage 169 (D2-GENUINE-SEND): rank-clean phase instrumentation for the
        // blocking-send path, default-off behind `yarm.d2_send_genuine=1`
        // (settable on x86_64 only). CAP phase is complete here; the block +
        // dispatch phases (and the out-of-global-lock dispatch relocation) are in
        // `block_current_on_send_with_deadline`. Immediate delivery / queued send
        // are byte-identical whether the knob is on or off.
        if crate::kernel::boot::d2_send_genuine_enabled() {
            let d2_send_tid = self.current_tid().unwrap_or(0);
            crate::yarm_log!(
                "D2_SEND_GENUINE_CANDIDATE tid={} endpoint={}",
                d2_send_tid,
                endpoint_idx
            );
            crate::yarm_log!("D2_SEND_GENUINE_PHASE_CAP_OK tid={}", d2_send_tid);
        }

        // Phase 0: snapshot endpoint mode under ipc_state_lock.
        let endpoint_mode = self
            .with_ipc_state(|ipc| {
                ipc.endpoints
                    .get(endpoint_idx)
                    .and_then(Option::as_ref)
                    .map(|e| e.mode())
            })
            .ok_or(KernelError::WrongObject)?;

        if endpoint_mode == EndpointMode::Synchronous {
            // Phase 1: snapshot waiter TID under ipc_state_lock.  Lock released before
            // Phase 2 (task_state_lock, rank 3) to preserve lock-rank ordering.
            let opt_waiter_tid: Option<ThreadId> =
                self.with_ipc_state(|ipc| ipc.endpoint_waiter_tid(endpoint_idx));
            if let Some(waiter_tid) = opt_waiter_tid {
                crate::yarm_log!(
                    "IPC_SEND_SYNC_WAITER endpoint={} waiter_tid={}",
                    endpoint_idx,
                    waiter_tid.0
                );
                self.with_ipc_state_mut(|ipc| {
                    ipc.telemetry.fastpath_attempts =
                        ipc.telemetry.fastpath_attempts.saturating_add(1);
                });
                // Phase 2: check recv-v2 under task_state_lock (rank 3), outside
                // ipc_state_lock (rank 4), to preserve lock-rank ordering.
                // 199G-C4 §3: one owner for the recv-v2 blocked question.
                let waiter_recv_v2_blocked =
                    self.with_tcbs(|tcbs| Self::task_is_recv_v2_blocked_locked(tcbs, waiter_tid.0));
                if waiter_recv_v2_blocked {
                    // Phase 3: complete delivery outside all locks (TrapFrame/user-memory write).
                    crate::yarm_log!(
                        "IPC_RECV_DELIVER_TO_WAITER tid={} endpoint={} len={} reply_cap={}",
                        waiter_tid.0,
                        endpoint_idx,
                        msg.len,
                        msg.transferred_cap().map(|c| c.0).unwrap_or(u64::MAX)
                    );
                    match complete_blocked_recv_for_waiter(self, waiter_tid.0, &msg) {
                        Ok(()) => {
                            crate::yarm_log!(
                                "IPC_RECV_DELIVER_TO_WAITER_CONSUMED tid={} endpoint={}",
                                waiter_tid.0,
                                endpoint_idx
                            );
                            crate::yarm_log!(
                                "IPC_RECV_ENQUEUE_SKIPPED_WAITER_COMPLETED endpoint={}",
                                endpoint_idx
                            );
                        }
                        Err(err) => {
                            crate::yarm_log!(
                                "IPC_RECV_BLOCKED_COMPLETE_FAILED tid={} err={:?}",
                                waiter_tid.0,
                                err
                            );
                            return Err(KernelError::UserMemoryFault);
                        }
                    }
                }
                // Phase 4: under ipc_state_lock — for legacy path enqueue message, then
                // clear waiter slot and bump telemetry.  Re-verifies waiter slot for
                // defence-in-depth.
                let wake_plan = self.ipc_try_send_sync_endpoint_only(
                    endpoint_idx,
                    waiter_tid,
                    msg,
                    waiter_recv_v2_blocked,
                )?;
                crate::yarm_log!("IPC_SEND_SYNC_WAKE_DONE waiter_tid={}", waiter_tid.0);
                // Phase 5: wake receiver outside all locks.
                self.apply_scheduler_wake_plan(wake_plan)?;
                // Phase 6: cooperative handoff outside all locks.
                let switched = self.apply_scheduler_handoff_plan(
                    super::SchedulerHandoffPlan::YieldTo(waiter_tid),
                )?;
                if switched {
                    self.with_ipc_state_mut(|ipc| {
                        ipc.telemetry.fastpath_switches =
                            ipc.telemetry.fastpath_switches.saturating_add(1);
                        ipc.telemetry.scheduler_fastpath_handoffs =
                            ipc.telemetry.scheduler_fastpath_handoffs.saturating_add(1);
                    });
                }
                crate::yarm_log!("IPC_SEND_SYNC_SWITCH_DONE waiter_tid={}", waiter_tid.0);
                return Ok(BlockingSendProducerOutcome::CompletedImmediately);
            }

            crate::yarm_log!("IPC_SEND_SYNC_NO_WAITER endpoint={}", endpoint_idx);
            return self.block_or_publish_send(
                endpoint_idx,
                send_cap,
                msg,
                deadline,
                route,
                BlockingSendOrigin::SynchronousNoWaiter,
            );
        }

        if let Some(waiter_tid) = self.with_ipc_state(|ipc| ipc.endpoint_waiter_tid(endpoint_idx)) {
            crate::yarm_log!(
                "IPC_RECV_DELIVER_TO_WAITER tid={} endpoint={} len={} reply_cap={}",
                waiter_tid.0,
                endpoint_idx,
                msg.len,
                msg.transferred_cap().map(|c| c.0).unwrap_or(u64::MAX)
            );
            // 199G-C4 §3: one owner for the recv-v2 blocked question.
            let waiter_recv_v2_blocked =
                self.with_tcbs(|tcbs| Self::task_is_recv_v2_blocked_locked(tcbs, waiter_tid.0));
            if waiter_recv_v2_blocked {
                match complete_blocked_recv_for_waiter(self, waiter_tid.0, &msg) {
                    Ok(()) => {
                        crate::yarm_log!(
                            "IPC_RECV_DELIVER_TO_WAITER_CONSUMED tid={} endpoint={}",
                            waiter_tid.0,
                            endpoint_idx
                        );
                        crate::yarm_log!(
                            "IPC_RECV_ENQUEUE_SKIPPED_WAITER_COMPLETED endpoint={}",
                            endpoint_idx
                        );
                        self.wake_waiter_for_endpoint(endpoint_idx)?;
                        return Ok(BlockingSendProducerOutcome::CompletedImmediately);
                    }
                    Err(err) => {
                        crate::yarm_log!(
                            "IPC_RECV_BLOCKED_COMPLETE_FAILED tid={} err={:?}",
                            waiter_tid.0,
                            err
                        );
                        return Err(KernelError::UserMemoryFault);
                    }
                }
            }
        }
        // 199G-C4 §3: the authoritative enqueue, shared with the off-lock route so both reach
        // the same conclusion the conservative Stage-4E screen declines to reach.
        let queued = self.with_ipc_state_mut(|ipc| {
            Self::ipc_endpoint_enqueue_authoritative_locked(ipc, endpoint_idx, msg)
        })?;
        if !queued {
            crate::yarm_log!("IPC_SEND_SYNC_NO_WAITER endpoint={}", endpoint_idx);
            return self.block_or_publish_send(
                endpoint_idx,
                send_cap,
                msg,
                deadline,
                route,
                BlockingSendOrigin::BufferedFull,
            );
        }

        self.with_ipc_state_mut(|ipc| {
            ipc.telemetry.queued_sends = ipc.telemetry.queued_sends.saturating_add(1);
        });
        self.wake_waiter_for_endpoint(endpoint_idx)?;
        if crate::kernel::boot::d2_send_genuine_enabled() {
            let d2_send_tid = self.current_tid().unwrap_or(0);
            crate::yarm_log!("D2_SEND_GENUINE_IMMEDIATE_OK tid={}", d2_send_tid);
            crate::yarm_log!("D2_SEND_GENUINE_DONE result=immediate tid={}", d2_send_tid);
        }
        Ok(BlockingSendProducerOutcome::CompletedImmediately)
    }

    pub(crate) fn note_endpoint_only_queued_send_split(&mut self) {
        self.with_ipc_state_mut(|ipc| {
            ipc.telemetry.queued_sends = ipc.telemetry.queued_sends.saturating_add(1);
        });
    }

    pub(crate) fn note_endpoint_only_queued_recv_split(&mut self) {
        self.with_ipc_state_mut(|ipc| {
            ipc.telemetry.queued_recvs = ipc.telemetry.queued_recvs.saturating_add(1);
        });
    }

    /// Stage 4K: clear `endpoint_waiters[endpoint_idx]` under `ipc_state_lock` if and only if
    /// the slot still holds `expected_receiver_tid`.  Called after `complete_blocked_recv_for_waiter`
    /// succeeds to finalise the three-phase recv-v2 split delivery.  Under the global kernel lock
    /// this always matches; the conditional re-verify is a defence-in-depth check.
    pub(crate) fn ipc_clear_plain_receiver_waiter_only(
        &mut self,
        endpoint_idx: usize,
        expected_receiver_tid: ThreadId,
    ) {
        // Stage 198E3B2B2: clear by the receiver's COMPLETE identity (tid + its current ASID) — a
        // stale slot bearing a different ASID (numeric TID reuse) is left untouched.
        let expected = ReceiverWaiterIdentity::new(
            expected_receiver_tid,
            self.task_asid(expected_receiver_tid.0).unwrap_or(Asid(0)),
        );
        self.with_ipc_state_mut(|ipc| {
            if ipc.clear_endpoint_waiter_if_identity(endpoint_idx, expected) {
                crate::yarm_log!(
                    "IPC_SEND_SPLIT_RECV_V2_CLEAR_WAITER receiver_tid={}",
                    expected_receiver_tid.0
                );
            }
        });
    }

    /// Stage 4Q: synchronous-endpoint send — clear waiter slot and (for legacy receivers)
    /// enqueue message, all under `ipc_state_lock`.
    ///
    /// Preconditions (caller must verify before this call):
    ///   - Phase 2 recv-v2 check done under task_state_lock (rank 3), outside ipc_state_lock
    ///   - if `recv_v2_completed` is true, message was already written to receiver's TrapFrame
    ///     via `complete_blocked_recv_for_waiter` outside all locks (Phase 3)
    ///
    /// Under ipc_state_lock:
    ///   - re-verifies receiver slot still holds `expected_receiver_tid` (defence-in-depth)
    ///   - for legacy (non-recv-v2): enqueues `msg` into the endpoint queue
    ///   - clears `endpoint_waiters` slot
    ///   - bumps `rendezvous_handoffs` telemetry
    ///
    /// Returns `SchedulerWakePlan::Wake(tid)` on success; caller must apply outside the lock
    /// via `apply_scheduler_wake_plan`, then optionally `apply_scheduler_handoff_plan`.
    pub(crate) fn ipc_try_send_sync_endpoint_only(
        &mut self,
        endpoint_idx: usize,
        expected_receiver_tid: ThreadId,
        msg: Message,
        recv_v2_completed: bool,
    ) -> Result<super::SchedulerWakePlan, KernelError> {
        // Stage 198E3B2B2: re-verify + clear by the receiver's COMPLETE identity (tid + current ASID).
        let expected = ReceiverWaiterIdentity::new(
            expected_receiver_tid,
            self.task_asid(expected_receiver_tid.0).unwrap_or(Asid(0)),
        );
        self.with_ipc_state_mut(|ipc| {
            // Re-verify waiter slot by full identity: defence-in-depth under the global kernel lock.
            if ipc.endpoint_waiter_identity(endpoint_idx) != Some(expected) {
                return Err(KernelError::WrongObject);
            }
            if !recv_v2_completed {
                // Legacy path: deliver message via endpoint queue.
                let Some(endpoint_storage) =
                    ipc.endpoints.get_mut(endpoint_idx).and_then(Option::as_mut)
                else {
                    return Err(KernelError::WrongObject);
                };
                let endpoint = kernel_mut(endpoint_storage);
                if endpoint.mode() != EndpointMode::Synchronous {
                    return Err(KernelError::WrongObject);
                }
                crate::yarm_log!(
                    "IPC_RECV_DELIVER_TO_WAITER tid={} endpoint={}",
                    expected_receiver_tid.0,
                    endpoint_idx
                );
                endpoint
                    .send(msg)
                    .map_err(|_| KernelError::EndpointQueueFull)?;
            }
            ipc.clear_endpoint_waiter_if_identity(endpoint_idx, expected);
            ipc.telemetry.rendezvous_handoffs = ipc.telemetry.rendezvous_handoffs.saturating_add(1);
            crate::yarm_log!(
                "IPC_SEND_SYNC_CLEAR_WAITER receiver_tid={}",
                expected_receiver_tid.0
            );
            Ok(super::SchedulerWakePlan::Wake(expected_receiver_tid))
        })
    }

    pub(crate) fn note_split_recv_v2_delivery(&mut self) {
        self.with_ipc_state_mut(|ipc| {
            ipc.telemetry.split_recv_v2_deliveries =
                ipc.telemetry.split_recv_v2_deliveries.saturating_add(1);
        });
    }

    pub(crate) fn note_ipc_call_split_delivery(&mut self) {
        self.with_ipc_state_mut(|ipc| {
            ipc.telemetry.ipc_call_split_deliveries =
                ipc.telemetry.ipc_call_split_deliveries.saturating_add(1);
        });
    }

    pub(crate) fn note_ipc_reply_split_delivery(&mut self) {
        self.with_ipc_state_mut(|ipc| {
            ipc.telemetry.ipc_reply_split_deliveries =
                ipc.telemetry.ipc_reply_split_deliveries.saturating_add(1);
        });
    }

    pub(crate) fn note_cap_transfer_recv_v2_delivery(&mut self) {
        self.with_ipc_state_mut(|ipc| {
            ipc.telemetry.cap_transfer_recv_v2_deliveries = ipc
                .telemetry
                .cap_transfer_recv_v2_deliveries
                .saturating_add(1);
        });
    }

    pub(crate) fn note_cap_transfer_stage4e_enqueued(&mut self) {
        self.with_ipc_state_mut(|ipc| {
            ipc.telemetry.cap_transfer_stage4e_enqueued = ipc
                .telemetry
                .cap_transfer_stage4e_enqueued
                .saturating_add(1);
        });
    }

    /// Stage 104 / D1: count a recv-side cap materialization serviced through
    /// the phase-separated split router (`cap_transfer_split`). Incremented
    /// only for the supported case (transfer-cap, non-reply, non-shared-region);
    /// fallback materializations keep this counter unchanged, which lets tests
    /// assert the routing decision itself.
    pub(crate) fn note_d1_split_materialize(&mut self) {
        self.with_ipc_state_mut(|ipc| {
            ipc.telemetry.d1_split_materializations =
                ipc.telemetry.d1_split_materializations.saturating_add(1);
        });
    }

    /// Stage 105 / D5: count a reply-cap recv-side materialization serviced
    /// through the phase-separated split engine. Incremented only for the
    /// supported FLAG_REPLY_CAP case routed through `cap_transfer_split`;
    /// fallback materializations (sender-waiter cap-transfer, etc.) keep
    /// this counter unchanged.
    pub(crate) fn note_d5_split_reply_materialize(&mut self) {
        self.with_ipc_state_mut(|ipc| {
            ipc.telemetry.d5_split_reply_materializations = ipc
                .telemetry
                .d5_split_reply_materializations
                .saturating_add(1);
        });
    }

    /// Stage 105 / D5: count a reply-cap split materialization that hit the
    /// mint→record race window and rolled back the mint. Incremented once
    /// per Phase B' rollback regardless of the stale subtype
    /// (`IndexOutOfRange` / `GenerationMismatch` / `SlotEmpty`).
    pub(crate) fn note_d5_split_reply_rollback(&mut self) {
        self.with_ipc_state_mut(|ipc| {
            ipc.telemetry.d5_split_reply_rollbacks =
                ipc.telemetry.d5_split_reply_rollbacks.saturating_add(1);
        });
    }

    /// Stage 105 / D2 audit helper — atomic recv-waiter publish under
    /// `ipc_state_lock` (rank 3) only.
    ///
    /// VALIDATION: D2_HELPER_ONLY — not called from any live path.
    ///
    /// Semantics:
    /// - Returns `QueueNonEmpty` if the endpoint queue is non-empty (the
    ///   caller must dequeue rather than block).
    /// - Returns `ReceiverAlreadyWaiting` if `endpoint_waiters[idx]` is
    ///   already set.
    /// - Returns `InvalidEndpoint` for an out-of-range index or a vacant
    ///   endpoint slot.
    /// - Returns `Published` after writing
    ///   `endpoint_waiters[idx] = Some(receiver_tid)`.
    ///
    /// All four outcomes are decided inside the same critical section as the
    /// write, which is the contract the D2 live split would rely on: any
    /// sender enqueuing AFTER `Published` is observed sees the waiter, and
    /// any sender enqueuing BEFORE sees `None` and writes to the queue (which
    /// flips this helper from `Published` to `QueueNonEmpty` on the next
    /// attempt — i.e. the receiver is steered to dequeue, no wake lost).
    pub(crate) fn try_publish_recv_waiter_audit_only(
        &mut self,
        endpoint_idx: usize,
        receiver: ReceiverWaiterIdentity,
        recv_cap: CapId,
    ) -> crate::kernel::recv_waiter_split::PublishWaiterOutcome {
        use crate::kernel::recv_waiter_split::PublishWaiterOutcome;
        self.with_ipc_state_mut(|ipc| {
            if endpoint_idx >= ipc.endpoints.len() {
                return PublishWaiterOutcome::InvalidEndpoint;
            }
            let endpoint = match ipc.endpoints[endpoint_idx].as_ref() {
                Some(e) => e,
                None => return PublishWaiterOutcome::InvalidEndpoint,
            };
            if endpoint.queued() > 0 {
                return PublishWaiterOutcome::QueueNonEmpty;
            }
            if ipc.endpoint_waiter_present(endpoint_idx) {
                return PublishWaiterOutcome::ReceiverAlreadyWaiting;
            }
            // Stage 199D-WA3C1: the audit-only helper has no task phase to mint a generation,
            // so it names incarnation 0 explicitly rather than inventing one.
            ipc.set_endpoint_waiter(endpoint_idx, EndpointWaiterRecord::new(receiver, 0));
            crate::yarm_log!(
                "D2_RECV_WAITER_PUBLISH_AUDIT endpoint={} tid={} asid={} recv_cap={}",
                endpoint_idx,
                receiver.tid.0,
                receiver.asid.0,
                recv_cap.0
            );
            PublishWaiterOutcome::Published
        })
    }

    /// Stage 106 / D2 LIVE primitive — atomic queue-recheck + waiter publish
    /// under `ipc_state_lock` (rank 3) only.
    ///
    /// VALIDATION: D2_LIVE_SPLIT — called from
    /// `block_current_on_receive_with_deadline` (the canonical blocking-recv
    /// path) since Stage 106.
    ///
    /// Differences from the Stage 105 audit primitive
    /// ([`Self::try_publish_recv_waiter_audit_only`]):
    ///
    /// - **Overwrite semantics for a pre-existing waiter** — byte-identical
    ///   to the pre-Stage-106 unconditional
    ///   `endpoint_waiters[idx] = Some(tid)` write. A displaced waiter is
    ///   logged (`D2_RECV_WAITER_DISPLACED`, additive marker) but the
    ///   behavior matches the canonical path exactly: last receiver wins.
    ///   This primitive therefore NEVER returns `ReceiverAlreadyWaiting`.
    /// - Returns `QueueNonEmpty` (without publishing) when a sender's message
    ///   landed in the queue — the caller drives the no-lost-wakeup unwind.
    ///   Under the serialized global lock this outcome is unreachable; it is
    ///   the future-split correctness branch.
    ///
    /// Telemetry: increments `d2_recv_waiter_publishes` on `Published`.
    pub(crate) fn publish_recv_waiter_live(
        &mut self,
        endpoint_idx: usize,
        record: EndpointWaiterRecord,
        recv_cap: CapId,
    ) -> crate::kernel::recv_waiter_split::PublishWaiterOutcome {
        use crate::kernel::recv_waiter_split::PublishWaiterOutcome;
        // U9-RX2: the POLICY (atomic queue-recheck + last-receiver-wins publish) lives in the
        // one owner below, so the off-lock twin runs the identical body through its own rank-3
        // seam rather than re-deriving it. This form contributes only the broad acquisition.
        let outcome = self.with_ipc_state_mut(|ipc| {
            publish_recv_waiter_locked(ipc, endpoint_idx, record, recv_cap)
        });
        if matches!(outcome, PublishWaiterOutcome::Published) {
            self.note_d2_recv_waiter_publish();
        }
        outcome
    }

    /// Stage 106 / D2: count a live waiter publish through
    /// [`Self::publish_recv_waiter_live`].
    pub(crate) fn note_d2_recv_waiter_publish(&mut self) {
        self.with_ipc_state_mut(|ipc| {
            ipc.telemetry.d2_recv_waiter_publishes =
                ipc.telemetry.d2_recv_waiter_publishes.saturating_add(1);
        });
    }

    /// Stage 106 / D2: count a no-lost-wakeup unwind (publish returned
    /// `QueueNonEmpty` after the scheduler block — the future-split race
    /// branch). Always 0 under the serialized global lock; the counter exists
    /// so post-seam-split smoke can detect the branch being taken.
    pub(crate) fn note_d2_publish_race_unwind(&mut self) {
        self.with_ipc_state_mut(|ipc| {
            ipc.telemetry.d2_publish_race_unwinds =
                ipc.telemetry.d2_publish_race_unwinds.saturating_add(1);
        });
    }

    /// Stage 107 / D3: count a routed VmBrk shrink invocation through
    /// `vm_brk_shrink_two_phase`. The counter is keyed off the IPC telemetry
    /// struct because that is the kernel's shared telemetry surface; no IPC
    /// state is touched by this helper. `pages_unmapped` and `shootdowns`
    /// are also accumulated for smoke-grep parity.
    pub(crate) fn note_d3_vm_brk_shrink(&mut self, pages_unmapped: usize, shootdowns: usize) {
        self.with_ipc_state_mut(|ipc| {
            ipc.telemetry.d3_vm_brk_shrink_calls =
                ipc.telemetry.d3_vm_brk_shrink_calls.saturating_add(1);
            ipc.telemetry.d3_vm_brk_shrink_pages_unmapped = ipc
                .telemetry
                .d3_vm_brk_shrink_pages_unmapped
                .saturating_add(pages_unmapped as u64);
            ipc.telemetry.d3_vm_brk_shrink_shootdowns = ipc
                .telemetry
                .d3_vm_brk_shrink_shootdowns
                .saturating_add(shootdowns as u64);
        });
    }

    /// Stage 107 / D6: count a local-CPU dispatch through the typed helper
    /// `local_dispatch_step_split`. Same telemetry-keying rationale as
    /// `note_d3_vm_brk_shrink`.
    pub(crate) fn note_d6_local_dispatch(&mut self) {
        self.with_ipc_state_mut(|ipc| {
            ipc.telemetry.d6_local_dispatch_calls =
                ipc.telemetry.d6_local_dispatch_calls.saturating_add(1);
        });
    }

    /// Stage 106 / D2 test hook: expose the private `wake_tid_to_runnable`
    /// so the executable no-lost-wakeup unwind proof
    /// (`stage106_d2_no_lost_wakeup_unwind_sequence_drains_message`) can
    /// replicate the exact unwind sequence the live path performs.
    #[cfg(test)]
    pub(crate) fn wake_tid_to_runnable_for_test(
        &mut self,
        tid: ThreadId,
    ) -> Result<(), KernelError> {
        self.wake_tid_to_runnable(tid)
    }

    fn handle_restart_control_kernel_ipc(&mut self, msg: Message) -> Result<(), KernelError> {
        if msg.opcode != PROC_OP_EXECUTE_RESTART {
            return Err(KernelError::WrongObject);
        }
        let args = ExecuteRestartRequest::decode(msg.as_slice())
            .map_err(|_| KernelError::UserMemoryFault)?;
        let status = match self.restart_task(args.tid, args.restart_token) {
            Ok(()) => ExecuteRestartReply::STATUS_OK,
            Err(KernelError::TaskMissing) => ExecuteRestartReply::STATUS_NOT_FOUND,
            Err(KernelError::WrongObject) => ExecuteRestartReply::STATUS_TOKEN_MISMATCH,
            Err(KernelError::MissingRight) => ExecuteRestartReply::STATUS_PERMISSION_DENIED,
            Err(_) => ExecuteRestartReply::STATUS_INTERNAL_UNSUPPORTED,
        };
        let reply_cap = msg.transferred_cap().ok_or(KernelError::MissingRight)?;
        let reply = Message::with_header(
            0,
            PROC_OP_EXECUTE_RESTART,
            0,
            None,
            &ExecuteRestartReply::new(status).encode(),
        )
        .map_err(|_| KernelError::UserMemoryFault)?;
        self.ipc_reply(CapId(reply_cap.0), reply)
    }

    pub fn ipc_send_fastpath(
        &mut self,
        send_cap: CapId,
        msg: Message,
    ) -> Result<IpcFastpathResult, KernelError> {
        let capability = self.resolve_send_cap_task_local(send_cap)?;
        if !capability.has_right(CapRights::SEND) {
            return Err(KernelError::MissingRight);
        }

        let endpoint_idx = self.resolve_endpoint_index(capability.object)?;
        let (endpoint_mode, waiter_tid) = self.with_ipc_state(|ipc| {
            let mode = ipc
                .endpoints
                .get(endpoint_idx)
                .and_then(Option::as_ref)
                .map(|e| e.mode());
            let waiter = ipc.endpoint_waiter_tid(endpoint_idx);
            (mode, waiter)
        });
        let endpoint_mode = endpoint_mode.ok_or(KernelError::WrongObject)?;
        let inline_sync_handoff =
            endpoint_mode == EndpointMode::Synchronous && waiter_tid.is_some();
        if !inline_sync_handoff {
            self.with_ipc_state_mut(|ipc| {
                ipc.telemetry.fastpath_attempts = ipc.telemetry.fastpath_attempts.saturating_add(1);
            });
        }

        self.ipc_send(send_cap, msg)?;

        let switched = if inline_sync_handoff {
            true
        } else if waiter_tid.is_some() {
            self.apply_scheduler_handoff_plan(super::SchedulerHandoffPlan::YieldTo(
                waiter_tid.expect("checked is_some"),
            ))?
        } else {
            false
        };

        if switched && !inline_sync_handoff {
            self.with_ipc_state_mut(|ipc| {
                ipc.telemetry.fastpath_switches = ipc.telemetry.fastpath_switches.saturating_add(1);
                ipc.telemetry.scheduler_fastpath_handoffs =
                    ipc.telemetry.scheduler_fastpath_handoffs.saturating_add(1);
            });
        }

        Ok(IpcFastpathResult {
            switched_to_waiter: switched,
        })
    }

    pub fn ipc_send_with_cap_transfer(
        &mut self,
        send_cap: CapId,
        sender_tid: ThreadId,
        opcode: u16,
        transfer_cap: CapId,
        payload: &[u8],
    ) -> Result<(), KernelError> {
        // Resolve all capabilities in the sender's cspace to keep authorization
        // task-local even for kernel-internal transfer staging paths.
        let _ = self.resolve_capability_for_task(sender_tid.0, transfer_cap)?;
        let send_capability = self.resolve_capability_for_task(sender_tid.0, send_cap)?;
        if !send_capability.has_right(CapRights::SEND) {
            return Err(KernelError::MissingRight);
        }
        let endpoint_idx = self.resolve_endpoint_index(send_capability.object)?;
        let waiter_tid = self
            .with_ipc_state(|ipc| ipc.endpoint_waiter_tid(endpoint_idx))
            .ok_or(KernelError::WouldBlock)?;
        let transfer_handle = self
            .stash_transfer_envelope(
                sender_tid,
                transfer_cap,
                send_capability.object,
                Some(waiter_tid),
                None,
            )
            .ok_or(KernelError::EndpointQueueFull)?;
        let msg = Message::with_header(
            sender_tid.0,
            opcode,
            Message::FLAG_CAP_TRANSFER,
            Some(transfer_handle),
            payload,
        )
        .map_err(map_ipc_error)?;
        if let Err(err) = self.ipc_send(send_cap, msg) {
            let _ =
                self.take_transfer_envelope(transfer_handle, send_capability.object, sender_tid);
            return Err(err);
        }
        Ok(())
    }

    /// Atomically dequeue one message from the endpoint and compact sender-waiter queue.
    ///
    /// All mutations happen under `ipc_state_lock` (rank 3).  Returns the message (if any)
    /// and a deferred wake plan to apply after the lock is released.
    ///
    /// Protocol:
    ///   1a. Dequeue from endpoint queue (scoped borrow released before step 1b).
    ///   1b. Compact sender-waiter queue: take head, shift remainder left.
    ///   2.  If message + waiter: refill endpoint with waiter's message → WakeSender.
    ///       If message, no waiter: return message → None wake.
    ///       If no message + waiter: direct delivery of waiter's message → WakeSender.
    ///       If neither: return None → None wake.
    ///
    /// U6 §2: the wake this returns is ALWAYS a blocked SENDER's — it can only come from
    /// `endpoint_sender_waiters` — so it is returned as a `SenderWakeTarget` carrying the exact
    /// blocking cycle, not as a bare `SchedulerWakePlan::Wake(tid)`. Waking such a sender
    /// without first publishing its `IpcSend` success completion would return the `WouldBlock`
    /// its saved frame still carries for a message this function has already handed to the
    /// receiver; every caller therefore applies the result through
    /// [`Self::apply_blocked_sender_wake`], which cannot skip the publication.
    pub(crate) fn ipc_recv_endpoint_take(
        &mut self,
        endpoint_idx: usize,
    ) -> Result<
        (
            Option<Message>,
            Option<crate::kernel::ipc::SenderWakeTarget>,
        ),
        KernelError,
    > {
        // U9-RECV-QUEUE1 §2: the steps this method used to spell out inline are now
        // `endpoint_take_with_refill_locked`, which the split dequeue drives too. Nothing about
        // the policy moved — the scan for the first live sender, the full left-compaction, the
        // unchanged refill and the four-way match are the same ones, in the same order, and the
        // broad owner admits every message because it has always had to.
        self.with_ipc_state_mut(
            |ipc| match endpoint_take_with_refill_locked(ipc, endpoint_idx) {
                EndpointTakeOutcome::Took { msg, wake } => Ok((Some(msg), wake)),
                EndpointTakeOutcome::Empty => Ok((None, None)),
                EndpointTakeOutcome::QueueFull => Err(KernelError::EndpointQueueFull),
                // `EndpointMissing` and `IndexOutOfRange` are the same `WrongObject` this
                // method has always raised for an absent endpoint slot.
                EndpointTakeOutcome::EndpointMissing | EndpointTakeOutcome::IndexOutOfRange => {
                    Err(KernelError::WrongObject)
                }
            },
        )
    }

    pub fn try_ipc_recv(&mut self, recv_cap: CapId) -> Result<Option<Message>, KernelError> {
        // Probe path resolves receive capability in the current task cspace.
        let capability = self.resolve_recv_cap_task_local(recv_cap)?;
        if !capability.has_right(CapRights::RECEIVE) {
            return Err(KernelError::MissingRight);
        }
        if let CapObject::Notification { .. } = capability.object {
            let notif_idx = self.resolve_notification_index(capability.object)?;
            let result = self
                .with_ipc_state_mut(|ipc| ipc.notifications[notif_idx].as_mut().map(|n| n.recv()));
            return result.ok_or(KernelError::WrongObject);
        }

        let endpoint_idx = self.resolve_endpoint_index(capability.object)?;
        let (msg, wake_plan) = self.ipc_recv_endpoint_take(endpoint_idx)?;
        self.apply_blocked_sender_wake(wake_plan)?;
        Ok(msg)
    }

    pub fn ipc_recv(&mut self, recv_cap: CapId) -> Result<Option<Message>, KernelError> {
        self.ipc_recv_with_optional_deadline(recv_cap, None)
    }

    pub fn ipc_recv_with_deadline(
        &mut self,
        recv_cap: CapId,
        timeout_ticks: u64,
    ) -> Result<Option<Message>, KernelError> {
        let deadline = if timeout_ticks == 0 {
            None
        } else {
            Some(self.scheduler_tick_now().wrapping_add(timeout_ticks))
        };
        self.ipc_recv_with_optional_deadline(recv_cap, deadline)
    }

    pub fn ipc_recv_until_deadline(
        &mut self,
        recv_cap: CapId,
        deadline_tick: u64,
    ) -> Result<Option<Message>, KernelError> {
        self.ipc_recv_with_optional_deadline(recv_cap, Some(deadline_tick))
    }

    /// NOTIF-WAITER1 — rank 2: whether `record` still names a parked receive: its exact
    /// `{tid, asid}` task is `Blocked(EndpointReceive)` under the record's wait generation.
    fn notification_record_is_parked(&self, record: EndpointWaiterRecord) -> bool {
        self.with_tcbs(|tcbs| {
            tcbs.iter().flatten().any(|tcb| {
                tcb.tid == record.receiver.tid
                    && tcb.asid.unwrap_or(crate::kernel::vm::Asid(0)) == record.receiver.asid
                    && tcb.blocked_recv_generation == record.wait_generation
                    && matches!(
                        tcb.status,
                        TaskStatus::Blocked(WaitReason::EndpointReceive(_))
                    )
            })
        })
    }

    /// NOTIF-WAITER1 — the blocking receive on a notification capability.
    ///
    /// No syscall reaches this: NR 2 and NR 5 validate an endpoint capability first, and the
    /// witness builds' notification door is the non-blocking NR 5 probe. It is the kernel's
    /// receive primitive for the object, and it obeys `notification_waiter`'s contract:
    ///
    /// 1. rank 3 — the generation-checked immediate take;
    /// 2. ranks 1 and 2 — block the current task, bumping its wait generation (the receive
    ///    family's own owner), so a signal that later finds the record can wake it;
    /// 3. rank 3 — ONE publication decision: a gone or recycled incarnation, a queued event, a
    ///    competing receiver, or publication. A competing record is tested once at rank 2: if
    ///    it no longer names a parked receive it is stale, and the decision is retaken allowing
    ///    exactly that record to be replaced;
    /// 4. every outcome but publication restores the receiver through the receive family's
    ///    unwind (`wake_tid_to_runnable`, then `dispatch_next_task`), the IPC-DISPLACE1 refusal
    ///    shape;
    /// 5. ranks 2 then 3 — a published receiver that a timeout or teardown settled in the window
    ///    before step 3 is no longer Blocked; its exact record is retracted, so it cannot stand
    ///    between the incarnation and its next receiver.
    fn notification_recv_blocking(
        &mut self,
        recv_cap: CapId,
        index: usize,
        generation: u64,
        deadline: Option<u64>,
    ) -> Result<Option<Message>, KernelError> {
        use crate::kernel::boot::notification_waiter::{
            NotificationPublishOutcome as P, publish_notification_waiter_locked,
            retract_notification_waiter_exact_locked, take_notification_event_locked,
        };
        let incarnation = crate::kernel::boot::notification_lifetime::NotificationIncarnation {
            index,
            generation,
        };
        // 1. The immediate take, against the incarnation the capability names.
        if let Some(msg) =
            self.with_ipc_state_mut(|ipc| take_notification_event_locked(ipc, incarnation))?
        {
            return Ok(Some(msg));
        }
        // 2. Block.
        let blocked_tid = self.block_current_cpu().ok_or(KernelError::TaskMissing)?;
        // U9-IRQ-UNKNOWN1 §2 — the waiter's identity is CAPTURED here, where it is true.
        //
        // The generation is bumped through the receive family's own owner before the block
        // is committed, so the record names THIS block and not a previous one by the same
        // `{tid, asid}`. Reading it afterwards would name whatever a later receive left.
        let wait_generation = self
            .bump_blocked_recv_generation(blocked_tid)
            .ok_or(KernelError::TaskMissing)?;
        let blocked_asid = self.with_tcbs_mut(|tcbs| {
            let tcb = tcbs
                .iter_mut()
                .flatten()
                .find(|tcb| tcb.tid.0 == blocked_tid)
                .ok_or(KernelError::TaskMissing)?;
            tcb.status = TaskStatus::Blocked(WaitReason::EndpointReceive(recv_cap));
            tcb.ipc_timeout_deadline = deadline;
            tcb.ipc_timeout_fired = false;
            Ok::<_, KernelError>(tcb.asid.unwrap_or(crate::kernel::vm::Asid(0)))
        })?;
        // NOTIF-WAITER1: a test-only phase handshake between "the task is Blocked" and "the
        // waiter is published" — the window a concurrent signal, timeout or teardown lands in.
        #[cfg(test)]
        notif_recv_phase_hook::run_before_publish(self);
        let record = EndpointWaiterRecord::new(
            ReceiverWaiterIdentity::new(ThreadId(blocked_tid), blocked_asid),
            wait_generation,
        );
        // 3. The publication decision. A competing record is re-tested at rank 2 once: if it no
        //    longer names a parked receive, the decision is retaken allowing exactly it to go.
        let mut outcome = self.with_ipc_state_mut(|ipc| {
            publish_notification_waiter_locked(ipc, incarnation, record, None)
        });
        if let P::ReceiverAlreadyWaiting(current) = outcome
            && !self.notification_record_is_parked(current)
        {
            crate::yarm_log!(
                "NOTIF_WAITER_STALE_RECLAIMED notification={} stale_tid={} stale_wait_generation={} tid={}",
                index,
                current.receiver.tid.0,
                current.wait_generation,
                blocked_tid
            );
            outcome = self.with_ipc_state_mut(|ipc| {
                publish_notification_waiter_locked(ipc, incarnation, record, Some(current))
            });
        }
        let answer = match outcome {
            P::Published => {
                // 5. Still the exact Blocked incarnation? Otherwise retract the exact record.
                if !self.notification_record_is_parked(record) {
                    let retracted = self.with_ipc_state_mut(|ipc| {
                        retract_notification_waiter_exact_locked(ipc, incarnation, record)
                    });
                    crate::yarm_log!(
                        "NOTIF_WAITER_RETRACTED tid={} notification={} wait_generation={} retracted={}",
                        blocked_tid,
                        index,
                        wait_generation,
                        u8::from(retracted)
                    );
                }
                let _ = self.dispatch_next_task()?;
                return Ok(None);
            }
            P::EventTaken(msg) => Ok(Some(msg)),
            P::ReceiverAlreadyWaiting(_) => Err(KernelError::EndpointQueueFull),
            P::IncarnationGone => Err(KernelError::StaleCapability),
        };
        // 4. Not published: restore the receiver.
        crate::yarm_log!(
            "NOTIF_WAITER_UNWIND tid={} notification={} reason={}",
            blocked_tid,
            index,
            match &answer {
                Ok(_) => "event_taken",
                Err(KernelError::EndpointQueueFull) => "receiver_already_waiting",
                Err(_) => "incarnation_gone",
            }
        );
        self.wake_tid_to_runnable(ThreadId(blocked_tid))?;
        let _ = self.dispatch_next_task()?;
        answer
    }

    fn ipc_recv_with_optional_deadline(
        &mut self,
        recv_cap: CapId,
        deadline: Option<u64>,
    ) -> Result<Option<Message>, KernelError> {
        let capability = self.resolve_recv_cap_task_local(recv_cap)?;
        if !capability.has_right(CapRights::RECEIVE) {
            return Err(KernelError::MissingRight);
        }
        if let CapObject::Notification { index, generation } = capability.object {
            return self.notification_recv_blocking(recv_cap, index, generation, deadline);
        }

        let endpoint_idx = self.resolve_endpoint_index(capability.object)?;
        // Stage 168 (D2-GENUINE-RECV): rank-clean phase instrumentation for the
        // canonical blocking-recv path, default-off behind `yarm.d2_recv_genuine=1`
        // (settable on x86_64 only). The phase boundaries below are the SAME
        // rank-ordered scheduler(1) → task(2) → ipc(3) → dispatch steps the path
        // already runs; the knob only exposes them live (and, with
        // `yarm.d6_genuine=1`, routes the block's dispatch through the Stage 168
        // out-of-global-lock seam where eligible). Immediate / NoWait / timeout /
        // rollback semantics are byte-identical whether the knob is on or off.
        let d2_recv_genuine = crate::kernel::boot::d2_recv_genuine_enabled();
        let d2_recv_tid = self.current_tid().unwrap_or(0);
        if d2_recv_genuine {
            crate::yarm_log!(
                "D2_RECV_GENUINE_CANDIDATE tid={} endpoint={}",
                d2_recv_tid,
                endpoint_idx
            );
            crate::yarm_log!("D2_RECV_GENUINE_PHASE_CAP_OK tid={}", d2_recv_tid);
        }
        // Phase 1: try immediate recv under ipc_state_lock.
        let (msg, wake_plan) = self.ipc_recv_endpoint_take(endpoint_idx)?;
        if d2_recv_genuine {
            crate::yarm_log!("D2_RECV_GENUINE_PHASE_IPC_LOCK tid={}", d2_recv_tid);
        }
        self.apply_blocked_sender_wake(wake_plan)?;
        if msg.is_some() {
            if d2_recv_genuine {
                crate::yarm_log!("D2_RECV_GENUINE_IMMEDIATE_OK tid={}", d2_recv_tid);
                crate::yarm_log!("D2_RECV_GENUINE_DONE result=immediate tid={}", d2_recv_tid);
            }
            return Ok(msg);
        }

        let blocked_tid =
            self.block_current_on_receive_with_deadline(endpoint_idx, recv_cap, deadline)?;
        let timed_out = self.consume_ipc_timeout_fired_for_tid(blocked_tid.0)?;
        if timed_out {
            if d2_recv_genuine {
                crate::yarm_log!("D2_RECV_GENUINE_TIMEOUT_OK tid={}", blocked_tid.0);
                crate::yarm_log!("D2_RECV_GENUINE_DONE result=timeout tid={}", blocked_tid.0);
            }
            return Ok(None);
        }
        // Phase 2: post-wake recv under ipc_state_lock (sender may have delivered directly).
        let (msg, wake_plan) = self.ipc_recv_endpoint_take(endpoint_idx)?;
        self.apply_blocked_sender_wake(wake_plan)?;
        if d2_recv_genuine {
            crate::yarm_log!("D2_RECV_GENUINE_BLOCKED_OK tid={}", blocked_tid.0);
            crate::yarm_log!(
                "D2_RECV_GENUINE_DONE result={} tid={}",
                if msg.is_some() {
                    "delivered"
                } else {
                    "woken_empty"
                },
                blocked_tid.0
            );
        }
        Ok(msg)
    }
}

/// U9-RECV-QUEUE1 §2 — THE authoritative endpoint take: dequeue one message and settle the
/// sender-waiter queue, in one rank-3 acquisition, for every owner that receives.
///
/// This is the body [`KernelState::ipc_recv_endpoint_take`] used to hold inline and the body the
/// split dequeue used to approximate. Both now drive it, which is what removes the class of bug
/// where one route's idea of "who is next" differs from the other's.
///
/// # The two halves, and the order they must run in
///
/// **The waiter step scans, it does not index.** `process_ipc_timeout_deadlines` nulls an expired
/// sender's slot in place without compacting, so `[None, Some(B), None, Some(C)]` is a state the
/// queue really reaches. Taking slot 0 unconditionally would report "no waiter" for that queue
/// and strand B and C permanently. The scan takes the first live entry and then FULLY
/// left-compacts, which is both the FIFO answer and the only compaction that stays correct when
/// the entry taken was not at the head.
///
/// **Nothing is consumed until the outcome is decided.** The head and the first live waiter are
/// both read by value first; only then does the body commit. That ordering is what lets the
/// endpoint slot's absence, an empty queue and a real take all be answered without a partial
/// mutation to undo.
///
/// # What a refill is, and what it is not
///
/// When a message is dequeued AND a waiter exists, the waiter's message is enqueued into the
/// slot the dequeue just freed — byte-identical, transfer handle intact, envelope still stashed.
/// It is *queued for a later receiver*, not delivered now, and it therefore carries no
/// materialization, mapping or registration obligation at this point; the receiver that
/// eventually takes it discharges those. This is why `admit` is not consulted for it, and why a
/// cap-bearing waiter message is an ordinary refill rather than a reason to decline.
///
/// The one case where a waiter's message IS delivered now is the empty-endpoint direct delivery,
/// and there the receiver-side obligations are the delivered message's, as for any other.
///
/// The returned wake is ALWAYS a blocked SENDER's — it can only come from
/// `endpoint_sender_waiters` — and carries that sender's exact blocking cycle, so the caller's
/// settle site cannot publish one cycle's completion against another's.
pub(crate) fn endpoint_take_with_refill_locked(
    ipc: &mut IpcSubsystem,
    endpoint_idx: usize,
) -> EndpointTakeOutcome {
    if endpoint_idx >= ipc.endpoints.len() {
        return EndpointTakeOutcome::IndexOutOfRange;
    }
    // Plan-first reads: the head message and the first LIVE waiter, both by value, neither
    // consumed. Nothing below mutates until admission has answered.
    let head_msg = match ipc.endpoints[endpoint_idx].as_ref() {
        Some(storage) => kernel_ref(storage).peek().copied(),
        None => return EndpointTakeOutcome::EndpointMissing,
    };
    let waiter_slot = ipc.endpoint_sender_waiters[endpoint_idx]
        .iter()
        .position(Option::is_some);
    let waiter = waiter_slot.map(|idx| {
        ipc.endpoint_sender_waiters[endpoint_idx][idx].expect("position guarantees Some")
    });

    if head_msg.is_none() && waiter.is_none() {
        return EndpointTakeOutcome::Empty;
    }

    // ── committed from here ────────────────────────────────────────────────────────────────
    if let Some(idx) = waiter_slot {
        let queue = &mut ipc.endpoint_sender_waiters[endpoint_idx];
        queue[idx] = None;
        // Full left-compaction: the taken entry was not necessarily the head, so a shift-by-one
        // is not enough to leave the queue dense.
        let mut write = 0;
        for read in 0..queue.len() {
            if queue[read].is_some() {
                queue[write] = queue[read].take();
                write += 1;
            }
        }
    }
    match (head_msg, waiter) {
        (Some(_), Some(w)) => {
            // Dequeue, then refill the freed slot with the waiter's message, unchanged.
            let storage = match ipc.endpoints[endpoint_idx].as_mut() {
                Some(storage) => storage,
                None => return EndpointTakeOutcome::EndpointMissing,
            };
            let endpoint = kernel_mut(storage);
            let msg = endpoint
                .recv()
                .expect("peeked endpoint message must remain queued under one acquisition");
            if endpoint.send(w.msg).is_err() {
                return EndpointTakeOutcome::QueueFull;
            }
            EndpointTakeOutcome::Took {
                msg,
                wake: Some(w.wake_target()),
            }
        }
        (Some(_), None) => {
            let storage = match ipc.endpoints[endpoint_idx].as_mut() {
                Some(storage) => storage,
                None => return EndpointTakeOutcome::EndpointMissing,
            };
            let msg = kernel_mut(storage)
                .recv()
                .expect("peeked endpoint message must remain queued under one acquisition");
            EndpointTakeOutcome::Took { msg, wake: None }
        }
        // Direct delivery: the endpoint queue is empty, so the waiter's message bypasses it.
        (None, Some(w)) => EndpointTakeOutcome::Took {
            msg: w.msg,
            wake: Some(w.wake_target()),
        },
        (None, None) => unreachable!("the empty case returned above"),
    }
}

/// U9-C — the rank-3 body of [`KernelState::ipc_try_recv_queued_plain_endpoint_only`],
/// expressed over the IPC subsystem alone so BOTH owners can drive it: the broad
/// `KernelState` method (which reaches it through `with_ipc_state_mut`) and
/// [`crate::runtime::SharedKernel::ipc_try_recv_queued_plain_endpoint_only_split`]
/// (which reaches it through `with_ipc_split_mut`). Moving the body here rather than
/// copying it is what keeps the two routes from drifting: there is exactly one dequeue +
/// two-phase refill implementation in the tree.
pub(crate) fn ipc_try_recv_queued_plain_endpoint_only_locked(
    ipc: &mut IpcSubsystem,
    endpoint_idx: usize,
) -> IpcEndpointRecvResult {
    if endpoint_idx >= ipc.endpoints.len() {
        return IpcEndpointRecvResult::Ineligible(
            IpcEndpointSplitRejectReason::EndpointIndexOutOfRange,
        );
    }
    if ipc.endpoint_waiter_present(endpoint_idx) {
        return IpcEndpointRecvResult::Ineligible(
            IpcEndpointSplitRejectReason::ReceiverWaiterPresent,
        );
    }

    // Stage 4D: peek at sender waiter queue head (position 0) before touching the
    // endpoint. Copies data so no reference is held across the endpoint borrow below.
    // U6 §7: the peek carries the waiter's EXACT blocking cycle, not just its TID —
    // the wake site must publish a completion against that cycle.
    let head_waiter: Option<(crate::kernel::ipc::SenderWakeTarget, Message)> =
        ipc.endpoint_sender_waiters[endpoint_idx][0].map(|w| (w.wake_target(), w.msg));

    // If the queue is sparse (position 0 is None but later positions are Some), the
    // gap was left by a timed-out sender; fall back to the full path which handles
    // arbitrary queue state correctly.
    if head_waiter.is_none()
        && ipc.endpoint_sender_waiters[endpoint_idx]
            .iter()
            .any(Option::is_some)
    {
        return IpcEndpointRecvResult::Ineligible(
            IpcEndpointSplitRejectReason::SenderWaiterPresent,
        );
    }

    // If a sender waiter exists at position 0, validate their message before
    // dequeuing anything — ensures we can commit to the full two-phase refill.
    if let Some((_, waiter_msg)) = head_waiter {
        let split_unsafe_flags =
            Message::FLAG_CAP_TRANSFER | Message::FLAG_CAP_TRANSFER_PLAIN | Message::FLAG_REPLY_CAP;
        if (waiter_msg.flags & split_unsafe_flags) != 0 || waiter_msg.transferred_cap().is_some() {
            return IpcEndpointRecvResult::Ineligible(
                IpcEndpointSplitRejectReason::SenderWaiterPresent,
            );
        }
    }

    // Borrow endpoint, validate mode and message, then dequeue.
    // Scoped block so the &mut Endpoint borrow ends before the sender-waiter
    // refill accesses ipc.endpoint_sender_waiters and re-borrows ipc.endpoints.
    let received = {
        let Some(endpoint_storage) = ipc.endpoints[endpoint_idx].as_mut() else {
            return IpcEndpointRecvResult::Ineligible(
                IpcEndpointSplitRejectReason::EndpointMissing,
            );
        };
        let endpoint = kernel_mut(endpoint_storage);
        if endpoint.mode() != EndpointMode::Buffered {
            return IpcEndpointRecvResult::Ineligible(
                IpcEndpointSplitRejectReason::NonBufferedEndpoint,
            );
        }
        let Some(message) = endpoint.peek().copied() else {
            return IpcEndpointRecvResult::Ineligible(IpcEndpointSplitRejectReason::EmptyQueue);
        };
        let split_unsafe_flags =
            Message::FLAG_CAP_TRANSFER | Message::FLAG_CAP_TRANSFER_PLAIN | Message::FLAG_REPLY_CAP;
        if (message.flags & split_unsafe_flags) != 0 || message.transferred_cap().is_some() {
            return IpcEndpointRecvResult::Ineligible(
                IpcEndpointSplitRejectReason::TransferOrReplyCapMessage,
            );
        }
        endpoint
            .recv()
            .expect("peeked plain endpoint message must remain queued")
    };

    // Stage 4D two-phase refill: only reached when head_waiter is Some with a
    // plain message (validated above). All mutations stay under ipc_state_lock.
    if let Some((waiter_tid, waiter_msg)) = head_waiter {
        // Phase 1a: remove first sender waiter and compact the queue.
        {
            let queue = &mut ipc.endpoint_sender_waiters[endpoint_idx];
            queue[0] = None;
            for idx in 1..queue.len() {
                queue[idx - 1] = queue[idx].take();
            }
        }
        // Phase 1b: enqueue the sender's message into the slot freed by recv.
        {
            let ep = kernel_mut(
                ipc.endpoints[endpoint_idx]
                    .as_mut()
                    .expect("endpoint must remain present after recv dequeue"),
            );
            ep.send(waiter_msg)
                .expect("one slot must be free after recv dequeue");
        }
        crate::yarm_log!(
            "IPC_RECV_SPLIT_REFILL_QUEUED waiter_tid={}",
            waiter_tid.tid.0
        );
        return IpcEndpointRecvResult::ReceivedWithSenderWake(received, waiter_tid);
    }

    IpcEndpointRecvResult::Received(received)
}

/// U9-RECV-QUEUE1 §2 — the rank-3 take for NR 2 / NR 5's off-lock delivery engine.
///
/// The dequeue and the sender-waiter settlement are [`endpoint_take_with_refill_locked`], the
/// same body the broad [`KernelState::ipc_recv_endpoint_take`] drives. One policy, two
/// acquisitions; a divergence between the two receive routes about FIFO order, about which
/// waiter is next, or about what a refill leaves behind is no longer expressible.
///
/// # What the substitution closed
///
/// Three escapes disappeared, and each was a divergence from the authoritative policy rather
/// than an obligation this route could not discharge:
///
/// * **A sparse waiter queue.** This route read slot 0 and declined whenever slot 0 was empty
///   but a later slot was not. The shared body scans for the first LIVE waiter and fully
///   left-compacts, which is what the broad owner has always done.
/// * **A cap-bearing refill message.** This route declined whenever the head waiter's message
///   carried a transfer or reply flag. That message is *queued for a later receiver* —
///   `send`-ed into the slot the dequeue frees, unchanged, envelope still stashed — so it owes
///   nothing here. The broad owner refills it without a second thought.
/// * **An empty endpoint with a live waiter.** This route reported `EmptyQueue`; the shared body
///   delivers the waiter's message directly, as the broad owner's fourth arm does.
///
/// The per-class `admit` predicate went with them. It existed to refuse the queued shared-region
/// transfer and the forbidden ordinary-transfer Reply object *before* the dequeue, because
/// neither had an owner past it; both now have one, and both are settled after the take by the
/// same owners the broad route uses. Nothing is declined by message shape any more, so there is
/// no shape to judge.
///
/// What did NOT move: the two gates the shared body has no business knowing about — a parked
/// receiver on this endpoint, and a non-buffered endpoint — are still decided here, before the
/// take, and still decline. Those are admission residuals, not dequeue policy, and they stay
/// open.
pub(crate) fn ipc_try_recv_queued_admitted_locked(
    ipc: &mut IpcSubsystem,
    endpoint_idx: usize,
) -> IpcEndpointRecvResult {
    if endpoint_idx >= ipc.endpoints.len() {
        return IpcEndpointRecvResult::Ineligible(
            IpcEndpointSplitRejectReason::EndpointIndexOutOfRange,
        );
    }
    // U9-RECV-BLOCK1 §2 — the last two gates go, and neither had a canonical counterpart.
    //
    // **A parked RECEIVER is not a reason to refuse a dequeue.** The canonical take
    // (`endpoint_take_with_refill_locked`, which the broad `ipc_recv` drives) never asks whether
    // an endpoint has a receiver waiter — the waiter table governs PUBLICATION, not consumption,
    // and its policy is canonical last-receiver-wins: `publish_recv_waiter_locked` DISPLACES an
    // existing waiter through the explicit CLAIM(Teardown) → CANCEL → RETIRE transition rather
    // than refusing. Refusing the take here was a split-only exclusivity rule that the broad
    // route does not have, and inventing one is exactly what this settlement must not do.
    //
    // The state is reachable but narrow: a published waiter implies an EMPTY queue (publication
    // itself refuses `QueueNonEmpty`), so the only case where this gate changed an answer is a
    // parked receiver WITH a parked sender — where canonical delivers the sender's message
    // directly to whoever asks, and the parked receiver stays parked. That is now what happens.
    //
    // **A non-buffered endpoint is not a receive-side distinction.** `Endpoint::recv` is
    // mode-agnostic, and every mode-specific branch lives on the SEND side
    // (`ipc_state.rs:7585/8123`); the canonical receive path reads no mode at all. So this gate
    // also had no counterpart. It is not replaced by rendezvous support, because the population
    // cannot be constructed: `create_endpoint` is `create_endpoint_with_mode(_, Buffered)` and
    // every production caller uses it — the only `Synchronous` constructions in the tree are four
    // call sites inside `#[cfg(test)] mod tests`, and no syscall creates an endpoint at all.
    // `production_endpoints_are_buffered_only` re-derives that from source.
    match endpoint_take_with_refill_locked(ipc, endpoint_idx) {
        EndpointTakeOutcome::Took { msg, wake: None } => IpcEndpointRecvResult::Received(msg),
        EndpointTakeOutcome::Took {
            msg,
            wake: Some(wake),
        } => {
            crate::yarm_log!("IPC_RECV_SPLIT_CAP_REFILL_QUEUED waiter_tid={}", wake.tid.0);
            IpcEndpointRecvResult::ReceivedWithSenderWake(msg, wake)
        }
        EndpointTakeOutcome::Empty => {
            IpcEndpointRecvResult::Ineligible(IpcEndpointSplitRejectReason::EmptyQueue)
        }
        EndpointTakeOutcome::EndpointMissing => {
            IpcEndpointRecvResult::Ineligible(IpcEndpointSplitRejectReason::EndpointMissing)
        }
        EndpointTakeOutcome::IndexOutOfRange => {
            IpcEndpointRecvResult::Ineligible(IpcEndpointSplitRejectReason::EndpointIndexOutOfRange)
        }
        EndpointTakeOutcome::QueueFull => {
            IpcEndpointRecvResult::Ineligible(IpcEndpointSplitRejectReason::EndpointQueueFull)
        }
    }
}

/// U9-C — the rank-3 body of [`KernelState::ipc_try_recv_queued_with_cap_transfer`], for the
/// same reason as its plain sibling above: one implementation, two owners.
/// U9-XFER1 §3 — the NON-CONSUMING half of
/// [`ipc_try_recv_queued_with_cap_transfer_locked`], for NR 30 `RecvSharedV3`.
///
/// Runs exactly the same eligibility gates in exactly the same order — index range, receiver
/// waiter, head sender waiter, the sender-refill cap-flag guard, endpoint presence and buffered
/// mode — and then *peeks* the head instead of dequeuing it. Nothing is mutated on any path.
///
/// This is what lets NR 30 do every fallible thing it must do — mint the transferred capability,
/// resolve the object, map its pages, register the active-transfer entry — BEFORE the message is
/// consumed and the sender is settled. Before this existed, the dequeue came first and every one
/// of those failures destroyed the message and woke the sender while returning an error to the
/// receiver.
///
/// The peeked `Message` is `Copy` and `PartialEq`, so the commit
/// ([`commit_peeked_recv_with_cap_transfer_locked`]) can prove the head is still the one this
/// transaction planned around before it consumes anything.
pub(crate) fn ipc_peek_queued_with_cap_transfer_locked(
    ipc: &mut IpcSubsystem,
    endpoint_idx: usize,
) -> IpcEndpointPeekResult {
    if endpoint_idx >= ipc.endpoints.len() {
        return IpcEndpointPeekResult::Ineligible(
            IpcEndpointSplitRejectReason::EndpointIndexOutOfRange,
        );
    }
    if ipc.endpoint_waiter_present(endpoint_idx) {
        return IpcEndpointPeekResult::Ineligible(
            IpcEndpointSplitRejectReason::ReceiverWaiterPresent,
        );
    }
    let head_waiter: Option<(crate::kernel::ipc::SenderWakeTarget, Message)> =
        ipc.endpoint_sender_waiters[endpoint_idx][0].map(|w| (w.wake_target(), w.msg));
    if head_waiter.is_none()
        && ipc.endpoint_sender_waiters[endpoint_idx]
            .iter()
            .any(Option::is_some)
    {
        return IpcEndpointPeekResult::Ineligible(
            IpcEndpointSplitRejectReason::SenderWaiterPresent,
        );
    }
    if let Some((_, waiter_msg)) = head_waiter {
        let split_unsafe_flags =
            Message::FLAG_CAP_TRANSFER | Message::FLAG_CAP_TRANSFER_PLAIN | Message::FLAG_REPLY_CAP;
        if (waiter_msg.flags & split_unsafe_flags) != 0 || waiter_msg.transferred_cap().is_some() {
            return IpcEndpointPeekResult::Ineligible(
                IpcEndpointSplitRejectReason::SenderWaiterPresent,
            );
        }
    }
    let Some(endpoint_storage) = ipc.endpoints[endpoint_idx].as_mut() else {
        return IpcEndpointPeekResult::Ineligible(IpcEndpointSplitRejectReason::EndpointMissing);
    };
    let endpoint = kernel_mut(endpoint_storage);
    if endpoint.mode() != EndpointMode::Buffered {
        return IpcEndpointPeekResult::Ineligible(
            IpcEndpointSplitRejectReason::NonBufferedEndpoint,
        );
    }
    let Some(message) = endpoint.peek() else {
        return IpcEndpointPeekResult::Ineligible(IpcEndpointSplitRejectReason::EmptyQueue);
    };
    IpcEndpointPeekResult::Peeked(*message)
}

/// U9-XFER1 §3 — the COMMIT half: consume the message this transaction peeked, and only that one.
///
/// Re-runs the same gates (they can have changed since the peek — this is one rank-3 acquisition,
/// not a continuation of the earlier one) and then compares the head against `expected` before
/// dequeuing. If the head is a different message, another receiver took the one this transaction
/// planned around, and NOTHING is consumed: the caller compensates what it built and reports the
/// ABI's existing "nothing for you right now" outcome.
///
/// The identity check is the same discipline U9-VM-ENTRY1-S §0 established for
/// `settle_displaced_hold`: name what you took, and act only if it is still that. `Message` is
/// structurally compared, so two byte-identical messages from the same sender are
/// interchangeable — dequeuing either is equally correct, which is exactly what the check needs
/// to be sound.
///
/// Everything after the identity check is the unchanged tail of
/// [`ipc_try_recv_queued_with_cap_transfer_locked`]: dequeue, then refill from the head sender
/// waiter and hand its wake target back for the caller to apply outside rank 3.
pub(crate) fn commit_peeked_recv_with_cap_transfer_locked(
    ipc: &mut IpcSubsystem,
    endpoint_idx: usize,
    expected: &Message,
) -> IpcEndpointRecvResult {
    match ipc_peek_queued_with_cap_transfer_locked(ipc, endpoint_idx) {
        IpcEndpointPeekResult::Peeked(head) if head == *expected => {}
        IpcEndpointPeekResult::Peeked(_) => {
            // Someone else took it. Not an error in the endpoint — an ordinary lost race.
            return IpcEndpointRecvResult::Ineligible(IpcEndpointSplitRejectReason::EmptyQueue);
        }
        IpcEndpointPeekResult::Ineligible(reason) => {
            return IpcEndpointRecvResult::Ineligible(reason);
        }
    }
    ipc_try_recv_queued_with_cap_transfer_locked(ipc, endpoint_idx)
}

pub(crate) fn ipc_try_recv_queued_with_cap_transfer_locked(
    ipc: &mut IpcSubsystem,
    endpoint_idx: usize,
) -> IpcEndpointRecvResult {
    if endpoint_idx >= ipc.endpoints.len() {
        return IpcEndpointRecvResult::Ineligible(
            IpcEndpointSplitRejectReason::EndpointIndexOutOfRange,
        );
    }
    if ipc.endpoint_waiter_present(endpoint_idx) {
        return IpcEndpointRecvResult::Ineligible(
            IpcEndpointSplitRejectReason::ReceiverWaiterPresent,
        );
    }

    // U6 §7: the peek carries the waiter's EXACT blocking cycle, not just its TID —
    // the wake site must publish a completion against that cycle.
    let head_waiter: Option<(crate::kernel::ipc::SenderWakeTarget, Message)> =
        ipc.endpoint_sender_waiters[endpoint_idx][0].map(|w| (w.wake_target(), w.msg));

    if head_waiter.is_none()
        && ipc.endpoint_sender_waiters[endpoint_idx]
            .iter()
            .any(Option::is_some)
    {
        return IpcEndpointRecvResult::Ineligible(
            IpcEndpointSplitRejectReason::SenderWaiterPresent,
        );
    }

    // Reject if the SENDER'S refill message is cap-flagged (unchanged guard).
    if let Some((_, waiter_msg)) = head_waiter {
        let split_unsafe_flags =
            Message::FLAG_CAP_TRANSFER | Message::FLAG_CAP_TRANSFER_PLAIN | Message::FLAG_REPLY_CAP;
        if (waiter_msg.flags & split_unsafe_flags) != 0 || waiter_msg.transferred_cap().is_some() {
            return IpcEndpointRecvResult::Ineligible(
                IpcEndpointSplitRejectReason::SenderWaiterPresent,
            );
        }
    }

    let received = {
        let Some(endpoint_storage) = ipc.endpoints[endpoint_idx].as_mut() else {
            return IpcEndpointRecvResult::Ineligible(
                IpcEndpointSplitRejectReason::EndpointMissing,
            );
        };
        let endpoint = kernel_mut(endpoint_storage);
        if endpoint.mode() != EndpointMode::Buffered {
            return IpcEndpointRecvResult::Ineligible(
                IpcEndpointSplitRejectReason::NonBufferedEndpoint,
            );
        }
        let Some(_message) = endpoint.peek() else {
            return IpcEndpointRecvResult::Ineligible(IpcEndpointSplitRejectReason::EmptyQueue);
        };
        // Cap-transfer check intentionally omitted — caller handles materialization.
        endpoint
            .recv()
            .expect("peeked endpoint message must remain queued")
    };

    if let Some((waiter_tid, waiter_msg)) = head_waiter {
        {
            let queue = &mut ipc.endpoint_sender_waiters[endpoint_idx];
            queue[0] = None;
            for idx in 1..queue.len() {
                queue[idx - 1] = queue[idx].take();
            }
        }
        {
            let ep = kernel_mut(
                ipc.endpoints[endpoint_idx]
                    .as_mut()
                    .expect("endpoint must remain present after recv dequeue"),
            );
            ep.send(waiter_msg)
                .expect("one slot must be free after recv dequeue");
        }
        crate::yarm_log!(
            "IPC_RECV_SPLIT_CAP_REFILL_QUEUED waiter_tid={}",
            waiter_tid.tid.0
        );
        return IpcEndpointRecvResult::ReceivedWithSenderWake(received, waiter_tid);
    }

    IpcEndpointRecvResult::Received(received)
}

/// NOTIF-WAITER1 — test-only phase handshake for the blocking notification receive. A test arms
/// one closure; the receive runs it once, after the receiver is Blocked and before its waiter is
/// published, so a signal, a teardown or a slot reuse can be placed exactly in that window.
#[cfg(test)]
pub(crate) mod notif_recv_phase_hook {
    extern crate std;
    use core::cell::RefCell;

    type Hook = alloc::boxed::Box<dyn FnMut(&mut crate::kernel::boot::KernelState)>;

    std::thread_local! {
        static BEFORE_PUBLISH: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub(crate) fn arm(hook: Hook) {
        BEFORE_PUBLISH.with(|h| *h.borrow_mut() = Some(hook));
    }

    pub(crate) fn run_before_publish(state: &mut crate::kernel::boot::KernelState) {
        let hook = BEFORE_PUBLISH.with(|h| h.borrow_mut().take());
        if let Some(mut hook) = hook {
            hook(state);
        }
    }
}
