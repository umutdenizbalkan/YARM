// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VM-COPYOUT3 — a message delivered into the memory of a receiver that is asleep.
//!
//! The deliverer runs on behalf of another thread, usually of another process. What it may do to
//! the receiver it may do because it *claimed* the receive, and only while the endpoint's waiter
//! record still names that receive.
//!
//! * **The claim** ([`super::ClaimedReceive`]) is written down in the receiver's TCB
//!   (`claimed_recv_generation`). It keeps other deliveries, wakes and the receive's own deadline
//!   away. It ends in one of two ways: the receive is completed, or it is given back.
//! * **The waiter record decides.** One hold of ranks 3 → (4) → 5 → 6 finds the exact record
//!   `{tid, asid, wait generation}`, finds all of the output writable, makes the capability, writes
//!   payload and metadata, and removes the record. An exit, a reply timeout, a server's death and
//!   the end of the endpoint each remove the record under rank 3 too: they come before the hold, and
//!   then nothing is written, or after it, and then the message was delivered. The address space
//!   cannot be replaced while the record is there: teardown removes the record first.
//! * **A fork sees all of the output or none**: a clone holds ranks 5 and 6 for its whole body.
//! * **A page left copy-on-write is made private first**, with every lock released, by
//!   [`SharedKernel::cow_private_copy_split`] for the claimed receive
//!   ([`super::CowPage::parked`]). Then everything is looked at afresh.
//! * **A refusal costs nothing.** What is the sender's fault, or a destination that is no
//!   destination, is the sender's error, as ever. What the receiver lacks for the moment is
//!   [`ParkedRefusal::NotReady`]: the message goes on the queue and the receiver is told to receive
//!   again, where the rules for a receiver that takes its own messages hold (VM-COPYOUT2).
//!
//! No other CPU is waited for inside a hold, and nothing is logged there.

use super::defs::{CapabilitySubsystem, IpcSubsystem, MemorySubsystem};
use super::recv_commit::{Made, MintRefusal, Next, UserReceive, two_slots_free_locked};
use super::vm_image_locked::{first_page_to_copy_locked, write_judged_range_locked};
use super::{
    BlockedRecvDeliveryResult, ClaimedReceive, CowPage, CowRecovery, EndpointWaiterRecord,
    KernelError, KernelState, ReceiverWaiterIdentity, kernel_mut, kernel_ref,
};
use crate::kernel::capabilities::{CNodeId, CapId, CapObject, CapRights, Capability};
use crate::kernel::dispatch_post_work::ReplyTerminalContinuation;
use crate::kernel::ipc::{Message, ThreadId};
use crate::kernel::recv_core::extract_cap_transfer_plan;
use crate::kernel::scheduler::CpuId;
use crate::kernel::syscall::ipc_recv_core::{encode_recv_v2_meta, project_recv_delivery};
use crate::kernel::syscall::{
    IPC_RECV_META_V2_ENCODED_LEN, SYSCALL_NO_TRANSFER_CAP, SYSCALL_RECV_META_REPLY_CAP,
    SYSCALL_RECV_META_TRANSFERRED_CAP, SyscallError, check_blocked_recv_meta_contract,
};
use crate::kernel::task::{TaskStatus, ThreadControlBlock, WaitReason};
use crate::kernel::vm::{AddressSpaceManager, VirtAddr};
use crate::runtime::{BlockedWaiterDelivery, SharedKernel, WaiterClaim};

/// How often one delivery looks at the output before it leaves the message to the receiver: as
/// often as a receiver looks for itself.
const DELIVERY_ATTEMPTS: usize = super::user_memory_state::COPY_OUT_ATTEMPTS;

/// The receive a delivery has claimed: the thread, its address space and this one wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ParkedReceive {
    pub(crate) endpoint_idx: usize,
    pub(crate) receiver: ReceiverWaiterIdentity,
    pub(crate) wait_generation: u64,
}

impl ParkedReceive {
    /// `None` for a receiver without an address space: it has no memory to deliver into.
    pub(crate) fn of(endpoint_idx: usize, claimed: &ClaimedReceive) -> Option<Self> {
        Some(Self {
            endpoint_idx,
            receiver: ReceiverWaiterIdentity::new(claimed.tid, claimed.asid?),
            wait_generation: claimed.wait_generation,
        })
    }

    fn record(&self) -> EndpointWaiterRecord {
        EndpointWaiterRecord {
            receiver: self.receiver,
            wait_generation: self.wait_generation,
        }
    }

    /// Rank 3: does the endpoint still name this receive?
    pub(crate) fn is_waiting_locked(&self, ipc: &IpcSubsystem) -> bool {
        ipc.endpoint_waiter_record(self.endpoint_idx) == Some(self.record())
    }

    /// Rank 2: is this thread asleep in this receive, and the receive claimed?
    pub(crate) fn is_claimed_locked(&self, tcbs: &[Option<ThreadControlBlock>]) -> bool {
        tcbs.iter().flatten().any(|t| {
            t.tid == self.receiver.tid
                && t.asid == Some(self.receiver.asid)
                && t.blocked_recv_generation == self.wait_generation
                && matches!(
                    t.status,
                    TaskStatus::Blocked(WaitReason::EndpointReceive(_))
                )
                // The control `nc-f3-direct-unclaimed` delivers without a claim.
                && (cfg!(feature = "nc-f3-direct-unclaimed")
                    || t.claimed_recv_generation == Some(self.wait_generation))
        })
    }
}

/// Why nothing was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParkedRefusal {
    /// The receive ended meanwhile.
    Gone,
    /// The receiver could take this message, but not now: no frame, no object, no slot, an
    /// invalidation that was not answered, or pages that were taken away again each time.
    NotReady(KernelError),
    /// The receiver has no such memory: which of the two ranges, and why.
    BadOutput(usize, KernelError),
    /// The message itself cannot be delivered.
    BadMessage(SyscallError),
}

/// What the holder of all four locks decides once the output is found writable.
pub(crate) enum Commit<R> {
    Done(R),
    /// Nothing was changed.
    Refused(ParkedRefusal),
    /// Nothing was changed: the process of this thread has to be known first.
    ProcessOf(ThreadId),
}

/// The process of a thread, once asked for.
pub(crate) type SourceProcess = Option<(ThreadId, Option<u64>)>;

enum Round<R> {
    Commit(Commit<R>),
    Private(VirtAddr),
}

/// Where a delivery goes, and what it will write.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ParkedOutput {
    /// The CPU that delivers.
    pub(crate) cpu: CpuId,
    pub(crate) to: ParkedReceive,
    /// Payload, metadata: exactly the bytes that will be written.
    pub(crate) ranges: [(usize, usize); 2],
    /// The receiver's table, if a capability will need a slot of it.
    pub(crate) slot_in: Option<CNodeId>,
}

impl SharedKernel {
    /// Run `commit` in one hold of ranks 3 → 4 → 5 → 6 (rank 4 only with `slot_in`) in which the
    /// receive is still waiting and every byte of `out.ranges` can be written.
    pub(crate) fn with_parked_output_split<R>(
        &self,
        out: ParkedOutput,
        mut commit: impl FnMut(
            &mut IpcSubsystem,
            Option<&mut CapabilitySubsystem>,
            &AddressSpaceManager,
            &mut MemorySubsystem,
            SourceProcess,
        ) -> Commit<R>,
    ) -> Result<R, ParkedRefusal> {
        let to = out.to;
        let asid = to.receiver.asid;
        let mut source: SourceProcess = None;
        #[cfg(all(feature = "vm-shared2-witness", not(feature = "hosted-dev")))]
        let began = crate::kernel::vm_shared2_witness::delivery_begins(self, &out);
        for _ in 0..DELIVERY_ATTEMPTS {
            #[cfg(test)]
            super::cow_hook::at(super::cow_hook::Step::BeforeWrite);
            let mut round = |ipc: &mut IpcSubsystem,
                             capability: Option<&mut CapabilitySubsystem>,
                             vm: &AddressSpaceManager,
                             memory: &mut MemorySubsystem| {
                let mut page = None;
                for (which, (at, len)) in out.ranges.into_iter().enumerate() {
                    match first_page_to_copy_locked(vm, memory, asid, at, len) {
                        Ok(p) => page = page.or(p),
                        Err(e) => {
                            return Round::Commit(Commit::Refused(ParkedRefusal::BadOutput(
                                which, e,
                            )));
                        }
                    }
                }
                let Some(page) = page else {
                    return Round::Commit(commit(ipc, capability, vm, memory, source));
                };
                // The private page takes a slot too. Do not let it take the capability's.
                if let (Some(cnode), Some(capability)) = (out.slot_in, capability)
                    && !two_slots_free_locked(capability, cnode)
                {
                    return Round::Commit(Commit::Refused(ParkedRefusal::NotReady(
                        KernelError::CapabilityFull,
                    )));
                }
                Round::Private(page)
            };
            let round = self.with_ipc_split_mut(|ipc| {
                if !to.is_waiting_locked(ipc) {
                    return Round::Commit(Commit::Refused(ParkedRefusal::Gone));
                }
                if out.slot_in.is_some() {
                    self.with_capability_then_vm_memory_split_mut(|capability, vm, memory| {
                        round(ipc, Some(capability), vm, memory)
                    })
                } else {
                    self.with_vm_then_memory_split_mut(|vm, memory| round(ipc, None, vm, memory))
                }
            });
            match round {
                Round::Commit(Commit::Done(r)) => {
                    #[cfg(all(feature = "vm-shared2-witness", not(feature = "hosted-dev")))]
                    crate::kernel::vm_shared2_witness::delivery_stored(self, &out, began);
                    return Ok(r);
                }
                Round::Commit(Commit::Refused(why)) => return Err(why),
                Round::Commit(Commit::ProcessOf(tid)) => {
                    source = Some((tid, self.process_of_split(tid.0)));
                }
                Round::Private(page) => {
                    let page = CowPage {
                        cpu: out.cpu,
                        tid: to.receiver.tid.0,
                        asid,
                        page,
                        parked: Some(to),
                    };
                    let outcome = self.cow_private_copy_split(page, true);
                    #[cfg(all(feature = "vm-shared2-witness", not(feature = "hosted-dev")))]
                    crate::kernel::vm_shared2_witness::receive_copied(page, outcome);
                    match (outcome, outcome.for_syscall()) {
                        (_, Ok(())) => {}
                        (CowRecovery::RefusedIdentityChanged, _) => {
                            return Err(ParkedRefusal::Gone);
                        }
                        (_, Err(e)) => return Err(ParkedRefusal::NotReady(e)),
                    }
                }
            }
        }
        Err(ParkedRefusal::NotReady(KernelError::WouldBlock))
    }

    /// Rank 2: complete a claimed receive whose output is written and whose waiter record is gone.
    /// The result, the end of the deadline and `Runnable` are one step. `false`: the receiver died.
    pub(crate) fn complete_claimed_receive_split(
        &self,
        to: &ParkedReceive,
        result: BlockedRecvDeliveryResult,
    ) -> bool {
        let token = self.with_task_tcbs_split_mut(|tcbs| {
            if !to.is_claimed_locked(tcbs) {
                return None;
            }
            KernelState::publish_blocked_recv_delivery_result_locked(
                tcbs,
                to.receiver.tid.0,
                result,
            );
            let tcb = tcbs
                .iter_mut()
                .flatten()
                .find(|t| t.tid == to.receiver.tid)?;
            tcb.status = TaskStatus::Runnable;
            tcb.claimed_recv_generation = None;
            tcb.ipc_timeout_deadline = None;
            tcb.ipc_timeout_fired = false;
            // SCHED-LOCK1 witness only: the incarnation this owner places, under rank 2.
            #[cfg(feature = "sched-lock1-witness")]
            crate::kernel::schedlock1_witness::stage_incarnation(to.receiver.tid.0, tcb.asid);
            Some(tcb.reply_timeout_token.take())
        });
        if let Some(token) = token {
            let _ = self.retire_taken_reply_deadline_split(token);
        }
        token.is_some()
    }

    /// A claimed receive that took nothing goes back to sleep as it was. Who queued a message
    /// while it was claimed left the wake to the claimant, so the receiver is woken for it now.
    /// Its promised place is gone by then; the wake asks for one of its own, and is owed if there is none.
    pub(crate) fn give_back_receive_split(
        &self,
        cpu: CpuId,
        endpoint_idx: usize,
        claimed: &ClaimedReceive,
    ) {
        let _ = self.restore_claimed_receive_split(claimed);
        if self.endpoint_has_work_split_read(endpoint_idx) {
            let _ = self.wake_waiter_for_endpoint_split(cpu, endpoint_idx);
        }
    }

    /// Rank 3: is there a message to take, in the queue or in a waiting sender's hands?
    fn endpoint_has_work_split_read(&self, endpoint_idx: usize) -> bool {
        self.with_ipc_split_mut(|ipc| {
            ipc.endpoints
                .get(endpoint_idx)
                .and_then(Option::as_ref)
                .is_some_and(|e| kernel_ref(e).queued() > 0)
                || ipc
                    .endpoint_sender_waiters
                    .get(endpoint_idx)
                    .is_some_and(|w| w.iter().any(Option::is_some))
        })
    }

    /// Deliver `d.msg` into the receiver asleep at `d.endpoint_idx`, wake it, and say so: or
    /// change nothing.
    ///
    /// `Err`: the sender's answer. [`BlockedWaiterDelivery::ClaimLost`]: this receive is another
    /// delivery's, or over. [`BlockedWaiterDelivery::NotReady`]: the message belongs on the queue,
    /// and the receiver, once it is there, has to be woken to take it.
    pub(crate) fn deliver_to_parked_receiver_split(
        &self,
        d: ParkedDelivery<'_>,
    ) -> Result<BlockedWaiterDelivery, SyscallError> {
        // Rank 1: the receiver's place in its run queue, promised before anything is claimed.
        let Some(placement) = self.reserve_ipc_wake_split(d.waiter_tid, d.cpu) else {
            // A receiver that is gone has no place either.
            let there = self.endpoint_waiter_tid_split_read(d.endpoint_idx);
            if there.map(|t| t.0) != Some(d.waiter_tid) {
                return Ok(BlockedWaiterDelivery::ClaimLost);
            }
            crate::yarm_log!(
                "PARKED_DELIVERY_NO_PLACE cpu={} waiter_tid={} endpoint={} result=would_block",
                d.cpu.0,
                d.waiter_tid,
                d.endpoint_idx
            );
            return Err(SyscallError::WouldBlock);
        };
        // Ranks 2 → 3: the claim.
        let Some(claimed) =
            self.claim_endpoint_receive_split(d.endpoint_idx, None, d.waiter_tid, None, None)
        else {
            self.release_ipc_wake_split(placement);
            return Ok(BlockedWaiterDelivery::ClaimLost);
        };
        // VR1-F2 witness (`nr6-settle-witness`, default-off): the probe's paired delivery holds
        // its claim here until the paired caller has settled. No lock is held here.
        #[cfg(feature = "nr6-settle-witness")]
        crate::kernel::nr6_settle_witness::before_waiter_clear(d.endpoint_idx, d.cpu, d.waiter_tid);
        let (to, made) = match self.store_parked_message_split(&d, &claimed) {
            Ok(done) => done,
            Err(why) => {
                self.release_ipc_wake_split(placement);
                #[cfg(test)]
                crate::kernel::direct_ack_store::race_hook::fire("parked_refused");
                self.give_back_receive_split(d.cpu, d.endpoint_idx, &claimed);
                crate::yarm_log!(
                    "PARKED_DELIVERY_REFUSED cpu={} waiter_tid={} endpoint={} wait_gen={} class={} why={:?}",
                    d.cpu.0,
                    d.waiter_tid,
                    d.endpoint_idx,
                    claimed.wait_generation,
                    d.class.slug(),
                    why
                );
                return match why {
                    ParkedRefusal::Gone => Ok(BlockedWaiterDelivery::ClaimLost),
                    ParkedRefusal::NotReady(_) => Ok(BlockedWaiterDelivery::NotReady),
                    ParkedRefusal::BadOutput(_, e) => Err(e.into()),
                    ParkedRefusal::BadMessage(e) => Err(e),
                };
            }
        };
        // Delivered. Nothing below can fail in a way that would give the message back.
        #[cfg(test)]
        crate::kernel::direct_ack_store::race_hook::fire("parked_stored");
        self.log_parked_stored(&d, made);
        if let Some(reply) = d.reply {
            self.settle_delivered_reply_continuation_split(reply);
        }
        let result = BlockedRecvDeliveryResult {
            recv_abi: claimed.state.recv_abi,
            sender_tid: d.msg.sender_tid.0,
            payload_len: project_recv_delivery(d.msg).app_payload.len(),
            transfer_cap: made.map(|m| m.cap),
        };
        if self.complete_claimed_receive_split(&to, result) {
            if let Some(at) = self.commit_ipc_wake_split(placement) {
                crate::yarm_log!(
                    "SCHED_WAKE_ENQUEUE tid={} cpu={} queue_len={} reason={}",
                    d.waiter_tid,
                    at.cpu.0,
                    at.queue_len,
                    at.reason
                );
            }
        } else {
            self.release_ipc_wake_split(placement);
        }
        self.log_parked_woken(&d, claimed.state.recv_abi.writes_recv_v2_meta());
        Ok(BlockedWaiterDelivery::Produced)
    }

    /// The hold that delivers: capability, payload, metadata, envelope and waiter record.
    fn store_parked_message_split(
        &self,
        d: &ParkedDelivery<'_>,
        claimed: &ClaimedReceive,
    ) -> Result<(ParkedReceive, Option<Made>), ParkedRefusal> {
        use ParkedRefusal::{BadMessage, NotReady};
        let to = ParkedReceive::of(d.endpoint_idx, claimed)
            .ok_or(BadMessage(SyscallError::InvalidArgs))?;
        let state = &claimed.state;
        let delivery = project_recv_delivery(d.msg);
        let payload = delivery.app_payload;
        if state.payload_user_len < payload.len() {
            return Err(BadMessage(SyscallError::InvalidArgs));
        }
        check_blocked_recv_meta_contract(state).map_err(BadMessage)?;
        let v2 = state.recv_abi.writes_recv_v2_meta();
        let transfer = match d.class {
            ParkedClass::Plain => None,
            _ => Some(
                extract_cap_transfer_plan(d.msg)
                    .ok_or(BadMessage(SyscallError::InvalidCapability))?,
            ),
        };
        // A capability goes only to a receiver whose own capability still names this endpoint.
        if transfer.is_some() {
            let endpoint = self
                .resolve_capability_for_task_split(d.waiter_tid, state.recv_cap)
                .map_err(|e| BadMessage(e.into()))?
                .object;
            if !matches!(endpoint, CapObject::Endpoint { index, .. } if index == d.endpoint_idx) {
                return Err(BadMessage(SyscallError::InvalidCapability));
            }
        }
        let receiver = transfer.and_then(|_| self.process_of_split(d.waiter_tid));
        let slot_in = transfer.and_then(|_| self.task_cnode_split(d.waiter_tid));
        if transfer.is_some() && slot_in.is_none() {
            return Err(BadMessage(SyscallError::InvalidCapability));
        }
        let meta_len = if v2 { IPC_RECV_META_V2_ENCODED_LEN } else { 0 };
        let out = ParkedOutput {
            cpu: d.cpu,
            to,
            ranges: [
                (state.payload_user_ptr, payload.len()),
                (state.meta_user_ptr, meta_len),
            ],
            slot_in,
        };
        let made = self.with_parked_output_split(out, |ipc, capability, vm, memory, source| {
            let mut made = None;
            if let (Some(transfer), Some(capability)) = (transfer, capability) {
                let next = Next {
                    to: UserReceive {
                        cpu: d.cpu,
                        tid: d.waiter_tid,
                        asid: to.receiver.asid,
                        // The endpoint is the one the record was found at in this hold.
                        endpoint: CapObject::Endpoint {
                            index: d.endpoint_idx,
                            generation: ipc.endpoint_generations[d.endpoint_idx],
                        },
                        payload: state.payload_user_ptr,
                        room: state.payload_user_len,
                        meta: v2.then_some(state.meta_user_ptr),
                    },
                    index: d.endpoint_idx,
                    msg: *d.msg,
                    transfer: Some(transfer),
                    receiver,
                    source,
                    used_slots: false,
                };
                let plan = match next.plan_or_source(ipc, capability, transfer) {
                    Ok(Ok(plan)) => plan,
                    Ok(Err(tid)) => return Commit::ProcessOf(tid),
                    Err(e) => return Commit::Refused(refused(e)),
                };
                match next.make(ipc, capability, memory, plan) {
                    Ok(m) => made = Some(m),
                    Err(e) => return Commit::Refused(refused(e)),
                }
            }
            let written =
                write_judged_range_locked(vm, memory, to.receiver.asid, out.ranges[0].0, payload);
            debug_assert_eq!(written, Ok(()), "judged in this hold");
            if v2 {
                let (cap, flags) = match (made, d.class) {
                    (Some(m), ParkedClass::ReplyCap) => (m.cap.0, SYSCALL_RECV_META_REPLY_CAP),
                    (Some(m), _) => (m.cap.0, SYSCALL_RECV_META_TRANSFERRED_CAP),
                    (None, _) => (SYSCALL_NO_TRANSFER_CAP, 0),
                };
                // A delivery into a sleeper leaves the status word and the message flags zero.
                let meta = encode_recv_v2_meta(
                    0,
                    delivery.app_opcode,
                    0,
                    payload.len() as u32,
                    cap,
                    flags as u64,
                    d.msg.sender_tid.0,
                );
                let written =
                    write_judged_range_locked(vm, memory, to.receiver.asid, out.ranges[1].0, &meta);
                debug_assert_eq!(written, Ok(()), "judged in this hold");
            }
            if let Some(transfer) = transfer {
                let _ = crate::runtime::take_transfer_envelope_facts_locked(
                    ipc,
                    transfer.raw_handle,
                    d.endpoint_idx,
                    to.receiver.tid,
                );
            }
            let removed = ipc.remove_endpoint_waiter_exact(d.endpoint_idx, to.record());
            debug_assert!(removed, "found in this hold");
            Commit::Done(made)
        })?;
        return Ok((to, made));

        fn refused(why: MintRefusal) -> ParkedRefusal {
            match why {
                MintRefusal::Envelope(e) => BadMessage(e),
                MintRefusal::ReplyAsGrant | MintRefusal::CallWithdrawn { .. } => {
                    BadMessage(SyscallError::WrongObject)
                }
                MintRefusal::NoSlot => NotReady(KernelError::CapabilityFull),
                MintRefusal::Mint(e) => NotReady(e),
            }
        }
    }

    /// The direct CALL, in one hold: the server's one-shot capability, its waiter record, the
    /// request, the reply record's binding. A capability that is taken back was never there to be
    /// inherited.
    pub(crate) fn store_direct_request_split(
        &self,
        out: ParkedOutput,
        waiter: DirectWaiter,
        (index, generation): (usize, u64),
        payload: &[u8],
        meta: impl Fn(CapId) -> [u8; IPC_RECV_META_V2_ENCODED_LEN],
    ) -> Result<(CapId, WaiterClaim), ParkedRefusal> {
        let object = CapObject::Reply { index, generation };
        let done = self.with_parked_output_split(out, |ipc, capability, vm, memory, _| {
            let (Some(capability), Some(cnode)) = (capability, out.slot_in) else {
                return Commit::Refused(ParkedRefusal::Gone);
            };
            let cap = match super::cap_memory_mint_split::install_cnode_slot_locked(
                capability,
                cnode,
                Capability::new(object, CapRights::SEND),
            ) {
                Ok(cap) => cap,
                Err(e) => return Commit::Refused(ParkedRefusal::NotReady(e)),
            };
            let Some(claim) = waiter.claim_locked(ipc, &out.to) else {
                if let Some(space) = capability
                    .cnode_spaces
                    .iter_mut()
                    .flatten()
                    .find(|space| space.id == cnode)
                {
                    kernel_mut(&mut space.cspace).fast_revoke_reply_slot(cap, object);
                }
                return Commit::Refused(ParkedRefusal::Gone);
            };
            // The record is this call's own reservation: nobody else can have it.
            if ipc.reply_cap_generations[index] == generation
                && let Some(record) = &mut ipc.reply_caps[index]
            {
                record.waiter_cap_id = Some(cap);
            }
            store_both_locked(vm, memory, &out, payload, &meta(cap));
            Commit::Done((cap, claim))
        })?;
        // IPC-LEASE1 hosted interleaving point (see `sr_claim_endpoint_waiter_split`).
        #[cfg(test)]
        crate::kernel::direct_ack_store::race_hook::fire("waiter_claimed");
        Ok(done)
    }

    /// The direct reply, in one hold: the caller's waiter record, payload and metadata.
    pub(crate) fn store_direct_reply_split(
        &self,
        out: ParkedOutput,
        waiter: DirectWaiter,
        payload: &[u8],
        meta: &[u8; IPC_RECV_META_V2_ENCODED_LEN],
    ) -> Result<WaiterClaim, ParkedRefusal> {
        let claim = self.with_parked_output_split(out, |ipc, _, vm, memory, _| {
            let Some(claim) = waiter.claim_locked(ipc, &out.to) else {
                return Commit::Refused(ParkedRefusal::Gone);
            };
            store_both_locked(vm, memory, &out, payload, meta);
            Commit::Done(claim)
        })?;
        #[cfg(test)]
        crate::kernel::direct_ack_store::race_hook::fire("waiter_claimed");
        Ok(claim)
    }
}

/// How a direct route takes the waiter it delivers to: as whom, and with which acknowledgement.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DirectWaiter {
    pub(crate) endpoint_generation: u64,
    pub(crate) owner: super::waiter_ownership::WaiterOwner,
    pub(crate) lease: super::HeldDirectAckLease,
}

impl DirectWaiter {
    fn claim_locked(self, ipc: &mut IpcSubsystem, to: &ParkedReceive) -> Option<WaiterClaim> {
        crate::runtime::sr_claim_endpoint_waiter_locked(
            ipc,
            to.endpoint_idx,
            self.endpoint_generation,
            to.receiver,
            self.owner,
            Some(self.lease),
        )
    }
}

fn store_both_locked(
    vm: &AddressSpaceManager,
    memory: &mut MemorySubsystem,
    out: &ParkedOutput,
    payload: &[u8],
    meta: &[u8],
) {
    let asid = out.to.receiver.asid;
    let a = write_judged_range_locked(vm, memory, asid, out.ranges[0].0, payload);
    let b = write_judged_range_locked(vm, memory, asid, out.ranges[1].0, meta);
    debug_assert_eq!((a, b), (Ok(()), Ok(())), "judged in this hold");
}

/// What kind of message a delivery carries; the caller has checked it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParkedClass {
    Plain,
    OrdinaryCap,
    ReplyCap,
}

impl ParkedClass {
    /// The name this class has always had in the delivery markers.
    pub(crate) fn slug(self) -> &'static str {
        match self {
            Self::Plain => "blocked_waiter_plain",
            Self::OrdinaryCap => "blocked_waiter_ordinary_cap",
            Self::ReplyCap => "blocked_waiter_reply_cap",
        }
    }
}

/// One message for one sleeping receiver.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ParkedDelivery<'a> {
    /// The CPU that delivers.
    pub(crate) cpu: CpuId,
    /// NR 1 delivers, and has its own markers (`IPC_SEND_*BOUNDARY_*`).
    pub(crate) from_send: bool,
    pub(crate) waiter_tid: u64,
    pub(crate) endpoint_idx: usize,
    pub(crate) msg: &'a Message,
    pub(crate) class: ParkedClass,
    /// The reply this delivery is, if it is one: settled after the output is written and before
    /// the caller runs.
    pub(crate) reply: Option<&'a ReplyTerminalContinuation>,
}

/// The markers of a delivery. They are those of the deferred executors this one replaced, in the
/// same order: what they attest is that the receive completed, not who completed it.
impl SharedKernel {
    fn log_parked_stored(&self, d: &ParkedDelivery<'_>, made: Option<Made>) {
        let (kind, tid) = (d.class.slug(), d.waiter_tid);
        crate::yarm_log!(
            "DISPATCH_POST_WORK_SNAPSHOT_OK kind={} waiter_tid={}",
            kind,
            tid
        );
        crate::yarm_log!("DISPATCH_POST_WORK_GLOBAL_DROPPED_OK kind={}", kind);
        match (d.class, made) {
            (ParkedClass::OrdinaryCap, Some(m)) => {
                crate::yarm_log!(
                    "DISPATCH_POST_WORK_CAP_TRANSFER_SEAM_OK kind={} local_cap={}",
                    kind,
                    m.cap.0
                );
                crate::yarm_log!(
                    "IPC_TRANSFER_CAP_MATERIALIZE_OK receiver_tid={} local_cap={}",
                    tid,
                    m.cap.0
                );
                self.log_ordinary_cap_object_identity(
                    tid,
                    m.cnode,
                    m.capability.object,
                    m.capability.rights(),
                    m.cap,
                );
                if d.from_send {
                    crate::yarm_log!(
                        "IPC_SEND_CAP_BOUNDARY_MATERIALIZE_OK waiter_tid={} local_cap={}",
                        tid,
                        m.cap.0
                    );
                }
            }
            (ParkedClass::ReplyCap, Some(m)) => {
                let (index, generation) = m.reply.unwrap_or_default();
                crate::yarm_log!(
                    "REPLY_CAP_RANK_SEAM_BEGIN waiter_tid={} reply_index={} reply_gen={}",
                    tid,
                    index,
                    generation
                );
                crate::yarm_log!(
                    "REPLY_CAP_RANK_SEAM_MINT_OK waiter_tid={} local_cap={}",
                    tid,
                    m.cap.0
                );
                if d.from_send {
                    crate::yarm_log!(
                        "IPC_SEND_REPLY_CAP_BOUNDARY_MATERIALIZE_OK waiter_tid={} local_cap={}",
                        tid,
                        m.cap.0
                    );
                }
                m.log_reply_record(tid);
                crate::yarm_log!(
                    "REPLY_CAP_RANK_SEAM_IPC_RECORD_OK waiter_tid={} local_cap={}",
                    tid,
                    m.cap.0
                );
                if d.from_send {
                    // Read back out of the receiver's table: the object and rights it really holds.
                    let held = self.resolved_capability_split(m.cnode, m.cap);
                    crate::yarm_log!(
                        "IPCSEND_REPLY_CAP_OBJECT_IDENTITY_OK arch={} object_match={} target_match=1 reply_metadata=1",
                        ARCH,
                        u8::from(held.map(|c| c.object) == Some(m.capability.object))
                    );
                    crate::yarm_log!(
                        "IPCSEND_REPLY_CAP_RIGHTS_OK arch={} delegation=1 destination_rights_ok={} source_cap_present=1",
                        ARCH,
                        u8::from(held.map(|c| c.rights()) == Some(CapRights::SEND))
                    );
                }
            }
            _ => {}
        }
        crate::yarm_log!("DISPATCH_POST_WORK_USER_COPY_OK kind={}", kind);
        if d.from_send {
            match d.class {
                ParkedClass::Plain => {
                    crate::yarm_log!("IPC_SEND_BOUNDARY_USER_COPY_OK waiter_tid={}", tid);
                }
                ParkedClass::OrdinaryCap => {
                    crate::yarm_log!("IPC_SEND_CAP_BOUNDARY_USER_COPY_OK waiter_tid={}", tid);
                }
                ParkedClass::ReplyCap => crate::yarm_log!(
                    "IPC_SEND_REPLY_CAP_BOUNDARY_USER_COPY_OK waiter_tid={}",
                    tid
                ),
            }
        }
        if d.class == ParkedClass::Plain {
            crate::yarm_log!("DISPATCH_POST_WORK_EXECUTE_OK kind={}", kind);
        }
        crate::yarm_log!("IPC_SEND_SPLIT_RECV_V2_CLEAR_WAITER receiver_tid={}", tid);
    }

    fn log_parked_woken(&self, d: &ParkedDelivery<'_>, v2: bool) {
        let (kind, tid) = (d.class.slug(), d.waiter_tid);
        crate::yarm_log!("DISPATCH_POST_WORK_WAKE_OK kind={}", kind);
        if d.from_send {
            match d.class {
                ParkedClass::Plain => {
                    crate::yarm_log!("IPC_SEND_BOUNDARY_WAKE_OK waiter_tid={}", tid);
                    crate::yarm_log!("IPC_SEND_BOUNDARY_SPLIT_DONE result=ok waiter_tid={}", tid);
                    super::maybe_log_ipc_send_plain_retired();
                }
                ParkedClass::OrdinaryCap => {
                    crate::yarm_log!("IPC_SEND_CAP_BOUNDARY_WAKE_OK waiter_tid={}", tid);
                    crate::yarm_log!(
                        "IPC_SEND_CAP_BOUNDARY_SPLIT_DONE result=ok waiter_tid={}",
                        tid
                    );
                    super::maybe_log_ipc_send_ordinary_cap_retired();
                }
                ParkedClass::ReplyCap => {
                    crate::yarm_log!("IPC_SEND_REPLY_CAP_BOUNDARY_WAKE_OK waiter_tid={}", tid);
                    crate::yarm_log!(
                        "IPC_SEND_REPLY_CAP_BOUNDARY_SPLIT_DONE result=ok waiter_tid={}",
                        tid
                    );
                    super::maybe_log_ipc_send_reply_cap_retired();
                }
            }
        }
        if v2 {
            crate::yarm_log!("IPC_RECV_V2_META_BLOCKED_WAITER_OK tid={} len=40", tid);
        }
        if d.class == ParkedClass::ReplyCap {
            crate::yarm_log!("REPLY_CAP_RANK_SEAM_DONE result=ok");
        }
        crate::yarm_log!("DISPATCH_POST_WORK_DONE kind={} result=ok", kind);
    }
}

const ARCH: &str = if cfg!(target_arch = "x86_64") {
    "x86_64"
} else if cfg!(target_arch = "aarch64") {
    "aarch64"
} else {
    "riscv64"
};
