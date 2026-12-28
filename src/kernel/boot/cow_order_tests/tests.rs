// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VM-COW-ORDER1 — private pages stay correct through a store fault and an overlapping fork.
//!
//! Every schedule is forced on the production code: the fork transaction stops between its steps
//! (`fork_exclusion_tests::fork_paused_by`), the private copy stops where it holds no lock
//! ([`cow_hook`]). What the hosted build does not have is a second CPU with a TLB, so [`Tlb`]
//! models that one thing: which CPU may still write a page through a translation from before a
//! fork. An invalidation request that names the CPU takes the entry away, and nothing else does.
//!
//! The hosted build keeps user bytes per (address space, frame). Two spaces that share a frame do
//! not see each other's bytes, so isolation is asserted on frames ([`assert_isolated`]).

use super::clock_copyout_tests::{
    K, asid_of, assert_private, assert_reconciled, assert_shared, bytes_in, clone_of, cow,
    fault_facts, load, map, map_read_only, old, owned, page, run, store, unmap, world,
};
use super::cow_hook::{self, Step as Copy};
use super::fork_exclusion_tests::{Fault, Step, fork_paused_by};
use super::{CowRecovery, KernelError, PageFaultFacts, PreMutationSettlement};
use crate::kernel::scheduler::CpuId;
use crate::kernel::syscall::vm_txn::{VM_ANON_F_FORK_EXCLUDED, VM_ANON_F_OBJECT};
use crate::kernel::task::{TaskClass, ThreadGroupId};
use crate::kernel::vm::{Asid, PAGE_SIZE, PhysAddr, VirtAddr};
extern crate std;
use core::cell::{Cell, RefCell};
use core::sync::atomic::Ordering::SeqCst;
use std::boxed::Box;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::vec::Vec;

const PG: usize = PAGE_SIZE;
const P: usize = 0x60_0000;
/// The parent's first thread, which takes the faults, and two more of its threads.
const PARENT: u64 = 0;
const FORKER: u64 = 5;
const WRITER: u64 = 6;
const CPU0: CpuId = CpuId(0);
const CPU1: CpuId = CpuId(1);
const CPU2: CpuId = CpuId(2);

/// Another thread of the parent process. It runs nowhere yet.
fn thread(k: &K, tid: u64) {
    let asid = asid_of(k, PARENT);
    k.with(|s| {
        s.register_task_with_class_in_process(tid, TaskClass::App, PARENT)
            .expect("thread");
        s.bind_task_asid(tid, asid).expect("bind");
        s.with_tcbs_mut(|tcbs| {
            for tcb in tcbs.iter_mut().flatten().filter(|t| t.tid.0 == tid) {
                tcb.thread_group_id = ThreadGroupId(PARENT);
            }
        });
    });
}

fn run_on(k: &K, tid: u64, cpu: CpuId) {
    k.with(|s| {
        s.bring_up_cpu(cpu).expect("online");
        s.enqueue_on_cpu(cpu, tid).expect("enqueue");
        assert_eq!(s.dispatch_next_on_cpu(cpu), Some(tid));
    });
}

/// Translations from before a fork: (CPU, page) → the frame that CPU can still write.
#[derive(Default)]
struct Tlb {
    writable: RefCell<BTreeMap<(u8, usize), PhysAddr>>,
    /// CPUs that do not answer.
    silent: Cell<u64>,
    /// Every request: (targets, page).
    asked: RefCell<Vec<(u64, usize)>>,
}

impl Tlb {
    fn new() -> Rc<Self> {
        let tlb = Rc::new(Self::default());
        let answering = tlb.clone();
        cow_hook::answer_with(Some(Rc::new(move |targets, _asid, va| {
            answering.asked.borrow_mut().push((targets, va as usize));
            let done = targets & !answering.silent.get();
            answering
                .writable
                .borrow_mut()
                .retain(|(cpu, page), _| *page != va as usize || done & (1 << *cpu) == 0);
            done == targets
        })));
        tlb
    }
    /// `cpu` has written `va` before and so holds its translation.
    fn holds(&self, k: &K, cpu: CpuId, va: usize) {
        let m = page(k, PARENT, va).expect("mapped");
        assert!(m.flags.write);
        self.writable.borrow_mut().insert((cpu.0, va), m.phys);
    }
    fn asked(&self) -> usize {
        self.asked.borrow().len()
    }
    /// A user store by the thread `tid` on `cpu`: through its old translation if it still has one,
    /// or as the page tables are now, taking the fault they cause.
    fn store(&self, k: &K, tid: u64, cpu: CpuId, va: usize, byte: u8) {
        let at = va & !(PG - 1);
        let asid = asid_of(k, PARENT);
        if let Some(frame) = self.writable.borrow().get(&(cpu.0, at)) {
            let to = (asid.0, frame.0 + (va - at) as u64);
            k.with_memory_split_mut(|m| m.user_memory.insert(to, byte));
            return;
        }
        for _ in 0..4 {
            if page(k, PARENT, at).expect("mapped").flags.write {
                return store(k, asid, va, &[byte]);
            }
            let r = fault(k, tid, cpu, at);
            assert!(
                matches!(r, CowRecovery::Committed { .. })
                    || matches!(
                        r.pre_mutation_settlement(),
                        Some(PreMutationSettlement::RetryInstruction)
                    ),
                "{r:?}"
            );
        }
        panic!("the store never completed");
    }
}

fn facts(k: &K, tid: u64, cpu: CpuId, va: usize) -> PageFaultFacts {
    PageFaultFacts {
        cpu,
        tid,
        page: VirtAddr(va as u64),
        ..fault_facts(k)
    }
}

/// The fault route's private copy for `tid`, which runs on `cpu`.
fn fault(k: &K, tid: u64, cpu: CpuId, va: usize) -> CowRecovery {
    k.cow_recover_private_copy_split(facts(k, tid, cpu, va))
}

/// The same, with `act` run at the first `at`.
fn fault_with(k: &K, va: usize, at: Copy, act: impl FnOnce(&K) + 'static) -> CowRecovery {
    let (inner, act) = (k.clone(), Cell::new(Some(act)));
    let ran = Rc::new(Cell::new(false));
    let mark = ran.clone();
    cow_hook::arm(Box::new(move |step| {
        if step == at
            && let Some(act) = act.take()
        {
            act(&inner);
            mark.set(true);
        }
    }));
    let r = fault(k, PARENT, CPU0, va);
    cow_hook::disarm();
    assert!(ran.get(), "{at:?} was not reached: {r:?}");
    r
}

/// The whole of the isolation rule: a frame one user space can write is mapped nowhere else, and
/// a writable page is not marked copy-on-write.
fn assert_isolated(k: &K, why: &str) {
    let mut users: BTreeMap<u64, Vec<(u16, u64, bool)>> = BTreeMap::new();
    k.with(|s| {
        s.with_user_spaces(|v| {
            for (asid, space) in (0..=u16::MAX).filter_map(|a| Some((a, v.get(Asid(a))?))) {
                for (va, m, pages) in (0..).map_while(|i| space.run_at(i)) {
                    for i in 0..pages as u64 {
                        let off = i * PG as u64;
                        users.entry(m.phys.0 + off).or_default().push((
                            asid,
                            va.0 + off,
                            m.flags.write,
                        ));
                    }
                }
            }
        });
        for (frame, users) in &users {
            if users.iter().any(|u| u.2) {
                assert_eq!(
                    users.len(),
                    1,
                    "{why}: frame {frame:#x} is writable and shared: {users:x?}"
                );
                let (asid, va, _) = users[0];
                assert!(
                    !s.is_cow_page(Asid(asid), VirtAddr(va)),
                    "{why}: {va:#x} is writable and marked"
                );
            }
        }
    });
}

/// The parent's flags for a page and whether it is marked.
fn state(k: &K, va: usize) -> Option<(PhysAddr, bool, bool)> {
    page(k, PARENT, va).map(|m| (m.phys, m.flags.write, cow(k, PARENT, va)))
}

// ── A. A store fault and a sibling's last write ──────────────────────────────────────────────

/// THE schedule of concern A, with its three CPUs. A thread on CPU 2 forks and has protected the
/// page, but has told no CPU. A thread on CPU 0 faults on it and copies it. A thread on CPU 1
/// still has its old writable translation and stores through it after the copy.
#[test]
fn a_store_through_an_old_translation_is_in_the_private_copy() {
    run(|| {
        for at in [Copy::BeforeCopy, Copy::BeforeInstall, Copy::Installed] {
            let k = world();
            for tid in [FORKER, WRITER] {
                thread(&k, tid);
            }
            let frame = page(&k, PARENT, P).expect("mapped").phys;
            let tlb = Tlb::new();
            run_on(&k, WRITER, CPU1);
            run_on(&k, FORKER, CPU2);
            tlb.holds(&k, CPU1, P);
            let (child, steps, _) = fork_paused_by(&k, FORKER, CPU2, None, &mut |step| {
                if step != Step::Cloned {
                    return;
                }
                assert_eq!(assert_shared(&k, PARENT, P), frame);
                let writer = tlb.clone();
                let r = fault_with(&k, P, at, move |k| {
                    writer.store(k, WRITER, CPU1, P + 100, 0x5A);
                });
                assert!(matches!(
                    r,
                    CowRecovery::Committed { .. } | CowRecovery::RefusedOvertaken
                ));
                tlb.store(&k, PARENT, CPU0, P + 8, 0x3C);
                assert_eq!(
                    load(&k, PARENT, P + 100, 1),
                    [0x5A],
                    "{at:?}: the sibling's completed store was lost"
                );
                assert_eq!(load(&k, PARENT, P + 8, 1), [0x3C]);
            });
            let child = child.expect("the fork commits");
            assert!(steps.contains(&Step::AfterPublish));
            assert_eq!(assert_shared(&k, child, P), frame);
            assert_eq!(load(&k, child, P + 100, 1), [old(P + 100)]);
            assert_eq!(load(&k, child, P + 8, 1), [old(P + 8)]);
            assert_private(&k, PARENT, P, frame);
            assert!(tlb.writable.borrow().is_empty());
            assert_isolated(&k, "after");
            assert_reconciled(&k, &[]);
        }
    });
}

/// The copy is older than a second write-protection: a failed fork gave the page back, a sibling
/// stored to it, and another fork protected it again. Every field of the mapping is as it was.
#[test]
fn a_fault_does_not_install_a_copy_older_than_a_second_protection() {
    run(|| {
        for at in [Copy::BeforeCopy, Copy::BeforeInstall] {
            let k = world();
            let first = clone_of(&k);
            let was = page(&k, PARENT, P);
            let second = Rc::new(Cell::new(None));
            let slot = second.clone();
            let r = fault_with(&k, P, at, move |k| {
                k.rollback_cow_clone_split(&first);
                store(k, asid_of(k, PARENT), P + 100, &[0x11; 4]);
                slot.set(Some(clone_of(k).child_asid));
                assert_eq!(page(k, PARENT, P), was, "nothing in the mapping tells");
            });
            Tlb::default().store(&k, PARENT, CPU0, P + 8, 0x3C);
            assert_eq!(
                load(&k, PARENT, P + 100, 4),
                [0x11; 4],
                "{at:?}: an older copy replaced the page ({r:?})"
            );
            let child = second.get().expect("cloned");
            assert_eq!(bytes_in(&k, child, P + 100, 4), [0x11; 4]);
            assert_eq!(bytes_in(&k, child, P + 8, 1), [old(P + 8)]);
            assert_isolated(&k, "after");
            assert_reconciled(&k, &[]);
        }
    });
}

/// What the invalidation before the copy costs, and when it is asked for. The page in question is
/// always shared, and a sibling always runs on CPU 1.
#[test]
fn only_a_fault_during_a_fork_asks_before_it_copies() {
    run(|| {
        let k = world();
        thread(&k, WRITER);
        run_on(&k, WRITER, CPU1);
        let tlb = Tlb::new();
        let requests = |va: usize| {
            let before = tlb.asked();
            assert!(matches!(
                fault(&k, PARENT, CPU0, va),
                CowRecovery::Committed { .. }
            ));
            tlb.asked() - before
        };
        let (first, _, _) = fork_paused_by(&k, PARENT, CPU0, None, &mut |step| match step {
            Step::Cloned => assert_eq!(requests(P), 2, "the fork is pending"),
            Step::BeforeCapSnapshot => assert_eq!(requests(P + PG), 1, "every CPU has answered"),
            _ => {}
        });
        first.expect("fork");
        assert_eq!(
            requests(P - PG),
            1,
            "an ordinary fault asks after the copy only"
        );
        // Another process's fork is not this one's business.
        let other = k.with(|s| s.create_user_address_space().expect("space").0);
        let token = k.clone_address_space_cow_split(other, 9).expect("clone");
        k.with(|s| s.with_user_spaces_mut(|v| v.get_mut(other).expect("other").note_fork(true)));
        assert_eq!(
            requests(P + 2 * PG),
            1,
            "a fork of another space is pending"
        );
        k.rollback_cow_clone_split(&token);
    });
}

/// A CPU does not answer. Before the copy, the fault is refused with nothing changed; after the
/// install, the old page is held. Both end in the established fail-closed settlement, and neither
/// gives a frame back early.
#[test]
fn an_unanswered_invalidation_fails_closed_at_each_side_of_the_copy() {
    run(|| {
        for after in [false, true] {
            let k = world();
            thread(&k, WRITER);
            run_on(&k, WRITER, CPU1);
            let tlb = Tlb::new();
            tlb.holds(&k, CPU1, P);
            let token = clone_of(&k);
            let frame = assert_shared(&k, PARENT, P);
            let before = owned(&k);
            let r = if after {
                let tlb = tlb.clone();
                fault_with(&k, P, Copy::Installed, move |_| tlb.silent.set(1 << 1))
            } else {
                tlb.silent.set(1 << 1);
                fault(&k, PARENT, CPU0, P)
            };
            if after {
                assert!(matches!(r, CowRecovery::FailedClosedInvalidation { .. }));
                assert_private(&k, PARENT, P, frame);
                assert_eq!(owned(&k), before.plus(1));
                assert_reconciled(&k, &[(frame, 1)]);
            } else {
                assert_eq!(r, CowRecovery::RefusedInvalidation);
                assert!(matches!(
                    r.pre_mutation_settlement(),
                    Some(PreMutationSettlement::ResourceFailure(
                        KernelError::WouldBlock
                    ))
                ));
                assert_eq!(assert_shared(&k, PARENT, P), frame);
                assert_eq!(owned(&k), before);
                assert_reconciled(&k, &[]);
                // Nothing was lost: with the CPU answering again the store completes.
                tlb.silent.set(0);
                tlb.store(&k, WRITER, CPU1, P + 100, 0x5A);
                tlb.store(&k, PARENT, CPU0, P + 8, 0x3C);
                assert_eq!(load(&k, PARENT, P + 8, 1), [0x3C]);
            }
            assert_eq!(bytes_in(&k, token.child_asid, P + 8, 1), [old(P + 8)]);
            assert_isolated(&k, "after");
        }
    });
}

/// No frame for the copy while a fork is pending: nothing changes, and the store completes once
/// there is one.
#[test]
fn a_failed_allocation_during_a_fork_changes_nothing() {
    run(|| {
        let k = world();
        let token = clone_of(&k);
        let frame = assert_shared(&k, PARENT, P);
        let before = owned(&k);
        let taken: Vec<_> =
            core::iter::from_fn(|| k.with(|s| s.alloc_user_data_frame().ok())).collect();
        assert_eq!(fault(&k, PARENT, CPU0, P), CowRecovery::RefusedAllocation);
        assert_eq!(assert_shared(&k, PARENT, P), frame);
        k.with_memory_split_mut(|m| {
            for f in taken {
                super::kernel_mut(&mut m.frame_allocator)
                    .free_frame(f)
                    .expect("held");
            }
        });
        assert_eq!(owned(&k), before);
        Tlb::default().store(&k, PARENT, CPU0, P + 8, 0x3C);
        assert_private(&k, PARENT, P, frame);
        assert_eq!(bytes_in(&k, token.child_asid, P + 8, 1), [old(P + 8)]);
        assert_reconciled(&k, &[]);
    });
}

/// A completed plan speaks for one fork of one life of an address space: not for a later fork,
/// and not for the space that has the number now.
#[test]
fn a_completed_plan_does_not_speak_for_another_fork_or_another_space() {
    run(|| {
        let k = world();
        let asid = asid_of(&k, PARENT);
        let pending = |asid| {
            k.with(|s| {
                s.with_user_spaces(|v| v.get(asid).expect("space").fork_protection_pending())
            })
        };
        assert!(!pending(asid));
        let first = clone_of(&k);
        assert!(pending(asid));
        Tlb::default().store(&k, PARENT, CPU0, P, 1);
        let second = clone_of(&k);
        assert!(k.complete_cow_write_protect_shootdown_split(CPU0, &first.shootdown));
        assert!(pending(asid), "the second fork's CPUs have not been told");
        assert!(k.complete_cow_write_protect_shootdown_split(CPU0, &first.restoration_shootdown()));
        assert!(pending(asid), "a restoration says nothing about protection");
        let mut stale = second.shootdown.clone();
        let (incarnation, fork) = stale.fork.expect("owed");
        stale.fork = Some((incarnation + 1, fork));
        assert!(k.complete_cow_write_protect_shootdown_split(CPU0, &stale));
        assert!(pending(asid), "that was another life of the space");
        assert!(k.complete_cow_write_protect_shootdown_split(CPU0, &second.shootdown));
        assert!(!pending(asid));
    });
}

// ── B. One fork fails while another needs the same protection ────────────────────────────────

/// Every point of fork A at which another thread of the same process can fork, and every way A can
/// still end after it.
fn overlaps() -> Vec<(Step, Option<Fault>)> {
    let mut all = Vec::new();
    for at in [
        Step::Cloned,
        Step::BeforeCapSnapshot,
        Step::AfterCapSnapshot,
        Step::BeforePublish,
        Step::AfterPublish,
    ] {
        for fault in [
            None,
            Some(Fault::Shootdown),
            Some(Fault::Publish),
            Some(Fault::Enqueue),
        ] {
            let reached = match fault {
                Some(Fault::Shootdown) => at == Step::Cloned,
                Some(Fault::Publish) => at != Step::AfterPublish,
                _ => true,
            };
            if reached {
                all.push((at, fault));
            }
        }
    }
    all
}

/// THE schedule of concern B. Two threads of one process are both let into the fork transaction.
/// B's child is live; A fails late. What B's child shares must stay protected.
#[test]
fn a_forks_child_stays_private_when_an_overlapping_fork_fails() {
    run(|| {
        for (at, fault) in overlaps() {
            let k = world();
            thread(&k, FORKER);
            let frame = page(&k, PARENT, P).expect("mapped").phys;
            let _answers = Tlb::new();
            run_on(&k, FORKER, CPU2);
            let mut b = None;
            let (a, _, _) = fork_paused_by(&k, FORKER, CPU2, fault, &mut |step| {
                if step == at {
                    let (r, _, _) = fork_paused_by(&k, PARENT, CPU0, None, &mut |_| ());
                    b = Some(r.expect("B is let in and commits while A is pending"));
                }
            });
            let why = std::format!("B at {at:?}, A ends {fault:?}");
            assert_eq!(a.is_err(), fault.is_some(), "{why}: {a:?}");
            let b = b.expect("B ran");
            assert_isolated(&k, &why);
            assert_eq!(assert_shared(&k, b, P), frame);
            assert_eq!(assert_shared(&k, PARENT, P), frame, "{why}");
            Tlb::default().store(&k, PARENT, CPU0, P + 8, 0x3C);
            assert_private(&k, PARENT, P, frame);
            for child in [Some(b), a.ok()].into_iter().flatten() {
                assert_eq!(page(&k, child, P).map(|m| m.phys), Some(frame));
                assert_eq!(load(&k, child, P + 8, 1), [old(P + 8)], "{why}");
            }
            // And a fork after all of it.
            let (c, _, _) = fork_paused_by(&k, PARENT, CPU0, None, &mut |_| ());
            let c = c.expect("a later fork");
            assert_eq!(load(&k, c, P + 8, 1), [0x3C]);
            assert_isolated(&k, &why);
            assert_reconciled(&k, &[]);
        }
    });
}

/// B shares pages that A has protected but not yet told the other CPUs about. B's child may not
/// become runnable while a CPU can still write them.
#[test]
fn a_child_is_not_published_while_a_page_it_inherits_can_be_written() {
    run(|| {
        for silent in [false, true] {
            let k = world();
            for tid in [FORKER, WRITER] {
                thread(&k, tid);
            }
            let tlb = Tlb::new();
            run_on(&k, WRITER, CPU1);
            run_on(&k, FORKER, CPU2);
            for va in [P - PG, P, P + PG] {
                tlb.holds(&k, CPU1, va);
            }
            let (a, _, _) = fork_paused_by(&k, FORKER, CPU2, None, &mut |step| {
                if step != Step::Cloned {
                    return;
                }
                tlb.silent.set(if silent { 1 << 1 } else { 0 });
                let mut published = false;
                let (b, _, _) = fork_paused_by(&k, PARENT, CPU0, None, &mut |step| {
                    if step == Step::AfterPublish {
                        published = true;
                        assert!(
                            tlb.writable.borrow().is_empty(),
                            "B's child is published and CPU 1 can still write its pages"
                        );
                    }
                });
                tlb.silent.set(0);
                assert_eq!(b.is_ok(), !silent, "{b:?}");
                if silent {
                    assert_eq!(b, Err(KernelError::WouldBlock));
                    assert!(!published);
                }
            });
            a.expect("A is not harmed");
            assert!(tlb.writable.borrow().is_empty());
            assert_isolated(&k, "after");
            assert_reconciled(&k, &[]);
        }
    });
}

/// While A is pending a sibling changes what is mapped at a page A protected, and in half of the
/// cases another fork then shares the new page. A's rollback owns neither.
#[test]
fn a_rollback_leaves_a_page_that_is_no_longer_the_forks_alone() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Now {
        PrivateCopy,
        Hole,
        ReadOnly,
        Fresh,
        Excluded,
    }
    run(|| {
        for now in [
            Now::PrivateCopy,
            Now::Hole,
            Now::ReadOnly,
            Now::Fresh,
            Now::Excluded,
        ] {
            for shared_again in [false, true] {
                let k = world();
                let neighbours = [P - PG, P + PG].map(|va| state(&k, va));
                let a = clone_of(&k);
                match now {
                    Now::PrivateCopy => {
                        Tlb::default().store(&k, PARENT, CPU0, P + 8, 0x3C);
                    }
                    Now::Hole => unmap(&k, P),
                    Now::ReadOnly => {
                        unmap(&k, P);
                        map_read_only(&k, P);
                    }
                    Now::Fresh => {
                        unmap(&k, P);
                        map(&k, P, VM_ANON_F_OBJECT);
                    }
                    Now::Excluded => {
                        unmap(&k, P);
                        map(&k, P, VM_ANON_F_OBJECT | VM_ANON_F_FORK_EXCLUDED);
                    }
                }
                let b = shared_again.then(|| clone_of(&k));
                let before = state(&k, P);
                k.rollback_cow_clone_split(&a);
                let why = std::format!("{now:?}, shared again: {shared_again}");
                assert_eq!(state(&k, P), before, "{why}: the page is not A's");
                assert_isolated(&k, &why);
                if let Some(b) = b {
                    for va in [P - PG, P + PG] {
                        assert_shared(&k, PARENT, va);
                    }
                    k.rollback_cow_clone_split(&b);
                    assert_isolated(&k, &why);
                } else {
                    assert_eq!(
                        [P - PG, P + PG].map(|va| state(&k, va)),
                        neighbours,
                        "{why}"
                    );
                }
                assert_reconciled(&k, &[]);
            }
        }
    });
}

/// Two forks that both fail, in either order. Last in, first out gives every page back exactly as
/// it was. In the other order the first to fail may not give back what the second still shares;
/// those pages stay copy-on-write, and a store makes them the parent's again.
#[test]
fn two_failed_forks_leave_no_child_and_no_wrong_permission() {
    run(|| {
        for last_first in [true, false] {
            let k = world();
            let was: Vec<_> = (0..4).map(|n| state(&k, P - PG + n * PG)).collect();
            let before = owned(&k);
            let a = clone_of(&k);
            Tlb::default().store(&k, PARENT, CPU0, P + 8, 0x3C);
            let private = state(&k, P);
            let b = clone_of(&k);
            let (first, second) = if last_first { (&b, &a) } else { (&a, &b) };
            k.rollback_cow_clone_split(first);
            assert_isolated(&k, "one undone");
            k.rollback_cow_clone_split(second);
            assert_isolated(&k, "both undone");
            assert_eq!(state(&k, P), private, "the private copy survives both");
            for (n, was) in was.iter().enumerate().filter(|(n, _)| *n != 1) {
                let va = P - PG + n * PG;
                if last_first {
                    assert_eq!(state(&k, va), *was);
                } else {
                    let frame = assert_shared(&k, PARENT, va);
                    assert_eq!(Some(frame), was.map(|w| w.0));
                    Tlb::default().store(&k, PARENT, CPU0, va + 8, 0x3C);
                    assert_private(&k, PARENT, va, frame);
                }
            }
            assert_eq!(load(&k, PARENT, P + 8, 1), [0x3C]);
            let kept = if last_first { 0 } else { 3 };
            assert_eq!(owned(&k), before.plus(1 + kept));
            assert_reconciled(&k, &[]);
            // Twice is once.
            let state_now = (0..4)
                .map(|n| state(&k, P - PG + n * PG))
                .collect::<Vec<_>>();
            k.rollback_cow_clone_split(&a);
            assert_eq!(
                state_now,
                (0..4)
                    .map(|n| state(&k, P - PG + n * PG))
                    .collect::<Vec<_>>()
            );
        }
    });
}

/// NR 13 maps a read-only page where a shared page was unmapped. The old page's mark must not
/// make a store to it succeed.
#[test]
fn a_page_mapped_where_a_shared_one_was_is_not_copy_on_write() {
    use crate::kernel::syscall::Syscall;
    use crate::kernel::trapframe::TrapFrame;
    run(|| {
        for mode in [0, VM_ANON_F_OBJECT] {
            let k = world();
            let _child = clone_of(&k);
            unmap(&k, P);
            let mut f = TrapFrame::new(Syscall::VmAnonMap as usize, [0, P, PG, 0x1, mode, 0]);
            crate::kernel::syscall_split::try_split_vm_anon_map_into_frame(&k, CPU0, &mut f)
                .expect("served")
                .expect("mapped");
            assert_eq!(f.error_code(), None);
            let (frame, write, marked) = state(&k, P).expect("mapped");
            assert!(!write && !marked, "the mark belonged to the page before");
            assert_eq!(fault(&k, PARENT, CPU0, P), CowRecovery::RefusedNotCowMarked);
            assert_eq!(state(&k, P), Some((frame, false, false)));
        }
    });
}

/// A fork takes the page away from a copy in progress. The copy gives its capability back, and the
/// fork has already listed it: it goes on without it, and the child has only what the parent has.
#[test]
fn a_fork_goes_on_when_a_copy_it_overtook_gives_its_capability_back() {
    run(|| {
        let k = world();
        thread(&k, WRITER);
        run_on(&k, WRITER, CPU1);
        every_cpu_answers();
        drop(clone_of(&k));
        // A private page, for the fork to protect: that is what overtakes every copy in progress.
        let private = fault(&k, PARENT, CPU0, P + PG);
        assert!(matches!(private, CowRecovery::Committed { .. }));
        let shared: &crate::runtime::SharedKernel = &k;
        let listed = || {
            shared
                .snapshot_inheritable_caps_split(PARENT)
                .expect("caps")
        };
        let before = listed().len();
        let (copied, wait_copied) = std::sync::mpsc::channel();
        let (go_on, wait_go_on) = std::sync::mpsc::channel::<()>();
        let child = std::thread::scope(|scope| {
            let store = scope.spawn(move || {
                every_cpu_answers();
                cow_hook::arm(Box::new(move |step| {
                    if step == Copy::BeforeInstall {
                        copied.send(()).expect("the fork waits");
                        wait_go_on.recv().expect("the fork goes on");
                    }
                }));
                shared.cow_recover_private_copy_split(facts_of(asid_in(shared), WRITER, CPU1))
            });
            wait_copied.recv().expect("a copy in hand");
            let mut store = Some(store);
            let (r, _, _) = fork_paused_by(shared, PARENT, CPU0, None, &mut |step| {
                if step == Step::AfterCapSnapshot
                    && let Some(store) = store.take()
                {
                    assert_eq!(
                        listed().len(),
                        before + 1,
                        "the copy's capability is listed"
                    );
                    go_on.send(()).expect("the store waits");
                    let r = store.join().expect("store");
                    assert_eq!(r, CowRecovery::RefusedOvertaken);
                    assert_eq!(listed().len(), before, "and gone");
                }
            });
            r.expect("the fork is not refused for it")
        });
        assert_eq!(
            shared
                .snapshot_inheritable_caps_split(child)
                .expect("caps")
                .len(),
            before
        );
        assert_isolated(&k, "after the fork");
        assert_reconciled(&k, &[]);
    });
}

/// The same, later: the reference is taken at rank 6, after the child's slot was filled at rank 4.
/// An object that has gone in between is not inherited. Only a fork asks.
#[test]
fn a_fork_takes_no_reference_to_an_object_that_is_gone() {
    run(|| {
        let k = world();
        let commit = |id, fork| {
            k.with_memory_split_mut(|memory| {
                crate::kernel::boot::KernelState::commit_delegated_memory_ref_locked(
                    memory,
                    crate::kernel::capabilities::CapObject::MemoryObject { id },
                    fork,
                )
            })
        };
        assert!(commit(u64::MAX, true), "taken out again");
        assert!(!commit(u64::MAX, false), "as before");
    });
}

/// What a thread did, in the order in which it happened: each entry is made at the step itself.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Did {
    /// The fork that will fail has cloned the parent.
    FailingCloned,
    /// It is about to fail: from here on it unwinds.
    FailingUnwinds,
    KeeperCloned,
    KeeperPublished,
    /// The writer's copy has found its page shared.
    CopyBegan,
    /// It is installed.
    CopyDone,
}

/// Between its clone and its unwind the failing fork met: another fork's clone or publication, and
/// a private copy that both began and was installed. Nothing before or after it counts.
fn met(did: &[Did]) -> (bool, bool) {
    let at = |what| did.iter().position(|d| *d == what);
    let (Some(from), Some(to)) = (at(Did::FailingCloned), at(Did::FailingUnwinds)) else {
        return (false, false);
    };
    let during = &did[from.min(to)..to];
    let began = during.iter().position(|d| *d == Did::CopyBegan);
    (
        during
            .iter()
            .any(|d| matches!(d, Did::KeeperCloned | Did::KeeperPublished)),
        began.is_some_and(|began| during[began..].contains(&Did::CopyDone)),
    )
}

/// How the three threads of a round run.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Pace {
    /// At once. The failing fork does not unwind before it has met the other two.
    Together(usize),
    /// One after the other, the failing fork last: nothing overlaps.
    InTurn,
}

/// One round of three real threads: two forks of the same process, one of which always fails, and
/// a store to a shared page. Returns what they did, and what the count that this test used to
/// rely on says: another fork's clone is alive or done, or a copy was made at some time.
fn round(pace: Pace) -> (Vec<Did>, bool) {
    let k = world();
    thread(&k, FORKER);
    thread(&k, WRITER);
    run_on(&k, WRITER, CPU1);
    run_on(&k, FORKER, CPU2);
    every_cpu_answers();
    let shared: &crate::runtime::SharedKernel = &k;
    let log = &std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let did = |what| log.lock().expect("log").push(what);
    let has_met = || met(&[&log.lock().expect("log")[..], &[Did::FailingUnwinds]].concat());
    // How many of the threads that go first have ended, and whether the failing fork has.
    let (ended, over) = (
        &std::sync::atomic::AtomicUsize::new(0),
        &std::sync::atomic::AtomicBool::new(false),
    );
    let until = |done: &dyn Fn() -> bool| {
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !done() && std::time::Instant::now() < limit {
            std::thread::yield_now();
        }
    };
    let gate = &std::sync::Barrier::new(3);
    let together = pace != Pace::InTurn;
    let (count, kept, stored) = std::thread::scope(|scope| {
        let failing = scope.spawn(move || {
            let mut count = 0;
            every_cpu_answers();
            gate.wait();
            if !together {
                until(&|| ended.load(SeqCst) == 2);
            }
            let (r, _, _) =
                fork_paused_by(shared, FORKER, CPU2, Some(Fault::Publish), &mut |step| {
                    if step == Step::Cloned {
                        did(Did::FailingCloned);
                        count = shared.with_vm_user_spaces_split_mut(|v| {
                            v.get(asid_in(shared)).expect("parent").forks()
                        });
                    }
                    if step == Step::BeforePublish {
                        if let Pace::Together(n) = pace {
                            until(&|| has_met() == (true, true));
                            for _ in 0..n * 400 {
                                core::hint::spin_loop();
                            }
                        }
                        did(Did::FailingUnwinds);
                    }
                });
            over.store(true, SeqCst);
            assert!(r.is_err());
            count
        });
        let keeping = scope.spawn(move || {
            every_cpu_answers();
            gate.wait();
            if let Pace::Together(n) = pace {
                // Every other time this fork is the older one of the two.
                if n % 2 == 0 {
                    until(&|| log.lock().expect("log").contains(&Did::FailingCloned));
                }
            }
            let (r, _, _) = fork_paused_by(shared, PARENT, CPU0, None, &mut |step| match step {
                Step::Cloned => did(Did::KeeperCloned),
                Step::BeforePublish if together => {
                    until(&|| log.lock().expect("log").contains(&Did::FailingCloned));
                }
                Step::AfterPublish => did(Did::KeeperPublished),
                _ => {}
            });
            ended.fetch_add(1, SeqCst);
            r.expect("commits")
        });
        gate.wait();
        if !together {
            until(&|| ended.load(SeqCst) == 1);
        } else {
            // The page is copied once; that copy has to begin inside.
            until(&|| log.lock().expect("log").contains(&Did::FailingCloned));
        }
        let mut stored = 0;
        let began = log.clone();
        cow_hook::arm(Box::new(move |step| {
            if step == Copy::BeforeCopy {
                began.lock().expect("log").push(Did::CopyBegan);
            }
        }));
        let mut tries = 0;
        while tries < 200 || (together && !over.load(SeqCst)) {
            tries += 1;
            if let CowRecovery::Committed { .. } =
                shared.cow_recover_private_copy_split(facts_of(asid_in(shared), WRITER, CPU1))
            {
                did(Did::CopyDone);
                stored += 1;
            }
        }
        cow_hook::disarm();
        ended.fetch_add(1, SeqCst);
        (
            failing.join().expect("failing"),
            keeping.join().expect("keeping"),
            stored,
        )
    });
    assert_isolated(&k, "after the round");
    for va in [P - PG, P, P + PG] {
        assert_eq!(load(&k, kept, va + 8, 1), [old(va + 8)]);
        Tlb::default().store(&k, PARENT, CPU0, va + 8, 0x3C);
    }
    assert_isolated(&k, "after the stores");
    assert_reconciled(&k, &[]);
    (log.lock().expect("log").clone(), count > 1 || stored > 0)
}

/// Real threads: two fork the same process at once, over and over, and one of them always fails;
/// a third stores to a shared page. In every round the other fork cloned or published, and a copy
/// was made from beginning to end, before the failing one began to unwind. Afterwards no writable
/// frame is shared, and no child has a byte from after its fork.
#[test]
fn overlapping_forks_and_stores_on_real_threads() {
    run(|| {
        for n in 0..24 {
            let (did, _) = round(Pace::Together(n));
            assert_eq!(met(&did), (true, true), "round {n}: {did:?}");
        }
    });
}

/// The same three, one after the other. The old count takes this for an overlap; [`met`] does not.
#[test]
fn threads_that_take_turns_do_not_count_as_overlapping() {
    run(|| {
        let (did, old_count) = round(Pace::InTurn);
        assert!(did.contains(&Did::KeeperPublished) && did.contains(&Did::CopyDone));
        assert!(old_count, "the count this replaces is satisfied: {did:?}");
        assert_eq!(met(&did), (false, false), "{did:?}");
        // Nor does a copy that only began or only ended inside.
        use Did::*;
        assert_eq!(
            met(&[
                KeeperCloned,
                CopyBegan,
                FailingCloned,
                CopyDone,
                CopyBegan,
                FailingUnwinds
            ]),
            (false, false)
        );
        assert_eq!(
            met(&[
                FailingCloned,
                FailingUnwinds,
                KeeperCloned,
                CopyBegan,
                CopyDone
            ]),
            (false, false)
        );
    });
}

fn asid_in(k: &crate::runtime::SharedKernel) -> Asid {
    k.task_asid_option_split_read(PARENT).expect("asid")
}

fn every_cpu_answers() {
    cow_hook::answer_with(Some(Rc::new(|_, _, _| true)));
}

/// A store fault on `P`.
fn facts_of(asid: Asid, tid: u64, cpu: CpuId) -> PageFaultFacts {
    PageFaultFacts {
        cpu,
        tid,
        asid,
        page: VirtAddr(P as u64),
        access: crate::kernel::trap::FaultAccess::Write,
        mapping_present: true,
        mapping_writable: false,
        cow_marked: true,
        demand_region: false,
    }
}
