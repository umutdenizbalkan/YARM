// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! The wake that a queued message owes to a receiver asleep beside it (VM-COPYOUT3A).
//!
//! Every route that puts a message on a queue instead of into a sleeping receiver ends here: NR 1,
//! NR 6, NR 7, the kernel's own reports, and a delivery that gave the receive back. The receiver
//! is told `WouldBlock` and receives again. One wait, one end:
//!
//! * **its place first.** A slot of the receiver's run queue is promised (rank 1) before anything
//!   of the wait changes. The wait used to end first, and a full queue then refused the thread: it
//!   was `Runnable`, on no queue, without a deadline, beside its message.
//! * **then the end of exactly this wait**, in one hold of rank 2 with rank 3 inside: the record is
//!   still there, the thread still sleeps at the record's wait generation, no delivery has claimed
//!   it. Record, result, deadline and `Runnable` change together. The record used to go first and
//!   the rest followed by thread identity. A deadline that came in between let the thread run on
//!   and sleep again, and the old wake ended *that* wait.
//! * **no place**: nothing changes. The wait goes on, deadline included, and the wake is written
//!   down in the TCB for this wait generation. The bounded scan that ends deadlines pays it
//!   when there is room. Every trap runs it.

use super::{EndpointWaiterRecord, KernelState, publish_blocked_recv_timeout_result_with_identity};
use crate::kernel::boot::KernelError;
use crate::kernel::deadline_token::DeadlineTokenHandle;
use crate::kernel::scheduler::CpuId;
use crate::kernel::syscall::SyscallError;
use crate::kernel::task::{TaskStatus, ThreadControlBlock, WaitReason};
use crate::kernel::vm::Asid;
use crate::runtime::SharedKernel;

/// A wait whose message is queued and whose thread had no place to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwedQueuedWake {
    pub endpoint_idx: usize,
    pub wait_generation: u64,
}

/// As many as one scan hands on. The rest are found by the next.
pub(crate) const OWED_WAKES_PER_SCAN: usize = super::CT_POST_WORK_SLOTS;
pub(crate) type OwedWakes = [Option<(usize, EndpointWaiterRecord)>; OWED_WAKES_PER_SCAN];

/// The thread that sleeps in exactly the receive this record names, unless a delivery has claimed
/// it. Whatever form that receive has: an NR 2 without metadata saves nothing and sleeps all the same.
pub(crate) fn unclaimed_receive_at_locked(
    tcbs: &[Option<ThreadControlBlock>],
    record: &EndpointWaiterRecord,
) -> Option<usize> {
    tcbs.iter().position(|slot| {
        slot.as_ref().is_some_and(|t| {
            t.tid == record.receiver.tid
                && t.asid.unwrap_or(Asid(0)) == record.receiver.asid
                && matches!(
                    t.status,
                    TaskStatus::Blocked(WaitReason::EndpointReceive(_))
                )
                && t.blocked_recv_generation == record.wait_generation
                && t.claimed_recv_generation != Some(record.wait_generation)
        })
    })
}

/// The wake this thread is owed, if it still sleeps in the wait it is owed for.
pub(crate) fn owed_wake_of(tcb: &ThreadControlBlock) -> Option<(usize, EndpointWaiterRecord)> {
    let owed = tcb.queued_wake_owed?;
    (matches!(
        tcb.status,
        TaskStatus::Blocked(WaitReason::EndpointReceive(_))
    ) && tcb.blocked_recv_generation == owed.wait_generation)
        .then(|| {
            (
                owed.endpoint_idx,
                EndpointWaiterRecord {
                    receiver: super::ReceiverWaiterIdentity::new(
                        tcb.tid,
                        tcb.asid.unwrap_or(Asid(0)),
                    ),
                    wait_generation: owed.wait_generation,
                },
            )
        })
}

impl SharedKernel {
    /// A message is on `endpoint_idx`'s queue: wake the receiver that sleeps beside it, if any.
    ///
    /// A receive that a delivery has claimed is left alone. The claimant completes it, or gives it
    /// back and then calls this itself.
    pub(crate) fn wake_waiter_for_endpoint_split(
        &self,
        cpu: CpuId,
        endpoint_idx: usize,
    ) -> Result<(), KernelError> {
        let record = self.with_task_tcbs_split_mut(|tcbs| {
            self.with_ipc_split_mut(|ipc| {
                let record = ipc.endpoint_waiter_record(endpoint_idx)?;
                if KernelState::endpoint_receive_claimed_locked(tcbs, &record) {
                    crate::yarm_log!(
                        "ENDPOINT_WAKE_LEFT_TO_CLAIMANT endpoint={} tid={} wait_gen={}",
                        endpoint_idx,
                        record.receiver.tid.0,
                        record.wait_generation
                    );
                    return None;
                }
                Some(record)
            })
        });
        if let Some(record) = record {
            self.wake_for_queued_message_split(cpu, endpoint_idx, record);
        }
        Ok(())
    }

    /// Pay the wakes that found no place earlier.
    pub(crate) fn pay_owed_queued_wakes_split(&self, cpu: CpuId, owed: &OwedWakes) {
        for (endpoint_idx, record) in owed.iter().flatten() {
            self.wake_for_queued_message_split(cpu, *endpoint_idx, *record);
        }
    }

    /// End the wait `record` names with `WouldBlock` and queue its thread, or change nothing.
    fn wake_for_queued_message_split(
        &self,
        cpu: CpuId,
        endpoint_idx: usize,
        record: EndpointWaiterRecord,
    ) {
        #[cfg(test)]
        crate::kernel::direct_ack_store::race_hook::fire("queued_wake_seen");
        let tid = record.receiver.tid.0;
        // Rank 1.
        let Some(place) = self.reserve_ipc_wake_split(tid, cpu) else {
            if self.owe_queued_wake_split(endpoint_idx, &record) {
                crate::yarm_log!(
                    "QUEUED_WAKE_OWED endpoint={} tid={} wait_gen={} cpu={}",
                    endpoint_idx,
                    tid,
                    record.wait_generation,
                    cpu.0
                );
            }
            return;
        };
        // Ranks 2 → 3.
        let Some(token) = self.end_receive_for_queued_message_split(endpoint_idx, &record) else {
            self.release_ipc_wake_split(place);
            return;
        };
        let _ = self.retire_taken_reply_deadline_split(token);
        #[cfg(test)]
        crate::kernel::direct_ack_store::race_hook::fire("queued_wake_published");
        crate::yarm_log!(
            "SCHED_WAKE tid={} undelivered_recv_v2=1 endpoint={} wait_gen={}",
            tid,
            endpoint_idx,
            record.wait_generation
        );
        // Rank 1: the promised slot. It cannot be refused for want of room.
        if let Some(at) = self.commit_ipc_wake_split(place) {
            crate::yarm_log!(
                "SCHED_WAKE_ENQUEUE tid={} cpu={} queue_len={} reason={}",
                tid,
                at.cpu.0,
                at.queue_len,
                at.reason
            );
        }
    }

    /// Rank 2, rank 3 inside. `None`: this wait is over, or a delivery's.
    fn end_receive_for_queued_message_split(
        &self,
        endpoint_idx: usize,
        record: &EndpointWaiterRecord,
    ) -> Option<Option<DeadlineTokenHandle>> {
        self.with_task_tcbs_split_mut(|tcbs| {
            self.with_ipc_split_mut(|ipc| {
                if ipc.endpoint_waiter_record(endpoint_idx) != Some(*record) {
                    return None;
                }
                let at = unclaimed_receive_at_locked(tcbs, record)?;
                let tcb = tcbs[at].as_mut()?;
                let _ = ipc.remove_endpoint_waiter_exact(endpoint_idx, *record);
                let _ = tcb.blocked_recv_state.take();
                publish_blocked_recv_timeout_result_with_identity(
                    tcb,
                    SyscallError::WouldBlock.code() as u64,
                    record.receiver.tid.0,
                    record.receiver.asid,
                );
                tcb.status = TaskStatus::Runnable;
                tcb.ipc_timeout_deadline = None;
                tcb.ipc_timeout_fired = false;
                tcb.queued_wake_owed = None;
                // SCHED-LOCK1 witness only: the incarnation this owner places, under rank 2.
                #[cfg(feature = "sched-lock1-witness")]
                crate::kernel::schedlock1_witness::stage_incarnation(tcb.tid.0, tcb.asid);
                Some(tcb.reply_timeout_token.take())
            })
        })
    }

    /// Rank 2. `true`: this wait was not marked before.
    fn owe_queued_wake_split(&self, endpoint_idx: usize, record: &EndpointWaiterRecord) -> bool {
        let owed = Some(OwedQueuedWake {
            endpoint_idx,
            wait_generation: record.wait_generation,
        });
        self.with_task_tcbs_split_mut(|tcbs| {
            // A claimant looks at the queue when it gives the receive back.
            unclaimed_receive_at_locked(tcbs, record)
                .and_then(|at| tcbs[at].as_mut())
                .is_some_and(|tcb| {
                    let new = tcb.queued_wake_owed != owed;
                    tcb.queued_wake_owed = owed;
                    new
                })
        })
    }
}
