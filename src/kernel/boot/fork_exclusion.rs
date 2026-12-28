// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VM-SHARED2 — the two questions NR 12 asks about memory excluded from fork.
//!
//! * [`classify_parent_runs_locked`] — before anything is written: which of the parent's runs the
//!   child must not see, and does the page table agree with the MemoryObjects about it.
//! * [`pending_excluded_transfer_locked`] — at the instant the child is published: is there a
//!   transfer already published that the child could receive and that would hand it such memory.
//!
//! # The ordering point between a fork and a transfer
//!
//! It is the child's publication, inside ONE critical section that holds the task lock (rank 2),
//! the IPC lock (rank 3) and the memory lock (rank 6). A transfer is published by writing its
//! envelope into the table, under rank 3 — there are exactly two such writers
//! (`stash_transfer_envelope` and `stash_transfer_envelope_split`) and every cap-carrying send,
//! call and reply goes through one of them before its message can be queued, delivered or parked.
//! So for every transfer exactly one of these holds:
//!
//! * its envelope was written before that section: it is pending, the section sees it, and if the
//!   child could take it the fork is refused with nothing published and the envelope untouched;
//! * it is written after: it is a new grant, made on an endpoint that by then has the child among
//!   its receivers.
//!
//! There is no instant between the check and the publication, because they are the same section. A
//! sender that entered the kernel earlier but has not written its envelope yet is in the second
//! case. That is deliberate and it is a limit, not an endorsement: such a sender did not choose
//! the child. A process that shares a receive endpoint with a child, and receives excluded memory
//! through it, must stop doing one of the two.
//!
//! # Which transfers the child could take
//!
//! The child starts with no thread waiting and no mapping of its own, so the only way in is a
//! receive on an endpoint whose RECEIVE right it inherits. The scan asks exactly what the most
//! permissive consumer (`take_transfer_envelope_facts_split`) asks: the endpoint INDEX, and that
//! the envelope is unbound or bound to the child. A send that found a receiver waiting and a reply
//! are bound to that thread, so no child can take them. Generations are not compared, because that
//! consumer does not compare them; the check may therefore refuse for an envelope addressed to an
//! earlier endpoint in the same slot, and never the reverse.
//!
//! An envelope can itself carry an endpoint's RECEIVE right. Whoever takes it can go on to receive
//! there, so the scan follows such envelopes to a fixed point.

use super::defs::{IpcSubsystem, MemorySubsystem};
use super::{KernelState, MAX_ENDPOINTS};
use crate::kernel::capabilities::CapObject;
use crate::kernel::vm::{AddressSpace, ForkPolicy, Mapping, PAGE_SIZE, VirtAddr};

const WORDS: usize = MAX_ENDPOINTS.div_ceil(64);

/// A set of endpoint slots, by index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct EndpointSet([u64; WORDS]);

impl EndpointSet {
    /// Add `index`; `true` if it was not in the set. An index no endpoint can have is ignored.
    pub(crate) fn insert(&mut self, index: usize) -> bool {
        let Some(word) = self.0.get_mut(index / 64) else {
            return false;
        };
        let bit = 1u64 << (index % 64);
        let added = *word & bit == 0;
        *word |= bit;
        added
    }

    pub(crate) fn contains(&self, index: usize) -> bool {
        self.0
            .get(index / 64)
            .is_some_and(|word| word & (1u64 << (index % 64)) != 0)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.iter().all(|word| *word == 0)
    }
}

/// The transfer that stopped a fork.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PendingExcludedTransfer {
    pub(crate) envelope: usize,
    pub(crate) generation: u64,
    pub(crate) endpoint: usize,
    pub(crate) object_id: u64,
}

/// ranks 3 and 6 held (with rank 2 above them, by the publication): the first pending transfer
/// that would give the child excluded memory, if there is one. See the module documentation.
///
/// Bounded: each pass over the envelope table either adds an endpoint an envelope carries or is
/// the last, so there are at most `MAX_TRANSFER_ENVELOPES + 1` passes — two in the ordinary case
/// where no envelope carries a RECEIVE right. While no excluded object exists it does not look at
/// the table at all.
pub(crate) fn pending_excluded_transfer_locked(
    ipc: &IpcSubsystem,
    memory: &MemorySubsystem,
    child_tid: u64,
    receivable: &EndpointSet,
) -> Option<PendingExcludedTransfer> {
    #[cfg(test)]
    section_hook::run();
    if memory.excluded_objects == 0 || receivable.is_empty() {
        return None;
    }
    let mut reachable = *receivable;
    let endpoint_the_child_can_take_from =
        |envelope: &super::defs::TransferEnvelope, reachable: &EndpointSet| match envelope.endpoint
        {
            CapObject::Endpoint { index, .. }
                if reachable.contains(index)
                    && envelope
                        .receiver_tid
                        .is_none_or(|bound| bound.0 == child_tid) =>
            {
                Some(index)
            }
            _ => None,
        };
    loop {
        let mut grew = false;
        for envelope in ipc.transfer_envelopes.iter().flatten() {
            if envelope.conveys_receive
                && endpoint_the_child_can_take_from(envelope, &reachable).is_some()
                && let CapObject::Endpoint { index, .. } = envelope.source_object
            {
                grew |= reachable.insert(index);
            }
        }
        if !grew {
            break;
        }
    }
    ipc.transfer_envelopes
        .iter()
        .enumerate()
        .find_map(|(slot, envelope)| {
            let envelope = envelope.as_ref()?;
            let endpoint = endpoint_the_child_can_take_from(envelope, &reachable)?;
            let object = envelope.source_object;
            if !KernelState::capability_names_excluded_memory_locked(memory, object) {
                return None;
            }
            let (CapObject::MemoryObject { id } | CapObject::DmaRegion { id, .. }) = object else {
                return None;
            };
            Some(PendingExcludedTransfer {
                envelope: slot,
                generation: envelope.generation,
                endpoint,
                object_id: id,
            })
        })
}

/// One run of the parent, as the clone will treat it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ParentRun {
    pub(crate) virt: VirtAddr,
    pub(crate) mapping: Mapping,
    pub(crate) pages: usize,
}

/// The parent's runs a fork copies, and what it leaves alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParentRuns {
    pub(crate) ordinary: alloc::vec::Vec<ParentRun>,
    pub(crate) excluded_runs: usize,
    pub(crate) excluded_pages: usize,
}

/// ranks 5 and 6 held, nothing written yet: split the parent's runs into those a fork shares with
/// the child and those it must not touch.
///
/// The object is the authority and the run's policy is its cached copy, so the two are compared
/// for every page before anything depends on either. Most memory has no excluded owner and is
/// legitimately ordinary: pages of ordinary objects, borrowed initramfs slices (which may overlap
/// one another), and frames no object describes (images, stacks, boot mappings). What is refused,
/// with the address that shows it:
///
/// * a page of an excluded object mapped as ordinary — sharing it copy-on-write is the very thing
///   its owner ruled out;
/// * a page mapped as excluded that no excluded object owns — the child would silently lose memory
///   it is owed;
/// * an excluded object whose extent overlaps any other live object — its frames would have two
///   owners with two answers;
/// * a page of an excluded object marked copy-on-write — a later write would move the parent off
///   the frame its partners see;
/// * a count of excluded objects that does not match the table.
pub(crate) fn classify_parent_runs_locked(
    aspace: &AddressSpace,
    memory: &MemorySubsystem,
    asid: crate::kernel::vm::Asid,
) -> Result<ParentRuns, VirtAddr> {
    let mut extents: alloc::vec::Vec<(u64, u64)> = alloc::vec::Vec::new();
    for object in memory.memory_objects.iter().flatten() {
        if object.fork_policy == ForkPolicy::Excluded {
            let start = object.phys.0;
            extents.push((start, start.saturating_add(object.len as u64)));
        }
    }
    let first = aspace.run_at(0).map_or(VirtAddr(0), |(virt, _, _)| virt);
    if extents.len() != memory.excluded_objects as usize {
        return Err(first);
    }
    // An excluded extent meets exactly one live object's extent: its own.
    for &(start, end) in &extents {
        let owners = memory
            .memory_objects
            .iter()
            .flatten()
            .filter(|object| {
                object.phys.0 < end && start < object.phys.0.saturating_add(object.len as u64)
            })
            .count();
        if owners != 1 {
            return Err(first);
        }
    }

    let mut runs = ParentRuns {
        ordinary: alloc::vec::Vec::new(),
        excluded_runs: 0,
        excluded_pages: 0,
    };
    let page = PAGE_SIZE as u64;
    let mut index = 0usize;
    while let Some((virt, mapping, pages)) = aspace.run_at(index) {
        let policy = aspace.run_policy_at(index).unwrap_or_default();
        let start = mapping.phys.0;
        let end = start.saturating_add((pages as u64).saturating_mul(page));
        match policy {
            ForkPolicy::Ordinary => {
                if let Some(&(owned, _)) = extents.iter().find(|&&(s, e)| s < end && start < e) {
                    let offset = owned.saturating_sub(start);
                    return Err(VirtAddr(virt.0.saturating_add(offset)));
                }
                runs.ordinary.push(ParentRun {
                    virt,
                    mapping,
                    pages,
                });
            }
            ForkPolicy::Excluded => {
                for p in 0..pages as u64 {
                    let va = VirtAddr(virt.0 + p * page);
                    let pa = start + p * page;
                    let owned = extents.iter().any(|&(s, e)| s <= pa && pa < e);
                    if !owned || super::cow_clone::is_cow_page_locked(memory, asid, va) {
                        return Err(va);
                    }
                }
                runs.excluded_runs += 1;
                runs.excluded_pages += pages;
            }
        }
        index += 1;
    }
    Ok(runs)
}

/// Tests only: run a closure INSIDE the publication's critical section, once, and another the first
/// time a task -> IPC -> memory section is left after that — where a gap between the check and the
/// publication would be.
#[cfg(test)]
pub(crate) mod section_hook {
    extern crate std;
    type Hook = alloc::boxed::Box<dyn FnOnce()>;
    std::thread_local! {
        static INSIDE: core::cell::RefCell<Option<Hook>> = const { core::cell::RefCell::new(None) };
        static LEFT: core::cell::RefCell<Option<Hook>> = const { core::cell::RefCell::new(None) };
    }
    pub(crate) fn arm(hook: Hook) {
        INSIDE.with(|h| *h.borrow_mut() = Some(hook));
    }
    pub(crate) fn arm_left(hook: Hook) {
        LEFT.with(|h| *h.borrow_mut() = Some(hook));
    }
    pub(crate) fn run() {
        if let Some(hook) = INSIDE.with(|h| h.borrow_mut().take()) {
            hook();
        }
    }
    pub(crate) fn left() {
        if let Some(hook) = LEFT.with(|h| h.borrow_mut().take()) {
            hook();
        }
    }
}
