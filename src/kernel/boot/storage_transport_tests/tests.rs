// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! STORAGE-TRANSPORT1 — NR 13 object mode (ABI v16) and the teardown of what it creates, driven
//! through the production syscall handlers.
//!
//! Every test measures the same four quantities before and after: free frames, live
//! MemoryObjects, the caller's occupied capability slots, and whether the range is mapped. Object
//! mode must change them by exactly one object, its pages and one capability, and every refusal,
//! release, cycle and reap must put them back.

use super::{Bootstrap, KernelState};
use crate::kernel::capabilities::{CapId, CapObject, CapRights};
use crate::kernel::syscall::Syscall;
use crate::kernel::syscall::vm_txn::{
    VM_ANON_F_FORK_EXCLUDED, VM_ANON_F_OBJECT, VM_ANON_OBJECT_MAX_PAGES,
};
use crate::kernel::trapframe::TrapFrame;
use crate::kernel::vm::{PAGE_SIZE, VirtAddr};

const RW: usize = 0x3;
const OTHER: u64 = 7411;

fn big_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(f)
        .expect("spawn")
        .join()
        .expect("join");
}

fn task0_with_asid() -> KernelState {
    let mut state = Bootstrap::init().expect("init");
    let (asid, _) = state.create_user_address_space().expect("asid");
    state.bind_task_asid(0, asid).expect("bind asid");
    state
}

fn anon(
    state: &mut KernelState,
    addr: usize,
    len: usize,
    prot: usize,
    mode: usize,
) -> (bool, TrapFrame) {
    let mut frame = TrapFrame::new(Syscall::VmAnonMap as usize, [0, addr, len, prot, mode, 0]);
    let r = state.handle_trap(super::Trap::Syscall, Some(&mut frame));
    (r.is_ok() && frame.error_code().is_none(), frame)
}

fn release(state: &mut KernelState, cap: u64, base: usize, len: usize) -> bool {
    let mut frame = TrapFrame::new(
        Syscall::TransferRelease as usize,
        [cap as usize, base, len, 0, 0, 0],
    );
    let r = state.handle_trap(super::Trap::Syscall, Some(&mut frame));
    r.is_ok() && frame.error_code().is_none()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Snapshot {
    free_frames: usize,
    objects: usize,
    task0_slots: usize,
}

fn snapshot(state: &KernelState) -> Snapshot {
    Snapshot {
        free_frames: state.with_memory_state(|m| m.frame_allocator.free_frames()),
        objects: state.with_memory_state(|m| m.memory_objects.iter().flatten().count()),
        task0_slots: occupied(state, 0),
    }
}

fn occupied(state: &KernelState, tid: u64) -> usize {
    let Some(cnode) = state.task_cnode(tid) else {
        return 0;
    };
    state.with_capability_state(|capability| {
        capability
            .cnode_spaces
            .iter()
            .flatten()
            .find(|space| space.id == cnode)
            .map(|space| super::kernel_ref(&space.cspace).live_cap_ids().count())
            .unwrap_or(0)
    })
}

fn resolve(state: &KernelState, addr: usize) -> Option<crate::kernel::vm::Mapping> {
    let asid = state.task_asid(0)?;
    state.with_user_spaces(|spaces| {
        spaces
            .get(asid)
            .and_then(|a| a.resolve(VirtAddr(addr as u64)))
    })
}

fn mapped(state: &KernelState, addr: usize) -> bool {
    resolve(state, addr).is_some()
}

fn object_of(state: &KernelState, tid: u64, cap: u64) -> Option<(u64, usize, u32, u32, u32)> {
    let cnode = state.task_cnode(tid)?;
    let held = state.with_capability_state(|capability| {
        capability
            .cnode_spaces
            .iter()
            .flatten()
            .find(|space| space.id == cnode)
            .and_then(|space| super::kernel_ref(&space.cspace).get(CapId(cap)))
    })?;
    let CapObject::MemoryObject { id } = held.object else {
        return None;
    };
    state.with_memory_state(|m| {
        m.memory_objects
            .iter()
            .flatten()
            .find(|o| o.id == id)
            .map(|o| (o.id, o.len, o.cap_refcount, o.map_refcount, o.pin_refcount))
    })
}

fn object_alive(state: &KernelState, id: u64) -> bool {
    state.with_memory_state(|m| m.memory_objects.iter().flatten().any(|o| o.id == id))
}

#[test]
fn with_the_flag_clear_nr13_is_unchanged_and_ret2_stays_zero() {
    big_stack(|| {
        let mut state = task0_with_asid();
        let (ok, frame) = anon(&mut state, 0x40_0000, 2 * PAGE_SIZE, RW, 0);
        assert!(ok);
        assert_eq!(
            (frame.ret0(), frame.ret1(), frame.ret2()),
            (0x40_0000, 2 * PAGE_SIZE, 0)
        );
        // An undefined bit with bit 0 clear is ignored exactly as before.
        let (ok, frame) = anon(&mut state, 0x50_0000, PAGE_SIZE, RW, 0x2);
        assert!(ok);
        assert_eq!(frame.ret2(), 0);
    });
}

#[test]
fn object_mode_maps_one_contiguous_object_and_returns_its_capability() {
    big_stack(|| {
        let mut state = task0_with_asid();
        let before = snapshot(&state);
        let base = 0x60_0000;
        let (ok, frame) = anon(&mut state, base, 3 * PAGE_SIZE - 7, RW, VM_ANON_F_OBJECT);
        assert!(ok, "object mode succeeds");
        assert_eq!(frame.ret0(), base);
        assert_eq!(frame.ret1(), 3 * PAGE_SIZE, "rounded length");
        let cap = frame.ret2() as u64;
        assert_ne!(cap, 0, "the full-width capability is returned in ret2");
        let (id, len, caps, maps, pins) = object_of(&state, 0, cap).expect("cap names an object");
        assert_eq!((len, caps, maps, pins), (3 * PAGE_SIZE, 1, 3, 0));
        let after = snapshot(&state);
        assert_eq!(after.free_frames, before.free_frames - 3);
        assert_eq!(after.objects, before.objects + 1);
        assert_eq!(
            after.task0_slots,
            before.task0_slots + 1,
            "exactly one capability"
        );
        // The three pages are the object's three frames, in order.
        let phys0 = state
            .with_memory_state(|m| {
                m.memory_objects
                    .iter()
                    .flatten()
                    .find(|o| o.id == id)
                    .map(|o| o.phys)
            })
            .expect("phys");
        for page in 0..3 {
            let resolved = resolve(&state, base + page * PAGE_SIZE).expect("mapped");
            assert_eq!(resolved.phys.0, phys0.0 + (page * PAGE_SIZE) as u64);
        }
    });
}

#[test]
fn every_object_mode_refusal_changes_nothing() {
    big_stack(|| {
        let mut state = task0_with_asid();
        // A page that is already mapped, at the end of the range a request will name.
        let (ok, _) = anon(&mut state, 0x70_0000 + 2 * PAGE_SIZE, PAGE_SIZE, RW, 0);
        assert!(ok);
        let before = snapshot(&state);
        let cases: [(usize, usize, usize, usize, &str); 8] = [
            (
                0x80_0000,
                PAGE_SIZE,
                RW,
                VM_ANON_F_OBJECT | VM_ANON_F_FORK_EXCLUDED | 0x4,
                "undefined bit with both defined bits",
            ),
            (
                0x70_0000,
                3 * PAGE_SIZE,
                RW,
                VM_ANON_F_OBJECT,
                "last page already mapped",
            ),
            (
                0x80_0000,
                PAGE_SIZE,
                RW,
                VM_ANON_F_OBJECT | 0x4,
                "undefined bit with bit 0",
            ),
            (
                0x80_0000,
                PAGE_SIZE,
                0x2,
                VM_ANON_F_OBJECT,
                "write without read",
            ),
            (0x80_0000, PAGE_SIZE, 0x5, VM_ANON_F_OBJECT, "execute"),
            (
                0x80_0000,
                (VM_ANON_OBJECT_MAX_PAGES + 1) * PAGE_SIZE,
                RW,
                VM_ANON_F_OBJECT,
                "over the page limit",
            ),
            (0x80_0000, 0, RW, VM_ANON_F_OBJECT, "zero length"),
            (0x80_0001, PAGE_SIZE, RW, VM_ANON_F_OBJECT, "misaligned"),
        ];
        for (addr, len, prot, mode, why) in cases {
            let (ok, _) = anon(&mut state, addr, len, prot, mode);
            assert!(!ok, "{why} must be refused");
            assert_eq!(snapshot(&state), before, "{why} changed nothing");
        }
        assert!(
            !mapped(&state, 0x70_0000),
            "the refused range stayed unmapped"
        );
        assert!(
            mapped(&state, 0x70_0000 + 2 * PAGE_SIZE),
            "the existing page was not displaced"
        );
    });
}

#[test]
fn the_owner_release_returns_the_mapping_the_capability_and_the_frames() {
    big_stack(|| {
        let mut state = task0_with_asid();
        let before = snapshot(&state);
        let base = 0x90_0000;
        let (ok, frame) = anon(&mut state, base, 4 * PAGE_SIZE, RW, VM_ANON_F_OBJECT);
        assert!(ok);
        let cap = frame.ret2() as u64;
        let (id, ..) = object_of(&state, 0, cap).expect("object");
        assert!(
            release(&mut state, cap, base, 4 * PAGE_SIZE),
            "NR 4 explicit range"
        );
        assert!(!object_alive(&state, id), "the object is reclaimed");
        assert_eq!(
            snapshot(&state),
            before,
            "frames, objects and slots are back"
        );
        for page in 0..4 {
            assert!(!mapped(&state, base + page * PAGE_SIZE));
        }
        assert!(
            !release(&mut state, cap, base, 4 * PAGE_SIZE),
            "a second release is refused"
        );
    });
}

#[test]
fn repeated_allocate_release_cycles_return_to_baseline_every_time() {
    big_stack(|| {
        let mut state = task0_with_asid();
        let before = snapshot(&state);
        let base = 0xA0_0000;
        let mut caps = alloc::vec::Vec::new();
        for cycle in 1..=6usize {
            let pages = 1 + cycle % 3;
            let (ok, frame) = anon(&mut state, base, pages * PAGE_SIZE, RW, VM_ANON_F_OBJECT);
            assert!(ok, "cycle {cycle}");
            let cap = frame.ret2() as u64;
            caps.push(cap);
            assert!(
                release(&mut state, cap, base, pages * PAGE_SIZE),
                "cycle {cycle}"
            );
            assert_eq!(snapshot(&state), before, "cycle {cycle} back to baseline");
        }
        caps.sort_unstable();
        caps.dedup();
        assert_eq!(
            caps.len(),
            6,
            "a reused slot never repeats a capability (generation)"
        );
    });
}

#[test]
fn a_delegated_copy_keeps_the_object_and_the_owner_release_revokes_it() {
    big_stack(|| {
        let mut state = task0_with_asid();
        state.register_task(OTHER).expect("other");
        let before = snapshot(&state);
        let base = 0xB0_0000;
        let (ok, frame) = anon(&mut state, base, 2 * PAGE_SIZE, RW, VM_ANON_F_OBJECT);
        assert!(ok);
        let cap = frame.ret2() as u64;
        let (id, ..) = object_of(&state, 0, cap).expect("object");
        let copy = state
            .grant_capability_task_to_task_with_rights(
                0,
                CapId(cap),
                OTHER,
                CapRights::READ | CapRights::MAP,
            )
            .expect("delegate a copy");
        assert_eq!(object_of(&state, OTHER, copy.0).map(|o| o.2), Some(2));
        assert!(release(&mut state, cap, base, 2 * PAGE_SIZE));
        assert!(
            object_of(&state, OTHER, copy.0).is_none(),
            "the recursive revoke took the copy"
        );
        assert!(!object_alive(&state, id));
        assert_eq!(snapshot(&state).free_frames, before.free_frames);
        assert_eq!(snapshot(&state).objects, before.objects);
    });
}

#[test]
fn the_reap_releases_an_exited_owners_object() {
    big_stack(|| {
        let mut state = task0_with_asid();
        state.register_task(OTHER).expect("other");
        let base = 0xC0_0000;
        let (ok, frame) = anon(&mut state, base, 2 * PAGE_SIZE, RW, VM_ANON_F_OBJECT);
        assert!(ok);
        let cap = frame.ret2() as u64;
        let (id, ..) = object_of(&state, 0, cap).expect("object");
        // Another process holds a copy, then exits holding it and is reaped: its reference goes,
        // the owner's stays.
        let copy = state
            .grant_capability_task_to_task_with_rights(
                0,
                CapId(cap),
                OTHER,
                CapRights::READ | CapRights::MAP,
            )
            .expect("copy");
        state.exit_task(OTHER, 0).expect("exit holding the copy");
        assert_eq!(
            object_of(&state, 0, cap).map(|o| o.2),
            Some(2),
            "the exited holder still holds it"
        );
        state
            .reap_faulted_task_noalloc_cleanup(OTHER)
            .expect("reap");
        assert_eq!(
            object_of(&state, 0, cap).map(|o| o.2),
            Some(1),
            "the reap released the copy"
        );
        let _ = copy;
        assert!(
            object_alive(&state, id),
            "the owner's capability and mapping keep it"
        );
        assert!(release(&mut state, cap, base, 2 * PAGE_SIZE));
        assert!(!object_alive(&state, id));
    });
}

#[test]
fn the_split_route_runs_the_same_object_transaction() {
    big_stack(|| {
        let state = task0_with_asid();
        let before = snapshot(&state);
        let shared = crate::runtime::SharedKernel::new(state);
        let cpu = crate::kernel::scheduler::CpuId(0);
        let base = 0xD0_0000;
        let mut frame = TrapFrame::new(
            Syscall::VmAnonMap as usize,
            [0, base, 2 * PAGE_SIZE, RW, VM_ANON_F_OBJECT, 0],
        );
        let routed = crate::kernel::syscall_split::try_split_vm_anon_map_into_frame(
            &shared, cpu, &mut frame,
        )
        .expect("the split route services object mode");
        assert!(routed.is_ok());
        assert_eq!(frame.ret1(), 2 * PAGE_SIZE);
        let cap = frame.ret2() as u64;
        assert_ne!(cap, 0);
        let mut bad = TrapFrame::new(
            Syscall::VmAnonMap as usize,
            [
                0,
                base + 0x10_0000,
                PAGE_SIZE,
                RW,
                VM_ANON_F_OBJECT | 0x4,
                0,
            ],
        );
        let refused =
            crate::kernel::syscall_split::try_split_vm_anon_map_into_frame(&shared, cpu, &mut bad)
                .expect("serviced");
        assert!(
            refused.is_err(),
            "the same classifier refuses an undefined bit"
        );
        shared.with(|state| {
            assert_eq!(
                object_of(state, 0, cap).map(|o| (o.1, o.2, o.3)),
                Some((2 * PAGE_SIZE, 1, 2))
            );
            assert!(release(state, cap, base, 2 * PAGE_SIZE));
            assert_eq!(snapshot(state), before);
        });
    });
}

/// The owner itself maps an object, exits holding it (no release), and is reaped: the address
/// space drain drops its mapping references, the reap gives back its capability reference, and the
/// object's frames return to the allocator exactly once.
#[test]
fn reaping_an_exited_owner_returns_its_mapped_object_to_the_allocator() {
    big_stack(|| {
        use crate::kernel::scheduler::CpuId;
        use crate::kernel::task::TaskClass;
        const OWNER: u64 = 7421;
        let mut state = Bootstrap::init().expect("init");
        state
            .register_task_with_class(OWNER, TaskClass::App)
            .expect("owner");
        // A spawned process's leader is its own thread group (`exec_state` publication); the reap
        // drains the address spaces of the thread group it claims.
        state.with_tcbs_mut(|tcbs| {
            let tcb = tcbs
                .iter_mut()
                .flatten()
                .find(|tcb| tcb.tid.0 == OWNER)
                .expect("owner tcb");
            tcb.thread_group_id = crate::kernel::task::ThreadGroupId(OWNER);
        });
        let (asid, _) = state.create_user_address_space().expect("asid");
        state.bind_task_asid(OWNER, asid).expect("bind");
        // The task that runs after the owner exits, in its own address space.
        const NEXT: u64 = 7422;
        state
            .register_task_with_class(NEXT, TaskClass::App)
            .expect("next");
        let (next_asid, _) = state.create_user_address_space().expect("next asid");
        state.bind_task_asid(NEXT, next_asid).expect("bind next");
        let baseline_free = state.with_memory_state(|m| m.frame_allocator.free_frames());
        let baseline_objects =
            state.with_memory_state(|m| m.memory_objects.iter().flatten().count());
        state.enqueue_on_cpu(CpuId(0), OWNER).expect("enqueue");
        state.set_current_cpu(CpuId(0)).expect("cpu");
        state.dispatch_next_task().expect("dispatch");
        assert_eq!(state.current_tid_on_cpu(CpuId(0)), Some(OWNER));
        let (ok, frame) = anon(&mut state, 0xE0_0000, 3 * PAGE_SIZE, RW, VM_ANON_F_OBJECT);
        assert!(ok, "the owner maps an object");
        let cap = frame.ret2() as u64;
        let (id, _, caps, maps, _) = object_of(&state, OWNER, cap).expect("object");
        assert_eq!((caps, maps), (1, 3));
        state
            .exit_task(OWNER, 0)
            .expect("the owner exits without releasing");
        assert!(object_alive(&state, id), "exit does not release it");
        // Let the exit finish leaving the CPU, as the scheduler would, before PM reaps: another
        // task runs, so the dead owner's address space is no longer loaded anywhere.
        state.enqueue_on_cpu(CpuId(0), NEXT).expect("enqueue next");
        let _ = state.dispatch_next_task();
        assert_eq!(state.current_tid_on_cpu(CpuId(0)), Some(NEXT));
        state
            .reap_faulted_task_noalloc_cleanup(OWNER)
            .expect("PM's reap");
        assert!(!object_alive(&state, id), "the reap reclaimed the object");
        assert_eq!(
            state.with_memory_state(|m| m.frame_allocator.free_frames()),
            baseline_free,
            "the object's three frames are back"
        );
        assert_eq!(
            state.with_memory_state(|m| m.memory_objects.iter().flatten().count()),
            baseline_objects
        );
    });
}

/// The storage ledger counts an object-mode object (by id), its pages and references, and gives
/// all of it back after the owner's release.
#[test]
fn the_storage_ledger_counts_an_object_and_its_release() {
    use crate::kernel::boot::storage_ledger::{objects_locked, transfer_mappings_locked};
    big_stack(|| {
        let mut state = task0_with_asid();
        let base = 0xB0_0000;
        let (ok, frame) = anon(&mut state, base, 3 * PAGE_SIZE, RW, VM_ANON_F_OBJECT);
        assert!(ok);
        let cap = frame.ret2() as u64;
        let (id, ..) = object_of(&state, 0, cap).expect("object");
        let (objects, pages, caps, maps, free) =
            state.with_memory_state(|m| objects_locked(m, &[id, 0, 999_999]));
        assert_eq!((objects, pages, caps), (1, 3, 1));
        assert!(maps >= 1, "the owner's mapping is counted");
        let mappings = state.with_ipc_state(transfer_mappings_locked);
        assert!(release(&mut state, cap, base, 3 * PAGE_SIZE));
        let (objects, pages, caps, maps, free_after) =
            state.with_memory_state(|m| objects_locked(m, &[id]));
        assert_eq!((objects, pages, caps, maps), (0, 0, 0, 0));
        assert_eq!(free_after, free + 3);
        assert_eq!(state.with_ipc_state(transfer_mappings_locked), mappings);
    });
}

/// The object-mode transaction keeps `vm_txn`'s journal discipline in its own module: the journal
/// is its ONLY allocation, reserved fallibly before any owner call that could mutate anything, and
/// compensation never builds a second collection.
#[test]
fn object_transaction_allocates_only_its_journal() {
    const TXN: &str = include_str!("../../syscall/vm_object_txn.rs");
    assert_eq!(
        TXN.matches("alloc::vec::Vec").count(),
        2,
        "the journal is the module's ONLY allocation — one type, one constructor"
    );
    assert!(!TXN.contains(".collect()"));
    assert!(TXN.contains("records.try_reserve_exact(pages).is_err()"));
    let body: alloc::string::String = TXN
        .split("pub(crate) fn run_vm_anon_object_transaction<O: VmMapOwners>(")
        .nth(1)
        .expect("the transaction")
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<alloc::vec::Vec<_>>()
        .join("\n");
    let reserve = body.find("try_reserve_exact").expect("the reservation");
    for mutating in [
        "owners.acquire_contiguous_object(",
        "owners.pin_object(",
        "owners.zero_object_frames(",
        "owners.mint_frame_cap(",
        "owners.install_object_fresh(",
    ] {
        let at = body.find(mutating).unwrap_or_else(|| panic!("{mutating}"));
        assert!(reserve < at, "the journal is reserved before `{mutating}`");
    }
    // And `vm_txn` re-exports it, so the adapters call one transaction by one name.
    const VM_TXN: &str = include_str!("../../syscall/vm_txn.rs");
    assert!(VM_TXN.contains(
        "pub(crate) use crate::kernel::syscall::vm_object_txn::run_vm_anon_object_transaction;"
    ));
}

/// The reply-timeout settlement lines name their terminal, and each must fit ONE printk record:
/// a live AArch64 boot cut the OK line's long-form identity at `PRB_MSG_MAX`
/// (`... record_genera`), which would have made tid 2's own timeout unattributable. With a tid
/// and a generation below 10^10 and any record index of the table (`MAX_REPLY_CAPS`), on every
/// architecture name, both lines fit whole; anything wider is cut, and the AArch64 evaluator
/// refuses a line whose identity is incomplete.
#[test]
fn reply_timeout_settlement_lines_fit_one_printk_record_with_their_identity() {
    const RUNTIME: &str = include_str!("../../../runtime.rs");
    let format_of = |marker: &str| -> alloc::string::String {
        let at = RUNTIME
            .find(&alloc::format!("\"{marker} arch={{}}"))
            .unwrap_or_else(|| panic!("{marker}"));
        let rest = &RUNTIME[at + 1..];
        rest[..rest.find('"').expect("closing quote")].into()
    };
    let ok = format_of("IPC_REPLY_TIMEOUT_OK");
    let commit = format_of("IPC_REPLY_TIMEOUT_COMPLETION_COMMITTED");
    assert!(ok.ends_with(" result=ok caller_tid={} rec={}/{}"), "{ok}");
    assert!(
        commit.ends_with(" result=ok caller_tid={} record_index={} record_generation={}"),
        "{commit}"
    );
    let widest = 9_999_999_999u64;
    for arch in ["x86_64", "aarch64", "riscv64"] {
        for fmt in [&ok, &commit] {
            let mut line = alloc::string::String::new();
            let mut parts = fmt.split("{}");
            line.push_str(parts.next().unwrap());
            line.push_str(arch);
            line.push_str(parts.next().unwrap());
            // caller_tid, record index, record generation, in that order on both lines.
            let index = (crate::kernel::boot::MAX_REPLY_CAPS - 1) as u64;
            for (value, part) in [widest, index, widest].into_iter().zip(parts) {
                line.push_str(&alloc::format!("{value}"));
                line.push_str(part);
            }
            assert!(
                line.len() < crate::kernel::printk::PRB_MSG_MAX,
                "{} bytes: {line}",
                line.len()
            );
        }
    }
}

/// Which step of NR 13 object mode the injected owners make fail (hosted-only failure injection;
/// every other step is the production broad adapter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    /// Phase R: no contiguous extent (e.g. fragmented or exhausted memory).
    Acquire,
    /// Phase R: the object, once created, cannot be held.
    Pin,
    /// Phase R: the frames cannot be cleared.
    Zero,
    /// Phase M: the capability cannot be minted (e.g. a full CNode).
    Mint,
    /// Phase I: between validation and the install another request maps one page of the range,
    /// so the install is refused after the object, the pin and the capability all exist.
    ConcurrentMap,
}

struct Injected<'a> {
    inner: crate::kernel::syscall::vm::BroadVmOwners<'a>,
    fault: Fault,
    /// The page another request maps under `ConcurrentMap`, and the capability it got.
    intruder: Option<(usize, u64)>,
    rolled_back: Option<crate::kernel::syscall::vm_txn::VmTxnEvent>,
}

impl crate::kernel::syscall::vm_txn::VmMapOwners for Injected<'_> {
    fn caller_tid(&self) -> Option<u64> {
        self.inner.caller_tid()
    }
    fn caller_asid(&self, tid: u64) -> Option<crate::kernel::vm::Asid> {
        self.inner.caller_asid(tid)
    }
    fn resolve_address_space_cap(
        &self,
        tid: u64,
        cap: CapId,
    ) -> Result<crate::kernel::vm::Asid, super::KernelError> {
        self.inner.resolve_address_space_cap(tid, cap)
    }
    fn caller_cnode(&self, tid: u64) -> Option<crate::kernel::capabilities::CNodeId> {
        self.inner.caller_cnode(tid)
    }
    fn is_page_mapped(
        &self,
        asid: crate::kernel::vm::Asid,
        virt: VirtAddr,
    ) -> Result<bool, super::KernelError> {
        self.inner.is_page_mapped(asid, virt)
    }
    fn acquire_object(
        &mut self,
        flags: crate::kernel::vm::PageFlags,
    ) -> Result<(u64, crate::kernel::vm::PhysAddr), super::KernelError> {
        self.inner.acquire_object(flags)
    }
    fn pin_object(&mut self, object_id: u64) -> bool {
        self.fault != Fault::Pin && self.inner.pin_object(object_id)
    }
    fn unpin_object(&mut self, object_id: u64) {
        self.inner.unpin_object(object_id)
    }
    fn settle_displaced_hold(&mut self, object_id: u64, phys: crate::kernel::vm::PhysAddr) -> bool {
        self.inner.settle_displaced_hold(object_id, phys)
    }
    fn release_unminted_object(&mut self, object_id: u64) {
        self.inner.release_unminted_object(object_id)
    }
    fn mint_frame_cap(
        &mut self,
        object_id: u64,
        phys: crate::kernel::vm::PhysAddr,
    ) -> Result<CapId, super::KernelError> {
        if self.fault == Fault::Mint {
            return Err(super::KernelError::CapabilityFull);
        }
        self.inner.mint_frame_cap(object_id, phys)
    }
    fn install_and_account(
        &mut self,
        asid: crate::kernel::vm::Asid,
        flags: crate::kernel::vm::PageFlags,
        records: &mut [crate::kernel::syscall::vm_txn::PageRecord],
    ) -> Result<(), (usize, super::KernelError)> {
        self.inner.install_and_account(asid, flags, records)
    }
    fn remove_committed_pages(
        &mut self,
        asid: crate::kernel::vm::Asid,
        records: &mut [crate::kernel::syscall::vm_txn::PageRecord],
    ) {
        self.inner.remove_committed_pages(asid, records)
    }
    fn complete_shootdown(&mut self, asid: crate::kernel::vm::Asid, virt: VirtAddr) -> bool {
        self.inner.complete_shootdown(asid, virt)
    }
    fn release_provisional_cap(
        &mut self,
        cnode: crate::kernel::capabilities::CNodeId,
        frame: crate::kernel::syscall::vm_txn::ProvisionalFrame,
    ) -> crate::kernel::syscall::vm_txn::ProvisionalReleaseOutcome {
        self.inner.release_provisional_cap(cnode, frame)
    }
    fn account_released_cap(&mut self, frame: crate::kernel::syscall::vm_txn::ProvisionalFrame) {
        self.inner.account_released_cap(frame)
    }
    fn note(&mut self, event: crate::kernel::syscall::vm_txn::VmTxnEvent) {
        if matches!(
            event,
            crate::kernel::syscall::vm_txn::VmTxnEvent::RolledBack { .. }
        ) {
            self.rolled_back = Some(event);
        }
        self.inner.note(event)
    }
    fn acquire_contiguous_object(
        &mut self,
        pages: usize,
        flags: crate::kernel::vm::PageFlags,
        fork_policy: crate::kernel::vm::ForkPolicy,
    ) -> Result<(u64, crate::kernel::vm::PhysAddr), super::KernelError> {
        if self.fault == Fault::Acquire {
            return Err(super::KernelError::MemoryObjectFull);
        }
        self.inner
            .acquire_contiguous_object(pages, flags, fork_policy)
    }
    fn zero_object_frames(&mut self, phys: crate::kernel::vm::PhysAddr, pages: usize) -> bool {
        self.fault != Fault::Zero && self.inner.zero_object_frames(phys, pages)
    }
    fn install_object_fresh(
        &mut self,
        asid: crate::kernel::vm::Asid,
        flags: crate::kernel::vm::PageFlags,
        records: &mut [crate::kernel::syscall::vm_txn::PageRecord],
    ) -> Result<(), (usize, super::KernelError)> {
        if self.fault == Fault::ConcurrentMap {
            // Another request maps the third page now, through the production handler.
            let page = records[2].virt.0 as usize;
            let (ok, frame) = anon(self.inner.kernel, page, PAGE_SIZE, RW, VM_ANON_F_OBJECT);
            assert!(ok, "the concurrent mapping succeeds");
            self.intruder = Some((page, frame.ret2() as u64));
        }
        self.inner.install_object_fresh(asid, flags, records)
    }
}

/// **NR 13 object mode is all or nothing after it has acquired something** (hosted-only failure
/// injection). Each step that can fail once resources exist — the contiguous extent, the pin,
/// the zeroing, the capability, and an install refused by a mapping that appeared after
/// validation — is made to fail in turn. Each request fails, rolls back at the phase that owns
/// the failure, and leaves free frames, live objects, the caller's capability slots and the
/// range exactly as they were; the pages are not mapped and nothing is pinned.
#[test]
fn object_mode_rolls_back_completely_from_every_failure_after_acquisition() {
    use crate::kernel::syscall::vm_txn::{VmRollbackReason as R, VmTxnEvent as E};
    big_stack(|| {
        const BASE: usize = 0x90_0000;
        const PAGES: usize = 4;
        let mut state = task0_with_asid();
        // Warm the allocator and the CNode so that a first allocation's one-time growth is not
        // mistaken for a leak.
        let (ok, frame) = anon(&mut state, BASE, PAGE_SIZE, RW, VM_ANON_F_OBJECT);
        assert!(ok);
        assert!(release(&mut state, frame.ret2() as u64, BASE, PAGE_SIZE));
        let before = snapshot(&state);
        for (fault, reason, released) in [
            (Fault::Acquire, R::FrameAlloc, 0),
            (Fault::Pin, R::FrameAlloc, 1),
            (Fault::Zero, R::FrameAlloc, 1),
            (Fault::Mint, R::CapabilityMint, 1),
            (Fault::ConcurrentMap, R::PageTableUpdate, 1),
        ] {
            let mut owners = Injected {
                inner: crate::kernel::syscall::vm::BroadVmOwners { kernel: &mut state },
                fault,
                intruder: None,
                rolled_back: None,
            };
            let got = crate::kernel::syscall::vm_txn::run_vm_anon_object_transaction(
                &mut owners,
                BASE,
                PAGES * PAGE_SIZE,
                RW,
                crate::kernel::vm::ForkPolicy::Ordinary,
            );
            let (rolled_back, intruder) = (owners.rolled_back, owners.intruder);
            assert!(got.is_err(), "{fault:?} must fail the request");
            assert_eq!(
                rolled_back,
                Some(E::RolledBack {
                    reason,
                    released,
                    retained: 0
                }),
                "{fault:?} rolls back at its own phase and retains nothing"
            );
            if let Some((page, cap)) = intruder {
                // The other request's page is its own, untouched; it releases it.
                assert!(
                    mapped(&state, page),
                    "the concurrent mapping was not displaced"
                );
                assert!(release(&mut state, cap, page, PAGE_SIZE));
            }
            for i in 0..PAGES {
                assert!(
                    !mapped(&state, BASE + i * PAGE_SIZE),
                    "{fault:?}: page {i} stayed unmapped"
                );
            }
            assert_eq!(
                snapshot(&state),
                before,
                "{fault:?}: frames, objects and capability slots are back"
            );
            assert!(
                state.with_memory_state(|m| m
                    .memory_objects
                    .iter()
                    .flatten()
                    .all(|o| o.pin_refcount == 0)),
                "{fault:?}: nothing is left pinned"
            );
        }
        // And the same request, with nothing injected, still succeeds afterwards.
        let (ok, frame) = anon(&mut state, BASE, PAGES * PAGE_SIZE, RW, VM_ANON_F_OBJECT);
        assert!(ok);
        assert!(release(
            &mut state,
            frame.ret2() as u64,
            BASE,
            PAGES * PAGE_SIZE
        ));
        assert_eq!(snapshot(&state), before);
    });
}

/// D2 rule Q's evidence is three kernel lines and one install site. The checker parses exactly
/// what the kernel prints, the identity is assigned in the one enqueue every queued message goes
/// through, the only installer names the incarnation, and every delivery helper call is paired
/// with a rolled-back twin on the routes that can fail after the take.
#[test]
fn queue_identity_trace_matches_its_checker_and_has_one_assigner() {
    const IPC: &str = include_str!("../../ipc.rs");
    const INSTALL: &str = include_str!("../spawn_ipc_cap_txn.rs");
    const CHECKER: &str = include_str!("../../../../scripts/check-d2-publish-race.py");
    const RUNTIME: &str = include_str!("../../../runtime.rs");
    const SHARED: &str = include_str!("../../syscall/recv_shared_region_split.rs");
    const BROAD: &str = include_str!("../../syscall/ipc.rs");
    for (kernel_fmt, checker_prefix) in [
        (
            "\"IPC_EP_ENQ q={}/{}/{} sender={} kind={}\"",
            "\"IPC_EP_ENQ \"",
        ),
        (
            "\"IPC_RECV_QUEUED_DELIVERED tid={} q={}/{}/{} route={}\"",
            "\"IPC_RECV_QUEUED_DELIVERED \"",
        ),
        (
            "\"IPC_RECV_QUEUED_TAKE_ROLLED_BACK tid={} q={}/{}/{} site={}\"",
            "\"IPC_RECV_QUEUED_TAKE_ROLLED_BACK \"",
        ),
    ] {
        assert!(IPC.contains(kernel_fmt), "the kernel prints {kernel_fmt}");
        assert!(
            CHECKER.contains(checker_prefix),
            "the checker parses {checker_prefix}"
        );
    }
    // One assigner: the stamp happens only in Endpoint::send.
    assert_eq!(IPC.matches("msg.set_queue_tag(").count(), 1);
    // One installer, and it names the incarnation it installs.
    assert!(INSTALL.contains("endpoint.set_trace_identity(slot, generation);"));
    // Every route that can fail after its take reports the failure as a rolled-back take.
    for (src, name) in [
        (RUNTIME, "runtime"),
        (SHARED, "shared region"),
        (BROAD, "broad"),
    ] {
        assert!(
            src.contains("note_queued_delivery(") && src.contains("note_queued_take_rolled_back("),
            "{name}: delivery and rolled-back take are both reported"
        );
    }
}
