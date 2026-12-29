// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VM-COPYOUT2 — a receive into the caller's own memory: NR 2 and NR 5 with a message that is
//! already waiting.
//!
//! One hold of ranks 3 → (4) → 5 → 6 takes the message, makes its capability, and writes the
//! metadata and the payload. Rank 4 is in it only when the message carries a capability.
//!
//! * **A message is taken only if its output can be written**, or if the arguments are bad, which
//!   costs the message as it always did. A page that a fork left copy-on-write is made private
//!   first, with every lock released ([`SharedKernel::cow_private_copy_split`]); then everything is
//!   looked at afresh. If the page cannot be made private, the message, its place in the queue, the
//!   waiting sender and everything the message carries are as they were.
//! * **A fork sees all of the output or none.** A clone holds ranks 5 and 6 for its whole body.
//! * **Nothing observed in one round decides another**, except the process that a thread belongs
//!   to, which never changes. Another receiver, an endpoint that is replaced, an unmap and a fork
//!   each come before the hold that commits, or after it.
//! * **A capability that cannot be made costs the message**, as it always did, and the next sender
//!   goes on. There is one exception (VM-COPYOUT2A): the receiver's table has no slot, and a private
//!   page that *this call* installed has one of them. Then a copy-on-write page is the reason, and the
//!   message stays. A full table of delegation links, or a page that someone else made private, is
//!   no such reason. The next call starts afresh: it can lose the message to the same full table.
//!
//! No other CPU is waited for inside a hold, and nothing is logged there.
//! The sender whose message moved up is woken after the hold, on every outcome that took.

use super::defs::{CapabilitySubsystem, IpcSubsystem, MemorySubsystem};
use super::ipc_state::{ResponderBinding, endpoint_take_with_refill_locked};
use super::notification_lifetime::{
    NotificationIncarnation, release_notification_refs_locked, reserve_notification_ref_locked,
};
use super::vm_image_locked::{first_page_to_copy_locked, write_judged_range_locked};
use super::{
    CowPage, CowRecovery, EndpointTakeOutcome, KernelError, ReceiverWaiterIdentity,
    ReplyRecordSetOutcome, TransferEnvelope, kernel_mut, kernel_ref,
};
use crate::kernel::capabilities::{CNodeId, CapId, CapObject, CapRights, Capability};
use crate::kernel::ipc::{Message, SenderWakeTarget, ThreadId};
use crate::kernel::recv_core::{RecvCapTransferPlan, extract_cap_transfer_plan};
use crate::kernel::scheduler::CpuId;
use crate::kernel::syscall::ipc_recv_core::{
    encode_recv_v2_meta, project_recv_delivery, recv_meta_cap_projection,
};
use crate::kernel::syscall::{OPCODE_SHARED_MEM, SyscallError};
use crate::kernel::vm::{AddressSpaceManager, Asid, VirtAddr};
use crate::runtime::SharedKernel;

/// How often one receive looks at the message before it gives up. It takes one look for a message
/// whose output is writable, one more per copy-on-write page (four at most, unless pages are taken
/// away again), and one more to learn the process of a capability's sender.
const RECEIVE_ATTEMPTS: usize = super::user_memory_state::COPY_OUT_ATTEMPTS;

/// Who receives, from where, into what.
#[derive(Debug, Clone, Copy)]
pub(crate) struct UserReceive {
    pub(crate) cpu: CpuId,
    pub(crate) tid: u64,
    pub(crate) asid: Asid,
    /// The capability's object: index and generation.
    pub(crate) endpoint: CapObject,
    pub(crate) payload: usize,
    pub(crate) room: usize,
    /// Where the recv-v2 metadata goes, if the caller asked for it.
    pub(crate) meta: Option<usize>,
}

/// What became of the output of a message that was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Output {
    Written,
    /// The metadata pointer is bad. Nothing was written and the capability is undone.
    BadMeta,
    /// The payload does not fit. The metadata was written and the capability is undone.
    Short,
    /// The payload pointer is bad. The metadata was written and the capability stays.
    BadPayload,
    /// The capability could not be made. Nothing was written.
    NoCapability(MintRefusal),
}

/// Why a taken message's capability was not made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MintRefusal {
    /// The message's envelope or what it names is not there for this receiver.
    Envelope(SyscallError),
    /// A Reply object sent as an ordinary transfer.
    ReplyAsGrant,
    /// The receiver's table is full.
    NoSlot,
    /// Anything else that the capability needs is not to be had.
    Mint(KernelError),
    /// The call was withdrawn. The slot was used for a moment and given back.
    CallWithdrawn {
        index: usize,
        generation: u64,
        cap: CapId,
        why: ReplyRecordSetOutcome,
    },
}

/// A capability that this receive put into the receiver's space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Made {
    pub(crate) cap: CapId,
    pub(crate) cnode: CNodeId,
    pub(crate) capability: Capability,
    /// Index and generation of the call's record.
    pub(crate) reply: Option<(usize, u64)>,
    binding: ResponderBinding,
    asid: Asid,
    linked: bool,
}

impl Made {
    pub(crate) fn log_reply_record(&self, tid: u64) {
        if let Some((index, generation)) = self.reply {
            super::ipc_state::log_reply_waiter_cap_set(
                index,
                generation,
                self.cap,
                Some(ReceiverWaiterIdentity::new(ThreadId(tid), self.asid)),
                self.binding,
            );
        }
    }
}

/// A message that was taken.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Taken {
    pub(crate) msg: Message,
    /// The sender whose message moved up. The caller owes it a wake, whatever `output` says.
    pub(crate) wake: Option<SenderWakeTarget>,
    pub(crate) transfer: Option<RecvCapTransferPlan>,
    /// The capability that was made, also when it was undone since.
    pub(crate) made: Option<Made>,
    pub(crate) output: Output,
}

pub(crate) enum Received {
    Taken(Taken),
    /// Taken, and nothing else done: the shared-region route goes on from here.
    SharedRegion(Message, Option<SenderWakeTarget>),
    Empty,
}

/// One look at the endpoint.
enum Round {
    Done(Received),
    /// The endpoint is gone, or this call cannot go on. Nothing was taken.
    Refused(KernelError),
    /// The process of this thread has to be known to look a capability up.
    ProcessOf(ThreadId),
    /// This page needs a private copy first.
    Private(VirtAddr),
}

impl SharedKernel {
    /// Receive the next message into user memory. `Err`: nothing was taken, nothing was written.
    pub(crate) fn receive_into_user_memory_split(
        &self,
        to: UserReceive,
    ) -> Result<Received, KernelError> {
        let max_endpoints = self.runtime_capacity_config_split_read().max_endpoints;
        let receiver = self.process_of_split(to.tid);
        let mut source = None;
        let mut used_slots = false;
        for _ in 0..RECEIVE_ATTEMPTS {
            #[cfg(test)]
            super::cow_hook::at(super::cow_hook::Step::BeforeWrite);
            let round = self.with_ipc_split_mut(|ipc| {
                let index = match live_endpoint_locked(ipc, to.endpoint, max_endpoints) {
                    Ok(index) => index,
                    Err(e) => return Round::Refused(e),
                };
                let Some(msg) = next_message_locked(ipc, index) else {
                    return Round::Done(Received::Empty);
                };
                let transfer = extract_cap_transfer_plan(&msg);
                if msg.opcode == OPCODE_SHARED_MEM && transfer.is_some_and(|t| !t.is_reply_cap) {
                    let (msg, wake) = take_locked(ipc, index);
                    return Round::Done(Received::SharedRegion(msg, wake));
                }
                let next = Next {
                    to,
                    index,
                    msg,
                    transfer,
                    receiver,
                    source,
                    used_slots,
                };
                if transfer.is_none() {
                    return self.with_vm_then_memory_split_mut(|vm, memory| {
                        next.settle(ipc, None, vm, memory)
                    });
                }
                self.with_capability_then_vm_memory_split_mut(|capability, vm, memory| {
                    next.settle(ipc, Some(capability), vm, memory)
                })
            });
            match round {
                Round::Done(received) => return Ok(received),
                Round::Refused(e) => return Err(e),
                Round::ProcessOf(tid) => source = Some((tid, self.process_of_split(tid.0))),
                Round::Private(page) => {
                    let page = CowPage {
                        cpu: to.cpu,
                        tid: to.tid,
                        asid: to.asid,
                        page,
                        parked: None,
                    };
                    let outcome = self.cow_private_copy_split(page, true);
                    #[cfg(all(feature = "vm-shared2-witness", not(feature = "hosted-dev")))]
                    crate::kernel::vm_shared2_witness::receive_copied(page, outcome);
                    outcome.for_syscall()?;
                    // Only a page that this call has put there took a slot from it.
                    used_slots |= matches!(outcome, CowRecovery::Committed { .. });
                }
            }
        }
        Err(KernelError::WouldBlock)
    }

    /// Rank 2: the process `tid` belongs to.
    pub(super) fn process_of_split(&self, tid: u64) -> Option<u64> {
        self.with_task_tcbs_split_mut(|tcbs| {
            tcbs.iter()
                .flatten()
                .find(|tcb| tcb.tid.0 == tid)
                .map(|tcb| tcb.thread_group_id.0)
        })
    }
}

/// The endpoint this capability names, if it is still that one.
fn live_endpoint_locked(
    ipc: &IpcSubsystem,
    endpoint: CapObject,
    max_endpoints: usize,
) -> Result<usize, KernelError> {
    let CapObject::Endpoint { index, generation } = endpoint else {
        return Err(KernelError::WrongObject);
    };
    if index >= max_endpoints || ipc.endpoints[index].is_none() {
        return Err(KernelError::WrongObject);
    }
    if ipc.endpoint_generations[index] != generation {
        return Err(KernelError::StaleCapability);
    }
    Ok(index)
}

/// The message [`take_locked`] would take: the head of the queue, else the first waiting sender's.
fn next_message_locked(ipc: &IpcSubsystem, index: usize) -> Option<Message> {
    let head = ipc.endpoints[index]
        .as_ref()
        .and_then(|e| kernel_ref(e).peek().copied());
    head.or_else(|| {
        ipc.endpoint_sender_waiters[index]
            .iter()
            .flatten()
            .next()
            .map(|w| w.msg)
    })
}

fn take_locked(ipc: &mut IpcSubsystem, index: usize) -> (Message, Option<SenderWakeTarget>) {
    let EndpointTakeOutcome::Took { msg, wake } = endpoint_take_with_refill_locked(ipc, index)
    else {
        unreachable!("the message was there under this same hold");
    };
    ipc.telemetry.queued_recvs = ipc.telemetry.queued_recvs.saturating_add(1);
    (msg, wake)
}

/// What a message's capability will be, before anything is made.
#[derive(Clone, Copy)]
pub(super) struct Plan {
    cnode: CNodeId,
    capability: Capability,
    from: (u64, CapId),
    reply: Option<(usize, u64)>,
}

/// The next message, while the locks are held.
pub(super) struct Next {
    pub(super) to: UserReceive,
    pub(super) index: usize,
    pub(super) msg: Message,
    pub(super) transfer: Option<RecvCapTransferPlan>,
    pub(super) receiver: Option<u64>,
    pub(super) source: Option<(ThreadId, Option<u64>)>,
    /// This call has made pages private, each of which took a slot of the receiver's table.
    pub(super) used_slots: bool,
}

impl Next {
    fn settle(
        &self,
        ipc: &mut IpcSubsystem,
        mut capability: Option<&mut CapabilitySubsystem>,
        vm: &AddressSpaceManager,
        memory: &mut MemorySubsystem,
    ) -> Round {
        // What will it carry? A message whose capability cannot be made is taken without a look at
        // the output.
        let mut plan = None;
        if let (Some(transfer), Some(capability)) = (self.transfer, capability.as_deref()) {
            match self.plan_or_source(ipc, capability, transfer) {
                Ok(Ok(p)) => plan = Some(p),
                Ok(Err(tid)) => return Round::ProcessOf(tid),
                Err(refusal) => return self.take(ipc, None, Output::NoCapability(refusal)),
            }
        }

        // Can the output be written?
        let delivery = project_recv_delivery(&self.msg);
        let payload = delivery.app_payload;
        let (output, page) = self.judge(vm, memory, payload.len());
        if let Some(page) = page {
            // The private page takes a slot too. Do not let it take the capability's.
            if let (Some(plan), Some(capability)) = (plan, capability.as_deref())
                && !two_slots_free_locked(capability, plan.cnode)
            {
                return Round::Refused(KernelError::CapabilityFull);
            }
            return Round::Private(page);
        }

        // It can, or the arguments are bad and nothing will change that. Make the capability.
        let mut made = None;
        if let (Some(plan), Some(capability)) = (plan, capability.as_deref_mut()) {
            match self.make(ipc, capability, memory, plan) {
                Ok(m) => made = Some(m),
                // Without this call's private pages there would be one. That is so whichever
                // message the pages were prepared for.
                Err(MintRefusal::NoSlot) if self.used_slots => {
                    return Round::Refused(KernelError::CapabilityFull);
                }
                Err(refusal) => return self.take(ipc, None, Output::NoCapability(refusal)),
            }
            if let Some(made) = made
                && matches!(output, Output::BadMeta | Output::Short)
            {
                undo(ipc, capability, memory, self.to.tid, plan.from, made);
            }
        }

        // Write. The metadata comes first, so the payload wins where the two overlap.
        let mut output = output;
        if let Some(meta) = self.to.meta
            && output != Output::BadMeta
        {
            let kept = made.filter(|_| output != Output::Short).map(|m| m.cap.0);
            let (cap, flags) = recv_meta_cap_projection(self.msg.flags, kept);
            let bytes = encode_recv_v2_meta(
                self.msg.sender_tid.0,
                delivery.app_opcode,
                self.msg.flags,
                payload.len() as u32,
                cap,
                flags,
                self.msg.sender_tid.0,
            );
            // Judged in this hold: it cannot fail.
            let written = write_judged_range_locked(vm, memory, self.to.asid, meta, &bytes);
            debug_assert_eq!(written, Ok(()));
        }
        if output == Output::Written
            && write_judged_range_locked(vm, memory, self.to.asid, self.to.payload, payload)
                .is_err()
        {
            debug_assert!(false, "judged in this hold");
            output = Output::BadPayload;
        }
        self.take(ipc, made, output)
    }

    fn take(&self, ipc: &mut IpcSubsystem, made: Option<Made>, output: Output) -> Round {
        let (msg, wake) = take_locked(ipc, self.index);
        debug_assert_eq!(msg, self.msg);
        if let Some(transfer) = self.transfer {
            let to = ThreadId(self.to.tid);
            let _ = crate::runtime::take_transfer_envelope_facts_locked(
                ipc,
                transfer.raw_handle,
                self.index,
                to,
            );
        }
        Round::Done(Received::Taken(Taken {
            msg,
            wake,
            transfer: self.transfer,
            made,
            output,
        }))
    }

    /// What will be written, and the first page of it that needs a private copy. Only pages that
    /// this message really writes are named.
    fn judge(
        &self,
        vm: &AddressSpaceManager,
        memory: &MemorySubsystem,
        len: usize,
    ) -> (Output, Option<VirtAddr>) {
        let asid = self.to.asid;
        let meta = match self.to.meta {
            Some(at) => {
                let len = crate::kernel::syscall::IPC_RECV_META_V2_ENCODED_LEN;
                match first_page_to_copy_locked(vm, memory, asid, at, len) {
                    Ok(page) => page,
                    Err(_) => return (Output::BadMeta, None),
                }
            }
            None => None,
        };
        if self.to.room < len {
            return (Output::Short, meta);
        }
        match first_page_to_copy_locked(vm, memory, asid, self.to.payload, len) {
            Ok(page) => (Output::Written, meta.or(page)),
            Err(_) => (Output::BadPayload, meta),
        }
    }

    /// The plan, or the thread whose process has to be known for it.
    pub(super) fn plan_or_source(
        &self,
        ipc: &IpcSubsystem,
        capability: &CapabilitySubsystem,
        transfer: RecvCapTransferPlan,
    ) -> Result<Result<Plan, ThreadId>, MintRefusal> {
        let envelope =
            envelope_for_locked(ipc, transfer.raw_handle, self.index, ThreadId(self.to.tid));
        if let Some(envelope) = envelope
            && !transfer.is_reply_cap
            && !matches!(envelope.source_object, CapObject::Reply { .. })
            && self.source.map(|s| s.0) != Some(envelope.source_tid)
        {
            return Ok(Err(envelope.source_tid));
        }
        self.plan(ipc, capability, transfer, envelope).map(Ok)
    }

    fn plan(
        &self,
        ipc: &IpcSubsystem,
        capability: &CapabilitySubsystem,
        transfer: RecvCapTransferPlan,
        envelope: Option<TransferEnvelope>,
    ) -> Result<Plan, MintRefusal> {
        use MintRefusal::Envelope;
        let envelope = envelope.ok_or(Envelope(SyscallError::InvalidCapability))?;
        let from = (envelope.source_tid.0, envelope.source_cap);
        let (granted, reply) = if transfer.is_reply_cap {
            let CapObject::Reply { index, generation } = envelope.source_object else {
                return Err(Envelope(SyscallError::WrongObject));
            };
            if envelope.shared_region.is_some() {
                return Err(Envelope(SyscallError::WrongObject));
            }
            if ipc.reply_cap_generations.get(index) != Some(&generation) {
                return Err(Envelope(SyscallError::InvalidCapability));
            }
            let granted = Capability::new(envelope.source_object, CapRights::SEND);
            (granted, Some((index, generation)))
        } else {
            if matches!(envelope.source_object, CapObject::Reply { .. }) {
                return Err(MintRefusal::ReplyAsGrant);
            }
            let source = self
                .source
                .and_then(|(_, process)| cnode_of_locked(capability, process?))
                .ok_or(Envelope(KernelError::TaskMissing.into()))?;
            let granted = capability
                .cnode_spaces
                .iter()
                .flatten()
                .find(|space| space.id == source)
                .and_then(|space| kernel_ref(&space.cspace).get(envelope.source_cap))
                .ok_or(Envelope(KernelError::InvalidCapability.into()))?;
            // The slot may hold something else than what was sent.
            if matches!(granted.object, CapObject::Reply { .. }) {
                return Err(MintRefusal::ReplyAsGrant);
            }
            (granted, None)
        };
        let cnode = self
            .receiver
            .and_then(|process| cnode_of_locked(capability, process))
            .ok_or(Envelope(SyscallError::InvalidCapability))?;
        Ok(Plan {
            cnode,
            capability: granted,
            from,
            reply,
        })
    }

    /// Make the capability and what keeps track of it, or change nothing.
    pub(super) fn make(
        &self,
        ipc: &mut IpcSubsystem,
        capability: &mut CapabilitySubsystem,
        memory: &mut MemorySubsystem,
        plan: Plan,
    ) -> Result<Made, MintRefusal> {
        use MintRefusal::Mint;
        let object = plan.capability.object;
        let notification = NotificationIncarnation::of(object);
        if let Some(notification) = notification {
            reserve_notification_ref_locked(ipc, notification).map_err(Mint)?;
        }
        let give_back = |ipc: &mut IpcSubsystem| {
            if let Some(notification) = notification {
                let _ = release_notification_refs_locked(ipc, notification, 1);
            }
        };
        if let Err(e) = super::cap_memory_mint_split::bump_memory_ref_locked(memory, object) {
            give_back(ipc);
            return Err(Mint(e));
        }
        let minted = super::cap_memory_mint_split::install_cnode_slot_locked(
            capability,
            plan.cnode,
            plan.capability,
        );
        let mut made = match minted {
            Ok(cap) => Made {
                cap,
                cnode: plan.cnode,
                capability: plan.capability,
                reply: plan.reply,
                binding: ResponderBinding::Unchanged,
                asid: self.to.asid,
                linked: false,
            },
            Err(e) => {
                super::cap_memory_mint_split::drop_memory_ref_locked(memory, object);
                give_back(ipc);
                // A mint into a table that is there fails for one reason.
                return Err(match e {
                    KernelError::CapabilityFull => MintRefusal::NoSlot,
                    e => Mint(e),
                });
            }
        };
        let to = self.to.tid;
        if let Some((index, generation)) = plan.reply {
            // The receiver of the one-shot capability is the one who may answer.
            let responder = ReceiverWaiterIdentity::new(ThreadId(to), self.to.asid);
            let (why, binding) = super::ipc_state::record_reply_waiter_cap_quiet_locked(
                ipc,
                index,
                generation,
                made.cap,
                Some(responder),
            );
            made.binding = binding;
            if why != ReplyRecordSetOutcome::Set {
                undo(ipc, capability, memory, to, plan.from, made);
                return Err(MintRefusal::CallWithdrawn {
                    index,
                    generation,
                    cap: made.cap,
                    why,
                });
            }
        } else if plan.from.0 != to {
            if let Err(e) = super::spawn_ipc_cap_txn::record_delegation_link_locked(
                capability,
                plan.from.0,
                plan.from.1,
                to,
                made.cap,
            ) {
                undo(ipc, capability, memory, to, plan.from, made);
                return Err(Mint(e));
            }
            made.linked = true;
        }
        Ok(made)
    }
}

/// Take back a capability made in this same hold: nobody has seen it. The record of a call stays,
/// and stays bound to the receiver that took it.
fn undo(
    ipc: &mut IpcSubsystem,
    capability: &mut CapabilitySubsystem,
    memory: &mut MemorySubsystem,
    to: u64,
    from: (u64, CapId),
    made: Made,
) {
    let object = made.capability.object;
    if let Some(space) = capability
        .cnode_spaces
        .iter_mut()
        .flatten()
        .find(|space| space.id == made.cnode)
    {
        kernel_mut(&mut space.cspace).fast_revoke_reply_slot(made.cap, object);
    }
    if made.linked {
        for link in kernel_mut(&mut capability.delegated_capability_links) {
            if link.is_some_and(|l| {
                (l.source_tid, l.source_cap) == from && (l.dest_tid, l.dest_cap) == (to, made.cap)
            }) {
                *link = None;
            }
        }
    }
    super::cap_memory_mint_split::drop_memory_ref_locked(memory, object);
    if let Some(notification) = NotificationIncarnation::of(object) {
        let _ = release_notification_refs_locked(ipc, notification, 1);
    }
    if let Some((index, generation)) = made.reply
        && ipc.reply_cap_generations[index] == generation
        && let Some(record) = &mut ipc.reply_caps[index]
        && record.waiter_cap_id == Some(made.cap)
    {
        record.waiter_cap_id = None;
    }
}

/// The envelope behind `handle`, if this receiver may take it from this endpoint.
fn envelope_for_locked(
    ipc: &IpcSubsystem,
    handle: u64,
    index: usize,
    receiver: ThreadId,
) -> Option<TransferEnvelope> {
    crate::runtime::transfer_envelope_for_locked(ipc, handle, index, receiver).map(|(_, e)| e)
}

fn cnode_of_locked(capability: &CapabilitySubsystem, process: u64) -> Option<CNodeId> {
    kernel_ref(&capability.process_cnodes)
        .iter()
        .flatten()
        .find(|record| record.pid == process)
        .map(|record| record.cnode)
}

pub(super) fn two_slots_free_locked(capability: &CapabilitySubsystem, cnode: CNodeId) -> bool {
    capability
        .cnode_spaces
        .iter()
        .flatten()
        .find(|space| space.id == cnode)
        .is_some_and(|space| {
            let space = kernel_ref(&space.cspace);
            space.occupied_slots().saturating_add(2) <= space.capacity()
        })
}
