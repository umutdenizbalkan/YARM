// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

use super::*;
impl KernelState {
    pub fn current_task_cnode(&self) -> Option<CNodeId> {
        let tid = self.current_tid()?;
        self.task_cnode(tid)
    }

    pub fn task_cnode(&self, tid: u64) -> Option<CNodeId> {
        self.with_task_then_capability(|tcbs, capability| {
            let pid = tcbs
                .iter()
                .flatten()
                .find(|tcb| tcb.tid.0 == tid)
                .map(|tcb| tcb.thread_group_id.0)?;
            capability
                .process_cnodes
                .iter()
                .flatten()
                .find(|record| record.pid == pid)
                .map(|record| record.cnode)
        })
    }

    pub(crate) fn process_cnode_for_pid(&self, pid: u64) -> Option<CNodeId> {
        self.with_capability_state(|capability| {
            capability
                .process_cnodes
                .iter()
                .flatten()
                .find(|record| record.pid == pid)
                .map(|record| record.cnode)
        })
    }

    /// Bind a process id to its CNode — broad entry.
    /// Body: [`set_process_cnode_for_pid_locked`], capability rank 4.
    pub(crate) fn set_process_cnode_for_pid(
        &mut self,
        pid: u64,
        cnode: CNodeId,
    ) -> Result<(), KernelError> {
        self.with_capability_state_mut(|capability| {
            set_process_cnode_for_pid_locked(capability, pid, cnode)
        })
    }

    pub(crate) fn maybe_cleanup_process_cnode_for_pid(&mut self, pid: u64) {
        #[derive(Default)]
        struct ProcessCnodeCleanupTelemetry {
            revoked_caps: usize,
            removed_delegation_links: usize,
            removed_cnode_space: bool,
            removed_process_record: bool,
        }

        let has_live_threads = self.with_tcbs(|tcbs| {
            tcbs.iter()
                .flatten()
                .any(|tcb| tcb.thread_group_id.0 == pid && tcb.status != TaskStatus::Dead)
        });
        if has_live_threads {
            return;
        }
        let mut reclaimed_asids = [None; MAX_TASKS];
        let mut reclaimed_asid_len = 0usize;
        self.with_tcbs(|tcbs| {
            for tcb in tcbs.iter().flatten() {
                if tcb.thread_group_id.0 != pid {
                    continue;
                }
                let Some(asid) = tcb.asid else {
                    continue;
                };
                if reclaimed_asids
                    .iter()
                    .take(reclaimed_asid_len)
                    .flatten()
                    .any(|candidate| *candidate == asid)
                {
                    continue;
                }
                if reclaimed_asid_len < reclaimed_asids.len() {
                    reclaimed_asids[reclaimed_asid_len] = Some(asid);
                    reclaimed_asid_len += 1;
                }
            }
        });
        for asid in reclaimed_asids
            .into_iter()
            .take(reclaimed_asid_len)
            .flatten()
        {
            let _ = self.destroy_user_address_space_by_asid(asid);
        }
        self.purge_transfer_envelopes_for_pid(pid);
        self.purge_active_transfer_mappings_for_pid(pid);
        let Some(cnode) = self.process_cnode_for_pid(pid) else {
            return;
        };
        let cnode_slot_capacity = self.cnode_slot_capacity(cnode).unwrap_or(0);
        let mut telemetry = ProcessCnodeCleanupTelemetry::default();

        loop {
            let next_live_cap = self.with_capability_state(|capability| {
                capability
                    .cnode_spaces
                    .iter()
                    .flatten()
                    .find(|space| space.id == cnode)
                    .and_then(|space| kernel_ref(&space.cspace).live_cap_ids().next())
            });
            let Some(cap) = next_live_cap else {
                break;
            };
            // VM-REAP1: a revoke that cannot run (no heap for its scratch) would find the same
            // capability again for ever. What it leaves goes with the space below.
            if self.revoke_capability_in_cnode(cnode, cap).is_err() {
                break;
            }
            telemetry.revoked_caps = telemetry.revoked_caps.saturating_add(1);
        }

        let mut removed_delegation_links = 0usize;
        for idx in 0..MAX_DELEGATED_CAPABILITY_LINKS {
            let maybe_record =
                self.with_capability_state(|capability| capability.delegated_capability_links[idx]);
            let Some(record) = maybe_record else {
                continue;
            };
            let source_pid = self
                .process_id(record.source_tid)
                .unwrap_or(record.source_tid);
            let dest_pid = self.process_id(record.dest_tid).unwrap_or(record.dest_tid);
            if link_names_process(source_pid, dest_pid, pid) {
                self.with_capability_state_mut(|capability| {
                    capability.delegated_capability_links[idx] = None;
                });
                removed_delegation_links = removed_delegation_links.saturating_add(1);
            }
        }
        telemetry.removed_delegation_links = telemetry
            .removed_delegation_links
            .saturating_add(removed_delegation_links);
        // NOTIF-LIFETIME1, VM-REAP1: the revoke loop above emptied the space through the owners
        // that give references back; anything still in it goes back through the shared teardown.
        let (removed_cnode_space, removed_process_record) = self
            .with_capability_state_mut(|capability| {
                detach_process_cspace_locked(capability, pid, cnode)
            })
            .settle_broad(self);
        telemetry.removed_cnode_space = removed_cnode_space;
        telemetry.removed_process_record = removed_process_record;

        crate::yarm_log!(
            "YARM_PROC_CNODE_CLEANUP pid={} cnode={} slots={} revoked_caps={} removed_links={} removed_cspace={} removed_record={}",
            pid,
            cnode.0,
            cnode_slot_capacity,
            telemetry.revoked_caps,
            telemetry.removed_delegation_links,
            telemetry.removed_cnode_space as u8,
            telemetry.removed_process_record as u8
        );
    }

    pub(crate) fn maybe_cleanup_process_cnode_for_pid_noalloc_reap(&mut self, pid: u64) -> bool {
        let has_live_threads = self.with_tcbs(|tcbs| {
            tcbs.iter()
                .flatten()
                .any(|tcb| tcb.thread_group_id.0 == pid && tcb.status != TaskStatus::Dead)
        });
        if has_live_threads {
            return false;
        }

        let mut reclaimed_asids = [None; MAX_TASKS];
        let mut reclaimed_asid_len = 0usize;
        self.with_tcbs(|tcbs| {
            for tcb in tcbs.iter().flatten() {
                if tcb.thread_group_id.0 != pid {
                    continue;
                }
                let Some(asid) = tcb.asid else {
                    continue;
                };
                if reclaimed_asids
                    .iter()
                    .take(reclaimed_asid_len)
                    .flatten()
                    .any(|candidate| *candidate == asid)
                {
                    continue;
                }
                if reclaimed_asid_len < reclaimed_asids.len() {
                    reclaimed_asids[reclaimed_asid_len] = Some(asid);
                    reclaimed_asid_len += 1;
                }
            }
        });
        for asid in reclaimed_asids
            .into_iter()
            .take(reclaimed_asid_len)
            .flatten()
        {
            let _ = self.destroy_user_address_space_by_asid(asid);
        }

        self.purge_transfer_envelopes_for_pid(pid);
        for idx in 0..MAX_TRANSFER_ENVELOPES {
            let mapping = self.with_ipc_state(|ipc| ipc.active_transfer_mappings[idx]);
            let Some(mapping) = mapping else {
                continue;
            };
            let owner_pid = self
                .process_id(mapping.owner_tid.0)
                .unwrap_or(mapping.owner_tid.0);
            if owner_pid != pid && mapping.owner_tid.0 != pid {
                continue;
            }
            if let Some(asid) = self.task_asid(mapping.owner_tid.0) {
                self.unmap_range_two_phase(asid, mapping.base.0 as usize, mapping.len);
            }
            self.with_ipc_state_mut(|ipc| ipc.active_transfer_mappings[idx] = None);
            self.note_shared_mem_released(mapping.len);
            self.note_transfer_record_revoked();
        }
        let Some(cnode) = self.process_cnode_for_pid(pid) else {
            return true;
        };
        let cnode_slot_capacity = self.cnode_slot_capacity(cnode).unwrap_or(0);

        let mut removed_delegation_links = 0usize;
        for idx in 0..MAX_DELEGATED_CAPABILITY_LINKS {
            let maybe_record =
                self.with_capability_state(|capability| capability.delegated_capability_links[idx]);
            let Some(record) = maybe_record else {
                continue;
            };
            let source_pid = self
                .process_id(record.source_tid)
                .unwrap_or(record.source_tid);
            let dest_pid = self.process_id(record.dest_tid).unwrap_or(record.dest_tid);
            if source_pid == pid || dest_pid == pid {
                self.with_capability_state_mut(|capability| {
                    capability.delegated_capability_links[idx] = None;
                });
                removed_delegation_links = removed_delegation_links.saturating_add(1);
            }
        }

        let (removed_cnode_space, removed_process_record) = self
            .with_capability_state_mut(|capability| {
                detach_process_cspace_locked(capability, pid, cnode)
            })
            .settle_broad(self);

        crate::yarm_log!(
            "YARM_PROC_CNODE_CLEANUP_NOALLOC pid={} cnode={} slots={} removed_links={} removed_cspace={} removed_record={}",
            pid,
            cnode.0,
            cnode_slot_capacity,
            removed_delegation_links,
            removed_cnode_space as u8,
            removed_process_record as u8
        );
        true
    }

    pub(crate) fn purge_transfer_envelopes_for_pid(&mut self, pid: u64) {
        for idx in 0..MAX_TRANSFER_ENVELOPES {
            let envelope = self.with_ipc_state(|ipc| ipc.transfer_envelopes[idx]);
            let Some(envelope) = envelope else {
                continue;
            };
            let source_pid = self
                .process_id(envelope.source_tid.0)
                .unwrap_or(envelope.source_tid.0);
            let receiver_pid = envelope
                .receiver_tid
                .map(|tid| self.process_id(tid.0).unwrap_or(tid.0));
            let source_matches = source_pid == pid || envelope.source_tid.0 == pid;
            let receiver_matches =
                receiver_pid == Some(pid) || envelope.receiver_tid == Some(ThreadId(pid));
            if !source_matches && !receiver_matches {
                continue;
            }
            if envelope.shared_region.is_some() {
                self.adjust_memory_object_pin_refcount(envelope.source_object, -1);
            }
            self.with_ipc_state_mut(|ipc| ipc.transfer_envelopes[idx] = None);
            self.note_transfer_record_revoked();
        }
    }

    pub(crate) fn purge_active_transfer_mappings_for_pid(&mut self, pid: u64) {
        for idx in 0..MAX_TRANSFER_ENVELOPES {
            let mapping = self.with_ipc_state(|ipc| ipc.active_transfer_mappings[idx]);
            let Some(mapping) = mapping else {
                continue;
            };
            let owner_pid = self
                .process_id(mapping.owner_tid.0)
                .unwrap_or(mapping.owner_tid.0);
            if owner_pid != pid && mapping.owner_tid.0 != pid {
                continue;
            }
            // Stage 11: two-phase unmap — PTE removal + map_refcount decrement in
            // phase 1, then TLB shootdown + deferred frame reclaim in phase 2.
            // Absent pages are silently skipped (unmap_range_two_phase tolerates them).
            // Frame reclaim completes when revoke_capability_in_cnode (below) drops
            // cap_refcount to 0 and calls reclaim_memory_object_if_unreferenced.
            if let Some(asid) = self.task_asid(mapping.owner_tid.0) {
                self.unmap_range_two_phase(asid, mapping.base.0 as usize, mapping.len);
            }
            self.with_ipc_state_mut(|ipc| ipc.active_transfer_mappings[idx] = None);
            self.note_shared_mem_released(mapping.len);
            if let Some(cnode) = self.task_cnode(mapping.owner_tid.0) {
                let _ = self.revoke_capability_in_cnode(cnode, mapping.transfer_cap);
            }
            self.note_transfer_record_revoked();
        }
    }

    /// Return the number of active transfer mapping slots owned by `pid`.
    #[cfg(test)]
    pub(crate) fn active_transfer_count_for_pid(&self, pid: u64) -> usize {
        let mut count = 0;
        for idx in 0..MAX_TRANSFER_ENVELOPES {
            let mapping = self.with_ipc_state(|ipc| ipc.active_transfer_mappings[idx]);
            if let Some(mapping) = mapping {
                let owner_pid = self
                    .process_id(mapping.owner_tid.0)
                    .unwrap_or(mapping.owner_tid.0);
                if owner_pid == pid || mapping.owner_tid.0 == pid {
                    count += 1;
                }
            }
        }
        count
    }
}

/// U9-SPAWN-TXN §3 — THE process-id → CNode binding, under capability rank 4 and nothing else.
///
/// One of the two publication-phase owners the U9-SPAWN2 seven-phase table never listed. It reads
/// and writes only `process_cnodes`, so its rank-locality is readable from its signature.
///
/// Update-or-insert, exactly as before: an existing record for `pid` is retargeted, otherwise a
/// free slot takes a new one, and a full table refuses with `TaskTableFull` having written
/// nothing.
pub(crate) fn set_process_cnode_for_pid_locked(
    capability: &mut CapabilitySubsystem,
    pid: u64,
    cnode: CNodeId,
) -> Result<(), KernelError> {
    if let Some(record) = capability
        .process_cnodes
        .iter_mut()
        .flatten()
        .find(|record| record.pid == pid)
    {
        record.cnode = cnode;
        return Ok(());
    }
    if let Some(slot) = capability
        .process_cnodes
        .iter_mut()
        .find(|slot| slot.is_none())
    {
        *slot = Some(ProcessCNodeRecord { pid, cnode });
        return Ok(());
    }
    Err(KernelError::TaskTableFull)
}

/// U9-SPAWN-TXN3 §3 — THE reap's delegation-link predicate, stated once.
///
/// A link is the process's business if the process is on either end of it. Both the broad reap
/// and the split reap ask this, so the two cannot disagree about which links a dying process
/// takes with it.
pub(crate) fn link_names_process(source_pid: u64, dest_pid: u64, pid: u64) -> bool {
    source_pid == pid || dest_pid == pid
}

/// U9-SPAWN-TXN3 §3 — THE teardown's capability-domain removal: the cspace, then the process
/// record. Capability rank 4 and nothing else.
///
/// VM-REAP1 — the space is MOVED out of the registry, not dropped: its slot storage is the exact
/// list of the references its capabilities held, and [`DetachedCspace`] gives them back once
/// rank 4 is released. A capability is removed from the registry and becomes a debt in this one
/// acquisition, so no other path can remove it as well, and a second teardown finds nothing.
/// The hold is two table scans and one move of the space's header, whatever its capacity.
///
/// `pid` and `cnode` were paired in an earlier acquisition, so the pair is checked again here. If
/// the record is gone or names another space, nothing is removed and nothing is owed; a space
/// another process is also recorded on stays with that process.
pub(crate) fn detach_process_cspace_locked(
    capability: &mut CapabilitySubsystem,
    pid: u64,
    cnode: CNodeId,
) -> DetachedCspace {
    let record = ProcessCNodeRecord { pid, cnode };
    let Some(slot) = capability
        .process_cnodes
        .iter_mut()
        .find(|slot| **slot == Some(record))
    else {
        return DetachedCspace {
            space: None,
            removed_process_record: false,
        };
    };
    *slot = None;
    let shared = capability
        .process_cnodes
        .iter()
        .flatten()
        .any(|other| other.cnode == cnode);
    let space = if shared {
        None
    } else {
        capability
            .cnode_spaces
            .iter_mut()
            .find(|slot| slot.as_ref().is_some_and(|space| space.id == cnode))
            .and_then(Option::take)
    };
    DetachedCspace {
        space,
        removed_process_record: true,
    }
}

/// VM-REAP1 — a capability space that has left the registry, with the references its slots still
/// stand for. Only the settlement consumes it, and it consumes it whole.
#[must_use = "the references of the detached capabilities are still owed"]
pub(crate) struct DetachedCspace {
    space: Option<CNodeSpace>,
    removed_process_record: bool,
}

impl DetachedCspace {
    /// Give back every reference the space held, then free its storage. No domain lock is held on
    /// entry or between the steps.
    ///
    /// Notification references and IRQ lines go first, at rank 3 (NOTIF-LIFETIME1, IRQ-AUTH1), as
    /// they always did. Then the memory-object references, at rank 6, in batches of at most
    /// [`CspaceMemoryRefs::DISTINCT`] objects: a slot is cleared as it enters a batch and the
    /// batch is applied before the next one is read, so each occupied slot is debited exactly once
    /// and none is left. A batch bounds one rank-6 hold; the number of batches is bounded by the
    /// slots. Nothing here allocates, fails or returns early.
    ///
    /// Returns `(removed_cnode_space, removed_process_record)` for the cleanup markers.
    fn settle<O>(
        self,
        owner: &mut O,
        give_back_notifications: fn(&mut O, &super::notification_lifetime::CspaceNotificationRefs),
        give_back_memory: fn(&mut O, &CspaceMemoryRefs) -> ReapedRefs,
    ) -> (bool, bool) {
        let Some(mut space) = self.space else {
            return (false, self.removed_process_record);
        };
        let cspace = kernel_mut(&mut space.cspace);
        let mut notification_refs = super::notification_lifetime::CspaceNotificationRefs::new();
        for cap in cspace.live_cap_ids() {
            if let Some(held) = cspace.get(cap) {
                notification_refs.note(&held);
            }
        }
        give_back_notifications(owner, &notification_refs);
        #[cfg(test)]
        settle_hook::run();
        let mut total = ReapedRefs::default();
        let mut cursor = 0usize;
        loop {
            let mut batch = CspaceMemoryRefs::new();
            let done = cspace.drain_detached(&mut cursor, |held| batch.note(held.object));
            if !batch.is_empty() {
                total.add(give_back_memory(owner, &batch));
            }
            if done {
                break;
            }
        }
        total.log();
        (true, self.removed_process_record)
    }

    pub(crate) fn settle_broad(self, kernel: &mut KernelState) -> (bool, bool) {
        self.settle(
            kernel,
            |kernel, refs| kernel.release_notification_refs(refs),
            |kernel, batch| {
                kernel.with_memory_state_mut(|memory| release_reaped_refs_locked(memory, batch))
            },
        )
    }

    pub(crate) fn settle_split(self, mut shared: &crate::runtime::SharedKernel) -> (bool, bool) {
        #[cfg(all(feature = "vm-shared2-witness", not(feature = "hosted-dev")))]
        let trace = self.space.as_ref().and_then(|space| {
            crate::kernel::vm_shared2_witness::teardown_begins(
                shared,
                space.id.0,
                kernel_ref(&space.cspace),
            )
        });
        let removed = self.settle(
            &mut shared,
            |shared, refs| shared.release_notification_refs_split(refs),
            |shared, batch| {
                shared.with_memory_split_mut(|memory| release_reaped_refs_locked(memory, batch))
            },
        );
        #[cfg(all(feature = "vm-shared2-witness", not(feature = "hosted-dev")))]
        crate::kernel::vm_shared2_witness::teardown_ended(shared, trace);
        removed
    }
}

/// One batch of memory-object references taken out of a detached space: distinct objects, each
/// with the number of slots that named it.
pub(crate) struct CspaceMemoryRefs {
    refs: [(u64, u32); Self::DISTINCT],
    len: usize,
}

impl CspaceMemoryRefs {
    /// Objects one rank-6 hold settles. Not a limit on what a space may hold.
    pub(crate) const DISTINCT: usize = 32;

    const fn new() -> Self {
        Self {
            refs: [(0, 0); Self::DISTINCT],
            len: 0,
        }
    }

    /// Take the reference `object` stands for. `false`: it names one more object than the batch
    /// has room for, and nothing was taken. A `DmaRegion` is a window of its object and was
    /// charged to it like any other capability.
    fn note(&mut self, object: CapObject) -> bool {
        let (CapObject::MemoryObject { id } | CapObject::DmaRegion { id, .. }) = object else {
            return true;
        };
        if let Some(entry) = self.refs[..self.len].iter_mut().find(|(i, _)| *i == id) {
            entry.1 += 1;
            return true;
        }
        let Some(entry) = self.refs.get_mut(self.len) else {
            return false;
        };
        *entry = (id, 1);
        self.len += 1;
        true
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// What a teardown did with the memory-object references it owed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct ReapedRefs {
    released: u32,
    reclaimed: u32,
    /// References not given back because the object did not hold them.
    refused: u32,
    /// The first of those: `(object, owed, held)`; `held` is `None` if there is no such object.
    first_refusal: Option<(u64, u32, Option<u32>)>,
}

impl ReapedRefs {
    fn add(&mut self, batch: ReapedRefs) {
        self.released += batch.released;
        self.reclaimed += batch.reclaimed;
        self.refused += batch.refused;
        self.first_refusal = self.first_refusal.or(batch.first_refusal);
    }

    fn log(&self) {
        if self.released != 0 {
            crate::yarm_log!(
                "REAP_GRANT_REFS_RELEASED released={} reclaimed={}",
                self.released,
                self.reclaimed
            );
        }
        if let Some((id, owed, held)) = self.first_refusal {
            crate::yarm_log!(
                "REAP_GRANT_REFS_REFUSED refs={} first_object={} owed={} held={:?}",
                self.refused,
                id,
                owed,
                held
            );
        }
    }
}

/// VFS-LIFETIME1, STORAGE-TRANSPORT1, VM-REAP1 — rank 6: give back one batch of the capability
/// references a destroyed space held, and reclaim each object that nothing else references.
///
/// One registry lookup per distinct object. An object's frames are its own — the address-space
/// teardown never frees a frame an object describes (`frame_described_by_object_locked`) — so an
/// allocator-owned extent returns to the allocator exactly once, through the backing-aware
/// release, when the last of its capability, mapping and pin references goes; borrowed backing
/// never does. The callers drain the dead process's address spaces first, so its mapping
/// references are already gone. A reference held elsewhere (a delegated copy, another mapping, a
/// pending transfer, the hold of an invalidation nobody acknowledged) keeps the object.
///
/// The debit is checked before anything changes. Object ids are never reused and every capability
/// was charged, so an absent object or a count below what the slots stand for means the accounting
/// is already wrong: such an object is left exactly as it is and reported, because a debit that
/// is not covered could free memory another holder still uses.
fn release_reaped_refs_locked(
    memory: &mut super::MemorySubsystem,
    batch: &CspaceMemoryRefs,
) -> ReapedRefs {
    let mut done = ReapedRefs::default();
    for &(id, owed) in &batch.refs[..batch.len] {
        let slot = memory
            .memory_objects
            .iter()
            .position(|entry| entry.is_some_and(|object| object.id == id));
        let object = slot.and_then(|slot| memory.memory_objects[slot].as_mut());
        let held = object.as_ref().map(|object| object.cap_refcount);
        let (Some(slot), Some(object), Some(left)) =
            (slot, object, held.and_then(|held| held.checked_sub(owed)))
        else {
            done.refused += owed;
            done.first_refusal = done.first_refusal.or(Some((id, owed, held)));
            continue;
        };
        object.cap_refcount = left;
        done.released += owed;
        if left == 0 && object.map_refcount == 0 && object.pin_refcount == 0 {
            KernelState::release_memory_object_slot_locked(memory, slot);
            done.reclaimed += 1;
        }
    }
    done
}

/// Test only: run once between the detachment of a space and the return of its references.
#[cfg(test)]
pub(crate) mod settle_hook {
    extern crate std;
    use core::cell::RefCell;
    use std::boxed::Box;

    std::thread_local! {
        static HOOK: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    pub(crate) fn arm(hook: impl FnOnce() + 'static) {
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }

    pub(super) fn run() {
        if let Some(hook) = HOOK.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
    }
}
