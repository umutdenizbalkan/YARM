// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! U9-FORK1 §4 — the broad acquisitions behind the seven fork owners.
//!
//! Each function here takes exactly one domain lock (or, for the clone, the one legal VM→memory
//! pair, and for the publication task→IPC→memory) and delegates to a rank-local body. None of them contains policy: the policy is
//! [`crate::kernel::syscall::fork_txn::fork_process_cow`], which both the broad and the split
//! adapter execute.

use super::{KernelError, KernelState};
use crate::kernel::capabilities::{CapId, CapObject, CapRights};
use crate::kernel::spawn_reservation::ReservationRefusal;
use crate::kernel::syscall::fork_txn::{
    ForkChildPublication, ForkParentFacts, ForkPublishRefusal, InheritableCaps,
    fork_should_inherit_capability,
};
use crate::kernel::task::{ThreadControlBlock, ThreadGroupId};

/// A capability a fork may inherit, with the object it names — the object is what decides, and is
/// dropped once it has.
pub(crate) type InheritableCap = (CapId, CapRights, CapObject);

/// Whether the snapshot needs the memory domain at all: only a MemoryObject can be excluded.
pub(crate) fn names_a_memory_object(caps: &[InheritableCap]) -> bool {
    caps.iter()
        .any(|(_, _, object)| matches!(object, CapObject::MemoryObject { .. }))
}

/// rank 6 — VM-SHARED2: take the capabilities to excluded memory out of a fork's inheritance. The
/// policy never changes and object ids are never reused, so the answer is as good for the
/// capabilities snapshotted a moment ago as it would have been then.
pub(crate) fn retain_inheritable_locked(
    memory: &super::defs::MemorySubsystem,
    caps: &mut alloc::vec::Vec<InheritableCap>,
) {
    caps.retain(|(_, _, object)| {
        !KernelState::capability_names_excluded_memory_locked(memory, *object)
    });
}

pub(crate) fn without_objects(caps: alloc::vec::Vec<InheritableCap>) -> InheritableCaps {
    caps.into_iter()
        .map(|(cap, rights, _)| (cap, rights))
        .collect()
}

impl KernelState {
    /// rank 2 — every fact about the parent a fork needs, under ONE acquisition.
    ///
    /// The brk bounds are read in the SAME acquisition as the TCB. They used to be a third,
    /// separate lookup performed after the child was already registered, which off the broad lock
    /// could observe a parent that had since called `brk`.
    pub(crate) fn fork_parent_snapshot(&mut self, tid: u64) -> Option<ForkParentFacts> {
        // `&mut self` because a single task-domain acquisition that reaches BOTH the TCB array
        // and the class array is spelled `with_task_enqueue_policy_mut` in this codebase. The
        // closure only reads; what matters is that the class comes from the same acquisition as
        // the TCB, so a parent replaced between them cannot contribute one task's context and
        // another's class.
        let facts = self.with_task_enqueue_policy_mut(|tcbs, classes| {
            let idx = tcbs
                .iter()
                .position(|slot| slot.as_ref().is_some_and(|tcb| tcb.tid.0 == tid))?;
            let tcb: &ThreadControlBlock = tcbs[idx].as_ref()?;
            let class = (*classes.get(idx)?)?;
            let asid = tcb.asid?;
            Some(ForkParentFacts {
                tid,
                class,
                asid,
                tls_ptr: tcb.tls_ptr,
                user_entry: tcb.user_entry,
                user_stack_top: tcb.user_stack_top,
                user_context: tcb.user_context,
                user_fpu: tcb.user_fpu,
                // Filled in below, from the memory domain.
                brk_bounds: None,
            })
        })?;
        // rank 6, after rank 2 released: brk bounds live in the memory domain, and 2 → 6 is the
        // legal order. Nothing between the two reads can move the parent's identity, because the
        // identity (`tid`, `asid`) is already captured and the fork proceeds against that.
        Some(ForkParentFacts {
            brk_bounds: self.task_brk_bounds(tid),
            ..facts
        })
    }

    /// rank 4 — the capabilities a fork inherits, by the existing exhaustive policy.
    ///
    /// The policy itself is `fork_should_inherit_capability`, stated once in `fork_txn.rs`; this
    /// owner only applies it to the snapshot.
    pub(crate) fn snapshot_inheritable_caps(
        &self,
        tid: u64,
    ) -> Result<InheritableCaps, KernelError> {
        let snapshot = self.snapshot_live_capabilities_for_task(tid)?;
        let mut out: alloc::vec::Vec<InheritableCap> = alloc::vec::Vec::new();
        for (cap, capability) in snapshot {
            if fork_should_inherit_capability(capability.object) {
                out.push((CapId(cap.0), capability.rights(), capability.object));
            }
        }
        // rank 6, after rank 4: VM-SHARED2 — capabilities to excluded memory stay the parent's.
        if names_a_memory_object(&out) {
            self.with_memory_state(|memory| retain_inheritable_locked(memory, &mut out));
        }
        Ok(without_objects(out))
    }

    /// Complete the TLB work a parent write-protection owes — the BROAD (hosted reference /
    /// boot-exclusive) path's half.
    ///
    /// The local invalidation already happened inside the VM lock: every architecture's
    /// `map_page` ends in its own `invalidate_page`. What can be left is the remote half.
    ///
    /// * **Nothing owed.** An empty plan (no run was downgraded), or AArch64, whose
    ///   `tlbi vaae1is` is inner-shareable and therefore already broadcast. Both are complete.
    /// * **Owed.** VM-INVALIDATION1: each downgraded page goes through the broad route's own
    ///   invalidation owner — the shootdown plan, then `request_live_asid_shootdown` when a
    ///   remote CPU runs the space — exactly as the broad COW fault and the broad live-space
    ///   install complete theirs. It used to DEFER here and report complete
    ///   (`result=deferred_broad`), which published a child while another CPU could still write
    ///   through a parent translation into the frame the child now shares. A target that does not
    ///   acknowledge answers `false`, and the transaction refuses the fork.
    pub(crate) fn complete_cow_write_protect_shootdown(
        &mut self,
        plan: &super::cow_clone::CowShootdownPlan,
    ) -> bool {
        if plan.is_empty() {
            return true;
        }
        if !super::cow_clone::remote_write_protect_work_is_owed() {
            crate::yarm_log!(
                "FORK_COW_SHOOTDOWN asid={} runs={} pages={} result=broadcast_by_hardware",
                plan.asid.0,
                plan.runs.len(),
                plan.pages()
            );
            return true;
        }
        let page_sz = crate::kernel::vm::PAGE_SIZE as u64;
        let mut all_acked = true;
        for run in &plan.runs {
            for p in 0..run.pages {
                let va = crate::kernel::vm::VirtAddr(run.virt.0 + p as u64 * page_sz);
                let targets = self
                    .compute_tlb_shootdown_request_plan(plan.asid, va)
                    .target_cpu_bitmap;
                if targets != 0 && self.shootdown_replaced_mapping(plan.asid, va).is_err() {
                    all_acked = false;
                }
            }
        }
        crate::yarm_log!(
            "FORK_COW_SHOOTDOWN asid={} runs={} pages={} result={}",
            plan.asid.0,
            plan.runs.len(),
            plan.pages(),
            if all_acked { "ok" } else { "incomplete" }
        );
        if all_acked {
            self.with_vm_then_memory_mut(|vm, _| plan.completed_locked(vm));
        }
        all_acked
    }

    /// rank 2 — THE fork publication: the child's inherited state and the reservation commit,
    /// under ONE acquisition.
    ///
    /// Sibling of `publish_spawned_image_locked` and identical in shape: validate before writing
    /// anything, install, then commit — and the commit cannot fail, because validation checked
    /// every condition it re-checks and the task lock is held across all three. The difference is
    /// what gets installed: a spawn builds a fresh context from an image, a fork installs the
    /// parent's verbatim with the return lane already zeroed.
    ///
    /// The child is NOT scheduler-visible when this returns; the enqueue is rank 1 and separate.
    ///
    /// VM-SHARED2: the IPC (rank 3) and memory (rank 6) domains are held under the task lock for
    /// the validation, so that no transfer can be published between the question "could the child
    /// take excluded memory from one?" and the child's existence. See
    /// [`super::fork_exclusion`].
    pub(crate) fn publish_forked_child(
        &mut self,
        reservation: &crate::kernel::spawn_reservation::SpawnReservationToken,
        publication: &ForkChildPublication,
    ) -> Result<(), ForkPublishRefusal> {
        let result = self.with_task_then_ipc_then_memory_mut(|tcbs, ipc, memory| {
            // ── 1. Validate, before a single field is written.
            crate::kernel::spawn_reservation::validate_commit_ready(tcbs, reservation)?;
            if let Some(pending) = super::fork_exclusion::pending_excluded_transfer_locked(
                ipc,
                memory,
                publication.tid,
                &publication.receivable,
            ) {
                return Err(ForkPublishRefusal::PendingTransfer(pending));
            }

            // ── 2. Install.
            let tcb = tcbs
                .iter_mut()
                .flatten()
                .find(|tcb| tcb.tid.0 == publication.tid)
                .ok_or(ReservationRefusal::TaskMissing)?;
            // A fork child is its own process: it leads its own thread group.
            tcb.thread_group_id = ThreadGroupId(publication.tid);
            // VFS-CORRECT1C: a fork child is a new process, identified by its own incarnation.
            tcb.process_incarnation = tcb.incarnation;
            tcb.asid = Some(publication.asid);
            tcb.tls_ptr = publication.tls_ptr;
            tcb.user_entry = publication.user_entry;
            tcb.user_stack_top = publication.user_stack_top;
            tcb.user_context = publication.user_context;
            tcb.user_fpu = publication.user_fpu;

            // ── 3. Commit. Step 1 proved every condition this re-checks.
            crate::kernel::spawn_reservation::commit_live_spawn(tcbs, reservation)
                .map_err(ForkPublishRefusal::from)
        });
        result?;
        // rank 2 released. The remaining per-task bookkeeping is other domains', and none of it
        // can fail the publication: a TLS restore slot and a robust-futex slot are claims on
        // fixed arrays, and the brk copy is a memory-domain write for a task that now exists.
        if publication.tls_ptr.is_some()
            && let Some(slot) = self.tls_restore_pending.iter_mut().find(|slot| {
                slot.is_some_and(|pending| pending.0 == publication.tid) || slot.is_none()
            })
        {
            *slot = Some(crate::kernel::ipc::ThreadId(publication.tid));
        }
        for slot in self.robust_futex.iter_mut() {
            if slot.is_some_and(|entry| entry.tid.0 == publication.tid) {
                *slot = None;
            }
        }
        if let Some((base, end)) = publication.brk_bounds {
            let _ = self.set_task_brk_bounds(publication.tid, base, end);
        }
        crate::yarm_log!(
            "FORK_CHILD_PUBLISHED tid={} asid={} pc=0x{:x} sp=0x{:x} ret0={} arg0={}",
            publication.tid,
            publication.asid.0,
            publication.user_context.instruction_ptr.0,
            publication.user_context.stack_ptr.0,
            publication.user_context.user_gprs[0],
            publication.user_context.arg0
        );
        Ok(())
    }

    /// rank 2 — remove a child that WAS published, for the one failure arm after the commit.
    ///
    /// Reached through `unregister_thread_incarnation_locked`, the same inverse a failed thread
    /// registration uses, so the TCB slot is cleared by its single owner rather than by a second
    /// slot-clearing site. The expected group is the child's own TID, which is what the
    /// publication set — so this cannot remove a task that is not the one this fork published.
    /// rank 4 — the global reserved CNode-slot budget, for the capacity diagnostic.
    pub(crate) fn reserved_cnode_slot_total(&self) -> usize {
        self.with_capability_state(|capability| {
            capability
                .cnode_spaces
                .iter()
                .flatten()
                .map(|space| space.slot_capacity)
                .sum::<usize>()
        })
    }

    /// rank 4 — bounded per-owner CNode capacity, for the capacity diagnostic.
    pub(crate) fn cnode_capacity_breakdown(&self) -> alloc::vec::Vec<(u64, usize, usize)> {
        let owners = self.with_capability_state(|capability| {
            let mut out = alloc::vec::Vec::new();
            for space in capability.cnode_spaces.iter().flatten().take(40) {
                out.push((space.id, space.slot_capacity));
            }
            out
        });
        owners
            .into_iter()
            .map(|(id, reserved)| (id.0, reserved, self.cnode_occupied_slots(id).unwrap_or(0)))
            .collect()
    }

    pub(crate) fn remove_published_fork_child(&mut self, tid: u64) -> bool {
        let removed = self.with_task_enqueue_policy_mut(|tcbs, classes| {
            super::spawn_thread_core::unregister_thread_incarnation_locked(
                tcbs,
                classes,
                tid,
                ThreadGroupId(tid),
            )
        });
        crate::yarm_log!(
            "FORK_CHILD_UNPUBLISHED tid={} removed={}",
            tid,
            u8::from(removed)
        );
        removed
    }
}
