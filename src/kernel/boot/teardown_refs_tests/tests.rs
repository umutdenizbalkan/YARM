// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VM-REAP1 — a destroyed capability space gives back every memory-object reference it held.
//!
//! What is owed is read from the SLOTS of the dying space before the teardown, and what is held
//! from the object table after it, so neither side trusts the kernel's own release count.

use super::defs::MemoryObjectKind;
use super::{Bootstrap, KernelState, MAX_MEMORY_OBJECTS, kernel_mut, kernel_ref};
use crate::kernel::capabilities::{CNodeId, CapId, CapObject, CapRights, Capability};
use crate::kernel::scheduler::CpuId;
use crate::kernel::syscall::reap_txn::{BroadReapOwners, SharedReapOwners, run_reap_transaction};
use crate::kernel::task::{TaskClass, TaskStatus};
use crate::kernel::vm::{ForkPolicy, Mapping, PAGE_SIZE, PageFlags, PhysAddr, VirtAddr};
use crate::runtime::SharedKernel;
extern crate std;
use std::collections::BTreeMap;
use std::vec::Vec;

const PG: usize = PAGE_SIZE;
const CPU0: CpuId = CpuId(0);
/// The process that dies, and one that does not.
const DYING: u64 = 7001;
const SURVIVOR: u64 = 7002;
const RIGHTS: CapRights = CapRights::READ.union(CapRights::MAP);

fn big_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(f)
        .expect("spawn")
        .join()
        .expect("join");
}

fn boot() -> SharedKernel {
    let mut state = Bootstrap::init().expect("init");
    for tid in [DYING, SURVIVOR] {
        state
            .register_task_with_class(tid, TaskClass::SystemServer)
            .expect("process");
    }
    SharedKernel::new(state)
}

/// Every way a process capability space is taken down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    /// NR 31 as production runs it: the reap transaction over the domain locks.
    ReapSplit,
    /// The same transaction under the broad lock.
    ReapBroad,
    /// The spawn and fork rollback's owner as production runs it.
    RollbackSplit,
    /// The same owner under the broad lock.
    RollbackBroad,
    /// `mark_task_dead`: revokes each capability, then removes the space.
    MarkDead,
}

const ROUTES: [Route; 5] = [
    Route::ReapSplit,
    Route::ReapBroad,
    Route::RollbackSplit,
    Route::RollbackBroad,
    Route::MarkDead,
];

/// Take thread `tid` down by `route`; `pid` is its process.
fn teardown(k: &SharedKernel, route: Route, tid: u64, pid: u64) {
    match route {
        Route::ReapSplit => {
            k.with(|s| s.exit_task(tid, 0)).expect("exit");
            run_reap_transaction(
                &mut SharedReapOwners {
                    shared: k,
                    cpu: CPU0,
                },
                tid,
            )
            .expect("reaped");
        }
        Route::ReapBroad => k.with(|s| {
            s.exit_task(tid, 0).expect("exit");
            run_reap_transaction(&mut BroadReapOwners { kernel: s }, tid).expect("reaped");
        }),
        Route::RollbackSplit | Route::RollbackBroad => {
            // The rollback clears the reserved TCB first, so nothing of the process is left.
            k.with(|s| {
                s.with_tcbs_mut(|tcbs| {
                    for slot in tcbs.iter_mut() {
                        if slot.as_ref().is_some_and(|tcb| tcb.tid.0 == tid) {
                            *slot = None;
                        }
                    }
                })
            });
            if route == Route::RollbackSplit {
                k.reap_process_cnode_split(pid);
            } else {
                k.with(|s| s.maybe_cleanup_process_cnode_for_pid_noalloc_reap(pid));
            }
        }
        Route::MarkDead => k.with(|s| {
            s.exit_task(tid, 0).expect("exit");
            s.mark_task_dead(tid).expect("dead");
        }),
    }
}

/// An object of `pages` pages that nobody names yet.
fn object(k: &SharedKernel, pages: usize, policy: ForkPolicy) -> u64 {
    k.with(|s| {
        s.with_memory_state_mut(|m| {
            let phys = kernel_mut(&mut m.frame_allocator)
                .alloc_contiguous(pages)
                .expect("frames");
            KernelState::create_memory_object_slot_with_policy_locked(
                m,
                PhysAddr(phys),
                pages * PG,
                MemoryObjectKind::Anonymous,
                MAX_MEMORY_OBJECTS,
                policy,
            )
            .expect("object")
        })
    })
}

/// A file slice of the boot initrd: backing the allocator does not own.
fn borrowed(k: &SharedKernel, phys: u64, pages: usize) -> u64 {
    k.with(|s| {
        s.with_memory_state_mut(|m| {
            KernelState::create_memory_object_slot_locked(
                m,
                PhysAddr(phys),
                pages * PG,
                MemoryObjectKind::InitramfsFileSlice {
                    initrd_offset: 0,
                    file_len: (pages * PG) as u64,
                },
                MAX_MEMORY_OBJECTS,
            )
            .expect("slice")
        })
    })
}

/// One charged capability to `object` in the space of `pid`, by the production mint.
fn name(k: &SharedKernel, pid: u64, object: CapObject) -> CapId {
    k.with(|s| {
        let cnode = s.process_cnode_for_pid(pid).expect("space");
        s.mint_capability_in_cnode(cnode, Capability::new(object, RIGHTS))
            .expect("mint")
    })
}

fn mem(id: u64) -> CapObject {
    CapObject::MemoryObject { id }
}

fn window(id: u64) -> CapObject {
    CapObject::DmaRegion {
        id,
        offset: 0,
        len: PG as u64,
    }
}

/// The memory-object references the slots of `cnode` stand for, by object.
fn slots_of(k: &SharedKernel, cnode: CNodeId) -> BTreeMap<u64, u32> {
    k.with(|s| {
        s.with_capability_state(|c| {
            let mut owed = BTreeMap::new();
            for space in c.cnode_spaces.iter().flatten().filter(|sp| sp.id == cnode) {
                let cspace = kernel_ref(&space.cspace);
                for cap in cspace.live_cap_ids() {
                    if let CapObject::MemoryObject { id } | CapObject::DmaRegion { id, .. } =
                        cspace.get(cap).expect("live").object
                    {
                        *owed.entry(id).or_insert(0) += 1;
                    }
                }
            }
            owed
        })
    })
}

fn owed(k: &SharedKernel, pid: u64) -> BTreeMap<u64, u32> {
    k.with(|s| s.process_cnode_for_pid(pid))
        .map_or_else(BTreeMap::new, |cnode| slots_of(k, cnode))
}

/// `(cap, map, pin)` references of `id`, or `None` once it is gone.
fn refs(k: &SharedKernel, id: u64) -> Option<(u32, u32, u32)> {
    k.with(|s| s.memory_object_refcounts_by_id(id))
}

/// Every live object with the capability references the kernel counts and the slots, over all
/// spaces, that name it. At a quiet point the two must be equal for every object.
fn audit(k: &SharedKernel) -> Vec<(u64, u32, u32)> {
    let cnodes: Vec<CNodeId> = k.with(|s| {
        s.with_capability_state(|c| c.cnode_spaces.iter().flatten().map(|sp| sp.id).collect())
    });
    let mut slots: BTreeMap<u64, u32> = BTreeMap::new();
    for cnode in cnodes {
        for (id, n) in slots_of(k, cnode) {
            *slots.entry(id).or_insert(0) += n;
        }
    }
    k.with(|s| {
        s.with_memory_state(|m| {
            m.memory_objects
                .iter()
                .flatten()
                .map(|o| (o.id, o.cap_refcount, slots.get(&o.id).copied().unwrap_or(0)))
                .collect()
        })
    })
}

#[track_caller]
fn exact(k: &SharedKernel) {
    for (id, counted, slots) in audit(k) {
        assert_eq!(
            counted, slots,
            "object {id}: references counted = slots that name it"
        );
    }
}

fn free_frames(k: &SharedKernel) -> usize {
    k.with(|s| s.with_memory_state(|m| m.frame_allocator.free_frames()))
}

fn excluded_count(k: &SharedKernel) -> u32 {
    k.with(|s| s.with_memory_state(|m| m.excluded_objects))
}

fn live_objects(k: &SharedKernel) -> usize {
    k.with(|s| s.with_memory_state(|m| m.memory_objects.iter().flatten().count()))
}

fn frame_refs(k: &SharedKernel, phys: u64) -> u16 {
    k.with(|s| s.with_memory_state(|m| m.frame_allocator.frame_refcount(phys)))
        .unwrap_or(0)
}

fn phys_of(k: &SharedKernel, id: u64) -> u64 {
    k.with(|s| {
        s.with_memory_state(|m| {
            m.memory_objects
                .iter()
                .flatten()
                .find(|o| o.id == id)
                .map(|o| o.phys.0)
        })
    })
    .expect("live")
}

/// The hosted allocator tracks 256 frames, so later objects borrow their backing.
const OWNED: usize = 120;
const BORROWED: u64 = 0x7000_0000;

/// `n` distinct objects named by the dying process, in the shape the assignment's collector got
/// wrong: ordinary, excluded and borrowed, one to three pages, a repeated capability early, one across the
/// old limit and one after it, other capability types in between, and slot holes.
fn populate(k: &SharedKernel, pid: u64, n: usize) -> Vec<u64> {
    let ids: Vec<u64> = (0..n)
        .map(|i| {
            if i >= OWNED {
                return borrowed(k, BORROWED + (i % 9 * PG) as u64, 1 + i % 3);
            }
            let policy = [ForkPolicy::Ordinary, ForkPolicy::Excluded][i % 2];
            object(k, if n > 64 { 1 } else { 1 + i % 3 }, policy)
        })
        .collect();
    let mut holes = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        if i % 5 == 0 {
            holes.push(name(k, pid, mem(*id)));
        }
        name(k, pid, mem(*id));
        if i % 11 == 3 {
            name(k, pid, CapObject::Kernel);
        }
        if i == 1 {
            name(k, pid, mem(*id));
        }
    }
    if n > 33 {
        // Early object again after the limit; late objects twice more.
        name(k, pid, mem(ids[0]));
        name(k, pid, mem(ids[32]));
        name(k, pid, mem(ids[n - 1]));
        name(k, pid, mem(ids[n - 1]));
    }
    // An explicit release and a revocation before the teardown owe nothing any more.
    let cnode = k.with(|s| s.process_cnode_for_pid(pid)).expect("space");
    for cap in holes {
        k.with(|s| s.revoke_capability_in_cnode(cnode, cap))
            .expect("revoke");
    }
    ids
}

/// What one teardown left behind, by object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Left {
    refs_omitted: u32,
    objects: usize,
    frames: usize,
}

fn one_teardown(route: Route, n: usize) -> Left {
    let k = boot();
    let other = object(&k, 2, ForkPolicy::Ordinary);
    name(&k, SURVIVOR, mem(other));
    let (objects0, frames0, excluded0) = (live_objects(&k), free_frames(&k), excluded_count(&k));
    let ids = populate(&k, DYING, n);
    exact(&k);
    let owed = owed(&k, DYING);
    assert_eq!(owed.len(), n, "distinct objects in the slots");
    let pages = frames0 - free_frames(&k);
    teardown(&k, route, DYING, DYING);
    let mut left = Left::default();
    for (at, id) in ids.iter().enumerate() {
        if let Some((caps, maps, pins)) = refs(&k, *id) {
            left.refs_omitted += caps;
            left.objects += 1;
            std::println!(
                "LEFT route={route:?} n={n} at={at} id={id} owed={} caps={caps} maps={maps} pins={pins}",
                owed[id]
            );
        }
    }
    left.frames = frames0 - free_frames(&k);
    std::println!(
        "TEARDOWN route={route:?} n={n} slots={} distinct={} pages={pages} refs_omitted={} objects_retained={} frames_retained={} excluded={}->{}",
        owed.values().sum::<u32>(),
        owed.len(),
        left.refs_omitted,
        left.objects,
        left.frames,
        excluded0,
        excluded_count(&k)
    );
    assert_eq!(refs(&k, other), Some((1, 0, 0)), "an unrelated live object");
    if left == Left::default() {
        assert_eq!(
            (live_objects(&k), excluded_count(&k)),
            (objects0, excluded0)
        );
        exact(&k);
    }
    left
}

fn returned_in_full(n: usize) {
    big_stack(move || {
        let left: Vec<(Route, Left)> = ROUTES.iter().map(|r| (*r, one_teardown(*r, n))).collect();
        for (route, left) in left {
            assert_eq!(
                left,
                Left::default(),
                "{route:?} with {n} distinct objects: every reference, object and frame returned"
            );
        }
    });
}

#[test]
fn no_objects() {
    returned_in_full(0);
}
#[test]
fn one_object() {
    returned_in_full(1);
}
#[test]
fn thirty_one_objects() {
    returned_in_full(31);
}
#[test]
fn thirty_two_objects() {
    returned_in_full(32);
}
#[test]
fn thirty_three_objects() {
    returned_in_full(33);
}
#[test]
fn sixty_four_objects() {
    returned_in_full(64);
}
#[test]
fn two_hundred_objects() {
    returned_in_full(200);
}

/// The whole object table in one space.
#[test]
fn every_object_the_table_can_hold() {
    big_stack(|| {
        let k = boot();
        let room = MAX_MEMORY_OBJECTS - live_objects(&k);
        drop(k);
        // One entry is the survivor's.
        for route in [Route::ReapSplit, Route::RollbackSplit] {
            assert_eq!(one_teardown(route, room - 1), Left::default(), "{route:?}");
        }
    });
}

/// A capability to a window of an object is a reference to the object like any other.
#[test]
fn a_window_capability_is_a_reference_too() {
    big_stack(|| {
        for route in ROUTES {
            let k = boot();
            let frames = free_frames(&k);
            let only_window = object(&k, 2, ForkPolicy::Ordinary);
            let both = object(&k, 1, ForkPolicy::Excluded);
            name(&k, DYING, window(only_window));
            name(&k, DYING, window(both));
            name(&k, DYING, mem(both));
            exact(&k);
            teardown(&k, route, DYING, DYING);
            assert_eq!(
                (refs(&k, only_window), refs(&k, both)),
                (None, None),
                "{route:?}: the window's reference is returned"
            );
            assert_eq!(free_frames(&k), frames, "{route:?}");
        }
    });
}

/// The same workload again and again: nothing accumulates. On the base this runs out of objects.
#[test]
fn capacity_returns_on_every_cycle() {
    big_stack(|| {
        let k = boot();
        let (objects, frames) = (live_objects(&k), free_frames(&k));
        for cycle in 0..40u64 {
            let pid = 7100 + cycle;
            k.with(|s| s.register_task_with_class(pid, TaskClass::SystemServer))
                .expect("process");
            populate(&k, pid, 60);
            let route = [Route::ReapSplit, Route::RollbackSplit][cycle as usize % 2];
            teardown(&k, route, pid, pid);
            assert_eq!(
                (live_objects(&k), free_frames(&k), excluded_count(&k)),
                (objects, frames, 0),
                "cycle {cycle}"
            );
            exact(&k);
        }
    });
}

// ── What else holds an object ────────────────────────────────────────────────────────────────

/// Objects before and after the interesting one, so that it lies beyond the old limit.
fn crowd(k: &SharedKernel, pid: u64) -> Vec<u64> {
    (0..40)
        .map(|_| {
            let id = object(k, 1, ForkPolicy::Ordinary);
            name(k, pid, mem(id));
            id
        })
        .collect()
}

fn give_up(k: &SharedKernel, pid: u64, cap: CapId) {
    k.revoke_capability_no_vm_split(CpuId(1), pid, cap)
        .expect("the holder's own release");
}

fn extent_is_free(k: &SharedKernel, phys: u64, pages: usize) -> bool {
    (0..pages).all(|p| frame_refs(k, phys + (p * PG) as u64) == 0)
}

/// A capability, a mapping and a pin of somebody else each keep a three-page object — extent,
/// identity and permissions — until that hold goes, and then it goes whole.
#[test]
fn each_hold_alone_keeps_the_object() {
    big_stack(|| {
        for route in ROUTES {
            for policy in [ForkPolicy::Ordinary, ForkPolicy::Excluded] {
                let k = boot();
                let asid = k.with(|s| {
                    let (asid, _) = s.create_user_address_space().expect("asid");
                    s.bind_task_asid(SURVIVOR, asid).expect("bind");
                    asid
                });
                let (objects, frames) = (live_objects(&k), free_frames(&k));
                crowd(&k, DYING);
                let [by_cap, by_map, by_pin] = [(); 3].map(|()| object(&k, 3, policy));
                for id in [by_cap, by_map, by_pin] {
                    name(&k, DYING, mem(id));
                }
                let kept = name(&k, SURVIVOR, mem(by_cap));
                let va = VirtAddr(0x60_0000);
                // The mapping names an interior page: the extent is held through its owner.
                let mapping = Mapping {
                    phys: PhysAddr(phys_of(&k, by_map) + PG as u64),
                    flags: PageFlags::USER_RW,
                };
                k.with(|s| {
                    s.map_user_page_in_asid_raw(asid, va, mapping).expect("map");
                    s.adjust_memory_object_pin_refcount(mem(by_pin), 1);
                });
                let phys = [by_cap, by_map, by_pin].map(|id| phys_of(&k, id));
                teardown(&k, route, DYING, DYING);
                let what = std::format!("{route:?} {policy:?}");
                assert_eq!(refs(&k, by_cap), Some((1, 0, 0)), "{what}: a capability");
                assert_eq!(refs(&k, by_map), Some((0, 1, 0)), "{what}: a mapping");
                assert_eq!(refs(&k, by_pin), Some((0, 0, 1)), "{what}: a pin");
                exact(&k);
                assert_eq!(live_objects(&k), objects + 3, "{what}: and nothing else");
                let excluded = if policy == ForkPolicy::Excluded { 3 } else { 0 };
                assert_eq!(excluded_count(&k), excluded, "{what}");
                assert_eq!(
                    k.with(|s| s.with_user_spaces(|sp| sp.get(asid)?.resolve(va))),
                    Some(mapping),
                    "{what}: the survivor's page and permissions"
                );
                assert_eq!(
                    k.with(|s| s.capability_for_cnode(CNodeId(SURVIVOR), kept))
                        .map(|c| (c.object, c.rights())),
                    Some((mem(by_cap), RIGHTS)),
                    "{what}: the survivor's capability"
                );
                // A new owner cannot be given any frame of the three.
                let fresh = object(&k, 40, ForkPolicy::Ordinary);
                let taken = phys_of(&k, fresh);
                for p in phys {
                    assert!(
                        p + 3 * PG as u64 <= taken || taken + 40 * PG as u64 <= p,
                        "{what}: a held extent is not issued again"
                    );
                    assert!(!extent_is_free(&k, p, 3), "{what}");
                }
                let cap = name(&k, SURVIVOR, mem(fresh));
                give_up(&k, SURVIVOR, cap);

                give_up(&k, SURVIVOR, kept);
                k.with(|s| {
                    s.unmap_range_two_phase(asid, va.0 as usize, PG);
                    s.adjust_memory_object_pin_refcount(mem(by_pin), -1);
                    s.reclaim_memory_object_if_unreferenced(mem(by_pin));
                });
                for (id, p) in [by_cap, by_map, by_pin].into_iter().zip(phys) {
                    assert_eq!(refs(&k, id), None, "{what}: the last hold went");
                    assert!(extent_is_free(&k, p, 3), "{what}: all three pages");
                }
                assert_eq!(
                    (live_objects(&k), free_frames(&k), excluded_count(&k)),
                    (objects, frames, 0),
                    "{what}"
                );
            }
        }
    });
}

/// File slices: the slots go, and the allocator is never told about backing it does not own —
/// even when the frame it borrows is one the allocator has issued to somebody.
#[test]
fn borrowed_backing_never_reaches_the_allocator() {
    big_stack(|| {
        for route in ROUTES {
            let k = boot();
            let owner = object(&k, 4, ForkPolicy::Ordinary);
            name(&k, SURVIVOR, mem(owner));
            let base = phys_of(&k, owner);
            let (objects, frames) = (live_objects(&k), free_frames(&k));
            let slices: Vec<u64> = (0..50)
                .map(|i| borrowed(&k, base + (i % 3 * PG) as u64, 2))
                .collect();
            for id in &slices {
                name(&k, DYING, mem(*id));
            }
            let kept = name(&k, SURVIVOR, mem(slices[45]));
            teardown(&k, route, DYING, DYING);
            assert_eq!(live_objects(&k), objects + 1, "{route:?}");
            assert_eq!(refs(&k, slices[45]), Some((1, 0, 0)), "{route:?}");
            give_up(&k, SURVIVOR, kept);
            assert_eq!(live_objects(&k), objects, "{route:?}");
            assert_eq!(free_frames(&k), frames, "{route:?}: no frame was freed");
            for p in 0..4 {
                assert_eq!(
                    frame_refs(&k, base + p * PG as u64),
                    1,
                    "{route:?}: the owner of the frame still has it"
                );
            }
        }
    });
}

/// Pending transfers. One the dying process sent is withdrawn with its pin; one somebody else
/// sent keeps its pin and its object until it is dealt with.
#[test]
fn pending_transfers_hold_their_object() {
    big_stack(|| {
        for route in [Route::ReapSplit, Route::ReapBroad] {
            let k = boot();
            k.with(|s| {
                let (asid, _) = s.create_user_address_space().expect("asid");
                s.bind_task_asid(0, asid).expect("bind");
            });
            let endpoint = k.with(|s| s.create_endpoint(8)).expect("endpoint");
            let (objects, frames) = (live_objects(&k), free_frames(&k));
            crowd(&k, DYING);
            let [mine, theirs] = [(); 2].map(|()| object(&k, 2, ForkPolicy::Excluded));
            for id in [mine, theirs] {
                name(&k, DYING, mem(id));
                let cap = name(&k, 0, mem(id));
                let mut f = crate::kernel::trapframe::TrapFrame::new(
                    crate::kernel::syscall::Syscall::IpcSend as usize,
                    [endpoint.1.0 as usize, 0, 2 * PG, 0, 0, cap.0 as usize],
                );
                let r = k.with(|s| s.handle_trap(super::Trap::Syscall, Some(&mut f)));
                assert!(r.is_ok() && f.error_code().is_none(), "send");
                if id == mine {
                    // The dying process is the sender of the first one, and its only other holder.
                    k.with(|s| {
                        s.with_ipc_state_mut(|ipc| {
                            for e in ipc.transfer_envelopes.iter_mut().flatten() {
                                e.source_tid = crate::kernel::ipc::ThreadId(DYING);
                            }
                        });
                    });
                    k.with(|s| {
                        let cnode = s.process_cnode_for_pid(0).expect("space");
                        s.revoke_capability_in_cnode(cnode, cap)
                    })
                    .expect("the sender's name only");
                }
            }
            assert_eq!(refs(&k, mine), Some((1, 0, 1)), "{route:?}");
            assert_eq!(refs(&k, theirs), Some((2, 0, 1)), "{route:?}");
            teardown(&k, route, DYING, DYING);
            assert_eq!(refs(&k, mine), None, "{route:?}: withdrawn, then unowned");
            assert_eq!(
                refs(&k, theirs),
                Some((1, 0, 1)),
                "{route:?}: still pending"
            );
            exact(&k);
            assert_eq!(live_objects(&k), objects + 1, "{route:?}");
            assert_eq!(frames - free_frames(&k), 2, "{route:?}");
        }
    });
}

/// An invalidation a CPU never acknowledged keeps the frames, whoever drops the last capability.
#[test]
fn an_unacknowledged_invalidation_still_keeps_the_frames() {
    big_stack(|| {
        for route in ROUTES {
            let k = boot();
            let asid = k.with(|s| {
                let (asid, _) = s.create_user_address_space().expect("asid");
                s.bind_task_asid(0, asid).expect("bind");
                s.bring_up_cpu(CpuId(1)).expect("online");
                s.register_task(3).expect("observer");
                s.bind_task_asid(3, asid).expect("bind");
                s.enqueue_on_cpu(CpuId(1), 3).expect("enqueue");
                assert_eq!(s.dispatch_next_on_cpu(CpuId(1)), Some(3));
                asid
            });
            crowd(&k, DYING);
            let id = object(&k, 2, ForkPolicy::Ordinary);
            name(&k, DYING, mem(id));
            let phys = phys_of(&k, id);
            let va = 0x60_0000usize;
            for p in 0..2 {
                k.with(|s| {
                    s.map_user_page_in_asid_raw(
                        asid,
                        VirtAddr((va + p * PG) as u64),
                        Mapping {
                            phys: PhysAddr(phys + (p * PG) as u64),
                            flags: PageFlags::USER_RW,
                        },
                    )
                })
                .expect("map");
            }
            assert!(!k.unmap_range_two_phase_from_split(CPU0, asid, va, 2 * PG));
            assert_eq!(refs(&k, id), Some((1, 0, 2)), "one hold per page");
            teardown(&k, route, DYING, DYING);
            assert_eq!(refs(&k, id), Some((0, 0, 2)), "{route:?}: quarantined");
            assert!(!extent_is_free(&k, phys, 2), "{route:?}");
            let fresh = object(&k, 2, ForkPolicy::Ordinary);
            assert_ne!(phys_of(&k, fresh), phys, "{route:?}: not issued again");
        }
    });
}

// ── Who is torn down, and how often ──────────────────────────────────────────────────────────

/// Threads share the space. Only the last one takes it down, in either order, and doing it again
/// by any route changes nothing.
#[test]
fn only_the_last_thread_and_only_once() {
    big_stack(|| {
        for (first, last) in [(DYING, 7003), (7003, DYING)] {
            for route in [Route::ReapSplit, Route::ReapBroad, Route::MarkDead] {
                let k = boot();
                k.with(|s| {
                    s.register_task_with_class_in_process(7003, TaskClass::SystemServer, DYING)
                        .expect("thread");
                    s.with_tcbs_mut(|tcbs| {
                        for tcb in tcbs.iter_mut().flatten().filter(|t| t.tid.0 == 7003) {
                            tcb.thread_group_id = crate::kernel::task::ThreadGroupId(DYING);
                        }
                    });
                });
                let (objects, frames) = (live_objects(&k), free_frames(&k));
                populate(&k, DYING, 50);
                let before = owed(&k, DYING);
                let held: Vec<_> = before.keys().map(|id| refs(&k, *id)).collect();
                teardown(&k, route, first, DYING);
                assert_eq!(owed(&k, DYING), before, "{route:?}: authority retained");
                assert_eq!(
                    before.keys().map(|id| refs(&k, *id)).collect::<Vec<_>>(),
                    held,
                    "{route:?}: nothing was debited for a thread"
                );
                k.reap_process_cnode_split(DYING);
                k.with(|s| s.maybe_cleanup_process_cnode_for_pid_noalloc_reap(DYING));
                assert_eq!(owed(&k, DYING), before, "{route:?}: a thread still lives");
                exact(&k);
                teardown(&k, route, last, DYING);
                assert_eq!(
                    (live_objects(&k), free_frames(&k)),
                    (objects, frames),
                    "{route:?}"
                );
                // The same identity gets a new life, and the old one's cleanup must not touch it.
                let after = audit(&k);
                assert!(
                    run_reap_transaction(
                        &mut SharedReapOwners {
                            shared: &k,
                            cpu: CPU0
                        },
                        last
                    )
                    .is_err()
                );
                k.reap_process_cnode_split(DYING);
                k.with(|s| s.maybe_cleanup_process_cnode_for_pid_noalloc_reap(DYING));
                k.with(|s| s.maybe_cleanup_process_cnode_for_pid(DYING));
                assert_eq!(audit(&k), after, "{route:?}: a second cleanup is inert");
            }
        }
    });
}

/// The removal re-checks who the space belongs to: a pair that is out of date takes nothing, and
/// a space that a second process is recorded on stays with it.
#[test]
fn a_stale_or_shared_identity_takes_nothing() {
    use super::cnode_state::detach_process_cspace_locked;
    big_stack(|| {
        let k = boot();
        let ids = populate(&k, SURVIVOR, 40);
        let before = audit(&k);
        let detach = |pid, cnode| {
            k.with_capability_state_split_mut(|c| detach_process_cspace_locked(c, pid, cnode))
                .settle_split(&k)
        };
        assert_eq!(detach(DYING, CNodeId(SURVIVOR)), (false, false));
        assert_eq!(detach(9999, CNodeId(SURVIVOR)), (false, false));
        assert_eq!(audit(&k), before, "somebody else's space");
        k.with(|s| {
            s.set_process_cnode_for_pid(DYING, CNodeId(SURVIVOR))
                .expect("shared")
        });
        assert_eq!(
            detach(DYING, CNodeId(SURVIVOR)),
            (false, true),
            "the record goes, the space stays"
        );
        assert_eq!(audit(&k), before);
        assert_eq!(detach(SURVIVOR, CNodeId(SURVIVOR)), (true, true));
        assert!(ids.iter().all(|id| refs(&k, *id).is_none()));
        assert_eq!(detach(SURVIVOR, CNodeId(SURVIVOR)), (false, false));
    });
}

/// The other holder's last release on another CPU, before the space is detached, between the
/// detachment and the first debit, and after the teardown. Whoever is last reclaims, once.
#[test]
fn a_competing_last_release_in_every_order() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum When {
        Before,
        Between,
        After,
    }
    big_stack(|| {
        for route in [Route::ReapSplit, Route::RollbackSplit] {
            for when in [When::Before, When::Between, When::After] {
                let k = std::sync::Arc::new(boot());
                let (objects, frames) = (live_objects(&k), free_frames(&k));
                crowd(&k, DYING);
                let id = object(&k, 3, ForkPolicy::Excluded);
                name(&k, DYING, mem(id));
                name(&k, DYING, mem(id));
                let kept = name(&k, SURVIVOR, mem(id));
                let phys = phys_of(&k, id);
                assert_eq!(refs(&k, id), Some((3, 0, 0)));
                let ran = std::rc::Rc::new(core::cell::Cell::new(false));
                match when {
                    When::Before => give_up(&k, SURVIVOR, kept),
                    When::Between => {
                        let (k, ran) = (k.clone(), ran.clone());
                        super::cnode_state::settle_hook::arm(move || {
                            assert_eq!(owed(&k, DYING), BTreeMap::new(), "detached");
                            assert_eq!(refs(&k, id), Some((3, 0, 0)), "and not debited yet");
                            give_up(&k, SURVIVOR, kept);
                            assert_eq!(refs(&k, id), Some((2, 0, 0)), "the debt keeps it");
                            let fresh = object(&k, 3, ForkPolicy::Ordinary);
                            assert_ne!(phys_of(&k, fresh), phys, "so nobody else gets it");
                            let cap = name(&k, SURVIVOR, mem(fresh));
                            give_up(&k, SURVIVOR, cap);
                            ran.set(true);
                        });
                    }
                    When::After => {}
                }
                teardown(&k, route, DYING, DYING);
                assert_eq!(ran.get(), when == When::Between);
                if when == When::After {
                    assert_eq!(refs(&k, id), Some((1, 0, 0)), "{route:?}: the survivor's");
                    give_up(&k, SURVIVOR, kept);
                }
                assert_eq!(refs(&k, id), None, "{route:?} {when:?}: reclaimed");
                assert!(extent_is_free(&k, phys, 3), "{route:?} {when:?}");
                assert_eq!(
                    (live_objects(&k), free_frames(&k), excluded_count(&k)),
                    (objects, frames, 0),
                    "{route:?} {when:?}: exactly once"
                );
            }
        }
    });
}

/// The same race left to two real threads.
#[test]
fn a_competing_last_release_on_real_threads() {
    big_stack(|| {
        let k = boot();
        let (objects, frames) = (live_objects(&k), free_frames(&k));
        for round in 0..60u64 {
            let pid = 7200 + round;
            k.with(|s| s.register_task_with_class(pid, TaskClass::SystemServer))
                .expect("process");
            let shared: Vec<CapId> = (0..48)
                .map(|i| {
                    let id = object(&k, 1 + i % 2, ForkPolicy::Ordinary);
                    name(&k, pid, mem(id));
                    name(&k, SURVIVOR, mem(id))
                })
                .collect();
            k.with(|s| s.exit_task(pid, 0)).expect("exit");
            let start = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    start.wait();
                    for cap in &shared {
                        give_up(&k, SURVIVOR, *cap);
                    }
                });
                start.wait();
                run_reap_transaction(
                    &mut SharedReapOwners {
                        shared: &k,
                        cpu: CPU0,
                    },
                    pid,
                )
                .expect("reaped");
            });
            assert_eq!(
                (live_objects(&k), free_frames(&k)),
                (objects, frames),
                "round {round}"
            );
        }
    });
}

/// Notification references and IRQ routes end with the space, as before, next to many objects.
#[test]
fn notifications_and_irq_routes_end_with_the_space() {
    use super::irq_binding::{IrqBindingOwner, IrqRoute, bind_irq_route_locked};
    use super::notification_lifetime::NotificationIncarnation;
    big_stack(|| {
        for route in ROUTES {
            let k = boot();
            let index = k.with(|s| super::tests::notification_named_only_by(s, DYING));
            populate(&k, DYING, 50);
            let irq = name(&k, DYING, CapObject::Irq { line: 5 });
            k.with(|s| {
                s.with_ipc_state_mut(|ipc| {
                    let notification = NotificationIncarnation {
                        index,
                        generation: ipc.notification_generations[index],
                    };
                    let owner = IrqBindingOwner {
                        cnode: CNodeId(DYING),
                        cap: irq,
                    };
                    bind_irq_route_locked(
                        ipc,
                        5,
                        IrqRoute {
                            notification,
                            owner,
                        },
                        None,
                    )
                })
                .expect("bound");
            });
            let state = |k: &SharedKernel| {
                k.with(|s| {
                    s.with_ipc_state(|ipc| {
                        (
                            ipc.notifications[index].is_some(),
                            ipc.irq_routes.iter().flatten().count(),
                        )
                    })
                })
            };
            assert_eq!(state(&k), (true, 1), "{route:?}: held by the process alone");
            teardown(&k, route, DYING, DYING);
            assert_eq!(state(&k), (false, 0), "{route:?}");
            assert_eq!(excluded_count(&k), 0, "{route:?}");
            exact(&k);
        }
    });
}

// ── Accounting that is already wrong ─────────────────────────────────────────────────────────

/// A count that does not cover what the slots stand for, and a slot whose object is gone: neither
/// is debited, nothing of a survivor's is freed, and everything else is still returned.
#[test]
fn a_debit_that_is_not_covered_changes_nothing() {
    big_stack(|| {
        for route in ROUTES.into_iter().filter(|r| *r != Route::MarkDead) {
            let k = boot();
            let (objects, frames) = (live_objects(&k), free_frames(&k));
            crowd(&k, DYING);
            let short = object(&k, 2, ForkPolicy::Ordinary);
            for _ in 0..3 {
                name(&k, DYING, mem(short));
            }
            name(&k, SURVIVOR, mem(short));
            k.with(|s| {
                s.adjust_memory_object_cap_refcount(mem(short), -2);
            });
            name(&k, DYING, mem(u64::MAX));
            crowd(&k, DYING);
            teardown(&k, route, DYING, DYING);
            assert_eq!(
                refs(&k, short),
                Some((2, 0, 0)),
                "{route:?}: left as it was, for its other holder"
            );
            assert_eq!(live_objects(&k), objects + 1, "{route:?}: only that one");
            assert_eq!(frames - free_frames(&k), 2, "{route:?}");
        }
    });
}

// ── The largest space ────────────────────────────────────────────────────────────────────────

/// Every slot a `CapId` can name, all in use and cycling through more objects than a batch holds,
/// so that no batch ever merges two; then one capability alone in the last slot.
#[test]
fn the_largest_legal_space() {
    big_stack(|| {
        let slots = CapId::INDEX_MASK as usize + 1;
        for full in [true, false] {
            let k = boot();
            let (objects, frames) = (live_objects(&k), free_frames(&k));
            k.with(|s| s.resize_process_cnode_slots(DYING, slots))
                .expect("resize");
            let ids: Vec<u64> = (0..if full { 100 } else { 1 })
                .map(|_| object(&k, 1, ForkPolicy::Excluded))
                .collect();
            let range = if full { 0..slots } else { slots - 1..slots };
            k.with(|s| {
                for at in range {
                    let object = mem(ids[at % ids.len()]);
                    s.with_capability_state_mut(|c| {
                        let space = c.cnode_spaces.iter_mut().flatten();
                        let mut space = space.filter(|sp| sp.id == CNodeId(DYING));
                        kernel_mut(&mut space.next().expect("space").cspace)
                            .mint_at(at, Capability::new(object, RIGHTS))
                    })
                    .expect("slot");
                    s.adjust_memory_object_cap_refcount(object, 1);
                }
            });
            assert_eq!(
                owed(&k, DYING).values().sum::<u32>() as usize,
                if full { slots } else { 1 }
            );
            exact(&k);
            let began = std::time::Instant::now();
            teardown(&k, Route::ReapSplit, DYING, DYING);
            std::println!(
                "LARGEST full={full} slots={slots} ms={}",
                began.elapsed().as_millis()
            );
            assert_eq!(
                (live_objects(&k), free_frames(&k), excluded_count(&k)),
                (objects, frames, 0),
                "full={full}"
            );
        }
    });
}
