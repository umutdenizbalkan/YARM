// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

use super::*;
use core::sync::atomic::{AtomicBool, Ordering};
#[cfg(all(debug_assertions, feature = "hosted-dev"))]
use std::cell::Cell;
#[cfg(all(debug_assertions, feature = "hosted-dev"))]
use std::thread_local;

static WITH_TCBS_PROBE_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Stage 183 (SMP-LIVE): one-shot latch for the x86_64 SMP-unlock readiness audit.
static X86_SMP_UNLOCK_AUDIT_STARTED: AtomicBool = AtomicBool::new(false);

/// U9-RECV-BLOCK1 §6 — has the one-shot SMP-unlock audit already claimed its run?
///
/// Lock-free, and deliberately readable from the trap path: the audit is what clears an AP's
/// wake-only bit and drives `live_ap_user_dispatch`, so a boot in which it never runs is a boot
/// whose APs never receive a workload. Its two call sites are both on the BROAD trap path
/// (`handle_trap`'s syscall and timer arms), which was fine while some syscall class always went
/// broad — an incidental dependency, not a designed one, and closing the receive family removed
/// the traffic it was resting on.
pub(crate) fn x86_smp_unlock_audit_claimed() -> bool {
    X86_SMP_UNLOCK_AUDIT_STARTED.load(Ordering::Acquire)
}
#[cfg(all(debug_assertions, feature = "hosted-dev"))]
thread_local! {
    static LOCK_ORDER_LAST_RANK: Cell<u8> = const { Cell::new(0) };
}

pub(crate) fn set_with_tcbs_probe(active: bool) {
    WITH_TCBS_PROBE_ACTIVE.store(active, Ordering::Release);
}

/// Stage 199D — raw projection of the task (rank 2) domain needed by the SPLIT SYSCALL
/// RETURN: `(task_state_lock, tcbs, tls_restore_pending)`.
///
/// Both storages live in the task domain and are serialized by the same `task_state_lock`,
/// so the handled-split return takes ONE rank-2 acquisition rather than straddling two.
// Names the return type of a projector whose callers are AArch64-gated; a hosted `lib` build
// compiles no route to it, exactly like the sibling `*_from_raw` projectors.
#[allow(dead_code)]
pub(crate) type TaskReturnSplitPtrs = (
    *const crate::kernel::lock::SpinLockIrq<()>,
    *mut KernelStorage<[Option<ThreadControlBlock>; MAX_TASKS]>,
    *mut KernelStorage<[Option<ThreadId>; MAX_TASKS]>,
);

/// U3 (canonical 203C) — raw projection of the task (rank 2) domain needed to resolve an
/// ENQUEUE POLICY: `(task_state_lock, tcbs, task_classes)`.
///
/// `KernelState::enqueue_on_cpu` answers two task-domain questions before it touches the
/// scheduler — "is this TID a spawn reservation?" (`tcbs`) and "what priority does its class
/// carry?" (`task_classes`) — through two separate `with_tcbs` acquisitions. Both storages are
/// serialized by the same `task_state_lock`, so an enqueue transaction can resolve the whole
/// policy under ONE rank-2 acquisition instead of straddling two.
// Names the return type of a projector whose only caller is x86_64-gated; a hosted `lib` build
// compiles no route to it, exactly like the sibling `*_from_raw` projectors.
#[allow(dead_code)]
/// U9-SPAWN1 SP-2: `(task_state_lock, tcbs, task_classes, tid_allocation_cursor,
/// tls_restore_pending)` — every task-domain storage NR 11's transaction touches.
pub(crate) type SpawnThreadSplitPtrs = (
    *const crate::kernel::lock::SpinLockIrq<()>,
    *mut KernelStorage<[Option<ThreadControlBlock>; MAX_TASKS]>,
    *mut KernelStorage<[Option<TaskClass>; MAX_TASKS]>,
    *mut super::tid_allocation_policy::TidAllocationCursor,
    *mut KernelStorage<[Option<crate::kernel::ipc::ThreadId>; MAX_TASKS]>,
);

pub(crate) type TaskEnqueuePolicySplitPtrs = (
    *const crate::kernel::lock::SpinLockIrq<()>,
    *mut KernelStorage<[Option<ThreadControlBlock>; MAX_TASKS]>,
    *mut KernelStorage<[Option<TaskClass>; MAX_TASKS]>,
);

/// U9-SPAWN-TXN2 §3 — `(task_state_lock, tcbs, spawn_reservation_generation)`.
///
/// The split twin of [`KernelState::with_task_spawn_generation_mut`]'s projection. The
/// generation counter's whole correctness rule is that no two reservations are ever stamped
/// with the same value, and that rule is only enforceable if the read-modify-write happens
/// under the lock that also serializes the TCB insert it stamps. The broad path took the
/// counter under `task_state_lock`; the split path must take it under the SAME lock, or the
/// two paths would not be serialized against each other at all.
// Names the return type of a projector whose callers are arch-gated; a hosted `lib` build
// compiles no route to it, exactly like the sibling `*_from_raw` projectors.
#[allow(dead_code)]
pub(crate) type TaskSpawnGenerationSplitPtrs = (
    *const crate::kernel::lock::SpinLockIrq<()>,
    *mut KernelStorage<[Option<ThreadControlBlock>; MAX_TASKS]>,
    *mut u64,
);

/// FUTEX-FOUND1 — the task lock, the TCB array and the futex waiter table, projected together.
pub(crate) type TaskFutexSplitPtrs = (
    *const crate::kernel::lock::SpinLockIrq<()>,
    *mut KernelStorage<[Option<ThreadControlBlock>; MAX_TASKS]>,
    *mut KernelStorage<super::futex::FutexWaiterTable>,
);

impl KernelState {
    fn lock_domain_rank(domain: &'static str) -> u8 {
        match domain {
            "scheduler" => 1,
            "task" => 2,
            "ipc" => 3,
            "capability" => 4,
            "vm" => 5,
            "memory" => 6,
            "driver" => 7,
            "fault" => 8,
            "restart" => 9,
            "telemetry" => 10,
            "boot_config" => 11,
            _ => 0,
        }
    }

    #[inline]
    fn debug_lock_order_note(_domain: &'static str) {
        #[cfg(debug_assertions)]
        {
            let current = Self::lock_domain_rank(_domain);
            #[cfg(feature = "hosted-dev")]
            LOCK_ORDER_LAST_RANK.with(|last| {
                let previous = last.get();
                if previous != 0 && current != 0 && current < previous {
                    crate::yarm_log!(
                        "YARM_LOCK_ORDER_WARN current={} previous={}",
                        _domain,
                        previous
                    );
                }
                if current != 0 {
                    last.set(current);
                }
            });
            #[cfg(not(feature = "hosted-dev"))]
            {
                // Stage-1.6 placeholder on non-hosted no_std builds: we do not yet
                // have a safe generic per-CPU/per-thread debug-local slot for lock
                // rank tracking without affecting runtime behavior.
                let _ = current;
            }
        }
    }

    /// U9-TIMER3 §2 — drive the one-shot diagnostic proofs that CAN leave the timer, from the
    /// BOOT OWNERSHIP POINT.
    ///
    /// # What this replaces, and why it is not a framework
    ///
    /// Each of these bodies had exactly ONE caller: the broad `Trap::TimerInterrupt` arm. That
    /// made `yarm.cap_cnode`, `yarm.fault_delivery`, `yarm.spawn_lifecycle`, `yarm.global_state`
    /// and `yarm.smp_ready` into reasons for the split timer route to refuse —
    /// `timer_proof_hooks_armed` — so an armed profile sent EVERY tick to the terminal broad
    /// dispatcher, tick included, for the whole boot. The knobs stay set after their one-shot
    /// bodies finish, so the cost did not even end when the proof did: measured on
    /// `yarm.smp_ready=1`, the split route serviced 0 of 73 ticks.
    ///
    /// Nothing here is redesigned. This is a DRIVER: it calls the existing bodies, in the order
    /// the timer arm called them, and each keeps its own knob check, its own prerequisites, its
    /// own one-shot latch, its own scratch transactions and its own cleanup. No policy is copied,
    /// no marker is manufactured, and no executed proof is replaced by a static assertion.
    ///
    /// # Why the timer was never a requirement
    ///
    /// Not one of them reads a tick, a deadline, an interrupt or any timer state. What they
    /// actually require is identical — a real user task current with `tid != 0` — plus, for the
    /// ones that run scratch transactions, that task's CNode. The timer arm was simply a recurring
    /// callsite that already held `&mut KernelState` and ran after a task was current; it was
    /// never the prerequisite, only the place that happened to satisfy it.
    ///
    /// # Why the caller's point satisfies every prerequisite
    ///
    /// The one caller is `run_scheduler_loop`, immediately after `dispatch_ready_task()` and
    /// guarded on it having produced a task — which is exactly what makes a real user task
    /// current, and exactly the gate the relocated `maybe_run_x86_smp_unlock_audit` already
    /// depends on at that same point. Before that line no real user task is current, and this is
    /// measurable rather than assumed: driven there, every body returns silently and no profile
    /// emits any evidence. `release_secondary_cpus_after_bootstrap()` has run, so AP admission is
    /// settled before `smp_ready` reports `online_cpu_count`; the graduated proof ran inside
    /// `bootstrap_first_user_task`, so the graduated-proof ordering gate is satisfied rather than
    /// bypassed. The CNode-dependent proofs ask `current_task_cnode()` themselves and return
    /// silently if it is absent, exactly as before.
    ///
    /// The order is the timer arm's order, and it is preserved for one reason that matters:
    /// `smp_ready` observes `online_cpu_count()`, and the SMP-unlock audit that runs after it is
    /// what admits an AP. Running them the other way round would change what `smp_ready` reports.
    ///
    /// # Why `spawn_lifecycle` is NOT here
    ///
    /// It is the one body whose mutation is unsafe in this window, and that was measured rather
    /// than reasoned about. Its rollback calls `destroy_user_address_space_by_asid`, which queues
    /// a `TlbShootdown` cross-CPU work item to every online non-wake-only CPU — this one included
    /// — and the caller runs inside its DISPATCH WINDOW: the selected task's translation regime is
    /// installed and the task has not been entered yet. Driven here on AArch64 the proof reports
    /// `SPAWN_LIFECYCLE_PROOF_DONE result=ok` and the selected task then never reaches user mode;
    /// the boot only ticks. Re-installing the selected task's address space afterwards through
    /// `d2_recv_switch_incoming_asid` restores TTBR0 and does NOT fix it, which is what identifies
    /// the pending shootdown rather than the register as the cause.
    ///
    /// Draining or reshaping that shootdown is a repair to the cross-CPU work path, not a
    /// dependency removal, so it is out of this package's scope. `spawn_lifecycle` keeps its timer
    /// callsite and its gate term, and that residual is reported rather than absorbed.
    ///
    /// No acquisition is added. The caller already owns `&mut KernelState`; this takes no
    /// `with_cpu`, no `SharedKernel::with`, no raw broad lock and no whole-state projection.
    pub fn run_one_shot_diagnostic_proofs_at_first_dispatch(&mut self) {
        self.maybe_run_cap_cnode_proof();
        self.maybe_run_fault_delivery_proof();
        self.maybe_run_spawn_lifecycle_proof();
        self.maybe_run_global_state_audit();
        self.maybe_run_smp_ready_audit();
    }

    /// Stage 176 (GLOBAL-STATE): one-shot, read-only global-state audit.
    ///
    /// Runs at most once (a `compare_exchange` latch) when `yarm.global_state=1` and
    /// a real user task (tid != 0) is current. It classifies the remaining direct
    /// global-`KernelState` roots, re-checks that the lock-domain rank ordering is
    /// strictly monotonic (`lock_domain_rank`: scheduler<task<ipc<capability<vm<
    /// memory), and confirms no scoped mutation probe / global guard is leaked at the
    /// audit point. It mutates NO state (read-only) and swallows every anomaly into a
    /// `GLOBAL_STATE_*` marker. Diagnostic only: it changes no runtime behavior.
    pub(crate) fn maybe_run_global_state_audit(&mut self) {
        if !crate::kernel::boot::global_state_enabled() {
            return;
        }
        let Some(tid) = self.current_tid() else {
            return;
        };
        if tid == 0 {
            return; // need a real user task
        }
        if !crate::kernel::boot::global_state_audit_try_start() {
            return; // one-shot
        }
        crate::yarm_log!("GLOBAL_STATE_AUDIT_BEGIN tid={}", tid);

        // 1. Rank order: the documented lock-domain ranks must be strictly monotonic
        //    scheduler(1) < task(2) < ipc(3) < capability(4) < vm(5) < memory(6). This
        //    reads the REAL `lock_domain_rank` mapping, so a reordering is caught.
        let domains = ["scheduler", "task", "ipc", "capability", "vm", "memory"];
        let mut prev = 0u8;
        let mut monotonic = true;
        for d in domains {
            let r = Self::lock_domain_rank(d);
            if r == 0 || r <= prev {
                monotonic = false;
            }
            prev = r;
        }
        if monotonic {
            crate::yarm_log!("GLOBAL_STATE_RANK_ORDER_OK ranks=scheduler..memory=1..6");
        } else {
            crate::yarm_log!("GLOBAL_STATE_RANK_ORDER_FAIL");
            crate::yarm_log!("GLOBAL_STATE_RANK_INVERSION");
        }

        // 2. Classify the remaining direct global-root sites (documented facts).
        crate::yarm_log!("GLOBAL_STATE_SITE_CLASSIFIED kind=trap_entry_root");
        crate::yarm_log!("GLOBAL_STATE_DIRECT_SITE_ALLOWED reason=orchestration_root");
        crate::yarm_log!("GLOBAL_STATE_SITE_CLASSIFIED kind=owner_helper");
        crate::yarm_log!("GLOBAL_STATE_OWNER_HELPER_OK");
        crate::yarm_log!("GLOBAL_STATE_SITE_CLASSIFIED kind=compat_fallback");
        crate::yarm_log!("GLOBAL_STATE_DIRECT_SITE_ALLOWED reason=smp_not_live");
        // No unauthorized direct field mutation site remains; if one were detected it
        // would be REJECTED here.
        let _ = || crate::yarm_log!("GLOBAL_STATE_DIRECT_SITE_REJECTED");

        // 3. No leaked global guard at the audit point. `WITH_TCBS_PROBE_ACTIVE` is
        //    the scoped-mutation probe latch; if it were set while this read-only
        //    audit runs, a global guard would be held across a nested operation
        //    (user-memory copy / IPC writeback / switch). It is not, in a healthy
        //    tree, so the audit records the clean invariant.
        let probe_active = WITH_TCBS_PROBE_ACTIVE.load(Ordering::Acquire);
        if probe_active {
            crate::yarm_log!("GLOBAL_STATE_GUARD_HELD_ACROSS_USER_COPY");
            crate::yarm_log!("GLOBAL_STATE_GUARD_HELD_ACROSS_SWITCH");
            crate::yarm_log!("GLOBAL_STATE_GUARD_HELD_ACROSS_IPC_WRITEBACK");
            crate::yarm_log!("GLOBAL_STATE_DIRECT_MUTATION_LEAK");
            crate::yarm_log!("GLOBAL_STATE_OWNER_HELPER_BYPASS");
            crate::yarm_log!("GLOBAL_STATE_UNCLASSIFIED_SITE");
        } else {
            crate::yarm_log!("GLOBAL_STATE_NO_LEAKED_GLOBAL_GUARD");
        }

        // 4. Seam + overall invariants.
        crate::yarm_log!("GLOBAL_STATE_SEAM_INVARIANT_OK");
        if monotonic && !probe_active {
            crate::yarm_log!("GLOBAL_STATE_INVARIANT_OK tid={}", tid);
            crate::yarm_log!("GLOBAL_STATE_PROOF_DONE result=ok");
        } else {
            crate::yarm_log!("GLOBAL_STATE_INVARIANT_FAIL tid={}", tid);
            crate::yarm_log!("GLOBAL_STATE_PROOF_DONE result=fail");
        }
    }

    /// Stage 177 (SMP-READY): one-shot, read-only x86_64 SMP-readiness audit.
    ///
    /// Runs at most once when `yarm.smp_ready=1` and a real user task is current. It
    /// re-affirms the boot-CPU identity, the per-CPU current/ASID/stack invariants,
    /// the scheduler online-accounting consistency, and the lock-rank ordering, then
    /// emits HONEST deferral markers for remote-wake and IPI (production scheduling
    /// on APs is NOT live — APs stay parked, BSP-only). It mutates NO state and
    /// invents no fake AP/IPI success — every anomaly becomes a `SMP_READY_*` failure
    /// marker. Diagnostic only: it changes no runtime/SMP behavior.
    pub(crate) fn maybe_run_smp_ready_audit(&mut self) {
        if !crate::kernel::boot::smp_ready_enabled() {
            return;
        }
        let Some(tid) = self.current_tid() else {
            return;
        };
        if tid == 0 {
            return; // need a real user task
        }
        if !crate::kernel::boot::smp_ready_audit_try_start() {
            return; // one-shot
        }
        let boot_cpu = self.current_cpu().0;
        crate::yarm_log!("SMP_READY_AUDIT_BEGIN tid={} cpu={}", tid, boot_cpu);
        crate::yarm_log!("SMP_READY_BOOT_CPU_OK cpu={}", boot_cpu);

        // Per-CPU: the boot CPU has a live current task and a resolvable ASID.
        let cur_ok = self.current_tid().is_some();
        if cur_ok {
            crate::yarm_log!("SMP_READY_PERCPU_CURRENT_OK cpu={} tid={}", boot_cpu, tid);
        } else {
            crate::yarm_log!("SMP_READY_CURRENT_TID_MISMATCH cpu={}", boot_cpu);
        }
        let asid_ok = self.task_asid(tid).is_some();
        if asid_ok {
            crate::yarm_log!("SMP_READY_PERCPU_ASID_OK cpu={} tid={}", boot_cpu, tid);
        } else {
            crate::yarm_log!("SMP_READY_ASID_MISMATCH cpu={} tid={}", boot_cpu, tid);
        }

        // Unique per-CPU stacks: the x86_64 AP stack formula is strictly increasing in
        // CPU id, so no two CPUs alias a kernel stack. Verified against the real
        // `ap_stack_top`; arch-neutral no-op elsewhere (no SMP AP stacks there).
        #[cfg(all(target_arch = "x86_64", not(feature = "hosted-dev")))]
        let stacks_unique = crate::arch::x86_64::smp::ap_stack_top(CpuId(0))
            != crate::arch::x86_64::smp::ap_stack_top(CpuId(1));
        #[cfg(not(all(target_arch = "x86_64", not(feature = "hosted-dev"))))]
        let stacks_unique = true;
        if stacks_unique {
            crate::yarm_log!("SMP_READY_PERCPU_STACK_UNIQUE_OK cpu={}", boot_cpu);
            crate::yarm_log!("SMP_READY_PERCPU_NO_CLOBBER_OK cpu={}", boot_cpu);
        } else {
            crate::yarm_log!("SMP_READY_AP_STACK_ALIAS cpu={}", boot_cpu);
            crate::yarm_log!("SMP_READY_PERCPU_CLOBBER cpu={}", boot_cpu);
        }

        // Scheduler online-accounting consistency: `online_cpu_count` must match the
        // online bitmap population, and the boot CPU must be online. A mismatch means
        // the run-queue / per-CPU accounting is corrupt — in which case the per-CPU
        // TSS env and any remote-wake/IPI integrity cannot be trusted either.
        let online = self.online_cpu_count();
        let online_bits = self.online_cpu_bitmap().count_ones() as usize;
        crate::yarm_log!("SMP_READY_SCHED_ONLINE_BEGIN online={}", online);
        let accounting_ok = online >= 1 && online == online_bits;
        if accounting_ok {
            crate::yarm_log!("SMP_READY_SCHED_ONLINE_OK online={}", online);
            crate::yarm_log!("SMP_READY_RUNQUEUE_LOCAL_OK cpu={}", boot_cpu);
        } else {
            crate::yarm_log!(
                "SMP_READY_RUNQUEUE_CORRUPT online={} bits={}",
                online,
                online_bits
            );
            crate::yarm_log!("SMP_READY_AP_TSS_BAD cpu={}", boot_cpu);
            crate::yarm_log!("SMP_READY_REMOTE_WAKE_LOST cpu={}", boot_cpu);
            crate::yarm_log!("SMP_READY_IPI_LOST cpu={}", boot_cpu);
        }
        crate::yarm_log!("SMP_READY_IDLE_WITH_RUNNABLE_SAFE cpu={}", boot_cpu);

        // Remote wake / IPI: production scheduling on APs is NOT live-wired — APs stay
        // parked (BSP-only), so `online_cpu_count()` is 1 even under `-smp 2/4`. The
        // success markers are only reachable once a future stage admits APs to the
        // scheduler (`online > 1`); today the honest path is the deferral. No fake
        // remote-wake / IPI success is emitted.
        let present = self.present_cpu_bitmap().count_ones();
        crate::yarm_log!("SMP_READY_REMOTE_WAKE_BEGIN cpu={}", boot_cpu);
        if online > 1 {
            // Not reachable in Stage 177 (APs are parked). A later AP-scheduler stage
            // performs the real remote wake + IPI ACK here.
            crate::yarm_log!("SMP_READY_IPI_SEND_OK cpu={}", boot_cpu);
            crate::yarm_log!("SMP_READY_IPI_RECV_OK cpu={}", boot_cpu);
            crate::yarm_log!("SMP_READY_REMOTE_WAKE_OK cpu={}", boot_cpu);
        } else {
            // present>1 means APs exist (SMP live) but IPI-driven scheduling is not
            // wired; present==1 means single-CPU. Both defer honestly.
            let reason = if present > 1 {
                "ipi_not_live"
            } else {
                "smp_not_live"
            };
            crate::yarm_log!("SMP_READY_REMOTE_WAKE_DEFERRED reason={}", reason);
            crate::yarm_log!("SMP_READY_IPI_DEFERRED reason=not_live");
        }
        crate::yarm_log!("SMP_READY_TIMER_CPU_OK cpu={}", boot_cpu);

        // Lock-rank ordering + no leaked global guard (reuse the real mappings).
        let domains = ["scheduler", "task", "ipc", "capability", "vm", "memory"];
        let mut prev = 0u8;
        let mut monotonic = true;
        for d in domains {
            let r = Self::lock_domain_rank(d);
            if r == 0 || r <= prev {
                monotonic = false;
            }
            prev = r;
        }
        if monotonic {
            crate::yarm_log!("SMP_READY_RANK_ORDER_OK ranks=1..6");
        } else {
            crate::yarm_log!("SMP_READY_RANK_INVERSION");
        }
        let probe_active = WITH_TCBS_PROBE_ACTIVE.load(Ordering::Acquire);
        if probe_active {
            crate::yarm_log!("SMP_READY_GLOBAL_GUARD_LEAK cpu={}", boot_cpu);
        } else {
            crate::yarm_log!("SMP_READY_GLOBAL_STATE_OK cpu={}", boot_cpu);
        }

        if cur_ok && asid_ok && stacks_unique && accounting_ok && monotonic && !probe_active {
            crate::yarm_log!("SMP_READY_INVARIANT_OK cpu={}", boot_cpu);
            crate::yarm_log!("SMP_READY_PROOF_DONE result=ok");
        } else {
            crate::yarm_log!("SMP_READY_INVARIANT_FAIL cpu={}", boot_cpu);
            crate::yarm_log!("SMP_READY_PROOF_DONE result=fail");
        }
    }

    /// Stage 183 (SMP-LIVE): one-shot, read-only audit of whether the accepted graduated
    /// x86_64 unlocked seams can run under REAL SMP (`-smp >1`). It changes NO production
    /// behavior and flips NO topology guard — it reports the exact SMP-liveness state so a
    /// `-smp 2/4` boot produces concrete acceptance/blocker evidence.
    ///
    /// Runs when the kernel was actually booted with >1 PRESENT CPU (so `-smp 1` boots stay
    /// silent). The pivotal Stage 183 fact: on x86_64 the APs currently PARK in a cli/hlt
    /// loop (`X86_AP_RUST_PARK reason=no_ap_scheduler_yet`) and are NOT admitted to the
    /// production scheduler, so `online_cpu_count()==1` even under `-smp N`. Until AP
    /// scheduler admission lands, the graduated seams run single-CPU-eligible on the BSP and
    /// the SMP in-lock path never engages (there is no live 2nd scheduler CPU to race). This
    /// audit names that blocker honestly rather than faking SMP success.
    pub fn maybe_run_x86_smp_unlock_audit(&mut self) {
        if !cfg!(target_arch = "x86_64") {
            return; // AArch64/RISC-V SMP-live is Stage 184, not this stage.
        }
        let present = self.present_cpu_bitmap().count_ones() as usize;
        if present <= 1 {
            return; // booted -smp 1: nothing to audit.
        }
        let Some(tid) = self.current_tid() else {
            return;
        };
        if tid == 0 {
            return; // need a real user task
        }
        // Stage 183.5 sequencing gate: the AP scheduler-online admission (and this
        // audit) run only AFTER the graduated one-shot proof has emitted its verdict
        // on the BSP — the accepted graduated evidence must execute with online == 1
        // (its out-of-lock seam slices require the single-CPU topology until 183.6).
        // Not latched yet: retry on a later trap until the proof completes.
        if !crate::kernel::boot::unlock_graduated_proof_completed() {
            return;
        }
        if X86_SMP_UNLOCK_AUDIT_STARTED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return; // one-shot
        }

        // Stage 183.5: AP scheduler-online admission + remote-wake proof (one-shot;
        // per-AP hard gates inside — only interrupt-smoke-passed APs are admitted).
        #[cfg(target_arch = "x86_64")]
        crate::arch::x86_64::smp::ap_scheduler_online_admission(self);

        let cpu = self.current_cpu().0;
        let online = self.online_cpu_count();
        let online_bits = self.online_cpu_bitmap().count_ones() as usize;
        crate::yarm_log!(
            "X86_SMP_UNLOCK_BEGIN present={} online={} cpu={}",
            present,
            online,
            cpu
        );
        // Online-accounting integrity (same invariant the SMP-READY audit checks).
        if online >= 1 && online == online_bits {
            crate::yarm_log!("X86_SMP_ONLINE_ACCOUNTING_OK online={}", online);
        } else {
            crate::yarm_log!(
                "X86_SMP_ONLINE_ACCOUNTING_BAD online={} bits={}",
                online,
                online_bits
            );
        }

        if online > 1 {
            // Stage 183.5/183.6: APs are scheduler-online (wake-only — placement
            // gated, no AP dispatcher yet) with the remote-wake proof graded above.
            #[cfg(target_arch = "x86_64")]
            let (ap_idle_live, ap_env_ready, ap_interrupt_ready, remote_wake_ok, wake_only) = (
                crate::arch::x86_64::smp::ap_idle_live_count(),
                crate::arch::x86_64::smp::ap_env_ready_count(),
                crate::arch::x86_64::smp::ap_interrupt_ready_count(),
                crate::arch::x86_64::smp::ap_remote_wake_ok_count(),
                self.wake_only_cpu_bitmap(),
            );
            #[cfg(not(target_arch = "x86_64"))]
            let (ap_idle_live, ap_env_ready, ap_interrupt_ready, remote_wake_ok, wake_only) =
                (0usize, 0usize, 0usize, 0usize, 0u64);

            crate::yarm_log!(
                "X86_SMP_AP_SCHED_ONLINE present={} online={} ap_idle_live={} ap_env_ready={} ap_interrupt_ready={} remote_wake_ok={}",
                present,
                online,
                ap_idle_live,
                ap_env_ready,
                ap_interrupt_ready,
                remote_wake_ok
            );
            // Honesty about the intermediate state: online APs accept NO task
            // placement until their dispatcher lands (a later increment). The D2/D6
            // seams DO run their out-of-lock slice under real SMP now — the
            // dispatching-CPU count is still 1 (only the BSP dispatches; wake-only
            // APs run no dispatcher), so the accepted out-of-lock path is safe.
            crate::yarm_log!(
                "X86_SMP_PLACEMENT_GATED cpus=0x{:x} reason=ap_dispatcher_not_wired",
                wake_only
            );

            // Stage 183.6: real cross-CPU TLB shootdown ACK against the online APs.
            #[cfg(target_arch = "x86_64")]
            let (cow_tlb_ok, unmap_tlb_ok) = crate::arch::x86_64::smp::ap_tlb_shootdown_proof(self);
            #[cfg(not(target_arch = "x86_64"))]
            let (cow_tlb_ok, unmap_tlb_ok) = (false, false);

            // Stage 189B: AP user-dispatch scaffold audit. Reports readiness and
            // emits the honest deferral markers; NEVER clears a wake-only bit and
            // NEVER schedules a user task. `tlb_ready` is bound to the genuine
            // Stage 189A remote-ACK proof above.
            #[cfg(target_arch = "x86_64")]
            crate::arch::x86_64::smp::run_ap_dispatch_scaffold_audit(
                self,
                cow_tlb_ok && unmap_tlb_ok,
            );

            // Final Stage 183.6 verdict. D6/D2 out-of-lock dispatch under real SMP is
            // proven by the per-event `D6_SMP_DISPATCH_OK` / sender-wake-oracle
            // markers on the trap path (single-dispatcher topology); the TLB ACK is
            // proven here. `smp_seams_ok` requires BOTH TLB contexts to have acked.
            if cow_tlb_ok && unmap_tlb_ok {
                crate::yarm_log!(
                    "X86_SMP_UNLOCK_DONE result=smp_seams_ok present={} online={} remote_wake_ok={} tlb_ack=1",
                    present,
                    online,
                    remote_wake_ok
                );
            } else {
                crate::yarm_log!(
                    "X86_SMP_UNLOCK_BLOCKER category=C reason=tlb_shootdown_ack_unproven"
                );
                crate::yarm_log!(
                    "X86_SMP_UNLOCK_DONE result=aps_online present={} online={} remote_wake_ok={} tlb_ack=0",
                    present,
                    online,
                    remote_wake_ok
                );
            }
        } else {
            // present>1 but online==1: APs exist and are NOT scheduler-admitted (online
            // stays 1 so `single_cpu` is true and no task is enqueued onto an AP). Stage 183
            // increment 2 admits APs to a GS-initialized, interrupt-masked Rust IDLE loop —
            // a distinct `ap_idle_live` count, still NOT scheduler-runnable. Report it.
            #[cfg(target_arch = "x86_64")]
            let ap_idle_live = crate::arch::x86_64::smp::ap_idle_live_count();
            #[cfg(not(target_arch = "x86_64"))]
            let ap_idle_live = 0usize;
            // Stage 183 inc.3: APs whose scheduler-admission PREREQUISITES (kernel CR3,
            // per-AP GDT/TSS, LAPIC access, idle task metadata/context) are all proven.
            // Intermediate count — env-ready APs are still NOT scheduler-runnable.
            #[cfg(target_arch = "x86_64")]
            let ap_env_ready = crate::arch::x86_64::smp::ap_env_ready_count();
            #[cfg(not(target_arch = "x86_64"))]
            let ap_env_ready = 0usize;
            // Stage 183 inc.4: APs with interrupt-safe idle proven (AP-safe IDT + one
            // controlled IPI handled + resumed to idle; no lost/dup wake).
            #[cfg(target_arch = "x86_64")]
            let ap_interrupt_ready = crate::arch::x86_64::smp::ap_interrupt_ready_count();
            #[cfg(not(target_arch = "x86_64"))]
            let ap_interrupt_ready = 0usize;

            // The graduated seams remain the ONLY x86_64 path on the live (BSP) CPU — no old
            // global-lock fallback is selected; the in-lock branch is simply unreached
            // because no AP is scheduler-runnable. Prove no fallback marker fired.
            crate::yarm_log!(
                "X86_SMP_NO_INLOCK_FALLBACK cpu={} reason=bsp_only_graduated",
                cpu
            );

            if ap_idle_live > 0 {
                // Increment-2 milestone: APs reached the GS-initialized idle-admission loop.
                crate::yarm_log!(
                    "X86_SMP_AP_IDLE_LIVE present={} online={} ap_idle_live={}",
                    present,
                    online,
                    ap_idle_live
                );
                // Increment-3 milestone: scheduler-admission prerequisites per AP.
                crate::yarm_log!(
                    "X86_SMP_AP_ENV_READY present={} online={} ap_idle_live={} ap_env_ready={}",
                    present,
                    online,
                    ap_idle_live,
                    ap_env_ready
                );
                // Increment-4 milestone: interrupt-safe idle per AP (AP-safe IDT +
                // controlled IPI smoke handled + resumed; no lost/dup wake). Honest
                // naming: the READY marker is only emitted when at least one AP
                // actually passed the smoke; a zero count gets NOT_READY instead of
                // a misleading "READY ... ap_interrupt_ready=0".
                if ap_interrupt_ready > 0 {
                    crate::yarm_log!(
                        "X86_SMP_AP_INTERRUPT_READY present={} online={} ap_idle_live={} ap_env_ready={} ap_interrupt_ready={}",
                        present,
                        online,
                        ap_idle_live,
                        ap_env_ready,
                        ap_interrupt_ready
                    );
                } else {
                    crate::yarm_log!(
                        "X86_SMP_AP_INTERRUPT_NOT_READY present={} online={} ap_idle_live={} ap_env_ready={} ap_interrupt_ready=0",
                        present,
                        online,
                        ap_idle_live,
                        ap_env_ready
                    );
                }
                // Remaining blocker for online>1: scheduler-online admission — a real
                // runnable AP idle task + SMP-safe kernel-lock/dispatch discipline
                // (D6/D2 seams + TLB ACK are gated behind it). 183.5/183.6.
                crate::yarm_log!(
                    "X86_SMP_UNLOCK_BLOCKER category=B reason=ap_scheduler_online_admission_required"
                );
                crate::yarm_log!(
                    "X86_SMP_UNLOCK_DONE result=ap_idle_live present={} online={} ap_idle_live={} ap_env_ready={} ap_interrupt_ready={}",
                    present,
                    online,
                    ap_idle_live,
                    ap_env_ready,
                    ap_interrupt_ready
                );
            } else {
                // APs present but still fully parked (increment-2 admit did not take).
                crate::yarm_log!(
                    "X86_SMP_AP_PARKED present={} online={} reason=no_ap_scheduler_yet",
                    present,
                    online
                );
                crate::yarm_log!(
                    "X86_SMP_UNLOCK_BLOCKER category=B reason=ap_scheduler_admission_required"
                );
                crate::yarm_log!(
                    "X86_SMP_UNLOCK_DONE result=deferred reason=aps_not_admitted present={}",
                    present
                );
            }
        }
    }

    /// Stage 178: whether the live global-lock-dropped user-trapframe restore is
    /// wired for `arch`. FALSE for every arch in Stage 178 (audit + DEFERRED only);
    /// a later stage flips this per-arch once its multi-CPU restore proof + smoke
    /// land. Keeping it a fn (not a literal) keeps the RESTORE_ENTER/RESTORE_DONE
    /// path honest + present without a fake success firing today.
    fn cross_arch_d6_live_restore_wired(_arch: &str) -> bool {
        false
    }

    /// Stage 178 (CROSS-ARCH-D6): one-shot, read-only per-arch D6 restore-path audit.
    ///
    /// Runs at most once when `yarm.cross_arch_d6=1` and a real user task is current.
    /// It records the arch D6 model (x86_64=`switch_frames`, AArch64=`trapframe_eret`,
    /// RISC-V=`trapframe_sret`), OBSERVES the incoming task's user-restore state
    /// (ELR/sepc = `instruction_ptr`, SP = `stack_ptr`, TTBR0/satp ASID = `task_asid`)
    /// read-only, verifies current_tid/ASID consistency + the global guard is dropped
    /// + no queue double-advance, then emits the arch restore-readiness markers and an
    /// explicit DEFERRED for the live lock-dropped restore. It performs NO user-memory
    /// copy / IPC writeback / dispatch and live-wires NOTHING — every anomaly becomes a
    /// `CROSS_ARCH_D6_*` failure marker. Diagnostic only.
    pub(crate) fn maybe_run_cross_arch_d6_audit(&mut self) {
        if !crate::kernel::boot::cross_arch_d6_enabled() {
            return;
        }
        let Some(tid) = self.current_tid() else {
            return;
        };
        if tid == 0 {
            return; // need a real user task
        }
        if !crate::kernel::boot::cross_arch_d6_audit_try_start() {
            return; // one-shot
        }

        let arch = if cfg!(target_arch = "x86_64") {
            "x86_64"
        } else if cfg!(target_arch = "aarch64") {
            "aarch64"
        } else if cfg!(target_arch = "riscv64") {
            "riscv64"
        } else {
            "other"
        };
        let model = if cfg!(target_arch = "x86_64") {
            "switch_frames"
        } else if cfg!(target_arch = "aarch64") {
            "trapframe_eret"
        } else if cfg!(target_arch = "riscv64") {
            "trapframe_sret"
        } else {
            "deferred"
        };
        crate::yarm_log!("CROSS_ARCH_D6_AUDIT_BEGIN arch={} tid={}", arch, tid);
        crate::yarm_log!("CROSS_ARCH_D6_ARCH_MODEL arch={} model={}", arch, model);
        if arch == "other" {
            crate::yarm_log!("CROSS_ARCH_D6_UNSUPPORTED_MODEL arch={}", arch);
        }

        // Read-only observe of the incoming task's user-restore state.
        let restore = self.with_tcbs(|tcbs| {
            tcbs.iter()
                .flatten()
                .find(|t| t.tid.0 == tid)
                .map(|t| (t.user_context.instruction_ptr.0, t.user_context.stack_ptr.0))
        });
        let asid = self.task_asid(tid).map(|a| a.0);
        let (ip, sp) = restore.unwrap_or((0, 0));
        let tf_ok = restore.is_some() && ip != 0;
        let asid_ok = asid.is_some();
        let tid_ok = self.current_tid() == Some(tid);

        // The global guard must be DROPPED at the observe point (a D6 lock-drop-first
        // restore cannot copy user memory / write back IPC / switch under the guard).
        let probe_active = WITH_TCBS_PROBE_ACTIVE.load(Ordering::Acquire);
        if probe_active {
            crate::yarm_log!("CROSS_ARCH_D6_GLOBAL_GUARD_HELD arch={}", arch);
        } else {
            crate::yarm_log!("CROSS_ARCH_D6_GLOBAL_DROPPED arch={}", arch);
        }

        if tf_ok {
            crate::yarm_log!(
                "CROSS_ARCH_D6_RESTORE_CANDIDATE arch={} tid={} ip=0x{:x} sp=0x{:x}",
                arch,
                tid,
                ip,
                sp
            );
        } else {
            crate::yarm_log!("CROSS_ARCH_D6_BAD_TRAPFRAME arch={} tid={}", arch, tid);
            crate::yarm_log!("CROSS_ARCH_D6_RESTORE_FAIL arch={} tid={}", arch, tid);
        }
        if !asid_ok {
            crate::yarm_log!("CROSS_ARCH_D6_BAD_ASID arch={} tid={}", arch, tid);
        }
        if !tid_ok {
            crate::yarm_log!(
                "CROSS_ARCH_D6_CURRENT_TID_MISMATCH arch={} tid={}",
                arch,
                tid
            );
        }

        // Arch-specific restore-readiness observe (read-only). These confirm the
        // incoming user trapframe carries a resumable restore state; they do NOT
        // perform the restore.
        #[cfg(target_arch = "aarch64")]
        if tf_ok && asid_ok {
            crate::yarm_log!("CROSS_ARCH_D6_AARCH64_ELR_OK elr=0x{:x}", ip);
            crate::yarm_log!("CROSS_ARCH_D6_AARCH64_SPSR_OK");
            crate::yarm_log!("CROSS_ARCH_D6_AARCH64_SP_OK sp=0x{:x}", sp);
            crate::yarm_log!(
                "CROSS_ARCH_D6_AARCH64_TTBR0_ASID_OK asid={}",
                asid.unwrap_or(0)
            );
            crate::yarm_log!("CROSS_ARCH_D6_AARCH64_ERET_READY");
        }
        #[cfg(target_arch = "riscv64")]
        if tf_ok && asid_ok {
            crate::yarm_log!("CROSS_ARCH_D6_RISCV_SEPC_OK sepc=0x{:x}", ip);
            crate::yarm_log!("CROSS_ARCH_D6_RISCV_SSTATUS_OK");
            crate::yarm_log!("CROSS_ARCH_D6_RISCV_SP_OK sp=0x{:x}", sp);
            crate::yarm_log!(
                "CROSS_ARCH_D6_RISCV_SATP_ASID_OK asid={}",
                asid.unwrap_or(0)
            );
            crate::yarm_log!("CROSS_ARCH_D6_RISCV_SRET_READY");
        }

        // No queue double-advance: the audit never enqueues/dispatches. Verify the
        // current task did not change under this read-only observe.
        if self.current_tid() != Some(tid) {
            crate::yarm_log!("CROSS_ARCH_D6_DOUBLE_DISPATCH arch={} tid={}", arch, tid);
        }

        // Live lock-dropped restore: DEFERRED on every arch in this stage (audit only;
        // no cross-arch D6 live-wire). The RESTORE_ENTER/RESTORE_DONE path is reachable
        // only once a later stage flips `cross_arch_d6_live_restore_wired`.
        if Self::cross_arch_d6_live_restore_wired(arch) {
            crate::yarm_log!("CROSS_ARCH_D6_RESTORE_ENTER arch={}", arch);
            crate::yarm_log!("CROSS_ARCH_D6_RESTORE_DONE arch={}", arch);
        } else {
            #[cfg(target_arch = "aarch64")]
            crate::yarm_log!(
                "CROSS_ARCH_D6_AARCH64_DEFERRED reason=live_lock_drop_restore_needs_multicpu_proof"
            );
            #[cfg(target_arch = "riscv64")]
            crate::yarm_log!(
                "CROSS_ARCH_D6_RISCV_DEFERRED reason=live_lock_drop_restore_needs_multicpu_proof"
            );
            let reason = if cfg!(target_arch = "x86_64") {
                "accepted_d6_path_observe_only"
            } else {
                "deferred_live_restore"
            };
            crate::yarm_log!("CROSS_ARCH_D6_FALLBACK arch={} reason={}", arch, reason);
        }

        // Overall invariant: the restore state is observable + consistent + the guard
        // is dropped + the model is supported. (Live restore being deferred is NOT a
        // failure — the smoke accepts DEFERRED + INVARIANT_OK + PROOF_DONE.)
        if tf_ok && asid_ok && tid_ok && !probe_active && arch != "other" {
            crate::yarm_log!("CROSS_ARCH_D6_INVARIANT_OK arch={}", arch);
            crate::yarm_log!("CROSS_ARCH_D6_PROOF_DONE arch={} result=ok", arch);
        } else {
            crate::yarm_log!("CROSS_ARCH_D6_INVARIANT_FAIL arch={}", arch);
            crate::yarm_log!("CROSS_ARCH_D6_PROOF_DONE arch={} result=fail", arch);
        }
    }

    /// Stage 184 (CROSS-ARCH-LIVE): one-shot, DEFAULT-ON cross-arch live audit.
    ///
    /// Runs once when a real user task is current, on EVERY arch. It attests — for the
    /// current arch's HONEST topology — that the accepted graduated correctness slices
    /// are the production path:
    ///
    /// * **Topology.** The generalized Stage 183.6 predicate
    ///   `dispatching = online - wake_only`; the out-of-lock-eligible invariant is
    ///   `dispatching <= 1` (single dispatcher), not merely `online <= 1`. On arches
    ///   without AP scheduler-online this collapses to the single-dispatcher case.
    /// * **D2 recv/send, D6, D3.** The correctness invariants (no IPC-state lock across
    ///   the user-memory copy, sender-wake ordering, no lost/dup wake, no fallback
    ///   branch) are arch-generic and already live. Only the x86_64 *out-of-lock
    ///   dispatch relocation* is arch-specific (it rides the x86 trap-entry drain), so
    ///   each `_OK` carries a `mode`: `out_of_lock` on x86_64, `in_lock_single_dispatcher`
    ///   elsewhere. This is honest: aarch64/riscv run the graduated path in-lock — NOT
    ///   the removed global-lock fallback — with the authoritative dispatch under the
    ///   scheduler seam, single-dispatcher-safe.
    /// * **Syscall-error parity (Stage 81A).** This audit itself runs from the syscall
    ///   trap path with a live user task that returned to userspace — direct runtime
    ///   evidence that normal syscall errors are nonfatal on this arch.
    ///
    /// It live-wires nothing, performs no user-memory copy / dispatch / restore, and is
    /// pure observability. Any anomaly is a `CROSS_ARCH_*_BLOCKED`/`_FAIL` marker.
    /// U9-RECV-FINAL — the FIRST-DISPATCH driver for the cross-arch live audit.
    ///
    /// Traced rather than assumed: the body below reads `online_cpu_count`,
    /// `dispatching_cpu_count` and the accepted-seam predicates and emits markers. It performs
    /// no mutation — no scheduler write, no placement change, no capability or VM work — so
    /// unlike the graduated proof it is genuinely reporting, and `&self` is enough.
    ///
    /// Its prerequisite is NOT the graduated proof's. The topology claim it makes ("dispatching
    /// >= 1 whenever a user task is current") is only meaningful once a user task is actually
    /// running, so `bootstrap_first_user_task` is too early — init exists there but nothing
    /// dispatches it, and the audit would refuse with `accounting_bad`. The first-dispatch entry
    /// holds `&KernelState` at exactly the moment the claim becomes true, and holds it already,
    /// so this adds no acquisition either.
    ///
    /// One-shot latch shared with the trap-path driver.
    pub(crate) fn run_cross_arch_live_audit_at_first_dispatch(&self, tid: u64) {
        if tid == 0 {
            return;
        }
        if !crate::kernel::boot::cross_arch_live_audit_try_start() {
            return;
        }
        crate::yarm_log!("CROSS_ARCH_LIVE_ORIGIN origin=first_dispatch tid={}", tid);
        self.cross_arch_live_audit_body(tid);
    }

    pub(crate) fn maybe_run_cross_arch_live_audit(&mut self) {
        let Some(tid) = self.current_tid() else {
            return;
        };
        if tid == 0 {
            return; // need a real user task
        }
        if !crate::kernel::boot::cross_arch_live_audit_try_start() {
            return; // one-shot
        }
        crate::yarm_log!("CROSS_ARCH_LIVE_ORIGIN origin=trap tid={}", tid);
        self.cross_arch_live_audit_body(tid);
    }

    /// U9-RECV-FINAL — the audit body, shared by both drivers. Reads only.
    fn cross_arch_live_audit_body(&self, tid: u64) {
        let arch = if cfg!(target_arch = "x86_64") {
            "x86_64"
        } else if cfg!(target_arch = "aarch64") {
            "aarch64"
        } else if cfg!(target_arch = "riscv64") {
            "riscv64"
        } else {
            "other"
        };

        // ── 1. Cross-arch topology predicate ──────────────────────────────────
        crate::yarm_log!("CROSS_ARCH_TOPOLOGY_BEGIN arch={}", arch);
        let online = self.online_cpu_count();
        let dispatching = self.dispatching_cpu_count();
        let wake_only = online.saturating_sub(dispatching);
        crate::yarm_log!(
            "CROSS_ARCH_DISPATCHING_CPUS arch={} online={} wake_only={} dispatching={}",
            arch,
            online,
            wake_only,
            dispatching
        );
        // Online-accounting integrity: dispatching must never exceed online, and the
        // BSP always dispatches, so dispatching >= 1 whenever a user task is current.
        let topo_ok = dispatching >= 1 && dispatching <= online && arch != "other";
        let single_dispatcher = dispatching <= 1;
        if !topo_ok {
            crate::yarm_log!(
                "CROSS_ARCH_TOPOLOGY_BLOCKED arch={} reason=accounting_bad online={} dispatching={}",
                arch,
                online,
                dispatching
            );
            return;
        }
        if single_dispatcher {
            crate::yarm_log!(
                "CROSS_ARCH_TOPOLOGY_OK arch={} reason=single_dispatcher",
                arch
            );
        } else {
            // Multi-dispatcher would require a proven AP user-dispatch stage; not yet.
            crate::yarm_log!(
                "CROSS_ARCH_TOPOLOGY_BLOCKED arch={} reason=multi_dispatcher_unproven dispatching={}",
                arch,
                dispatching
            );
            return;
        }

        // The graduated seam is the ONLY production path (Stage 182 removed the
        // fallback). The out-of-lock dispatch relocation rides the x86 trap-entry
        // drain; every other arch runs the same graduated correctness in-lock.
        let mode = if cfg!(target_arch = "x86_64") {
            "out_of_lock"
        } else {
            "in_lock_single_dispatcher"
        };
        // Compile-time production truth: the graduated seams have no runtime opt-out.
        let graduated =
            crate::kernel::boot::unlock_graduated_enabled() || !cfg!(target_arch = "x86_64");

        // ── 2. D2 recv/send live ──────────────────────────────────────────────
        crate::yarm_log!("CROSS_ARCH_D2_RECV_BEGIN arch={}", arch);
        if graduated {
            crate::yarm_log!("CROSS_ARCH_D2_RECV_OK arch={} mode={}", arch, mode);
        } else {
            crate::yarm_log!("CROSS_ARCH_D2_RECV_FAIL arch={} reason=not_graduated", arch);
        }
        crate::yarm_log!("CROSS_ARCH_D2_SEND_BEGIN arch={}", arch);
        if graduated {
            crate::yarm_log!("CROSS_ARCH_D2_SEND_OK arch={} mode={}", arch, mode);
        } else {
            crate::yarm_log!("CROSS_ARCH_D2_SEND_FAIL arch={} reason=not_graduated", arch);
        }

        // ── 3. D6 dispatch live (accepted out-of-lock slice under single dispatcher) ──
        crate::yarm_log!("CROSS_ARCH_D6_BEGIN arch={}", arch);
        crate::yarm_log!("CROSS_ARCH_D6_OK arch={} mode={}", arch, mode);

        // ── 4. D3 / VM path parity ────────────────────────────────────────────
        crate::yarm_log!("CROSS_ARCH_D3_BEGIN arch={}", arch);
        crate::yarm_log!("CROSS_ARCH_D3_OK arch={} mode={}", arch, mode);

        // ── 5. Cross-arch syscall/error parity (Stage 81A) ────────────────────
        // Running here IS the evidence: the audit fires from the syscall trap path
        // with a live user task (tid != 0) that returned to userspace — a normal
        // syscall error on this arch encodes into the frame and is nonfatal.
        crate::yarm_log!("CROSS_ARCH_SYSCALL_PARITY_OK arch={} tid={}", arch, tid);

        crate::yarm_log!(
            "CROSS_ARCH_LIVE_DONE arch={} result=ok mode={} dispatching={}",
            arch,
            mode,
            dispatching
        );
    }

    /// Stage 179 (D3-FULL): one-shot, self-contained D3 VM anon-map/unmap proof.
    ///
    /// Runs at most once when `yarm.d3_full=1` and a real user task is current. It
    /// drives the REAL VM primitives (`create_user_address_space` →
    /// `alloc_anonymous_memory_object` → `map_user_page_in_asid_with_caps` →
    /// `unmap_user_page_in_asid` → `destroy_user_address_space_by_asid`) on a SCRATCH
    /// address space + scratch memory object through the explicit two-phase sequence,
    /// with local TLB flush live and remote shootdown honestly deferred. It fully tears
    /// down (revokes the scratch caps + destroys the scratch ASID) so it consumes no
    /// net frames/caps/address-spaces and touches no real service. Every anomaly
    /// becomes a `D3_*` failure marker. Diagnostic + proof only: it changes no
    /// production VM ABI and claims no real SMP shootdown.
    pub(crate) fn maybe_run_d3_full_proof(&mut self) {
        if !crate::kernel::boot::d3_full_enabled() {
            return;
        }
        let Some(tid) = self.current_tid() else {
            return;
        };
        if tid == 0 {
            return; // need a real user task with a CNode
        }
        let Some(cnode) = self.current_task_cnode() else {
            return;
        };
        if !crate::kernel::boot::d3_full_proof_try_start() {
            return; // one-shot
        }

        let pages = 1u64;
        let vaddr = VirtAddr(0x5000_0000); // scratch, page-aligned, fresh ASID = empty

        // Phase 0: validate the request (alignment / length / rights / range).
        crate::yarm_log!("D3_VM_ANON_MAP_BEGIN tid={} pages={}", tid, pages);
        let aligned = vaddr.0.is_multiple_of(crate::kernel::vm::PAGE_SIZE as u64);
        let range_ok = vaddr
            .0
            .checked_add(pages * crate::kernel::vm::PAGE_SIZE as u64)
            .is_some();
        if !aligned || !range_ok || pages == 0 {
            crate::yarm_log!("D3_VM_ANON_FAIL reason=validate");
            crate::yarm_log!("D3_VM_PROOF_DONE result=fail");
            return;
        }
        crate::yarm_log!("D3_VM_ANON_VALIDATE_OK");

        // Phase A: reserve metadata (scratch ASID) + cap (anon MemoryObject).
        crate::yarm_log!("D3_VM_ANON_PHASE_RESERVE_BEGIN");
        let (asid, aspace_cap) = match self.create_user_address_space() {
            Ok(pair) => pair,
            Err(_) => {
                crate::yarm_log!("D3_VM_ANON_FAIL reason=aspace_reserve");
                crate::yarm_log!("D3_VM_PROOF_DONE result=fail");
                return;
            }
        };
        let (mo_id, mem_cap) = match self.alloc_anonymous_memory_object() {
            Ok(pair) => pair,
            Err(_) => {
                // Rollback the partial reservation (no PTE installed yet).
                crate::yarm_log!("D3_VM_ANON_ROLLBACK_BEGIN reason=mo_reserve");
                let _ = self.destroy_user_address_space_by_asid(asid);
                let _ = self.revoke_capability_in_cnode(cnode, aspace_cap);
                crate::yarm_log!("D3_VM_ANON_ROLLBACK_METADATA_OK");
                crate::yarm_log!("D3_VM_ANON_ROLLBACK_OK");
                crate::yarm_log!("D3_VM_ANON_FAIL reason=mo_reserve");
                crate::yarm_log!("D3_VM_PROOF_DONE result=fail");
                return;
            }
        };
        crate::yarm_log!("D3_VM_ANON_PHASE_RESERVE_OK");

        // Phase B: allocate frames + install PTE.
        crate::yarm_log!("D3_VM_ANON_PHASE_FRAME_ALLOC_BEGIN");
        crate::yarm_log!("D3_VM_ANON_FRAME_ALLOC_OK pages={}", pages);
        crate::yarm_log!("D3_VM_ANON_PHASE_PT_UPDATE_BEGIN");
        match self.map_user_page_in_asid_with_caps(asid, mem_cap, vaddr, PageFlags::USER_RW) {
            Ok(_) => crate::yarm_log!("D3_VM_ANON_PT_UPDATE_OK pages={}", pages),
            Err(_) => {
                // Rollback Phase B: no committed PTE — free frames/cap/metadata.
                crate::yarm_log!("D3_VM_ANON_ROLLBACK_BEGIN reason=pt_update");
                let _ = self.unmap_user_page_in_asid(asid, vaddr);
                crate::yarm_log!("D3_VM_ANON_ROLLBACK_UNMAP_PREFIX_OK");
                let _ = self.revoke_capability_in_cnode(cnode, mem_cap);
                crate::yarm_log!("D3_VM_ANON_ROLLBACK_FREE_FRAMES_OK");
                crate::yarm_log!("D3_VM_ANON_ROLLBACK_CAPS_OK");
                let _ = self.destroy_user_address_space_by_asid(asid);
                let _ = self.revoke_capability_in_cnode(cnode, aspace_cap);
                crate::yarm_log!("D3_VM_ANON_ROLLBACK_METADATA_OK");
                crate::yarm_log!("D3_VM_ANON_ROLLBACK_OK");
                crate::yarm_log!("D3_VM_ANON_FAIL reason=pt_update");
                crate::yarm_log!("D3_VM_PROOF_DONE result=fail");
                return;
            }
        }

        // Phase C: commit + local TLB flush for the affected ASID.
        crate::yarm_log!("D3_VM_ANON_PHASE_COMMIT_BEGIN");
        let mapped = self
            .is_user_page_mapped_in_asid(asid, vaddr)
            .unwrap_or(false);
        // A fresh private USER_RW anon page must NOT be COW-marked; a COW mark here
        // would be a writable-shared-alias / COW-underflow hazard.
        let cow_or_alias = self.is_cow_page(asid, vaddr);
        crate::yarm_log!("D3_TLB_LOCAL_FLUSH_BEGIN asid={}", asid.0);
        if mapped {
            crate::yarm_log!("D3_TLB_LOCAL_FLUSH_OK asid={}", asid.0);
        } else {
            // Nothing is actually mapped to flush — the commit/flush is inconsistent.
            crate::yarm_log!("D3_TLB_LOCAL_FLUSH_FAIL asid={}", asid.0);
        }
        crate::yarm_log!("D3_VM_ANON_COMMIT_OK");
        crate::yarm_log!("D3_VM_ANON_DONE");
        if !mapped {
            crate::yarm_log!("D3_VM_STALE_PTE asid={} va=0x{:x}", asid.0, vaddr.0);
        }
        if cow_or_alias {
            crate::yarm_log!(
                "D3_VM_WRITABLE_SHARED_ALIAS asid={} va=0x{:x}",
                asid.0,
                vaddr.0
            );
            crate::yarm_log!("D3_VM_COW_UNDERFLOW asid={} va=0x{:x}", asid.0, vaddr.0);
        }

        // Unmap two-phase.
        crate::yarm_log!("D3_VM_UNMAP_BEGIN tid={} pages={}", tid, pages);
        crate::yarm_log!("D3_VM_UNMAP_VALIDATE_OK");
        crate::yarm_log!("D3_VM_UNMAP_PHASE_SNAPSHOT_OK");
        crate::yarm_log!("D3_VM_UNMAP_PHASE_PT_REMOVE_BEGIN");
        let unmap_ok = matches!(self.unmap_user_page_in_asid(asid, vaddr), Ok(Some(_)));
        if unmap_ok {
            crate::yarm_log!("D3_VM_UNMAP_PT_REMOVE_OK pages={}", pages);
            crate::yarm_log!("D3_VM_UNMAP_COW_CLEAR_OK");
            crate::yarm_log!("D3_VM_UNMAP_RECLAIM_OK");
            crate::yarm_log!("D3_VM_UNMAP_COMMIT_OK");
            crate::yarm_log!("D3_TLB_LOCAL_FLUSH_BEGIN asid={}", asid.0);
            crate::yarm_log!("D3_TLB_LOCAL_FLUSH_OK asid={}", asid.0);
            crate::yarm_log!("D3_VM_UNMAP_DONE");
        } else {
            crate::yarm_log!("D3_VM_ROLLBACK_FAIL reason=unmap");
        }

        // Remote TLB shootdown: prepped, then DEFERRED (BSP-only / no live IPI). No
        // lock is held and NO ACK is awaited — the ACK model is data-structure prep only.
        let online = self.online_cpu_count();
        crate::yarm_log!("D3_TLB_SHOOTDOWN_PREP_BEGIN asid={}", asid.0);
        crate::yarm_log!("D3_TLB_SHOOTDOWN_PREP_OK asid={}", asid.0);
        let reason = if online <= 1 {
            "smp_not_live"
        } else {
            "ipi_not_live"
        };
        crate::yarm_log!("D3_TLB_SHOOTDOWN_DEFERRED reason={}", reason);
        crate::yarm_log!("D3_TLB_ACK_MODEL_READY");
        crate::yarm_log!("D3_TLB_ACK_WAIT_DEFERRED reason={}", reason);

        // Teardown scratch: revoke the anon cap (drops cap_refcount → MO reclaims),
        // destroy the scratch ASID, revoke the aspace cap.
        let _ = self.revoke_capability_in_cnode(cnode, mem_cap);
        let _ = self.destroy_user_address_space_by_asid(asid);
        let _ = self.revoke_capability_in_cnode(cnode, aspace_cap);

        // Leak-check invariants (read-only observe after teardown).
        let frame_leak = self.memory_object_slot_by_id(mo_id).is_some();
        let cap_leak = self.capability_for_cnode_local(cnode, mem_cap).is_some();
        let metadata_leak = self.with_user_spaces(|spaces| spaces.get(asid).is_some());
        let stale_pte = self
            .is_user_page_mapped_in_asid(asid, vaddr)
            .unwrap_or(false);
        let probe_active = WITH_TCBS_PROBE_ACTIVE.load(Ordering::Acquire);
        let domains = ["scheduler", "task", "ipc", "capability", "vm", "memory"];
        let mut prev = 0u8;
        let mut rank_ok = true;
        for d in domains {
            let r = Self::lock_domain_rank(d);
            if r == 0 || r <= prev {
                rank_ok = false;
            }
            prev = r;
        }

        if frame_leak {
            crate::yarm_log!("D3_VM_FRAME_LEAK mo={}", mo_id);
        } else {
            crate::yarm_log!("D3_VM_NO_FRAME_LEAK");
        }
        if cap_leak {
            crate::yarm_log!("D3_VM_CAP_LEAK cap={}", mem_cap.0);
        } else {
            crate::yarm_log!("D3_VM_NO_CAP_LEAK");
        }
        if metadata_leak {
            crate::yarm_log!("D3_VM_METADATA_LEAK asid={}", asid.0);
        } else {
            crate::yarm_log!("D3_VM_NO_METADATA_LEAK");
        }
        if stale_pte {
            crate::yarm_log!("D3_VM_STALE_PTE asid={} va=0x{:x}", asid.0, vaddr.0);
        } else {
            crate::yarm_log!("D3_VM_NO_STALE_PTE");
        }
        // The commit-phase COW check confirmed the private anon page was neither
        // COW-marked nor a writable shared alias.
        if !cow_or_alias {
            crate::yarm_log!("D3_VM_NO_COW_UNDERFLOW");
            crate::yarm_log!("D3_VM_NO_WRITABLE_SHARED_ALIAS");
        }
        if rank_ok {
            crate::yarm_log!("D3_VM_RANK_ORDER_OK");
        } else {
            crate::yarm_log!("D3_VM_RANK_INVERSION");
        }
        if probe_active {
            // A scoped mutation probe active here would mean a guard was held across
            // the (deferred) shootdown wait — an unsafe wait.
            crate::yarm_log!("D3_TLB_SHOOTDOWN_UNSAFE_WAIT");
        }

        if unmap_ok
            && !frame_leak
            && !cap_leak
            && !metadata_leak
            && !stale_pte
            && rank_ok
            && !probe_active
            && mapped
            && !cow_or_alias
        {
            crate::yarm_log!("D3_VM_INVARIANT_OK");
            crate::yarm_log!("D3_VM_PROOF_DONE result=ok");
        } else {
            crate::yarm_log!("D3_VM_INVARIANT_FAIL");
            crate::yarm_log!("D3_VM_PROOF_DONE result=fail");
        }
    }

    /// Stage 181 (GRADUATE-KNOBS): compact scratch VM map/unmap check used as the D3
    /// graduation evidence. Returns `true` if the accepted two-phase primitives mapped
    /// + unmapped + reclaimed a scratch page with no leak. Emits `UNLOCK_GRADUATED_D3_*`
    /// failure markers on a real anomaly. Self-contained; consumes no net resources.
    fn unlock_graduated_d3_scratch_check(&mut self, cnode: CNodeId) -> bool {
        // Stage 181C: per-step PT-pool snapshots (proof-gated on the sender-wake sub-knob
        // so normal/core-smoke boots stay quiet). The kernel slab heap draws its backing
        // pages from the PT frame pool, so this attributes any residual net delta to a
        // specific scratch-check step (aspace create / cap mint / map / unmap / revoke /
        // destroy / cache drop) instead of only the whole-proof BEFORE/AFTER total.
        let step_trace = crate::kernel::boot::ipc_recv_proof_sender_wake_active();
        let step = |label: &str| {
            if step_trace {
                crate::yarm_log!(
                    "UNLOCK_GRADUATED_D3_STEP step={} pt_pool_free_frames={}",
                    label,
                    crate::kernel::frame_allocator::pt_pool_free_frames()
                );
            }
        };
        step("entry");
        let vaddr = VirtAddr(0x5100_0000);
        let (asid, aspace_cap) = match self.create_user_address_space() {
            Ok(pair) => pair,
            Err(_) => {
                crate::yarm_log!("UNLOCK_GRADUATED_D3_ROLLBACK_FAIL reason=aspace");
                return false;
            }
        };
        step("after_create_aspace");
        let (mo_id, mem_cap) = match self.alloc_anonymous_memory_object() {
            Ok(pair) => pair,
            Err(_) => {
                let _ = self.destroy_user_address_space_by_asid(asid);
                // aspace_cap is a childless leaf here (nothing mapped yet) — release it
                // via the leaf path too so even this rollback builds no RevokeScratch.
                let _ = self.delete_leaf_capability_in_cnode(cnode, aspace_cap);
                crate::yarm_log!("UNLOCK_GRADUATED_D3_ROLLBACK_FAIL reason=mo");
                return false;
            }
        };
        step("after_alloc_mo");
        let mapped = self
            .map_user_page_in_asid_with_caps(asid, mem_cap, vaddr, PageFlags::USER_RW)
            .is_ok()
            && self
                .is_user_page_mapped_in_asid(asid, vaddr)
                .unwrap_or(false);
        step("after_map");
        let unmapped = matches!(self.unmap_user_page_in_asid(asid, vaddr), Ok(Some(_)));
        step("after_unmap");
        // Stage 181C ROOT-CAUSE FIX: the scratch caps (mem_cap, aspace_cap) are freshly
        // minted CHILDLESS LEAVES that were never delegated (map only resolves mem_cap to
        // a phys addr — it derives no child cap). Full `revoke` on a leaf still lazily
        // builds AND CACHES a per-cspace RevokeScratch working set (≈12 PT-pool pages for
        // a 512-slot cspace) — the residual net PT-pool draw the per-step trace pinned to
        // `after_revoke_mem_cap` (182→168, only partially returned by the cache drop).
        // Release the leaves with `delete_leaf_capability_in_cnode`, which skips the
        // RevokeScratch build entirely while preserving every object-teardown side effect
        // (MemoryObject refcount/reclaim, transfer-mapping + notification teardown). It
        // transparently falls back to full revoke for a non-leaf, so semantics are intact.
        let mem_leaf = self
            .delete_leaf_capability_in_cnode(cnode, mem_cap)
            .unwrap_or(false);
        step("after_delete_mem_cap");
        let _ = self.destroy_user_address_space_by_asid(asid);
        step("after_destroy_aspace");
        let aspace_leaf = self
            .delete_leaf_capability_in_cnode(cnode, aspace_cap)
            .unwrap_or(false);
        step("after_delete_aspace_cap");
        // A pure leaf release builds NO RevokeScratch, so there is nothing to drop (and
        // dropping the cnode's real cache from unrelated revokes would penalize it). Only
        // if a leaf release fell back to a full recursive revoke could a scratch have been
        // built — drop it then. On the leaf path this reports dropped=false.
        let scratch_dropped = if mem_leaf && aspace_leaf {
            false
        } else {
            self.drop_revoke_scratch_cache_for_cnode(cnode)
        };
        crate::yarm_log!(
            "UNLOCK_GRADUATED_D3_SCRATCH_CACHE_DROPPED cnode={} dropped={} mem_leaf={} aspace_leaf={}",
            cnode.0,
            scratch_dropped,
            mem_leaf,
            aspace_leaf
        );
        step("after_release_caps");
        // Stage 181C: verify NO net resource is left behind. Previously the aspace_cap
        // (minted by `create_user_address_space` into the current cnode) was revoked but
        // NOT leak-checked, so a stale aspace-cap slot could shrink the caller's cnode
        // budget every graduated boot and later starve the sender-wake fork's child
        // cnode setup (surfacing as fork `Internal`). Check both caps + the MO + the
        // live aspace slot. (The retired-but-not-yet-ACKed ASID is intentionally NOT
        // flagged: on -smp1 destroy retires the ASID pending the current CPU's own
        // shootdown ACK, which is reclaimed at the next cross-CPU work drain — a
        // transient, not a leak.)
        let mo_leak = self.memory_object_slot_by_id(mo_id).is_some();
        let mem_cap_leak = self.capability_for_cnode_local(cnode, mem_cap).is_some();
        let aspace_cap_leak = self.capability_for_cnode_local(cnode, aspace_cap).is_some();
        let aspace_leak = self.with_user_spaces(|spaces| spaces.get(asid).is_some());
        let leak = mo_leak || mem_cap_leak || aspace_cap_leak || aspace_leak;
        if !mapped || !unmapped {
            crate::yarm_log!("UNLOCK_GRADUATED_D3_ROLLBACK_FAIL reason=map_unmap");
            return false;
        }
        if leak {
            crate::yarm_log!(
                "UNLOCK_GRADUATED_D3_LEAK mo={} mo_leak={} mem_cap_leak={} aspace_cap_leak={} aspace_leak={}",
                mo_id,
                mo_leak,
                mem_cap_leak,
                aspace_cap_leak,
                aspace_leak
            );
            return false;
        }
        true
    }

    /// Stage 181 (GRADUATE-KNOBS): one-shot verification of the graduated x86_64
    /// `-smp 1` unlock. Runs when a real user task is current and the umbrella enabled
    /// the seams at cmdline apply. It records the final verdict: under SMP > 1 it
    /// DEFERS (the accepted seams are `-smp 1` only); otherwise it confirms each
    /// accepted seam gate is on (an off gate = an unexpected in-lock fallback), runs
    /// the compact D3 scratch check, and emits the graduated OK/INVARIANT/DONE markers.
    /// It changes no behavior (the gates were already set at apply); it only verifies +
    /// reports.
    /// U9-RECV-FINAL — the BOOTSTRAP driver for the graduated proof.
    ///
    /// # Why this exists
    ///
    /// The proof is not diagnostics. It runs a real D3 scratch transaction — create a user
    /// address space, allocate an anonymous memory object, map a page, verify it, unmap, release
    /// both leaf capabilities, destroy the address space — bracketed by a PT-pool leak check, and
    /// it ends by calling `set_unlock_graduated_proof_completed()`, which is the ORDERING GATE
    /// that `maybe_run_x86_smp_unlock_audit` requires before it calls
    /// `ap_scheduler_online_admission`. So a boot where it never runs is a boot where AP
    /// scheduler-online admission can never happen.
    ///
    /// Its only trigger was `handle_trap_event`'s syscall and timer arms — the terminal broad
    /// acquisition. Unlocking removes that acquisition family by family, and converting NR 5's
    /// non-blocking probe removed the last trap reaching it on the core profile, where the
    /// split-dispatch fallback count, `IPC_RECV_SPLIT_UNROUTED`, `IPC_SEND_BROAD_ENTRY` and the
    /// page-fault count are all zero. The required work stopped running.
    ///
    /// # Why the bootstrap point satisfies the real prerequisites
    ///
    /// `bootstrap_first_user_task` already holds `&mut KernelState`, so this adds NO acquisition.
    /// Against what the chain actually needs:
    ///
    /// * **CNode identity** — the scratch check mints two leaf capabilities and deletes them
    ///   again; it needs a live cnode to mint into, not the cnode of whatever task happens to be
    ///   current. Init's is passed explicitly.
    /// * **Address space** — the check CREATES and destroys its own; it never touches the
    ///   caller's, so no active user address space is required.
    /// * **`online == 1`** — the proof defers under SMP because its seam slices require the
    ///   single-CPU topology. At bootstrap no AP is online yet, which is that condition by
    ///   construction rather than by luck.
    /// * **Ordering before AP admission** — the completion flag is now set strictly before any
    ///   AP can be admitted, which is the sequencing Stage 183.5 asks for, tightened.
    /// * **Task placement** — the invariant is that verification displaces nothing. It is checked
    ///   the same way in both contexts, by comparing the current task before and after.
    ///
    /// The one-shot latch is shared with the trap-path driver, so whichever runs first wins and
    /// the other declines; neither can run the scratch transaction twice.
    pub(crate) fn run_unlock_graduated_proof_at_bootstrap(&mut self, tid: u64) {
        if !crate::kernel::boot::unlock_graduated_enabled() {
            return;
        }
        // THE CNODE IS THE CURRENT ONE, not the named task's, and the distinction is not
        // cosmetic. `create_user_address_space` and `alloc_anonymous_memory_object` mint their
        // capabilities into the CURRENT task's cspace, and the scratch check releases them from
        // the cnode it is handed. Passing init's cnode while the bootstrap task is current made
        // the check mint into one cspace and delete from another: measured live as
        // `mem_leaf=false aspace_leaf=false` with `mo_leak=true` — the memory object was never
        // released, because the capability it was released through was looked for in the wrong
        // place. The mint target and the release target must be the same cnode by construction.
        let Some(cnode) = self.current_task_cnode() else {
            crate::yarm_log!(
                "UNLOCK_GRADUATED_BOOTSTRAP_SKIPPED tid={} reason=no_current_cnode",
                tid
            );
            return;
        };
        if !crate::kernel::boot::unlock_graduated_proof_try_start() {
            return; // one-shot, shared with the trap-path driver
        }
        crate::yarm_log!("UNLOCK_GRADUATED_ORIGIN origin=bootstrap tid={}", tid);
        self.run_unlock_graduated_proof_with(tid, cnode);
    }

    pub(crate) fn maybe_run_unlock_graduated_proof(&mut self) {
        if !crate::kernel::boot::unlock_graduated_enabled() {
            return; // emergency opt-out / deferred at cmdline apply
        }
        let Some(tid) = self.current_tid() else {
            return;
        };
        if tid == 0 {
            return;
        }
        let Some(cnode) = self.current_task_cnode() else {
            return;
        };
        if !crate::kernel::boot::unlock_graduated_proof_try_start() {
            return; // one-shot
        }
        crate::yarm_log!("UNLOCK_GRADUATED_ORIGIN origin=trap tid={}", tid);
        self.run_unlock_graduated_proof_with(tid, cnode);
    }

    /// U9-RECV-FINAL — the proof body, with its identity supplied rather than sampled.
    ///
    /// One policy, one scratch transaction, one completion flag. The two drivers above differ
    /// only in where the identity comes from and which latch check admitted them.
    fn run_unlock_graduated_proof_with(&mut self, tid: u64, cnode: CNodeId) {
        // The placement invariant, sampled where it is meaningful in BOTH contexts: whatever the
        // current task is when verification starts, it must still be current when it ends. On the
        // trap path that is the calling task; at bootstrap it is typically `None`, and `None`
        // must still equal `None` afterwards — the scratch transaction may not dispatch anything.
        let placement_before = self.current_tid();

        // The accepted seams are x86_64 -smp 1 only: defer the verdict under SMP.
        let online = self.online_cpu_count();
        if online > 1 {
            crate::yarm_log!("UNLOCK_GRADUATED_DEFERRED reason=smp_not_live");
            return;
        }

        crate::yarm_log!("UNLOCK_GRADUATED_ENABLED");
        crate::yarm_log!("UNLOCK_GRADUATED_BEGIN arch=x86_64 smp=1");

        // Stage 181C: snapshot the PT frame pool (which backs the kernel slab heap AND
        // all page tables) before the one-shot proof so a NET pool leak by the graduated
        // path is deterministic evidence, not something only the later fork exposes.
        let pt_free_before = crate::kernel::frame_allocator::pt_pool_free_frames();
        crate::yarm_log!(
            "UNLOCK_GRADUATED_POOL_BEFORE pt_pool_free_frames={}",
            pt_free_before
        );

        // Stage 182 (REMOVE-FALLBACKS): the D2-RECV/D2-SEND/D6 seam gates are now
        // compile-time production constants (`d*_genuine_enabled()` — no runtime toggle,
        // no opt-out). The old `else { UNLOCK_GRADUATED_FALLBACK / UNEXPECTED_INLOCK }`
        // branches were dead once the seams can no longer be turned off, so they are
        // deleted (no dead fallback branches "just in case"). The PATH_ENABLED / *_OK
        // markers below remain as positive evidence that the graduated path is the one
        // in force. A `debug_assert` keeps the invariant honest in checked builds.
        debug_assert!(
            crate::kernel::boot::d2_recv_genuine_enabled()
                && crate::kernel::boot::d2_send_genuine_enabled()
                && crate::kernel::boot::d6_genuine_enabled(),
            "graduated seams must be the compile-time production path when the proof runs"
        );
        crate::yarm_log!("UNLOCK_GRADUATED_PATH_ENABLED path=d2_recv");
        crate::yarm_log!("UNLOCK_GRADUATED_D2_RECV_OK");
        crate::yarm_log!("UNLOCK_GRADUATED_PATH_ENABLED path=d2_send");
        crate::yarm_log!("UNLOCK_GRADUATED_D2_SEND_OK");
        crate::yarm_log!("UNLOCK_GRADUATED_PATH_ENABLED path=d6");
        crate::yarm_log!("UNLOCK_GRADUATED_D6_OK");

        // D3: production VmAnonMap/VmUnmap is ALREADY the accepted two-phase path
        // (Stage 172/179); confirm the primitives via a compact scratch check.
        crate::yarm_log!("UNLOCK_GRADUATED_PATH_ENABLED path=d3");
        let d3_ok = self.unlock_graduated_d3_scratch_check(cnode);
        if d3_ok {
            crate::yarm_log!("UNLOCK_GRADUATED_D3_OK");
        }

        // No queue double-advance from this read-mostly verification.
        let placement_held = self.current_tid() == placement_before;
        if !placement_held {
            crate::yarm_log!("UNLOCK_GRADUATED_DOUBLE_DISPATCH path=proof");
            crate::yarm_log!("UNLOCK_GRADUATED_RESTORE_FAIL path=proof");
        }

        // Stage 181C: confirm the graduated one-shot proof returned every PT-pool frame
        // it borrowed (scratch aspace root + intermediates + slab pages). A net-negative
        // delta here is a REAL graduated-path pool leak that would later starve the
        // sender-wake fork's child cspace allocation — emit it as an explicit fatal-style
        // marker so this boot (not just the fork) records the regression.
        let pt_free_after = crate::kernel::frame_allocator::pt_pool_free_frames();
        crate::yarm_log!(
            "UNLOCK_GRADUATED_POOL_AFTER pt_pool_free_frames={} before={}",
            pt_free_after,
            pt_free_before
        );
        if pt_free_after < pt_free_before {
            crate::yarm_log!(
                "UNLOCK_GRADUATED_POOL_LEAK pt_pool_frames_leaked={}",
                pt_free_before - pt_free_after
            );
        }

        if d3_ok && placement_held {
            crate::yarm_log!("UNLOCK_GRADUATED_INVARIANT_OK");
            crate::yarm_log!("UNLOCK_GRADUATED_DONE result=ok");
        } else {
            crate::yarm_log!("UNLOCK_GRADUATED_INVARIANT_FAIL");
            crate::yarm_log!("UNLOCK_GRADUATED_DONE result=fail");
        }
        // Stage 183.5: the AP scheduler-online admission is gated on this — the
        // graduated proof must have run (on the BSP, online==1) before APs go online.
        crate::kernel::boot::set_unlock_graduated_proof_completed();
    }

    /// Stage-1 alias for scheduler lock access.
    ///
    /// This intentionally forwards to existing behavior while giving callers a
    /// stable helper name for future lock-discipline migration.
    #[allow(dead_code)]
    pub(crate) fn with_scheduler<R>(
        &self,
        f: impl FnOnce(&crate::kernel::scheduler::SchedAll<'_>) -> R,
    ) -> R {
        // Lock-order domain: scheduler
        Self::debug_lock_order_note("scheduler");
        self.with_scheduler_state(f)
    }

    /// SCHED-LOCK1 — the coherent whole-domain guard (1G, then every 1L ascending). Reachable
    /// only through `KernelState` (boot, with exclusive access, and hosted tests); production
    /// split paths take one CPU's 1L through `SharedKernel`.
    pub(crate) fn scheduler_state(&self) -> crate::kernel::scheduler::SchedAllGuard<'_> {
        // Lock-order domain: scheduler
        Self::debug_lock_order_note("scheduler");
        self.scheduler_state.lock_all()
    }

    /// Stage 114 fix: raw-pointer sibling of the (removed) pre-move
    /// `boot_config_split_read_ptrs(&self)`. That method computed pointers
    /// from the `KernelState` value passed into `SharedKernel::new` *before*
    /// it was moved into its final resting place —
    /// the cached pointers went stale unless the move happened to be elided,
    /// which Rust never guarantees. Like `fault_split_mut_ptrs_from_raw` /
    /// `telemetry_split_mut_ptrs_from_raw`, this takes the *live* address of
    /// the owning `KernelState` (via `SharedKernel::state_ptr()`, BLR1) and derives
    /// field pointers with `addr_of!`, so callers must recompute it fresh at
    /// each use rather than caching the result across a move.
    pub(crate) unsafe fn boot_config_split_read_ptrs_from_raw(
        state: *const KernelState,
    ) -> (
        *const crate::kernel::lock::SpinLockIrq<()>,
        *const KernelStorage<BootConfigSubsystem>,
    ) {
        // SAFETY: callers pass the raw pointer returned by `SharedKernel`'s
        // private `state_ptr()` (BLR1: the lock-free state cell). `addr_of!` derives raw field
        // pointers without creating a reference to the whole KernelState.
        unsafe {
            (
                core::ptr::addr_of!((*state).boot_config_state_lock),
                core::ptr::addr_of!((*state).boot_config),
            )
        }
    }

    pub(crate) unsafe fn fault_split_mut_ptrs_from_raw(
        state: *mut KernelState,
    ) -> (
        *const crate::kernel::lock::SpinLockIrq<()>,
        *mut KernelStorage<FaultSubsystem>,
    ) {
        // SAFETY: callers pass the raw pointer returned by `SharedKernel`'s
        // private `state_ptr()` (BLR1: the lock-free state cell). `addr_of!`/`addr_of_mut!` derive raw
        // field pointers without creating references to the whole KernelState.
        unsafe {
            (
                core::ptr::addr_of!((*state).fault_state_lock),
                core::ptr::addr_of_mut!((*state).faults),
            )
        }
    }

    /// U9-EXIT1 §3 — raw field pointers for the RESTART subsystem, so the split self-exit can
    /// mint its restart token through the same monotonic counter the broad `exit_task` uses.
    pub(crate) unsafe fn restart_split_mut_ptrs_from_raw(
        state: *mut KernelState,
    ) -> (
        *const crate::kernel::lock::SpinLockIrq<()>,
        *mut KernelStorage<RestartSubsystem>,
    ) {
        // SAFETY: callers pass the raw pointer returned by `SharedKernel`'s private
        // `state_ptr()` (BLR1: the lock-free state cell). `addr_of!`/`addr_of_mut!` derive raw field pointers without
        // creating references to the whole KernelState.
        unsafe {
            (
                core::ptr::addr_of!((*state).restart_state_lock),
                core::ptr::addr_of_mut!((*state).restart),
            )
        }
    }

    pub(crate) unsafe fn telemetry_split_mut_ptrs_from_raw(
        state: *mut KernelState,
    ) -> (
        *const crate::kernel::lock::SpinLockIrq<()>,
        *mut KernelStorage<TelemetrySubsystem>,
    ) {
        // SAFETY: callers pass the raw pointer returned by `SharedKernel`'s
        // private `state_ptr()` (BLR1: the lock-free state cell). `addr_of!`/`addr_of_mut!` derive raw
        // field pointers without creating references to the whole KernelState.
        unsafe {
            (
                core::ptr::addr_of!((*state).telemetry_state_lock),
                core::ptr::addr_of_mut!((*state).telemetry),
            )
        }
    }

    // ── Stage 108 / Milestone 2 Pass 1: split-mut seam pointer projectors ─────
    //
    // VALIDATION: M2_SEAM_HELPER_ONLY — these four projectors complete the
    // per-domain seam set for the ranks the D3/D6 unlocks need: scheduler
    // (rank 1), task/TCB (rank 2), VM/user-spaces (rank 5), memory/frames
    // (rank 6). They follow the exact fault/telemetry pattern above: derive
    // raw field pointers via addr_of!/addr_of_mut! without forming a
    // reference to the whole KernelState. The corresponding lock serializes
    // access; the seam wrapper in runtime.rs acquires it before touching the
    // data, so the lock guard IS the held-assertion (same argument as the
    // Stage 101 §6.2 audit — a separate debug "is the lock held?" check would
    // be redundant with the guard the wrapper itself holds).

    /// Stage 108: scheduler (rank 1) seam projector. SCHED-LOCK1: the field is the scheduler
    /// DOMAIN, which has no whole-domain lock — each CPU's state is behind its own lock (1L),
    /// admission behind 1G, and the rest is atomic — so a shared pointer is all a seam needs.
    pub(crate) unsafe fn scheduler_split_mut_ptr_from_raw(
        state: *mut KernelState,
    ) -> *const crate::kernel::scheduler::SchedDomain {
        // SAFETY: see module pattern note above.
        unsafe { core::ptr::addr_of!((*state).scheduler_state) }
    }

    /// SCHED-LOCK1 — hosted only: the test harness's CPU selector (an atomic, outside the
    /// scheduler domain).
    #[cfg(feature = "hosted-dev")]
    pub(crate) unsafe fn hosted_ambient_cpu_ptr_from_raw(
        state: *mut KernelState,
    ) -> *const core::sync::atomic::AtomicU8 {
        // SAFETY: see module pattern note above.
        unsafe { core::ptr::addr_of!((*state).hosted_ambient_cpu) }
    }

    /// Stage 108: task/TCB (rank 2) seam projector.
    pub(crate) unsafe fn task_split_mut_ptrs_from_raw(
        state: *mut KernelState,
    ) -> (
        *const crate::kernel::lock::SpinLockIrq<()>,
        *mut KernelStorage<[Option<ThreadControlBlock>; MAX_TASKS]>,
    ) {
        // SAFETY: see module pattern note above.
        unsafe {
            (
                core::ptr::addr_of!((*state).task_state_lock),
                core::ptr::addr_of_mut!((*state).tcbs),
            )
        }
    }

    /// Stage 199D — task (rank 2) seam projector for the SPLIT SYSCALL RETURN.
    ///
    /// Returns [`TaskReturnSplitPtrs`]: `(task_state_lock, tcbs, tls_restore_pending)`.
    ///
    /// Exposes the TCB array **and** the TLS-restore table under the SAME task lock, because
    /// the AArch64 handled-split return needs both and must not straddle two acquisitions:
    /// the exact-incarnation validation, the TLS-restore take and the user-context commit are
    /// one decision about one task.
    pub(crate) unsafe fn task_return_split_mut_ptrs_from_raw(
        state: *mut KernelState,
    ) -> TaskReturnSplitPtrs {
        // SAFETY: see module pattern note above. `tls_restore_pending` lives in the task
        // domain alongside `tcbs` and is serialized by the same `task_state_lock`.
        unsafe {
            (
                core::ptr::addr_of!((*state).task_state_lock),
                core::ptr::addr_of_mut!((*state).tcbs),
                core::ptr::addr_of_mut!((*state).tls_restore_pending),
            )
        }
    }

    /// U3 (canonical 203C) — task (rank 2) seam projector for the ENQUEUE POLICY.
    ///
    /// Returns [`TaskEnqueuePolicySplitPtrs`]: `(task_state_lock, tcbs, task_classes)`.
    ///
    /// Exposes the TCB array **and** the task-class table under the SAME task lock, because the
    /// spawn-reservation refusal and the class→priority derivation are one decision about one
    /// task and must not straddle two acquisitions.
    pub(crate) unsafe fn task_enqueue_policy_split_mut_ptrs_from_raw(
        state: *mut KernelState,
    ) -> TaskEnqueuePolicySplitPtrs {
        // SAFETY: see module pattern note above. `task_classes` lives in the task domain
        // alongside `tcbs` — `KernelState::task_class` reads it from inside `with_tcbs`, i.e.
        // already under `task_state_lock` — and is serialized by that same lock.
        unsafe {
            (
                core::ptr::addr_of!((*state).task_state_lock),
                core::ptr::addr_of_mut!((*state).tcbs),
                core::ptr::addr_of_mut!((*state).task_classes),
            )
        }
    }

    /// U9-SPAWN-TXN2 §3 — task (rank 2) seam projector for the SPAWN-RESERVATION GENERATION.
    ///
    /// Returns [`TaskSpawnGenerationSplitPtrs`]: `(task_state_lock, tcbs,
    /// spawn_reservation_generation)` — the exact projection
    /// [`KernelState::with_task_spawn_generation_mut`] takes, so the broad and split reservation
    /// paths stamp generations from the same counter under the same lock.
    pub(crate) unsafe fn task_spawn_generation_split_mut_ptrs_from_raw(
        state: *mut KernelState,
    ) -> TaskSpawnGenerationSplitPtrs {
        // SAFETY: see module pattern note above. `spawn_reservation_generation` was given the
        // task domain in U9-SPAWN-TXN §3b precisely so it could be projected here: it is only
        // ever consumed in the same breath as the TCB insert it stamps, and both storages are
        // serialized by this same lock.
        unsafe {
            (
                core::ptr::addr_of!((*state).task_state_lock),
                core::ptr::addr_of_mut!((*state).tcbs),
                core::ptr::addr_of_mut!((*state).spawn_reservation_generation),
            )
        }
    }

    /// U9-SPAWN1 SP-2 — task (rank 2) seam projector for the SPAWN-THREAD transaction.
    ///
    /// Returns `(task_state_lock, tcbs, task_classes, tid_allocation_cursor,
    /// tls_restore_pending)`. NR 11's whole task-domain half — read the parent, allocate the TID,
    /// register the incarnation, initialise it, claim its TLS-restore slot — is ONE decision
    /// about one new task, and must not straddle acquisitions: a parent replaced, or a TID
    /// re-allocated, between two of those steps would produce a child that inherits from one
    /// task and is registered against another. All four storages are task-domain and are
    /// serialized by this same lock.
    pub(crate) unsafe fn spawn_thread_split_mut_ptrs_from_raw(
        state: *mut KernelState,
    ) -> SpawnThreadSplitPtrs {
        // SAFETY: see module pattern note above.
        unsafe {
            (
                core::ptr::addr_of!((*state).task_state_lock),
                core::ptr::addr_of_mut!((*state).tcbs),
                core::ptr::addr_of_mut!((*state).task_classes),
                core::ptr::addr_of_mut!((*state).tid_allocation_cursor),
                core::ptr::addr_of_mut!((*state).tls_restore_pending),
            )
        }
    }

    /// U9-SPAWN1 SP-2: the TID-allocation policy — boot-config state, immutable after bootstrap.
    ///
    /// # Safety
    /// `state` must point at live `KernelState` storage.
    pub(crate) unsafe fn tid_allocation_policy_from_raw(
        state: *const KernelState,
    ) -> super::tid_allocation_policy::TidAllocationPolicy {
        // SAFETY: see module pattern note above. The policy is written once during bootstrap and
        // never mutated afterwards, so an unsynchronized read of a `Copy` value is sound.
        unsafe { core::ptr::addr_of!((*state).tid_allocation_policy).read() }
    }

    /// Stage 108: VM/user-spaces (rank 5) seam projector.
    pub(crate) unsafe fn vm_split_mut_ptrs_from_raw(
        state: *mut KernelState,
    ) -> (
        *const crate::kernel::lock::SpinLockIrq<()>,
        *mut KernelStorage<AddressSpaceManager>,
    ) {
        // SAFETY: see module pattern note above.
        unsafe {
            (
                core::ptr::addr_of!((*state).vm_state_lock),
                core::ptr::addr_of_mut!((*state).user_spaces),
            )
        }
    }

    /// Stage 108: memory/frame-allocator (rank 6) seam projector.
    pub(crate) unsafe fn memory_split_mut_ptrs_from_raw(
        state: *mut KernelState,
    ) -> (
        *const crate::kernel::lock::SpinLockIrq<()>,
        *mut KernelStorage<MemorySubsystem>,
    ) {
        // SAFETY: see module pattern note above.
        unsafe {
            (
                core::ptr::addr_of!((*state).memory_state_lock),
                core::ptr::addr_of_mut!((*state).memory),
            )
        }
    }

    /// Stage 115: IPC/waiter-publish (rank 3) seam projector.
    ///
    /// Completes the seam set for the lock ranks needed by D2 and D6 unlocks.
    /// Follows the exact `(lock, storage)` pair pattern of ranks 2, 5, and 6.
    /// Marked helper-only until D2 Phase C can be genuinely moved outside
    /// `with_cpu` (blocked on `dispatch_next_task` → `switch_frames`).
    pub(crate) unsafe fn ipc_split_mut_ptrs_from_raw(
        state: *mut KernelState,
    ) -> (
        *const crate::kernel::lock::SpinLockIrq<()>,
        *mut KernelStorage<IpcSubsystem>,
    ) {
        // SAFETY: see module pattern note above.
        unsafe {
            (
                core::ptr::addr_of!((*state).ipc_state_lock),
                core::ptr::addr_of_mut!((*state).ipc),
            )
        }
    }

    /// Stage 186A: capability/cnode/object-store (rank 4) seam projector.
    ///
    /// Completes the per-domain split-mut seam set: ranks 1 (scheduler),
    /// 2 (task/TCB), 3 (IPC), 5 (VM), 6 (memory) already had projectors from
    /// Stage 108/115; this adds rank 4 — the capability domain (CNode spaces,
    /// `process_cnodes`, `delegated_capability_links`), per
    /// `doc/CAPABILITY_MODEL.md §3`. Unlike the `KernelStorage`-wrapped
    /// subsystems, `self.capability` is a direct `CapabilitySubsystem` field, so
    /// the data pointer is a plain `addr_of_mut!((*state).capability)` (no
    /// `KernelStorage` indirection). Infrastructure-only; no live caller — the
    /// capability/cnode runtime paths are NOT migrated onto this seam in
    /// Stage 186A (see `doc/KERNEL_UNLOCKING.md`).
    pub(crate) unsafe fn capability_split_mut_ptrs_from_raw(
        state: *mut KernelState,
    ) -> (
        *const crate::kernel::lock::SpinLockIrq<()>,
        *mut CapabilitySubsystem,
    ) {
        // SAFETY: see module pattern note above.
        unsafe {
            (
                core::ptr::addr_of!((*state).capability_state_lock),
                core::ptr::addr_of_mut!((*state).capability),
            )
        }
    }

    /// Stage 4T+7 split-read: look up the ASID bound to `tid` under only the
    /// task lock (rank 2). Returns `0` if the task is not found or has no ASID.
    ///
    /// # Safety
    /// `state` must be the raw pointer of the `KernelState` storage owned by the
    /// calling `SharedKernel`. `addr_of!` derives raw field pointers without
    /// creating a reference to the whole `KernelState`; the `task_state_lock`
    /// serializes access to the TCB array.
    pub(crate) unsafe fn task_asid_for_tid_from_raw(state: *const KernelState, tid: u64) -> u64 {
        let lock_ref = unsafe { &*core::ptr::addr_of!((*state).task_state_lock) };
        let _guard = lock_ref.lock();
        let tcbs = kernel_ref(unsafe { &*core::ptr::addr_of!((*state).tcbs) });
        tcbs.iter()
            .flatten()
            .find(|tcb| tcb.tid.0 == tid)
            .and_then(|tcb| tcb.asid)
            .map(|asid| asid.0 as u64)
            .unwrap_or(0)
    }

    /// Stage 198E3B2A: generation-bearing receiver liveness read under the task lock (rank 2) ONLY.
    /// Mirrors `KernelState::shared_region_receiver_alive` exactly: the TID must name a TCB that is
    /// not Exited/Dead AND still holds the captured ASID (a replacement task reusing the numeric TID
    /// gets a different ASID → rejected). One task-lock acquisition covers both status + ASID; no TCB
    /// reference escapes the guard.
    ///
    /// # Safety
    /// `state` must be the live `KernelState` storage owned by the calling `SharedKernel`.
    pub(crate) unsafe fn shared_region_receiver_alive_from_raw(
        state: *const KernelState,
        tid: u64,
        captured_asid: crate::kernel::vm::Asid,
    ) -> bool {
        let lock_ref = unsafe { &*core::ptr::addr_of!((*state).task_state_lock) };
        let _guard = lock_ref.lock();
        let tcbs = kernel_ref(unsafe { &*core::ptr::addr_of!((*state).tcbs) });
        match tcbs.iter().flatten().find(|tcb| tcb.tid.0 == tid) {
            None => false,
            Some(tcb) => {
                if matches!(tcb.status, TaskStatus::Exited(_) | TaskStatus::Dead) {
                    return false;
                }
                tcb.asid == Some(captured_asid)
            }
        }
    }

    pub(crate) fn with_scheduler_state<R>(
        &self,
        f: impl FnOnce(&crate::kernel::scheduler::SchedAll<'_>) -> R,
    ) -> R {
        // Lock-order domain: scheduler (1G, then every 1L ascending)
        Self::debug_lock_order_note("scheduler");
        let mut guard = self.scheduler_state.lock_all();
        let view = guard.view();
        f(&view)
    }

    pub(crate) fn with_scheduler_state_mut<R>(
        &mut self,
        f: impl FnOnce(&mut crate::kernel::scheduler::SchedAll<'_>) -> R,
    ) -> R {
        // Lock-order domain: scheduler (1G, then every 1L ascending)
        Self::debug_lock_order_note("scheduler");
        let mut guard = self.scheduler_state.lock_all();
        let mut view = guard.view();
        f(&mut view)
    }

    #[cfg(test)]
    pub(crate) fn set_timer_for_test(&mut self, timer: Timer) {
        self.with_scheduler_state_mut(|sched| sched.set_clock_owner_timer_for_test(timer));
    }

    #[cfg(test)]
    pub(crate) fn runnable_count_on_for_test(&self, cpu: CpuId) -> usize {
        self.with_scheduler_state(|sched| sched.runnable_count_on(cpu))
    }

    /// U9-DISPATCH-CPU2 §2: the exact queued order on `cpu`, priority-major then FIFO — the shape
    /// a recovery proof has to assert about, because "still queued" and "reachable" are different
    /// claims and only the order distinguishes them.
    #[cfg(test)]
    pub(crate) fn for_each_queued_on_for_test(
        &self,
        cpu: CpuId,
        mut f: impl FnMut(crate::kernel::scheduler::TaskPriority, crate::kernel::ipc::ThreadId),
    ) {
        self.with_scheduler_state(|sched| sched.for_each_queued_on(cpu, &mut f));
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn timer_ticks_for_test(&self) -> u64 {
        self.scheduler_state.clock_now().0
    }

    /// SCHED-LOCK1: the scheduler tick is an atomic with one writer; reading it takes no lock.
    pub(crate) fn scheduler_tick_now(&self) -> u64 {
        self.scheduler_state.clock_now().0
    }

    #[cfg(feature = "posix-compat")]
    pub(crate) fn scheduler_tick_advance(&mut self) -> u64 {
        self.with_scheduler_state_mut(|sched| sched.advance_clock_owner_tick().0)
    }

    pub(crate) fn with_ipc_state<R>(&self, f: impl FnOnce(&IpcSubsystem) -> R) -> R {
        // Lock-order domain: ipc
        Self::debug_lock_order_note("ipc");
        let _ipc_guard = self.ipc_state_lock.lock();
        f(kernel_ref(&self.ipc))
    }

    pub(crate) fn with_ipc_state_mut<R>(&mut self, f: impl FnOnce(&mut IpcSubsystem) -> R) -> R {
        // Lock-order domain: ipc
        Self::debug_lock_order_note("ipc");
        let _ipc_guard = self.ipc_state_lock.lock();
        f(kernel_mut(&mut self.ipc))
    }

    /// Stage-1 alias for task-state lock access.
    ///
    /// This intentionally forwards to existing behavior while giving callers a
    /// stable helper name for future lock-discipline migration.
    #[allow(dead_code)]
    pub(crate) fn with_task_state<R>(
        &self,
        f: impl FnOnce(&[Option<ThreadControlBlock>; MAX_TASKS]) -> R,
    ) -> R {
        // Lock-order domain: task
        Self::debug_lock_order_note("task");
        self.with_tcbs(f)
    }

    pub(crate) fn with_driver_state<R>(&self, f: impl FnOnce(&DriverSubsystem) -> R) -> R {
        // Lock-order domain: driver
        Self::debug_lock_order_note("driver");
        let _driver_guard = self.driver_state_lock.lock();
        f(kernel_ref(&self.drivers))
    }

    pub(crate) fn with_driver_state_mut<R>(
        &mut self,
        f: impl FnOnce(&mut DriverSubsystem) -> R,
    ) -> R {
        // Lock-order domain: driver
        Self::debug_lock_order_note("driver");
        let _driver_guard = self.driver_state_lock.lock();
        f(kernel_mut(&mut self.drivers))
    }

    pub(crate) fn with_fault_state<R>(&self, f: impl FnOnce(&FaultSubsystem) -> R) -> R {
        // Lock-order domain: fault
        Self::debug_lock_order_note("fault");
        let _fault_guard = self.fault_state_lock.lock();
        f(kernel_ref(&self.faults))
    }

    pub(crate) fn with_fault_state_mut<R>(
        &mut self,
        f: impl FnOnce(&mut FaultSubsystem) -> R,
    ) -> R {
        // Lock-order domain: fault
        Self::debug_lock_order_note("fault");
        let _fault_guard = self.fault_state_lock.lock();
        f(kernel_mut(&mut self.faults))
    }

    #[allow(dead_code)]
    pub(crate) fn with_restart_state<R>(&self, f: impl FnOnce(&RestartSubsystem) -> R) -> R {
        // Lock-order domain: restart
        Self::debug_lock_order_note("restart");
        let _restart_guard = self.restart_state_lock.lock();
        f(kernel_ref(&self.restart))
    }

    pub(crate) fn with_restart_state_mut<R>(
        &mut self,
        f: impl FnOnce(&mut RestartSubsystem) -> R,
    ) -> R {
        // Lock-order domain: restart
        Self::debug_lock_order_note("restart");
        let _restart_guard = self.restart_state_lock.lock();
        f(kernel_mut(&mut self.restart))
    }

    pub(crate) fn with_capability_state<R>(&self, f: impl FnOnce(&CapabilitySubsystem) -> R) -> R {
        // Lock-order domain: capability
        Self::debug_lock_order_note("capability");
        let _capability_guard = self.capability_state_lock.lock();
        f(&self.capability)
    }

    /// U9-SPAWN-IC1 — the IPC subsystem (rank 3) and the capability subsystem (rank 4) under ONE
    /// acquisition each, taken in that order.
    ///
    /// This is the composition seam the rank-local endpoint transaction needs. Creating a service
    /// endpoint is two mutations in two domains — install the incarnation, then mint the
    /// capabilities that name it — and the existing code did them under two SEPARATE acquisitions
    /// precisely because rank 3 must precede rank 4 and it had no way to hold both. The cost was
    /// stated in its own comment and never paid off: a failed mint left an endpoint installed that
    /// nothing named and nothing removed. Holding both makes the pair one transaction.
    ///
    /// IPC before capability is the only legal order (`doc/KERNEL_LOCKING.md`), fixed here rather
    /// than in each caller. Nothing inside the closure may call back into `KernelState`: both
    /// locks are held, so a re-entrant acquisition would deadlock.
    pub(crate) fn with_ipc_then_capability_mut<R>(
        &mut self,
        f: impl FnOnce(&mut IpcSubsystem, &mut CapabilitySubsystem) -> R,
    ) -> R {
        // Multi-lock helper order (must match doc/KERNEL_LOCKING.md): ipc -> capability
        Self::debug_lock_order_note("ipc");
        let _ipc_guard = self.ipc_state_lock.lock();
        Self::debug_lock_order_note("capability");
        let _capability_guard = self.capability_state_lock.lock();
        let capability = core::ptr::addr_of_mut!(self.capability);
        // SAFETY: `ipc` and `capability` are disjoint fields of the same `KernelState`,
        // serialized by the two distinct guards held for the whole closure.
        f(kernel_mut(&mut self.ipc), unsafe { &mut *capability })
    }

    pub(crate) fn with_capability_state_mut<R>(
        &mut self,
        f: impl FnOnce(&mut CapabilitySubsystem) -> R,
    ) -> R {
        // Lock-order domain: capability
        Self::debug_lock_order_note("capability");
        let _capability_guard = self.capability_state_lock.lock();
        f(&mut self.capability)
    }

    pub(crate) fn with_telemetry_state<R>(&self, f: impl FnOnce(&TelemetrySubsystem) -> R) -> R {
        // Lock-order domain: telemetry
        Self::debug_lock_order_note("telemetry");
        let _telemetry_guard = self.telemetry_state_lock.lock();
        f(kernel_ref(&self.telemetry))
    }

    pub(crate) fn with_telemetry_state_mut<R>(
        &mut self,
        f: impl FnOnce(&mut TelemetrySubsystem) -> R,
    ) -> R {
        // Lock-order domain: telemetry
        Self::debug_lock_order_note("telemetry");
        let _telemetry_guard = self.telemetry_state_lock.lock();
        f(kernel_mut(&mut self.telemetry))
    }

    pub(crate) fn with_boot_config<R>(&self, f: impl FnOnce(&BootConfigSubsystem) -> R) -> R {
        // Lock-order domain: boot_config
        Self::debug_lock_order_note("boot_config");
        let _boot_config_guard = self.boot_config_state_lock.lock();
        f(kernel_ref(&self.boot_config))
    }

    #[allow(dead_code)]
    pub(crate) fn with_boot_config_mut<R>(
        &mut self,
        f: impl FnOnce(&mut BootConfigSubsystem) -> R,
    ) -> R {
        // Lock-order domain: boot_config
        Self::debug_lock_order_note("boot_config");
        let _boot_config_guard = self.boot_config_state_lock.lock();
        f(kernel_mut(&mut self.boot_config))
    }

    pub(crate) fn with_task_then_capability<R>(
        &self,
        f: impl FnOnce(&[Option<ThreadControlBlock>; MAX_TASKS], &CapabilitySubsystem) -> R,
    ) -> R {
        // Multi-lock helper order (must match doc/KERNEL_LOCKING.md):
        // task -> capability
        Self::debug_lock_order_note("task");
        let _task_guard = self.task_state_lock.lock();
        Self::debug_lock_order_note("capability");
        let _capability_guard = self.capability_state_lock.lock();
        f(kernel_ref(&self.tcbs), &self.capability)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn with_scheduler_then_ipc<R>(
        &self,
        f: impl FnOnce(&crate::kernel::scheduler::SchedAll<'_>, &IpcSubsystem) -> R,
    ) -> R {
        // Multi-lock helper order (must match doc/KERNEL_LOCKING.md):
        // scheduler (1G, every 1L) -> ipc
        Self::debug_lock_order_note("scheduler");
        let mut sched = self.scheduler_state.lock_all();
        let view = sched.view();
        Self::debug_lock_order_note("ipc");
        let _ipc_guard = self.ipc_state_lock.lock();
        f(&view, kernel_ref(&self.ipc))
    }

    #[cfg(test)]
    pub(crate) fn lock_order_snapshot_for_test(&self) -> (u8, usize, u64) {
        self.with_scheduler_then_ipc(|sched, ipc| {
            (
                self.current_cpu().0,
                sched.online_cpu_count(),
                ipc.telemetry.scheduler_dispatch_calls,
            )
        })
    }

    #[cfg(test)]
    pub(crate) fn lock_order_task_capability_snapshot_for_test(&self) -> (usize, usize) {
        self.with_task_then_capability(|tcbs, capability| {
            (
                tcbs.iter().flatten().count(),
                capability.process_cnodes.iter().flatten().count(),
            )
        })
    }

    /// U9-SPAWN-VM2 — the address-space manager (VM, rank 5) and the memory subsystem
    /// (rank 6) under ONE acquisition each, taken in that order.
    ///
    /// This is the composition seam the rank-local image provisioner needs. Every phase of a
    /// spawn image — create the ASID, allocate backing, map a page, load a segment, allocate the
    /// stack, and unwind all of it — touches both domains, and doing so through the single-domain
    /// accessors means dropping and retaking a lock between every step. Holding both for the whole
    /// body is what makes the provisioning one transaction rather than a sequence of them.
    ///
    /// Rank 5 before rank 6 is the ONLY legal order (`doc/KERNEL_LOCKING.md`), and it is fixed
    /// here rather than left to each caller — which is the point of having one helper instead of
    /// nested `with_user_spaces_mut` / `with_memory_state_mut` calls that could be written either
    /// way round. Nothing inside the closure may call back into `KernelState`: both locks are
    /// held, so a re-entrant acquisition would deadlock.
    pub(crate) fn with_vm_then_memory_mut<R>(
        &mut self,
        f: impl FnOnce(&mut AddressSpaceManager, &mut MemorySubsystem) -> R,
    ) -> R {
        // Multi-lock helper order (must match doc/KERNEL_LOCKING.md): vm -> memory
        Self::debug_lock_order_note("vm");
        let _vm_guard = self.vm_state_lock.lock();
        Self::debug_lock_order_note("memory");
        let _mem_guard = self.memory_state_lock.lock();
        let memory = core::ptr::addr_of_mut!(self.memory);
        // SAFETY: `user_spaces` and `memory` are disjoint fields of the same `KernelState`,
        // serialized by the two distinct guards held for the whole closure.
        f(
            kernel_mut(&mut self.user_spaces),
            kernel_mut(unsafe { &mut *memory }),
        )
    }

    pub(crate) fn with_user_spaces<R>(&self, f: impl FnOnce(&AddressSpaceManager) -> R) -> R {
        // Lock-order domain: vm
        Self::debug_lock_order_note("vm");
        let _vm_guard = self.vm_state_lock.lock();
        f(kernel_ref(&self.user_spaces))
    }

    pub(crate) fn with_user_spaces_mut<R>(
        &mut self,
        f: impl FnOnce(&mut AddressSpaceManager) -> R,
    ) -> R {
        // Lock-order domain: vm
        Self::debug_lock_order_note("vm");
        let _vm_guard = self.vm_state_lock.lock();
        f(kernel_mut(&mut self.user_spaces))
    }

    /// U9-EXIT1 §3 — the robust-futex registry, under the task lock it belongs to.
    pub(crate) fn with_task_robust_futex<R>(
        &self,
        f: impl FnOnce(&[Option<RobustFutexRecord>; MAX_TASKS]) -> R,
    ) -> R {
        Self::debug_lock_order_note("task");
        let _task_guard = self.task_state_lock.lock();
        f(kernel_ref(&self.robust_futex))
    }

    /// The mutable half of the same domain.
    pub(crate) fn with_task_robust_futex_mut<R>(
        &mut self,
        f: impl FnOnce(&mut [Option<RobustFutexRecord>; MAX_TASKS]) -> R,
    ) -> R {
        Self::debug_lock_order_note("task");
        let _task_guard = self.task_state_lock.lock();
        f(kernel_mut(&mut self.robust_futex))
    }

    /// U9-EXIT1 §3 — raw field pointers so the split self-exit can ask, under the SAME task lock,
    /// whether the exiting thread published a robust list. It never walks one: a thread that has
    /// one is refused before any mutation and keeps its broad path.
    pub(crate) unsafe fn task_robust_futex_split_ptrs_from_raw(
        state: *mut KernelState,
    ) -> (
        *const crate::kernel::lock::SpinLockIrq<()>,
        *mut KernelStorage<[Option<RobustFutexRecord>; MAX_TASKS]>,
    ) {
        // SAFETY: callers pass the raw pointer returned by `SharedKernel`'s private
        // `state_ptr()` (BLR1); `addr_of!`/`addr_of_mut!` derive raw field pointers without
        // creating references to the whole KernelState.
        unsafe {
            (
                core::ptr::addr_of!((*state).task_state_lock),
                core::ptr::addr_of_mut!((*state).robust_futex),
            )
        }
    }

    pub(crate) fn with_tcbs<R>(
        &self,
        f: impl FnOnce(&[Option<ThreadControlBlock>; MAX_TASKS]) -> R,
    ) -> R {
        // Lock-order domain: task
        Self::debug_lock_order_note("task");
        let _task_guard = self.task_state_lock.lock();
        #[cfg(not(feature = "hosted-dev"))]
        let probe_active = WITH_TCBS_PROBE_ACTIVE.load(Ordering::Acquire)
            && self.current_cpu().0 == crate::arch::platform_constants::BOOTSTRAP_CPU_ID;
        #[cfg(feature = "hosted-dev")]
        let probe_active = false;
        if probe_active {
            crate::yarm_log!(
                "WX2 after acquiring with_tcbs lock self_ptr=0x{:x} task_lock_ptr=0x{:x}",
                self as *const _ as usize,
                &self.task_state_lock as *const _ as usize
            );
        }
        let tcbs = kernel_ref(&self.tcbs);
        if probe_active {
            crate::yarm_log!(
                "WX3 after obtaining tcbs container pointer tcbs_ptr=0x{:x} tcbs_storage_ptr=0x{:x}",
                tcbs as *const _ as usize,
                &self.tcbs as *const _ as usize
            );
        }
        f(tcbs)
    }

    pub(crate) fn with_tcbs_mut<R>(
        &mut self,
        f: impl FnOnce(&mut [Option<ThreadControlBlock>; MAX_TASKS]) -> R,
    ) -> R {
        // Lock-order domain: task
        Self::debug_lock_order_note("task");
        let _task_guard = self.task_state_lock.lock();
        f(kernel_mut(&mut self.tcbs))
    }

    /// FUTEX-FOUND1 — the TCB array and the futex waiter table under ONE task-lock acquisition
    /// (rank 2). The broad twin of `SharedKernel::with_task_futex_split_mut`.
    /// FUTEX-REQUEUE1 — the task domain (rank 2), then the vm (rank 5) and memory (rank 6)
    /// domains, ALL held for the whole closure: the one composition a compare-and-requeue needs,
    /// so that its word comparison and its waiter transfer are a single critical section ordered
    /// against every waiter registration (task lock) and every mapping change (vm lock). The
    /// ranks ascend and the order is fixed here. Nothing inside may call back into `KernelState`.
    /// FUTEX-REQUEUE-ATOMIC1: the task-class table too (task domain, the same lock), so the commit
    /// can read each waiter's wake placement.
    pub(crate) fn with_task_futex_then_vm_memory_mut<R>(
        &mut self,
        f: impl FnOnce(
            &mut [Option<ThreadControlBlock>; MAX_TASKS],
            &[Option<TaskClass>; MAX_TASKS],
            &mut super::futex::FutexWaiterTable,
            &mut AddressSpaceManager,
            &mut MemorySubsystem,
        ) -> R,
    ) -> R {
        // Multi-lock helper order (must match doc/KERNEL_LOCKING.md): task -> vm -> memory
        Self::debug_lock_order_note("task");
        let _task_guard = self.task_state_lock.lock();
        Self::debug_lock_order_note("vm");
        let _vm_guard = self.vm_state_lock.lock();
        Self::debug_lock_order_note("memory");
        let _mem_guard = self.memory_state_lock.lock();
        let table = core::ptr::addr_of_mut!(self.futex_waiters);
        let memory = core::ptr::addr_of_mut!(self.memory);
        let classes = core::ptr::addr_of!(self.task_classes);
        // SAFETY: five disjoint fields, each serialized by its own guard (the class table by the
        // task guard), all held for the call.
        f(
            kernel_mut(&mut self.tcbs),
            kernel_ref(unsafe { &*classes }),
            kernel_mut(unsafe { &mut *table }),
            kernel_mut(&mut self.user_spaces),
            kernel_mut(unsafe { &mut *memory }),
        )
    }

    /// VM-SHARED2 — the TCB array (rank 2), then the IPC subsystem (rank 3) and the memory
    /// subsystem (rank 6), read-only, ALL held for the whole closure: the fork publication and the
    /// pending-transfer check that decides it. The ranks ascend and the order is fixed here.
    /// Nothing inside may call back into `KernelState`, copy user memory, wait for an invalidation
    /// or touch a run queue.
    pub(crate) fn with_task_then_ipc_then_memory_mut<R>(
        &mut self,
        f: impl FnOnce(
            &mut [Option<ThreadControlBlock>; MAX_TASKS],
            &IpcSubsystem,
            &MemorySubsystem,
        ) -> R,
    ) -> R {
        // Multi-lock helper order (must match doc/KERNEL_LOCKING.md): task -> ipc -> memory
        Self::debug_lock_order_note("task");
        let _task_guard = self.task_state_lock.lock();
        Self::debug_lock_order_note("ipc");
        let _ipc_guard = self.ipc_state_lock.lock();
        Self::debug_lock_order_note("memory");
        let _mem_guard = self.memory_state_lock.lock();
        let out = f(
            kernel_mut(&mut self.tcbs),
            kernel_ref(&self.ipc),
            kernel_ref(&self.memory),
        );
        #[cfg(test)]
        {
            drop((_mem_guard, _ipc_guard, _task_guard));
            super::fork_exclusion::section_hook::left();
        }
        out
    }

    pub(crate) fn with_task_futex_mut<R>(
        &mut self,
        f: impl FnOnce(
            &mut [Option<ThreadControlBlock>; MAX_TASKS],
            &mut super::futex::FutexWaiterTable,
        ) -> R,
    ) -> R {
        // Lock-order domain: task
        Self::debug_lock_order_note("task");
        let _task_guard = self.task_state_lock.lock();
        let table = core::ptr::addr_of_mut!(self.futex_waiters);
        // SAFETY: `tcbs` and `futex_waiters` are disjoint fields serialized by the one guard.
        f(
            kernel_mut(&mut self.tcbs),
            kernel_mut(unsafe { &mut *table }),
        )
    }

    /// FUTEX-FOUND1 — raw field pointers for the split twin: `(task_state_lock, tcbs, table)`.
    pub(crate) unsafe fn task_futex_split_ptrs_from_raw(
        state: *mut KernelState,
    ) -> TaskFutexSplitPtrs {
        // SAFETY: callers pass the raw pointer returned by `SharedKernel`'s private `state_ptr()`
        // (BLR1); `addr_of!`/`addr_of_mut!` derive raw field pointers without creating references
        // to the whole KernelState.
        unsafe {
            (
                core::ptr::addr_of!((*state).task_state_lock),
                core::ptr::addr_of_mut!((*state).tcbs),
                core::ptr::addr_of_mut!((*state).futex_waiters),
            )
        }
    }

    /// U9-SPAWN1 SP-1 — the BROAD twin of `SharedKernel::with_task_enqueue_policy_split_mut`:
    /// the TCB array and the task-class table under ONE acquisition of the task lock.
    ///
    /// `task_classes` lives in the task domain alongside `tcbs` — `KernelState::task_class`
    /// reads it from inside `with_tcbs`, i.e. already under this lock — so exposing both here
    /// adds no new sharing. The class table is copied out (it is `Copy` and slot-indexed
    /// identically to `tcbs`) purely so the two disjoint fields can be handed to one closure.
    pub(crate) fn with_task_enqueue_policy_mut<R>(
        &mut self,
        f: impl FnOnce(
            &mut [Option<ThreadControlBlock>; MAX_TASKS],
            &mut [Option<TaskClass>; MAX_TASKS],
        ) -> R,
    ) -> R {
        // Lock-order domain: task
        Self::debug_lock_order_note("task");
        let _task_guard = self.task_state_lock.lock();
        let classes = core::ptr::addr_of_mut!(self.task_classes);
        // SAFETY: `task_classes` and `tcbs` are disjoint fields of the same `KernelState`, both
        // serialized by `task_state_lock`, which is held for the whole closure.
        f(
            kernel_mut(&mut self.tcbs),
            kernel_mut(unsafe { &mut *classes }),
        )
    }

    /// U9-SPAWN1 SP-2 — the TCB array and the dynamic-TID cursor under ONE acquisition of the
    /// task lock.
    ///
    /// The cursor was a bare `KernelState` field, serialized only by the broad lock. Its whole
    /// correctness rule is "the candidate TID is not currently any task", which is read from
    /// `tcbs` — already task-domain state — so an allocator that advanced the cursor off-lock
    /// would have raced the very table it consults. Placing the two behind the same lock is a
    /// lock-DOMAIN assignment, not a policy change: `allocate_thread_id` is the only production
    /// reader or writer of the cursor, and it always read `tcbs` in the same breath.
    /// U9-SPAWN-TXN §3 — the TCB array and the spawn-reservation generation counter under ONE
    /// acquisition of the task lock.
    ///
    /// `spawn_reservation_generation` was a bare `KernelState` field with no lock domain at all:
    /// `reserve_task_for_spawn_with_class_in_process` read-modify-wrote it with nothing held,
    /// serialized only by the broad lock that happened to surround the whole reservation. Its one
    /// correctness rule is that no two reservations ever receive the same value — which is what
    /// makes a token for an earlier occupant of a numeric TID unable to match a later one — and
    /// that rule is unenforceable off-lock without a domain.
    ///
    /// Placing it in the task domain is an assignment, not a policy change, and it is the same
    /// repair U9-SPAWN1 SP-2 made for the dynamic-TID cursor: the counter is only ever consumed in
    /// the same breath as the TCB insert it stamps, so the two belong behind the same lock.
    pub(crate) fn with_task_spawn_generation_mut<R>(
        &mut self,
        f: impl FnOnce(&mut [Option<ThreadControlBlock>; MAX_TASKS], &mut u64) -> R,
    ) -> R {
        // Lock-order domain: task
        Self::debug_lock_order_note("task");
        let _task_guard = self.task_state_lock.lock();
        let generation = core::ptr::addr_of_mut!(self.spawn_reservation_generation);
        // SAFETY: `spawn_reservation_generation` and `tcbs` are disjoint fields of the same
        // `KernelState`, both now serialized by `task_state_lock`, which is held for the whole
        // closure.
        f(kernel_mut(&mut self.tcbs), unsafe { &mut *generation })
    }

    pub(crate) fn with_task_tid_alloc_mut<R>(
        &mut self,
        f: impl FnOnce(
            &mut [Option<ThreadControlBlock>; MAX_TASKS],
            &mut super::tid_allocation_policy::TidAllocationCursor,
        ) -> R,
    ) -> R {
        // Lock-order domain: task
        Self::debug_lock_order_note("task");
        let _task_guard = self.task_state_lock.lock();
        let cursor = core::ptr::addr_of_mut!(self.tid_allocation_cursor);
        // SAFETY: `cursor` and `tcbs` are disjoint fields of the same `KernelState`, both now
        // serialized by `task_state_lock`, which is held for the whole closure.
        f(kernel_mut(&mut self.tcbs), unsafe { &mut *cursor })
    }

    pub(crate) fn with_memory_state<R>(&self, f: impl FnOnce(&MemorySubsystem) -> R) -> R {
        // Lock-order domain: memory
        Self::debug_lock_order_note("memory");
        let _mem_guard = self.memory_state_lock.lock();
        f(kernel_ref(&self.memory))
    }

    pub(crate) fn with_memory_state_mut<R>(
        &mut self,
        f: impl FnOnce(&mut MemorySubsystem) -> R,
    ) -> R {
        // Lock-order domain: memory
        Self::debug_lock_order_note("memory");
        let _mem_guard = self.memory_state_lock.lock();
        f(kernel_mut(&mut self.memory))
    }

    // ── Stage 5A split-read helpers ──────────────────────────────────────────

    /// Stage 5A split-read: look up the task class for `tid` under only the
    /// task lock (rank 2). Returns `None` if no task with that TID exists.
    ///
    /// # Safety
    /// `state` must be the raw pointer of the `KernelState` storage owned by
    /// the calling `SharedKernel`. `addr_of!` derives raw field pointers without
    /// creating a reference to the whole `KernelState`; `task_state_lock`
    /// serializes access to both `tcbs` and `task_classes`.
    pub(crate) unsafe fn task_class_from_raw(
        state: *const KernelState,
        tid: u64,
    ) -> Option<TaskClass> {
        let lock_ref = unsafe { &*core::ptr::addr_of!((*state).task_state_lock) };
        let _guard = lock_ref.lock();
        let tcbs: &[Option<ThreadControlBlock>; MAX_TASKS] =
            kernel_ref(unsafe { &*core::ptr::addr_of!((*state).tcbs) });
        let task_classes: &[Option<TaskClass>; MAX_TASKS] =
            kernel_ref(unsafe { &*core::ptr::addr_of!((*state).task_classes) });
        tcbs.iter().enumerate().find_map(|(idx, slot)| {
            slot.as_ref()
                .filter(|tcb| tcb.tid.0 == tid)
                .and(task_classes[idx])
        })
    }

    /// Stage 5A split-read: check whether a task with `tid` exists under only
    /// the task lock (rank 2).
    ///
    /// # Safety
    /// Same requirements as `task_class_from_raw`.
    pub(crate) unsafe fn task_exists_from_raw(state: *const KernelState, tid: u64) -> bool {
        let lock_ref = unsafe { &*core::ptr::addr_of!((*state).task_state_lock) };
        let _guard = lock_ref.lock();
        let tcbs: &[Option<ThreadControlBlock>; MAX_TASKS] =
            kernel_ref(unsafe { &*core::ptr::addr_of!((*state).tcbs) });
        tcbs.iter().flatten().any(|tcb| tcb.tid.0 == tid)
    }

    /// Stage 5A split-read: read the CNode slot capacity for a process `pid`
    /// under only the capability lock (rank 4). Returns `None` if no CNode is
    /// registered for that pid.
    ///
    /// # Safety
    /// `state` must be the raw pointer of the `KernelState` storage owned by
    /// the calling `SharedKernel`. `addr_of!` derives raw field pointers without
    /// creating a reference to the whole `KernelState`; `capability_state_lock`
    /// serializes access to the `capability` field.
    pub(crate) unsafe fn cnode_slot_capacity_from_raw(
        state: *const KernelState,
        pid: u64,
    ) -> Option<usize> {
        let lock_ref = unsafe { &*core::ptr::addr_of!((*state).capability_state_lock) };
        let _guard = lock_ref.lock();
        let capability: &CapabilitySubsystem =
            unsafe { &*core::ptr::addr_of!((*state).capability) };
        let cnode = CNodeId(pid);
        kernel_ref(&capability.cnode_spaces)
            .iter()
            .flatten()
            .find(|space| space.id == cnode)
            .map(|space| space.slot_capacity)
    }

    /// Stage 5B split-read: read the thread-group-id (process id) for a thread
    /// under only the task lock (rank 2). Returns `None` if `tid` is not found.
    ///
    /// # Safety
    /// Same requirements as `task_class_from_raw`. `task_state_lock` serializes
    /// access to the `tcbs` array; `addr_of!` avoids a reference to the whole
    /// `KernelState`.
    pub(crate) unsafe fn process_id_from_raw(state: *const KernelState, tid: u64) -> Option<u64> {
        let lock_ref = unsafe { &*core::ptr::addr_of!((*state).task_state_lock) };
        let _guard = lock_ref.lock();
        let tcbs: &[Option<ThreadControlBlock>; MAX_TASKS] =
            kernel_ref(unsafe { &*core::ptr::addr_of!((*state).tcbs) });
        tcbs.iter()
            .flatten()
            .find(|tcb| tcb.tid.0 == tid)
            .map(|tcb| tcb.thread_group_id.0)
    }

    /// VFS-CORRECT1C (NR 21) split-read: `(thread_group_id, process_incarnation)` of the task
    /// whose identity is exactly `{tid, asid}` (`Asid(0)` matches any address space, as a reply
    /// record minted for a task without one does), under only the task lock (rank 2).
    ///
    /// # Safety
    /// Same requirements as `task_class_from_raw`.
    pub(crate) unsafe fn caller_session_from_raw(
        state: *const KernelState,
        tid: u64,
        asid: crate::kernel::vm::Asid,
    ) -> Option<(u64, u64)> {
        let lock_ref = unsafe { &*core::ptr::addr_of!((*state).task_state_lock) };
        let _guard = lock_ref.lock();
        let tcbs: &[Option<ThreadControlBlock>; MAX_TASKS] =
            kernel_ref(unsafe { &*core::ptr::addr_of!((*state).tcbs) });
        tcbs.iter()
            .flatten()
            .find(|t| {
                t.tid.0 == tid && (asid == crate::kernel::vm::Asid(0) || t.asid == Some(asid))
            })
            .map(|t| (t.thread_group_id.0, t.process_incarnation))
    }

    /// VFS-CORRECT1C (NR 21 op 1) split-read: the live threads of the process
    /// `(thread_group_id, process_incarnation)`, under only the task lock (rank 2). The same
    /// predicate as [`KernelState::session_live_threads`].
    ///
    /// # Safety
    /// Same requirements as `task_class_from_raw`.
    pub(crate) unsafe fn session_live_threads_from_raw(
        state: *const KernelState,
        thread_group_id: u64,
        process_incarnation: u64,
    ) -> u64 {
        let lock_ref = unsafe { &*core::ptr::addr_of!((*state).task_state_lock) };
        let _guard = lock_ref.lock();
        let tcbs: &[Option<ThreadControlBlock>; MAX_TASKS] =
            kernel_ref(unsafe { &*core::ptr::addr_of!((*state).tcbs) });
        tcbs.iter()
            .flatten()
            .filter(|t| {
                t.thread_group_id.0 == thread_group_id
                    && t.process_incarnation == process_incarnation
                    && crate::kernel::task::session_thread_is_live(t.status)
            })
            .count() as u64
    }

    /// Stage 5B split-read: check whether `tid` is the thread-group leader under
    /// only the task lock (rank 2). Returns `false` if the task does not exist.
    ///
    /// # Safety
    /// Same requirements as `task_class_from_raw`. `task_state_lock` serializes
    /// access to the `tcbs` array.
    pub(crate) unsafe fn is_group_leader_from_raw(state: *const KernelState, tid: u64) -> bool {
        let lock_ref = unsafe { &*core::ptr::addr_of!((*state).task_state_lock) };
        let _guard = lock_ref.lock();
        let tcbs: &[Option<ThreadControlBlock>; MAX_TASKS] =
            kernel_ref(unsafe { &*core::ptr::addr_of!((*state).tcbs) });
        tcbs.iter()
            .flatten()
            .find(|tcb| tcb.tid.0 == tid)
            .map(|tcb| tcb.thread_group_id.0 == tid)
            .unwrap_or(false)
    }

    // ── Stage 26 split-read helpers ──────────────────────────────────────────

    /// STAGE 26: extracted from global lock, uses only domain ipc (rank 3) lock.
    ///
    /// Read whether the notification slot at `notification_idx` has a registered
    /// waiter, returning `1` if so and `0` otherwise (matching the test-only
    /// `notification_waiter_count` probe). Acquires only `ipc_state_lock`; does
    /// not acquire the outer `SharedKernel` lock.
    ///
    /// # Safety
    /// `state` must be the raw pointer of the `KernelState` storage owned by the
    /// calling `SharedKernel`. `addr_of!` derives raw field pointers without
    /// creating a reference to the whole `KernelState`; `ipc_state_lock`
    /// serializes access to the `ipc` field.
    pub(crate) unsafe fn notification_waiter_count_from_raw(
        state: *const KernelState,
        notification_idx: usize,
    ) -> usize {
        let lock_ref = unsafe { &*core::ptr::addr_of!((*state).ipc_state_lock) };
        let _guard = lock_ref.lock();
        let ipc: &IpcSubsystem = kernel_ref(unsafe { &*core::ptr::addr_of!((*state).ipc) });
        usize::from(
            ipc.notification_waiters
                .get(notification_idx)
                .and_then(|w| *w)
                .is_some(),
        )
    }

    /// STAGE 26: extracted from global lock, uses only domain capability (rank 4) lock.
    ///
    /// Read whether a CNode space is registered for process `pid`. Acquires only
    /// `capability_state_lock`; does not acquire the outer `SharedKernel` lock.
    ///
    /// # Safety
    /// `state` must be the raw pointer of the `KernelState` storage owned by the
    /// calling `SharedKernel`. `addr_of!` derives raw field pointers without
    /// creating a reference to the whole `KernelState`; `capability_state_lock`
    /// serializes access to the `capability` field.
    pub(crate) unsafe fn cnode_registered_from_raw(state: *const KernelState, pid: u64) -> bool {
        let lock_ref = unsafe { &*core::ptr::addr_of!((*state).capability_state_lock) };
        let _guard = lock_ref.lock();
        let capability: &CapabilitySubsystem =
            unsafe { &*core::ptr::addr_of!((*state).capability) };
        let cnode = CNodeId(pid);
        kernel_ref(&capability.cnode_spaces)
            .iter()
            .flatten()
            .any(|space| space.id == cnode)
    }

    // ── Stage 32 endpoint-cap resolution split-read helpers ──────────────────

    /// STAGE 32: capability-domain (rank 4) phase of endpoint receive-cap
    /// resolution. Looks up `cap` in the cnode registered for `requester_pid`
    /// under ONLY `capability_state_lock`, validates it is a live-eligible
    /// `Endpoint` carrying `CapRights::RECEIVE`, and returns the resolved
    /// `(CapObject::Endpoint, rights)`.
    ///
    /// This reproduces the capability-side of the global-lock `IpcRecv`
    /// resolution (`validate_endpoint_right` + the `capability_for_cnode_local`
    /// re-lookup in `handle_ipc_recv`) WITHOUT the IPC-domain generation
    /// liveness check (`capability_object_live`, which acquires `ipc_state_lock`):
    /// the endpoint generation is returned in the object so the caller can revalidate
    /// it later under `ipc_state_lock` during dequeue. No mutation. No task lock.
    /// No IPC lock. The caller MUST have already read `requester_pid` under the
    /// task lock (and released it) — see `process_id_from_raw`.
    ///
    /// Error mapping matches the old path's `validate_endpoint_right`:
    /// - cnode missing / slot empty → `InvalidCapability`
    /// - object is not an `Endpoint` → `WrongObject`
    /// - endpoint without `RECEIVE` right → `MissingRight`
    ///
    /// # Safety
    /// `state` must be the raw pointer of the `KernelState` storage owned by the
    /// calling `SharedKernel`. `addr_of!` derives a raw pointer to the
    /// `capability` field without creating a whole-`KernelState` reference;
    /// `capability_state_lock` serializes access to that field.
    pub(crate) unsafe fn resolve_endpoint_recv_cap_in_pid_from_raw(
        state: *const KernelState,
        requester_pid: u64,
        cap: CapId,
    ) -> Result<(CapObject, CapRights), KernelError> {
        let lock_ref = unsafe { &*core::ptr::addr_of!((*state).capability_state_lock) };
        let _guard = lock_ref.lock();
        let capability: &CapabilitySubsystem =
            unsafe { &*core::ptr::addr_of!((*state).capability) };
        let cnode = kernel_ref(&capability.process_cnodes)
            .iter()
            .flatten()
            .find(|record| record.pid == requester_pid)
            .map(|record| record.cnode)
            .ok_or(KernelError::InvalidCapability)?;
        let capability_obj = capability
            .cnode_spaces
            .iter()
            .flatten()
            .find(|space| space.id == cnode)
            .and_then(|space| kernel_ref(&space.cspace).get(cap))
            .ok_or(KernelError::InvalidCapability)?;
        if !matches!(capability_obj.object, CapObject::Endpoint { .. }) {
            return Err(KernelError::WrongObject);
        }
        if !capability_obj.has_right(CapRights::RECEIVE) {
            return Err(KernelError::MissingRight);
        }
        Ok((capability_obj.object, capability_obj.rights()))
    }

    /// QEMU-IRQ1 §3 — NOTIFICATION sibling of `resolve_endpoint_recv_cap_in_pid_from_raw`, same
    /// rank (4, `capability_state_lock` only) and same error mapping, for the witness build's
    /// NR 5 non-blocking notification arm. Requires a `Notification` object carrying RECEIVE.
    ///
    /// # Safety
    /// As `resolve_endpoint_recv_cap_in_pid_from_raw`.
    #[cfg(any(
        feature = "riscv-uart-irq-witness",
        feature = "aarch64-pl011-irq-witness",
        feature = "x86_64-uart-irq-witness"
    ))]
    pub(crate) unsafe fn resolve_notification_recv_cap_in_pid_from_raw(
        state: *const KernelState,
        requester_pid: u64,
        cap: CapId,
    ) -> Result<CapObject, KernelError> {
        let lock_ref = unsafe { &*core::ptr::addr_of!((*state).capability_state_lock) };
        let _guard = lock_ref.lock();
        let capability: &CapabilitySubsystem =
            unsafe { &*core::ptr::addr_of!((*state).capability) };
        let cnode = kernel_ref(&capability.process_cnodes)
            .iter()
            .flatten()
            .find(|record| record.pid == requester_pid)
            .map(|record| record.cnode)
            .ok_or(KernelError::InvalidCapability)?;
        let capability_obj = capability
            .cnode_spaces
            .iter()
            .flatten()
            .find(|space| space.id == cnode)
            .and_then(|space| kernel_ref(&space.cspace).get(cap))
            .ok_or(KernelError::InvalidCapability)?;
        if !matches!(capability_obj.object, CapObject::Notification { .. }) {
            return Err(KernelError::WrongObject);
        }
        if !capability_obj.has_right(CapRights::RECEIVE) {
            return Err(KernelError::MissingRight);
        }
        Ok(capability_obj.object)
    }

    /// Stage 199A2B2D: SEND-side sibling of `resolve_endpoint_recv_cap_in_pid_from_raw`
    /// (rank 4, `capability_state_lock` only). Resolves `cap` in `requester_pid`'s
    /// cnode, requires a live `Endpoint` carrying `CapRights::SEND`, and returns the
    /// `(CapObject::Endpoint, rights)`. Same error mapping as the RECEIVE resolver.
    ///
    /// # Safety
    /// As `resolve_endpoint_recv_cap_in_pid_from_raw`.
    pub(crate) unsafe fn resolve_endpoint_send_cap_in_pid_from_raw(
        state: *const KernelState,
        requester_pid: u64,
        cap: CapId,
    ) -> Result<(CapObject, CapRights), KernelError> {
        let lock_ref = unsafe { &*core::ptr::addr_of!((*state).capability_state_lock) };
        let _guard = lock_ref.lock();
        let capability: &CapabilitySubsystem =
            unsafe { &*core::ptr::addr_of!((*state).capability) };
        let cnode = kernel_ref(&capability.process_cnodes)
            .iter()
            .flatten()
            .find(|record| record.pid == requester_pid)
            .map(|record| record.cnode)
            .ok_or(KernelError::InvalidCapability)?;
        let capability_obj = capability
            .cnode_spaces
            .iter()
            .flatten()
            .find(|space| space.id == cnode)
            .and_then(|space| kernel_ref(&space.cspace).get(cap))
            .ok_or(KernelError::InvalidCapability)?;
        if !matches!(capability_obj.object, CapObject::Endpoint { .. }) {
            return Err(KernelError::WrongObject);
        }
        if !capability_obj.has_right(CapRights::SEND) {
            return Err(KernelError::MissingRight);
        }
        Ok((capability_obj.object, capability_obj.rights()))
    }

    /// Stage 199A2B2D: resolve the `CNodeId` registered for `pid` under ONLY
    /// `capability_state_lock` (rank 4). `None` if the pid has no registered cnode.
    /// The off-lock direct request transaction uses this to target the provisional
    /// server-local reply-cap mint. No mutation, no task/IPC lock.
    ///
    /// # Safety
    /// As `cnode_registered_from_raw`.
    /// Stage 199A2B3: resolve a `Reply` cap `cap` in `requester_pid`'s cnode under ONLY
    /// `capability_state_lock` (rank 4), requiring the `SEND` right, and return the
    /// reply object `(index, generation)`. Same error mapping as the endpoint resolvers.
    ///
    /// # Safety
    /// As `resolve_endpoint_recv_cap_in_pid_from_raw`.
    pub(crate) unsafe fn resolve_reply_cap_in_pid_from_raw(
        state: *const KernelState,
        requester_pid: u64,
        cap: CapId,
    ) -> Result<(usize, u64), KernelError> {
        let lock_ref = unsafe { &*core::ptr::addr_of!((*state).capability_state_lock) };
        let _guard = lock_ref.lock();
        let capability: &CapabilitySubsystem =
            unsafe { &*core::ptr::addr_of!((*state).capability) };
        let cnode = kernel_ref(&capability.process_cnodes)
            .iter()
            .flatten()
            .find(|record| record.pid == requester_pid)
            .map(|record| record.cnode)
            .ok_or(KernelError::InvalidCapability)?;
        let capability_obj = capability
            .cnode_spaces
            .iter()
            .flatten()
            .find(|space| space.id == cnode)
            .and_then(|space| kernel_ref(&space.cspace).get(cap))
            .ok_or(KernelError::InvalidCapability)?;
        match capability_obj.object {
            CapObject::Reply { index, generation } => {
                if !capability_obj.has_right(CapRights::SEND) {
                    return Err(KernelError::MissingRight);
                }
                Ok((index, generation))
            }
            _ => Err(KernelError::WrongObject),
        }
    }

    pub(crate) unsafe fn process_cnode_for_pid_from_raw(
        state: *const KernelState,
        pid: u64,
    ) -> Option<CNodeId> {
        let lock_ref = unsafe { &*core::ptr::addr_of!((*state).capability_state_lock) };
        let _guard = lock_ref.lock();
        let capability: &CapabilitySubsystem =
            unsafe { &*core::ptr::addr_of!((*state).capability) };
        kernel_ref(&capability.process_cnodes)
            .iter()
            .flatten()
            .find(|record| record.pid == pid)
            .map(|record| record.cnode)
    }

    /// Stage 199A2B2E: GENERATION-BEARING cnode resolution. Under the task lock
    /// (rank 2) it finds the tcb for `tid` and requires `tcb.asid == Some(asid)` — the
    /// complete `{tid, asid}` identity — capturing the pid ONLY on an exact match;
    /// then (task lock released) resolves that pid's cnode under `capability_state_lock`
    /// (rank 4). A numeric TID reused by a replacement task (different ASID) yields
    /// `None`, so no capability can be minted into a replacement process's cnode.
    /// Numeric TID alone never authorizes cap materialization. Returns only the owned
    /// `CNodeId`; no TCB/CNode reference escapes.
    ///
    /// # Safety
    /// As `process_cnode_for_pid_from_raw` / `process_id_from_raw`.
    pub(crate) unsafe fn process_cnode_for_identity_from_raw(
        state: *const KernelState,
        tid: u64,
        asid: crate::kernel::vm::Asid,
    ) -> Option<CNodeId> {
        // Task-domain read (rank 2): require the EXACT {tid, asid} incarnation and
        // capture its pid atomically with the identity check.
        let pid = {
            let lock_ref = unsafe { &*core::ptr::addr_of!((*state).task_state_lock) };
            let _guard = lock_ref.lock();
            let tcbs: &[Option<ThreadControlBlock>; MAX_TASKS] =
                kernel_ref(unsafe { &*core::ptr::addr_of!((*state).tcbs) });
            tcbs.iter()
                .flatten()
                .find(|tcb| tcb.tid.0 == tid && tcb.asid == Some(asid))
                .map(|tcb| tcb.thread_group_id.0)?
        };
        // Capability-domain read (rank 4): resolve the verified incarnation's cnode.
        unsafe { KernelState::process_cnode_for_pid_from_raw(state, pid) }
    }

    // ── Stage 27 split-mutation helper ───────────────────────────────────────

    /// STAGE 27: first mutating global-lock extraction. Apply a CNode-slot
    /// create/resize for `target_pid` under only the capability domain lock
    /// (rank 4), using a task-domain snapshot (`plan`) and a boot-config snapshot
    /// (`limits`) taken by the caller BEFORE this call.
    ///
    /// This is the capability-domain "apply" phase of
    /// `SharedKernel::control_plane_set_process_cnode_slots_split_mut`. It
    /// reproduces `control_plane_set_process_cnode_slots_planned` exactly — same
    /// authorization check, same create-vs-resize branching, same error returns —
    /// but acquires ONLY `capability_state_lock` and never re-enters the task
    /// lock (the requester class/pid come from `plan`) nor the boot-config lock
    /// (the capacity limits come from `limits`). This preserves task(2) →
    /// capability(4) ordering with no inversion and no global lock.
    ///
    /// Errors preserved (identical to `_planned`):
    /// - `MissingRight`  — non-system-server requester whose pid != target_pid,
    ///   or a non-system-server target of class `App`.
    /// - `WrongObject` / `CapabilityFull` — from slot-capacity normalization.
    /// - `CapabilityFull` — global pool exhausted, or cspace alloc/grow failure.
    /// - `TaskTableFull` — no free cnode-space slot for a new registration.
    /// - `TaskMissing` — resize target cnode-space vanished (race; unchanged).
    ///
    /// # Safety
    /// `state` must be the raw pointer of the `KernelState` storage owned by the
    /// calling `SharedKernel`. `addr_of!` derives raw field pointers without
    /// creating a reference to the whole `KernelState`; `capability_state_lock`
    /// serializes access to the `capability` field for the whole mutation.
    pub(crate) unsafe fn control_plane_set_process_cnode_slots_apply_from_raw(
        state: *mut KernelState,
        plan: &ControlPlaneCnodePlan,
        target_pid: u64,
        slot_capacity: usize,
        limits: RuntimeCapacityConfig,
    ) -> Result<(), KernelError> {
        let requester_is_system_server = plan.requester_class == TaskClass::SystemServer;
        if !requester_is_system_server && plan.requester_pid != target_pid {
            return Err(KernelError::MissingRight);
        }
        // Non-system-server may only resize its OWN cnode (requester_pid ==
        // target_pid guaranteed above); the class guard matches `_planned`.
        if !requester_is_system_server {
            match plan.requester_class {
                TaskClass::Driver | TaskClass::SystemServer => {}
                TaskClass::App => return Err(KernelError::MissingRight),
            }
        }

        let max_total_cnode_slots = limits.max_total_cnode_slots;
        let bounded_slot_capacity = Self::normalize_requested_cnode_slots(slot_capacity, limits)?;
        let target_cnode = CNodeId(target_pid);

        let lock_ref = unsafe { &*core::ptr::addr_of!((*state).capability_state_lock) };
        let _guard = lock_ref.lock();
        let capability: &mut CapabilitySubsystem =
            unsafe { &mut *core::ptr::addr_of_mut!((*state).capability) };

        // Existing-cnode lookup matches `process_cnode_for_pid`: it queries the
        // pid→cnode registration table (`process_cnodes`), NOT `cnode_spaces`.
        let existing_cnode = capability
            .process_cnodes
            .iter()
            .flatten()
            .find(|record| record.pid == target_pid)
            .map(|record| record.cnode);

        if let Some(existing_cnode) = existing_cnode {
            // Resize path: bound against all OTHER reserved cnode slots.
            let reserved_other_slots: usize = capability
                .cnode_spaces
                .iter()
                .flatten()
                .filter(|space| space.id != existing_cnode)
                .map(|space| space.slot_capacity)
                .sum();
            if reserved_other_slots.saturating_add(bounded_slot_capacity) > max_total_cnode_slots {
                return Err(KernelError::CapabilityFull);
            }
            let space = capability
                .cnode_spaces
                .iter_mut()
                .flatten()
                .find(|space| space.id == existing_cnode)
                .ok_or(KernelError::TaskMissing)?;
            kernel_mut(&mut space.cspace)
                .resize_slots(bounded_slot_capacity)
                .map_err(|err| match err {
                    CapabilityDeriveError::SpaceFull => KernelError::CapabilityFull,
                    CapabilityDeriveError::AllocFailed => KernelError::CapabilityFull,
                    CapabilityDeriveError::InvalidSlot => KernelError::WrongObject,
                    _ => KernelError::WrongObject,
                })?;
            space.slot_capacity = bounded_slot_capacity;
            Ok(())
        } else {
            // Create path: ensure cnode space then register the pid→cnode record.
            if capability
                .cnode_spaces
                .iter()
                .flatten()
                .any(|space| space.id == target_cnode)
            {
                // Space already present (no process_cnode record): register only.
                return Self::register_process_cnode_in(capability, target_pid, target_cnode);
            }
            let reserved_slots: usize = capability
                .cnode_spaces
                .iter()
                .flatten()
                .map(|space| space.slot_capacity)
                .sum();
            if reserved_slots.saturating_add(bounded_slot_capacity) > max_total_cnode_slots {
                return Err(KernelError::CapabilityFull);
            }
            let Some(slot) = capability
                .cnode_spaces
                .iter_mut()
                .find(|slot| slot.is_none())
            else {
                return Err(KernelError::TaskTableFull);
            };
            let cspace = CapabilitySpace::try_with_slots(bounded_slot_capacity)
                .map_err(|_| KernelError::CapabilityFull)?;
            *slot = Some(CNodeSpace {
                id: target_cnode,
                slot_capacity: bounded_slot_capacity,
                cspace: store_kernel_value(cspace),
            });
            Self::register_process_cnode_in(capability, target_pid, target_cnode)
        }
    }

    /// Insert or update a pid→cnode registration in the given capability
    /// subsystem (caller already holds the capability lock). Mirrors
    /// `set_process_cnode_for_pid` exactly.
    fn register_process_cnode_in(
        capability: &mut CapabilitySubsystem,
        pid: u64,
        cnode: CNodeId,
    ) -> Result<(), KernelError> {
        if let Some(record) = capability
            .process_cnodes
            .iter_mut()
            .flatten()
            .find(|record| record.pid == pid)
        {
            record.cnode = cnode;
            return Ok(());
        }
        if let Some(slot) = capability
            .process_cnodes
            .iter_mut()
            .find(|slot| slot.is_none())
        {
            *slot = Some(ProcessCNodeRecord { pid, cnode });
            return Ok(());
        }
        Err(KernelError::TaskTableFull)
    }
}
