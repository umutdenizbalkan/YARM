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
use super::fork_exclusion_tests::{Step, fork_paused_by};
use super::{CowRecovery, KernelError, PageFaultFacts, PreMutationSettlement};
use crate::kernel::scheduler::CpuId;
use crate::kernel::syscall::vm_txn::{VM_ANON_F_FORK_EXCLUDED, VM_ANON_F_OBJECT};
use crate::kernel::task::{TaskClass, ThreadGroupId};
use crate::kernel::vm::{Asid, ForkPolicy, PAGE_SIZE, PageFlags, PhysAddr, VirtAddr};
extern crate std;
use core::cell::{Cell, RefCell};
use std::boxed::Box;
use std::collections::{BTreeMap, BTreeSet};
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
