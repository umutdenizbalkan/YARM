// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VM-COW-LIFETIME1 — who owns both frames while a private copy runs.
//!
//! The production transaction stops where it holds no lock ([`cow_hook`]), and so does the fork
//! ([`fork_paused_by`]). Ownership is read from the owners: the frame allocator's own counts, the
//! object registry, every capability slot, every delegation link and every page table
//! ([`assert_owned`]). The hosted byte model is keyed by address space, so bytes prove nothing
//! about a frame's lifetime and are not used for it.

use super::clock_copyout_tests::{
    K, asid_of, assert_reconciled, clone_of, cow, map, owned, page, run, unmap, world,
};
use super::cow_hook::{self, Step as Copy};
use super::fork_exclusion_tests::{Fault, Step, fork_paused_by};
use super::{CowRecovery, KernelError, KernelState, PageFaultFacts, kernel_mut, kernel_ref};
use crate::kernel::capabilities::{CapId, CapObject};
use crate::kernel::ipc::ThreadId;
use crate::kernel::scheduler::CpuId;
use crate::kernel::syscall::Syscall;
use crate::kernel::task::{TaskClass, ThreadGroupId};
use crate::kernel::trapframe::TrapFrame;
use crate::kernel::vm::{Asid, Mapping, PAGE_SIZE, PageFlags, PhysAddr, VirtAddr};
use crate::runtime::SharedKernel;
extern crate std;
use core::cell::Cell;
use std::boxed::Box;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::mpsc;
use std::vec::Vec;

const PG: usize = PAGE_SIZE;
const P: usize = 0x60_0000;
const PARENT: u64 = 0;
/// Two more threads of the parent, on CPUs 1 and 2.
const WRITER: u64 = 6;
const SECOND: u64 = 7;
const CPU0: CpuId = CpuId(0);

fn cpu_of(tid: u64) -> CpuId {
    CpuId(match tid {
        WRITER => 1,
        SECOND => 2,
        _ => 0,
    })
}

pub(super) fn every_cpu_answers() {
    cow_hook::answer_with(Some(Rc::new(|_, _, _| true)));
}

/// [`world`], with the two further threads running.
fn threads() -> K {
    let k = world();
    let asid = asid_of(&k, PARENT);
    for tid in [WRITER, SECOND] {
        k.with(|s| {
            s.register_task_with_class_in_process(tid, TaskClass::App, PARENT)
                .expect("thread");
            s.bind_task_asid(tid, asid).expect("bind");
            s.with_tcbs_mut(|tcbs| {
                for tcb in tcbs.iter_mut().flatten().filter(|t| t.tid.0 == tid) {
                    tcb.thread_group_id = ThreadGroupId(PARENT);
                }
            });
            s.bring_up_cpu(cpu_of(tid)).expect("online");
            s.enqueue_on_cpu(cpu_of(tid), tid).expect("enqueue");
            assert_eq!(s.dispatch_next_on_cpu(cpu_of(tid)), Some(tid));
        });
    }
    every_cpu_answers();
    k
}

pub(super) fn facts(asid: Asid, tid: u64, va: usize) -> PageFaultFacts {
    PageFaultFacts {
        cpu: cpu_of(tid),
        tid,
        asid,
        page: VirtAddr(va as u64),
        access: crate::kernel::trap::FaultAccess::Write,
        mapping_present: true,
        mapping_writable: false,
        mapping_readable: true,
        cow_marked: true,
        demand_region: false,
    }
}

// ── What exists ──────────────────────────────────────────────────────────────────────────────

fn memory<R>(k: &SharedKernel, f: impl FnOnce(&mut super::MemorySubsystem) -> R) -> R {
    k.with_memory_split_mut(f)
}

/// The allocator's own count for a frame. Zero: free.
fn users(k: &SharedKernel, frame: PhysAddr) -> u16 {
    memory(k, |m| {
        kernel_ref(&m.frame_allocator)
            .frame_refcount(frame.0)
            .unwrap_or(0)
    })
}

/// Every live object: id, first frame, pages, whether its backing is the allocator's.
fn objects(k: &SharedKernel) -> BTreeMap<u64, (PhysAddr, usize, bool)> {
    memory(k, |m| {
        m.memory_objects
            .iter()
            .flatten()
            .map(|o| {
                let ours = matches!(o.kind.backing(), super::MemoryBacking::AllocatorOwned);
                (o.id, (o.phys, o.len / PG, ours))
            })
            .collect()
    })
}

fn object_id(object: CapObject) -> Option<u64> {
    match object {
        CapObject::MemoryObject { id } | CapObject::DmaRegion { id, .. } => Some(id),
        _ => None,
    }
}

/// The memory objects that a process can name, with the slots that name them.
pub(super) fn named_by(k: &SharedKernel, tid: u64) -> BTreeMap<CapId, u64> {
    let cnode = k.task_cnode_split(tid).expect("cnode");
    k.with_capability_state_split_mut(|c| {
        let space = c
            .cnode_spaces
            .iter()
            .flatten()
            .find(|space| space.id == cnode)
            .expect("space");
        let c = kernel_ref(&space.cspace);
        c.live_cap_ids()
            .filter_map(|cap| Some((cap, object_id(c.get(cap)?.object)?)))
            .collect()
    })
}

/// Everything that names memory, checked in both directions, and every frame accounted for. `raw`:
/// frames in use that no object describes. `held`: pages held for an invalidation.
pub(super) fn assert_owned(k: &K, raw: usize, held: &[(PhysAddr, u32)], why: &str) {
    let live = objects(k);
    assert_reconciled(k, held);
    // From the slots and links, not from the objects that are left: a slot or a link whose other
    // end has gone shows only here.
    let (slots, links) = k.with_capability_state_split_mut(|c| {
        let mut slots = BTreeMap::new();
        for space in c.cnode_spaces.iter().flatten() {
            let cs = kernel_ref(&space.cspace);
            for cap in cs.live_cap_ids() {
                slots.insert((space.id.0, cap), cs.get(cap).expect("live").object);
            }
        }
        let links: Vec<_> = kernel_ref(&c.delegated_capability_links)
            .iter()
            .flatten()
            .map(|l| [(l.source_tid, l.source_cap), (l.dest_tid, l.dest_cap)])
            .collect();
        (slots, links)
    });
    for id in slots.values().filter_map(|object| object_id(*object)) {
        assert!(
            live.contains_key(&id),
            "{why}: a capability names object {id}, which is gone"
        );
    }
    for link in links {
        let [from, to] = link.map(|(tid, cap)| {
            let cnode = k.task_cnode_split(tid).expect("a link's task exists");
            slots.get(&(cnode.0, cap)).copied()
        });
        assert!(
            from.is_some() && from == to,
            "{why}: a link leads from {from:?} to {to:?}"
        );
    }
    let free = memory(k, |m| {
        let a = kernel_ref(&m.frame_allocator);
        (a.free_frames(), a.total_frames())
    });
    let described: usize = live.values().filter(|o| o.2).map(|o| o.1).sum();
    assert_eq!(
        free.0 + described + raw,
        free.1,
        "{why}: every frame is free, an object's or known"
    );
    for (phys, pages, _) in live.values().filter(|o| o.2) {
        for i in 0..*pages {
            let frame = PhysAddr(phys.0 + (i * PG) as u64);
            assert_eq!(
                users(k, frame),
                1,
                "{why}: nobody else holds {:#x}",
                frame.0
            );
        }
    }
}

/// Every free frame, taken by somebody else. Gives them back when dropped.
struct Reused<'k>(&'k SharedKernel, BTreeSet<u64>);

impl<'k> Reused<'k> {
    fn all(k: &'k SharedKernel) -> Self {
        let taken = memory(k, |m| {
            let a = kernel_mut(&mut m.frame_allocator);
            core::iter::from_fn(|| a.alloc_frame().ok()).collect()
        });
        Self(k, taken)
    }
    fn has(&self, frame: PhysAddr) -> bool {
        self.1.contains(&frame.0)
    }
}

impl Drop for Reused<'_> {
    fn drop(&mut self) {
        memory(self.0, |m| {
            for frame in &self.1 {
                kernel_mut(&mut m.frame_allocator)
                    .free_frame(*frame)
                    .expect("taken above");
            }
        });
    }
}

// ── What happens ─────────────────────────────────────────────────────────────────────────────

/// A store fault by `tid` on `va`, stopped at `at` on a thread of its own while `act` runs. `act`
/// gets a function that lets the copy go on and returns how it ended.
fn copy_stopped<R>(
    k: &SharedKernel,
    (tid, va, at): (u64, usize, Copy),
    act: impl FnOnce(&mut dyn FnMut() -> CowRecovery) -> R,
) -> R {
    let asid = k.task_asid_option_split_read(PARENT).expect("asid");
    let (stopped, wait_stopped) = mpsc::channel();
    let (go_on, wait_go_on) = mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let copy = scope.spawn(move || {
            every_cpu_answers();
            let mut once = Some((stopped, wait_go_on));
            cow_hook::arm(Box::new(move |step| {
                if step == at
                    && let Some((stopped, wait)) = once.take()
                {
                    stopped.send(()).expect("the test waits");
                    // An error is a test that has failed meanwhile.
                    let _ = wait.recv();
                }
            }));
            k.cow_recover_private_copy_split(facts(asid, tid, va))
        });
        wait_stopped.recv().expect("the copy got there");
        let mut copy = Some(copy);
        let mut end = move || {
            go_on.send(()).expect("the copy waits");
            copy.take().expect("once").join().expect("copy")
        };
        act(&mut end)
    })
}

/// Take a child that never ran off its queue, let it end and reap it.
pub(super) fn end_child(k: &K, child: u64) {
    k.with(|s| {
        {
            let mut guard = s.scheduler_state();
            let mut sched = guard.view();
            for cpu in 0..crate::kernel::scheduler::MAX_CPUS as u8 {
                let _ = sched.withdraw_queued_tid_on(CpuId(cpu), ThreadId(child));
            }
        }
        s.exit_task(child, 0).expect("exit");
    });
    crate::kernel::syscall::reap_txn::run_reap_transaction(
        &mut crate::kernel::syscall::reap_txn::SharedReapOwners {
            shared: k,
            cpu: CPU0,
        },
        child,
    )
    .expect("reaped");
}

/// NR 22 by the parent.
fn relinquish(k: &K, cap: CapId) {
    let mut f = TrapFrame::new(
        Syscall::CapRelinquish as usize,
        [cap.0 as usize, 0, 0, 0, 0, 0],
    );
    k.with(|s| s.handle_trap(super::Trap::Syscall, Some(&mut f)))
        .expect("NR 22");
    assert_eq!(f.error_code(), None, "NR 22");
}

/// The parent's capability to the object behind the page at `va`.
fn cap_of(k: &K, va: usize) -> CapId {
    let frame = page(k, PARENT, va).expect("mapped").phys;
    let live = objects(k);
    named_by(k, PARENT)
        .into_iter()
        .find(|(_, id)| {
            let (phys, pages, _) = live[id];
            (phys.0..phys.0 + (pages * PG) as u64).contains(&frame.0)
        })
        .expect("named")
        .0
}

/// Every case on its own, so that one that fails does not hide the next. Fails with the list.
pub(super) fn each<C: core::marker::Copy + core::fmt::Debug>(cases: Vec<C>, case: impl Fn(C)) {
    let all = cases.len();
    let failed: Vec<C> = cases
        .into_iter()
        .filter(|c| {
            let r = std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| case(*c)));
            cow_hook::disarm();
            every_cpu_answers();
            r.is_err()
        })
        .collect();
    assert!(
        failed.is_empty(),
        "{} of {all} cases fail: {failed:?}",
        failed.len()
    );
}

// ── F1. The destination ──────────────────────────────────────────────────────────────────────

/// While a copy is in progress no object describes it and no capability names it, whatever step it
/// is at.
#[test]
fn nobody_can_name_a_copy_in_progress() {
    run(|| {
        each([Copy::BeforeCopy, Copy::BeforeInstall].to_vec(), |at| {
            let k = threads();
            let first = clone_of(&k);
            let (before, names) = (objects(&k), named_by(&k, PARENT));
            let r = copy_stopped(&k, (WRITER, P, at), |end| {
                assert_eq!(objects(&k), before, "no object describes it");
                assert_eq!(named_by(&k, PARENT), names, "no capability names it");
                end()
            });
            assert!(matches!(r, CowRecovery::Committed { .. }), "{r:?}");
            assert_eq!(objects(&k).len(), before.len() + 1);
            assert_eq!(named_by(&k, PARENT).len(), names.len() + 1);
            k.rollback_cow_clone_split(&first);
            assert_owned(&k, 0, &[], "after the copy");
        });
    });
}

/// A copy held at one step, and a fork that starts while it is held; the copy goes on at a step of
/// the fork. The child gets capabilities only to what the parent had committed when the fork
/// listed them, and nothing it has points to something that is gone.
///
/// A fork that protects a writable page overtakes every copy, one that finds every page shared
/// already overtakes none.
#[test]
fn no_child_gets_the_page_of_a_copy_in_progress() {
    const STEPS: [Step; 5] = [
        Step::Cloned,
        Step::BeforeCapSnapshot,
        Step::AfterCapSnapshot,
        Step::BeforePublish,
        Step::AfterPublish,
    ];
    run(|| {
        let mut cases = Vec::new();
        for at in [Copy::BeforeCopy, Copy::BeforeInstall] {
            for overtakes in [true, false] {
                for goes_on in STEPS {
                    for fails in [None, Some(Fault::Publish), Some(Fault::Enqueue)] {
                        if fails != Some(Fault::Publish) || goes_on != Step::AfterPublish {
                            cases.push((at, overtakes, goes_on, fails));
                        }
                    }
                }
            }
        }
        each(cases, |(at, overtakes, goes_on, fails)| {
            let k = threads();
            let first = clone_of(&k);
            if overtakes {
                let f = facts(asid_of(&k, PARENT), PARENT, P + PG);
                let r = k.cow_recover_private_copy_split(f);
                assert!(matches!(r, CowRecovery::Committed { .. }));
            }
            // What the parent has before the copy begins, and when the fork lists it.
            let before: BTreeSet<u64> = named_by(&k, PARENT).into_values().collect();
            let (child, copy, committed) = copy_stopped(&k, (WRITER, P, at), |end| {
                let (mut copy, mut committed) = (None, None);
                let (r, _, _) = fork_paused_by(&k, PARENT, CPU0, fails, &mut |step| {
                    if step == goes_on && copy.is_none() {
                        copy = Some(end());
                    }
                    if step == Step::BeforeCapSnapshot && committed.is_none() {
                        committed = Some(matches!(copy, Some(CowRecovery::Committed { .. })));
                    }
                });
                assert_eq!(r.is_err(), fails.is_some(), "{r:?}");
                (r.ok(), copy.expect("ended"), committed.expect("listed"))
            });
            match copy {
                CowRecovery::Committed { .. } => assert!(!overtakes),
                CowRecovery::RefusedOvertaken => assert!(overtakes),
                other => panic!("{other:?}"),
            }
            if let Some(child) = child {
                let got: BTreeSet<u64> = named_by(&k, child).into_values().collect();
                assert_eq!(
                    got.difference(&before).count(),
                    usize::from(committed),
                    "a page that was not the parent's yet when its capabilities were listed"
                );
                assert!(got.is_superset(&before));
                assert_owned(&k, 0, &[], "with the child");
                end_child(&k, child);
            }
            assert_owned(&k, 0, &[], "without a child");
            k.rollback_cow_clone_split(&first);
            assert_owned(&k, 0, &[], "alone");
        });
    });
}

/// Two copies of different pages in hand at once, and a fork that overtakes both, eight times; the
/// children end first in, first out or last in, first out. Nothing of any copy stays behind.
#[test]
fn copies_that_are_overtaken_leave_nothing_however_often() {
    run(|| {
        for last_first in [false, true] {
            let k = threads();
            let mut children = Vec::new();
            for round in 0..8 {
                let first = clone_of(&k);
                let r = k.cow_recover_private_copy_split(facts(
                    asid_of(&k, PARENT),
                    PARENT,
                    P + 2 * PG,
                ));
                assert!(matches!(r, CowRecovery::Committed { .. }));
                let names = named_by(&k, PARENT);
                let child = copy_stopped(&k, (WRITER, P, Copy::BeforeInstall), |end_one| {
                    copy_stopped(&k, (SECOND, P + PG, Copy::BeforeInstall), |end_two| {
                        let (r, _, _) = fork_paused_by(&k, PARENT, CPU0, None, &mut |_| ());
                        assert_eq!(end_two(), CowRecovery::RefusedOvertaken);
                        assert_eq!(end_one(), CowRecovery::RefusedOvertaken);
                        r.expect("fork")
                    })
                });
                assert_eq!(
                    named_by(&k, child).len(),
                    names.len(),
                    "round {round}: the child names nothing the parent does not"
                );
                k.rollback_cow_clone_split(&first);
                assert_owned(&k, 0, &[], "round");
                children.push(child);
            }
            if last_first {
                children.reverse();
            }
            for child in children {
                end_child(&k, child);
                assert_owned(&k, 0, &[], "after an exit");
            }
        }
    });
}

/// Everything the copy needs can run out at the moment it commits. Then nothing of it exists, and
/// the page is as it was.
#[test]
fn a_copy_that_cannot_commit_leaves_nothing() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Out {
        Objects,
        Slots,
        Runs,
    }
    run(|| {
        for out in [Out::Objects, Out::Slots, Out::Runs] {
            let k = threads();
            let asid = asid_of(&k, PARENT);
            // Three pages in one run: replacing the middle one needs two more runs.
            let wide = 0x68_0000;
            let mut f = TrapFrame::new(Syscall::VmAnonMap as usize, [0, wide, 3 * PG, 0x3, 1, 0]);
            crate::kernel::syscall_split::try_split_vm_anon_map_into_frame(&k, CPU0, &mut f)
                .expect("served")
                .expect("mapped");
            let first = clone_of(&k);
            let va = wide + PG;
            let was = page(&k, PARENT, va).expect("mapped");
            let raw = Cell::new(0);
            let taken = std::cell::RefCell::new(Vec::new());
            let before = named_by(&k, PARENT);
            let r = copy_stopped(&k, (WRITER, va, Copy::BeforeInstall), |end| {
                match out {
                    Out::Objects => memory(&k, |m| {
                        let like = *m.memory_objects.iter().flatten().next().expect("one");
                        for (i, slot) in m.memory_objects.iter_mut().enumerate() {
                            if slot.is_none() {
                                let mut o = like;
                                o.id = u64::MAX - i as u64;
                                *slot = Some(o);
                                taken.borrow_mut().push(o.id);
                            }
                        }
                    }),
                    Out::Slots => k.with(|s| {
                        let cnode = s.current_task_cnode().expect("cnode");
                        while let Ok(cap) = s.mint_capability_in_cnode(
                            cnode,
                            crate::kernel::capabilities::Capability::new(
                                CapObject::Kernel,
                                crate::kernel::capabilities::CapRights::READ,
                            ),
                        ) {
                            taken.borrow_mut().push(cap.0);
                        }
                    }),
                    Out::Runs => k.with_vm_user_spaces_split_mut(|v| {
                        let space = v.get_mut(asid).expect("space");
                        for i in 0.. {
                            let va = VirtAddr((0x100_0000 + i * 2 * PG) as u64);
                            let m = Mapping {
                                phys: PhysAddr((0x7000_0000 + i * 2 * PG) as u64),
                                flags: PageFlags::USER_RW,
                            };
                            if space.map_page(va, m).is_err() {
                                break;
                            }
                            taken.borrow_mut().push(va.0);
                        }
                    }),
                }
                assert!(!taken.borrow().is_empty(), "{out:?} ran out");
                end()
            });
            match out {
                Out::Runs => assert!(
                    matches!(r, CowRecovery::FailedClosedRemap(KernelError::Vm(_))),
                    "{r:?}"
                ),
                _ => assert_eq!(r, CowRecovery::RefusedAllocation, "{out:?}"),
            }
            for taken in taken.take() {
                match out {
                    Out::Objects => memory(&k, |m| {
                        for slot in m.memory_objects.iter_mut() {
                            if slot.is_some_and(|o| o.id == taken) {
                                *slot = None;
                            }
                        }
                    }),
                    Out::Slots => k.with(|s| {
                        let cnode = s.current_task_cnode().expect("cnode");
                        s.revoke_capability_in_cnode(cnode, CapId(taken))
                            .expect("held");
                    }),
                    Out::Runs => k.with_vm_user_spaces_split_mut(|v| {
                        v.get_mut(asid)
                            .expect("space")
                            .unmap_page(VirtAddr(taken))
                            .expect("held");
                    }),
                }
            }
            assert_eq!(page(&k, PARENT, va), Some(was), "{out:?}");
            assert!(cow(&k, PARENT, va));
            assert_eq!(named_by(&k, PARENT), before, "{out:?}");
            assert_owned(&k, raw.get(), &[], "after a refusal");
            let r = k.cow_recover_private_copy_split(facts(asid, WRITER, va));
            assert!(matches!(r, CowRecovery::Committed { .. }), "{out:?}: {r:?}");
            k.rollback_cow_clone_split(&first);
            assert_owned(&k, 0, &[], "after a commit");
        }
    });
}

// ── F2. The source ───────────────────────────────────────────────────────────────────────────

/// What the page that is copied is made of.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Backing {
    /// One page, one object.
    Object,
    /// The middle page of a three-page object.
    Interior,
    /// A frame that no object describes, as program images and stacks have.
    Bare,
}

/// How everyone else lets go of it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Gone {
    Unmapped,
    /// Unmapped, and another page mapped at the address.
    Replaced,
    /// A sibling finished its own copy of the page.
    Copied,
    /// The fork that shared it was undone, which made the page writable again, and then unmapped.
    Undone,
}

const AT: usize = 0x68_0000;

/// A copy-on-write page at [`AT`] that only the parent maps, whose capability is given up.
fn last_mapping(k: &K, backing: Backing) -> (usize, PhysAddr) {
    let asid = asid_of(k, PARENT);
    let va = match backing {
        Backing::Interior => AT + PG,
        _ => AT,
    };
    match backing {
        Backing::Bare => k.with(|s| {
            let phys = PhysAddr(s.alloc_user_data_frame().expect("frame"));
            s.map_user_page_in_asid_raw(
                asid,
                VirtAddr(va as u64),
                Mapping {
                    phys,
                    flags: PageFlags::USER_RW,
                },
            )
            .expect("map");
        }),
        Backing::Object => map(k, va, 1),
        Backing::Interior => {
            let mut f = TrapFrame::new(Syscall::VmAnonMap as usize, [0, AT, 3 * PG, 0x3, 1, 0]);
            crate::kernel::syscall_split::try_split_vm_anon_map_into_frame(k, CPU0, &mut f)
                .expect("served")
                .expect("mapped");
        }
    }
    (va, page(k, PARENT, va).expect("mapped").phys)
}

/// The final owner of a page lets go of it while a copy of it is in progress. Until the copy has
/// read its last byte nobody else may be given the frame, and afterwards it is free.
#[test]
fn a_page_stays_its_own_until_it_has_been_read() {
    run(|| {
        let mut cases = Vec::new();
        for backing in [Backing::Object, Backing::Interior, Backing::Bare] {
            for gone in [Gone::Unmapped, Gone::Replaced, Gone::Copied, Gone::Undone] {
                for at in [Copy::Observed, Copy::BeforeCopy, Copy::BeforeInstall] {
                    for nr18 in [false, true] {
                        cases.push((backing, gone, at, nr18));
                    }
                }
            }
        }
        each(cases, source_case);
    });
}

fn source_case((backing, gone, at, nr18): (Backing, Gone, Copy, bool)) {
    let why = std::format!("{backing:?} {gone:?} {at:?} syscall={nr18}");
    let k = threads();
    let asid = asid_of(&k, PARENT);
    let (va, frame) = last_mapping(&k, backing);
    let undone = Cell::new((gone == Gone::Undone).then(|| clone_of(&k)));
    let child = (gone != Gone::Undone).then(|| {
        let (r, _, _) = fork_paused_by(&k, PARENT, CPU0, None, &mut |_| ());
        r.expect("fork")
    });
    let other = k.clone();
    let mark = Rc::new(Cell::new(false));
    let ran = mark.clone();
    cow_hook::arm(Box::new(move |step| {
        if step != at || mark.replace(true) {
            return;
        }
        let k = &other;
        if backing != Backing::Bare {
            relinquish(k, cap_of(k, va));
        }
        match gone {
            Gone::Copied => {
                let r = k.cow_recover_private_copy_split(facts(asid, WRITER, va));
                assert!(matches!(r, CowRecovery::Committed { .. }), "{r:?}");
            }
            Gone::Undone => {
                k.rollback_cow_clone_split(&undone.take().expect("once"));
                unmap(k, va);
            }
            _ => unmap(k, va),
        }
        if backing == Backing::Interior {
            unmap(k, va - PG);
            unmap(k, va + PG);
        }
        if let Some(child) = child {
            end_child(k, child);
        }
        {
            let reused = Reused::all(k);
            assert!(
                !reused.has(frame),
                "somebody else has the page that is being read"
            );
        }
        if gone == Gone::Replaced {
            map(k, va, 1);
        }
    }));
    let facts = facts(asid, PARENT, va);
    let r = k.cow_private_copy_split(facts.cow_page(), nr18);
    cow_hook::disarm();
    assert!(ran.get(), "{why}");
    assert_eq!(r, CowRecovery::RefusedOvertaken, "{why}");
    // Unmapping does not give back a frame without an object; the end of its last sharer does, and
    // in that one case nobody shared it any more. What is left is the allocation, not a hold.
    let left = usize::from(backing == Backing::Bare && gone == Gone::Undone);
    assert_eq!(
        users(&k, frame),
        left as u16,
        "{why}: free once it has been read"
    );
    assert_owned(&k, left, &[], &why);
}

/// Every way out of a private copy gives the hold on the page that was read back, once.
#[test]
fn every_ending_gives_the_page_back_once() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum End {
        Committed,
        Identity,
        Unanswered,
        Frames,
        Overtaken,
    }
    run(|| {
        let mut cases = Vec::new();
        for backing in [Backing::Object, Backing::Interior, Backing::Bare] {
            for end in [
                End::Committed,
                End::Identity,
                End::Unanswered,
                End::Frames,
                End::Overtaken,
            ] {
                cases.push((backing, end));
            }
        }
        each(cases, |(backing, end)| {
            let why = std::format!("{backing:?} {end:?}");
            let k = threads();
            let asid = asid_of(&k, PARENT);
            let (va, frame) = last_mapping(&k, backing);
            let child = clone_of(&k);
            assert_eq!(users(&k, frame), 1, "{why}");
            if end == End::Unanswered {
                cow_hook::answer_with(Some(Rc::new(|_, _, _| false)));
            }
            let mut f = facts(asid, PARENT, va);
            if end == End::Identity {
                f.cpu = CpuId(1);
            }
            let (other, reads) = (k.clone(), Rc::new(Cell::new(0)));
            let (seen, taken) = (reads.clone(), Rc::new(Cell::new(None)));
            let keep = taken.clone();
            cow_hook::arm(Box::new(move |step| match step {
                Copy::BeforeCopy => {
                    seen.set(users(&other, frame));
                    if end == End::Frames {
                        let mut all = Reused::all(&other);
                        keep.set(Some(core::mem::take(&mut all.1)));
                    }
                }
                Copy::BeforeInstall if end == End::Overtaken => {
                    let r = other.cow_recover_private_copy_split(facts(asid, WRITER, va));
                    assert!(matches!(r, CowRecovery::Committed { .. }), "{r:?}");
                }
                _ => {}
            }));
            let r = k.cow_private_copy_split(f.cow_page(), true);
            cow_hook::disarm();
            every_cpu_answers();
            if let Some(taken) = taken.take() {
                drop(Reused(&k, taken));
            }
            let expected = match end {
                End::Committed => matches!(r, CowRecovery::Committed { .. }),
                End::Identity => r == CowRecovery::RefusedIdentityChanged,
                End::Unanswered => r == CowRecovery::RefusedInvalidation,
                End::Frames => r == CowRecovery::RefusedAllocation,
                End::Overtaken => r == CowRecovery::RefusedOvertaken,
            };
            assert!(expected, "{why}: {r:?}");
            if !matches!(end, End::Identity | End::Unanswered) {
                assert_eq!(reads.get(), 2, "{why}: held while it is read");
            }
            // The child still maps it.
            assert_eq!(users(&k, frame), 1, "{why}: given back once");
            let bare = usize::from(backing == Backing::Bare);
            assert_owned(&k, bare, &[], &why);
            k.rollback_cow_clone_split(&child);
        });
    });
}

/// A CPU that does not answer after the install may still read the page that was replaced. It is
/// never given to anyone else, whether an object describes it or not.
#[test]
fn a_replaced_page_waits_for_every_cpu() {
    run(|| {
        for backing in [Backing::Object, Backing::Bare] {
            for answers in [true, false] {
                let why = std::format!("{backing:?} answers={answers}");
                let k = threads();
                let asid = asid_of(&k, PARENT);
                let (va, frame) = last_mapping(&k, backing);
                let child = fork_paused_by(&k, PARENT, CPU0, None, &mut |_| ())
                    .0
                    .expect("fork");
                if backing == Backing::Object {
                    relinquish(&k, cap_of(&k, va));
                }
                let other = k.clone();
                cow_hook::arm(Box::new(move |step| {
                    if step == Copy::Installed {
                        // The last other user of the frame, before anyone has been asked.
                        end_child(&other, child);
                        assert!(
                            !Reused::all(&other).has(frame),
                            "another CPU can still read it"
                        );
                        cow_hook::answer_with(Some(Rc::new(move |_, _, _| answers)));
                    }
                }));
                let r = k.cow_recover_private_copy_split(facts(asid, PARENT, va));
                cow_hook::disarm();
                every_cpu_answers();
                assert_eq!(
                    matches!(r, CowRecovery::Committed { .. }),
                    answers,
                    "{why}: {r:?}"
                );
                assert_eq!(users(&k, frame), u16::from(!answers), "{why}");
            }
        }
    });
}

/// Borrowed boot memory is not the allocator's: there is nothing to hold and nothing to give back.
#[test]
fn borrowed_memory_is_copied_without_a_hold() {
    run(|| {
        let k = threads();
        let asid = asid_of(&k, PARENT);
        let borrowed = PhysAddr(0x7000_1000);
        k.with(|s| {
            s.with_memory_state_mut(|m| {
                KernelState::create_memory_object_slot_locked(
                    m,
                    PhysAddr(0x7000_0000),
                    3 * PG,
                    super::MemoryObjectKind::InitramfsFileSlice {
                        initrd_offset: 0,
                        file_len: 3 * PG as u64,
                    },
                    64,
                )
            })
            .expect("slice");
            s.map_user_page_in_asid_raw(
                asid,
                VirtAddr(AT as u64),
                Mapping {
                    phys: borrowed,
                    flags: PageFlags::USER_RW,
                },
            )
            .expect("map");
        });
        let child = clone_of(&k);
        let r = k.cow_recover_private_copy_split(facts(asid, PARENT, AT));
        assert!(matches!(r, CowRecovery::Committed { .. }), "{r:?}");
        assert_eq!(users(&k, borrowed), 0);
        k.rollback_cow_clone_split(&child);
        assert_owned(&k, 0, &[], "borrowed");
    });
}

// ── D1. When an ordinary capability is inherited ─────────────────────────────────────────────

/// The ABI text about the inheritance of a capability says what the next two tests observe.
#[test]
fn the_abi_says_when_a_capability_is_inherited() {
    const ABI: &str = include_str!("../../../../doc/SYSCALL_ABI.md");
    let abi: std::string::String = ABI.split_whitespace().collect::<Vec<_>>().join(" ");
    for text in [
        "Each is inherited when its turn comes; there is no single moment for all of them.",
        "*before* its turn: the child does not get it, and the fork does not fail because of it.",
        "*after* its turn: the child has a capability of its own and keeps it",
        "A release that runs at the same time as the fork can fall on either side.",
        "cannot be given to the child, for want of room for example, fails the fork",
    ] {
        assert!(abi.contains(text), "`{text}`");
    }
    assert!(!abi.contains("gives up while the fork runs is not inherited"));
}

/// NR 22 by another thread at every step of a fork, for a capability that is the last user of its
/// object and for one whose object is still mapped. Before the fork takes it the child gets
/// nothing; afterwards it has a capability of its own, and the parent's release does not touch it.
#[test]
fn a_released_capability_is_inherited_only_if_the_fork_had_taken_it() {
    run(|| {
        for mapped in [true, false] {
            for at in [
                Step::Cloned,
                Step::BeforeCapSnapshot,
                Step::AfterCapSnapshot,
                Step::BeforePublish,
                Step::AfterPublish,
            ] {
                let why = std::format!("mapped={mapped} {at:?}");
                let k = threads();
                let cap = cap_of(&k, P);
                let id = named_by(&k, PARENT)[&cap];
                if !mapped {
                    unmap(&k, P);
                }
                let mut released = false;
                let (r, _, _) = fork_paused_by(&k, PARENT, CPU0, None, &mut |step| {
                    if step == at && !released {
                        released = true;
                        relinquish(&k, cap);
                    }
                });
                let child = r.expect("a release does not refuse the fork");
                let has = named_by(&k, child).values().any(|o| *o == id);
                let taken = matches!(at, Step::BeforePublish | Step::AfterPublish);
                assert_eq!(has, taken, "{why}");
                assert!(!named_by(&k, PARENT).contains_key(&cap), "{why}");
                assert_eq!(objects(&k).contains_key(&id), taken || mapped, "{why}");
                assert_owned(&k, 0, &[], &why);
                end_child(&k, child);
                assert_eq!(objects(&k).contains_key(&id), mapped, "{why}");
                assert_owned(&k, 0, &[], &why);
            }
        }
    });
}

/// A delegation that fails while the parent still has the capability fails the fork, and nothing
/// of it is left. A release at the same time does not hide that.
#[test]
fn a_delegation_that_fails_for_another_reason_still_fails_the_fork() {
    run(|| {
        for n in 1..=3 {
            let k = threads();
            let before = owned(&k);
            let (r, _, _) =
                fork_paused_by(&k, PARENT, CPU0, Some(Fault::Delegation(n)), &mut |_| ());
            assert_eq!(r, Err(KernelError::CapabilityFull));
            assert_eq!(owned(&k), before);
            assert_owned(&k, 0, &[], "unwound");
        }
    });
}
