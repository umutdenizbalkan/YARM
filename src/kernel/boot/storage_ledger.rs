// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! STORAGE-TRANSPORT1 — the storage ledger: what registered-buffer transport currently holds,
//! counted from the kernel's own tables.
//!
//! * `objects` / `pages` / `cap_refs` / `map_refs` — the NR 13 object-mode MemoryObjects still in
//!   the registry (every one the witness build has created; see [`note_object_mode_created`]),
//!   their pages and their capability / mapping references;
//! * `transfer_mappings` — live entries of the active-transfer registry (one per received region
//!   still mapped);
//! * `free_frames` — the frame allocator's free count;
//! * per process CNode: its occupied slots.
//!
//! The counting is unconditional and hosted-tested; recording object-mode ids and printing are the
//! default-off `storage-transport-witness` feature, printed at every NR 22 (init's refused
//! `CapRelinquish(0)` is the checkpoint probe). The reads are taken one after the other (rank 6,
//! then the IPC state, then rank 4), never nested: a checkpoint, taken where the transport is
//! quiescent.

use super::*;

pub(crate) const ST_LEDGER_MAX_IDS: usize = 64;
pub(crate) const ST_LEDGER_MAX_CNODES: usize = 32;

/// Object-mode ids the witness build has created (0 = empty). Ids are never reused, so a stale
/// entry simply no longer matches a live object.
#[cfg(feature = "storage-transport-witness")]
static OBJECT_MODE_IDS: [core::sync::atomic::AtomicU64; ST_LEDGER_MAX_IDS] =
    [const { core::sync::atomic::AtomicU64::new(0) }; ST_LEDGER_MAX_IDS];
#[cfg(feature = "storage-transport-witness")]
static OBJECT_MODE_NEXT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Record a newly created object-mode object (witness builds; a no-op otherwise). The table is
/// a ring: the witness creates fewer live objects than it holds.
pub(crate) fn note_object_mode_created(_id: u64) {
    #[cfg(feature = "storage-transport-witness")]
    {
        use core::sync::atomic::Ordering::Relaxed;
        let slot = OBJECT_MODE_NEXT.fetch_add(1, Relaxed) % ST_LEDGER_MAX_IDS;
        OBJECT_MODE_IDS[slot].store(_id, Relaxed);
    }
}

#[cfg_attr(not(feature = "storage-transport-witness"), allow(dead_code))]
fn recorded_ids() -> [u64; ST_LEDGER_MAX_IDS] {
    #[allow(unused_mut)]
    let mut ids = [0u64; ST_LEDGER_MAX_IDS];
    #[cfg(feature = "storage-transport-witness")]
    for (i, slot) in OBJECT_MODE_IDS.iter().enumerate() {
        ids[i] = slot.load(core::sync::atomic::Ordering::Relaxed);
    }
    ids
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct StCnode {
    pub(crate) pid: u64,
    pub(crate) occupied: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StorageLedger {
    pub(crate) objects: usize,
    pub(crate) pages: usize,
    pub(crate) cap_refs: u64,
    pub(crate) map_refs: u64,
    pub(crate) transfer_mappings: usize,
    pub(crate) free_frames: usize,
    pub(crate) cnodes: [StCnode; ST_LEDGER_MAX_CNODES],
    pub(crate) cnode_count: usize,
    pub(crate) truncated: bool,
}

/// Rank 6: the live objects among `ids`, their pages and references, and the free frames.
pub(crate) fn objects_locked(
    memory: &MemorySubsystem,
    ids: &[u64],
) -> (usize, usize, u64, u64, usize) {
    let (mut objects, mut pages, mut caps, mut maps) = (0usize, 0usize, 0u64, 0u64);
    for object in memory.memory_objects.iter().flatten() {
        if object.id != 0 && ids.contains(&object.id) {
            objects += 1;
            pages += object.len.div_ceil(crate::kernel::vm::PAGE_SIZE);
            caps += u64::from(object.cap_refcount);
            maps += u64::from(object.map_refcount);
        }
    }
    (
        objects,
        pages,
        caps,
        maps,
        memory.frame_allocator.free_frames(),
    )
}

/// The IPC state: live active-transfer mappings.
pub(crate) fn transfer_mappings_locked(ipc: &IpcSubsystem) -> usize {
    ipc.active_transfer_mappings.iter().flatten().count()
}

/// Rank 4: every process CNode's occupancy.
pub(crate) fn ledger_from_capability_locked(
    capability: &CapabilitySubsystem,
    objects: (usize, usize, u64, u64, usize),
    transfer_mappings: usize,
) -> StorageLedger {
    let (objects, pages, cap_refs, map_refs, free_frames) = objects;
    let mut ledger = StorageLedger {
        objects,
        pages,
        cap_refs,
        map_refs,
        transfer_mappings,
        free_frames,
        cnodes: [StCnode::default(); ST_LEDGER_MAX_CNODES],
        cnode_count: 0,
        truncated: false,
    };
    for record in capability.process_cnodes.iter().flatten() {
        let Some(space) = capability
            .cnode_spaces
            .iter()
            .flatten()
            .find(|space| space.id == record.cnode)
        else {
            continue;
        };
        if ledger.cnode_count < ST_LEDGER_MAX_CNODES {
            ledger.cnodes[ledger.cnode_count] = StCnode {
                pid: record.pid,
                occupied: kernel_ref(&space.cspace).occupied_slots(),
            };
            ledger.cnode_count += 1;
        } else {
            ledger.truncated = true;
        }
    }
    ledger
}

/// The ledger through the split accessors.
#[cfg_attr(
    not(all(feature = "storage-transport-witness", not(feature = "hosted-dev"))),
    allow(dead_code)
)]
pub(crate) fn ledger_split(shared: &crate::runtime::SharedKernel) -> StorageLedger {
    let ids = recorded_ids();
    let objects = shared.with_memory_split_mut(|memory| objects_locked(memory, &ids));
    let mappings = shared.with_ipc_split_mut(|ipc| transfer_mappings_locked(ipc));
    shared.with_capability_state_split_mut(|capability| {
        ledger_from_capability_locked(capability, objects, mappings)
    })
}

#[cfg_attr(
    not(all(feature = "storage-transport-witness", not(feature = "hosted-dev"))),
    allow(dead_code)
)]
pub(crate) fn print_ledger(ledger: &StorageLedger, event: &str, tid: u64) {
    crate::yarm_log!(
        "ST1_LEDGER event={} tid={} objects={} pages={} cap_refs={} map_refs={} transfer_mappings={} free_frames={} cnodes={} truncated={}",
        event,
        tid,
        ledger.objects,
        ledger.pages,
        ledger.cap_refs,
        ledger.map_refs,
        ledger.transfer_mappings,
        ledger.free_frames,
        ledger.cnode_count,
        u8::from(ledger.truncated)
    );
    for c in &ledger.cnodes[..ledger.cnode_count] {
        crate::yarm_log!(
            "ST1_LEDGER_CNODE event={} pid={} occupied={}",
            event,
            c.pid,
            c.occupied
        );
    }
}

/// VFS-SESSION1 (`vfs-perf-witness`, default off): every process CNode's occupied slots and the
/// kernel's count of freed dead reply slots, at init's NR 22 checkpoint probe. The lines bypass the
/// quiet console (they are the F16 measurement, taken outside every timed phase).
#[cfg(all(feature = "vfs-perf-witness", not(feature = "hosted-dev")))]
pub(crate) fn print_vs1_cnodes_split(shared: &crate::runtime::SharedKernel, tid: u64) {
    let ledger = ledger_split(shared);
    crate::yarm_log_always!(
        "VS1_LEDGER tid={} dead_reply_slots_reclaimed={} cnodes={} truncated={}",
        tid,
        super::DEAD_REPLY_SLOTS_RECLAIMED.load(core::sync::atomic::Ordering::Relaxed),
        ledger.cnode_count,
        u8::from(ledger.truncated)
    );
    for c in &ledger.cnodes[..ledger.cnode_count] {
        crate::yarm_log_always!("VS1_LEDGER_CNODE pid={} occupied={}", c.pid, c.occupied);
    }
}

/// `storage-transport-witness`: print the ledger after `event` by `tid`.
#[cfg(all(feature = "storage-transport-witness", not(feature = "hosted-dev")))]
pub(crate) fn print_ledger_split(shared: &crate::runtime::SharedKernel, event: &str, tid: u64) {
    let ledger = ledger_split(shared);
    print_ledger(&ledger, event, tid);
}
