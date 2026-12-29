// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VM-COPYOUT1 — NR 18 writes its answer into copy-on-write memory, on the first call.
//!
//! Every page here is made by the production NR 13, shared by the production fork transaction and
//! written by the production clock handlers. Orderings are forced: [`cow_hook`] stops the split
//! copy-out where it holds no lock and lets "another CPU" run one production operation.
//!
//! The hosted build keeps user bytes per (address space, frame) instead of in shared frames. So
//! each check of bytes is bound to the mapping, the copy-on-write mark and the frame as well: a
//! write into the shared frame shows as an unchanged frame number, not as a changed child byte.

use super::cow_hook::{self, Step};
use super::{Bootstrap, KernelError, kernel_mut, kernel_ref};
use crate::kernel::capabilities::CapObject;
use crate::kernel::scheduler::CpuId;
use crate::kernel::syscall::fork_txn::fork_process_cow;
use crate::kernel::syscall::spawn_txn::SharedSpawnOwners;
use crate::kernel::syscall::vm_txn::{VM_ANON_F_FORK_EXCLUDED, VM_ANON_F_OBJECT};
use crate::kernel::syscall::{Syscall, SyscallError};
use crate::kernel::timekeeping::{self as tk, SourceKind, Timespec};
use crate::kernel::trapframe::TrapFrame;
use crate::kernel::vm::{Asid, ForkPolicy, Mapping, PAGE_SIZE, PageFlags, PhysAddr, VirtAddr};
use crate::runtime::SharedKernel;
extern crate std;
use core::cell::{Cell, RefCell};
use std::rc::Rc;
use std::vec::Vec;

const PG: usize = PAGE_SIZE;
const PARENT: u64 = 0;
const CPU0: CpuId = CpuId(0);
const CPU1: CpuId = CpuId(1);
/// Two pages from here are the destination; one page on each side is a neighbour.
const P: usize = 0x60_0000;
/// An address whose 16 bytes are 8 in one page and 8 in the next.
const EDGE: usize = P + PG - 8;
const REALTIME: usize = 0;
const MONOTONIC: usize = 1;
const NOW: u64 = 42_000_000_017;
const MONO: Timespec = Timespec { sec: 42, nsec: 17 };
const REAL: Timespec = Timespec {
    sec: 1_763_000_042,
    nsec: 24,
};
pub(super) type K = Rc<SharedKernel>;

pub(super) fn run(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(|| {
            let _clock = tk::CLOCK_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            counter(0);
            tk::force_source_for_test(1_000_000_000, 0, SourceKind::Hosted);
            tk::set_realtime(Timespec {
                sec: 1_763_000_000,
                nsec: 7,
            })
            .expect("realtime");
            counter(NOW);
            f();
        })
        .expect("spawn")
        .join()
        .expect("join");
}

fn counter(v: u64) {
    crate::arch::clock::HOSTED_COUNTER.store(v, core::sync::atomic::Ordering::Release);
}

/// Task 0 in its own address space, with pages `P - PG ..= P + 2 * PG` full of [`old`] bytes.
pub(super) fn world() -> K {
    let mut state = Bootstrap::init().expect("init");
    let (asid, _) = state.create_user_address_space().expect("asid");
    state.bind_task_asid(PARENT, asid).expect("bind");
    let k = Rc::new(SharedKernel::new(state));
    for page in 0..4 {
        map(&k, P + page * PG - PG, VM_ANON_F_OBJECT);
    }
    k
}

/// NR 13: one page at `va`, filled.
pub(super) fn map(k: &K, va: usize, mode: usize) {
    let mut f = TrapFrame::new(Syscall::VmAnonMap as usize, [0, va, PG, 0x3, mode, 0]);
    let r = crate::kernel::syscall_split::try_split_vm_anon_map_into_frame(k, CPU0, &mut f)
        .expect("the split route serves NR 13");
    assert!(r.is_ok() && f.error_code().is_none(), "NR 13 at {va:#x}");
    store(
        k,
        asid_of(k, PARENT),
        va,
        &(0..PG).map(|i| old(va + i)).collect::<Vec<u8>>(),
    );
}

/// The byte every address holds before anything of interest happens.
pub(super) fn old(va: usize) -> u8 {
    0x80 | ((va ^ (va >> 7)) as u8 & 0x7F)
}

pub(super) fn asid_of(k: &K, tid: u64) -> Asid {
    k.with(|s| s.task_asid(tid)).expect("asid")
}

/// A user store: only through a mapping that lets the user write.
pub(super) fn store(k: &K, asid: Asid, va: usize, bytes: &[u8]) {
    k.with(|s| s.write_user_memory_for_asid(asid, va, bytes))
        .expect("a writable page")
}

pub(super) fn load(k: &K, tid: u64, va: usize, len: usize) -> Vec<u8> {
    let asid = asid_of(k, tid);
    (0..len)
        .map(|i| {
            k.with(|s| s.read_user_memory_for_asid(asid, va + i, 1))
                .expect("readable")[0]
        })
        .collect()
}

pub(super) fn page(k: &K, tid: u64, va: usize) -> Option<Mapping> {
    let asid = asid_of(k, tid);
    k.with(|s| s.with_user_spaces(|v| v.get(asid)?.resolve(VirtAddr((va & !(PG - 1)) as u64))))
}

pub(super) fn cow(k: &K, tid: u64, va: usize) -> bool {
    let asid = asid_of(k, tid);
    k.with(|s| s.is_cow_page(asid, VirtAddr((va & !(PG - 1)) as u64)))
}

/// Shared with a fork child and waiting for a private copy.
pub(super) fn assert_shared(k: &K, tid: u64, va: usize) -> PhysAddr {
    let m = page(k, tid, va).expect("mapped");
    assert!(!m.flags.write && m.flags.user, "{va:#x} is read-only");
    assert!(cow(k, tid, va), "{va:#x} is copy-on-write");
    m.phys
}

/// The task's own page: writable, not copy-on-write, not on `was`.
pub(super) fn assert_private(k: &K, tid: u64, va: usize, was: PhysAddr) {
    let m = page(k, tid, va).expect("mapped");
    assert!(m.flags.write, "{va:#x} is writable");
    assert!(!cow(k, tid, va), "{va:#x} is no longer marked");
    assert_ne!(m.phys, was, "{va:#x} left the shared frame");
}

/// Everything around `P..P + 2 * PG` is as it was, except the 16 bytes at `at` if they are given.
fn assert_bytes(k: &K, tid: u64, at: Option<(usize, Timespec)>) {
    let got = load(k, tid, P - PG, 4 * PG);
    let mut want: Vec<u8> = (P - PG..P + 3 * PG).map(old).collect();
    if let Some((at, ts)) = at {
        want[at - (P - PG)..][..16].copy_from_slice(&ts.to_bytes());
    }
    if let Some(i) = (0..got.len()).find(|&i| got[i] != want[i]) {
        panic!(
            "task {tid}: byte {:#x} is {:#x}, not {:#x}",
            P - PG + i,
            got[i],
            want[i]
        );
    }
}

pub(super) fn fork(k: &K) -> u64 {
    fork_process_cow(
        &mut SharedSpawnOwners {
            shared: k,
            spawner_tid: Some(PARENT),
            spawner_cnode: k.task_cnode_split(PARENT),
            cpu: CPU0,
        },
        PARENT,
        None,
    )
    .expect("fork")
}

const SPLIT: bool = true;
const BROAD: bool = false;

/// ONE NR 18 by the task that is current on CPU 0.
fn nr18(k: &K, split: bool, tid: u64, clock: usize, ptr: usize) -> Result<(), SyscallError> {
    let mut f = TrapFrame::new(Syscall::ClockGetTime as usize, [clock, ptr, 0, 0, 0, 0]);
    let r = if split {
        crate::kernel::syscall::clock::clock_gettime_split(k, CPU0, tid, &mut f)
    } else {
        k.with(|s| crate::kernel::syscall::dispatch(s, &mut f))
    };
    if r.is_ok() {
        assert_eq!((f.ret0, f.ret1, f.ret2, f.error), (0, 0, 0, 0));
    }
    r
}

/// One split NR 18 by the parent with `act` run at each step. Returns the steps passed.
fn nr18_with(
    k: &K,
    ptr: usize,
    act: impl FnMut(&K, Step) + 'static,
) -> (Result<(), SyscallError>, Vec<Step>) {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let (inner, steps, mut act) = (k.clone(), seen.clone(), act);
    cow_hook::arm(std::boxed::Box::new(move |step| {
        steps.borrow_mut().push(step);
        act(&inner, step);
    }));
    let r = nr18(k, SPLIT, PARENT, MONOTONIC, ptr);
    cow_hook::disarm();
    let steps = seen.borrow().clone();
    (r, steps)
}

/// Run `act` at the first `at` only.
fn once(at: Step, mut act: impl FnMut(&K) + 'static) -> impl FnMut(&K, Step) + 'static {
    let done = Cell::new(false);
    move |k, step| {
        if step == at && !done.replace(true) {
            act(k);
        }
    }
}

/// What the system owns: live objects, occupied capability slots, free frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Owned {
    objects: usize,
    slots: usize,
    free: usize,
}

pub(super) fn owned(k: &K) -> Owned {
    k.with(|s| Owned {
        objects: s.with_memory_state(|m| m.memory_objects.iter().flatten().count()),
        slots: s.with_capability_state(|c| {
            c.cnode_spaces
                .iter()
                .flatten()
                .map(|space| kernel_ref(&space.cspace).live_cap_ids().count())
                .sum()
        }),
        free: s.with_memory_state(|m| m.frame_allocator.free_frames()),
    })
}

impl Owned {
    /// `n` capabilities more, to objects that exist.
    pub(super) fn caps(self, n: usize) -> Self {
        Self {
            slots: self.slots + n,
            ..self
        }
    }
    /// `n` private pages more: one object, one capability and one frame each.
    pub(super) fn plus(self, n: usize) -> Self {
        Self {
            objects: self.objects + n,
            slots: self.slots + n,
            free: self.free - n,
        }
    }
}

/// Every object's three counts against what exists: the capability slots that name it, the pages
/// that map it, and `held` of its pages still held for an invalidation.
pub(super) fn assert_reconciled(k: &K, held: &[(PhysAddr, u32)]) {
    k.with(|s| {
        let objects: Vec<_> =
            s.with_memory_state(|m| m.memory_objects.iter().flatten().copied().collect());
        for o in objects {
            let inside = |p: PhysAddr| p.0 >= o.phys.0 && p.0 < o.phys.0 + o.len as u64;
            let caps = s.with_capability_state(|c| {
                c.cnode_spaces
                    .iter()
                    .flatten()
                    .flat_map(|space| {
                        let c = kernel_ref(&space.cspace);
                        c.live_cap_ids()
                            .filter_map(|cap| c.get(cap).map(|held| held.object))
                            .collect::<Vec<_>>()
                    })
                    .filter(|object| {
                        matches!(object, CapObject::MemoryObject { id } | CapObject::DmaRegion { id, .. } if *id == o.id)
                    })
                    .count()
            });
            let maps = s.with_user_spaces(|v| {
                (0..=u16::MAX)
                    .map(Asid)
                    .filter_map(|a| v.get(a))
                    .flat_map(|space| (0..).map_while(|i| space.run_at(i)).collect::<Vec<_>>())
                    .flat_map(|(_, m, n)| {
                        (0..n as u64).map(move |i| PhysAddr(m.phys.0 + i * PG as u64))
                    })
                    .filter(|p| inside(*p))
                    .count()
            });
            let pins: u32 = held.iter().filter(|h| inside(h.0)).map(|h| h.1).sum();
            assert_eq!(
                (o.cap_refcount as usize, o.map_refcount as usize, o.pin_refcount),
                (caps, maps, pins),
                "object {} at {:#x}",
                o.id,
                o.phys.0
            );
        }
    });
}

// ── 1. One call ──────────────────────────────────────────────────────────────────────────────

/// The regression. Nothing in user mode touches the page between the fork and the call.
#[test]
fn one_call_into_a_page_a_fork_left_shared_succeeds() {
    run(|| {
        for split in [SPLIT, BROAD] {
            for (clock, want) in [(MONOTONIC, MONO), (REALTIME, REAL)] {
                let k = world();
                let child = fork(&k);
                let frame = assert_shared(&k, PARENT, P);
                assert_eq!(assert_shared(&k, child, P), frame, "one frame, two owners");
                let before = owned(&k);
                assert_eq!(
                    nr18(&k, split, PARENT, clock, P + 32),
                    Ok(()),
                    "split={split}"
                );
                assert_private(&k, PARENT, P, frame);
                assert_eq!(
                    assert_shared(&k, child, P),
                    frame,
                    "the child kept its view"
                );
                assert_bytes(&k, PARENT, Some((P + 32, want)));
                assert_bytes(&k, child, None);
                assert_shared(&k, PARENT, P + PG);
                assert_eq!(owned(&k), before.plus(1), "one private page, nothing else");
                assert_reconciled(&k, &[]);
                // Now it is an ordinary writable page.
                let mine = page(&k, PARENT, P);
                counter(NOW + 1_000_000_001);
                assert_eq!(nr18(&k, split, PARENT, MONOTONIC, P + 32), Ok(()));
                counter(NOW);
                assert_eq!(page(&k, PARENT, P), mine);
                assert_bytes(&k, PARENT, Some((P + 32, Timespec { sec: 43, nsec: 18 })));
                assert_eq!(owned(&k), before.plus(1));
            }
        }
    });
}

#[test]
fn a_writable_page_is_written_in_one_step() {
    run(|| {
        let k = world();
        let (before, mine) = (owned(&k), page(&k, PARENT, P));
        for ptr in [P, EDGE] {
            let (r, steps) = nr18_with(&k, ptr, |_, _| ());
            assert_eq!((r, steps), (Ok(()), std::vec![Step::BeforeWrite]));
            assert_eq!(load(&k, PARENT, ptr, 16), MONO.to_bytes());
        }
        assert_eq!((owned(&k), page(&k, PARENT, P)), (before, mine));
    });
}

/// The child is the writer; the parent keeps its page.
#[test]
fn the_child_writes_its_own_copy() {
    run(|| {
        for split in [SPLIT, BROAD] {
            let k = world();
            let child = fork(&k);
            let frame = assert_shared(&k, child, P);
            k.with(|s| {
                assert_eq!(s.block_current_on_cpu(CPU0), Some(PARENT));
                assert_eq!(s.dispatch_next_on_cpu(CPU0), Some(child));
            });
            let before = owned(&k);
            assert_eq!(
                nr18(&k, split, child, MONOTONIC, P),
                Ok(()),
                "split={split}"
            );
            assert_private(&k, child, P, frame);
            assert_eq!(assert_shared(&k, PARENT, P), frame);
            assert_bytes(&k, child, Some((P, MONO)));
            assert_bytes(&k, PARENT, None);
            assert_eq!(owned(&k), before.plus(1));
            assert_reconciled(&k, &[]);
        }
    });
}

/// Eight bytes in each of two pages, with every mix of private and shared.
#[test]
fn both_pages_of_a_straddling_answer_are_prepared() {
    run(|| {
        for split in [SPLIT, BROAD] {
            for already in [None, Some(P), Some(P + PG)] {
                let k = world();
                let child = fork(&k);
                let frames = [P, P + PG].map(|va| assert_shared(&k, PARENT, va));
                if let Some(va) = already {
                    assert_eq!(nr18(&k, split, PARENT, MONOTONIC, va + 1024), Ok(()));
                    store(
                        &k,
                        asid_of(&k, PARENT),
                        va + 1024,
                        &(0..16).map(|i| old(va + 1024 + i)).collect::<Vec<_>>(),
                    );
                }
                let before = owned(&k);
                let writable = [P, P + PG].map(|va| page(&k, PARENT, va).unwrap().flags.write);
                assert_eq!(writable, [already == Some(P), already == Some(P + PG)]);
                assert_eq!(nr18(&k, split, PARENT, MONOTONIC, EDGE), Ok(()));
                assert_private(&k, PARENT, P, frames[0]);
                assert_private(&k, PARENT, P + PG, frames[1]);
                assert_bytes(&k, PARENT, Some((EDGE, MONO)));
                assert_bytes(&k, child, None);
                assert_eq!(owned(&k), before.plus(2 - usize::from(already.is_some())));
                assert_reconciled(&k, &[]);
            }
        }
    });
}

/// The page is shared by three when the call comes, then again after it.
#[test]
fn repeated_forks_each_keep_the_view_they_were_given() {
    run(|| {
        for split in [SPLIT, BROAD] {
            let k = world();
            let (a, b) = (fork(&k), fork(&k));
            let frame = assert_shared(&k, PARENT, P);
            assert_eq!(assert_shared(&k, b, P), frame, "the mark was inherited");
            assert_eq!(nr18(&k, split, PARENT, MONOTONIC, P), Ok(()));
            assert_private(&k, PARENT, P, frame);
            let c = fork(&k);
            let second = assert_shared(&k, PARENT, P);
            assert_eq!(assert_shared(&k, c, P), second);
            counter(NOW + 5);
            assert_eq!(nr18(&k, split, PARENT, REALTIME, P + 16), Ok(()));
            counter(NOW);
            assert_private(&k, PARENT, P, second);
            assert_bytes(&k, a, None);
            assert_bytes(&k, b, None);
            assert_bytes(&k, c, Some((P, MONO)));
            assert_eq!(assert_shared(&k, a, P), frame);
            assert_eq!(assert_shared(&k, c, P), second);
            assert_reconciled(&k, &[]);
        }
    });
}

// ── 2. What stays refused ────────────────────────────────────────────────────────────────────

pub(super) fn unmap(k: &K, va: usize) {
    assert!(k.unmap_range_two_phase_from_split(CPU0, asid_of(k, PARENT), va, PG));
}

/// A page nothing may write to, at `va`.
pub(super) fn map_read_only(k: &K, va: usize) -> PhysAddr {
    let asid = asid_of(k, PARENT);
    k.with(|s| {
        let (_, cap) = s.alloc_anonymous_memory_object().expect("object");
        let ro = PageFlags {
            write: false,
            ..PageFlags::USER_RW
        };
        s.map_user_page_in_asid_with_caps(asid, cap, VirtAddr(va as u64), ro)
            .expect("map");
        s.with_user_spaces(|v| v.get(asid).unwrap().resolve(VirtAddr(va as u64)))
            .expect("mapped")
            .phys
    })
}

/// Every refusal, in the documented order of checks, with a shared page in the range. None of them
/// makes a copy, moves a page or writes a byte, not even in the half that could have been written.
#[test]
fn a_refused_call_changes_nothing() {
    run(|| {
        for split in [SPLIT, BROAD] {
            let k = world();
            unmap(&k, P + 2 * PG);
            let ro = 0x70_0000;
            // Shared, then read-only for good; then shared, then a hole.
            for va in [ro, ro + 3 * PG] {
                map(&k, va, VM_ANON_F_OBJECT);
            }
            map_read_only(&k, ro + PG);
            let child = fork(&k);
            for va in [P, P + PG, ro, ro + 3 * PG] {
                assert_shared(&k, PARENT, va);
            }
            assert!(!cow(&k, PARENT, ro + PG), "read-only, not copy-on-write");
            let before = owned(&k);
            let pages = |k: &K| [P, P + PG, ro, ro + PG, ro + 3 * PG].map(|va| page(k, PARENT, va));
            let mapped = pages(&k);
            use SyscallError as E;
            tk::reset_for_test();
            for (clock, ptr, want, why) in [
                (2, 0, E::InvalidArgs, "an unknown clock, before the pointer"),
                (MONOTONIC, 0, E::InvalidArgs, "null"),
                (MONOTONIC, P + 4, E::InvalidArgs, "misaligned"),
                (MONOTONIC, usize::MAX - 7, E::InvalidArgs, "wraps"),
                (MONOTONIC, P, E::Unavailable, "no clock, before the page"),
                (
                    MONOTONIC,
                    0x100_0000,
                    E::Unavailable,
                    "no clock, before the hole",
                ),
            ] {
                assert_eq!(nr18(&k, split, PARENT, clock, ptr), Err(want), "{why}");
            }
            counter(0);
            tk::force_source_for_test(1_000_000_000, 0, SourceKind::Hosted);
            counter(NOW);
            for (clock, ptr, want, why) in [
                (REALTIME, P, E::Unavailable, "realtime is not set"),
                (MONOTONIC, 0x100_0000, E::PageFault, "nothing is mapped"),
                (MONOTONIC, ro + PG, E::PageFault, "read-only"),
                (
                    MONOTONIC,
                    ro + PG - 8,
                    E::PageFault,
                    "shared, then read-only",
                ),
                (
                    MONOTONIC,
                    ro + 2 * PG - 8,
                    E::PageFault,
                    "read-only, then a hole",
                ),
                (
                    MONOTONIC,
                    ro + 3 * PG - 8,
                    E::PageFault,
                    "a hole, then shared",
                ),
                (
                    MONOTONIC,
                    ro + 4 * PG - 8,
                    E::PageFault,
                    "shared, then a hole",
                ),
                (
                    MONOTONIC,
                    P + 2 * PG - 8,
                    E::PageFault,
                    "shared, then unmapped",
                ),
            ] {
                assert_eq!(nr18(&k, split, PARENT, clock, ptr), Err(want), "{why}");
            }
            assert_eq!(owned(&k), before);
            assert_eq!(pages(&k), mapped);
            for tid in [PARENT, child] {
                assert_eq!(
                    load(&k, tid, P, 2 * PG),
                    (P..P + 2 * PG).map(old).collect::<Vec<_>>()
                );
                for va in [ro, ro + 3 * PG] {
                    assert_eq!(
                        load(&k, tid, va, PG),
                        (va..va + PG).map(old).collect::<Vec<_>>()
                    );
                }
            }
        }
    });
}

/// Excluded memory: its owner writes it in place, still the one frame; the child has a hole.
#[test]
fn excluded_memory_stays_the_owners_alone() {
    run(|| {
        for split in [SPLIT, BROAD] {
            let k = world();
            let x = 0x70_0000;
            map(&k, x, VM_ANON_F_OBJECT | VM_ANON_F_FORK_EXCLUDED);
            let was = page(&k, PARENT, x);
            let child = fork(&k);
            let before = owned(&k);
            assert_eq!(nr18(&k, split, PARENT, MONOTONIC, x), Ok(()));
            assert_eq!(page(&k, PARENT, x), was, "in place");
            assert_eq!(owned(&k), before);
            let asid = asid_of(&k, PARENT);
            assert_eq!(
                k.with(|s| s.with_user_spaces(|v| v.get(asid)?.fork_policy_at(VirtAddr(x as u64)))),
                Some(ForkPolicy::Excluded)
            );
            assert_eq!(page(&k, child, x), None);
            k.with(|s| {
                assert_eq!(s.block_current_on_cpu(CPU0), Some(PARENT));
                assert_eq!(s.dispatch_next_on_cpu(CPU0), Some(child));
            });
            assert_eq!(
                nr18(&k, split, child, MONOTONIC, x),
                Err(SyscallError::PageFault)
            );
            assert_eq!(page(&k, child, x), None, "no page was made for it");
            assert_eq!(owned(&k), before);
        }
    });
}

/// A shared page is unmapped, and a read-only page is mapped in its place. The old page's mark
/// must not make the new one writable.
#[test]
fn a_mark_does_not_outlive_its_page() {
    run(|| {
        for split in [SPLIT, BROAD] {
            let k = world();
            let _child = fork(&k);
            assert_shared(&k, PARENT, P);
            unmap(&k, P);
            assert_eq!(
                nr18(&k, split, PARENT, MONOTONIC, P),
                Err(SyscallError::PageFault)
            );
            let frame = map_read_only(&k, P);
            assert!(!cow(&k, PARENT, P), "the mark belonged to the page before");
            assert_eq!(
                nr18(&k, split, PARENT, MONOTONIC, P),
                Err(SyscallError::PageFault)
            );
            let m = page(&k, PARENT, P).expect("mapped");
            assert_eq!((m.phys, m.flags.write), (frame, false));
        }
    });
}

// ── 3. Against a fork ────────────────────────────────────────────────────────────────────────

pub(super) fn clone_of(k: &K) -> super::cow_clone::CowCloneToken {
    k.clone_address_space_cow_split(asid_of(k, PARENT), 7)
        .expect("clone")
}

pub(super) fn bytes_in(k: &K, asid: Asid, va: usize, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| {
            k.with(|s| s.read_user_memory_for_asid(asid, va + i, 1))
                .expect("readable")[0]
        })
        .collect()
}

/// The clone runs at each point of the call where no lock is held. The child gets the old bytes
/// if the clone came first and all sixteen new ones if the write did, across a page boundary.
#[test]
fn a_fork_gets_the_bytes_from_before_the_write_or_all_of_it() {
    run(|| {
        for shared_before in [false, true] {
            for ptr in [P, EDGE] {
                for at in [
                    Step::BeforeWrite,
                    Step::BeforeCopy,
                    Step::BeforeInstall,
                    Step::Installed,
                ] {
                    if !shared_before && at != Step::BeforeWrite {
                        continue; // Only a shared page has the other steps.
                    }
                    let k = world();
                    let first = shared_before.then(|| fork(&k));
                    let token = Rc::new(RefCell::new(None));
                    let slot = token.clone();
                    let (r, steps) = nr18_with(
                        &k,
                        ptr,
                        once(at, move |k| *slot.borrow_mut() = Some(clone_of(k))),
                    );
                    assert_eq!(r, Ok(()), "{at:?} {steps:?}");
                    let child = token.borrow().as_ref().expect("cloned").child_asid;
                    let want: Vec<u8> = (ptr..ptr + 16).map(old).collect();
                    assert_eq!(
                        bytes_in(&k, child, ptr, 16),
                        want,
                        "{at:?}: the clone was first"
                    );
                    assert_bytes(&k, PARENT, Some((ptr, MONO)));
                    for va in [ptr, ptr + 15] {
                        assert!(page(&k, PARENT, va).expect("mapped").flags.write);
                        let theirs = k
                            .with(|s| {
                                s.with_user_spaces(|v| {
                                    v.get(child)?.resolve(VirtAddr((va & !(PG - 1)) as u64))
                                })
                            })
                            .expect("mapped");
                        assert_ne!(page(&k, PARENT, va).map(|m| m.phys), Some(theirs.phys));
                    }
                    if let Some(first) = first {
                        assert_bytes(&k, first, None);
                    }
                    assert_reconciled(&k, &[]);
                    // And a clone after the call inherits the whole answer.
                    let late = clone_of(&k).child_asid;
                    assert_eq!(bytes_in(&k, late, ptr, 16), MONO.to_bytes());
                }
            }
        }
    });
}

/// Two threads: one clones and undoes the clone, the other asks for the time across a page
/// boundary. No clone holds half an answer. The two halves come from one value: `sec == nsec`.
#[test]
fn no_clone_ever_holds_half_an_answer() {
    use core::sync::atomic::{AtomicU64, Ordering::*};
    run(|| {
        let k = world();
        let asid = asid_of(&k, PARENT);
        counter(0);
        store(&k, asid, EDGE, &[0; 16]);
        let shared: &SharedKernel = &k;
        let calls = &AtomicU64::new(0);
        std::thread::scope(|scope| {
            let cloner = scope.spawn(move || {
                let mut distinct = std::collections::BTreeSet::new();
                for generation in 0..150 {
                    let token = shared
                        .clone_address_space_cow_split(asid, generation)
                        .expect("clone");
                    // The hosted bytes of the child are the clone's own copy.
                    let half = |va: usize| -> u64 {
                        shared.with(|s| {
                            let raw = s
                                .read_user_memory_for_asid(token.child_asid, va, 8)
                                .expect("readable");
                            u64::from_le_bytes(raw[..8].try_into().expect("eight"))
                        })
                    };
                    let (sec, nsec) = (half(EDGE), half(EDGE + 8));
                    assert_eq!(sec, nsec, "a clone holds half an answer");
                    distinct.insert(sec);
                    shared.rollback_cow_clone_split(&token);
                    // The next clone waits for the call it may have overlapped to end, so no
                    // call is overtaken without end, and comes at a different point each time.
                    let ended = calls.load(Acquire);
                    while calls.load(Acquire) == ended {
                        std::thread::yield_now();
                    }
                    for _ in 0..generation % 30 * 70 {
                        core::hint::spin_loop();
                    }
                }
                distinct.len()
            });
            let (mut n, mut refused) = (0u64, 0);
            while !cloner.is_finished() {
                n = n % 900_000_000 + 1;
                counter(n * 1_000_000_001);
                let mut f = TrapFrame::new(
                    Syscall::ClockGetTime as usize,
                    [MONOTONIC, EDGE, 0, 0, 0, 0],
                );
                let r = crate::kernel::syscall::clock::clock_gettime_split(
                    shared, CPU0, PARENT, &mut f,
                );
                refused += usize::from(r.is_err());
                calls.fetch_add(1, Release);
            }
            let distinct = cloner.join().expect("cloner");
            assert!(distinct > 1, "the two threads overlapped");
            assert_eq!(refused, 0, "the pages are the caller's");
        });
        assert_reconciled(&k, &[]);
    });
}

/// The fork fails and gives the page back while the call has a copy of it in hand. The sibling's
/// later store went to the original page, so the copy is dropped and the answer goes there too.
#[test]
fn a_failed_forks_unwind_wins_over_a_copy_in_progress() {
    run(|| {
        for at in [Step::BeforeCopy, Step::BeforeInstall] {
            let k = world();
            let frame = page(&k, PARENT, P).expect("mapped").phys;
            let token = clone_of(&k);
            assert_shared(&k, PARENT, P);
            let (r, steps) = nr18_with(
                &k,
                P,
                once(at, move |k| {
                    k.rollback_cow_clone_split(&token);
                    store(k, asid_of(k, PARENT), P + 100, &[0x11; 4]);
                }),
            );
            assert_eq!(r, Ok(()), "{steps:?}");
            assert_eq!(
                page(&k, PARENT, P).map(|m| (m.phys, m.flags.write)),
                Some((frame, true))
            );
            assert_eq!(
                load(&k, PARENT, P + 100, 4),
                [0x11; 4],
                "{at:?}: the store survived"
            );
            assert_eq!(load(&k, PARENT, P, 16), MONO.to_bytes());
            let fresh = world();
            assert_eq!(owned(&k), owned(&fresh), "the dropped copy left nothing");
            assert_reconciled(&k, &[]);
        }
    });
}

/// The same, and then another fork makes the SAME page shared again before the copy is installed.
/// Every field of the mapping is as it was, but the copy is older than the sibling's store.
#[test]
fn a_copy_older_than_a_second_write_protection_is_not_installed() {
    run(|| {
        for at in [Step::BeforeCopy, Step::BeforeInstall] {
            let k = world();
            let first = clone_of(&k);
            let was = page(&k, PARENT, P);
            let second = Rc::new(RefCell::new(None));
            let slot = second.clone();
            let (r, steps) = nr18_with(
                &k,
                P,
                once(at, move |k| {
                    k.rollback_cow_clone_split(&first);
                    store(k, asid_of(k, PARENT), P + 100, &[0x11; 4]);
                    *slot.borrow_mut() = Some(clone_of(k));
                    assert_eq!(page(k, PARENT, P), was, "nothing in the mapping tells");
                }),
            );
            assert_eq!(r, Ok(()));
            assert_eq!(
                steps.iter().filter(|s| **s == Step::BeforeInstall).count(),
                2,
                "{at:?}: the first copy was dropped"
            );
            assert_eq!(load(&k, PARENT, P + 100, 4), [0x11; 4]);
            assert_eq!(load(&k, PARENT, P, 16), MONO.to_bytes());
            let child = second.borrow().as_ref().expect("cloned").child_asid;
            assert_eq!(bytes_in(&k, child, P + 100, 4), [0x11; 4]);
            assert_eq!(bytes_in(&k, child, P, 1)[0], old(P));
            assert_reconciled(&k, &[]);
        }
    });
}

// ── 4. Against another writer of the page ────────────────────────────────────────────────────

pub(super) fn fault_facts(k: &K) -> super::PageFaultFacts {
    super::PageFaultFacts {
        cpu: CPU0,
        tid: PARENT,
        asid: asid_of(k, PARENT),
        page: VirtAddr(P as u64),
        access: crate::kernel::trap::FaultAccess::Write,
        mapping_present: true,
        mapping_writable: false,
        mapping_readable: true,
        cow_marked: true,
        demand_region: false,
    }
}

/// A sibling's fault copies the page and stores to it at each point of the call.
#[test]
fn a_siblings_copy_and_store_survive_the_call() {
    run(|| {
        for at in [
            Step::BeforeWrite,
            Step::BeforeCopy,
            Step::BeforeInstall,
            Step::Installed,
        ] {
            let k = world();
            let child = fork(&k);
            let frame = assert_shared(&k, PARENT, P);
            let before = owned(&k);
            let (r, steps) = nr18_with(
                &k,
                P,
                once(at, move |k| {
                    let outcome = k.cow_recover_private_copy_split(fault_facts(k)).reason();
                    let want = if at == Step::Installed {
                        "already_writable"
                    } else {
                        "committed"
                    };
                    assert_eq!(outcome, want);
                    store(k, asid_of(k, PARENT), P + 100, &[0x22; 4]);
                }),
            );
            assert_eq!(r, Ok(()), "{at:?} {steps:?}");
            assert_private(&k, PARENT, P, frame);
            assert_eq!(
                load(&k, PARENT, P + 100, 4),
                [0x22; 4],
                "{at:?}: the sibling's store"
            );
            assert_eq!(load(&k, PARENT, P, 16), MONO.to_bytes());
            assert_bytes(&k, child, None);
            assert_eq!(owned(&k), before.plus(1), "{at:?}: one copy was kept");
            assert_reconciled(&k, &[]);
        }
    });
}

/// The other way round: the call finishes while a sibling's fault has its copy in hand. The answer
/// was returned as written, so the older copy may not replace it.
#[test]
fn a_fault_that_was_overtaken_does_not_undo_a_finished_call() {
    run(|| {
        for at in [Step::BeforeCopy, Step::BeforeInstall] {
            let k = world();
            let child = fork(&k);
            let frame = assert_shared(&k, PARENT, P);
            let before = owned(&k);
            let inner = k.clone();
            let done = Cell::new(false);
            cow_hook::arm(std::boxed::Box::new(move |step| {
                if step == at && !done.replace(true) {
                    assert_eq!(nr18(&inner, SPLIT, PARENT, MONOTONIC, P), Ok(()));
                }
            }));
            let outcome = k.cow_recover_private_copy_split(fault_facts(&k));
            cow_hook::disarm();
            assert_eq!(
                load(&k, PARENT, P, 16),
                MONO.to_bytes(),
                "{at:?}: the answer stands"
            );
            assert_eq!(outcome.reason(), "overtaken");
            assert!(matches!(
                outcome.pre_mutation_settlement(),
                Some(super::PreMutationSettlement::RetryInstruction)
            ));
            assert_private(&k, PARENT, P, frame);
            assert_bytes(&k, child, None);
            assert_eq!(owned(&k), before.plus(1));
            assert_reconciled(&k, &[]);
        }
    });
}

/// A sibling stored to the page through the read-only translation just before the call made it
/// writable. By the time its fault is classified the page allows the store: it must run again, not
/// end the thread. A store into a page that is read-only now is still the end of it.
#[test]
fn a_store_that_faulted_before_the_copy_is_run_again() {
    use super::{PageFaultClass as C, evaluate_page_fault_class};
    run(|| {
        let k = world();
        let _child = fork(&k);
        let mut facts = fault_facts(&k);
        assert_eq!(nr18(&k, SPLIT, PARENT, MONOTONIC, P), Ok(()));
        let now = page(&k, PARENT, P).expect("mapped");
        facts.mapping_writable = now.flags.write;
        facts.cow_marked = cow(&k, PARENT, P);
        assert_eq!((facts.mapping_writable, facts.cow_marked), (true, false));
        assert_eq!(evaluate_page_fault_class(facts), C::DemandCandidate);
        // The broad handler's settlement of it: handled, with nothing moved. (The split one is
        // compiled only for a port.)
        let handle = |k: &K, va: usize| {
            k.with(|s| {
                s.try_handle_demand_page_fault(crate::kernel::trap::FaultInfo {
                    addr: VirtAddr(va as u64),
                    access: crate::kernel::trap::FaultAccess::Write,
                    origin: crate::arch::trap::FaultOrigin::User,
                })
            })
        };
        let before = owned(&k);
        assert_eq!(handle(&k, P), Ok(true));
        assert_eq!((page(&k, PARENT, P), owned(&k)), (Some(now), before));
        assert_eq!(
            handle(&k, P + PG),
            Ok(false),
            "still shared: the copy's business"
        );
        assert_eq!(handle(&k, 0x100_0000), Ok(false), "a hole");
        facts.mapping_writable = false;
        assert_eq!(evaluate_page_fault_class(facts), C::TerminallyUnhandled);
        facts.mapping_present = false;
        assert_eq!(evaluate_page_fault_class(facts), C::TerminallyUnhandled);
    });
}

/// A sibling only read the page while its private copy took the place of the shared one, and found
/// no entry. The page may be read, so the read runs again. A page that may not, or a hole, is
/// still the end of the thread; so is an instruction fetch.
#[test]
fn a_read_that_fell_into_the_replacement_is_run_again() {
    use super::{PageFaultClass as C, evaluate_page_fault_class};
    use crate::kernel::trap::FaultAccess;
    run(|| {
        let k = world();
        let _child = fork(&k);
        for private in [false, true] {
            if private {
                assert_eq!(nr18(&k, SPLIT, PARENT, MONOTONIC, P), Ok(()));
            }
            let now = page(&k, PARENT, P).expect("mapped");
            assert_eq!((now.flags.read, now.flags.write), (true, private));
            let mut facts = fault_facts(&k);
            facts.access = FaultAccess::Read;
            facts.mapping_writable = private;
            facts.cow_marked = !private;
            assert_eq!(evaluate_page_fault_class(facts), C::DemandCandidate);
            facts.access = FaultAccess::Execute;
            assert_eq!(evaluate_page_fault_class(facts), C::TerminallyUnhandled);
            facts.access = FaultAccess::Read;
            facts.mapping_readable = false;
            assert_eq!(evaluate_page_fault_class(facts), C::TerminallyUnhandled);
            facts.mapping_readable = true;
            facts.mapping_present = false;
            assert_eq!(evaluate_page_fault_class(facts), C::TerminallyUnhandled);
            // The broad handler's settlement: handled, with nothing moved.
            let before = owned(&k);
            for (va, handled) in [(P, true), (0x100_0000, false)] {
                let r = k.with(|s| {
                    s.try_handle_demand_page_fault(crate::kernel::trap::FaultInfo::user(
                        VirtAddr(va as u64),
                        FaultAccess::Read,
                    ))
                });
                assert_eq!(r, Ok(handled), "{va:#x}");
            }
            assert_eq!((page(&k, PARENT, P), owned(&k)), (Some(now), before));
        }
    });
}

// ── 5. The page goes away ────────────────────────────────────────────────────────────────────

/// The page is unmapped, or replaced, while the call has a copy of it in hand.
#[test]
fn a_page_that_is_unmapped_or_replaced_is_judged_again() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Then {
        Hole,
        ReadOnly,
        Fresh,
    }
    run(|| {
        for at in [Step::BeforeCopy, Step::BeforeInstall, Step::Installed] {
            for then in [Then::Hole, Then::ReadOnly, Then::Fresh] {
                let k = world();
                let child = fork(&k);
                let (r, steps) = nr18_with(
                    &k,
                    EDGE,
                    once(at, move |k| {
                        unmap(k, P);
                        match then {
                            Then::Hole => {}
                            Then::ReadOnly => {
                                map_read_only(k, P);
                            }
                            Then::Fresh => map(k, P, VM_ANON_F_OBJECT),
                        }
                    }),
                );
                let tail = (EDGE + 8..EDGE + 16).map(old).collect::<Vec<u8>>();
                if then == Then::Fresh {
                    assert_eq!(r, Ok(()), "{at:?} {steps:?}");
                    assert_eq!(load(&k, PARENT, EDGE, 16), MONO.to_bytes());
                } else {
                    assert_eq!(r, Err(SyscallError::PageFault), "{at:?} {then:?} {steps:?}");
                    assert_eq!(load(&k, PARENT, EDGE + 8, 8), tail, "the other half");
                    assert_eq!(page(&k, PARENT, P).is_none(), then == Then::Hole);
                    assert!(!page(&k, PARENT, P).is_some_and(|m| m.flags.write));
                }
                assert_bytes(&k, child, None);
                assert_reconciled(&k, &[]);
            }
        }
    });
}

// ── 6. Resources ─────────────────────────────────────────────────────────────────────────────

/// The first page of two is copied and then the frames, the objects or the capability slots run
/// out. Neither page shows a byte of the answer. The first copy stays: it is the caller's page now,
/// with the caller's capability, as if it had stored to it. With the resource back, one call works.
#[test]
fn a_resource_that_runs_out_at_the_second_page_leaves_every_byte() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Out {
        Frames,
        Objects,
        Slots,
    }
    run(|| {
        for out in [Out::Frames, Out::Objects, Out::Slots] {
            let k = world();
            let child = fork(&k);
            let frames = [P, P + PG].map(|va| assert_shared(&k, PARENT, va));
            let before = owned(&k);
            let held = Rc::new(RefCell::new(Vec::new()));
            let taken = held.clone();
            let (r, steps) = nr18_with(
                &k,
                EDGE,
                once(Step::Installed, move |k| {
                    k.with(|s| match out {
                        Out::Frames => {
                            while let Ok(pa) = s.alloc_user_data_frame() {
                                taken.borrow_mut().push(pa);
                            }
                        }
                        Out::Objects => s.with_memory_state_mut(|m| {
                            let like = *m.memory_objects.iter().flatten().next().expect("one");
                            for (i, slot) in m.memory_objects.iter_mut().enumerate() {
                                if slot.is_none() {
                                    let mut o = like;
                                    o.id = u64::MAX - i as u64;
                                    o.phys = PhysAddr(0xFFFF_0000_0000 + (i * PG) as u64);
                                    *slot = Some(o);
                                    taken.borrow_mut().push(i as u64);
                                }
                            }
                        }),
                        Out::Slots => {
                            let cnode = s.current_task_cnode().expect("cnode");
                            let object = CapObject::Kernel;
                            while let Ok(cap) = s.mint_capability_in_cnode(
                                cnode,
                                crate::kernel::capabilities::Capability::new(
                                    object,
                                    crate::kernel::capabilities::CapRights::READ,
                                ),
                            ) {
                                taken.borrow_mut().push(cap.0);
                            }
                        }
                    });
                }),
            );
            assert_eq!(r, Err(SyscallError::Internal), "{out:?} {steps:?}");
            assert!(!held.borrow().is_empty(), "{out:?} had run out");
            k.with(|s| {
                for taken in held.borrow_mut().drain(..) {
                    match out {
                        Out::Frames => s.with_memory_state_mut(|m| {
                            kernel_mut(&mut m.frame_allocator)
                                .free_frame(taken)
                                .expect("held");
                        }),
                        Out::Objects => {
                            s.with_memory_state_mut(|m| m.memory_objects[taken as usize] = None)
                        }
                        Out::Slots => {
                            let cnode = s.current_task_cnode().expect("cnode");
                            s.revoke_capability_in_cnode(
                                cnode,
                                crate::kernel::capabilities::CapId(taken),
                            )
                            .expect("held");
                        }
                    }
                }
            });
            assert_bytes(&k, PARENT, None);
            assert_bytes(&k, child, None);
            assert_private(&k, PARENT, P, frames[0]);
            assert_eq!(assert_shared(&k, PARENT, P + PG), frames[1]);
            assert_eq!(owned(&k), before.plus(1), "{out:?}");
            assert_reconciled(&k, &[]);
            assert_eq!(nr18(&k, SPLIT, PARENT, MONOTONIC, EDGE), Ok(()));
            assert_bytes(&k, PARENT, Some((EDGE, MONO)));
            assert_eq!(owned(&k), before.plus(2));
        }
    });
}

// ── 7. Invalidation ──────────────────────────────────────────────────────────────────────────

const OBSERVER: u64 = 3;

/// Another thread of the parent runs on CPU 1. The hosted build has no CPU 1 to answer, so every
/// invalidation it is asked for goes unacknowledged.
fn run_a_thread_on_cpu1(k: &K) {
    let asid = asid_of(k, PARENT);
    k.with(|s| {
        s.bring_up_cpu(CPU1).expect("online");
        s.register_task(OBSERVER).expect("observer");
        s.bind_task_asid(OBSERVER, asid).expect("bind");
        s.enqueue_on_cpu(CPU1, OBSERVER).expect("enqueue");
        assert_eq!(s.dispatch_next_on_cpu(CPU1), Some(OBSERVER));
    });
}

/// CPU 1 may hold a writable translation of the page and does not answer. The bytes are not read
/// before it has: the call is refused with nothing changed, and works once CPU 1 is out of the way.
#[test]
fn the_copy_waits_for_the_other_cpus_answer() {
    run(|| {
        let k = world();
        let child = fork(&k);
        let frame = assert_shared(&k, PARENT, P);
        run_a_thread_on_cpu1(&k);
        let before = owned(&k);
        let (r, steps) = nr18_with(&k, P, |_, _| ());
        assert_eq!(r, Err(SyscallError::WouldBlock));
        assert_eq!(
            steps,
            [Step::BeforeWrite, Step::Observed],
            "no byte was read"
        );
        assert_eq!(assert_shared(&k, PARENT, P), frame);
        assert_eq!(owned(&k), before);
        assert_bytes(&k, PARENT, None);
        assert_reconciled(&k, &[]);
        k.with(|s| assert_eq!(s.block_current_on_cpu(CPU1), Some(OBSERVER)));
        crate::arch::hal::reset_all_active_address_spaces();
        assert_eq!(nr18(&k, SPLIT, PARENT, MONOTONIC, P), Ok(()));
        assert_bytes(&k, PARENT, Some((P, MONO)));
        assert_bytes(&k, child, None);
    });
}

/// CPU 1 starts to run the space after the first answer and never gives the second one. The private
/// page is in place, but CPU 1 may still read the old one: the call fails, no byte of the answer is
/// written, and the old page is held so its frame cannot be used again, even with the child gone.
#[test]
fn an_unanswered_second_invalidation_fails_the_call_and_keeps_the_old_page() {
    run(|| {
        let k = world();
        let _child = fork(&k);
        let frame = assert_shared(&k, PARENT, P);
        let before = owned(&k);
        let (r, _) = nr18_with(&k, P, once(Step::Installed, run_a_thread_on_cpu1));
        assert_eq!(r, Err(SyscallError::WouldBlock));
        assert_bytes(&k, PARENT, None);
        assert_private(&k, PARENT, P, frame);
        assert_eq!(owned(&k), before.plus(1));
        assert_reconciled(&k, &[(frame, 1)]);
    });
}

/// Another process on CPU 1 is not a reason to wait.
#[test]
fn a_cpu_that_runs_another_process_is_not_asked() {
    run(|| {
        let k = world();
        let _child = fork(&k);
        k.with(|s| {
            s.bring_up_cpu(CPU1).expect("online");
            let (other, _) = s.create_user_address_space().expect("asid");
            s.register_task(OBSERVER).expect("observer");
            s.bind_task_asid(OBSERVER, other).expect("bind");
            s.enqueue_on_cpu(CPU1, OBSERVER).expect("enqueue");
            assert_eq!(s.dispatch_next_on_cpu(CPU1), Some(OBSERVER));
        });
        assert_eq!(nr18(&k, SPLIT, PARENT, MONOTONIC, P), Ok(()));
    });
}

/// The error a syscall reports for each way a private copy can end.
#[test]
fn every_outcome_of_a_private_copy_has_an_answer_for_a_syscall() {
    use super::CowRecovery as R;
    let at = PhysAddr(0x1000);
    let done = |r: R| r.for_syscall();
    for r in [
        R::Committed {
            old_phys: at,
            new_phys: at,
        },
        R::RefusedOvertaken,
        R::RefusedAlreadyWritable,
        R::RefusedNotCowMarked,
        R::RefusedMappingAbsent,
    ] {
        assert_eq!(done(r), Ok(()), "{r:?}: judge the page again");
    }
    for (r, e) in [
        (R::RefusedIdentityChanged, KernelError::TaskMissing),
        (R::RefusedNoCnode, KernelError::InvalidCapability),
        (R::RefusedAllocation, KernelError::MemoryObjectFull),
        (R::RefusedInvalidation, KernelError::WouldBlock),
        (
            R::FailedClosedInvalidation {
                old_phys: at,
                new_phys: at,
            },
            KernelError::WouldBlock,
        ),
        (
            R::FailedClosedCopy(KernelError::UserMemoryFault),
            KernelError::UserMemoryFault,
        ),
    ] {
        assert_eq!(done(r), Err(e), "{r:?}");
    }
}
