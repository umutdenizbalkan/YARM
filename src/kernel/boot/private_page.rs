// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VM-COW-LIFETIME1 — the object and the capability of a private copy-on-write page.
//!
//! The page is copied into a frame that only the copying transaction knows. When its mapping
//! commits, the process gets what every anonymous page of its own has: one object and one
//! capability. Both are made here, in the hold of ranks 4, 5 and 6 that also installs the mapping, so
//! neither is ever visible for a page that is not installed.

use super::{CNodeId, CapabilitySubsystem, KernelError, KernelState, MemoryObjectKind};
use super::{MemorySubsystem, kernel_mut};
use crate::kernel::capabilities::{CapId, CapObject, Capability};
use crate::kernel::vm::{PAGE_SIZE, PhysAddr};

/// What [`publish_locked`] made, for [`withdraw_locked`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Published {
    cap: CapId,
    id: u64,
}

/// ranks 4 and 6 — describe `frame`, which the caller owns, as an anonymous object with one
/// capability in `cnode`. On failure nothing has changed and the caller still owns the frame.
pub(crate) fn publish_locked(
    capability: &mut CapabilitySubsystem,
    memory: &mut MemorySubsystem,
    cnode: CNodeId,
    frame: PhysAddr,
    max_objects: usize,
) -> Result<Published, KernelError> {
    let kind = MemoryObjectKind::Anonymous;
    let id =
        KernelState::create_memory_object_slot_locked(memory, frame, PAGE_SIZE, kind, max_objects)?;
    let object = CapObject::MemoryObject { id };
    let minted = capability
        .cnode_spaces
        .iter_mut()
        .flatten()
        .find(|space| space.id == cnode)
        .ok_or(KernelError::TaskMissing)
        .and_then(|space| {
            kernel_mut(&mut space.cspace)
                .mint(Capability::new(
                    object,
                    KernelState::memory_object_rights_for_kind(kind),
                ))
                .map_err(|_| KernelError::CapabilityFull)
        });
    match minted {
        Ok(cap) => {
            KernelState::adjust_memory_object_cap_refcount_locked(memory, object, 1);
            Ok(Published { cap, id })
        }
        Err(err) => {
            forget_locked(memory, id);
            Err(err)
        }
    }
}

/// The exact inverse, in the same hold. The frame stays the caller's.
pub(crate) fn withdraw_locked(
    capability: &mut CapabilitySubsystem,
    memory: &mut MemorySubsystem,
    cnode: CNodeId,
    published: Published,
) {
    if let Some(space) = capability
        .cnode_spaces
        .iter_mut()
        .flatten()
        .find(|space| space.id == cnode)
    {
        let _ = kernel_mut(&mut space.cspace).revoke(published.cap);
    }
    forget_locked(memory, published.id);
}

/// Remove a registry entry that nothing outside this hold has seen, without releasing its frame.
fn forget_locked(memory: &mut MemorySubsystem, id: u64) {
    if let Some(slot) = memory
        .memory_objects
        .iter_mut()
        .find(|slot| slot.is_some_and(|object| object.id == id))
    {
        *slot = None;
    }
}
