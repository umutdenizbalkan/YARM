// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VM-SHARED2 — memory excluded from fork, through the production handlers and transactions.
//!
//! The broad route runs under the exclusive kernel borrow, so nothing can interleave with it: it is
//! checked for outcome. The split route is where another CPU can act between two steps, so every
//! ordering is forced there: [`Paused`] runs the production fork transaction and stops between its
//! steps to let "another CPU" do one production operation.

use super::cow_clone::{CowCloneRollback, CowCloneToken};
use super::exec_state::SpawnedImagePublication;
use super::fork_exclusion::{EndpointSet, pending_excluded_transfer_locked, section_hook};
use super::process_cnode_txn::{ProcessCNodeGrant, ProcessCNodeRequest};
use super::provisional_cap::{ProvisionalCap, ProvisionalCapRelease};
use super::spawn_image_provision::{ImageProvisionRequest, ProvisionToken};
use super::spawn_ipc_cap_txn::{
    DelegationGrant, EndpointRemoval, ServiceEndpointGrant, ServiceEndpointRequest,
};
use super::{Bootstrap, KernelError, KernelState, RuntimeCapacityConfig};
use crate::kernel::capabilities::{CNodeId, CapId, CapObject, CapRights, Capability};
use crate::kernel::ipc::ThreadId;
use crate::kernel::scheduler::CpuId;
use crate::kernel::spawn_reservation::{ReservationRefusal, SpawnBaseline, SpawnReservationToken};
use crate::kernel::syscall::Syscall;
use crate::kernel::syscall::fork_txn::fork_process_cow;
use crate::kernel::syscall::spawn_txn::{
    BroadSpawnOwners, LinkClosure, ResolvedLinkPids, SharedSpawnOwners, SpawnTxnOwners,
};
use crate::kernel::syscall::vm_txn::{VM_ANON_F_FORK_EXCLUDED, VM_ANON_F_OBJECT};
use crate::kernel::task::TaskStatus;
use crate::kernel::trapframe::TrapFrame;
use crate::kernel::vm::{Asid, ForkPolicy, Mapping, PAGE_SIZE, PageFlags, PhysAddr, VirtAddr};
use crate::runtime::SharedKernel;
extern crate std;
use core::cell::RefCell;
use std::vec::Vec;

const RW: usize = 0x3;
const PARENT: u64 = 0;
const CPU0: CpuId = CpuId(0);
const CPU1: CpuId = CpuId(1);
const PG: usize = PAGE_SIZE;
const USER_RO: PageFlags = PageFlags {
    write: false,
    ..PageFlags::USER_RW
};
const ORDINARY: usize = VM_ANON_F_OBJECT;
const EXCLUDED: usize = VM_ANON_F_OBJECT | VM_ANON_F_FORK_EXCLUDED;

fn big_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(f)
        .expect("spawn")
        .join()
        .expect("join");
}

/// Task 0 in its own address space, as the parent of every fork here.
fn parent() -> SharedKernel {
    let mut state = Bootstrap::init().expect("init");
    let (asid, _) = state.create_user_address_space().expect("asid");
    state.bind_task_asid(PARENT, asid).expect("bind asid");
    SharedKernel::new(state)
}

/// One object made by the production NR 13, by `split` or by the broad handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Obj {
    base: usize,
    pages: usize,
    cap: CapId,
    id: u64,
    phys: u64,
}

fn nr13(k: &SharedKernel, split: bool, base: usize, pages: usize, mode: usize) -> TrapFrame {
    let mut f = TrapFrame::new(
        Syscall::VmAnonMap as usize,
        [0, base, pages * PG, RW, mode, 0],
    );
    let r = if split {
        crate::kernel::syscall_split::try_split_vm_anon_map_into_frame(k, CPU0, &mut f)
            .expect("the split route serves NR 13")
            .is_ok()
    } else {
        k.with(|s| s.handle_trap(super::Trap::Syscall, Some(&mut f)))
            .is_ok()
    };
    assert!(r && f.error_code().is_none(), "NR 13 mode {mode:#x}");
    f
}

fn object_via(k: &SharedKernel, split: bool, base: usize, pages: usize, mode: usize) -> Obj {
    let f = nr13(k, split, base, pages, mode);
    let cap = CapId(f.ret2() as u64);
    let id = object_named(k, PARENT, cap).expect("the capability names an object");
    let phys = page(k, PARENT, base).expect("mapped").phys.0;
    Obj {
        base,
        pages,
        cap,
        id,
        phys,
    }
}

fn object(k: &SharedKernel, base: usize, pages: usize, mode: usize) -> Obj {
    object_via(k, true, base, pages, mode)
}

fn release(k: &SharedKernel, o: Obj) {
    let mut f = TrapFrame::new(
        Syscall::TransferRelease as usize,
        [o.cap.0 as usize, o.base, o.pages * PG, 0, 0, 0],
    );
    let r = k.with(|s| s.handle_trap(super::Trap::Syscall, Some(&mut f)));
    assert!(r.is_ok() && f.error_code().is_none(), "NR 4");
}

fn object_named(k: &SharedKernel, tid: u64, cap: CapId) -> Option<u64> {
    k.with(
        |s| match s.resolve_capability_for_task(tid, cap).ok()?.object {
            CapObject::MemoryObject { id } => Some(id),
            _ => None,
        },
    )
}

/// Every MemoryObject id `tid` holds a capability to.
fn objects_held(k: &SharedKernel, tid: u64) -> Vec<u64> {
    k.with(|s| {
        s.snapshot_live_capabilities_for_task(tid)
            .expect("caps")
            .iter()
            .filter_map(|(_, c)| match c.object {
                CapObject::MemoryObject { id } | CapObject::DmaRegion { id, .. } => Some(id),
                _ => None,
            })
            .collect()
    })
}

fn asid_of(k: &SharedKernel, tid: u64) -> Asid {
    k.with(|s| s.task_asid(tid)).expect("asid")
}

fn page(k: &SharedKernel, tid: u64, va: usize) -> Option<Mapping> {
    k.with(|s| {
        let asid = s.task_asid(tid)?;
        s.with_user_spaces(|spaces| spaces.get(asid)?.resolve(VirtAddr(va as u64)))
    })
}

fn policy(k: &SharedKernel, tid: u64, va: usize) -> Option<ForkPolicy> {
    k.with(|s| {
        let asid = s.task_asid(tid)?;
        s.with_user_spaces(|spaces| spaces.get(asid)?.fork_policy_at(VirtAddr(va as u64)))
    })
}

fn cow(k: &SharedKernel, tid: u64, va: usize) -> bool {
    let asid = asid_of(k, tid);
    k.with(|s| s.is_cow_page(asid, VirtAddr(va as u64)))
}

fn refs(k: &SharedKernel, id: u64) -> Option<(u32, u32, u32)> {
    k.with(|s| s.memory_object_refcounts_by_id(id))
}

fn excluded_count(k: &SharedKernel) -> u32 {
    k.with(|s| s.with_memory_state(|m| m.excluded_objects))
}

fn live(k: &SharedKernel, tid: u64) -> bool {
    k.with(|s| s.with_tcbs(|t| t.iter().flatten().any(|t| t.tid.0 == tid)))
}

fn fork_broad(k: &SharedKernel) -> Result<u64, KernelError> {
    k.with(|s| s.fork_user_process_cow(PARENT, None))
}

fn owners_of(k: &SharedKernel) -> SharedSpawnOwners<'_> {
    SharedSpawnOwners {
        shared: k,
        spawner_tid: Some(PARENT),
        spawner_cnode: k.task_cnode_split(PARENT),
        cpu: CPU0,
    }
}

fn fork_split(k: &SharedKernel) -> Result<u64, KernelError> {
    fork_process_cow(&mut owners_of(k), PARENT, None)
}

fn fork_by(k: &SharedKernel, split: bool) -> Result<u64, KernelError> {
    if split { fork_split(k) } else { fork_broad(k) }
}

/// Everything a refused fork has to leave exactly as it found it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct World {
    runs: Vec<(u64, Mapping, usize, ForkPolicy)>,
    cow_parent: usize,
    cow_total: usize,
    spaces: usize,
    tasks: usize,
    parent_caps: Vec<(CapId, Capability)>,
    objects: Vec<super::defs::MemoryObject>,
    free_frames: usize,
    envelopes: Vec<(usize, super::defs::TransferEnvelope)>,
    queued: Vec<usize>,
    cnodes: usize,
}

fn world(k: &SharedKernel) -> World {
    let asid = asid_of(k, PARENT);
    k.with(|s| World {
        runs: s.with_user_spaces(|spaces| {
            let a = spaces.get(asid).expect("parent");
            (0..)
                .map_while(|i| {
                    a.run_at(i)
                        .map(|(v, m, n)| (v.0, m, n, a.run_policy_at(i).expect("policy")))
                })
                .collect()
        }),
        cow_parent: s.cow_page_count_for_asid(asid),
        cow_total: s.cow_page_count(),
        spaces: s.with_user_spaces(|spaces| spaces.live_count()),
        tasks: s.with_tcbs(|t| t.iter().flatten().count()),
        parent_caps: s
            .snapshot_live_capabilities_for_task(PARENT)
            .expect("caps")
            .into_iter()
            .map(|(c, v)| (CapId(c.0), v))
            .collect(),
        objects: s.with_memory_state(|m| m.memory_objects.iter().flatten().copied().collect()),
        free_frames: s.with_memory_state(|m| m.frame_allocator.free_frames()),
        envelopes: s.with_ipc_state(|ipc| {
            ipc.transfer_envelopes
                .iter()
                .enumerate()
                .filter_map(|(i, e)| e.map(|e| (i, e)))
                .collect()
        }),
        queued: s.with_ipc_state(|ipc| {
            ipc.endpoints
                .iter()
                .map(|e| e.as_ref().map_or(0, |e| super::kernel_ref(e).queued()))
                .collect()
        }),
        cnodes: s.with_capability_state(|c| c.cnode_spaces.iter().flatten().count()),
    })
}

/// Where the production transaction is stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// Write-protected and shared; no CPU has been told.
    Cloned,
    BeforeCapSnapshot,
    AfterCapSnapshot,
    BeforePublish,
    AfterPublish,
}

/// The step that fails, as its owner is allowed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fault {
    Reservation,
    Shootdown,
    Delegation(usize),
    Publish,
    Enqueue,
}

/// The production split owners, stopping between steps.
struct Paused<'k, 'h> {
    inner: SharedSpawnOwners<'k>,
    fault: Option<Fault>,
    delegations: usize,
    protected_pages: usize,
    visited: RefCell<Vec<Step>>,
    act: RefCell<&'h mut dyn FnMut(Step)>,
}

impl Paused<'_, '_> {
    fn at(&self, step: Step) {
        self.visited.borrow_mut().push(step);
        (self.act.borrow_mut())(step);
    }
}

/// Fork with `act` run at every step and `fault` injected.
fn fork_paused(
    k: &SharedKernel,
    fault: Option<Fault>,
    act: &mut dyn FnMut(Step),
) -> (Result<u64, KernelError>, Vec<Step>, usize) {
    fork_paused_by(k, PARENT, CPU0, fault, act)
}

/// The same for the thread `tid`, running on `cpu`.
pub(super) fn fork_paused_by(
    k: &SharedKernel,
    tid: u64,
    cpu: CpuId,
    fault: Option<Fault>,
    act: &mut dyn FnMut(Step),
) -> (Result<u64, KernelError>, Vec<Step>, usize) {
    let mut owners = Paused {
        inner: SharedSpawnOwners {
            shared: k,
            spawner_tid: Some(tid),
            spawner_cnode: k.task_cnode_split(tid),
            cpu,
        },
        fault,
        delegations: 0,
        protected_pages: 0,
        visited: RefCell::new(Vec::new()),
        act: RefCell::new(act),
    };
    let r = fork_process_cow(&mut owners, tid, None);
    (r, owners.visited.into_inner(), owners.protected_pages)
}

impl SpawnTxnOwners for Paused<'_, '_> {
    fn current_cpu(&self) -> CpuId {
        self.inner.current_cpu()
    }
    fn current_tid(&self) -> Option<u64> {
        self.inner.current_tid()
    }
    fn current_task_cnode(&self) -> Option<CNodeId> {
        self.inner.current_task_cnode()
    }
    fn capacity_limits(&self) -> RuntimeCapacityConfig {
        self.inner.capacity_limits()
    }
    fn task_status(&self, tid: u64) -> Option<TaskStatus> {
        self.inner.task_status(tid)
    }
    fn live_task_count(&self) -> usize {
        self.inner.live_task_count()
    }
    fn allocate_thread_id(&mut self) -> Result<u64, KernelError> {
        self.inner.allocate_thread_id()
    }
    fn stamp_spawn_generation(&mut self) -> u64 {
        self.inner.stamp_spawn_generation()
    }
    fn insert_reservation(
        &mut self,
        tid: u64,
        reservation: crate::kernel::task::SpawnReservation,
    ) -> Option<usize> {
        if self.fault == Some(Fault::Reservation) {
            return None;
        }
        self.inner.insert_reservation(tid, reservation)
    }
    fn clear_reservation_at(&mut self, index: usize) {
        self.inner.clear_reservation_at(index)
    }
    fn provision_default_kernel_context(&mut self, tid: u64) -> Result<(), KernelError> {
        self.inner.provision_default_kernel_context(tid)
    }
    fn release_kernel_context(&mut self, tid: u64) {
        self.inner.release_kernel_context(tid)
    }
    fn validate_cancellable(
        &mut self,
        token: &SpawnReservationToken,
    ) -> Result<(usize, u64), ReservationRefusal> {
        self.inner.validate_cancellable(token)
    }
    fn claim_reservation(
        &mut self,
        token: &SpawnReservationToken,
    ) -> Result<SpawnBaseline, ReservationRefusal> {
        self.inner.claim_reservation(token)
    }
    fn restore_after_failed_spawn(
        &mut self,
        token: &SpawnReservationToken,
        baseline: SpawnBaseline,
    ) -> bool {
        self.inner.restore_after_failed_spawn(token, baseline)
    }
    fn bind_spawned_task_asid(&mut self, tid: u64, asid: Asid) -> Result<(), KernelError> {
        self.inner.bind_spawned_task_asid(tid, asid)
    }
    fn publish_spawned_image(
        &mut self,
        reservation: &SpawnReservationToken,
        publication: &SpawnedImagePublication,
    ) -> Result<(), ReservationRefusal> {
        self.inner.publish_spawned_image(reservation, publication)
    }
    fn live_tcb_count_for(&self, tid: u64) -> usize {
        self.inner.live_tcb_count_for(tid)
    }
    fn is_zombie(&self, tid: u64) -> bool {
        self.inner.is_zombie(tid)
    }
    fn thread_kernel_stack_top(&self, tid: u64) -> u64 {
        self.inner.thread_kernel_stack_top(tid)
    }
    fn thread_kernel_context_initialized(&self, tid: u64) -> bool {
        self.inner.thread_kernel_context_initialized(tid)
    }
    fn initialize_thread_kernel_switch_frame(
        &mut self,
        tid: u64,
        entry: usize,
    ) -> Result<(), KernelError> {
        self.inner.initialize_thread_kernel_switch_frame(tid, entry)
    }
    fn enqueue_on_cpu(&mut self, cpu: CpuId, tid: u64) -> Result<CpuId, KernelError> {
        if self.fault == Some(Fault::Enqueue) {
            return Err(KernelError::TaskTableFull);
        }
        self.inner.enqueue_on_cpu(cpu, tid)
    }
    fn enqueue_balanced(&mut self, tid: u64) -> Result<CpuId, KernelError> {
        if self.fault == Some(Fault::Enqueue) {
            return Err(KernelError::TaskTableFull);
        }
        self.inner.enqueue_balanced(tid)
    }
    fn provision_process_cnode(
        &mut self,
        request: &ProcessCNodeRequest,
    ) -> Result<ProcessCNodeGrant, KernelError> {
        self.inner.provision_process_cnode(request)
    }
    fn release_process_cnode_grant(
        &mut self,
        request: &ProcessCNodeRequest,
        grant: &ProcessCNodeGrant,
    ) {
        self.inner.release_process_cnode_grant(request, grant)
    }
    fn reap_process_cnode_if_unused(&mut self, pid: u64) -> bool {
        self.inner.reap_process_cnode_if_unused(pid)
    }
    fn task_cnode(&self, tid: u64) -> Option<CNodeId> {
        self.inner.task_cnode(tid)
    }
    fn set_process_cnode_for_pid(&mut self, pid: u64, cnode: CNodeId) -> Result<(), KernelError> {
        self.inner.set_process_cnode_for_pid(pid, cnode)
    }
    fn mint_capability_in_cnode(
        &mut self,
        cnode: CNodeId,
        capability: Capability,
    ) -> Result<CapId, KernelError> {
        self.inner.mint_capability_in_cnode(cnode, capability)
    }
    fn provisional_cap_token(
        &mut self,
        cnode: CNodeId,
        cap: CapId,
    ) -> Result<ProvisionalCap, KernelError> {
        self.inner.provisional_cap_token(cnode, cap)
    }
    fn collect_cap_link_closure(&mut self, cap: CapId) -> Option<(LinkClosure, usize)> {
        self.inner.collect_cap_link_closure(cap)
    }
    fn resolve_link_pids(&self, links: &LinkClosure) -> ResolvedLinkPids {
        self.inner.resolve_link_pids(links)
    }
    fn release_provisional_cap(
        &mut self,
        token: &ProvisionalCap,
        links: &LinkClosure,
        resolved: &ResolvedLinkPids,
    ) -> ProvisionalCapRelease {
        self.inner.release_provisional_cap(token, links, resolved)
    }
    fn delegate_capability(
        &mut self,
        source_tid: u64,
        source_cap: CapId,
        dest_tid: u64,
        rights: CapRights,
    ) -> Result<DelegationGrant, KernelError> {
        self.inner
            .delegate_capability(source_tid, source_cap, dest_tid, rights)
    }
    fn delegate_inherited_capability(
        &mut self,
        source_tid: u64,
        source_cap: CapId,
        dest_tid: u64,
        rights: CapRights,
    ) -> Result<DelegationGrant, KernelError> {
        self.delegations += 1;
        if self.fault == Some(Fault::Delegation(self.delegations)) {
            return Err(KernelError::CapabilityFull);
        }
        self.inner
            .delegate_inherited_capability(source_tid, source_cap, dest_tid, rights)
    }
    fn release_delegation(&mut self, grant: &DelegationGrant) -> bool {
        self.inner.release_delegation(grant)
    }
    fn provision_service_endpoint(
        &mut self,
        request: &ServiceEndpointRequest,
    ) -> Result<ServiceEndpointGrant, KernelError> {
        self.inner.provision_service_endpoint(request)
    }
    fn remove_unpublished_endpoint(&mut self, index: usize, generation: u64) -> EndpointRemoval {
        self.inner.remove_unpublished_endpoint(index, generation)
    }
    fn provision_image(
        &mut self,
        request: &ImageProvisionRequest<'_>,
    ) -> Result<ProvisionToken, KernelError> {
        self.inner.provision_image(request)
    }
    fn rollback_provision(&mut self, asid: Asid, phase: &'static str, err: KernelError) {
        self.inner.rollback_provision(asid, phase, err)
    }
    fn address_space_exists(&self, asid: Asid) -> bool {
        self.inner.address_space_exists(asid)
    }
    fn destroy_unresident_address_space(&mut self, asid: Asid) -> bool {
        self.inner.destroy_unresident_address_space(asid)
    }
    fn destroy_live_address_space(&mut self, asid: Asid) -> bool {
        self.inner.destroy_live_address_space(asid)
    }
    fn asid_carrier_tid(&self, asid: Asid) -> Option<u64> {
        self.inner.asid_carrier_tid(asid)
    }
    fn allocate_user_stack_with_guard(
        &mut self,
        tid: u64,
        pages: usize,
    ) -> Result<VirtAddr, KernelError> {
        self.inner.allocate_user_stack_with_guard(tid, pages)
    }
    fn copy_to_user(&mut self, asid: Asid, va: VirtAddr, bytes: &[u8]) -> Result<(), KernelError> {
        self.inner.copy_to_user(asid, va, bytes)
    }
    fn fork_parent_snapshot(
        &mut self,
        tid: u64,
    ) -> Option<crate::kernel::syscall::fork_txn::ForkParentFacts> {
        self.inner.fork_parent_snapshot(tid)
    }
    fn snapshot_inheritable_caps(
        &self,
        tid: u64,
    ) -> Result<crate::kernel::syscall::fork_txn::InheritableCaps, KernelError> {
        self.at(Step::BeforeCapSnapshot);
        let caps = self.inner.snapshot_inheritable_caps(tid)?;
        self.at(Step::AfterCapSnapshot);
        Ok(caps)
    }
    fn clone_address_space_cow(
        &mut self,
        parent_asid: Asid,
        generation: u64,
    ) -> Result<CowCloneToken, KernelError> {
        let token = self
            .inner
            .clone_address_space_cow(parent_asid, generation)?;
        self.at(Step::Cloned);
        Ok(token)
    }
    fn complete_cow_shootdown(&mut self, plan: &super::cow_clone::CowShootdownPlan) -> bool {
        self.protected_pages = plan.pages();
        self.inner.complete_cow_shootdown(plan) && self.fault != Some(Fault::Shootdown)
    }
    fn rollback_cow_clone(&mut self, token: &CowCloneToken) -> CowCloneRollback {
        self.inner.rollback_cow_clone(token)
    }
    fn publish_forked_child(
        &mut self,
        reservation: &SpawnReservationToken,
        publication: &crate::kernel::syscall::fork_txn::ForkChildPublication,
    ) -> Result<(), crate::kernel::syscall::fork_txn::ForkPublishRefusal> {
        self.at(Step::BeforePublish);
        if self.fault == Some(Fault::Publish) {
            return Err(ReservationRefusal::TaskMissing.into());
        }
        let published = self.inner.publish_forked_child(reservation, publication);
        if published.is_ok() {
            self.at(Step::AfterPublish);
        }
        published
    }
    fn reserved_cnode_slot_total(&self) -> usize {
        self.inner.reserved_cnode_slot_total()
    }
    fn cnode_capacity_breakdown(&self) -> alloc::vec::Vec<(u64, usize, usize)> {
        self.inner.cnode_capacity_breakdown()
    }
    fn remove_published_fork_child(&mut self, tid: u64) -> bool {
        self.inner.remove_published_fork_child(tid)
    }
}

// ── 1. The object and its mappings ───────────────────────────────────────────────────────────

/// Mode `0x3` creates an excluded object on both routes: one object, one capability, its policy on
/// the object and on every page; mode `0x1` stays ordinary; NR 4 gives everything back.
#[test]
fn nr13_mode_3_creates_an_excluded_object_on_both_routes() {
    big_stack(|| {
        for split in [false, true] {
            let k = parent();
            let before = world(&k);
            let x = object_via(&k, split, 0x60_0000, 3, EXCLUDED);
            let y = object_via(&k, split, 0x70_0000, 2, ORDINARY);
            assert_eq!(excluded_count(&k), 1, "split={split}");
            for (o, want) in [(x, ForkPolicy::Excluded), (y, ForkPolicy::Ordinary)] {
                let got = k.with(|s| {
                    s.with_memory_state(|m| {
                        m.memory_objects
                            .iter()
                            .flatten()
                            .find(|e| e.id == o.id)
                            .map(|e| (e.fork_policy, e.len))
                    })
                });
                assert_eq!(got, Some((want, o.pages * PG)));
                assert_eq!(refs(&k, o.id), Some((1, o.pages as u32, 0)));
                for p in 0..o.pages {
                    assert_eq!(policy(&k, PARENT, o.base + p * PG), Some(want));
                }
            }
            release(&k, x);
            assert_eq!(excluded_count(&k), 0);
            release(&k, y);
            assert_eq!(world(&k), before, "split={split}: everything is back");
        }
    });
}

/// With bit 0 clear, bit 1 is ignored as it always was: no object capability, ordinary memory.
#[test]
fn nr13_bit_1_without_bit_0_is_still_ignored() {
    big_stack(|| {
        for split in [false, true] {
            let k = parent();
            let f = nr13(&k, split, 0x60_0000, 2, VM_ANON_F_FORK_EXCLUDED);
            assert_eq!(f.ret2(), 0);
            assert_eq!(policy(&k, PARENT, 0x60_0000), Some(ForkPolicy::Ordinary));
            assert_eq!(excluded_count(&k), 0);
        }
    });
}

// ── 2. What a fork does ──────────────────────────────────────────────────────────────────────

/// The parent keeps an excluded object exactly as it was and the child has nothing of it.
fn assert_excluded(k: &SharedKernel, child: u64, o: Obj, before: &World) {
    for p in 0..o.pages {
        let va = o.base + p * PG;
        let m = page(k, PARENT, va).expect("the parent keeps its page");
        assert_eq!(m.phys.0, o.phys + (p * PG) as u64, "on its frame");
        assert!(m.flags.write, "with its permission");
        assert!(!cow(k, PARENT, va), "and no mark");
        assert_eq!(page(k, child, va), None, "the child has no page here");
        assert!(!cow(k, child, va));
    }
    assert!(!objects_held(k, child).contains(&o.id), "nor a capability");
    let was = before.objects.iter().find(|e| e.id == o.id).expect("was");
    assert_eq!(
        refs(k, o.id),
        Some((was.cap_refcount, was.map_refcount, was.pin_refcount)),
        "no reference was taken"
    );
}

/// The parent and the child share an ordinary object copy-on-write.
fn assert_shared(k: &SharedKernel, child: u64, o: Obj) {
    for p in 0..o.pages {
        let va = o.base + p * PG;
        for tid in [PARENT, child] {
            let m = page(k, tid, va).expect("both have the page");
            assert_eq!(m.phys.0, o.phys + (p * PG) as u64);
            assert!(
                !m.flags.write && cow(k, tid, va),
                "tid {tid}: copy-on-write"
            );
        }
    }
    assert!(objects_held(k, child).contains(&o.id));
    assert_eq!(
        refs(k, o.id).map(|r| (r.0, r.1)),
        Some((2, 2 * o.pages as u32))
    );
}

/// Adjacent objects, in address and in physical memory, with the same permissions, in both orders:
/// the case where runs would merge if nothing kept them apart.
#[test]
fn adjacent_objects_keep_their_own_policy_in_both_orders() {
    big_stack(|| {
        for split in [false, true] {
            for order in [
                [ORDINARY, EXCLUDED, ORDINARY, EXCLUDED],
                [EXCLUDED, ORDINARY, EXCLUDED, ORDINARY],
                [EXCLUDED, EXCLUDED, ORDINARY, ORDINARY],
            ] {
                let k = parent();
                let mut objects = Vec::new();
                let mut va = 0x60_0000;
                for (i, mode) in order.into_iter().enumerate() {
                    let o = object_via(&k, split, va, 1 + i % 3, mode);
                    va += o.pages * PG;
                    objects.push((o, mode));
                }
                assert!(
                    objects
                        .windows(2)
                        .all(|w| { w[0].0.phys + (w[0].0.pages * PG) as u64 == w[1].0.phys }),
                    "the frames are adjacent too, or this shows nothing"
                );
                let before = world(&k);
                let child = fork_by(&k, split).expect("fork");
                for (o, mode) in objects {
                    if mode == EXCLUDED {
                        assert_excluded(&k, child, o, &before);
                    } else {
                        assert_shared(&k, child, o);
                    }
                }
            }
        }
    });
}

/// Interior pages, a partial unmap, a remap of the hole and a read-only alias elsewhere: each page
/// follows its own object, whatever the shape of the runs.
#[test]
fn splits_remaps_and_aliases_follow_the_object() {
    big_stack(|| {
        let k = parent();
        let x = object(&k, 0x60_0000, 5, EXCLUDED);
        let hole = x.base + 2 * PG;
        let alias = 0x90_0000;
        k.with(|s| {
            let asid = s.task_asid(PARENT).expect("asid");
            s.unmap_user_page_in_asid(asid, VirtAddr(hole as u64))
                .expect("unmap the middle page");
            // An interior page of the excluded object, read-only, at another address.
            s.map_user_page_in_asid_raw(
                asid,
                VirtAddr(alias as u64),
                Mapping {
                    phys: PhysAddr(x.phys + 3 * PG as u64),
                    flags: USER_RO,
                },
            )
            .expect("alias");
        });
        // An ordinary object fills the hole.
        let y = object(&k, hole, 1, ORDINARY);
        assert_eq!(policy(&k, PARENT, alias), Some(ForkPolicy::Excluded));
        assert_eq!(policy(&k, PARENT, hole), Some(ForkPolicy::Ordinary));
        assert_eq!(refs(&k, x.id), Some((1, 5, 0)), "four pages and the alias");

        let child = fork_split(&k).expect("fork");
        assert_shared(&k, child, y);
        for va in [0, 1, 3, 4]
            .map(|p| x.base + p * PG)
            .into_iter()
            .chain([alias])
        {
            assert_eq!(page(&k, child, va), None, "{va:#x}");
            assert!(!cow(&k, PARENT, va), "{va:#x}");
        }
        assert!(page(&k, PARENT, x.base).expect("kept").flags.write);
        assert!(
            !page(&k, PARENT, alias).expect("kept").flags.write,
            "still read-only"
        );
        assert_eq!(refs(&k, x.id), Some((1, 5, 0)));
    });
}

/// The write-protection of a fork, and so its invalidation, covers ordinary pages only.
#[test]
fn the_shootdown_covers_only_ordinary_pages() {
    big_stack(|| {
        let k = parent();
        object(&k, 0x60_0000, 4, EXCLUDED);
        let (r, _, protected) = fork_paused(&k, None, &mut |_| {});
        r.expect("fork");
        assert_eq!(protected, 0, "nothing was write-protected");
        object(&k, 0x70_0000, 3, ORDINARY);
        let (r, _, protected) = fork_paused(&k, None, &mut |_| {});
        r.expect("fork");
        assert_eq!(protected, 3, "the ordinary pages alone");
    });
}

/// Exclusion belongs to the object: a copy given to the child on purpose is mapped and used there,
/// and the child's own fork leaves it out again.
#[test]
fn a_deliberate_grant_to_the_child_works_and_its_own_fork_excludes_again() {
    big_stack(|| {
        let k = parent();
        let x = object(&k, 0x60_0000, 1, EXCLUDED);
        let child = fork_split(&k).expect("fork");
        let caps_before = objects_held(&k, child).len();
        let copy = k.with(|s| {
            let copy = s
                .grant_capability_task_to_task(PARENT, x.cap, child)
                .expect("an explicit delegation is legal");
            let asid = s.task_asid(child).expect("child asid");
            s.map_user_page_in_asid_raw(
                asid,
                VirtAddr(0xA0_0000),
                Mapping {
                    phys: PhysAddr(x.phys),
                    flags: PageFlags::USER_RW,
                },
            )
            .expect("the child maps it");
            copy
        });
        assert_eq!(object_named(&k, child, copy), Some(x.id));
        assert_eq!(objects_held(&k, child).len(), caps_before + 1);
        assert_eq!(refs(&k, x.id), Some((2, 2, 0)));

        let grandchild = k
            .with(|s| s.fork_user_process_cow(child, None))
            .expect("the child forks");
        assert_eq!(page(&k, grandchild, 0xA0_0000), None);
        assert!(!objects_held(&k, grandchild).contains(&x.id));
        assert!(page(&k, child, 0xA0_0000).expect("kept").flags.write);
        assert_eq!(refs(&k, x.id), Some((2, 2, 0)));
    });
}

/// The object outlives nothing it should not: with a child alive the parent's NR 4 returns the
/// frames at once, and a new owner of them is ordinary.
#[test]
fn the_parent_can_release_and_reuse_the_frames_while_the_child_lives() {
    big_stack(|| {
        let k = parent();
        let x = object(&k, 0x60_0000, 4, EXCLUDED);
        let free = world(&k).free_frames;
        let child = fork_split(&k).expect("fork");
        release(&k, x);
        assert_eq!(refs(&k, x.id), None, "the object is gone");
        assert_eq!(excluded_count(&k), 0);
        assert!(live(&k, child));
        let y = object(&k, 0x80_0000, 4, ORDINARY);
        assert_eq!(y.phys, x.phys, "the same frames, or this shows nothing");
        assert_eq!(world(&k).free_frames, free);
        assert_eq!(policy(&k, PARENT, y.base), Some(ForkPolicy::Ordinary));
        assert_eq!(page(&k, child, x.base), None);
    });
}

/// NR 22 gives up one capability slot and keeps the mapping; the object stays excluded.
#[test]
fn relinquishing_the_capability_keeps_the_mapping_excluded() {
    big_stack(|| {
        let k = parent();
        let x = object(&k, 0x60_0000, 2, EXCLUDED);
        let mut f = TrapFrame::new(
            Syscall::CapRelinquish as usize,
            [x.cap.0 as usize, 0, 0, 0, 0, 0],
        );
        k.with(|s| s.handle_trap(super::Trap::Syscall, Some(&mut f)))
            .expect("NR 22");
        assert_eq!(refs(&k, x.id), Some((0, 2, 0)));
        let before = world(&k);
        let child = fork_split(&k).expect("fork");
        assert_excluded(&k, child, x, &before);
    });
}

/// A child's run budget counts only what it is given: a parent at the table's capacity forks, and
/// the child's table has room for exactly the difference.
#[test]
fn run_budgets_at_capacity() {
    big_stack(|| {
        let k = parent();
        let asid = asid_of(&k, PARENT);
        let x = object(&k, 0x60_0000, 8, EXCLUDED);
        let y = object(&k, 0x70_0000, 8, ORDINARY);
        let runs = |k: &SharedKernel, asid: Asid| {
            k.with(|s| {
                s.with_user_spaces(|spaces| {
                    let a = spaces.get(asid).expect("space");
                    (0..).take_while(|i| a.run_at(*i).is_some()).count()
                })
            })
        };
        // Fill the table with single-page runs: every second page, alternating the two objects.
        let mut va = 0x4000_0000u64;
        let mut n = 0u64;
        let refused = loop {
            let o = if n % 2 == 0 { x } else { y };
            let r = k.with(|s| {
                s.map_user_page_in_asid_raw(
                    asid,
                    VirtAddr(va),
                    Mapping {
                        phys: PhysAddr(o.phys + (n % 8) * PG as u64),
                        flags: USER_RO,
                    },
                )
            });
            if let Err(e) = r {
                break e;
            }
            va += 2 * PG as u64;
            n += 1;
        };
        assert_eq!(refused, KernelError::Vm(crate::kernel::vm::VmError::Full));
        let max = crate::kernel::vm::MAX_MAPPINGS;
        assert_eq!(runs(&k, asid), max, "the parent's table is full");
        let before = world(&k);
        let child = fork_split(&k).expect("a full parent forks");
        let excluded = before
            .runs
            .iter()
            .filter(|r| r.3 == ForkPolicy::Excluded)
            .count();
        assert!(excluded > max / 3);
        assert_eq!(runs(&k, asid_of(&k, child)), max - excluded);
        assert_eq!(runs(&k, asid), max, "no run of the parent was split");
    });
}

// ── 3. Refusals before anything is written ───────────────────────────────────────────────────

/// Disagreement between the page table and the objects, in every form, refuses the fork before
/// anything changes, on both routes.
#[test]
fn inconsistent_ownership_is_refused_before_any_mutation() {
    big_stack(|| {
        let break_it: [(&str, fn(&mut KernelState, Asid, Obj, Obj)); 6] = [
            ("excluded page mapped as ordinary", |s, asid, x, _| {
                s.with_user_spaces_mut(|spaces| {
                    let a = spaces.get_mut(asid).expect("space");
                    let m = a.resolve(VirtAddr(x.base as u64)).expect("mapped");
                    a.map_page(VirtAddr(0xB0_0000), m).expect("forged");
                });
            }),
            ("ordinary page mapped as excluded", |s, asid, _, y| {
                s.with_user_spaces_mut(|spaces| {
                    let a = spaces.get_mut(asid).expect("space");
                    let m = a.resolve(VirtAddr(y.base as u64)).expect("mapped");
                    a.map_page_with_policy(VirtAddr(0xB0_0000), m, ForkPolicy::Excluded)
                        .expect("forged");
                });
            }),
            ("excluded page past its object's end", |s, asid, x, _| {
                s.with_user_spaces_mut(|spaces| {
                    let a = spaces.get_mut(asid).expect("space");
                    let mut m = a.resolve(VirtAddr(x.base as u64)).expect("mapped");
                    m.phys = PhysAddr(x.phys + (x.pages * PG) as u64);
                    a.map_page_with_policy(
                        VirtAddr((x.base + x.pages * PG) as u64),
                        m,
                        ForkPolicy::Excluded,
                    )
                    .expect("forged");
                });
            }),
            ("excluded page marked copy-on-write", |s, asid, x, _| {
                s.with_memory_state_mut(|m| {
                    super::cow_clone::mark_cow_page_locked(m, asid, VirtAddr((x.base + PG) as u64))
                        .expect("mark");
                });
            }),
            ("two owners of an excluded frame", |s, _, x, y| {
                s.with_memory_state_mut(|m| {
                    m.memory_objects
                        .iter_mut()
                        .flatten()
                        .find(|e| e.id == y.id)
                        .expect("y")
                        .phys = PhysAddr(x.phys + PG as u64);
                });
            }),
            ("a wrong count of excluded objects", |s, _, _, _| {
                s.with_memory_state_mut(|m| m.excluded_objects += 1);
            }),
        ];
        for (name, forge) in break_it {
            for split in [false, true] {
                let k = parent();
                let x = object(&k, 0x60_0000, 3, EXCLUDED);
                let y = object(&k, 0x70_0000, 3, ORDINARY);
                k.with(|s| {
                    let asid = s.task_asid(PARENT).expect("asid");
                    forge(s, asid, x, y);
                });
                let before = world(&k);
                assert_eq!(
                    fork_by(&k, split),
                    Err(KernelError::WrongObject),
                    "{name}, split={split}"
                );
                assert_eq!(world(&k), before, "{name}, split={split}");
            }
        }
    });
}

/// Borrowed initramfs slices (which may overlap each other), and frames no object describes, are
/// legitimately ordinary and keep forking next to excluded memory.
#[test]
fn borrowed_and_undescribed_frames_still_fork() {
    big_stack(|| {
        let k = parent();
        let x = object(&k, 0x60_0000, 2, EXCLUDED);
        let (borrowed, raw) = k.with(|s| {
            let asid = s.task_asid(PARENT).expect("asid");
            let borrowed = 0x7000_0000u64;
            for (start, id_len) in [(borrowed, 3 * PG), (borrowed + PG as u64, 2 * PG)] {
                s.with_memory_state_mut(|m| {
                    KernelState::create_memory_object_slot_locked(
                        m,
                        PhysAddr(start),
                        id_len,
                        super::defs::MemoryObjectKind::InitramfsFileSlice {
                            initrd_offset: 0,
                            file_len: id_len as u64,
                        },
                        64,
                    )
                })
                .expect("borrowed slice");
            }
            let raw = s.alloc_user_data_frame().expect("frame");
            for (va, phys) in [(0x62_0000, borrowed + PG as u64), (0x63_0000, raw)] {
                s.map_user_page_in_asid_raw(
                    asid,
                    VirtAddr(va),
                    Mapping {
                        phys: PhysAddr(phys),
                        flags: USER_RO,
                    },
                )
                .expect("map");
            }
            (borrowed, raw)
        });
        let before = world(&k);
        let child = fork_split(&k).expect("fork");
        assert_eq!(
            page(&k, child, 0x62_0000).map(|m| m.phys.0),
            Some(borrowed + PG as u64)
        );
        assert_eq!(page(&k, child, 0x63_0000).map(|m| m.phys.0), Some(raw));
        assert_excluded(&k, child, x, &before);
    });
}

// ── 4. Rollback ──────────────────────────────────────────────────────────────────────────────

/// Every step that can fail after the clone, on the production split transaction: everything the
/// fork touched is back, the pinned excluded object was never touched, and the next fork works.
#[test]
fn a_fork_that_fails_at_any_step_leaves_no_trace() {
    big_stack(|| {
        for fault in [
            Fault::Reservation,
            Fault::Shootdown,
            Fault::Delegation(1),
            Fault::Delegation(2),
            Fault::Publish,
            Fault::Enqueue,
        ] {
            let k = parent();
            let x = object(&k, 0x60_0000, 2, EXCLUDED);
            object(&k, 0x60_0000 + 2 * PG, 2, ORDINARY);
            object(&k, 0x70_0000, 1, ORDINARY);
            // Input and output in progress: the excluded object is pinned.
            k.with(|s| {
                s.with_memory_state_mut(|m| {
                    m.memory_objects
                        .iter_mut()
                        .flatten()
                        .find(|e| e.id == x.id)
                        .expect("x")
                        .pin_refcount = 1;
                })
            });
            let before = world(&k);
            let (r, _, _) = fork_paused(&k, Some(fault), &mut |_| {});
            assert!(r.is_err(), "{fault:?}");
            assert_eq!(world(&k), before, "{fault:?}");
            let child = fork_split(&k).expect("and the next one works");
            assert_excluded(&k, child, x, &before);
        }
    });
}

/// A clone that runs out of mark space part-way, on both routes.
#[test]
fn a_clone_that_fails_part_way_never_touched_the_excluded_pages() {
    big_stack(|| {
        for split in [false, true] {
            for limit in 0..6 {
                let k = parent();
                object(&k, 0x60_0000, 1, ORDINARY);
                object(&k, 0x60_0000 + PG, 2, EXCLUDED);
                object(&k, 0x60_0000 + 3 * PG, 2, ORDINARY);
                let before = world(&k);
                k.with(|s| {
                    s.with_memory_state_mut(|m| m.cow_page_capacity_limit = Some(limit));
                });
                assert_eq!(fork_by(&k, split), Err(KernelError::MemoryObjectFull));
                k.with(|s| s.with_memory_state_mut(|m| m.cow_page_capacity_limit = None));
                assert_eq!(world(&k), before, "split={split} limit={limit}");
            }
        }
    });
}

/// A sibling writes an ordinary page while the fork is in progress and gets its private copy; then
/// the fork fails. The page stays on the private frame with the sibling's bytes: the rollback must
/// not bring the old frame, or the old bytes, back. The excluded page never moved.
#[test]
fn a_sibling_write_survives_a_failed_fork_on_its_private_frame() {
    big_stack(|| {
        let k = parent();
        let x = object(&k, 0x60_0000, 1, EXCLUDED);
        let y = object(&k, 0x60_0000 + PG, 1, ORDINARY);
        let asid = asid_of(&k, PARENT);
        let write = |va: usize, b: u8| {
            k.with(|s| s.write_user_memory_for_asid(asid, va, &[b; 8]))
                .expect("write")
        };
        let read = |va: usize| {
            k.with(|s| s.read_user_memory_for_asid(asid, va, 8))
                .expect("read")[0]
        };
        write(x.base, 0x11);
        write(y.base, 0x22);
        let mut private = 0;
        let (r, _, _) = fork_paused(&k, Some(Fault::Enqueue), &mut |step| {
            if step == Step::BeforePublish {
                assert!(cow(&k, PARENT, y.base));
                let outcome = k.cow_recover_private_copy_split(super::PageFaultFacts {
                    cpu: CPU0,
                    tid: PARENT,
                    asid,
                    page: VirtAddr(y.base as u64),
                    access: crate::kernel::trap::FaultAccess::Write,
                    mapping_present: true,
                    mapping_writable: false,
                    mapping_readable: true,
                    cow_marked: true,
                    demand_region: false,
                });
                assert_eq!(outcome.reason(), "committed");
                private = page(&k, PARENT, y.base).expect("mapped").phys.0;
                write(y.base, 0x33);
                // Excluded memory is written in place: it was never protected.
                assert!(page(&k, PARENT, x.base).expect("mapped").flags.write);
                write(x.base, 0x44);
            }
        });
        assert!(r.is_err());
        assert_ne!(private, y.phys, "the sibling's write moved the page");
        let now = page(&k, PARENT, y.base).expect("mapped");
        assert_eq!(now.phys.0, private, "and it stays moved");
        assert!(now.flags.write && !cow(&k, PARENT, y.base));
        assert_eq!(read(y.base), 0x33, "no stale byte came back");
        assert_eq!(page(&k, PARENT, x.base).map(|m| m.phys.0), Some(x.phys));
        assert_eq!(read(x.base), 0x44);
        assert_eq!(refs(&k, x.id), Some((1, 1, 0)));
    });
}

/// A remote CPU that cannot acknowledge an invalidation still stops a fork that owes one, and no
/// longer matters when every writable page is excluded.
#[test]
fn an_unacknowledged_invalidation_refuses_only_a_fork_that_owes_one() {
    big_stack(|| {
        let k = parent();
        let asid = asid_of(&k, PARENT);
        k.with(|s| {
            s.bring_up_cpu(CPU1).expect("online");
            s.register_task(3).expect("observer");
            s.bind_task_asid(3, asid).expect("bind");
            s.enqueue_on_cpu(CPU1, 3).expect("enqueue");
            assert_eq!(s.dispatch_next_on_cpu(CPU1), Some(3));
        });
        let x = object(&k, 0x60_0000, 2, EXCLUDED);
        let before = world(&k);
        let child = fork_split(&k).expect("nothing to invalidate");
        assert_excluded(&k, child, x, &before);
        object(&k, 0x70_0000, 1, ORDINARY);
        let before = world(&k);
        assert_eq!(fork_split(&k), Err(KernelError::WouldBlock));
        assert_eq!(world(&k), before);
        // And the release of excluded memory that CPU 1 may still translate keeps its frames.
        let mut f = TrapFrame::new(
            Syscall::TransferRelease as usize,
            [x.cap.0 as usize, x.base, x.pages * PG, 0, 0, 0],
        );
        let r = crate::kernel::syscall_split::try_split_dispatch_into_frame(&k, CPU0, &mut f)
            .legacy()
            .expect("the split route serves NR 4");
        assert!(
            r.is_ok(),
            "the range is unmapped; the quarantine is the kernel's"
        );
        assert_eq!(page(&k, PARENT, x.base), None);
        assert!(
            refs(&k, x.id).is_some(),
            "the object is quarantined, not freed"
        );
        for p in 0..x.pages {
            let phys = x.phys + (p * PG) as u64;
            assert!(
                k.with(|s| s.with_memory_state(|m| m.frame_allocator.frame_refcount(phys)))
                    .unwrap_or(0)
                    > 0,
                "frame {p} is not reused under a stale translation"
            );
        }
        assert_eq!(excluded_count(&k), 1);
    });
}

// ── 5. Capabilities ──────────────────────────────────────────────────────────────────────────

/// The recheck at the commit of a reference, on both routes: the fork's delegation of excluded
/// memory is taken back whole, an ordinary one stands, and an explicit delegation is unaffected.
#[test]
fn the_reference_commit_asks_again() {
    big_stack(|| {
        for split in [false, true] {
            let k = parent();
            let x = object(&k, 0x60_0000, 1, EXCLUDED);
            let y = object(&k, 0x70_0000, 1, ORDINARY);
            k.with(|s| s.register_task(5)).expect("dest");
            let delegate = |cap: CapId, inherited: bool| {
                let rights = CapRights::READ | CapRights::MAP;
                let on = |o: &mut dyn FnMut(&mut dyn Delegate) -> _| {
                    if split {
                        o(&mut owners_of(&k))
                    } else {
                        k.with(|s| o(&mut BroadSpawnOwners { kernel: s }))
                    }
                };
                on(&mut |o| o.delegate(cap, rights, inherited))
            };
            let before = world(&k);
            assert_eq!(delegate(x.cap, true), Err(KernelError::WrongObject));
            assert_eq!(world(&k), before, "split={split}: nothing is left of it");
            assert_eq!(objects_held(&k, 5), Vec::<u64>::new());
            delegate(y.cap, true).expect("ordinary memory is inherited");
            delegate(x.cap, false).expect("an explicit delegation is legal");
            assert_eq!(objects_held(&k, 5), [y.id, x.id]);
            assert_eq!(refs(&k, x.id), Some((2, 1, 0)));
        }
    });
}

/// The two delegations, for either owner set.
trait Delegate {
    fn delegate(
        &mut self,
        cap: CapId,
        rights: CapRights,
        inherited: bool,
    ) -> Result<(), KernelError>;
}

impl<O: SpawnTxnOwners> Delegate for O {
    fn delegate(
        &mut self,
        cap: CapId,
        rights: CapRights,
        inherited: bool,
    ) -> Result<(), KernelError> {
        if inherited {
            self.delegate_inherited_capability(PARENT, cap, 5, rights)
        } else {
            self.delegate_capability(PARENT, cap, 5, rights)
        }
        .map(|_| ())
    }
}

/// A sibling receives a capability to excluded memory in the middle of the fork — before the
/// parent's capabilities are taken, or after. The child has it in neither case.
#[test]
fn a_capability_acquired_during_the_fork_is_not_inherited() {
    big_stack(|| {
        for at in [
            Step::BeforeCapSnapshot,
            Step::AfterCapSnapshot,
            Step::BeforePublish,
        ] {
            let k = parent();
            let mut made = None;
            let (r, _, _) = fork_paused(&k, None, &mut |step| {
                if step == at {
                    made = Some(object(&k, 0x60_0000, 1, EXCLUDED));
                }
            });
            let child = r.expect("fork");
            let x = made.expect("made");
            assert!(objects_held(&k, PARENT).contains(&x.id));
            assert!(!objects_held(&k, child).contains(&x.id), "{at:?}");
            assert_eq!(page(&k, child, x.base), None, "{at:?}");
        }
    });
}

// ── 6. Pending transfers ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
struct Ep {
    index: usize,
    generation: u64,
    send: CapId,
    recv: CapId,
}

impl Ep {
    fn object(self) -> CapObject {
        CapObject::Endpoint {
            index: self.index,
            generation: self.generation,
        }
    }
}

/// An endpoint whose two capabilities the parent holds.
fn endpoint(k: &SharedKernel) -> Ep {
    k.with(|s| {
        let (index, send, recv) = s.create_endpoint(4).expect("endpoint");
        Ep {
            index,
            generation: s.with_ipc_state(|ipc| ipc.endpoint_generations[index]),
            send,
            recv,
        }
    })
}

/// NR 1 through `split` or the broad handler. `region` sends a shared-region descriptor over the
/// whole object; without it the message is a bare capability.
fn send(k: &SharedKernel, split: bool, ep: Ep, cap: CapId, region: Option<usize>) {
    let mut f = TrapFrame::new(
        Syscall::IpcSend as usize,
        [
            ep.send.0 as usize,
            0,
            region.unwrap_or(0) * PG,
            0,
            0,
            cap.0 as usize,
        ],
    );
    let r = if split {
        crate::kernel::syscall_split::try_split_dispatch_into_frame(k, CPU0, &mut f)
            .legacy()
            .unwrap_or_else(|| k.with(|s| s.handle_trap(super::Trap::Syscall, Some(&mut f))))
    } else {
        k.with(|s| s.handle_trap(super::Trap::Syscall, Some(&mut f)))
    };
    assert!(r.is_ok() && f.error_code().is_none(), "send: {r:?}");
}

/// NR 2 by the parent, into a window; returns whether a message was taken without error.
fn receive(k: &SharedKernel, ep: Ep, window: usize, pages: usize) -> TrapFrame {
    let mut f = TrapFrame::new(
        Syscall::IpcRecv as usize,
        [
            ep.recv.0 as usize,
            window,
            pages * PG,
            0,
            crate::kernel::syscall::SYSCALL_RECV_MAP_INTENT_READ,
            0,
        ],
    );
    let r = k.with(|s| s.handle_trap(super::Trap::Syscall, Some(&mut f)));
    assert!(r.is_ok() && f.error_code().is_none(), "receive: {r:?}");
    f
}

/// D1, whole: a real send — with a descriptor and as a bare capability, by both senders — refuses
/// both forks with `WouldBlock` and changes nothing; the parent then receives it exactly once, and
/// the retry succeeds.
#[test]
fn a_pending_transfer_refuses_the_fork_then_drains_once_and_the_retry_succeeds() {
    big_stack(|| {
        for by_split in [false, true] {
            for region in [None, Some(2)] {
                let k = parent();
                let x = object(&k, 0x60_0000, 2, EXCLUDED);
                object(&k, 0x70_0000, 1, ORDINARY);
                let ep = endpoint(&k);
                send(&k, by_split, ep, x.cap, region);
                let before = world(&k);
                assert_eq!(before.envelopes.len(), 1);
                assert_eq!(
                    before.envelopes[0].1.shared_region.is_some(),
                    region.is_some(),
                    "both kinds are covered"
                );
                assert_eq!(
                    refs(&k, x.id).map(|r| r.2),
                    Some(region.is_some() as u32),
                    "only a descriptor pins, and authority does not depend on it"
                );
                for split in [false, true, true] {
                    assert_eq!(fork_by(&k, split), Err(KernelError::WouldBlock));
                    assert_eq!(world(&k), before, "the transfer is as it was; no child");
                }
                let held = objects_held(&k, PARENT).len();
                if region.is_none() {
                    // A bare capability needs a buffer that exists.
                    object(&k, 0x90_0000, 2, ORDINARY);
                }
                let extra = usize::from(region.is_none());
                receive(&k, ep, 0x90_0000, 2);
                let after = world(&k);
                assert_eq!(after.envelopes.len(), 0, "taken");
                assert_eq!(after.queued[ep.index], 0, "exactly one message was there");
                assert_eq!(objects_held(&k, PARENT).len(), held + 1 + extra);
                let child = fork_split(&k).expect("the retry succeeds");
                assert!(!objects_held(&k, child).contains(&x.id));
                assert_eq!(page(&k, child, x.base), None);
                if region.is_some() {
                    assert_eq!(
                        page(&k, child, 0x90_0000),
                        None,
                        "the received view neither"
                    );
                }
            }
        }
    });
}

/// The transfers that do not refuse a fork: ordinary memory; an endpoint nobody lets the child
/// receive from; one bound to a waiting receiver or carrying a reply.
#[test]
fn transfers_that_cannot_reach_the_child_do_not_refuse_it() {
    big_stack(|| {
        for split in [false, true] {
            // Ordinary memory on an inherited endpoint.
            let k = parent();
            object(&k, 0x60_0000, 1, EXCLUDED);
            let y = object(&k, 0x70_0000, 1, ORDINARY);
            let ep = endpoint(&k);
            send(&k, true, ep, y.cap, None);
            fork_by(&k, split).expect("ordinary memory");
            assert_eq!(world(&k).envelopes.len(), 1, "and it stays queued");

            // The parent can only send there: the receiver is another process.
            let k = parent();
            let x = object(&k, 0x60_0000, 1, EXCLUDED);
            let ep = endpoint(&k);
            k.with(|s| {
                s.register_task(5).expect("server");
                s.grant_capability_task_to_task(PARENT, ep.recv, 5)
                    .expect("move the receive right");
                let cnode = s.task_cnode(PARENT).expect("cnode");
                let mut f = s.with_capability_state_mut(|c| {
                    super::kernel_mut(
                        &mut c
                            .cnode_spaces
                            .iter_mut()
                            .flatten()
                            .find(|e| e.id == cnode)
                            .expect("space")
                            .cspace,
                    )
                    .revoke(ep.recv)
                    .is_ok()
                });
                assert!(core::mem::take(&mut f), "the parent gives its own up");
            });
            send(&k, true, ep, x.cap, Some(1));
            assert_eq!(world(&k).envelopes.len(), 1);
            fork_by(&k, split).expect("send-only");

            // Bound to one receiving thread that is not the child.
            let k = parent();
            let x = object(&k, 0x60_0000, 1, EXCLUDED);
            let ep = endpoint(&k);
            k.stash_transfer_envelope_split(
                ThreadId(PARENT),
                x.cap,
                ep.object(),
                Some(ThreadId(PARENT)),
                None,
            )
            .expect("bound");
            fork_by(&k, split).expect("bound to the parent");
        }
    });
}

/// An envelope that carries a RECEIVE right makes the endpoint it names reachable, to any depth;
/// one that carries only SEND does not.
#[test]
fn a_transferred_receive_right_is_followed() {
    big_stack(|| {
        for (conveyed_recv, want) in [(true, true), (false, false)] {
            let k = parent();
            let x = object(&k, 0x60_0000, 1, EXCLUDED);
            // The parent can receive on `a` only; b and c belong to task 5.
            let a = endpoint(&k);
            k.with(|s| s.register_task(5)).expect("server");
            let foreign = |k: &SharedKernel| {
                k.with(|s| {
                    let (index, send, recv) = s.create_endpoint(4).expect("endpoint");
                    let generation = s.with_ipc_state(|ipc| ipc.endpoint_generations[index]);
                    let e = Ep {
                        index,
                        generation,
                        send: s
                            .grant_capability_task_to_task(PARENT, send, 5)
                            .expect("send"),
                        recv: s
                            .grant_capability_task_to_task(PARENT, recv, 5)
                            .expect("recv"),
                    };
                    let cnode = s.task_cnode(PARENT).expect("cnode");
                    s.with_capability_state_mut(|c| {
                        let space = c
                            .cnode_spaces
                            .iter_mut()
                            .flatten()
                            .find(|e| e.id == cnode)
                            .expect("space");
                        let space = super::kernel_mut(&mut space.cspace);
                        space.revoke(send).expect("send");
                        space.revoke(recv).expect("recv");
                    });
                    e
                })
            };
            let (b, c) = (foreign(&k), foreign(&k));
            let stash = |from: u64, cap: CapId, to: Ep| {
                k.stash_transfer_envelope_split(ThreadId(from), cap, to.object(), None, None)
                    .expect("stash");
            };
            // The excluded object waits on c; c's receive right waits on b; b's right waits on a.
            stash(PARENT, x.cap, c);
            stash(5, c.recv, b);
            assert!(fork_split(&k).is_ok(), "nothing leads there yet");
            stash(5, if conveyed_recv { b.recv } else { b.send }, a);
            let r = fork_split(&k);
            assert_eq!(r.is_err(), want, "conveyed_recv={conveyed_recv}: {r:?}");
        }
    });
}

/// The scan matches endpoints the way the receive does, by slot: an envelope addressed to an
/// earlier endpoint in the same slot still counts.
#[test]
fn an_envelope_of_an_earlier_endpoint_in_the_slot_still_counts() {
    big_stack(|| {
        let k = parent();
        let x = object(&k, 0x60_0000, 1, EXCLUDED);
        let ep = endpoint(&k);
        let old = Ep {
            generation: ep.generation.wrapping_sub(1),
            ..ep
        };
        let stashed = k
            .stash_transfer_envelope_split(ThreadId(PARENT), x.cap, old.object(), None, None)
            .expect("stash");
        assert_eq!(fork_split(&k), Err(KernelError::WouldBlock));
        assert!(
            k.take_transfer_envelope_facts_split(stashed.handle, ep.index, ThreadId(PARENT))
                .is_some(),
            "and the receive does accept it, which is why"
        );
        fork_split(&k).expect("fork");
    });
}

/// A `DmaRegion` over excluded memory conveys the memory too.
#[test]
fn a_dma_region_over_excluded_memory_counts() {
    big_stack(|| {
        let k = parent();
        let x = object(&k, 0x60_0000, 2, EXCLUDED);
        let region = k
            .with(|s| s.mint_dma_region_cap(x.cap, 0, 2 * PG))
            .expect("region");
        let ep = endpoint(&k);
        send(&k, true, ep, region, Some(2));
        assert_eq!(fork_split(&k), Err(KernelError::WouldBlock));
    });
}

/// Every order of one send against the fork's steps. Published before the check: refused, and the
/// envelope is untouched. Published after the child: the fork stands and the transfer is a new
/// grant on an endpoint that now has two receivers.
#[test]
fn a_send_at_every_step_of_the_fork() {
    big_stack(|| {
        for region in [None, Some(1)] {
            for at in [
                Step::BeforeCapSnapshot,
                Step::AfterCapSnapshot,
                Step::BeforePublish,
                Step::AfterPublish,
            ] {
                let k = parent();
                let x = object(&k, 0x60_0000, 1, EXCLUDED);
                object(&k, 0x70_0000, 1, ORDINARY);
                let ep = endpoint(&k);
                let before = world(&k);
                let (r, visited, _) = fork_paused(&k, None, &mut |step| {
                    if step == at {
                        send(&k, true, ep, x.cap, region);
                    }
                });
                let after = world(&k);
                assert_eq!(after.envelopes.len(), 1, "{at:?}: the send stands");
                assert_eq!(after.queued[ep.index], 1);
                if at == Step::AfterPublish {
                    let child = r.expect("the fork came first");
                    assert!(live(&k, child));
                    assert!(
                        !objects_held(&k, child).contains(&x.id),
                        "nothing by the fork"
                    );
                } else {
                    assert_eq!(r, Err(KernelError::WouldBlock), "{at:?}");
                    assert!(!visited.contains(&Step::AfterPublish));
                    assert_eq!(after.runs, before.runs, "{at:?}");
                    assert_eq!(after.parent_caps, before.parent_caps);
                    assert_eq!(
                        (after.tasks, after.spaces, after.cnodes, after.cow_total),
                        (before.tasks, before.spaces, before.cnodes, before.cow_total)
                    );
                }
            }
        }
    });
}

/// A transfer taken by the parent at each step before the check no longer refuses the fork; its
/// slot reused by an ordinary transfer does not either.
#[test]
fn a_transfer_drained_before_the_check_does_not_refuse() {
    big_stack(|| {
        for at in [
            Step::BeforeCapSnapshot,
            Step::AfterCapSnapshot,
            Step::BeforePublish,
        ] {
            for reuse in [false, true] {
                let k = parent();
                let x = object(&k, 0x60_0000, 1, EXCLUDED);
                let y = object(&k, 0x70_0000, 1, ORDINARY);
                let ep = endpoint(&k);
                send(&k, true, ep, x.cap, Some(1));
                let slot = world(&k).envelopes[0].0;
                let (r, _, _) = fork_paused(&k, None, &mut |step| {
                    if step == at {
                        receive(&k, ep, 0x90_0000, 1);
                        if reuse {
                            send(&k, true, ep, y.cap, None);
                            assert_eq!(world(&k).envelopes[0].0, slot, "the slot is reused");
                        }
                    }
                });
                let child = r.unwrap_or_else(|e| panic!("{at:?} reuse={reuse}: {e:?}"));
                assert!(!objects_held(&k, child).contains(&x.id), "{at:?}");
                assert_eq!(page(&k, child, x.base), None);
            }
        }
    });
}

/// The check and the publication are one critical section: inside it the task, IPC and memory
/// locks are all held, and a sender that is already running cannot publish its envelope until the
/// child exists.
#[test]
fn no_transfer_can_be_published_between_the_check_and_the_child() {
    big_stack(|| {
        let k: &'static SharedKernel = std::boxed::Box::leak(std::boxed::Box::new(parent()));
        let x = object(k, 0x60_0000, 1, EXCLUDED);
        let ep = endpoint(k);
        let (to_sender, go) = std::sync::mpsc::channel::<()>();
        let sender = std::thread::spawn(move || {
            go.recv().expect("go");
            k.stash_transfer_envelope_split(ThreadId(PARENT), x.cap, ep.object(), None, None)
                .expect("the send goes through");
            // Whoever else is alive by the time the envelope exists.
            k.with(|s| s.with_tcbs(|t| t.iter().flatten().map(|t| (t.tid.0, t.status)).collect()))
        });
        section_hook::arm(std::boxed::Box::new(move || {
            // SAFETY: only the locks' addresses are used, through the seams' own projectors.
            unsafe {
                let raw = SharedKernel::state_ptr_for_construction(
                    k as *const SharedKernel as *mut SharedKernel,
                );
                let (task, _) = KernelState::task_split_mut_ptrs_from_raw(raw);
                let (ipc, _) = KernelState::ipc_split_mut_ptrs_from_raw(raw);
                let (memory, _) = KernelState::memory_split_mut_ptrs_from_raw(raw);
                for (lock, name) in [(task, "task"), (ipc, "ipc"), (memory, "memory")] {
                    assert!((*lock).try_lock().is_none(), "the {name} lock is held");
                }
            }
            to_sender.send(()).expect("the sender runs now");
        }));
        let child = fork_split(k).expect("no transfer was pending");
        let alive: Vec<(u64, TaskStatus)> = sender.join().expect("sender");
        assert!(
            alive
                .iter()
                .any(|(tid, st)| *tid == child && *st != TaskStatus::Reserved),
            "the envelope was published after the child: {alive:?}"
        );
        assert_eq!(world(k).envelopes.len(), 1);
    });
}

/// The same, seen from the other end and on both routes: at the instant the section that asked the
/// question lets its locks go, the child already exists. A check in a section of its own would be
/// left while the child is still `Reserved`, with room for a transfer nobody would answer for.
#[test]
fn the_child_exists_when_the_section_that_checked_is_left() {
    for split in [false, true] {
        big_stack(move || {
            let k: &'static SharedKernel = std::boxed::Box::leak(std::boxed::Box::new(parent()));
            object(k, 0x60_0000, 1, EXCLUDED);
            endpoint(k);
            let statuses = move || -> Vec<(u64, TaskStatus)> {
                // SAFETY: read on the forking thread itself, between two of its own steps; no
                // other thread runs, and the broad route forbids taking the kernel lock here.
                unsafe {
                    let raw = SharedKernel::state_ptr_for_construction(
                        k as *const SharedKernel as *mut SharedKernel,
                    );
                    let (_, tcbs) = KernelState::task_split_mut_ptrs_from_raw(raw);
                    let tcbs = crate::kernel::boot::kernel_ref(&*tcbs);
                    tcbs.iter().flatten().map(|t| (t.tid.0, t.status)).collect()
                }
            };
            let before = statuses();
            let checked = std::rc::Rc::new(core::cell::Cell::new(0u32));
            let seen = checked.clone();
            section_hook::arm(std::boxed::Box::new(move || {
                section_hook::arm_left(std::boxed::Box::new(move || {
                    let new: Vec<_> = statuses()
                        .into_iter()
                        .filter(|(tid, _)| before.iter().all(|(t, _)| t != tid))
                        .collect();
                    assert!(
                        new.len() == 1 && new[0].1 != TaskStatus::Reserved,
                        "split={split}: the section was left before the child existed: {new:?}"
                    );
                    seen.set(1);
                }));
            }));
            fork_by(k, split).expect("no transfer was pending");
            assert_eq!(
                checked.get(),
                1,
                "split={split}: the check ran in the section"
            );
        });
    }
}

/// The scan's own bound and its two early exits.
#[test]
fn the_scan_is_bounded_and_free_without_excluded_memory() {
    let mut set = EndpointSet::default();
    assert!(set.is_empty() && !set.contains(0));
    assert!(set.insert(0) && set.insert(255) && !set.insert(255));
    assert!(set.contains(0) && set.contains(255) && !set.contains(254));
    assert!(!set.insert(256) && !set.contains(256) && !set.contains(usize::MAX));
    big_stack(|| {
        // The longest chain the table can hold: every envelope opens the next endpoint, listed in
        // the worst order. The scan reaches the end of it.
        let k = parent();
        let x = object(&k, 0x60_0000, 1, EXCLUDED);
        k.with(|s| {
            s.with_ipc_state_mut(|ipc| {
                let n = ipc.transfer_envelopes.len();
                let ep = |index: usize| CapObject::Endpoint {
                    index,
                    generation: 1,
                };
                for i in 0..n {
                    // Slot n-1 leads from endpoint 0; slot 0 holds the object, on the last one.
                    let hop = n - 1 - i;
                    ipc.transfer_envelopes[i] = Some(super::defs::TransferEnvelope {
                        state: super::defs::TransferState::Created,
                        source_tid: ThreadId(PARENT),
                        source_cap: x.cap,
                        endpoint: ep(hop),
                        source_object: if i == 0 {
                            CapObject::MemoryObject { id: x.id }
                        } else {
                            ep(hop + 1)
                        },
                        receiver_tid: None,
                        shared_region: None,
                        generation: 1,
                        conveys_receive: i != 0,
                    });
                }
            });
            let mut from = EndpointSet::default();
            from.insert(0);
            let scan = |s: &KernelState, set: &EndpointSet| {
                s.with_ipc_state(|ipc| {
                    s.with_memory_state(|m| pending_excluded_transfer_locked(ipc, m, 9, set))
                })
            };
            let found = scan(s, &from).expect("the end of the chain is reachable");
            assert_eq!((found.envelope, found.object_id), (0, x.id));
            assert_eq!(scan(s, &EndpointSet::default()), None, "no receive right");
            s.with_memory_state_mut(|m| m.excluded_objects = 0);
            assert_eq!(scan(s, &from), None, "no excluded object: no table walk");
        });
    });
}

/// The user runtime tells a refused fork from a child by value alone on AArch64 and RISC-V. That
/// is sound because no error code reaches the lowest TID a child can have, and it names the same
/// lowest TID as the allocator.
#[test]
fn a_refused_fork_cannot_look_like_a_child() {
    use crate::kernel::syscall::SyscallError;
    const RT: &str = include_str!("../../../../crates/yarm-user-rt/src/lib.rs");
    let floor: u64 = RT
        .split("pub const FORK_CHILD_TID_MIN: u64 = ")
        .nth(1)
        .and_then(|s| s.split(';').next())
        .expect("the runtime's floor")
        .replace('_', "")
        .parse()
        .expect("a number");
    assert_eq!(floor, super::INITIAL_DYNAMIC_TID);
    // Every error code, from the enum's own source, so that a new one is covered.
    const SYSCALL: &str = include_str!("../../syscall.rs");
    let body = SYSCALL
        .split("pub enum SyscallError {")
        .nth(1)
        .and_then(|s| s.split("\n}").next())
        .expect("SyscallError");
    let codes: Vec<u64> = body
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .filter_map(|l| {
            l.split('=')
                .nth(1)?
                .trim()
                .trim_end_matches(',')
                .parse()
                .ok()
        })
        .collect();
    assert!(codes.contains(&(SyscallError::WouldBlock as u64)) && codes.len() >= 12);
    assert!(codes.iter().all(|c| *c != 0 && *c < floor), "{codes:?}");
    // Every path that names a fork child draws from the dynamic allocator, which never goes below
    // its floor, also after it wraps.
    big_stack(|| {
        let k = parent();
        assert!(fork_split(&k).expect("fork") >= super::INITIAL_DYNAMIC_TID);
        assert!(fork_broad(&k).expect("fork") >= super::INITIAL_DYNAMIC_TID);
    });
}

/// VM-REAP1 — more inherited objects than one release batch holds: a fork that fails gives every
/// reference back, and so does the reap of a child that lived.
#[test]
fn many_inherited_objects_come_back_from_a_failed_fork_and_from_a_reaped_child() {
    big_stack(|| {
        let k = parent();
        for i in 0..45 {
            object(&k, 0x60_0000 + i * 2 * PG, 1, ORDINARY);
        }
        object(&k, 0x70_0000, 2, EXCLUDED);
        let before = world(&k);
        for fault in [
            Fault::Shootdown,
            Fault::Delegation(41),
            Fault::Publish,
            Fault::Enqueue,
        ] {
            let (r, _, _) = fork_paused(&k, Some(fault), &mut |_| {});
            assert!(r.is_err(), "{fault:?}");
            assert_eq!(world(&k), before, "{fault:?}");
        }
        let child = fork_split(&k).expect("fork");
        assert_eq!(objects_held(&k, child).len(), 45);
        // The child never ran: take it off its queue, then let it end.
        k.with(|s| {
            let home = (0..crate::kernel::scheduler::MAX_CPUS as u8)
                .map(CpuId)
                .find(|cpu| s.dispatch_next_on_cpu(*cpu) == Some(child))
                .expect("queued");
            assert_eq!(s.block_current_on_cpu(home), Some(child));
            s.exit_task(child, 0).expect("exit");
        });
        crate::kernel::syscall::reap_txn::run_reap_transaction(
            &mut crate::kernel::syscall::reap_txn::SharedReapOwners {
                shared: &k,
                cpu: CPU0,
            },
            child,
        )
        .expect("reaped");
        let after = world(&k);
        assert_eq!(after.objects, before.objects, "every count as it was");
        assert_eq!(after.free_frames, before.free_frames);
    });
}
