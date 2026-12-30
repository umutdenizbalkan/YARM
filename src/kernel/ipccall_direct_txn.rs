// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! Stage 199A2B2D — the composed OFF-LOCK NR6 `IpcCallDirectRequest` transaction.
//!
//! [`SharedKernel::ipc_call_direct_request_txn`] delivers a direct request to an
//! exact committed-blocked recv-v2 server ENTIRELY off the broad `&mut KernelState`
//! lock, composing the accepted split seams: the owned reply-record reservation
//! (`reserve/bind/commit/cancel_direct_reply_record_split`), the rank-4 provisional
//! reply-cap mint (`sr_mint_split` / `sr_revoke_split`), and the commit that delivers into the
//! sleeping receiver (VM-COPYOUT3, `boot::parked_delivery`: `store_direct_request_split` /
//! `store_direct_reply_split`), followed by `sr_commit_blocked_receiver_split` and
//! `sr_enqueue_committed_receiver_split`. `ReplyCapRecord` remains the
//! sole reply authority; the owned [`AckLease`](super::ipccall_direct::AckLease)
//! governs single delivery.
//!
//! Ordering (Part 3/4): reserve → mint → bind → one hold that takes the exact waiter and writes
//! payload and metadata → commit server (Runnable, wake plan) → record `Reserved→Available` →
//! scheduler enqueue LAST. The record becomes `Available` before the rank-1 enqueue,
//! and a server cannot dispatch until enqueued — so a server never runs with a
//! `Reserved` record. No fallible op runs after the enqueue.

use crate::kernel::boot::KernelError;
use crate::kernel::capabilities::{CapId, CapObject};
use crate::kernel::ipccall_direct::{AckLease, BlockedServerAck, IpcCallDirectSnapshot};
use crate::runtime::{ReceiverCommit, ReceiverEnqueue, SharedKernel};

/// IPC-LEASE1 — where a direct delivery lands: the destination set of the receive the
/// transaction OWNS, never an acknowledgement's copy of it on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DirectDestination {
    pub(crate) payload_ptr: usize,
    pub(crate) meta_ptr: usize,
}

impl DirectDestination {
    /// The claimed receive's destinations, iff the acknowledgement describes exactly that
    /// receive's destination set and a delivery of `payload_len` bytes plus the recv-v2
    /// metadata fits within its bounds. `None` is a decline before any mutation.
    ///
    /// `claimed` is `None` only in the `nc-f3-direct-unclaimed` negative control, which owns no
    /// receive; it is bounded against the acknowledgement's own description.
    pub(crate) fn for_claimed_receive(
        claimed: Option<&crate::kernel::boot::ClaimedReceive>,
        ack_payload_ptr: usize,
        ack_payload_len: usize,
        ack_meta_ptr: usize,
        ack_meta_len: usize,
        payload_len: usize,
    ) -> Option<Self> {
        let ack = (ack_payload_ptr, ack_payload_len, ack_meta_ptr, ack_meta_len);
        let owned = claimed.map_or(ack, |c| {
            (
                c.state.payload_user_ptr,
                c.state.payload_user_len,
                c.state.meta_user_ptr,
                c.state.meta_user_len,
            )
        });
        let (payload_ptr, payload_bound, meta_ptr, meta_bound) = owned;
        if owned != ack
            || payload_ptr == 0
            || meta_ptr == 0
            || payload_len > payload_bound
            || meta_bound < crate::kernel::syscall::IPC_RECV_META_V2_ENCODED_LEN
        {
            return None;
        }
        Some(Self {
            payload_ptr,
            meta_ptr,
        })
    }
}

/// Success payload of a committed direct request transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IpcCallDirectSuccess {
    pub(crate) record_index: usize,
    pub(crate) record_generation: u64,
    pub(crate) server_reply_cap: CapId,
    /// The CPU the woken server was **actually enqueued on**, as reported by the rank-1 enqueue
    /// itself. This is the authority for the post-transaction wake decision: comparing it to the
    /// enqueueing CPU is what distinguishes a local enqueue (no IPI) from a genuine remote one
    /// (exactly one IPI, aimed here). It is never assumed and never derived from a selector.
    pub(crate) wake_target_cpu: crate::kernel::scheduler::CpuId,
}

/// Failure classification. Every variant leaves the server blocked with a valid
/// waiter, no usable reply authority, and zero wake; retryable variants restore the
/// acknowledgement lease, terminal (server-gone) variants discard it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
// Constructed on freestanding targets, where the transaction runs; a hosted `lib`
// build compiles no route to it, so the variants look unconstructed there.
#[allow(dead_code)]
pub(crate) enum IpcCallDirectError {
    /// No exact committed blocked server — canonical `WouldBlock`, no mutation, no
    /// queued fallback. Lease restored.
    WouldBlock,
    /// The caller `{tid,asid}` no longer matches (replacement/exit). Lease restored.
    CallerGone,
    /// SEND endpoint cap resolution failed.
    SendEndpoint(KernelError),
    /// The reply-endpoint RECEIVE cap resolution failed.
    ReplyEndpoint(KernelError),
    /// The SEND endpoint generation changed vs. the acknowledgement. Lease restored.
    EndpointGenerationChanged,
    /// IPC-ACCOUNT1: the reverse-link probe refused — the server cannot take on another owed
    /// reply now. That is all the probe establishes: its link may be occupied (it blocked again
    /// while still owing a reply), or it may be exiting or no longer this incarnation.
    ReverseLinkUnavailable,
    /// The reply-record table yielded no slot.
    RecordFull,
    /// The server has no registered cnode.
    ServerCnodeMissing,
    /// The provisional server-local reply-cap mint failed (e.g. server CNode full).
    MintFailed,
    /// The request payload copy to the server faulted. Server stays blocked/retryable.
    PayloadCopyFault,
    /// The recv-v2 metadata copy to the server faulted. Server stays blocked/retryable.
    MetaCopyFault,
    /// VM-COPYOUT3: a page of the server's output could not be made private now. Nothing was
    /// written; the request is queued and the server receives it itself.
    ReceiverNotReady,
    /// The exact endpoint waiter was changed/missing at claim time (slot untouched). The claim
    /// and the writes are one step: nothing was written.
    WaiterLost,
    /// The server exited/was replaced after the claim — terminal, lease discarded.
    ServerGone,
    /// The infallible record commit unexpectedly failed (defensive; unreachable for
    /// an exact live reservation).
    RecordCommitFailed,
    /// The lease was not `ClaimedByWork` by this work item (duplicate/aliased drain).
    LeaseNotClaimed,
    /// Stage 199D: the final rank-1 placement was REFUSED, carrying the scheduler's OWN
    /// reason rather than collapsing five different facts into one. The whole publication is
    /// rolled back — the server is `Blocked` on its exact original recv cap with its waiter
    /// restored once, holds no scheduler membership, and owns no record, cap or link — and NO
    /// success, and therefore no wake target, exists. Retryable.
    EnqueueRejected(crate::kernel::scheduler::SchedulerError),
    /// Stage 199D: the placement was refused with **pre-existing scheduler membership** that
    /// could not be atomically reconciled — the receiver is `current` (it may already have
    /// observed the publication), duplicated, or vanished from the queue it was reported in.
    /// The externally visible authority (record, cap, link) is reclaimed, but **no claim is
    /// made that the receiver was restored**: it is deliberately left as found rather than
    /// forced `Blocked` on top of live scheduler membership. Terminal.
    EnqueueRejectedUnreconciled(crate::kernel::scheduler::WithdrawOutcome),
    /// Stage 199D: the receiver held scheduler membership while still `Blocked` with a committed
    /// waiter — an INVARIANT VIOLATION, detected before the first userspace-observable mutation.
    /// Nothing was copied, minted, bound, reserved, claimed or transitioned, and the
    /// acknowledgement is DISCARDED rather than re-armed. Fail-closed and terminal: no claim is
    /// made that the receiver is restored or unplaced.
    ReceiverMembershipViolation,
}

/// Bounded, owned post-work item published by the x86 trap-entry gate and drained
/// post-lock (Stage 199A2B2F). Contains ONLY owned data — the caller identity +
/// endpoint CapIds + payload bytes are inside `snapshot`, and the claimed
/// acknowledgement is captured by value with its `ack_seq` claim token. No userspace
/// payload pointer survives here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DirectRequestPostWork {
    pub(crate) snapshot: IpcCallDirectSnapshot,
    pub(crate) ack: BlockedServerAck,
    pub(crate) ack_seq: u64,
}

/// IPC-ACCOUNT1 / IPC-SF09 — what became of the published acknowledgement when a drain ended.
/// It is the store's answer to this transaction's own re-arm, not a counter difference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LeaseRearm {
    /// No re-arm was attempted: the request was delivered, or the transaction discarded the
    /// lease because the receive it names is gone, or it never held the lease.
    NotAttempted,
    /// The store re-armed the acknowledgement; the receive can be claimed again.
    Rearmed,
    /// The re-arm was attempted and the store refused it: the receive ended, or its publication
    /// was superseded, after the transaction looked.
    Refused,
}

impl LeaseRearm {
    /// The `rearm=` value of the hand-off line.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::NotAttempted => "none",
            Self::Rearmed => "rearmed",
            Self::Refused => "refused",
        }
    }
}

/// One finished direct-request drain: the transaction's outcome, and what the acknowledgement
/// store did with its lease. Only the outcome decides anything; `rearm` is reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub(crate) struct DirectRequestDrain {
    pub(crate) outcome: Result<IpcCallDirectSuccess, IpcCallDirectError>,
    pub(crate) rearm: LeaseRearm,
}

use crate::kernel::boot::parked_delivery::{
    DirectWaiter, ParkedOutput, ParkedReceive, ParkedRefusal,
};

impl SharedKernel {
    /// Drain one owned direct-request post-work item post-lock: run the accepted
    /// transaction, then reconcile the GLOBAL published-acknowledgement claim with the
    /// in-transaction lease disposition — a retryable rollback (lease returned to
    /// `Available`) re-arms the published ack for another drain; success or a stale
    /// discard leaves it claimed (consumed). Does not duplicate the transaction body.
    /// `executing_cpu` is the CPU actually running this drain, threaded explicitly from the
    /// trap/post-lock boundary (`try_split_ipccall_direct_into_frame`'s `cpu`). It is the sole
    /// authority for the remote-wake decision below; the process-global ambient
    /// `scheduler.current_cpu` is never consulted.
    pub(crate) fn drain_direct_request_post_work(
        &self,
        executing_cpu: crate::kernel::scheduler::CpuId,
        work: &DirectRequestPostWork,
    ) -> DirectRequestDrain {
        // The remote-wake decision below exists on freestanding x86_64 (IPI) and AArch64
        // (reschedule SGI) only; everywhere else the explicit CPU is deliberately unused. Discarded here rather than renamed, so the
        // parameter keeps its contract name at every call site.
        #[cfg(not(all(
            not(feature = "hosted-dev"),
            any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "riscv64"
            )
        )))]
        let _ = executing_cpu;
        let mut lease = AckLease::new_available();
        // The published ack was claimed at trap-entry publication; re-establish the
        // ClaimedByWork token for the transaction.
        let _ = lease.claim(work.ack_seq);
        let result =
            self.ipc_call_direct_request_txn(&work.snapshot, &work.ack, &mut lease, work.ack_seq);
        let rearm = if !lease.is_available() {
            LeaseRearm::NotAttempted
        } else if crate::kernel::boot::ipccall_direct_ack::restore(work.ack_seq) {
            // Retryable pre-claim rollback: the published acknowledgement is claimable again.
            LeaseRearm::Rearmed
        } else {
            LeaseRearm::Refused
        };
        if let Ok(success) = result {
            // Stage 199A2B4: a genuine off-lock request delivery completed — emit the NR6
            // live success + retirement markers (one-shot; no-op unless the x86 oracle
            // feature+selector are both active).
            crate::kernel::boot::emit_ipccall_direct_request_live_markers();
            // Stage 199D — the post-enqueue REMOTE-WAKE decision.
            //
            // The woken server was enqueued on `success.wake_target_cpu`, reported by the rank-1
            // enqueue itself. A wake IPI is needed only when that target is a DIFFERENT CPU from
            // the one running this drain: a local enqueue lands on our own run queue and the
            // ordinary dispatcher picks it up.
            //
            // This decision used to read `x86_ipccall_direct_smp_request_enabled()` — a global
            // oracle selector — and unconditionally aim at a hardcoded CPU 1. While the NR6
            // production default was off, the oracle's single request was the only traffic that
            // reached here, so it fired once and looked correct. Once the default was enabled
            // (`fcfc55e3`), EVERY ordinary direct request in the boot fired it too: 53 ordinary
            // local completions plus the one genuine CPU0→CPU1 oracle delivery = the 54 remote-wake
            // IPIs the seal rejected. The selector was never authority for "is this wake remote?".
            //
            // Now the enqueue's own committed target decides, so ordinary local traffic sends
            // nothing regardless of any selector, and a real remote enqueue is woken on its
            // authoritative home CPU rather than an assumed one. Strictly after the enqueue commit:
            // the transaction has returned `Ok` and no fallible work follows.
            //
            // U3 (canonical 203C): the "which CPU is running this drain?" half of that comparison
            // used to read the process-global ambient `scheduler.current_cpu`. That is not this
            // drain's identity: it is a single field any CPU may retarget, so two otherwise
            // identical `-smp 2` boots disagreed about whether the very same enqueue was remote.
            // It is now `executing_cpu`, threaded explicitly from the trap boundary. There is no
            // ambient fallback: if the caller has no CPU there is no drain.
            let _ = success;
            #[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
            {
                let enqueueing_cpu = executing_cpu;
                if success.wake_target_cpu != enqueueing_cpu {
                    // QEMU-SMP1-ACCEPTANCE §4: the committed remote delivery and, after the ICR
                    // write, the wake request — recorded (observation only) into the request
                    // oracle's transaction record. The helpers decide nothing.
                    crate::kernel::boot::record_smp_request_delivery(
                        work,
                        enqueueing_cpu,
                        success.wake_target_cpu,
                    );
                    crate::kernel::boot::ipccall_direct_smp_request_note_delivered();
                    crate::arch::x86_64::smp::send_reschedule_ipi_to(
                        enqueueing_cpu,
                        success.wake_target_cpu,
                    );
                    crate::kernel::boot::record_smp_request_ipi_sent(
                        work,
                        enqueueing_cpu,
                        success.wake_target_cpu,
                    );
                }
            }
            // QEMU-SMP2 §2: the AArch64 half of the same decision. The committed target decides;
            // the GICv2 owner refuses (writing nothing) a target that never published its
            // interface, so a wake-only AP outside `yarm.ap_user_dispatch=1` is never signalled.
            #[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
            if success.wake_target_cpu != executing_cpu {
                let _ = crate::arch::aarch64::smp::send_reschedule_sgi(
                    executing_cpu,
                    success.wake_target_cpu,
                );
            }
            // QEMU-SMP3: the RISC-V half. The SBI IPI owner publishes the work before it asks the
            // firmware to interrupt the target, and refuses (sending nothing) a target that never
            // published itself ready — so a wake-only secondary outside `yarm.ap_user_dispatch=1`
            // is never signalled.
            #[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
            if success.wake_target_cpu != executing_cpu {
                let _ = crate::arch::riscv64::ipi::send_reschedule(
                    executing_cpu,
                    success.wake_target_cpu,
                );
            }
        }
        DirectRequestDrain {
            outcome: result,
            rearm,
        }
    }

    /// True iff the EXACT original server is still committed-blocked and its endpoint
    /// waiter identity + generation are intact — the sole condition under which a
    /// rolled-back acknowledgement lease may be RESTORED (retryable). Any drift
    /// (server exited / incarnation changed / endpoint generation changed / waiter now
    /// another identity or missing) makes it `false`, so the lease is discarded.
    ///
    /// IPC-LEASE1: "the exact original server" includes the exact RECEIVE. A server that is
    /// blocked again in a LATER receive is not the receive this acknowledgement was published
    /// for — that receive is gone — so its acknowledgement is discarded, never re-armed.
    fn direct_server_exact_still_blocked(&self, ack: &BlockedServerAck) -> bool {
        self.sr_prevalidate_blocked_receiver_split(ack.server.tid.0, ack.server.asid)
            && self.endpoint_waiter_receive_is_split_read(
                ack.endpoint_index,
                ack.endpoint_generation,
                ack.server,
                ack.receive_generation,
            )
            // Stage 199D: `Blocked` + an intact waiter is NOT sufficient. A task that is also
            // queued or current is in an inconsistent state, and re-arming an acknowledgement
            // against it would hand that state to the next drain.
            //
            // SCHED-LOCK2B: on the acknowledged incarnation's home alone, against its stamp. A
            // `Stale` answer (TID reused, same address space included) is not "absent": the
            // acknowledgement then describes no live server and is discarded.
            && self.incarnation_home_membership_split_read(
                ack.server.tid.0,
                ack.server_incarnation,
            ) == crate::runtime::HomeMembership::Absent
    }

    /// Stage 199D — the COMPLETE rollback of a direct-request publication that has already
    /// passed the waiter claim and the receiver commit.
    ///
    /// Undoes every mutation in exact reverse order of publication:
    ///
    /// | # | published | undone by |
    /// |---|---|---|
    /// | 11b | reverse link registered | `unregister_server_reply_link_split` (only when THIS transaction registered it) |
    /// | 6/7 | provisional server-local reply cap | `sr_revoke_split` |
    /// | 11 | record `Reserved → Available` | `reclaim_undelivered_direct_reply_record_split` (IPC-ROLLBACK1) |
    /// | 10 | server `Blocked → Runnable` | `sr_uncommit_blocked_receiver_split` |
    /// | 4c | the receive claimed (F3) | `restore_claimed_receive_split` |
    /// | 9 | endpoint waiter claimed | `sr_restore_endpoint_waiter_split` |
    ///
    /// IPC-ROLLBACK1 — the record is retired by the exact-ownership reclaim, not by
    /// `cancel_direct_reply_record_split`: after step (11) the record is `Available`, which the
    /// generic cancel (a `Reserved`-only operation) silently left in place — one leaked slot per
    /// failed publication, until the caller exited. See [`Self::reclaim_failed_publication_record`].
    ///
    /// Order matters twice. The record and cap go first, so no reply authority is reachable at
    /// any instant when the server could be scheduled — it cannot be, since it is never enqueued,
    /// but the ordering makes that independent of the enqueue. And the receiver must be returned
    /// to `Blocked` **before** the waiter is restored: `sr_restore_endpoint_waiter_split`
    /// prevalidates that the task is exactly blocked, so restoring first would simply fail.
    ///
    /// The payload and metadata already copied into the server's buffers at (8) are not undone —
    /// they cannot be. They are also never *observed*: the server returns to `Blocked` with no
    /// reply cap and no record, so it never returns from `recv` on the strength of them, and
    /// whichever delivery or timeout eventually completes it overwrites those same buffers.
    ///
    /// Returns `true` iff the server is exactly blocked again with its waiter reinstalled — the
    /// condition under which the acknowledgement may be RESTORED for a later retry rather than
    /// discarded. The caller settles the lease; this never touches it.
    ///
    /// BL5a-2 — `server_reply_deadline` is the registration the commit took off the server. The
    /// uncommit puts it back on the restored wait; a server that cannot be restored never waits
    /// on it again, so it is retired.
    #[allow(clippy::too_many_arguments)]
    fn rollback_direct_request_after_commit(
        &self,
        ack: &BlockedServerAck,
        claim: &crate::runtime::WaiterClaim,
        claimed: Option<&crate::kernel::boot::ClaimedReceive>,
        server_recv_cap: Option<CapId>,
        server_reply_deadline: Option<crate::kernel::deadline_token::DeadlineTokenHandle>,
        caller: crate::kernel::boot::ReceiverWaiterIdentity,
        link_registered: bool,
        server_cnode: crate::kernel::capabilities::CNodeId,
        server_cap: CapId,
        reply_object: CapObject,
        idx: usize,
        rgen: u64,
    ) -> bool {
        let _ = self.reclaim_failed_publication_record(
            ack,
            caller,
            link_registered,
            server_cnode,
            server_cap,
            reply_object,
            idx,
            rgen,
        );
        let Some(recv_cap) = server_recv_cap else {
            let _ = self.retire_taken_reply_deadline_split(server_reply_deadline);
            // The wait reason was not captured, so the exact blocked state cannot be
            // reconstructed. Everything externally visible is still reclaimed above; the
            // acknowledgement will be discarded rather than restored.
            //
            // Stage 199D-WA3C2: the ownership claim is settled on EVERY exit of this helper,
            // including the ones that restore nothing — an unsettled claim would wedge the
            // endpoint index against a server that is about to be retried on it.
            let _ = self.sr_cancel_endpoint_waiter_claim_split(claim);
            return false;
        };
        if !self.sr_uncommit_blocked_receiver_split(
            ack.server.tid.0,
            ack.server.asid,
            recv_cap,
            server_reply_deadline,
        ) {
            let _ = self.sr_cancel_endpoint_waiter_claim_split(claim);
            return false;
        }
        // F3 — the receive is `Blocked` again: return its claimed state BEFORE its waiter is
        // republished, so no delivery can find the waiter while the receive is unclaimable.
        if let Some(claimed) = claimed {
            let _ = self.restore_claimed_receive_split(claimed);
        }
        // A successful restore settles the claim itself (`Claimed → Available`, waiter
        // republished as the SAME incarnation). A failed one leaves it live, so cancel it.
        if self.sr_restore_endpoint_waiter_split(claim) {
            true
        } else {
            let _ = self.sr_cancel_endpoint_waiter_claim_split(claim);
            false
        }
    }

    /// IPC-ROLLBACK1 — settle the reply authority of a publication that committed its record
    /// (step 11) and then failed before delivery, in this order:
    ///
    /// 1. the reverse link, only if THIS transaction registered it (11b). If the exact link is no
    ///    longer there, a server-death teardown detached it and now owns the record: the record
    ///    is left to that owner (`None`).
    /// 2. the provisional server cap, so nothing resolves to the record any more;
    /// 3. the record itself, through the exact-ownership reclaim, which re-validates — in the
    ///    same rank-3 section that clears the slot — that no reply, terminal claimant, parked
    ///    death or later incarnation has taken it.
    ///
    /// Every refusal is a typed outcome and a failure-only marker, never a silent leak: the
    /// record then belongs to the owner the outcome names, which releases it.
    #[allow(clippy::too_many_arguments)]
    fn reclaim_failed_publication_record(
        &self,
        ack: &BlockedServerAck,
        caller: crate::kernel::boot::ReceiverWaiterIdentity,
        link_registered: bool,
        server_cnode: crate::kernel::capabilities::CNodeId,
        server_cap: CapId,
        reply_object: CapObject,
        idx: usize,
        rgen: u64,
    ) -> Option<crate::kernel::boot::UndeliveredRecordReclaim> {
        let link_settled = !link_registered
            || self.unregister_server_reply_link_split(
                ack.server.tid.0,
                ack.server.asid,
                idx,
                rgen,
            );
        self.sr_revoke_split(server_cnode, server_cap, reply_object);
        let outcome = link_settled.then(|| {
            self.reclaim_undelivered_direct_reply_record_split(
                idx, rgen, caller, ack.server, server_cap,
            )
        });
        if outcome != Some(crate::kernel::boot::UndeliveredRecordReclaim::Reclaimed) {
            crate::yarm_log!(
                "IPC_DIRECT_REQUEST_RECORD_RECLAIM_REFUSED server_tid={} record_index={} record_generation={} outcome={:?} result=left_to_owner",
                ack.server.tid.0,
                idx,
                rgen,
                outcome
            );
        }
        outcome
    }

    /// Settle the acknowledgement lease after a PRE-waiter-claim failure: restore it
    /// (retryable) only when the exact original server + waiter remain intact,
    /// otherwise discard it (a stale acknowledgement can never be resurrected).
    fn settle_lease_pre_claim(&self, ack: &BlockedServerAck, lease: &mut AckLease, seq: u64) {
        if self.direct_server_exact_still_blocked(ack) {
            let _ = lease.restore(seq);
        } else {
            lease.discard();
        }
    }

    /// Run the composed off-lock direct NR6 request transaction. `lease` must already
    /// be `ClaimedByWork { commit_seq: lease_commit_seq }` (claimed at post-work
    /// publication). On success the lease is `Consumed` and the server is enqueued
    /// exactly once; on failure the lease is restored (retryable) or discarded
    /// (server gone) and every provisional artifact is reclaimed.
    pub(crate) fn ipc_call_direct_request_txn(
        &self,
        snapshot: &IpcCallDirectSnapshot,
        ack: &BlockedServerAck,
        lease: &mut AckLease,
        lease_commit_seq: u64,
    ) -> Result<IpcCallDirectSuccess, IpcCallDirectError> {
        // (0) The acknowledgement must be committed/well-formed, else non-mutating
        // WouldBlock — never a queued fallback. Checked FIRST and touches NOTHING (the
        // lease is not fabricated or restored): in production no lease is claimed
        // without a committed acknowledgement.
        if !ack.is_committed() {
            return Err(IpcCallDirectError::WouldBlock);
        }

        // The lease must be held by THIS work item — a duplicate drain cannot proceed.
        if !matches!(lease, AckLease::ClaimedByWork { commit_seq } if *commit_seq == lease_commit_seq)
        {
            return Err(IpcCallDirectError::LeaseNotClaimed);
        }

        // (1) revalidate caller {tid,asid}.
        if self.task_asid_for_tid_split_read(snapshot.caller.tid.0) != snapshot.caller.asid.0 as u64
        {
            self.settle_lease_pre_claim(ack, lease, lease_commit_seq);
            return Err(IpcCallDirectError::CallerGone);
        }

        // (2) resolve SEND endpoint; it must name the acknowledged request endpoint
        // (exact index + generation).
        let send_endpoint = match self
            .resolve_endpoint_send_cap_split_read(snapshot.caller.tid.0, snapshot.send_endpoint_cap)
        {
            Ok(o) => o,
            Err(e) => {
                self.settle_lease_pre_claim(ack, lease, lease_commit_seq);
                return Err(IpcCallDirectError::SendEndpoint(e));
            }
        };
        match send_endpoint {
            CapObject::Endpoint { index, generation }
                if index == ack.endpoint_index && generation == ack.endpoint_generation => {}
            CapObject::Endpoint { index, .. } if index == ack.endpoint_index => {
                self.settle_lease_pre_claim(ack, lease, lease_commit_seq);
                return Err(IpcCallDirectError::EndpointGenerationChanged);
            }
            _ => {
                self.settle_lease_pre_claim(ack, lease, lease_commit_seq);
                return Err(IpcCallDirectError::WouldBlock);
            }
        }

        // (3) resolve caller reply-endpoint RECEIVE cap → reply endpoint object.
        let reply_endpoint = match self.resolve_endpoint_recv_cap_split_read(
            snapshot.caller.tid.0,
            snapshot.reply_endpoint_cap,
        ) {
            Ok(snap) => snap.endpoint,
            Err(e) => {
                self.settle_lease_pre_claim(ack, lease, lease_commit_seq);
                return Err(IpcCallDirectError::ReplyEndpoint(e));
            }
        };

        // (4) require the exact committed blocked server (still Blocked(EndpointReceive)
        // with the exact {tid,asid}). No mutation, no queued fallback on a miss.
        if !self.sr_prevalidate_blocked_receiver_split(ack.server.tid.0, ack.server.asid) {
            self.settle_lease_pre_claim(ack, lease, lease_commit_seq);
            return Err(IpcCallDirectError::WouldBlock);
        }

        // (4a) Stage 199D — the EARLY membership check, before the FIRST userspace-observable
        // mutation. Everything below this point is observable: (5) publishes a record another
        // transaction can see, (6)/(7) put a provisional capability in the SERVER's own cnode,
        // and (8) writes the server's user memory. A check placed after those cannot support
        // retry or authority restoration, because a receiver reported `RefusedCurrent` may
        // already be executing and may already have read them.
        //
        // A legitimate `Blocked` receiver holding a committed waiter cannot acquire scheduler
        // membership — nothing can wake it while both are true — so a positive result here is an
        // INVARIANT VIOLATION, not a retryable `WouldBlock`. Nothing has been mutated, so there
        // is nothing to unwind; the acknowledgement is DISCARDED rather than re-armed, because
        // re-arming would hand the same broken state to the next drain.
        //
        // SCHED-LOCK2B: answered on the server incarnation's HOME alone (one 1L, rank 2 nested)
        // against the stamp the acknowledgement carries, instead of a 64-cell scan. By H-HOME
        // (§20.5) a membership can only be there. A changed identity is the same non-mutating
        // refusal as a server that is no longer exactly blocked at (4): settle and `WouldBlock`.
        match self.incarnation_home_membership_split_read(ack.server.tid.0, ack.server_incarnation)
        {
            crate::runtime::HomeMembership::Absent => {}
            crate::runtime::HomeMembership::Present => {
                lease.discard();
                crate::yarm_log!(
                    "IPC_DIRECT_REQUEST_MEMBERSHIP_VIOLATION server_tid={} phase=pre_mutation result=failed_closed",
                    ack.server.tid.0
                );
                return Err(IpcCallDirectError::ReceiverMembershipViolation);
            }
            crate::runtime::HomeMembership::Stale => {
                self.settle_lease_pre_claim(ack, lease, lease_commit_seq);
                return Err(IpcCallDirectError::WouldBlock);
            }
        }

        // (4b) VM-COPYOUT3A — THE SERVER'S PLACE in its run queue, promised before the claim, as
        // every other delivery into a sleeper does it. Without one nothing has been written yet,
        // and the request follows normal admission. The place used to be asked for last: a full
        // queue then undid a request whose bytes were in the server's buffers already.
        let mut place = self.reserve_ipc_wake_split(ack.server.tid.0, self.executing_cpu_split());
        if place.is_none() {
            self.settle_lease_pre_claim(ack, lease, lease_commit_seq);
            return Err(IpcCallDirectError::ReceiverNotReady);
        }

        // (4c) F3 — CLAIM THE RECEIVE, before the first mutation. The acknowledgement lease says
        // which server this request may go to; it is not the receive's owner. Every delivery
        // into a blocked receive owns it through ONE token — its `blocked_recv_state`, taken for
        // the exact receive this endpoint's waiter record names, at its wait generation — and
        // this route now takes that same token. Losing it (another delivery owns the receive)
        // is a decline before any mutation: the request follows normal endpoint admission (the
        // queued lane), never a second delivery into the same buffers.
        #[cfg(not(feature = "nc-f3-direct-unclaimed"))]
        let claimed = {
            // IPC-LEASE1: the claim names the acknowledgement's OWN receive. A server blocked again
            // in a later receive is a different operation: the claim fails, nothing is written,
            // and the request follows normal admission. Holding the claim is what keeps that
            // receive this transaction's through every receiver-visible write below.
            let Some(claimed) = self.claim_endpoint_receive_split(
                ack.endpoint_index,
                Some(ack.endpoint_generation),
                ack.server.tid.0,
                Some(ack.server.asid),
                Some(ack.receive_generation),
            ) else {
                crate::yarm_log!(
                    "IPCCALL_DIRECT_RECEIVE_CLAIM_LOST server_tid={} endpoint={} result=admit",
                    ack.server.tid.0,
                    ack.endpoint_index
                );
                self.release_unused_place_split(place);
                self.settle_lease_pre_claim(ack, lease, lease_commit_seq);
                return Err(IpcCallDirectError::WouldBlock);
            };
            // The ack (published by this receive, released with its record) and claim name it.
            #[cfg(feature = "nr6-settle-witness")] // VR1-F2: the probe's paired first holds here
            crate::kernel::nr6_settle_witness::after_direct_claim(self, ack, snapshot.caller.tid.0);
            Some(claimed)
        };
        // NEGATIVE CONTROL (`nc-f3-direct-unclaimed`): the pre-F3 route, which never claims the
        // receive it writes into.
        #[cfg(feature = "nc-f3-direct-unclaimed")]
        let claimed: Option<crate::kernel::boot::ClaimedReceive> = None;

        let result = self.ipc_call_direct_request_txn_claimed(
            snapshot,
            ack,
            lease,
            lease_commit_seq,
            reply_endpoint,
            claimed.as_ref(),
            &mut place,
        );
        self.release_unused_place_split(place);
        // F3 — an undelivered claim goes back, exactly and only while it is still that receive
        // (a rollback that already returned it, or a receive that moved on, makes this a no-op).
        if result.is_err()
            && let Some(claimed) = &claimed
        {
            let _ = self.restore_claimed_receive_split(claimed);
            // A sender that met this receive while it was claimed queued its message and left the
            // wake to this route (`wake_waiter_for_endpoint_split`). The receive did not take this
            // request, so it is woken now — exactly as that sender would have woken it — and its
            // next receive takes the queued message first, before this request is admitted behind
            // it. A no-op unless the receive is blocked again with its state and its record.
            if self.endpoint_has_queued_split_read(ack.endpoint_index) {
                let _ = self
                    .wake_waiter_for_endpoint_split(self.executing_cpu_split(), ack.endpoint_index);
            }
        }
        result
    }

    /// The direct request transaction from (4b) on, for a receive this route has claimed
    /// (`claimed`; `None` only in the `nc-f3-direct-unclaimed` control).
    #[allow(clippy::too_many_arguments)]
    fn ipc_call_direct_request_txn_claimed(
        &self,
        snapshot: &IpcCallDirectSnapshot,
        ack: &BlockedServerAck,
        lease: &mut AckLease,
        lease_commit_seq: u64,
        reply_endpoint: CapObject,
        claimed: Option<&crate::kernel::boot::ClaimedReceive>,
        place: &mut Option<crate::runtime::IpcWakePlacement>,
    ) -> Result<IpcCallDirectSuccess, IpcCallDirectError> {
        // (4d) IPC-LEASE1 — the DESTINATIONS are the claimed receive's own. The receive state
        // this route owns (F3) is the authority for where its delivery lands; the
        // acknowledgement must describe exactly that receive, and the delivery must fit it.
        // Checked here, before the first mutation, so a mismatch or an oversize delivery is a
        // plain decline: the request follows normal admission, and the legacy delivery owns
        // whatever an oversize message means to the receiver.
        //
        // HARD-STOP A (see (8)): what the server observes is the CANONICAL receiver-visible
        // projection, so that is what is bounded.
        let delivery = crate::kernel::syscall::ipc_recv_core::project_recv_delivery_parts(
            crate::kernel::syscall::OPCODE_INLINE,
            crate::kernel::ipc::Message::FLAG_REPLY_CAP,
            snapshot.caller.tid.0,
            snapshot.payload(),
        );
        let Some(dest) = DirectDestination::for_claimed_receive(
            claimed,
            ack.payload_user_ptr,
            ack.payload_user_len,
            ack.meta_user_ptr,
            ack.meta_user_len,
            delivery.app_payload.len(),
        ) else {
            crate::yarm_log!(
                "IPCCALL_DIRECT_DESTINATION_REFUSED server_tid={} endpoint={} rgen={} result=admit",
                ack.server.tid.0,
                ack.endpoint_index,
                ack.receive_generation
            );
            self.settle_lease_pre_claim(ack, lease, lease_commit_seq);
            return Err(IpcCallDirectError::WouldBlock);
        };

        // (4b) Stage 200D-1: RESERVE reverse-link capacity BEFORE anything becomes
        // externally visible. The record slot below is `Reserved` (not invokable), but
        // failing the link registration only at step (11b) would mean the record had
        // already been published `Available` in the failing window. Probing here keeps the
        // externally atomic order: both resources are known-available before either is
        // published, so every failure from this point leaves zero live records, zero live
        // links, no visible request and no enqueued server.
        //
        // The probe also rejects a server incarnation that has already committed to exit,
        // so an exiting server can never have a request exposed to it.
        if !self.can_reserve_server_reply_link_split(ack.server.tid.0, ack.server.asid) {
            self.settle_lease_pre_claim(ack, lease, lease_commit_seq);
            return Err(IpcCallDirectError::ReverseLinkUnavailable);
        }

        // (5) reserve one ReplyCapRecord slot (Reserved → NOT externally invokable).
        let (idx, rgen) = match self.reserve_direct_reply_record_split(
            snapshot.caller,
            ack.server,
            reply_endpoint,
        ) {
            Ok(v) => v,
            Err(_) => {
                self.settle_lease_pre_claim(ack, lease, lease_commit_seq);
                return Err(IpcCallDirectError::RecordFull);
            }
        };
        let reply_object = CapObject::Reply {
            index: idx,
            generation: rgen,
        };

        // (6)–(9) VM-COPYOUT3 — ONE hold of ranks 3 → 4 → 5 → 6: mint the server's Reply cap,
        // claim its exact endpoint waiter, bind the cap to the record, write payload and recv-v2
        // metadata. These were six acquisitions, and two walks for each write. A fork in between
        // left a page of the output copy-on-write: the request failed after its first bytes had
        // landed, though the server had asked for them to be written there. Now the output is found
        // writable, and is written, while no fork can run, and a server that is no longer waiting
        // is not written to. A page that a fork has shared is made private first, off every lock.
        //
        // Stage 199D HARD-STOP A: what the server observes is the CANONICAL receiver-visible
        // projection, not the raw snapshot. `handle_ipc_call` frames the kernel message as
        // `Message::with_header(caller_tid, OPCODE_INLINE, FLAG_REPLY_CAP, …, payload)`, and
        // userspace `ipc_call` prepends `[app_opcode_le(2)]` to that payload — so the legacy
        // blocked-waiter reply-cap delivery strips the prefix and reports the APPLICATION
        // opcode. Projecting the same header words through the same rule here makes the
        // off-lock delivery byte-identical to the legacy one: same opcode, same payload
        // bytes, same length, same meta words. Delivering the raw snapshot instead handed
        // the server opcode 0 and a payload shifted by two bytes.
        //
        // IPC-LEASE1: `delivery` was projected and bounded at (4d); `dest` is the claimed
        // receive's own destination set.
        //
        // Stage 199D-WA3C2: the waiter is claimed as `DirectRequest`, and the claim OUTLIVES this
        // hold — that is what stops a second receiver publishing into this endpoint while
        // steps (10)–(13) are still going to wake this exact server incarnation. It is the
        // exclusivity the x86_64 direct production default rests on.
        // IPC-LEASE1: the claim carries the acknowledgement this transaction consumed, so its
        // own waiter removal defers the retirement to the claim's settlement (see
        // `sr_claim_endpoint_waiter_split`).
        let decline = |lease: &mut AckLease, err| {
            let _ = self.cancel_direct_reply_record_split(idx, rgen);
            self.settle_lease_pre_claim(ack, lease, lease_commit_seq);
            Err(err)
        };
        let Some(server_cnode) = self.process_cnode_for_identity_split_read(ack.server) else {
            return decline(lease, IpcCallDirectError::ServerCnodeMissing);
        };
        let out = ParkedOutput {
            cpu: self.executing_cpu_split(),
            to: ParkedReceive {
                endpoint_idx: ack.endpoint_index,
                receiver: ack.server,
                wait_generation: ack.receive_generation,
            },
            ranges: [
                (dest.payload_ptr, delivery.app_payload.len()),
                (
                    dest.meta_ptr,
                    crate::kernel::syscall::IPC_RECV_META_V2_ENCODED_LEN,
                ),
            ],
            slot_in: Some(server_cnode),
        };
        let waiter = DirectWaiter {
            endpoint_generation: ack.endpoint_generation,
            owner: crate::kernel::boot::waiter_ownership::WaiterOwner::DirectRequest,
            lease: crate::kernel::boot::HeldDirectAckLease {
                store: crate::kernel::boot::DirectAckStoreKind::Request,
                seq: lease_commit_seq,
            },
        };
        // Blocked-waiter meta: `status` and `msg_flags` are 0, `cap_id` is the freshly
        // minted SERVER-LOCAL reply cap, `recv_meta_flags` carries the reply-cap bit —
        // exactly the words the blocked-waiter reply-cap delivery writes.
        let stored = self.store_direct_request_split(
            out,
            waiter,
            (idx, rgen),
            delivery.app_payload,
            |cap| delivery.encode_blocked_waiter_meta(cap.0, delivery.reply_cap_recv_meta_flags()),
        );
        let (server_cap, claim) = match stored {
            Ok(done) => done,
            Err(why) => {
                return decline(
                    lease,
                    match why {
                        ParkedRefusal::NotReady(KernelError::CapabilityFull) => {
                            IpcCallDirectError::MintFailed
                        }
                        ParkedRefusal::NotReady(_) => IpcCallDirectError::ReceiverNotReady,
                        ParkedRefusal::BadOutput(0, _) => IpcCallDirectError::PayloadCopyFault,
                        ParkedRefusal::BadOutput(..) => IpcCallDirectError::MetaCopyFault,
                        ParkedRefusal::Gone | ParkedRefusal::BadMessage(_) => {
                            IpcCallDirectError::WaiterLost
                        }
                    },
                );
            }
        };

        // (9b) Stage 199D: capture the server's wait reason BEFORE the commit clears it, so a
        // refused enqueue at (12) can restore the exact `Blocked(EndpointReceive(cap))` it had.
        // Read-only (rank 2). Its absence would mean the server is no longer exactly blocked,
        // which (10) is about to reject anyway.
        let server_recv_cap = self.blocked_recv_cap_split_read(ack.server.tid.0, ack.server.asid);

        // (10) commit the blocked server (Runnable + wake plan). Registers are cleared
        // ONLY here, strictly after the claim.
        // Stage 199G-B §1: the NR6 direct request is admitted ONLY for a recv-v2 blocked server —
        // `publish_ipccall_direct_blocked_server_ack_with` refuses any other `RecvAbiVariant`
        // before an ack exists, and this transaction runs only against such an ack. So the
        // recv-v2 projection (the zeroed success shape; every field travels in the 40-byte meta
        // this transaction already copied) is the correct and only shape here.
        match self.sr_commit_blocked_receiver_split(
            ack.server.tid.0,
            ack.server.asid,
            crate::kernel::boot::BlockedRecvDeliveryResult::RECV_V2,
        ) {
            ReceiverCommit::Committed(affinity, server_reply_deadline) => {
                // (11) record Reserved → Available — INFALLIBLE for our exact live
                // reservation. Runs before the rank-1 enqueue, so the record is
                // Available before the server can dispatch.
                if !self.commit_direct_reply_record_split(idx, rgen) {
                    // Defensive (unreachable): the server is Runnable but NOT enqueued,
                    // so it cannot dispatch. Reclaim everything; discard the lease.
                    self.sr_revoke_split(server_cnode, server_cap, reply_object);
                    let _ = self.cancel_direct_reply_record_split(idx, rgen);
                    lease.discard();
                    let _ = self.retire_taken_reply_deadline_split(server_reply_deadline);
                    return Err(IpcCallDirectError::RecordCommitFailed);
                }
                // Stage 200D (11b) — register the BOUNDED reverse link from the exact
                // server incarnation to the record it now owes, so teardown can find it
                // by index instead of scanning every reply record.
                //
                // Ordering is deliberate: the record is already `Available` (fully
                // initialized and authoritative), and the server is Runnable but NOT yet
                // enqueued, so it cannot have dispatched and no NR7 can be in flight. The
                // link therefore cannot miss a window.
                //
                // Capacity is one outstanding record. A second registration FAILS rather
                // than silently overwriting, and we then roll the whole publication back
                // BEFORE the request becomes externally visible — the server is never
                // enqueued, so userspace observes nothing.
                if !self.register_server_reply_link_split(
                    ack.server.tid.0,
                    ack.server.asid,
                    idx,
                    rgen,
                ) {
                    // Stage 199D: this leaves the SAME state a refused enqueue does — server
                    // Runnable, waiter claimed, record Available — so it runs the SAME complete
                    // rollback rather than a second, weaker one. (It previously reclaimed the cap
                    // and record but left the server Runnable-but-unqueued with its waiter
                    // removed.) The link registration failed, and unregistering is idempotent by
                    // construction, so the shared helper is safe here.
                    // IPC-ROLLBACK1: the link was NOT registered, so it is not unregistered —
                    // the link that is there belongs to another record.
                    let restored = self.rollback_direct_request_after_commit(
                        ack,
                        &claim,
                        claimed,
                        server_recv_cap,
                        server_reply_deadline,
                        snapshot.caller,
                        false,
                        server_cnode,
                        server_cap,
                        reply_object,
                        idx,
                        rgen,
                    );
                    self.settle_lease_pre_claim(ack, lease, lease_commit_seq);
                    crate::yarm_log!(
                        "IPC_SERVER_REPLY_LINK_REGISTER_FAIL server_tid={} record_index={} reason=capacity restored={} result=rolled_back",
                        ack.server.tid.0,
                        idx,
                        u32::from(restored)
                    );
                    return Err(IpcCallDirectError::RecordCommitFailed);
                }
                // (12) scheduler enqueue LAST — the single wake. It reports what it ACTUALLY
                //      did, and only `Enqueued` may become this success's wake target.
                // SCHED-LOCK2B: admitted against the acknowledged server's stamp, under the
                // committing 1L.
                let outcome = self.sr_enqueue_committed_receiver_reconciled_split(
                    ack.server.tid.0,
                    ack.server_incarnation,
                    affinity,
                    place,
                );
                let ReceiverEnqueue::Enqueued {
                    cpu: wake_target_cpu,
                } = outcome
                else {
                    // Stage 199D — the placement was REFUSED after the publication committed.
                    //
                    // The externally visible authority is reclaimed either way. Whether the
                    // server may additionally be returned to `Blocked` depends on whether it
                    // provably holds NO scheduler membership: `receiver_is_unplaced()` is true
                    // for the four reasons that never touch a queue, and for `AlreadyQueued`
                    // only when the same-rank-1-acquisition reconciliation removed exactly one
                    // queued entry. A `current`, duplicated or vanished membership fails closed
                    // — forcing `Blocked` on top of live membership would create a `Blocked`
                    // task that is still queued or running, and would claim a restoration that
                    // did not happen.
                    let ReceiverEnqueue::Rejected {
                        error, reconciled, ..
                    } = outcome
                    else {
                        unreachable!("Enqueued was matched above")
                    };
                    if !outcome.rejection_is_runtime_recoverable() {
                        // IPC-ROLLBACK1: the receiver may be running and may already hold the
                        // cap, so an NR 7 reply can be in flight. The exact reclaim leaves a
                        // record such a reply reserved (or a terminal claimant took) to it.
                        let _ = self.reclaim_failed_publication_record(
                            ack,
                            snapshot.caller,
                            true,
                            server_cnode,
                            server_cap,
                            reply_object,
                            idx,
                            rgen,
                        );
                        lease.discard();
                        // Stage 199D-WA3C2: fail-closed on the SERVER's placement is not a
                        // reason to leak the endpoint's ownership slot. Nothing is restored
                        // here — hence CANCEL, not RESTORE — but the slot still returns to
                        // `Vacant` so the endpoint index is not wedged forever.
                        let _ = self.sr_cancel_endpoint_waiter_claim_split(&claim);
                        let _ = self.retire_taken_reply_deadline_split(server_reply_deadline);
                        crate::yarm_log!(
                            "IPC_DIRECT_REQUEST_ENQUEUE_UNRECONCILED server_tid={} record_index={} error={:?} membership={:?} restored=0 result=failed_closed",
                            ack.server.tid.0,
                            idx,
                            error,
                            reconciled
                        );
                        return Err(IpcCallDirectError::EnqueueRejectedUnreconciled(
                            reconciled
                                .unwrap_or(crate::kernel::scheduler::WithdrawOutcome::NotQueued),
                        ));
                    }
                    // Roll the whole publication back, in exact reverse order, so the server is
                    // returned to the retryable state it held when this transaction began rather
                    // than left Runnable-but-unqueued (unschedulable, and — since a direct-
                    // eligible request has no armed reply timeout — with no terminal owner).
                    let restored = self.rollback_direct_request_after_commit(
                        ack,
                        &claim,
                        claimed,
                        server_recv_cap,
                        server_reply_deadline,
                        snapshot.caller,
                        true,
                        server_cnode,
                        server_cap,
                        reply_object,
                        idx,
                        rgen,
                    );
                    // Stage 199D — RECOVERABLE, including `AlreadyQueued` reconciled as
                    // `Removed`. `Removed` proves exactly one queued entry was withdrawn under
                    // the same rank-1 acquisition that detected it, and that the task was NOT
                    // `current` — so it never ran and never observed the publication. Treating
                    // every reconciled outcome as terminal was over-broad.
                    //
                    // `receiver_is_unplaced()` is the single predicate: true for the four
                    // reasons that never touched a queue, and for `AlreadyQueued` only on
                    // `Removed`. Everything else took the fail-closed branch above, so a
                    // variant documented as retryable is never returned after its lease was
                    // discarded.
                    self.settle_lease_pre_claim(ack, lease, lease_commit_seq);
                    crate::yarm_log!(
                        "IPC_DIRECT_REQUEST_ENQUEUE_REJECTED server_tid={} record_index={} error={:?} restored={} result=rolled_back",
                        ack.server.tid.0,
                        idx,
                        error,
                        u32::from(restored)
                    );
                    return Err(IpcCallDirectError::EnqueueRejected(error));
                };
                // (13) consume the acknowledgement lease exactly once.
                let _ = lease.consume(lease_commit_seq);
                // (13b) Stage 199D-WA3C2: the server is enqueued and the record is Available —
                // the claimed incarnation is DELIVERED. CONSUME + RETIRE returns the endpoint's
                // ownership slot to `Vacant`, which is what makes quiescent occupancy zero and
                // lets the server's NEXT receive publish here.
                let _ = self.sr_consume_endpoint_waiter_claim_split(&claim);
                // (13c) BL5a-2: the server's wait is over, so is any reply-deadline registration
                // it carried — the same retirement the wake owner performs.
                let _ = self.retire_taken_reply_deadline_split(server_reply_deadline);
                // BL5b-2: the direct request's own attestation, the twin of the queued route's
                // `IPCCALL_QUEUED_SPLIT_OK`. Emitted only once the request is delivered — server
                // enqueued, record Available — and naming the exact record and the one
                // server-local cap it minted, so a witness can tell WHICH route carried a
                // given request rather than inferring it from the queued route's markers being
                // absent. This route mints no caller alias.
                crate::yarm_log!(
                    "IPCCALL_DIRECT_SPLIT_OK caller_tid={} server_tid={} endpoint={} endpoint_generation={} server_reply_cap={} record_index={} record_generation={} len={} result=ok",
                    snapshot.caller.tid.0,
                    ack.server.tid.0,
                    ack.endpoint_index,
                    ack.endpoint_generation,
                    server_cap.0,
                    idx,
                    rgen,
                    snapshot.payload_len
                );
                Ok(IpcCallDirectSuccess {
                    record_index: idx,
                    record_generation: rgen,
                    server_reply_cap: server_cap,
                    wake_target_cpu,
                })
            }
            // Server exited / was replaced after the identity claim: the claimed waiter
            // belonged to the vanished incarnation and MUST NOT be restored (a restore
            // could only target the gone incarnation). Reclaim; discard the ack; zero
            // wake. `claim` is intentionally dropped (waiter left removed).
            ReceiverCommit::GoneDead | ReceiverCommit::Replaced => {
                // Stage 199D-WA3C2: the waiter stays removed (restoring it would fabricate one
                // for a vanished incarnation), but the CLAIM is settled rather than dropped —
                // `let _ = claim` used to leak the ownership slot, wedging this endpoint index
                // against the replacement task that is about to receive on it.
                let _ = self.sr_cancel_endpoint_waiter_claim_split(&claim);
                self.sr_revoke_split(server_cnode, server_cap, reply_object);
                let _ = self.cancel_direct_reply_record_split(idx, rgen);
                lease.discard();
                Err(IpcCallDirectError::ServerGone)
            }
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Stage 199A2B3 — the composed OFF-LOCK NR7 `IpcReplyDirect` transaction.
// ═════════════════════════════════════════════════════════════════════════════

use crate::kernel::ipccall_direct::{BlockedCallerAck, IpcReplyDirectSnapshot};

/// Success payload of a committed direct reply transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IpcReplyDirectSuccess {
    pub(crate) record_index: usize,
    pub(crate) record_generation: u64,
    /// The CPU the woken caller was **actually enqueued on**, reported by the rank-1 enqueue.
    /// The reverse-direction twin of `IpcCallDirectSuccess::wake_target_cpu`, and the authority
    /// for the reverse remote-wake decision.
    pub(crate) wake_target_cpu: crate::kernel::scheduler::CpuId,
}

/// Failure classification for the NR7 direct reply. Every variant leaves the caller
/// blocked, no duplicate wake, and either restores the acknowledgement (exact caller
/// retryable) or discards it (stale authority).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
// Constructed on freestanding targets, where the transaction runs; a hosted `lib`
// build compiles no route to it, so the variants look unconstructed there.
#[allow(dead_code)]
pub(crate) enum IpcReplyDirectError {
    /// No committed caller acknowledgement — canonical `WouldBlock`, no mutation.
    WouldBlock,
    /// The reply cap did not resolve to a live `Reply` object.
    ReplyCapResolve(KernelError),
    /// The reservation precondition failed (generation mismatch, wrong bound replier,
    /// a non-`Available` / aliased record, or a reservation-precondition violation).
    ReservePreconditionFailed,
    /// The exact caller reply-endpoint waiter was changed/missing, at the PRE-reserve check or
    /// at the claim. The claim and the writes are one step (VM-COPYOUT3), so nothing was
    /// delivered and the reservation was given back.
    WaiterLost,
    /// VM-COPYOUT3: a page of the caller's output could not be made private now. Nothing was
    /// written; the reply is queued and the caller receives it itself.
    ReceiverNotReady,
    /// The caller exited / was replaced (before or after the claim).
    CallerGone,
    /// The reply payload copy to the caller faulted.
    PayloadCopyFault,
    /// The recv-v2 metadata copy to the caller faulted.
    MetaCopyFault,
    /// The one-shot record consume unexpectedly failed (defensive; unreachable for an
    /// owned reservation).
    RecordConsumeFailed,
    /// The lease was not `ClaimedByWork` by this work item (duplicate/aliased drain).
    LeaseNotClaimed,
    /// Stage 199D: the final rank-1 placement was REFUSED, carrying the scheduler's OWN
    /// reason. The one-shot reply authority is RESTORED to its exact pre-transaction state —
    /// record `Consumed → Available` at the same generation and bound replier, reverse link
    /// re-registered, ack lease restored — the caller is `Blocked` on its exact original recv
    /// cap with its waiter restored once, and NO success exists. Retryable: the same reply may
    /// be re-sent and will succeed exactly once.
    EnqueueRejected(crate::kernel::scheduler::SchedulerError),
    /// Stage 199D: refused with pre-existing scheduler membership that could not be atomically
    /// reconciled (see `IpcCallDirectError::EnqueueRejectedUnreconciled`). The reply authority
    /// is NOT restored — a caller that may already have observed the delivery must not have a
    /// second reply armed against it — and no claim is made that the caller was restored.
    /// Terminal.
    EnqueueRejectedUnreconciled(crate::kernel::scheduler::WithdrawOutcome),
    /// Stage 199D: see `IpcCallDirectError::ReceiverMembershipViolation`. Detected before the
    /// record reservation and before the caller copy; nothing was mutated and the acknowledgement
    /// is discarded. Fail-closed and terminal.
    ReceiverMembershipViolation,
}

/// Bounded, owned NR7 reply post-work item (Stage 199A2B3). Owned data only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DirectReplyPostWork {
    pub(crate) snapshot: IpcReplyDirectSnapshot,
    pub(crate) ack: BlockedCallerAck,
    pub(crate) ack_seq: u64,
}

impl SharedKernel {
    /// True iff the EXACT caller is still committed-blocked on its reply endpoint with
    /// the intact waiter identity + generation — the sole condition under which a
    /// caller-copy-fault rollback may restore usable reply authority + the ack.
    ///
    /// IPC-LEASE1: this is the predicate for the REPLY RECORD — the caller still waits for this
    /// reply, in whichever receive it is blocked now — and it stays identity-keyed. The
    /// acknowledgement lease belongs to ONE receive and is re-armed only under
    /// [`Self::direct_caller_receive_still_blocked`].
    fn direct_caller_exact_still_blocked(&self, ack: &BlockedCallerAck) -> bool {
        self.sr_prevalidate_blocked_receiver_split(ack.caller.tid.0, ack.caller.asid)
            && self.endpoint_waiter_is_split_read(
                ack.endpoint_index,
                ack.endpoint_generation,
                ack.caller,
            )
            // Stage 199D: see `direct_server_exact_still_blocked` — scheduler membership
            // disqualifies restoration even with a Blocked status and an intact waiter.
            // SCHED-LOCK2B: home-scoped, against the acknowledged caller's stamp.
            && self.incarnation_home_membership_split_read(
                ack.caller.tid.0,
                ack.caller_incarnation,
            ) == crate::runtime::HomeMembership::Absent
    }

    /// IPC-LEASE1 — the exact caller is still blocked in the exact RECEIVE this acknowledgement
    /// was published for: the sole condition under which the acknowledgement may be re-armed.
    fn direct_caller_receive_still_blocked(&self, ack: &BlockedCallerAck) -> bool {
        self.direct_caller_exact_still_blocked(ack)
            && self.endpoint_waiter_receive_is_split_read(
                ack.endpoint_index,
                ack.endpoint_generation,
                ack.caller,
                ack.receive_generation,
            )
    }

    /// Run the composed off-lock NR7 direct reply transaction. `lease` must already be
    /// `ClaimedByWork { commit_seq: lease_commit_seq }`. Source payload was copied at
    /// trap entry (into `snapshot`) BEFORE any record claim. On success the record is
    /// `Consumed` (the one-shot barrier), the caller is enqueued exactly once, and the
    /// lease is consumed; on failure the reservation + lease are settled by the
    /// exact-caller policy.
    pub(crate) fn ipc_reply_direct_txn(
        &self,
        snapshot: &IpcReplyDirectSnapshot,
        ack: &BlockedCallerAck,
        lease: &mut AckLease,
        lease_commit_seq: u64,
    ) -> Result<IpcReplyDirectSuccess, IpcReplyDirectError> {
        // (0) committed ack, else non-mutating WouldBlock (no lease touch).
        if !ack.is_committed() {
            return Err(IpcReplyDirectError::WouldBlock);
        }
        if !matches!(lease, AckLease::ClaimedByWork { commit_seq } if *commit_seq == lease_commit_seq)
        {
            return Err(IpcReplyDirectError::LeaseNotClaimed);
        }

        // (1) resolve the reply object {index, generation} the replier's cap names.
        let (idx, rgen) =
            match self.resolve_reply_cap_split_read(snapshot.replier.tid.0, snapshot.reply_cap) {
                Ok(v) => v,
                Err(e) => {
                    self.settle_reply_pre_reserve(ack, lease, lease_commit_seq);
                    return Err(IpcReplyDirectError::ReplyCapResolve(e));
                }
            };

        // (2) require the exact caller reply-endpoint waiter (fast pre-check).
        // IPC-LEASE1: blocked in the exact receive this acknowledgement was published for.
        if !self.endpoint_waiter_receive_is_split_read(
            ack.endpoint_index,
            ack.endpoint_generation,
            ack.caller,
            ack.receive_generation,
        ) {
            self.settle_reply_pre_reserve(ack, lease, lease_commit_seq);
            return Err(IpcReplyDirectError::WaiterLost);
        }

        // (2b) Stage 199D — the EARLY membership check, before the FIRST userspace-observable
        // mutation. (3) below moves the record to a state another transaction can observe and
        // (4) writes the caller's user memory; a check after either cannot support authority
        // restoration, because a `RefusedCurrent` caller may already have read the reply.
        // Nothing is mutated here, so nothing is unwound; the acknowledgement is DISCARDED.
        //
        // SCHED-LOCK2B: the caller incarnation's home alone, against the acknowledged stamp. A
        // changed identity means the waiter this acknowledgement names is gone — the same
        // non-mutating `WaiterLost` as (2).
        match self.incarnation_home_membership_split_read(ack.caller.tid.0, ack.caller_incarnation)
        {
            crate::runtime::HomeMembership::Absent => {}
            crate::runtime::HomeMembership::Present => {
                lease.discard();
                crate::yarm_log!(
                    "IPC_DIRECT_REPLY_MEMBERSHIP_VIOLATION caller_tid={} phase=pre_mutation result=failed_closed",
                    ack.caller.tid.0
                );
                return Err(IpcReplyDirectError::ReceiverMembershipViolation);
            }
            crate::runtime::HomeMembership::Stale => {
                self.settle_reply_pre_reserve(ack, lease, lease_commit_seq);
                return Err(IpcReplyDirectError::WaiterLost);
            }
        }

        // (3) reserve the EXISTING record Available→Reserved (bound replier + exact
        // generation enforced). The source payload is ALREADY owned in `snapshot`, so
        // the claim happens strictly AFTER the source copy. An alias / non-Available /
        // wrong-replier record fails here.
        if !self.reserve_existing_reply_record_split(idx, rgen, snapshot.replier) {
            self.settle_reply_pre_reserve(ack, lease, lease_commit_seq);
            return Err(IpcReplyDirectError::ReservePreconditionFailed);
        }

        // (3a) VM-COPYOUT3A — the caller's place in its run queue, before the claim: see the NR 6
        // twin. The refusal used to come last, when both slots of the reply capability had been
        // reclaimed: the replier was told to send again and held nothing to send with. Without a
        // place the reply goes on the queue, and the caller is owed its wake.
        let mut place = self.reserve_ipc_wake_split(ack.caller.tid.0, self.executing_cpu_split());
        if place.is_none() {
            self.settle_reply_after_reserve(ack, idx, rgen, lease, lease_commit_seq);
            return Err(IpcReplyDirectError::ReceiverNotReady);
        }

        // (3b) IPC-LEASE1 / F3 — CLAIM THE CALLER'S RECEIVE, the acknowledgement's own, before
        // the first write into the caller. The record reservation above arbitrates WHICH reply
        // answers the call; this claim makes the receive this route's for the whole delivery,
        // exactly as NR 6 owns its server's. A caller blocked in a later receive, or a receive
        // another delivery already owns, is not claimed: the reservation is settled and the
        // reply declines with nothing written.
        let Some(claimed) = self.claim_endpoint_receive_split(
            ack.endpoint_index,
            Some(ack.endpoint_generation),
            ack.caller.tid.0,
            Some(ack.caller.asid),
            Some(ack.receive_generation),
        ) else {
            crate::yarm_log!(
                "IPCREPLY_DIRECT_RECEIVE_CLAIM_LOST caller_tid={} endpoint={} rgen={} result=decline",
                ack.caller.tid.0,
                ack.endpoint_index,
                ack.receive_generation
            );
            self.release_unused_place_split(place);
            self.settle_reply_after_reserve(ack, idx, rgen, lease, lease_commit_seq);
            // VM-COPYOUT3A: beside a queued message nothing is delivered. The reply follows it.
            return Err(if self.endpoint_has_queued_split_read(ack.endpoint_index) {
                IpcReplyDirectError::ReceiverNotReady
            } else {
                IpcReplyDirectError::WaiterLost
            });
        };
        let result = self.ipc_reply_direct_txn_claimed(
            snapshot,
            ack,
            lease,
            lease_commit_seq,
            idx,
            rgen,
            &claimed,
            &mut place,
        );
        self.release_unused_place_split(place);
        // F3 — an undelivered claim goes back, exactly and only while it is still that receive
        // (see the NR 6 twin), and a message queued meanwhile is handed to it.
        if result.is_err() {
            let _ = self.restore_claimed_receive_split(&claimed);
            if self.endpoint_has_queued_split_read(ack.endpoint_index) {
                let _ = self
                    .wake_waiter_for_endpoint_split(self.executing_cpu_split(), ack.endpoint_index);
            }
        }
        result
    }

    /// The direct reply transaction from (4) on, for the caller receive this route has claimed
    /// at the acknowledgement's receive generation.
    #[allow(clippy::too_many_arguments)]
    fn ipc_reply_direct_txn_claimed(
        &self,
        snapshot: &IpcReplyDirectSnapshot,
        ack: &BlockedCallerAck,
        lease: &mut AckLease,
        lease_commit_seq: u64,
        idx: usize,
        rgen: u64,
        claimed: &crate::kernel::boot::ClaimedReceive,
        place: &mut Option<crate::runtime::IpcWakePlacement>,
    ) -> Result<IpcReplyDirectSuccess, IpcReplyDirectError> {
        // (3c) IPC-LEASE1 — the destinations are the claimed receive's own, and the reply must
        // fit them (see `DirectDestination`). A mismatch is a decline before any write.
        let Some(dest) = DirectDestination::for_claimed_receive(
            Some(claimed),
            ack.payload_user_ptr,
            ack.payload_user_len,
            ack.meta_user_ptr,
            ack.meta_user_len,
            snapshot.payload().len(),
        ) else {
            crate::yarm_log!(
                "IPCREPLY_DIRECT_DESTINATION_REFUSED caller_tid={} endpoint={} rgen={} result=decline",
                ack.caller.tid.0,
                ack.endpoint_index,
                ack.receive_generation
            );
            self.settle_reply_after_reserve(ack, idx, rgen, lease, lease_commit_seq);
            return Err(IpcReplyDirectError::WaiterLost);
        };

        // (4)/(5) VM-COPYOUT3 — ONE hold of ranks 3 → 5 → 6: claim the EXACT caller waiter
        // (removed once), write the owned reply payload and the recv-v2 metadata (see the NR 6
        // twin). A caller that is no longer waiting is not written to.
        //
        // Stage 199D-WA3C2: claimed as `DirectReply`, held across the rank-3 release for the
        // same reason the request path holds its own — steps (6)–(8) are still going to wake
        // this exact caller incarnation, so no second receiver may publish into its reply
        // endpoint in the meantime.
        // IPC-LEASE1: see the NR 6 twin.
        let meta = crate::kernel::syscall::ipc_recv_core::encode_recv_v2_meta(
            0,
            crate::kernel::syscall::OPCODE_INLINE,
            0,
            snapshot.payload_len as u32,
            0,
            0,
            snapshot.replier.tid.0,
        );
        let out = ParkedOutput {
            cpu: self.executing_cpu_split(),
            to: ParkedReceive {
                endpoint_idx: ack.endpoint_index,
                receiver: ack.caller,
                wait_generation: ack.receive_generation,
            },
            ranges: [
                (dest.payload_ptr, snapshot.payload().len()),
                (dest.meta_ptr, meta.len()),
            ],
            slot_in: None,
        };
        let waiter = DirectWaiter {
            endpoint_generation: ack.endpoint_generation,
            owner: crate::kernel::boot::waiter_ownership::WaiterOwner::DirectReply,
            lease: crate::kernel::boot::HeldDirectAckLease {
                store: crate::kernel::boot::DirectAckStoreKind::Reply,
                seq: lease_commit_seq,
            },
        };
        let claim = match self.store_direct_reply_split(out, waiter, snapshot.payload(), &meta) {
            Ok(claim) => claim,
            Err(why) => {
                self.settle_reply_after_reserve(ack, idx, rgen, lease, lease_commit_seq);
                return Err(match why {
                    ParkedRefusal::NotReady(_) => IpcReplyDirectError::ReceiverNotReady,
                    ParkedRefusal::BadOutput(0, _) => IpcReplyDirectError::PayloadCopyFault,
                    ParkedRefusal::BadOutput(..) => IpcReplyDirectError::MetaCopyFault,
                    ParkedRefusal::Gone | ParkedRefusal::BadMessage(_) => {
                        IpcReplyDirectError::WaiterLost
                    }
                });
            }
        };
        // DIRECT3-CAP §2 — the blocked caller's recv-v2 metadata is now in its address space.
        // This is the FOURTH producer of that event (the legacy in-lock completion and the three
        // deferred post-work executors are the others) and it attests it with the same marker,
        // for the same reason they do: the marker names the waiter whose receive completed, not
        // the route that completed it.
        crate::yarm_log!(
            "IPC_RECV_V2_META_BLOCKED_WAITER_OK tid={} len=40",
            ack.caller.tid.0
        );

        // (5b) Stage 199D: capture the caller's wait reason BEFORE the commit clears it, so a
        // refused enqueue at (8) can restore the exact `Blocked(EndpointReceive(cap))` it had.
        let caller_recv_cap = self.blocked_recv_cap_split_read(ack.caller.tid.0, ack.caller.asid);

        // (6) commit the blocked caller (Runnable + wake plan) strictly after the claim.
        // Stage 199G-B §1: as for the NR6 request above — the NR7 direct reply is admitted only
        // for a recv-v2 blocked caller (`publish_ipcreply_direct_blocked_caller_ack_with` refuses
        // any other `RecvAbiVariant`), and the reply metadata was already copied, so the recv-v2
        // projection is the correct and only shape here.
        match self.sr_commit_blocked_receiver_split(
            ack.caller.tid.0,
            ack.caller.asid,
            crate::kernel::boot::BlockedRecvDeliveryResult::RECV_V2,
        ) {
            ReceiverCommit::Committed(affinity, caller_reply_deadline) => {
                // The resolved one-shot object, attested exactly as the broad path attests it.
                crate::yarm_log!(
                    "IPC_REPLY_OBJECT_OK tid={} cap={} reply_index={} generation={} target_endpoint={}",
                    snapshot.replier.tid.0,
                    snapshot.reply_cap.0,
                    idx,
                    rgen,
                    ack.endpoint_index
                );
                // DIRECT3-CAP §2 — snapshot the one-shot authority identities BEFORE the
                // consume, while the record still names this exact incarnation. After the
                // consume the record is spent and its cap fields must not be re-read to decide
                // what to revoke.
                let authority = self.reply_authority_slots_split_read(idx, rgen);
                // (7) record Reserved → Consumed — the authoritative one-shot barrier,
                // BEFORE the rank-1 enqueue. Infallible for our exact reservation.
                if !self.consume_reply_record_split(idx, rgen) {
                    // Defensive/unreachable: caller Runnable but not enqueued (cannot
                    // dispatch). Discard record + ack; zero wake.
                    let _ = self.discard_reply_record_split(idx, rgen);
                    lease.discard();
                    // Stage 199D-WA3C2: settle the ownership claim even on the defensive arm.
                    // Nothing is restored, so CANCEL — but the slot must not stay wedged.
                    let _ = self.sr_cancel_endpoint_waiter_claim_split(&claim);
                    let _ = self.retire_taken_reply_deadline_split(caller_reply_deadline);
                    return Err(IpcReplyDirectError::RecordConsumeFailed);
                }
                // DIRECT3-CAP §2 — reclaim the physical one-shot slots, on the same edge the
                // legacy path uses: strictly AFTER the record is Consumed (the reply is
                // irrevocably committed) and BEFORE the wake. `Consumed` revokes the authority
                // but not the CNode slots; without this the direct route leaked both of them
                // on every reply. Exact by construction — a recycled slot revokes nothing.
                if let Some(slots) = authority {
                    let reclaim = self.reclaim_reply_authority_split(slots, snapshot.replier.tid.0);
                    // The SAME attestations the broad path emits, because this is the same
                    // event performed by the same policy on the same two slots. The witness
                    // accepts whichever owner performed it — the marker names the subject, not
                    // the route.
                    if reclaim.replier_attempted {
                        crate::yarm_log!(
                            "IPC_REPLY_REPLIER_CAP_FAST_REVOKE caller_tid={} replier_tid={} cap={} waiter_cap={} expected={:?} ok={}",
                            slots.caller_tid.0,
                            snapshot.replier.tid.0,
                            snapshot.reply_cap.0,
                            slots.replier_cap.map(|c| c.0).unwrap_or(0),
                            slots.reply_object,
                            reclaim.replier_revoked
                        );
                    }
                    if reclaim.caller_attempted {
                        crate::yarm_log!(
                            "IPC_REPLY_CALLER_CAP_FAST_REVOKE caller_tid={} cap={} expected={:?} ok={}",
                            slots.caller_tid.0,
                            slots.caller_cap.0,
                            slots.reply_object,
                            reclaim.caller_revoked
                        );
                    }
                    crate::yarm_log!(
                        "IPC_REPLY_DIRECT_AUTHORITY_RECLAIMED record_index={} record_generation={} replier_tid={} caller_tid={} replier_ok={} caller_ok={} result=ok",
                        idx,
                        rgen,
                        snapshot.replier.tid.0,
                        slots.caller_tid.0,
                        u8::from(reclaim.replier_revoked),
                        u8::from(reclaim.caller_revoked)
                    );
                }
                // (8) enqueue the caller LAST — the single wake. It reports what it ACTUALLY
                //     did, and only `Enqueued` may become this success's wake target.
                // SCHED-LOCK2B: admitted against the acknowledged caller's stamp.
                let outcome = self.sr_enqueue_committed_receiver_reconciled_split(
                    ack.caller.tid.0,
                    ack.caller_incarnation,
                    affinity,
                    place,
                );
                let ReceiverEnqueue::Enqueued {
                    cpu: wake_target_cpu,
                } = outcome
                else {
                    // Stage 199D — the placement was REFUSED after the record was consumed.
                    //
                    // The terminal cannot rescue the caller: this reply holds it `Reserved`, so
                    // no other claimant can settle the wait, and leaving the caller `Blocked`
                    // with the record spent would strand it. (The note here used to add that
                    // the direct-eligible population is untimed. It is not, since 199D-TRC
                    // admitted an armed, open terminal as `AvailableExact`: a timed reply wait
                    // is served here too. BL5a-2 — that is why the uncommit below hands the
                    // wait back its deadline registration.)
                    //
                    // Route A: restore the EXACT one-shot authority so the same reply retries.
                    // Admissible only when the caller provably holds no scheduler membership —
                    // otherwise it may already have observed the delivery, and re-arming a
                    // second reply against it would be unsound.
                    let ReceiverEnqueue::Rejected {
                        error, reconciled, ..
                    } = outcome
                    else {
                        unreachable!("Enqueued was matched above")
                    };
                    if !outcome.rejection_is_runtime_recoverable() {
                        lease.discard();
                        // Stage 199D-WA3C2: fail-closed on the CALLER's placement still settles
                        // the ownership claim — CANCEL, since nothing is restored here.
                        let _ = self.sr_cancel_endpoint_waiter_claim_split(&claim);
                        let _ = self.retire_taken_reply_deadline_split(caller_reply_deadline);
                        crate::yarm_log!(
                            "IPC_DIRECT_REPLY_ENQUEUE_UNRECONCILED caller_tid={} record_index={} error={:?} membership={:?} authority_restored=0 result=failed_closed",
                            ack.caller.tid.0,
                            idx,
                            error,
                            reconciled
                        );
                        return Err(IpcReplyDirectError::EnqueueRejectedUnreconciled(
                            reconciled
                                .unwrap_or(crate::kernel::scheduler::WithdrawOutcome::NotQueued),
                        ));
                    }
                    // BL5a-2: the uncommit settles the taken registration — back onto the restored
                    // wait, whose deadline must still be able to win if the reply is not re-sent,
                    // or retired. Without a captured wait reason there is no uncommit, so retire.
                    if caller_recv_cap.is_none() {
                        let _ = self.retire_taken_reply_deadline_split(caller_reply_deadline);
                    }
                    let caller_uncommitted = caller_recv_cap.is_some_and(|cap| {
                        self.sr_uncommit_blocked_receiver_split(
                            ack.caller.tid.0,
                            ack.caller.asid,
                            cap,
                            caller_reply_deadline,
                        )
                    });
                    // IPC-LEASE1 / F3 — the receive is `Blocked` again: return its claimed state
                    // BEFORE its waiter is republished, exactly as the NR 6 rollback does.
                    if caller_uncommitted {
                        let _ = self.restore_claimed_receive_split(claimed);
                    }
                    let caller_restored =
                        caller_uncommitted && self.sr_restore_endpoint_waiter_split(&claim);
                    // Stage 199D-WA3C2: a successful restore settled the claim itself. Every
                    // other shape leaves it live, so cancel + retire it.
                    if !caller_restored {
                        let _ = self.sr_cancel_endpoint_waiter_claim_split(&claim);
                    }
                    // Stage 199D — RECOVERABLE, including `AlreadyQueued` reconciled as
                    // `Removed`: the caller provably never became `current`, so the delivery was
                    // not observed and the exact one-shot authority may be re-armed. The
                    // fail-closed branch above already took every other outcome.
                    let authority_restored = caller_restored
                        && self.restore_consumed_reply_record_split(idx, rgen, snapshot.replier);
                    if authority_restored {
                        // Exact pre-transaction state: the reply may be re-sent and will succeed
                        // exactly once, so the acknowledgement is restored, not discarded.
                        self.settle_reply_pre_reserve(ack, lease, lease_commit_seq);
                    } else {
                        lease.discard();
                    }
                    crate::yarm_log!(
                        "IPC_DIRECT_REPLY_ENQUEUE_REJECTED caller_tid={} record_index={} error={:?} caller_restored={} authority_restored={} result=rolled_back",
                        ack.caller.tid.0,
                        idx,
                        error,
                        u32::from(caller_restored),
                        u32::from(authority_restored)
                    );
                    return Err(IpcReplyDirectError::EnqueueRejected(error));
                };
                let _ = lease.consume(lease_commit_seq);
                // Stage 199D-WA3C2: the caller is enqueued — the claimed incarnation is
                // DELIVERED. CONSUME + RETIRE returns the reply endpoint's ownership slot to
                // `Vacant`, so quiescent occupancy is zero and the caller's next receive on it
                // can publish.
                let _ = self.sr_consume_endpoint_waiter_claim_split(&claim);
                // BL5a-2 — the reply beat the caller's deadline, so the deadline's registration
                // is retired here, on the same edge the wake owner retires it for every other
                // wake. A timed reply wait IS direct-eligible since 199D-TRC classifies an armed,
                // open terminal as `AvailableExact` (the enqueue-refusal note below predates
                // that), and without this its token stayed armed until it fired late against
                // the terminal the reply had already settled.
                let _ = self.retire_taken_reply_deadline_split(caller_reply_deadline);
                // DIRECT3-QUEUE3 — RELEASE THE REPLY-RECORD SLOT, exactly as legacy
                // `ipc_reply` releases it (`ipc.reply_caps[slot] = None`).
                //
                // `consume_reply_record_split` marks the record `Consumed` but leaves it
                // occupying its slot, and the allocator reuses only `is_none()` slots — so
                // every direct reply permanently consumed one. `MAX_REPLY_CAPS == MAX_TASKS`,
                // and a default boot already sat at the boundary (reference high-water record
                // index 41 against 42 direct replies): the leak was pre-existing and invisible
                // only because the twelve legacy replies still freed theirs. Taking one more
                // reply off the legacy path exhausted the table, and the next `ipc_call` failed
                // `stage=reply_cap_alloc err=CapabilityFull` — losing a request and its reply.
                //
                // Released by the CALLER of this transaction, after it commits the terminal
                // claim — not here. Releasing while the cell is still `Reserved(Reply)` would
                // leave a window in which a reallocation of this slot could `arm` over a live
                // claim; ordering the release after the commit closes it. The `EnqueueRejected`
                // arm above still restores the authority for a retry, and that arm never
                // reaches the caller's release because it returns `Err`.
                Ok(IpcReplyDirectSuccess {
                    record_index: idx,
                    record_generation: rgen,
                    wake_target_cpu,
                })
            }
            // Caller exited / replaced after the claim: the claimed waiter belonged to
            // the vanished incarnation — do NOT restore it. Consume the record (barrier),
            // discard the ack; zero wake.
            ReceiverCommit::GoneDead | ReceiverCommit::Replaced => {
                // Stage 199D-WA3C2: the waiter is correctly left removed, but the CLAIM is
                // settled rather than dropped — `let _ = claim` used to leak the ownership
                // slot, wedging this reply endpoint against the caller's replacement.
                let _ = self.sr_cancel_endpoint_waiter_claim_split(&claim);
                let _ = self.discard_reply_record_split(idx, rgen);
                lease.discard();
                Err(IpcReplyDirectError::CallerGone)
            }
        }
    }

    /// Settle after a PRE-reservation failure (no record reserved): restore the ack
    /// only when the exact caller remains retryable, else discard.
    fn settle_reply_pre_reserve(&self, ack: &BlockedCallerAck, lease: &mut AckLease, seq: u64) {
        // IPC-LEASE1: the lease is re-armed only for its own, still-blocked receive.
        if self.direct_caller_receive_still_blocked(ack) {
            let _ = lease.restore(seq);
        } else {
            lease.discard();
        }
    }

    /// Settle after the record is `Reserved` (caller-copy fault / waiter lost): for an
    /// exact still-blocked caller, `Reserved → Available` (reply authority stays usable)
    /// and restore the ack; for stale authority, `Reserved → Consumed` (permanently
    /// non-invokable) and discard the ack. Zero wake in both cases.
    fn settle_reply_after_reserve(
        &self,
        ack: &BlockedCallerAck,
        idx: usize,
        rgen: u64,
        lease: &mut AckLease,
        seq: u64,
    ) {
        // IPC-LEASE1: two decisions, two predicates. The RECORD answers the call, and the call
        // is still owed while the exact caller is blocked at all; the LEASE describes one
        // receive and is re-armed only while the caller is still blocked in exactly it. A
        // caller that moved on to a later receive keeps its reply authority and loses only
        // the stale acknowledgement.
        if self.direct_caller_exact_still_blocked(ack) {
            let _ = self.release_reply_record_split(idx, rgen);
        } else {
            let _ = self.discard_reply_record_split(idx, rgen);
        }
        if self.direct_caller_receive_still_blocked(ack) {
            let _ = lease.restore(seq);
        } else {
            lease.discard();
        }
    }

    /// Drain one owned NR7 reply post-work item post-lock: run the transaction, then
    /// reconcile the published caller-ack claim with the in-transaction lease (retryable
    /// rollback re-arms the ack; success/stale-discard leaves it claimed).
    /// `executing_cpu` is the CPU actually running this drain, threaded explicitly from the
    /// trap/post-lock boundary (`try_split_ipcreply_direct_into_frame`'s `cpu`) — the exact
    /// mirror of the NR6 twin. It is the sole authority for the reverse remote-wake decision.
    pub(crate) fn drain_direct_reply_post_work(
        &self,
        executing_cpu: crate::kernel::scheduler::CpuId,
        work: &DirectReplyPostWork,
    ) -> Result<IpcReplyDirectSuccess, IpcReplyDirectError> {
        // See the NR6 twin: the reverse decision exists on freestanding x86_64 and AArch64 only.
        #[cfg(not(all(
            not(feature = "hosted-dev"),
            any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "riscv64"
            )
        )))]
        let _ = executing_cpu;
        let mut lease = AckLease::new_available();
        let _ = lease.claim(work.ack_seq);
        let result = self.ipc_reply_direct_txn(&work.snapshot, &work.ack, &mut lease, work.ack_seq);
        if lease.is_available() {
            crate::kernel::boot::ipcreply_direct_ack::restore(work.ack_seq);
        }
        if let Ok(success) = result {
            // Stage 199A2B4: a genuine off-lock reply delivery completed — emit the NR7 live
            // success + retirement markers (one-shot; no-op unless the x86 oracle
            // feature+selector are both active).
            crate::kernel::boot::emit_ipcreply_direct_live_markers();
            // Stage 199D — the post-enqueue REVERSE remote-wake decision, the exact mirror of the
            // NR6 twin in `drain_direct_request_post_work`.
            //
            // The woken caller was enqueued on `success.wake_target_cpu`. A wake IPI is needed
            // only when that target is a DIFFERENT CPU from the one running this drain; a local
            // enqueue lands on our own run queue and the ordinary dispatcher picks it up.
            //
            // This used to read `x86_ipccall_direct_smp_reply_enabled()` — a global oracle
            // selector — and aim at a hardcoded CPU 0, so every ordinary direct NR7 completion
            // fired a reverse wake once the NR6/NR7 production default was on. That produced a
            // spurious extra `X86_BSP_RESCHEDULE_IPI_SENT` before the oracle's own reply, which
            // RUN_D rejects (it requires exactly one). Strictly after the enqueue commit: the
            // transaction has returned `Ok` and no fallible work follows. The target sets its own
            // pending flag on IPI receipt (never a self-set from here) and dispatches through its
            // normal scheduler — no dispatch in the IPI handler.
            //
            // U3 (canonical 203C): as in the NR6 twin, the executing-CPU half of the comparison is
            // now the explicitly threaded `executing_cpu` rather than the process-global ambient
            // `scheduler.current_cpu`. No ambient fallback.
            let _ = success;
            #[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
            {
                let enqueueing_cpu = executing_cpu;
                if success.wake_target_cpu != enqueueing_cpu {
                    crate::kernel::boot::ipcreply_direct_smp_reply_note_delivered();
                    crate::arch::x86_64::smp::c2c_send_reschedule_ipi_to(
                        enqueueing_cpu,
                        success.wake_target_cpu,
                    );
                }
            }
            // QEMU-SMP2 §2: the AArch64 half of the same decision. The committed target decides;
            // the GICv2 owner refuses (writing nothing) a target that never published its
            // interface, so a wake-only AP outside `yarm.ap_user_dispatch=1` is never signalled.
            #[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
            if success.wake_target_cpu != executing_cpu {
                let _ = crate::arch::aarch64::smp::send_reschedule_sgi(
                    executing_cpu,
                    success.wake_target_cpu,
                );
            }
            // QEMU-SMP3: the RISC-V half. The SBI IPI owner publishes the work before it asks the
            // firmware to interrupt the target, and refuses (sending nothing) a target that never
            // published itself ready — so a wake-only secondary outside `yarm.ap_user_dispatch=1`
            // is never signalled.
            #[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
            if success.wake_target_cpu != executing_cpu {
                let _ = crate::arch::riscv64::ipi::send_reschedule(
                    executing_cpu,
                    success.wake_target_cpu,
                );
            }
        }
        result
    }
}
