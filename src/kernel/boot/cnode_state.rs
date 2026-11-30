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
            if self.revoke_capability_in_cnode(cnode, cap).is_ok() {
                telemetry.revoked_caps = telemetry.revoked_caps.saturating_add(1);
            }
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
        // NOTIF-LIFETIME1: the revoke loop above emptied the space through the owners that give
        // references back; anything still in it when the space goes is recorded here, so
        // dropping the space cannot leak a Notification reference either.
        let mut notification_refs = super::notification_lifetime::CspaceNotificationRefs::new();
        self.with_capability_state_mut(|capability| {
            if let Some(slot) = capability
                .cnode_spaces
                .iter_mut()
                .find(|slot| slot.as_ref().is_some_and(|space| space.id == cnode))
            {
                if let Some(space) = slot.as_ref() {
                    let cspace = kernel_ref(&space.cspace);
                    for cap in cspace.live_cap_ids() {
                        if let Some(held) = cspace.get(cap) {
                            notification_refs.note(&held);
                        }
                    }
                }
                *slot = None;
                telemetry.removed_cnode_space = true;
            }

            if let Some(slot) = capability
                .process_cnodes
                .iter_mut()
                .find(|slot| slot.is_some_and(|record| record.pid == pid))
            {
                *slot = None;
                telemetry.removed_process_record = true;
            }
        });
        self.release_notification_refs(&notification_refs);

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

        let mut notification_refs = super::notification_lifetime::CspaceNotificationRefs::new();
        let mut memory_refs = CspaceMemoryRefs::new();
        let (removed_cnode_space, removed_process_record) =
            self.with_capability_state_mut(|capability| {
                reap_process_cspace_locked(
                    capability,
                    pid,
                    cnode,
                    &mut notification_refs,
                    &mut memory_refs,
                )
            });
        self.release_notification_refs(&notification_refs);
        self.with_memory_state_mut(|memory| release_reaped_grant_refs_locked(memory, &memory_refs));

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

/// U9-SPAWN-TXN3 §3 — THE reap's capability-domain removal: the cspace, then the process record.
///
/// Capability rank 4 and nothing else. Returns `(removed_cnode_space, removed_process_record)`
/// so the caller can log exactly what went, which is what the `YARM_PROC_CNODE_CLEANUP_NOALLOC`
/// marker reports.
///
/// NOTIF-LIFETIME1: dropping the space drops every capability still in it, so each Notification
/// capability it held is recorded in `notification_refs` for the caller to give back at rank 3.
/// The walk covers this one space's slots and nothing else.
///
/// VFS-LIFETIME1: likewise every MemoryObject capability it held is recorded in `memory_refs`, so
/// the caller can give the references back at rank 6 ([`release_reaped_grant_refs_locked`]). A
/// grant held by a process that died holding it is released by this teardown — before, the
/// space went and its object stayed registered with a reference nothing named.
pub(crate) fn reap_process_cspace_locked(
    capability: &mut CapabilitySubsystem,
    pid: u64,
    cnode: CNodeId,
    notification_refs: &mut super::notification_lifetime::CspaceNotificationRefs,
    memory_refs: &mut CspaceMemoryRefs,
) -> (bool, bool) {
    let mut removed_cnode_space = false;
    let mut removed_process_record = false;
    if let Some(slot) = capability
        .cnode_spaces
        .iter_mut()
        .find(|slot| slot.as_ref().is_some_and(|space| space.id == cnode))
    {
        if let Some(space) = slot.as_ref() {
            let cspace = kernel_ref(&space.cspace);
            for cap in cspace.live_cap_ids() {
                if let Some(held) = cspace.get(cap) {
                    notification_refs.note(&held);
                    memory_refs.note(held.object);
                }
            }
        }
        *slot = None;
        removed_cnode_space = true;
    }
    if let Some(slot) = capability
        .process_cnodes
        .iter_mut()
        .find(|slot| slot.is_some_and(|record| record.pid == pid))
    {
        *slot = None;
        removed_process_record = true;
    }
    (removed_cnode_space, removed_process_record)
}

/// VFS-LIFETIME1 — the MemoryObject references a reaped CNode held, by object, for release at
/// rank 6 after the rank-4 removal. Bounded: an object past the table is counted in `overflow`
/// and keeps its reference (the pre-repair behaviour), never released by guess.
#[derive(Debug, Clone)]
pub(crate) struct CspaceMemoryRefs {
    refs: [(u64, u32); 32],
    len: usize,
    pub(crate) overflow: usize,
}

impl CspaceMemoryRefs {
    pub(crate) const fn new() -> Self {
        Self {
            refs: [(0, 0); 32],
            len: 0,
            overflow: 0,
        }
    }

    pub(crate) fn note(&mut self, object: CapObject) {
        let CapObject::MemoryObject { id } = object else {
            return;
        };
        if let Some(entry) = self.refs[..self.len].iter_mut().find(|(i, _)| *i == id) {
            entry.1 = entry.1.saturating_add(1);
        } else if self.len < self.refs.len() {
            self.refs[self.len] = (id, 1);
            self.len += 1;
        } else {
            self.overflow += 1;
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (u64, u32)> + '_ {
        self.refs[..self.len].iter().copied()
    }
}

impl Default for CspaceMemoryRefs {
    fn default() -> Self {
        Self::new()
    }
}

/// VFS-LIFETIME1, STORAGE-TRANSPORT1 — rank 6: give back the capability references a reaped
/// CNode's MemoryObjects held, and reclaim each that nothing else references.
///
/// VFS-LIFETIME1 released only BORROWED-backing objects (initramfs file slices). STORAGE-
/// TRANSPORT1 releases ALLOCATOR-OWNED ones too (NR 13's anonymous objects, the registered-buffer
/// objects among them), which is sound for the same reason: an object's frames are its own — the
/// address-space teardown never frees a frame an object describes (`frame_described_by_object_
/// locked`) — so the extent returns to the allocator exactly once, through the backing-aware
/// release, when the last of its capability, mapping and pin references goes. The callers drain
/// the dead process's address spaces before this, so its mapping references are already gone;
/// a reference held elsewhere (a delegated copy, another mapping) keeps the object alive.
/// Returns `(references released, objects reclaimed)`.
pub(crate) fn release_reaped_grant_refs_locked(
    memory: &mut super::MemorySubsystem,
    refs: &CspaceMemoryRefs,
) -> (u32, u32) {
    let mut released = 0u32;
    let mut reclaimed = 0u32;
    for (id, count) in refs.iter() {
        if !memory.memory_objects.iter().flatten().any(|o| o.id == id) {
            continue;
        }
        let object = CapObject::MemoryObject { id };
        for _ in 0..count {
            KernelState::adjust_memory_object_cap_refcount_locked(memory, object, -1);
        }
        released = released.saturating_add(count);
        KernelState::reclaim_memory_object_if_unreferenced_locked(memory, object);
        if !memory.memory_objects.iter().flatten().any(|o| o.id == id) {
            reclaimed += 1;
        }
    }
    released_log(released, reclaimed);
    (released, reclaimed)
}

fn released_log(released: u32, reclaimed: u32) {
    if released != 0 {
        crate::yarm_log!(
            "REAP_GRANT_REFS_RELEASED released={} reclaimed={}",
            released,
            reclaimed
        );
    }
}
