# YARM Scheduling Contract

**Package:** SCHED-CONTRACT1, corrected by SCHED-CONTRACT1-CORRECTION (§13), with the overflow
latch closed by SCHED-OVERFLOW1 (§15) and the kernel FP/SIMD rule implemented by KERNEL-NOFP1
(§8.1, §8.2). **Baseline:** commit
`635374140c59586b11ce1d3456fb77dffe1b059f` (tree `127827ce276d1a7038f61690e1a96141c40f5d2d`); the
correction changes no production source. **Linked from:** `doc/KERNEL_UNLOCKING.md` §0.8.

This document is the normative scheduling contract for YARM. It governs the independent kernel
threads of KTHREAD1, the real-time scheduler of RT-SCHED1 and the partition windows of
PARTITION1. It **defines and tests** the contract. It does not enable kernel threads, change
production scheduling policy, or claim conformance to any safety standard (§11).

Every statement about current behaviour was derived from source at the baseline — callers and
writers traced, not comments inherited. Where a source comment disagreed with the code, §1.12
records the disagreement.

---

## 0. How to read this contract

**Requirement IDs** are stable. They are never renumbered or reused; a requirement that stops
applying is marked **WITHDRAWN** in place, with the reason.

**Every requirement carries exactly one status:**

| Status | Meaning |
|---|---|
| **ENFORCED** | Production enforces it today. The evidence is named, and it is production evidence (P or L below) — never a model test. |
| **SPECIFIED → PKG** | Normative for the named future package. Not enforced today. Production behaviour is unchanged until that package deliberately changes it. |
| **UNRESOLVED** | Cannot be specified or discharged yet. The exact missing fact and its owner are named. |

**Evidence classes** cited below:

| Class | What it is | What it can prove |
|---|---|---|
| **P** | A test against the production owners (`tests/scheduling_contract.rs` module `production`, or an existing in-tree test it names). | That production enforces the property, for the inputs exercised. |
| **L** | Existing, correctly bound live QEMU evidence from an earlier qualified package. | That the production route is reached and behaves so on QEMU. Not silicon timing. |
| **S** | Source inspection, recorded here with the owner symbol. | What the code says. Not run-time behaviour. |
| **M** | The executable policy model (`tests/scheduling_contract.rs` module `model`). | That the *future* rule is unambiguous and its predicates are mutation-checked. **It proves nothing about production.** |

**Profiles** are deployment configurations of ONE set of production dispatch and lifecycle owners.
They are never alternate dispatchers:

* **GP**: the general-purpose profile, which is current production behaviour (§7).
* **RT-P1**: the first real-time profile, specified here and implemented by RT-SCHED1 and
  PARTITION1 (§2–§5).

---

## 1. Source baseline: what production does today

### 1.1 Scheduler storage, capacity and authority

* **Per-CPU storage, one lock.** `SmpScheduler` (`src/kernel/scheduler.rs`) holds one
  `PriorityScheduler` per CPU, indexed by `CpuId`, for `MAX_CPUS = 64` slots. The whole
  `SchedulerState` (`src/kernel/boot/defs.rs`) sits behind ONE rank-1 `SpinLockIrq`, reached by
  `SharedKernel::with_scheduler_split_mut`. That state is every CPU's queues, the clock owner's
  `timer`, every other CPU's `ap_quanta` and the ambient `current_cpu`. So the queues are
  **per-CPU storage, but not independently owned or independently locked**. Every enqueue,
  selection, block and tick on any CPU serialises on that one lock. Per-CPU scheduler lock types
  are restricted by `AI_AGENT_RULES.md` §14.4 (the D6 bullet), restated in
  `doc/KERNEL_UNLOCKING.md` §7.1 and §8, and pinned by a source guard. `doc/KERNEL_LOCKING.md`'s
  "Stage 4", by contrast, *plans* per-CPU lock domains. §12 (SCHED-LOCK1) records how a future
  package must reconcile them. *(Corrected by SCHED-CONTRACT1-CORRECTION: this line previously
  said the `KERNEL_LOCKING.md` rank table forbids per-CPU locks. It does not.)*
  **Superseded by SCHED-LOCK1 (§16–§17):** `SmpScheduler` and `SchedulerState` are gone. The
  `SchedDomain` gives each CPU its own lock (rank 1L) over its queues, current slot and quantum;
  admission has its own lock (rank 1G); the clock, admission bitmaps and per-CPU mirrors are
  atomics; the ambient `current_cpu` is removed. The paragraph above is kept as the baseline.
* **Priorities.** There are three levels, `TaskPriority::{High, Normal, Low}`
  (`crates/yarm-kernel/src/scheduler.rs`). They are derived only by
  `task_enqueue::priority_for_class`: `SystemServer` is High, and `Driver` and `App` are Normal.
  Nothing produces `Low` for a live task except the scheduler-owned idle placeholder (tid 0).
* **Capacities.** *(Baseline text; RT-SCHED1A replaced the rings with one 256-entry pool of 32
  linked FIFOs and corrected the bound to 229 entries per CPU, §23.3–§23.4.)* Each CPU has
  three `RingQueue`s of `MAX_RUN_QUEUE = 64` entries each (192
  runnable per CPU). A 256-slot open-addressed membership table falls back to a linear scan when
  full. The TCB array holds `MAX_TASKS = 512`. The production CPU ceiling is 8 on every port
  (`*_cpu_admission.rs` `PRODUCTION_CPU_CEILING`). Because 192 < 512, a run queue can overflow
  while TCB slots remain free. Overflow is the explicit `SchedulerError::QueueFull` (SC-POOL-1).
  FUTEX-WAKE-CAP1: a queue's user room counts *reservations* — slots promised to a wake that has
  not yet made its waiter `Runnable` (`PriorityScheduler::reserve_user_slot`); every user push
  treats them as occupied, and the reserved fill cannot be refused for capacity.
  FUTEX-REQUEUE1: a compare-and-requeue's MOVE needs no queue room at all — a moved waiter stays
  blocked and is placed only when a later wake of its new key reaches it, through the same
  reservation; only its wake portion can meet a full queue, and it reports that stop.
  SCHED-TIME-FOUNDATION1 (SCHED-FULL-ROT1): a full user queue no longer stops ROTATION. The three
  rotation owners (`on_preempt_selection`, `preempt_reenqueue_only`, `on_preempt_prefer_selection`)
  return the outgoing current through `requeue_current_with_priority`, which bypasses ADMISSION
  (`len + reserved < MAX_RUN_QUEUE`) — only `AlreadyQueued` and the ring's physical bound apply —
  because the returning occupant already owns its CPU's room: it was dequeued to run, so it is
  counted in no queue while current. The physical bound per priority is
  `MAX_QUEUED_PER_PRIORITY = MAX_RUN_QUEUE + ROTATION_SLOTS (1) + KTHREAD_CAPACITY (32) = 97`
  (ring slots 128): user queued + reserved + the one user current at that priority never exceeds
  65. Admission of every OTHER push (wakes, spawns, placements) is unchanged, so usable capacity
  and FUTEX-WAKE-CAP1's reservations are exactly as before. tid 0 (the AP idle, installed
  directly) is the one occupant that may be absent from every queue's accounting.
  SCHED-TIME-FOUNDATION1 (IPC-TIMEOUT-CAP1): the four off-lock IPC timeout owners — receive drain,
  send drain, `complete_reply_timeout_over`, `complete_server_death_over` — RESERVE their task's
  home slot before they claim (FUTEX-WAKE-CAP1's order). A refused reservation claims nothing: the
  deadline stays armed (a parked server death is re-parked claimable) and a later collector pass
  retries, so a committed IPC timeout is never `Runnable` without a slot.
* **CPU authority.** Every production drain authenticates against a `DispatchAuthority`
  (`src/runtime.rs`), minted only by `arch::trap_entry::TrapPathWindow::establish` from the
  hardware-identified CPU (x86_64 per-CPU record, AArch64 `MPIDR_EL1`, RISC-V hart id). It carries
  a per-trap epoch, so an authority kept past its trap authorizes nothing. The ambient
  `SchedulerState::current_cpu` is no longer read by any production selection.
* **Selection has one owner.** Every production queue advance — the D2 send/recv, FutexWait,
  Yield and exit/terminal drains — reaches `SharedKernel::queue_advance_select_step_split`. That
  calls `SmpScheduler::dispatch_next_accepted_selection_on`. Three other selection callers reuse
  the same `SmpScheduler` order:
  * `owner_revalidation_select_split` (x86_64 post-drain revalidation);
  * `enqueue_then_dispatch_on_cpu_split` (knob-gated AP paths);
  * `d6_genuine_local_dispatch_step_mut` (default-off diagnostic, queue-neutral by construction).

### 1.2 Lock and interrupt discipline

* **The kernel is non-preemptive on all three ISAs.** Every trap runs with interrupts masked:
  * x86_64: `IA32_FMASK` clears `RFLAGS.IF` on syscall entry, and interrupt gates clear IF.
  * AArch64: hardware `DAIF` masking, with no `daifclr` on the trap path.
  * RISC-V: `sstatus.SIE` is clear, with the one re-enable confined to the terminal-idle tail.

  This is stated in `src/kernel/syscall/exit_txn.rs`. Interrupts are taken only in user mode and
  inside the idle windows: x86_64 `sti; hlt`, AArch64 `yarm_aarch64_idle_wfi_window`, RISC-V
  `riscv_trap_halt`'s `wfi`. There is no interrupt nesting.
* **`SpinLockIrq`** (`src/kernel/lock.rs`):
  * It is test-and-test-and-set. It saves the caller's IRQ state and masks for the CAS. A failed
    CAS restores the caller's state and spins, so a waiter inside a trap spins **masked**.
  * There is no queueing or ticket, so acquisition is **not FIFO-fair**, and the wait has no
    structural bound (§6).
  * The critical section always runs masked.
  * `SpinLock` (no IRQ save) serves `PRINTK_DRAIN_LOCK` and spins on a weak CAS.
* **No production broad lock.** The `with_cpu`/`with` census is 0
  (`tests/broad_lock_census_guard.rs`). `SharedKernel::with_cpu` exists only for tests
  (`test_exclusive`).

### 1.3 Selection order and queue position (GP, production)

| Event | Owner | Effect on queue position | Evidence |
|---|---|---|---|
| Selection from empty `current` | `dispatch_next_selection` / `dispatch_next_accepted_selection` | High → Normal → Low, FIFO within a level; an unacceptable candidate is skipped **in place** | P `sc_pri_1`, `sc_pri_2`, `sc_elig_1` |
| Non-idle `current` at a dispatch point | same | `ContinuedCurrent`: no preemption, whatever is queued | P `sc_pri_4` |
| Quantum expiry (preempting tick) | `run_yield_transaction` → `preempt_reenqueue_only_on` | running task → **tail of its own level**; selection deferred to the post-lock drain | P `sc_pri_3`, S `settle_recognized_timer` |
| Explicit Yield (NR 0) | the same `run_yield_transaction` | tail of its own level | S `yield_txn.rs` |
| Block (IPC, futex, exit) | `block_current_exact_on` / `block_current_on` | removed from `current`; on no queue | S |
| Wake / remote enqueue | `task_enqueue::commit_enqueue_locked` | **tail** of its class level, on its home CPU; never displaces the running task | P `sc_pri_4`, `sc_cpu_1` |
| Unwind restoring the trapping task | `restore_entering_incarnation_exact_split` → `on_preempt_prefer_on_cpu_split` | the SAME task re-installed, bypassing FIFO order; it is a continuation of the interrupted task, not a handoff to another | S |

### 1.4 Placement and migration

* **The home rule.** `task_enqueue::fix_home_locked` records a task's CPU at its first placement:
  the balanced least-loaded choice, or the explicitly named CPU. A wake targets that home.
  Wake-only CPUs are never placed on. `balance_excluded` CPUs accept only explicit placement.
* **No migration is enforced for Balanced plans only.** *(Superseded by SCHED-LOCK2A, §20: the
  home is now enforced for every plan and every 1L placement step.)* `fix_plan_home` (broad twin)
  and `resolve_plan_home_split` (split) rewrite a **Balanced** plan to the home. A **Pinned** plan
  keeps the CPU its caller named even when the task already has a different home, and the home
  record is then left unchanged (P: existing unit test
  `task_enqueue::tests::the_pinned_planner_names_its_own_cpu_regardless_of_affinity`, replaced by
  `sl2a_a_pinned_plan_off_the_home_is_refused_with_nothing_written`).
* **Which pinned callers could place an already-homed task off its home?**
  * In the default production configuration, no traced caller does so for an already-homed task.
    Spawn and fork place new tasks. The owner-revalidation rollback re-enqueues on the CPU the task
    was just dispatched on, which is its home.
  * The callers that could do so are reachable only from tests or from default-off knobs:
    * `apply_cross_cpu_wake_task`, reached only through the broad `handle_trap_entry` and the
      tests;
    * `enqueue_then_dispatch_on_cpu_split` and `live_ap_user_dispatch`, under
      `yarm.ap_user_dispatch=1`.

  "No migration" therefore held in production **by caller discipline, not structurally**.
  SCHED-LOCK2A (§20) makes it structural for task incarnations.

### 1.5 Preemption and wake

* **A preempting tick is a yield with timer provenance.** `settle_recognized_timer` drives the
  same `run_yield_transaction` as NR 0.
* **Every decline postpones the preemption.** Every decline except `NotRunning` settles as
  `ContinueCurrent`, which postpones the preemption to a later tick. In the source's own words, "a
  quantum boundary that cannot switch simply extends the quantum". `NotRunning` panics.
* **A wake never preempts a running task.** A reschedule IPI/SGI that lands on a running CPU
  settles `SGI_RESCHEDULE_SETTLED … settlement=return_to_interrupted`
  (`handle_trap_entry_shared`): "the running task keeps running and the committed enqueue is
  picked up at its next scheduling point". Only an IPI taken at the authenticated idle boundary
  owes an immediate queue advance. So **priority is applied only at selection points**: the
  quantum boundary, a block, a yield, or idle. GP is quantum round-robin with priority-ordered
  selection, **not** fixed-priority preemptive. Low-priority work can starve behind runnable High
  or Normal work.

### 1.6 Time

* **What time is.** The scheduler tick is a count of the **clock owner's** timer interrupts
  (`CLOCK_OWNER_CPU` = the bootstrap CPU). Only `SchedulerState::tick_on(CLOCK_OWNER_CPU)`
  advances it. Every other CPU's `ap_quanta[cpu]` counts its own interrupts as a quantum and is
  never read as time. Tick arithmetic is `u64` `wrapping_*` (`src/kernel/time.rs`). IPC timeouts
  are expressed in these ticks.
* **Quantum.** `Timer` is a per-CPU quantum counter, not a per-task budget, and voluntary switches
  reset it. Per-port `SCHED_QUANTUM_TICKS` = 1 (x86_64), 2 (AArch64), 10 (RISC-V) interrupts.
* **Re-arm is relative, so the tick drifts.** Every port re-arms relative to the moment of re-arm:
  * x86_64: LAPIC one-shot initial count, divide-by-16.
  * AArch64: `cntp_tval_el0`.
  * RISC-V: SBI `set_timer(rdtime + interval)`.

  The tick period is therefore *interval + interrupt-to-rearm latency*: monotonic, but drifting
  and jittering.
* **Interval constants.** The `BOOTSTRAP_TIMER_DEADLINE_TICKS` constants are 50 000 000 LAPIC
  counts, 3 125 000 counter ticks and 100 000 timebase ticks. They are not calibrated against a
  discovered clock frequency in the traced timer path.
* **Idle secondaries.** An idle AArch64 or RISC-V secondary parks its timer behind an idle
  backstop of `AP_IDLE_BACKSTOP_PERIODS` = 100 quantum periods. The backstop bounds how long a
  CPU can miss work whose reschedule IPI failed. Every remote enqueue is followed by
  `hal::notify_enqueued(target)`, which sends that IPI.

### 1.7 Idle

The idle primitives (`idle_halt_loop`, `idle_no_eret_loop`, `riscv_trap_halt`) are entered by
**diverging** out of a trap handler, at a per-CPU stack anchor (`kernel::idle_boundary`). Idle is
not a context; it holds no continuation. A trap taken there may resume a user task only if
`idle_boundary::take_parked` authenticates that it interrupted the halt loop itself. That
authorization is published by the primitive and consumed destructively, exactly once.

### 1.8 Return paths and context authentication

* **Mark token.** A selected task is resumed only through a `DispatchMarkToken`, minted by
  `d6_genuine_mark_running_via_task_seam`. The token carries the exact `{tid, asid}` incarnation,
  the CPU and the `Running` mark, applied under one rank-2 acquisition.
* **Resume conventions.** Each port classifies a resume convention. x86_64 uses
  `direct_dispatch_classify_and_consume_convention_split` with `ExactTokenResume`. AArch64 uses
  `apply_restored_thread_state`. RISC-V's S-mode timer constructs a user return, choosing one of
  three conventions.
* **x86_64 CR3.** The pre-IRET CR3 invariant is `ensure_user_return_cr3_split`.
* **Timer authority.** A timer route captures the entering incarnation before ticking. It
  refuses (fatally) to return through a frame whose incarnation is not resumable.

### 1.9 Kernel-mode execution assumptions (relevant to KTHREAD1)

Every port assumes that kernel-mode execution, when interrupted or faulting, is **idle or fatal**:

* **RISC-V:** `riscv_trap_entry`'s `!from_u` arm admits exactly one supervisor trap, the audited
  kernel-idle timer. Everything else goes to `riscv_trap_halt("trap_from_s_mode")`.
* **x86_64:** a ring-0 `#GP` decodes as `Unknown` and is kernel-fatal. Every supervisor-origin
  page fault settles `PF3_SUPERVISOR_FAULT … settlement=kernel_fatal`
  (`guard_supervisor_origin`). A timer or IPI taken in ring 0 is converted to a user return only
  at the authenticated idle boundary.
* **AArch64:** current-EL vectors are classified by kind. An EL1 IRQ is converted only at the
  idle take point (`aarch64_take_point_return_spsr`).
* **Shared bridge:** `settle_unowned_trap` and the `idle_boundary` authorization assume that no
  other kernel continuation exists to resume.

### 1.10 FP/SIMD

* **User state.** The user policy is eager (`src/kernel/user_fpu.rs`). Every user trap captures
  FP/SIMD in assembly before any kernel instruction and commits it to the TCB. Every user return
  loads it. The image is FXSAVE64 on x86_64, `q0..q31` with FPCR/FPSR/TPIDR_EL0 on AArch64, and
  nothing on RISC-V (soft-float userspace, `FS/VS = Off`).
* **The kernel itself uses FP/SIMD registers on two ports.** This was **measured** at the
  baseline, on the default `--no-default-features` builds, by disassembly:
  * x86_64: 22 755 instructions reference `%xmm`. The custom target JSON declares no `features`,
    so it does not inherit `x86_64-unknown-none`'s soft-float.
  * AArch64: 2 429 instructions reference `q`/`v` registers (`+neon`).
  * RISC-V: 0 instructions reference FP registers.

  This was safe only because the kernel is non-preemptive and user state is saved first.
  **KERNEL-NOFP1 removed it** (§8.2). These counts are the baseline that package measured
  against.

### 1.11 Logging on scheduling-critical paths

`yarm_log!` expands to `pr_info!` followed by `printk_flush()`, on every call. `printk_flush`
takes the cross-CPU `PRINTK_DRAIN_LOCK` and drains the 128 × 192-byte ring to the UART
synchronously, polling the transmitter per byte. It runs inside traps with interrupts masked,
including the per-tick `TIMER_SPLIT_TICK_OK` marker, every queue-advance refusal marker and the
reschedule-IPI settlement marker. `printk_emit_sync` additionally writes the line directly.

### 1.12 Source comments found to disagree with the code (not inherited)

* `settle_recognized_timer`'s documentation says "no AArch64 AP arms a timer". AP-SCHED3 §C gave
  AArch64 secondaries their own timers, parked behind the idle backstop
  (`arch/aarch64/smp.rs`, `timer_distance_for_this_cpu`).
* `task_enqueue::fix_home_locked`'s documentation says "no enqueue path can pick a CPU for a task
  that already has one". This holds for Balanced plans only (§1.4).

---

## 2. Path inventory

Columns: **owner** (the scheduling owner reached), **CPU authority**, **locks** (ranks: 1
scheduler, 2 task, 3 IPC, 4 capability, 5 VM, 6 memory, 8 fault, 10 telemetry), **IRQ**
(interrupt state), **continuation** (whose saved context the CPU leaves with), **work** (the
bounded and potentially unbounded parts).

**Lock notation:**

* `a → b`: rank *a* is taken and **released** before rank *b* (sequential).
* `a(→b)`: rank *b* is taken **nested** inside *a*. This is ascending only. It is how the
  acceptance-filtered selection reads the task table under the scheduler lock.
* `a/b`: both ranks are taken, each released before the next, in an order the route determines.

**Common to every trap row:**

* Every trap row is IRQ-masked for the whole trap.
* Every trap row may spin on an unfair `SpinLockIrq`, with an unbounded wait (§6 W1). The
  scheduler locks 1L and 1G are FIFO since SCHED-LOCK-FAIR1 (§22): at most N − 1 earlier
  entrants, still no time bound.
* Every trap row may run synchronous logging (§6 W7).

| Path | Owner | CPU authority | Locks | IRQ | Continuation | Work |
|---|---|---|---|---|---|---|
| First dispatch at boot (x86_64 traced) | `enter_dispatched_user_task_if_available` under `BootExclusive` | the boot CPU, exclusive phase | none (exclusive token; published immediately before `iretq`) | masked | the first user task's initial context | bounded by boot sequence; AArch64/RISC-V equivalents not individually traced here |
| Secondary admission | `admit_ap_dispatch_split` → `SmpScheduler::admit_dispatch`; `install_ap_idle_current` | the admitting CPU's own trap/boot path | 1 | masked | none (idle) | O(1) |
| Timer, non-preempting | `settle_recognized_timer` → `scheduler_tick_split_mut` | `DispatchAuthority` | 1 | masked | interrupted task continues | O(1) + `TIMER_SPLIT_TICK_OK` log |
| Timer, preempting | `run_yield_transaction` → queue-advance drain | `DispatchAuthority`; entering incarnation captured first | 2 → 1, then drain 1(→2) | masked | outgoing saved by `capture_outgoing_user_context_split`; incoming via `DispatchMarkToken` | selection ≤ 229 candidates × rank-2 TCB scan ≤ 512 (§23.4) |
| Timer at idle boundary | `TimerIdleQueueAdvance` + drain | authority + `idle_boundary::take_parked` | 1(→2) | masked | idle has none; user return constructed | as selection |
| Yield (NR 0) | `run_yield_transaction`, Yield drain | authority | 2 → 1; drain 1(→2) | masked | as preempting timer | as selection |
| IPC send/recv blocking (D2) | `commit_blocking_send_split`, `recv_block_phase_a_split`; `d2_*_dispatch_step_mut` | authority | 2/3 sequential, then 1; drain 1(→2) | masked | caller's saved context + parked completion | endpoint/TCB scans ≤ fixed capacities |
| IPC direct call/reply (NR 6/7) | `direct_eligibility` classify → direct transaction → dispatch-debt drain (`direct_dispatch`) | authority + per-CPU dispatch lease | 2/3/4 sequential, then 1 | masked | typed, lease-bearing debt item | bounded by payload max and fixed slots |
| IPC timeouts | `run_due_ipc_timeout_work` (collect + reply/send/recv drains) | the trapping CPU | 2, 3, 1 | masked | timed-out caller's parked completion | TCB scan ≤ 512 per collection; deadline store 4 slots |
| Server death / reap / exit | `drain_server_death_post_work`, exit/terminal drains | authority | 2, 3, 4, 1 | masked | exiting task has none; replacement via token | per-object teardown; bounded by fixed tables |
| FutexWait | `try_split_futex_wait_recognized` → `futex_wait_park_exact_split` → drain | authority + per-CPU deferral cell | decision 5 → 6; compare-and-register 2 → 5 → 6 (one hold, FUTEX-WAIT-ATOMIC1); compare-and-clear 1; read-back 2; drain 1(→2) | masked | caller parked; incoming via token | O(1) + selection |
| FutexWake | `futex_wake_split_mut` → `futex_wake_key_split` | trapping CPU | 5 → 6 (key); then per waiter 2 (find, plan), 1 (reserve), 2 (claim), 1 (reserved commit) — alternating, never nested | masked | caller continues | per waiter: ≤ 512 record visits in one bucket, O(1) each, and ≤ 4 acquisitions; ≤ `count` waiters (FUTEX-FOUND1, FUTEX-WAKE-CAP1) |
| FutexWait timeout (FUTEX-TIME1; absolute `CLOCK_MONOTONIC` deadlines since FUTEX-ABS-BITSET1, §25) | `run_due_futex_timeouts` on every trap tail (x86_64/AArch64 `trap_entry.rs`, RISC-V `handle_riscv_trap_entry_shared`, idle timer traps included) and the kernel timer thread | the collecting CPU; the waiter's home CPU for the placement | 2 (bounded scan); then per due waiter 2 (plan), 1 (reserve), 2 (timeout claim, or `Expired` on a refused reservation), 1 (reserved commit) — alternating, never nested | masked | the waiter resumes with `TimedOut` from its published completion | ≤ 64 timed records examined, ≤ 1 wrap of 512 slots, ≤ 8 due waiters per pass; a cursor resumes the next pass |
| FutexCmpRequeue (NR 17) | `futex_cmp_requeue_split`: preflight → `compare_and_requeue_locked` → placement | trapping CPU (reservations and fills on each waiter's home CPU) | preflight: 2 and 1 alternately, never nested (a slot reserved per wake-portion waiter); commit: 2 → 5 → 6 held together (keys, word, comparison, both portions selected and moved: the linearization point); placement: 2 then 1 per woken waiter (claim, reserved commit), then 1 to release unused slots | masked | caller continues | preflight ≤ `wake` reservations; commit two walks of one bucket, ≤ 512 O(1) visits each, no scheduler lock; placement ≤ `wake` claim/fill pairs; ≤ 4 attempts (FUTEX-REQUEUE1, FUTEX-REQUEUE-ATOMIC1) |
| Page fault (COW/demand recovered) | COW / demand routes | authority | 2, 5, 6 | masked | faulting task resumes | one frame allocation; page-table walk |
| Page fault (terminal) | terminal route + queue advance | authority + reserved deferral | 2, 8, 1 | masked | faulting task terminated | as selection |
| Overtaken deferral | `settle_overtaken_deferral_split` | authority | 1, 2 | masked | as recorded in the deferral | O(1) |
| Remote enqueue + IPI | `commit_enqueue_locked` then `hal::notify_enqueued` | the waking CPU names the target's home | 1 (enqueue); IPI with no lock | masked | none on the target until its next scheduling point | O(1); RISC-V IPI is an SBI call (§6 W5) |
| Reschedule IPI arrival | `handle_trap_entry_shared` SGI/0xF1 arm | `idle_boundary` authenticated or not | none / drain | masked | `return_to_interrupted` unless at idle | O(1) + log |
| TLB shootdown service | vector 0xF1 / SGI / SBI handlers (VMI1/VMI2) | target CPU | none on target | masked | interrupted context | invalidate + ACK; requester waits (§6 W4) |
| Diagnostic dispatch owners | D6 (`d6_genuine_*`), witnesses (`*-witness` features) | as their routes | as routes | masked | as routes | default-off; not production |
| Arch user return | x86_64 IRET + CR3 invariant; AArch64 `eret`; RISC-V `sret` | `DispatchMarkToken` / entering incarnation | none | masked → user | the token's incarnation | O(1) + FP/SIMD load |

---

## 3. RT-P1: architectural decisions (normative defaults)

The first real-time profile is the **smallest analysable configuration**:

* static CPU assignment and cyclic partition windows;
* fixed-priority preemptive scheduling inside the active partition;
* one budget per scheduling context, consumed on one CPU.

### 3.1 CPU assignment

* **SC-CPU-1 — Placement is confined to the named CPU.** **ENFORCED** for the scheduler. A
  placement mutates only the named CPU's queue, never displaces that CPU's running task, and
  leaves other CPUs untouched. Evidence: P `sc_cpu_1`;
  `withdraw_leaves_a_tid_queued_on_another_cpu_untouched`.
* **SC-CPU-2 — No migration after OPERATIONAL.** **ENFORCED (structural, task incarnations,
  SCHED-LOCK2A §20) / SPECIFIED → RT-SCHED1 (scheduling contexts).**
  * After the initialization-to-operational transition (SC-POOL-4), every scheduling context is
    bound to exactly one CPU. No enqueue may place its thread elsewhere.
  * Structurally: a Pinned plan for a task with a home must name that home, or fail closed. It
    must not silently override the home. **Enforced** by `task_enqueue::bind_home_locked` (rank 2)
    and `task_enqueue::admit_home_locked` (rank 2 inside the committing CPU's 1L), on every
    reserve, commit and exact-current restore (§20). Evidence: P `sl2a_*`
    (`src/kernel/sched_lock2a_tests/tests.rs`).
  * The scheduling-context half (a context bound to one CPU, with budgets) remains RT-SCHED1's.
* **SC-CPU-3 — A remote wake moves nothing.** **ENFORCED (GP) / SPECIFIED → RT-SCHED1 (RT-P1).**
  * A wake from any CPU changes only readiness. It never changes the woken context's CPU and
    never manufactures budget.
  * GP: wakes target the home (P `sc_cpu_1`; S `enqueue_woken_task`, `resolve_plan_home_split`).
  * RT-P1 budget half: M `model_remote_wake_keeps_cpu_and_manufactures_no_budget`.

### 3.2 Priorities and ordering

* **SC-PRI-1 — Strict priority at selection.** **ENFORCED (GP, 3 levels).** No lower level is
  selected while a higher level holds an *acceptable* candidate. P `sc_pri_1`.
* **SC-PRI-2 — Equal priority is FIFO and deterministic.** **ENFORCED.** P `sc_pri_2`.
* **SC-PRI-3 — Quantum expiry requeues at the tail of the task's own level.** **ENFORCED (GP).**
  P `sc_pri_3`.
* **SC-PRI-4 — A wake never displaces the running task (GP).** **ENFORCED (GP).** This is the
  baseline RT-P1 changes: P `sc_pri_4`; S §1.5.
* **SC-PRI-10 — RT-P1 has 32 fixed priority levels.** **ENFORCED under the RT profile
  (RT-SCHED1A, §23.1); configuration by the kernel's deployment provisioning only.** Levels run
  0 (highest) to 31. A priority is a property of the scheduling context, fixed at configuration,
  and never changed at run time in RT-P1. There is no inheritance and no aging (§5.4).
* **SC-PRI-11 — RT-P1 equal-priority order is FIFO by readiness.** **ENFORCED under the RT
  profile (RT-SCHED1A, §23.1); the budgets that bound execution instead are SPECIFIED →
  RT-SCHED1.**
  There is no time-slicing among equals; budgets bound execution instead. M
  `model_equal_priority_order_is_deterministic_fifo`.
* **SC-PRI-12 — RT-P1 queue position rules.** **PARTIAL (RT-SCHED1A, §23.1): (a)–(d) ENFORCED
  under the RT profile; (f) ENFORCED under the RT profile with budgets (RT-SCHED1B, §24.4);
  (e) SPECIFIED → PARTITION1.**
  * M `model_preemption_yield_block_and_wake_queue_positions` checks (a) to (e).
  * (f) is checked by:
    * `model_exhausted_context_is_ineligible_despite_priority`;
    * `model_exhausted_thread_rejoins_the_tail_only_at_replenishment`;
    * `model_debt_consumed_replenishment_grants_no_position`;
    * `model_wake_while_exhausted_takes_no_position`;
    * `model_queue_membership_has_no_duplicates_or_stale_positions`.

  | Event | Queue position |
  |---|---|
  | (a) preempted by a strictly higher-priority eligible thread | **head** of its level |
  | (b) explicit Yield | **tail** of its level |
  | (c) block | removed |
  | (d) wake | **tail** of its level |
  | (e) displaced by a window boundary | keeps its position (head if it was running) for its next window |
  | (f) budget exhaustion | leaves its queue **entirely**, holding no position while exhausted. A wake of an exhausted thread gives it none either. It takes the **tail** only at a replenishment that leaves it budget (`remaining > 0`); one wholly consumed by debt gives it nothing (SC-CTX-4, SC-CTX-8) |

  *(Corrected by SCHED-CONTRACT1-CORRECTION: the delivered model appended the thread at
  exhaustion, so it kept an earlier position while ineligible. §13 records the reproduction.)*
* **SC-PRI-13 — In RT-P1, a wake is a scheduling point.** **ENFORCED under the RT profile
  (RT-SCHED1A, §23.2); a running kernel thread's next preemption point is its next
  `sched_point` (kernel threads are cooperative).**
  * A wake of a strictly higher-priority eligible thread preempts the running thread on that CPU
    at its next preemption point.
  * A remote wake MUST deliver a preempting IPI, and its arrival on a running CPU MUST reschedule
    rather than `return_to_interrupted`.

### 3.3 Partitions and windows

* **SC-PART-1 — One cyclic schedule per system.** **SPECIFIED → PARTITION1.**
  * The schedule has a major frame `M > 0` ticks and an epoch `E` fixed at the OPERATIONAL
    transition.
  * Each window is `{cpu, partition, offset, duration}`, active on `[E + kM + offset,
    E + kM + offset + duration)`. Windows are half-open.
  * Instants between windows on a CPU are **gaps**: no partition is active, and the CPU runs only
    essential kernel work and idle.
* **SC-PART-2 — The highest priority cannot run outside its partition's window.** **SPECIFIED →
  PARTITION1.** M `model_highest_priority_cannot_run_outside_its_partition_window`.
* **SC-PART-3 — Invalid schedules are rejected at configuration, never repaired.** **SPECIFIED →
  PARTITION1.** Validation rejects each of the following with a distinct error, using checked
  arithmetic throughout:
  * zero frame;
  * no windows;
  * more than `MAX_WINDOWS` = 64 windows;
  * epoch overflow;
  * unknown CPU;
  * unknown partition;
  * zero duration;
  * `offset + duration` overflow;
  * a window beyond the frame;
  * overlap on one CPU;
  * a partition on two CPUs.

  M `model_invalid_overlapping_and_overflowing_schedules_are_rejected`.
* **SC-PART-4 — In RT-P1, a partition does not span CPUs.** **SPECIFIED → PARTITION1.**
  * Every window of a partition names the same CPU. Several partitions may share a CPU through
    disjoint windows.
  * This removes, by construction, any question of one window or one budget being consumed in
    parallel on two CPUs.
  * A multi-CPU partition is a later profile and needs its own budget-concurrency rule first.
* **SC-PART-5 — Boundary semantics.** **SPECIFIED → PARTITION1.**
  * A boundary is a fixed instant. The switch happens at the first preemption point at or after
    it. The delay (boundary latency) is charged to the CPU's system allowance (SC-EXEC-5).
  * **The incoming window is not extended and the outgoing window is not stretched.** Window
    durations must therefore include the boundary latency bound (UNRESOLVED, §6 W1/W3).
* **SC-PART-6 — Boundaries advance whether or not anything runs.** **SPECIFIED → PARTITION1.** An
  idle CPU, or a partition with nothing eligible, does not delay the next window. M
  `model_window_boundaries_advance_while_the_cpu_is_idle`.
* **SC-PART-7 — Empty windows.** **SPECIFIED → PARTITION1.**
  * When the active partition has nothing eligible, the CPU idles for the rest of the window.
  * RT-P1 performs **no slack donation** to other partitions. Slack reclaiming is a later
    profile.

### 3.4 Scheduling contexts and budgets

* **SC-CTX-1 — A scheduling context is bound at configuration.** **ENFORCED under the RT profile
  with budgets (RT-SCHED1B, §24.3); the partition field SPECIFIED → PARTITION1.** Each
  context is `{cpu, partition, priority, budget B, period T, budget owner}`, with `0 < B ≤ T`.
  In RT-P1 the budget owner is the context itself, with **exactly one thread per context**; there
  are no shared contexts.
* **SC-CTX-2 — Only the context's own thread consumes its budget.** **ENFORCED to tick
  granularity (RT-SCHED1B, §24.2–24.3).** It
  consumes it only by executing on the context's CPU inside its partition's window, including the
  synchronous kernel work of its own traps (SC-EXEC-2).
* **SC-CTX-3 — An exhausted context is ineligible whatever its priority.** **ENFORCED at the next
  scheduling point (RT-SCHED1B, §24.4).** M `model_exhausted_context_is_ineligible_despite_priority`.
* **SC-CTX-4 — Periodic replenishment with conserved repayment.** **ENFORCED (RT-SCHED1B,
  §24.4); the instants are `bind + kT` until PARTITION1 fixes the epoch `E`.**
  * Replenishment happens at fixed release instants `E + kT`. Each one pays the debt it can and
    carries the rest:

    ```text
    paid      := min(B, debt)
    remaining := B − paid
    debt      := debt − paid
    ```

  * Debt is never forgiven. Budget 3 with debt 8 replenishes to (0, 5), (0, 2), then (1, 0).
  * The previous `remaining` is discarded, not added to: unused budget does **not** accumulate.
  * Sporadic servers are not part of RT-P1.
  * M:
    * `model_debt_beyond_one_replenishment_is_conserved`;
    * `model_debt_repayment_cases_and_no_budget_accumulation` (zero, below-, equal-to- and
      above-budget debt; repayment across periods with a fresh overrun between them; no
      accumulation);
    * `model_overrun_debt_is_repaid_at_replenishment`.

  *(Corrected by SCHED-CONTRACT1-CORRECTION: the delivered rule `remaining := B − debt,
  saturating`, then clearing all debt, silently forgave whatever one replenishment could not
  repay. §13.)*
* **SC-CTX-5 — Overrun.** **ENFORCED for debt, saturation and the latch (RT-SCHED1B, §24.3);
  the health-monitor report SPECIFIED → PARTITION1 (overrun is counted per context today).**
  * Execution past exhaustion is an **overrun**. It arises from tick granularity and from a
    non-preemptible kernel section that outlived the budget.
  * It is recorded as debt, repaid from the next replenishment, and **reported** as a
    health-monitor event carrying the context, the amount and the instant. M
    `model_overrun_debt_is_repaid_at_replenishment`.
  * Debt accumulation uses checked arithmetic. It **never wraps and is never forgiven**. At the
    limit it saturates at `Tick::MAX` and is **reported** as a `DebtOverflow` health event for
    that context. M `model_debt_overflow_saturates_and_is_reported`.
  * **The overflow is a latched eligibility refusal** (SCHED-OVERFLOW1). Saturation sets a
    per-context fault latch.
    * While the latch is set, the eligibility predicate refuses the context **independently of
      its `remaining` and `debt` values**. It holds no queue position (SC-CTX-8).
    * Ordinary replenishment neither repays nor credits a latched context. Its release instants
      advance, but `remaining` stays 0.
    * Wake, yield, block, window changes and other contexts' scheduling never clear or bypass
      the latch.
    * Only an explicit recovery owner may clear it, and none exists yet. Until one is specified
      (PARTITION1's health monitor), a latched context stays ineligible for good.
  * **Saturation loses the exact numeric excess.** The debt reads `Tick::MAX`, and the amount
    beyond it is unknown. The latch is what stops that loss from becoming usable budget: the
    context cannot run on the saturated value, nor on any later value of its counters.
  * The refusal does not rely on the counter horizon. In the 64-bit model, repaying a saturated
    debt needs more than 2^64 ticks of replenishment, and the model's own time overflows first.
    That incidental bound would not survive a narrower counter or a recovery path, so the
    contract states the latch explicitly.
  * M:
    * `model_overflow_latch_holds_across_scheduling_events` (reached organically);
    * `model_overflow_latch_refuses_restored_budget_constructed`;
    * `model_overflow_latch_survives_replenishment_constructed`.

    The last two set `remaining` and `debt` directly, and are labelled as constructed state
    (§15).
  * Recovery policy is configuration (PARTITION1's health monitor). It is selected per context
    and never inferred from priority.
* **SC-CTX-6 — Enforcement granularity.** **UNRESOLVED.** (RT-SCHED1B enforces to one tick of
  the global scheduler clock and measures the lateness, §24.2, §24.7.)
  * Missing fact: a time source with sub-quantum resolution, and a per-context accounting point
    at every trap entry and exit.
  * Owner: RT-SCHED1, after SC-TIME-3.
  * Until then a budget can be enforced only to tick granularity, and overrun bounds inherit §6
    W3.
* **SC-CTX-7 — Same-instant event order.** **ENFORCED per CPU for budgets (RT-SCHED1B, §24.4);
  window boundaries SPECIFIED → PARTITION1.** Events falling
  on one instant are applied in this order:
  1. charge the running contexts for the elapsed tick;
  2. advance time;
  3. apply every replenishment whose release instant has arrived, in **ascending context id**.
     Each exhausted Ready thread left with budget joins its tail in that order;
  4. on each CPU, in ascending CPU id, re-evaluate the running thread, then select. A window
     boundary displaces it to the head (SC-PRI-12e). Exhaustion removes it from the queues
     (SC-PRI-12f).

  Consequences:
  * A running thread that exhausts and is replenished at the same instant never becomes
    ineligible, and keeps running.
  * A running thread whose window ends at its replenishment instant is replenished first, then
    displaced to the head.
  * A running thread that is both outside its window and exhausted after step 3 takes **no**
    position: exhaustion overrides the head placement of (a) and (e) until a replenishment.
  * M `model_simultaneous_replenishments_rejoin_in_context_order`.
* **SC-CTX-8 — Queue membership.** **ENFORCED under the RT profile with budgets (RT-SCHED1B,
  §24.4).** At every instant:
  * every Ready thread with budget holds **exactly one** queue position;
  * every exhausted Ready thread holds **none**;
  * Running and Blocked threads hold none.

  No path — wake, block, yield, preemption, boundary, charge or replenishment — may create a
  duplicate or a stale position. M `model_queue_membership_has_no_duplicates_or_stale_positions`
  (randomized, invariant checked after every operation).

### 3.5 Separation of scheduling attributes

* **SC-SEP-1 — Five attributes, each with one job.** **Budget eligibility ENFORCED (RT-SCHED1B,
  §24.4); partition eligibility SPECIFIED → PARTITION1.**

  | Attribute | Role |
  |---|---|
  | **CPU affinity** | where the context may run |
  | **partition eligibility** | when it may run |
  | **budget eligibility** | how much it may run |
  | **priority** | the order among eligible threads only |
  | **criticality** | configuration-time input to overload and fault policy only; **never** consulted by selection |

  The dispatch predicate is `affinity ∧ partition-window ∧ budget ∧ ready`, and only then is
  priority applied. **Priority never overrides a partition boundary or an exhausted budget**
  (SC-PART-2, SC-CTX-3). M `Model::eligible`.
* **SC-SEP-2 — Eligibility attaches to the existing acceptance-filtered selection.** **ENFORCED
  (mechanism); budget eligibility ENFORCED by queue membership (RT-SCHED1B, §24.5: an exhausted
  thread is never a candidate, so there is no new filter and no second loop); the window
  predicate SPECIFIED → PARTITION1.**
  * The production selection already takes an acceptance predicate. It skips refused candidates
    in place, and it measures exhaustion as a count (P `sc_elig_1`).
  * RT-SCHED1 extends that predicate with window and budget. It must not add a second selection
    loop.

### 3.6 Bounded pools and the operational transition

* **SC-POOL-1 — Run queues are fixed-capacity, and exhaustion is explicit.** **ENFORCED.** P
  `sc_pool_1`.
* **SC-POOL-2 — RT-P1 objects come from fixed pools sized at configuration.** **Scheduling
  contexts ENFORCED (RT-SCHED1B, §24.3: 32 per CPU, `ContextPoolFull`); the rest SPECIFIED →
  PARTITION1.**
  * Scheduling contexts, partitions, windows (≤ 64), per-(CPU, partition, priority) ready queues,
    kernel worker stacks (KTHREAD1) and health records are all fixed pools.
  * Exhaustion returns a typed error and never falls back.
* **SC-POOL-3 — No run queue may be smaller than its admissible population.** **RESOLVED for the
  budgeted RT configuration (RT-SCHED1B, §24.4: at most 32 contexted threads per CPU, below one
  level's admission bound, and a parked thread's rejoin slot is held); UNRESOLVED for GP and RT
  without budgets.**
  * Missing fact: the per-CPU bound on runnable threads in an RT-P1 configuration, which is the
    configuration's thread-to-context map.
  * Today's 64-per-level ring can refuse an admissible wake (`QueueFull`) with 512 TCB slots.
  * FUTEX-WAKE-CAP1 makes the futex wake respect that refusal without losing a waiter: it
    reserves the slot before it claims, so a refused placement leaves the waiter parked rather
    than `Runnable` and unqueued. The queue is no larger; the population bound is still this
    item's to resolve.
  * FUTEX-REQUEUE1 gives broadcasts a path that does not depend on queue room: the requeue moves
    blocked waiters without placing them, and reports a capacity-limited wake portion explicitly.
    `FutexWake`'s `0` stays ambiguous (no waiter left, or the oldest one unplaceable) until this
    item is resolved.
  * Owner: RT-SCHED1, by sizing queues from the configuration or rejecting the configuration.
* **SC-POOL-4 — The INITIALIZATION → OPERATIONAL transition.** **SPECIFIED → PARTITION1.**
  * The transition is one-way. Before it, GP boot scheduling applies (BSP-first, the current
    `BootExclusive` phase and admission).
  * At the transition, all of the following happen at one instant: the schedule is validated
    (SC-PART-3); every context is bound (SC-CTX-1); every pool is allocated; the epoch `E` is
    fixed.
  * After it, no context, partition, window or pool is created or destroyed. Thread creation
    binds only to a pre-allocated context slot.

---

## 4. Execution-time ownership

* **SC-EXEC-1 — Every category of execution has an owner.** **PARTIAL (RT-SCHED1B, §24.3): every
  tick has an owner (a context, idle, or unaccounted — zero live); essential work is counted,
  not timed; SPECIFIED → PARTITION1 for the allowance.** Every
  category below has an explicit accounting rule or a reserved system allowance. **There is no
  unlimited "kernel time" exemption.**

| Category | Today (source) | RT-P1 owner |
|---|---|---|
| User execution | per-CPU quantum (`Timer`); no per-task accounting | the running context's budget |
| Synchronous kernel work in the caller's trap (syscall, fault) | inside the caller's quantum | **SC-EXEC-2**: the caller's context |
| Independent kernel workers | do not exist (§1.9) | **SC-EXEC-3**: each worker has its own context (CPU, partition or system partition, priority, budget); never unbudgeted |
| Interrupt top halves (timer, device, IPI) | run in whatever trap; uncounted | **SC-EXEC-5**: the CPU's system allowance |
| Deferred interrupt work | run inline in the trap today | **SC-EXEC-3**: the worker context bound to the device's partition |
| IPC server execution | the server runs under its own quantum | the server's own context (no donation, SC-IPC-2) |
| IPC timeout handling (`run_due_ipc_timeout_work`) | inline in the post-lock area of any trap | **SC-EXEC-5** (collection) + the woken caller's own context thereafter |
| Cleanup (server death, reap, exit teardown) | inline in the exiting or reaping trap | the requesting thread's context (SC-EXEC-2); asynchronous remainder → a worker (SC-EXEC-3) |
| Remote requests (TLB shootdown service, reschedule IPI) | inline in the target's trap; the requester waits for ACK | **SC-EXEC-5** on the target; the requester's own context for its wait |
| Essential scheduler work (tick, selection, switch, boundary) | inline | **SC-EXEC-5** |

* **SC-EXEC-2 — Synchronous kernel work is charged to the caller.** **ENFORCED to tick granularity
  (RT-SCHED1B, §24.3).**
  It is charged to the context of the thread whose trap performs it. M (`KernelWork::
  CallerSynchronous`) `model_overrun_debt_is_repaid_at_replenishment`.
* **SC-EXEC-3 — Deferrable work runs in a budgeted worker.** **ENFORCED for kernel threads
  (RT-SCHED1B, §24.3: each runs under its own budgeted or default context); deferred interrupt
  work bound to a device's partition SPECIFIED → PARTITION1.**
  Deferrable kernel work runs in an independent kernel worker under its own budgeted context. It
  is never charged to whichever thread happens to run. M (`KernelWork::Worker`)
  `model_essential_kernel_work_is_charged_and_overrun_reported`.
* **SC-EXEC-4 — Essential and deferrable work are classified by name.** **PARTIAL (RT-SCHED1B,
  §24.3: the tick and the reschedule arrival are counted per CPU by name); the full enumeration
  SPECIFIED → PARTITION1.** "Essential" means the work cannot be deferred without violating a kernel
  invariant: the interrupt acknowledgement, the scheduler's own decision, a requested
  invalidation and its ACK, a boundary switch. Everything else is deferrable. Every essential
  item is named in an enumerable list, not inferred.
* **SC-EXEC-5 — Each CPU has a reserved system allowance per major frame.** **SPECIFIED →
  PARTITION1.**
  * Essential work is charged to the allowance.
  * Work beyond the allowance is still performed (it is essential) and is recorded as a
    `SystemAllowanceOverrun` with its amount.
  * The allowance renews each frame.
  * The overrun is **not** silently absorbed: it consumes time inside whatever window is active,
    and that window is not extended.

  M `model_essential_kernel_work_is_charged_and_overrun_reported`.
* **SC-EXEC-6 — The allowance is sized from a bound.** **UNRESOLVED.**
  * Missing fact: the per-frame upper bound on essential work per CPU. That bound is the
    interrupt arrival rates × top-half WCET + shootdown requests × service WCET + scheduler-path
    WCET.
  * None of these is established (§6).
  * Owner: RT-SCHED1 (scheduler-path bounds), PARTITION1 (rate configuration), and hardware
    bring-up (device rates).

### 4.1 IPC handoff is not budget donation

* **SC-IPC-1 — A handoff satisfies the same eligibility as selection.** **ENFORCED for budgets
  (RT-SCHED1B, §24.4: an IPC wake parks an exhausted receiver); windows SPECIFIED →
  PARTITION1.**
  * A synchronous call, reply or direct handoff makes its target *ready*. It runs only if normal
    selection on the target's own CPU would choose it.
  * It may not run outside its window, with an exhausted budget, or on another CPU.
  * **Today:** delivery eligibility (`direct_eligibility`) is separate from scheduling, and every
    production handoff reaches the ordinary acceptance-filtered selection. The one
    preferred-target primitive re-installs the trapping task itself (§1.3), not a different
    target.

  M `model_ipc_handoff_cannot_bypass_eligibility_or_donate_budget`.
* **SC-IPC-2 — Budget donation is disabled.** **ENFORCED (RT-SCHED1B, §24.3: every server pays
  under its own context; nothing donates).**
  * A server executes and pays under its own context.
  * Donation stays disabled until all of the following are specified and implemented: the
    donated budget's owner, nested calls, timeouts and cancellation mid-donation, and server death
    while holding a donated budget.
* **SC-IPC-3 — Cross-partition IPC does not extend either window.** **SPECIFIED → PARTITION1.**
  The call does not extend the caller's window, and the reply does not extend the server's. A
  server preempted at its window end resumes in its next window. M
  `model_cross_partition_ipc_does_not_extend_either_window`.

### 4.2 Partition boundaries and unfinished work

* **SC-BND-1 — Boundaries never preempt the kernel today.** **ENFORCED (structurally, today).**
  The kernel is non-preemptive (§1.2) and no kernel lock is held across a return to user mode. So
  a boundary can only take effect at a trap boundary, and it can never abandon a kernel lock
  holder or an unfinished ownership transition: the post-lock drains, the per-CPU deferral cells
  and the dispatch-debt items. Each of these is settled inside its trap before the CPU returns.
  The cost is boundary latency (SC-PART-5).
* **SC-BND-2 — With kernel threads, boundaries take effect only at safe points.** **SPECIFIED →
  KTHREAD1.** Once kernel threads exist, a boundary or budget-exhaustion preemption of a kernel
  thread takes effect only at a **preemption point**. A preemption point holds:
  * no ranked lock;
  * no `PRINTK_DRAIN_LOCK`;
  * no reserved per-CPU deferral cell;
  * no open `TrapPathWindow`;
  * no pending dispatch debt.

  The bound is the longest such region (UNRESOLVED, §6).
* **SC-BND-3 — No user-level lock is shared across partitions in RT-P1.** **SPECIFIED →
  PARTITION1.** RT-P1 forbids futex words or other user-level locks in memory shared between
  partitions. A cross-partition lock holder can be suspended at its window end for up to one
  major frame, which is a bounded but large inversion. Configuration validation must reject
  shared writable regions mapped into two partitions, unless the region is declared lock-free
  by configuration.

### 4.3 Priority inversion

* **SC-INV-1 — Kernel spinlock blocking.** **UNRESOLVED.**
  * SCHED-LOCK-FAIR1 (§22) makes 1L and 1G FIFO ticket locks: a waiter has at most N − 1
    earlier entrants. Every other lock, including ranks 2 and 3 and `PRINTK_DRAIN_LOCK` nested
    inside 1L, is still the TTAS kind below, and no section length is bounded (§22.3 A3).
  * Kernel spinlocks are taken non-preemptively with IRQs masked, so in-CPU inversion is bounded
    by the holder's section.
  * Cross-CPU waiting on the TTAS `SpinLockIrq` has **no bound**: there is no fairness, so a
    waiter can lose every race.
  * Missing fact: a fair (FIFO/ticket or queue) lock, or a proof of bounded contention, plus the
    maximum critical-section length per rank.
  * Owner: RT-SCHED1.
  * **Priority inheritance does not bound this:** the waiter is not a schedulable entity while
    it spins.
* **SC-INV-2 — IPC servers run at or above their clients.** **SPECIFIED → RT-SCHED1.**
  * RT-P1 bounds client/server inversion by **configuration**, not by inheritance. A server's
    priority must be ≥ the highest priority of any client that can call it, in its partition: an
    immediate ceiling.
  * The rule is checked at the OPERATIONAL transition.
  * Inheritance alone would not bound nested calls or chains, and it is not part of RT-P1.
* **SC-INV-3 — User-level locks carry no kernel inheritance.** **SPECIFIED → RT-SCHED1.**
  * Futexes provide no priority inheritance. Within a partition, threads sharing a futex-backed
    lock must be configured at one priority or use a ceiling protocol in user space.
  * Across partitions, SC-BND-3 applies.
* **SC-INV-4 — Today the run queue is unbounded inversion.** **ENFORCED as a known property
  (GP).** A runnable High task can wait behind a running Low task for a whole quantum
  (SC-PRI-4). It waits indefinitely if declines keep postponing the preemption (§1.5). This is
  GP behaviour and is acceptable only for GP.

---

## 5. Timer contract

* **SC-TIME-1 — The scheduler tick is monotonic.** **ENFORCED.** It is incremented by exactly one
  per clock-owner timer interrupt, with `u64` wrapping arithmetic. S `Timer::tick_and_check`,
  `TickDuration::has_elapsed_since`.
* **SC-TIME-2 — There is one global time source.** **ENFORCED.** Only `CLOCK_OWNER_CPU` advances
  time. Every other CPU's interrupts count only its own quantum. Adding a CPU never multiplies
  timeout progression. S `SchedulerState::tick_on`; L AP-SCHED1 to AP-SCHED4 live witnesses.
* **SC-TIME-3 — Time is not uniform.** **UNRESOLVED.**
  * The tick period is *interval + interrupt-to-rearm latency* (§1.6), so it drifts and jitters.
    The interval constants are not calibrated against a discovered frequency.
  * Missing facts:
    * a free-running hardware counter per port, with its frequency discovered (x86_64 TSC
      invariance and frequency; AArch64 `CNTFRQ_EL0`; the RISC-V timebase from the device tree);
    * absolute-deadline re-arming from that counter.
  * Owner: RT-SCHED1.
* **SC-TIME-4 — Every CPU must see the same time.** **UNRESOLVED.** (RT-SCHED1B measures budgets
  only in the clock owner's global tick, which every CPU reads, so it does not depend on this,
  §24.2.)
  * RT-P1 windows on CPU *n* are instants of the global time. Every CPU must therefore read, or
    derive, the same time.
  * Missing fact: cross-CPU counter synchronization per port. AArch64's system counter and
    RISC-V's `time` are architecturally shared; x86_64 TSC synchronization is not established.
  * Owner: RT-SCHED1.
  * Until it is established, only `CLOCK_OWNER_CPU` time is valid. Other CPUs' boundaries must be
    signalled by the clock owner, at a cost of IPI latency.
* **SC-TIME-5 — The next hardware deadline is the earliest pending event.** **SPECIFIED →
  PARTITION1.** RT-SCHED1B keeps the periodic tick on every CPU, idle included, as its
  enforcement point (lateness ≤ one tick of the enforcing CPU, §24.2).
  * The next deadline programmed on a CPU is the earliest of:
    * the next partition boundary;
    * the running context's budget-exhaustion instant;
    * the earliest timed wake or IPC timeout owned by that CPU;
    * the next replenishment of an eligible context;
    * the next required health-monitoring instant.
  * The periodic tick is retained until RT-SCHED1. A **tickless** implementation is deferred and
    is not part of RT-P1.
* **SC-TIME-6 — Time has a unit.** **UNRESOLVED.**
  * IPC timeouts, quanta and every RT-P1 duration are in ticks today, and ticks have no fixed
    duration.
  * Missing fact: the tick-to-nanosecond conversion, after SC-TIME-3.
  * Owner: RT-SCHED1.

---

## 6. Timing audit of scheduling-critical paths

| Kind | Meaning |
|---|---|
| **S** | Structural operation-count bound from source |
| **A** | Bound requiring assumptions about another CPU or device |
| **M** | Measurement |
| **N** | Architectural or hardware timing bound not yet established |

A fixed array, a passing stress test or a lock-free algorithm is **not** by itself a WCET proof,
and nothing below is claimed as one. **No measurement was taken in this package.** QEMU timing is
not representative of silicon, and no target hardware is in the loop.

| # | Item | Where | Kind | Bound |
|---|---|---|---|---|
| W1 | `SpinLockIrq` / `SpinLock` acquisition wait | `kernel/lock.rs` | **A / N** | No structural bound: TTAS with no fairness. A bound needs a fair lock **and** every other CPU's maximum hold time. A weak-CAS spurious failure adds unbounded retries on LL/SC ports in theory. **1L and 1G** (SCHED-LOCK-FAIR1, §22): FIFO ticket lock, ≤ N − 1 earlier entrants; the hold times (A3) remain unbounded. |
| W2 | Run-queue selection (accepted) | `dispatch_next_accepted_selection` | **S** | ≤ 229 candidates (RT-SCHED1A §23.4; the earlier "3 × 64 = 192" omitted the rotation slot and kernel-thread entries — the base bound was 291). Each runs one rank-2 acquisition and a TCB linear scan ≤ 512. Operation count O(229 × 512) per selection, with IRQs masked. Time **N**. |
| W3 | Whole trap (IRQ-masked region) | every route | **N** | The sum of its route's work, W1, W7, allocations (W6) and page-table walks. No per-route bound is established. This is also the boundary latency (SC-PART-5) and the overrun bound (SC-CTX-5). |
| W4 | TLB shootdown completion | VMI1/VMI2 owners | **A** | The requester waits for generation-matched ACKs. A bound needs every target to take its IPI within its own W3. A target cannot take it while it is in a masked trap. |
| W5 | Firmware calls | RISC-V SBI `set_timer`, `send_ipi` | **N** | OpenSBI execution time is not established. |
| W6 | Frame allocation on fault/spawn paths | memory rank 6 | **S/N** | A fixed-capacity allocator. The search bound is not analysed here. |
| W7 | Synchronous logging | `yarm_log!` → `printk_flush` | **A** | Up to 128 × 192 bytes per flush, at UART rate, polled per byte, plus cross-CPU `PRINTK_DRAIN_LOCK` contention. It runs on every tick and on many refusal and settlement markers. This is the largest **known** variable term. |
| W8 | Membership table | `PriorityScheduler::membership_*` | **S** | ≤ 256 probes; the linear fallback is ≤ 229 + 1 (§23.4). |
| W9 | `RunQueues::remove_tid` (RT-SCHED1A; was `RingQueue::remove_tid`, ≤ 64 shifts) | scheduler | **S** | ≤ 97 link steps, within the entry's own level (§23.4). |
| W10 | FutexWake | `futex_wake_split_mut` | **S** | one key resolution, then per placed waiter one bucket walk (≤ 512 O(1) record visits) and four short acquisitions; ≤ `count` (≤ 512) waiters, plus at most 512 waiters taken concurrently by other owners. Each single acquisition is bounded as before. FUTEX-FOUND1, FUTEX-WAKE-CAP1. |
| W10a | FutexCmpRequeue commit | `compare_and_requeue_locked` | **S** | two walks of the source key's bucket from its head to its tail at entry (≤ 512 O(1) record visits each: a read-only selection of the wake portion against the preflight's reserved slots, then the moves; moved records are appended past that tail and never revisited), under task, VM and memory held together; no allocation, no scheduler lock. The preflight and the placement are W10's reserve/claim/fill steps, bounded by `wake`; a stale preflight is retried, at most 4 attempts in all. FUTEX-REQUEUE1, FUTEX-REQUEUE-ATOMIC1. |
| W10b | FutexWait compare-and-register | `compare_and_register_futex_waiter_locked` | **S** | one key resolution (one page-table lookup, one frame-owner lookup for a shared key), one word load, then the registration: a scan for a free waiter slot (≤ 512), and only when none is free one sweep of stale records (≤ 512) — under task, VM and memory held together; no allocation, no scheduler lock. FUTEX-FOUND1, FUTEX-WAIT-ATOMIC1. |
| W10c | FutexWait timeout collector | `collect_due_futex_timeouts_locked` + per-candidate claim | **S** | one pass: at most one wrap of the 512 slots, stopping after 64 timed records or 8 due waiters; then per due waiter the four short acquisitions of a wake (plan, reserve, claim, reserved commit). A refused reservation costs one O(bucket) rekey to the waiter's private `Expired` key and is retried by a later pass; nothing becomes `Runnable` without a reserved slot. FUTEX-TIME1. |
| W11 | IPC timeout collection | `collect_due_ipc_timeout_work` | **S** | TCB scan ≤ 512; deadline store 4 slots. |
| W12 | Retry loops in selection | queue-advance owner | **S** | None. The acceptance-filtered selection is single-pass. Contended marks are reported, not retried. |
| W13 | Timer period | per-port re-arm | **N** | Relative re-arm; drift and jitter (SC-TIME-3). |
| W14 | Idle-CPU work latency after a failed IPI | AArch64/RISC-V backstop | **S (in ticks)** | ≤ `AP_IDLE_BACKSTOP_PERIODS` = 100 quantum periods. In time: **N**. |

**SC-WCET-1 — Every claimed bound names its kind.** **SPECIFIED → all packages.** Every timing
bound claimed by RT-SCHED1, PARTITION1 or KTHREAD1 states its kind (S/A/M/N) as in the table. A
bound of kind A names its assumption and the owner that discharges it. No package may convert an
S operation count into a time bound without an N bound for the instruction sequence on named
hardware.

**SC-WCET-2 — RT-P1 removes synchronous console output from scheduling paths.** **SPECIFIED →
RT-SCHED1.** No synchronous console output on any path covered by SC-EXEC-5 or W2/W3 in RT-P1.
Diagnostics are recorded in bounded per-CPU buffers and drained by a worker (SC-EXEC-3). Today
this is violated by W7.

---

## 7. The general-purpose profile, through the same mechanisms

**SC-GP-1 — GP is a configuration of the RT-P1 mechanisms.** **ENFORCED (differential, for the
mechanisms exercised).**

GP is one partition per CPU whose single window spans the whole major frame, so it is always
active. It also has:

* three priority levels (High, Normal, Low);
* no budget limit on user execution (`Budget::Unlimited`, the GP configuration only);
* wake is not a scheduling point (SC-PRI-4);
* quantum expiry is a Yield (tail).

Kernel-work accounting (§4) still applies to GP once implemented. There is no unlimited kernel
exemption in either profile.

Evidence: P `sc_gp_1_general_purpose_model_agrees_with_production_priority_scheduler`. The model,
configured as GP, matches the production `PriorityScheduler` decision for decision. That covers 24
seeded random sequences of 3 000 operations each: wake, dispatch point, quantum expiry and block.
The test proves agreement for those operations on one CPU. It does not prove anything about
placement, IPC, time or the RT-P1 rules.

**SC-GP-2 — Profiles are deployment configurations.** **ENFORCED for selection (RT-SCHED1A,
§23: `yarm.sched_profile=rt|gp`, one domain, no profile-selected dispatcher); SPECIFIED →
PARTITION1 for windows.** GP
and RT-P1 share the production dispatch and lifecycle owners:

* one selection owner (`queue_advance_select_step_split`);
* one enqueue planner (`task_enqueue`);
* one transition owner (`task_transition`);
* one mark token.

RT-SCHED1 changes GP behaviour only by deliberate, separately qualified changes to those owners,
never by adding an alternative dispatcher selected by profile.

---

## 8. KTHREAD1 prerequisites (all three ISAs)

**SC-KT-0 — The eager user FP/SIMD policy is kept.** **ENFORCED.** The qualified user policy
(§1.10) is unchanged by KTHREAD1 unless a later package proves an alternative.

| ID | Prerequisite | x86_64 today | AArch64 today | RISC-V today | Status |
|---|---|---|---|---|---|
| SC-KT-1 | Owned kernel stack, from a bounded pool, with a guard page; distinct from user and idle stacks (idle is a diverging primitive at a per-CPU anchor, §1.7). Stacks are pre-mapped: supervisor page faults are kernel-fatal (§1.9). | `KernelExecutionContext {stack_base, stack_top, owns_stack}` exists (D6 scaffolding); `refresh_boot_tss_rsp0` | same field | same field | **PARTIAL (KTHREAD1, §18.2)**: 32 owned 16 KiB stacks reserved in `.bss`, distinct from user, trap and idle stacks; **no guard page** on any port (RISC-V kernel runs in Bare translation; x86_64 and AArch64 map the kernel with shared 2 MiB / block mappings). **ENFORCED (KTHREAD-CLOSURE1 Stage C, §18.10.3)**: each stack runs at the bottom of its own 16 MiB stride of a kernel-only window whose remainder is unmapped, on all three ports; an overflow faults in its own gap and is reported fatal by name, on a stack other than the faulting one; an image check bounds every single stack-pointer decrement inside the gap |
| SC-KT-2 | Kernel continuation saved and resumed, distinct from the user `UserRegisterContext` | `yarm_x86_switch_frame` (callee-saved, `rsp`, `rip`) | `yarm_aarch64_switch_frame` | `yarm_riscv64_switch_frame` | **ENFORCED (KTHREAD1, §18.1)**: `KSwitchContext` per ISA (callee-saved, `sp`, return address) in `src/arch/<isa>/kthread.rs`; the D6 switch frames stay dormant |
| SC-KT-3 | First entry: an explicit entry ABI (stack alignment, argument registers, return-to-exit) | `yarm_kernel_thread_switch_trampoline` (D6 proof) | not established | not established | **ENFORCED (KTHREAD1, §18.1)**: per-ISA trampoline → `yarm_kthread_first_entry(pool, slot)`, 16-byte-aligned stack, interrupts enabled before the body, return reaches `exit` |
| SC-KT-4 | Asynchronous preemption of kernel mode. Not to be enabled before SCHED-LOCK1 (SC-LOCK-8) and KERNEL-NOFP1 (SC-FP-1); both are done, and neither enables or qualifies it. | none: masked kernel | none | none; S-mode traps other than idle halt | **NOT ENABLED.** KTHREAD1 is cooperative (§18.3): interrupts on a kernel thread are serviced and return to the interrupted instruction; a reschedule is honoured at the next explicit scheduling point. Owner: unassigned |
| SC-KT-5 | Kernel FP/SIMD state. Ordinary kernel code and its linked runtime helpers use no FP/SIMD registers, so a kernel thread carries no FP/SIMD state; audited context routines are the exceptions (§8.2). | 0 in ordinary code (was 22 779 FP/SIMD-classified instructions) | 0 in ordinary code (was 2 547) | 0 | **ENFORCED by KERNEL-NOFP1** (final-image check on every artifact build) |
| SC-KT-6 | Flags and TLS: the kernel's per-CPU base and flags are restored on a kernel-to-kernel switch | not traced in this package | not traced | not traced | **ENFORCED (KTHREAD1, §18.3)**: kernel threads never migrate, so the per-CPU base is the CPU's own and never written per thread (AArch64 `TPIDR_EL1` set at boot; x86_64 `IA32_GS_BASE` set once at bring-up to the CPU's record, identity from the APIC map; RISC-V identity from `sscratch` / the stack). Flags: both sides of every switch run masked; the thread saves and restores its interrupt state around the switch |
| SC-KT-7 | Interrupt nesting and safe preemption points: preemption only at points holding none of SC-BND-2's items | no nesting | no nesting | no nesting | **ENFORCED (KTHREAD1, §18.3–§18.4)**: no nesting (hardware masks on entry); switches only at explicit points |
| SC-KT-8 | No blocking or switching while a prohibited guard is held. Today non-hosted lock-rank tracking is placeholder-only (`doc/KERNEL_LOCKING.md`). A per-CPU held-guard count must make a switch under a guard fail closed. | `SpinLockIrqGuard` is `!Send`; no run-time check | same | same | **ENFORCED for interrupt-masking guards (KTHREAD1, §18.3)**: a switch requires interrupts enabled and no `KMasked` section, else `KTHREAD_SWITCH_REFUSED`. A plain `SpinLock` held with interrupts enabled is not counted. **ENFORCED for plain `SpinLock` (KTHREAD-CLOSURE1 Stage B, §18.10.2)**: refused `plain_lock_held`, accounting failures latched as `plain_lock_accounting` |
| SC-KT-9 | Wake arbitration through the existing exact-incarnation owners and `DispatchMarkToken`; no kernel-thread-only wake path | shared owners | shared | shared | **ENFORCED with a stated deviation (KTHREAD1, §18.5)**: placement and announcement use the shared owners (enqueue under the home 1L, `notify_enqueued`); the exact incarnation is the pool generation, not `DispatchMarkToken` (a kernel thread has no TCB) |
| SC-KT-10 | Exit and stack reclamation only after execution has provably ceased: a stack-residency record, cleared only after the CPU has switched away and is no longer on that stack (by analogy with VMI2's root residency) | none | none | none | **ENFORCED (KTHREAD1, §18.2)**: `running[cpu]` cleared only after the switch away; only the dispatcher reclaims |
| SC-KT-11 | Trap classifiers accept kernel-thread-origin traps. Every "kernel mode is idle or fatal" site in §1.9 must distinguish a kernel thread from idle and from a kernel bug. | ring-0 `#GP`, supervisor `#PF`, idle-only IRQ conversion | current-EL vectors, idle take point | `!from_u` → halt | **ENFORCED (KTHREAD1, §18.4)**: kernel-thread vectors while one runs; timer and reschedule interrupts authenticated and serviced; every other kernel-thread trap fatal; idle vectors unchanged |
| SC-KT-12 | Every kernel thread has a budgeted scheduling context (SC-EXEC-3) and a home CPU (SC-CPU-2) | — | — | — | **PARTIAL**: home CPU fixed at creation (KTHREAD1); no budgeted scheduling context — **RT-SCHED1** |

---

### 8.1 Kernel FP/SIMD direction: KERNEL-NOFP1, then FP-POLICY1

* **SC-FP-1 — KERNEL-NOFP1: ordinary kernel code uses no FP/SIMD.** **ENFORCED** (KERNEL-NOFP1,
  §8.2).
  * Ordinary kernel code **and its linked runtime helpers** (compiler-generated `memcpy`,
    `memset` and similar builtins included) must not use FP/SIMD registers on any port.
  * **Audited exceptions** are the explicit architectural routines that *must* touch that state:
    * FP/SIMD initialization;
    * the user FP/SIMD save and restore of the eager policy (SC-KT-0);
    * any FP/SIMD context save and restore a later package adds.

    Each exception is an exact address range recorded next to its code and reviewed; §8.2
    lists them. A range is narrower than a symbol: it names the instructions, not the routine.
* **SC-FP-2 — Qualification inspects the final linked images.** **ENFORCED** (KERNEL-NOFP1).
  * Qualification disassembles the final linked kernel image of every port.
  * Every **decoded** instruction that reads or writes an FP/SIMD register must lie inside an
    audited exception range. The only bytes left undecoded are those of a reviewed, anchored
    exclusion (embedded data, embedded user programs, AArch64 literal pools); an annotation in
    the image cannot create one on its own (§8.2, KERNEL-NOFP1-ACCEPTANCE).
  * A blanket "zero FP/SIMD instructions anywhere" check is **wrong**: it would reject the
    required context routines. A source-level or flag-level check is **insufficient**: it would
    miss compiler-generated helpers.
  * Today's baseline for that inspection is §1.10 (22 755 / 2 429 / 0). That count was of
    register names. The checker's classification also counts x87 and implicit-state
    instructions, which gives 22 779 / 2 547 / 0 on the same base images.
* **SC-FP-3 — Scope limits of KERNEL-NOFP1.** **ENFORCED** (KERNEL-NOFP1 kept every one).
  * The current eager userspace FP/SIMD preservation and the exact continuation-owner
    authentication stay **unchanged**.
  * This contract prescribes no particular compiler flag, target feature string or
    calling-convention change. Choosing a supported mechanism, and proving it by SC-FP-2, is the
    package's job.
  * There is **no** exception-driven lazy state allocation and **no** lazy ownership switching.
* **SC-FP-4 — FP-POLICY1: static per-task FP policy, recorded separately.** **SPECIFIED →
  FP-POLICY1** (after KERNEL-NOFP1).
  * A later package may give each task a *static* FP policy and skip preservation for tasks that
    declare no FP use.
  * A task flag alone **cannot** enforce non-use and **cannot** prevent state disclosure. Before
    any preservation is skipped, FP-POLICY1 must define all of the following:
    * instruction access: the architectural trap or disable control per port that makes non-use
      enforced, not trusted;
    * violation handling: what happens to a task that uses FP/SIMD against its policy;
    * initialization: the register state a policy-enabled task starts from;
    * isolation: that no other task's FP/SIMD state is ever observable;
    * lifecycle: fork, exec, thread creation and policy change.
* **SC-FP-5 — Cost and remaining limits.** **PARTLY RESOLVED.**
  * The mechanism and the code-size and static-frame cost are measured (§8.2).
  * Execution-time cost of the integer replacements on real hardware is **unmeasured**. Only
    QEMU runs exist, and QEMU timing is not hardware timing. Owner: hardware bring-up.
  * Neither this decision nor its implementation is a WCET or certification claim.

### 8.2 KERNEL-NOFP1: what was implemented

**Build rules (from the toolchain, not copied flags).** Each kernel target takes the
configuration the toolchain ships for a soft-float kernel on that ISA:

| Port | Kernel target | Change | User target |
|---|---|---|---|
| x86_64 | `targets/x86_64-yarm-none.json` | `features` and `rustc-abi` of the built-in `x86_64-unknown-none`: `-mmx,-sse,-sse2,-sse3,-ssse3,-sse4.1,-sse4.2,-avx,-avx2,+soft-float`, `rustc-abi: softfloat`. It previously declared no features and so inherited SSE2 | unchanged (`-mmx,+sse2`) |
| AArch64 | `targets/aarch64-yarm-none.json` | `features` and ABI of the built-in `aarch64-unknown-none-softfloat`: `-neon` (kept `-lse`), `abi`/`rustc-abi: softfloat` | unchanged (`+neon`) |
| RISC-V | built-in `riscv64gc-unknown-none-elf` | **none**. The kernel never contained an FP or vector instruction. Changing the ABI to `lp64` would change the kernel's calling convention and ELF float ABI for no gain, so the rule is enforced on the final image instead | unchanged (soft-float `lp64`, FS/VS Off) |

* `core`, `alloc` and `compiler_builtins` are rebuilt for the kernel target (`-Z build-std`), so
  the linked runtime helpers follow the same configuration. This is what removed the SIMD from
  `memcpy`/`memset`-class code, not only from handwritten Rust.
* Calling conventions between kernel components are unchanged: every kernel component is built
  with the same target. Userspace is built by its own targets, and the syscall ABI is
  register-based (no FP registers cross it).
* Toolchain: `rustc 1.101.0-nightly (32dba69d6 2026-10-09)`, LLVM 23.1.3. No toolchain change.
* The toolchain reports one *future-incompatibility* note in `core` for these targets (its NEON
  and SSE intrinsics enable features the soft-float ABI forbids). The built-in
  `x86_64-unknown-none` and `aarch64-unknown-none-softfloat` targets produce the same note when
  `core` is built from source. It is inherited, not introduced, and those intrinsics are never
  linked (the image check proves it).

**Audited exceptions.** Each is an exact range in the source, two local labels around the
instructions, recorded in the image's non-loaded `.yarm_nofp_map` section (never part of a loaded
segment). The checker holds, per kind, the exact ordered FP/control instructions the range may
contain, a size bound, and the instance count. On AArch64 the assembler accepts FP/SIMD only
inside these ranges (`.arch_extension fp/simd` … `nofp/nosimd`), so an FP/SIMD instruction anywhere
else fails to build.

| Kind | Instances | Exact FP/control instructions | Purpose |
|---|---|---|---|
| `X86_TRAP_ENTRY_CAPTURE` | 2 (common trap entry, `syscall` entry) | `fxsave64 [rsp]`, `fninit`, `ldmxcsr [YARM_X86_KERNEL_MXCSR]` | capture the interrupted x87/SSE state before any kernel instruction; install the kernel's own control environment |
| `X86_TRAP_ENTRY_RESTORE` | 2 | `fxrstor64 [rsp]` | restore after the last kernel instruction |
| `X86_FIRST_ENTRY_RESTORE` | 1 | `fxrstor64 [YARM_X86_INITIAL_FXSAVE]` | first ring-3 entry gets the architectural initial image |
| `X86_RESUME_RESTORE` | 1 | `fxrstor64 [rsi]` | saved-frame resume installs the task's own home |
| `X86_SWITCH_SAVE` / `X86_SWITCH_RESTORE` | 1 / 1 | `fxsave [rdi+64]` / `fxrstor [rsi+64]` | existing kernel switch-frame state (kept, not removed) |
| `X86_SWITCH_FRAME_INIT` | 1 | `fninit`, `fxsave [reg]` | seed a new switch frame's area from the reset state |
| `X86_KERNEL_FP_ENV_INIT` | 1 | `fninit`, `ldmxcsr [YARM_X86_KERNEL_MXCSR]` | per-CPU kernel control environment |
| `X86_CR0_WRITE` / `X86_CR4_WRITE` | 4 / 4 | `mov crN, reg` | boot, AP trampoline (16/32-bit), AP CR4 sync, per-CPU FP control (EM/TS/MP/NE, OSFXSR/OSXMMEXCPT) |
| `A64_VECTOR_CAPTURE` | 1 | `stp q0..q31` (16), `mrs fpcr`, `mrs fpsr`, `msr fpcr, xzr` | capture before the first `bl`; kernel FPCR |
| `A64_VECTOR_RESTORE` | 1 | `ldp q0..q31` (16), `msr fpcr`, `msr fpsr` | restore after the last `bl` |
| `A64_FIRST_ENTRY_INIT` | 1 | `movi v0..v31, #0` (32), `msr fpcr, xzr`, `msr fpsr, xzr` | first EL0 entry: architectural zero state |
| `A64_SWITCH_SAVE` / `A64_SWITCH_RESTORE` | 1 / 1 | `stp`/`ldp q8..q15` (4 each) | existing kernel switch-frame state (kept) |
| `A64_CPACR_WRITE` | 3 | `msr cpacr_el1, xN` | FPEN so the vector prologue may capture user state (BSP, secondaries, Rust helper) |
| `A64_CPTR_EL2_WRITE` | 1 | `msr cptr_el2, xzr` | EL2 boot: FP accesses not trapped to EL2 |
| `X86_CTX1_ENV_PROBE`, `A64_CTX1_ENV_PROBE` | 1 each, `context1-witness` only | `stmxcsr`, `fnstcw` / `mrs fpcr` | the CONTEXT1 witness reads the kernel's FP environment |
| `X86_CTX1_CLOBBER`, `A64_CTX1_CLOBBER` | 1 each, `context1-clobber` only | `fxrstor64 [reg]` / `ldp q0..q31`, `msr fpcr`, `msr fpsr` | the CONTEXT1 witness's deliberate interference |

RISC-V has **no** exception: any FP or vector instruction anywhere in its kernel fails.

**Decoded and excluded bytes.** Every byte of every executable section is either decoded or
excluded, and the accounting line proves the two add up. The map records which ranges are not
ordinary 64-bit/native code, but a record only *names* a candidate range; the checker accepts it
only against its own reviewed inventory (KERNEL-NOFP1-ACCEPTANCE, below):

* **Decoded in another mode** (never excluded): x86 `.text.boot32` as 32-bit code; the AP
  trampoline's real-mode part as 16-bit code and its protected-mode part as 32-bit code.
* **Excluded as data:** the AP trampoline's GDTR/GDT image and its handoff block (x86 only), and
  AArch64 literal-pool words.
* **Excluded as embedded user programs:** the witness programs in the kernel's text (`smp1`,
  `apsched`, `overtaken`, `vmi2` on x86; `smp2`, `apsched`, `overtaken` on AArch64; `smp3`,
  `apsched`, `sr_replace`, `vmi` on RISC-V). The kernel copies them into user address spaces and
  never executes them; they may use FP/SIMD as user code, which is not banned.
* Everything else is decoded as native code.

**The check** (`scripts/check-kernel-nofp.py`, run by `scripts/check-kernel-nofp.sh`):

* It reads the ELF that boots. For AArch64 and RISC-V it also proves that the raw image QEMU
  loads equals that ELF's loadable bytes.
* It decodes every executable byte **that no authenticated exclusion covers**, in its mode, zero
  blocks included: GNU objdump for x86, LLVM objdump for AArch64 and RISC-V, with F/D/V/Zfh
  decoding enabled. The instructions must tile each decoded range exactly.
* A data directive the disassembler prints inside decoded code is accepted only as an AArch64
  literal-pool word: inside a `$d` mapping span **and** covered by the target of a PC-relative
  literal load in decoded code. On x86 and RISC-V it is a failure. Data sections inside
  executable segments (`.rodata`) are reported, not decoded.
* Classification covers:
  * FP/SIMD/vector register operands;
  * x87/FP/vector mnemonics;
  * implicit-state instructions (`fxsave`, `ldmxcsr`, `xsave*`, `emms`, `vzeroupper`, …);
  * FP control state (MXCSR, FCW, FPCR/FPSR, `fcsr`/`frm`/`fflags`, vector CSRs);
  * FP-enable writes (CR0, CR4, XCR0, `clts`, `lmsw`; CPACR_EL1/CPTR_ELx).
* An undecodable byte, a gap, an unknown record, a missing disassembler, an output line or
  prefix it cannot interpret, a wrong instance count or an instruction outside its exception's
  exact list is a **failure**, never a pass.
* Every failure carries an obligation code (`NOFP-ORDINARY`, `NOFP-DECODE`, `NOFP-DATA`,
  `NOFP-EXCL-*`, `NOFP-EXCEPTION`, `NOFP-INVENTORY`, `NOFP-METADATA`, `NOFP-BOOT-IMAGE`). The
  result line lists them and binds the verdict to the image SHA-256, the features, the toolchain
  and the disassembler.
* It runs at the end of all three QEMU artifact builds (`common_verify_kernel_nofp`), which fail
  closed. `tests/kernel_nofp_scope.rs` pins the target configuration, the build gate, the
  agreement between recorded kinds and the policy, the agreement between recorded regions and
  the exclusion inventory, and the AArch64 brackets. `tests/kernel_nofp_cli.rs` runs the
  checker's CLI on 80 synthetic images (KERNEL-NOFP1-ACCEPTANCE).

**What is unchanged:**

* the eager user FP/SIMD capture before compiled code and restore after it;
* the kernel's own control environment (x87 reset, MXCSR `0x1F80`, FPCR 0);
* exact continuation-owner authentication;
* first entry, fork, thread creation, TLS, exit and slot-reuse behaviour;
* flags and general-register preservation;
* the switch-frame FP areas;
* user instruction sets and the syscall ABI.

There is no `USES_FP` optimisation, no conditional save, no lazy ownership and no first-use
allocation; those belong to FP-POLICY1 and KTHREAD1.

**Cost (default kernels, base `91030225` against the candidate; static, from the images).**

| Port | `.text` | `.rodata` | FP/SIMD in ordinary code | static frames |
|---|---|---|---|---|
| x86_64 | 1 317 130 → 1 220 790 B (−7.3%) | −0.4% | 22 779 → 0 | largest frame unchanged (262 744 B, `remove_asid_root`); sum over the 928 functions in both builds 818 283 → 755 465 B |
| AArch64 | 905 296 → 885 740 B (−2.2%) | −0.3% | 2 547 → 0 | largest 5 388 416 → 5 388 352 B (`init_state_into`); sum over 894 shared functions 6 204 282 → 6 193 198 B |
| RISC-V | identical | identical | 0 → 0 | identical (the booted binary is byte-identical) |

* Witness variants move by the same proportions: x86 `.text` −6.5% to −8.0%, AArch64 −2.1% to
  −2.7%.
* Frame sizes are per-function maxima from `-Z emit-stack-sizes`. Individual functions moved
  both ways, by up to about 8 KiB, because inlining changed. No call-chain worst case is computed,
  and the kernel has no runtime stack-watermark instrumentation. A smaller sum is therefore **not**
  a stack-bound claim.
* Removing compiler SIMD makes bulk copies use integer code; nothing here shows that is faster or
  slower on hardware.

**Qualification.**

* Final commit `13cf33f0` (tree `9dc5adaf`), against base `91030225`. The full record, with every
  failure kept, is in `doc/KERNEL_UNLOCKING.md` §0.8.
* 20/20 kernel variants pass the image check, and 29 negative controls fail as intended.
* Six strict CONTEXT1 boots pass, three on x86_64 and three on AArch64.
* Strict cores pass on all three ports, and the production AP-scheduling witnesses pass on all
  three.
* The IRQ, SMP/lock, overtaken-return, IPC, shared-region, VMI/COW and lifecycle regressions
  pass.
* Two x86 strict-core runs failed on a grader assumption (a fixed reply-record generation). They
  were repaired and rerun on the final commit.

**KERNEL-NOFP1-ACCEPTANCE: two false passes closed.** Run unmodified through its real CLI on
synthetic ELF images that carry the whole legitimate exception inventory, the delivered checker
(`fec063af`) passed two images it should have rejected: bytes `49 db e3` in ordinary code, which
GNU objdump 2.42 prints as `rex.WB fninit` (its prefix list held only single-letter REX forms),
and an ordinary `fninit` covered by a newly added `DATA arbitrary` map record (any `DATA` record
was accepted on its word). These are verifier defects shown on synthetic images, not defects
found in the delivered kernels: every qualified kernel image also passes the repaired checker.
The repairs:

* **x86 prefixes** are parsed with the decoder's own closed prefix grammar, taken from GNU objdump
  2.42 / libopcodes, per decoding mode: all 16 REX spellings, `{rex2 0xNN}`, `data16`/`data32`,
  `addr16`/`addr32`, segment overrides, `lock`, `rep`/`repz`/`repnz`, `xacquire`/`xrelease`,
  `bnd`, `notrack`, `{vex}`/`{vex3}`/`{evex}`, in any combination, and branch-hint suffixes.
  Classification reaches the instruction after them. Anything else in prefix position, a token
  after the operands, a malformed mnemonic or operand list, or an output line that is neither
  an instruction nor a known header fails as `inspection incomplete`.
* **Exclusions are authenticated.** The checker holds a closed, reviewed inventory keyed by the
  exact record name. Each entry fixes the decoding mode, its purpose, the owning source, the
  output section, and its **anchors**: the symbols or section bounds the owner defines. For a
  user program these are the copy-out symbols the kernel itself uses (`yarm_vmi2_start` …), and
  multi-segment programs must tile exactly. Each entry also fixes the cargo feature that compiles
  it, read through Cargo.toml's feature graph, whether the linker may eliminate it, and its boot
  mode. 32-bit boot code must be identity-loaded below 4 GiB. Trampoline parts must lie inside
  the one-page real-mode blob.
  * A record is refused, and then excludes **nothing**, when its name is unknown, its bounds
    differ from its anchors (shifted, enlarged), or an anchor is missing or defined twice.
  * It is also refused when it is duplicated, present without its feature, missing although its
    feature compiles it, or linker-eliminated while its anchors are still linked (or when it is
    never eliminable).
  * It is also refused when a sized kernel function or object, or an unlisted entry point, lies
    inside it, or when it contradicts its architecture or boot mode.
  * An exception record that overlaps excluded data or a user program is a conflict.
  * The anchors are structural (named symbols and section bounds), never whole-image hashes or
    symbol-prefix rules.
* **Disassembler data directives** are justified as above (literal-pool words only), so an
  undecodable or hand-encoded instruction cannot turn itself into data.
* **Metadata** is checked: the ELF machine must match the port, every feature named must exist
  in Cargo.toml, and a malformed map table (unknown word, truncated record, malformed name,
  trailing bytes) fails.

Qualified on `870d9126` (record in doc/KERNEL_UNLOCKING.md §0.8). The fresh default kernels and
all 24 checked variants pass, and they are byte-identical to the KERNEL-NOFP1 images where one
exists. No production byte changed.

What this establishes is exact. For the decoded bytes, the disassembler's linear decoding has no
FP/SIMD or FP-enable instruction outside an audited exception. The undecoded bytes are exactly the
reviewed inventory's anchored ranges and the justified literal-pool words. It is **not** a proof
of control-flow safety: nothing shows that execution never jumps into an excluded range or into
the middle of a decoded instruction. It is **not** a proof that the disassembler decodes what the
CPU executes.

**Remaining limits (OPEN):**

* **CLOSED by BUILD-GATES1 — the AArch64 core grader's fresh-record assumption.** The grader reads
  the reply record's index and generation from the production records and binds them to the one
  request route, like the x86 check. A labeled live witness exercises reuse (doc/KERNEL_UNLOCKING.md,
  BUILD-GATES1).
* **CLOSED by BUILD-GATES1 — smoke build paths outside automatic enforcement.** Every kernel any
  QEMU path boots is published through one path that runs the no-FP check on the final bytes and
  records provenance. Every launcher refuses, before QEMU, a kernel or initramfs without a
  matching record and a passed check.
* **OPEN — the RPi5 bring-up targets (`aarch64-rpi5-*`) keep `+neon`.** Hardware work is outside
  this package; their asm carries the same bracketing.
* None of the above, and nothing in KERNEL-NOFP1 or its acceptance, is a qualification for
  future kernel-mode preemption: that stays gated by SCHED-LOCK1 and KTHREAD1 (SC-KT-4).
* RISC-V enforcement is by the image only (hard-float target, kept for ABI stability). Its
  `sstatus` writes are not classified, because FS/VS share the register with SIE; with no FP
  instruction present, FS has nothing to enable.
* The checker trusts the system disassemblers (binutils 2.42, LLVM 18) to decode correctly. Its
  self-test, CLI fixtures and negative controls exercise them, but do not prove them. The CLI
  fixture test needs both disassemblers, as the artifact builds do; a missing one fails it.

## 9. Evidence index

| Test | Kind | Requirement |
|---|---|---|
| `production::sc_pri_1_strict_priority_order_high_normal_low` | P | SC-PRI-1 |
| `production::sc_pri_2_equal_priority_is_fifo_and_deterministic` | P | SC-PRI-2 |
| `production::sc_pri_3_quantum_preemption_requeues_at_tail_of_own_priority` | P | SC-PRI-3 |
| `production::sc_pri_4_wake_appends_at_tail_and_never_displaces_running_task` | P | SC-PRI-4, SC-INV-4 |
| `production::sc_cpu_1_enqueue_is_confined_to_the_named_cpu` | P | SC-CPU-1, SC-CPU-3 (GP) |
| `production::sc_pool_1_run_queue_exhaustion_is_explicit_and_atomic` | P | SC-POOL-1 |
| `production::sc_elig_1_acceptance_filter_skips_ineligible_highest_in_place` | P | SC-SEP-2 (mechanism) |
| `sc_gp_1_general_purpose_model_agrees_with_production_priority_scheduler` | P (differential) | SC-GP-1 |
| `model::model_*` (11 SCHED-CONTRACT1 tests) | M | SC-PART-2/3/6, SC-CTX-3/5, SC-PRI-11/12, SC-IPC-1/2/3, SC-CPU-3, SC-EXEC-2/3/5 |
| `model::model_debt_beyond_one_replenishment_is_conserved` | M | SC-CTX-4 |
| `model::model_debt_repayment_cases_and_no_budget_accumulation` | M | SC-CTX-4 |
| `model::model_debt_overflow_saturates_and_is_reported` | M | SC-CTX-5 |
| `model::model_overflow_latch_holds_across_scheduling_events` | M | SC-CTX-5 latch: organic overflow, then wake, replenishment, yield, block and window changes |
| `model::model_overflow_latch_refuses_restored_budget_constructed` | M (constructed state) | SC-CTX-5 latch: refusal independent of `remaining`/`debt` |
| `model::model_overflow_latch_survives_replenishment_constructed` | M (constructed state) | SC-CTX-5 latch: replenishment neither repays nor credits |
| `model::model_exhausted_thread_rejoins_the_tail_only_at_replenishment` | M | SC-PRI-12f |
| `model::model_debt_consumed_replenishment_grants_no_position` | M | SC-PRI-12f, SC-CTX-4, SC-CTX-8 |
| `model::model_wake_while_exhausted_takes_no_position` | M | SC-PRI-12c/d/f, SC-CTX-8 |
| `model::model_simultaneous_replenishments_rejoin_in_context_order` | M | SC-CTX-7 |
| `model::model_queue_membership_has_no_duplicates_or_stale_positions` | M | SC-CTX-8 |
| `scripts/check-kernel-nofp.py` on every artifact build (all three ports, default and witness variants) | S (final image) | SC-FP-1, SC-FP-2, SC-KT-5 |
| `kernel_nofp_scope::*` (6 tests) | S (source guard) | SC-FP-1/3 configuration, gate, exception inventory |
| `model::every_mutation_is_killed_by_its_targeted_check` | M (mutation) | the model predicates above, now including `ForgiveDebtAtReplenish`, `QueueOnExhaustion`, `WrappingDebt` and `IgnoreOverflowLatch` |

**Mutation checks (§5 of the package brief).**

* **Model.** Eleven model mutations are killed in-test by their targeted checks.
* **Production.** Seven source mutations of `src/kernel/scheduler.rs` were applied one at a time
  and recorded in this package's qualification record (`doc/KERNEL_UNLOCKING.md` §0.8). Each
  breaks one enforced predicate:
  * reversed priority order;
  * LIFO ring;
  * a quantum preemption that keeps `current`;
  * a wake that preempts;
  * enqueue on the wrong CPU;
  * no `QueueFull`;
  * an acceptance filter that drops refused entries.

  Each must be killed by its targeted `production` test.

---

## 10. Handoff

| Requirement | Current owner | Missing mechanism | Evidence needed | Package |
|---|---|---|---|---|
| SC-CPU-2 no migration | `task_enqueue` planners and 1L owners (SCHED-LOCK2A, §20) | — for task incarnations (enforced); the scheduling-context binding | P: `sl2a_*` (done); scheduling-context binding | RT-SCHED1 |
| SC-PRI-10/11/12/13 | RT-SCHED1A (§23): 32 levels, head-on-priority-preemption, wake as scheduling point, preempting remote IPI, under the RT profile; (f) exhaustion by RT-SCHED1B (§24) | SC-PRI-12 (e) windows | P `rt1a_*`, `rt1b_*` and L the RT witness on three ports (done, §23.7, §24.7); (e) with its owner | PARTITION1 |
| SC-PART-1…7 | none | schedule, epoch, window evaluation, boundary switch | P + L (boundary instants, idle advance) | PARTITION1 |
| SC-CTX-1…5, 7, 8 | **RT-SCHED1B (§24)**: per-CPU contexts, conserved-debt replenishment, overrun debt and latch, same-instant order, parking | the health-monitor overrun report; the system epoch; partition fields | P `rt1b_*` + L the witness phases E/F (done, §24.7) | PARTITION1 |
| SC-CTX-6, SC-TIME-3/4/6 | per-port relative re-arm | calibrated counter, absolute deadlines, cross-CPU time, tick unit | M (measurement) on named hardware + S | RT-SCHED1 |
| SC-TIME-5 | periodic tick (RT-SCHED1B enforces at it, §24.2) | earliest-deadline programming | P + L | PARTITION1 |
| SC-SEP-1/2 | acceptance-filtered selection; budget eligibility by membership (RT-SCHED1B) | window in the existing predicate | P | PARTITION1 |
| SC-POOL-2/3/4 | fixed arrays; `BootExclusive` phase; 32 contexts per CPU and the budgeted capacity argument (RT-SCHED1B) | partition pools, GP queue sizing, OPERATIONAL transition | P | PARTITION1 / RT-SCHED1 (GP SC-POOL-3) |
| SC-EXEC-1…6 | contexts charge user, trap and kernel-thread time; essential work counted (RT-SCHED1B) | system allowance, its overrun events, the essential-work time | P + N bounds | PARTITION1 |
| SC-IPC-1/2/3 | ordinary selection; exhausted receivers parked; no donation (RT-SCHED1B) | windows | P | PARTITION1 |
| SC-KT-2, 3, 6, 7, 9, 10, 11 | **done** (KTHREAD1, §18) | — | P + L on three ports, §18.7 | — |
| SC-KT-1 guard page | **closed by KTHREAD-CLOSURE1 Stage C (§18.10.3)** | — | — | — |
| SC-KT-4 | cooperative kernel threads (§18.3) | asynchronous kernel preemption | P + L on three ports | unassigned |
| SC-KT-8 plain `SpinLock` | **closed by KTHREAD-CLOSURE1 Stage B (§18.10.2)** | — | — | — |
| SC-KT-12, SC-EXEC-3, SC-BND-2 | kernel threads with a home CPU (KTHREAD1); budgeted contexts settled at `sched_point` (RT-SCHED1B, §24.4) | boundary preemption at safe points | P + L | PARTITION1 |
| SC-BND-3, SC-INV-2/3 | none | configuration validation (shared regions, ceilings) | P | PARTITION1 / RT-SCHED1 |
| SC-INV-1, W1 | TTAS `SpinLockIrq` | fair lock or bounded-contention proof; per-rank section bounds | S + N | RT-SCHED1 |
| SC-WCET-1/2, W3/W7 | synchronous logging, unbounded routes | per-route bounds, buffered diagnostics | S + N | RT-SCHED1 |
| SC-FP-1…3, SC-KT-5 | **done** (KERNEL-NOFP1, §8.2) | — | final-image check on every artifact build | — |
| SC-FP-5 | QEMU only | execution cost on hardware | N | hardware bring-up |
| SC-FP-4 | none | static per-task FP policy with enforced non-use | P + L | FP-POLICY1 |
| SC-LOCK-1, SC-LOCK-3…7 (§12) | **done** (SCHED-LOCK1, §16–§17): per-CPU 1L, admission 1G, atomic clock / bitmaps / mirrors | — | P + L + S, §17 | — |
| SC-LOCK-2 (§12) | **partial**: lock order excludes the scheduler-lock cycles; FIFO admission with A1, A2, A4 (SCHED-LOCK-FAIR1, §22) | section bounds (A3): nested rank-2/3 and printk waits; time on hardware | S + N | RT-SCHED1 |
| SC-INV-1, W1 for 1L / 1G | **FIFO ticket lock** (SCHED-LOCK-FAIR1, §22): ≤ N − 1 earlier entrants | per-section bounds (A3) | S + N | RT-SCHED1 |

**Not started and not part of this contract:** VFS work and hardware bring-up remain on the
roadmap in `doc/KERNEL_UNLOCKING.md` §0.8. Hardware bring-up is the prerequisite for every **N**
bound above.

---

## 11. Standards scope

* **No normative standard text was consulted for this package.** No edition of ISO 26262,
  DO-178C or ARINC 653 is cited as consulted, because none was available in the environment the
  contract was derived in. The editions of record are therefore **not established here**.
* **This contract makes no conformance claim and no compliance claim.** It also makes no claim
  that any requirement here satisfies, maps to, or is derived from a clause of those standards.
* **Terms are local.** "Partition", "window", "major frame", "criticality" and "health monitor"
  are defined by this document alone, in the generic architectural sense its requirements give
  them.
* **Intent, not conformance.** The architecture — static CPU assignment, cyclic windows,
  fixed-priority scheduling inside a window, budgeted contexts and explicit accounting — is the
  *intent* the owner stated. Whether it can support a future conformance argument is a separate
  assessment.
* **Who could close this.** Only an assessor working from the normative editions could make that
  assessment, and they would record those editions. Owner: unassigned (project owner).

---

## 12. SCHED-LOCK1: the scheduler domain lock — DONE

**The problem, from source (§1.1, §1.2), as it stood before SCHED-LOCK1.**

* The per-CPU run queues, current slots and quanta all live inside ONE rank-1 scheduler domain
  lock (`SchedulerState` behind `with_scheduler_split_mut`).
* So unrelated CPUs serialise enqueue, selection, blocking and timer bookkeeping on one critical
  section, every one of them with interrupts masked.
* That lock is a TTAS `SpinLockIrq` with no fairness (§6 W1).
* This is a **different lock** from the retired broad `KernelState` lock, whose production
  census is 0. Retiring the broad lock did not make the scheduler CPU-local.

**SCHED-LOCK1 is DONE** (design record §16, implementation and evidence §17, qualification
record `doc/KERNEL_UNLOCKING.md` §0.8). The requirements and their status:

* **SC-LOCK-1 — CPU-local scheduling state has explicit local ownership.** **ENFORCED**
  (SCHED-LOCK1: one rank-1L lock per CPU, §16.2, §17.1). Each CPU's runnable queues, current slot and quantum belong to that CPU. Another
  CPU's scheduling operation does not enter that CPU's critical section, except through SC-LOCK-3.
* **SC-LOCK-2 — Local exclusion is bounded.** **PARTIAL (corrected by SCHED-LOCK1-ACCEPTANCE,
  §17.3).** The lock order excludes cycles among the scheduler locks and between them and
  shootdown waits. SCHED-LOCK-FAIR1 (§22) makes the 1L/1G wait FIFO: a waiter has at most
  N − 1 earlier entrants and, under A1, A2 and A4 (§22.3), is served once each of their sections
  completes. Sections can still wait on the TTAS task-table, IPC and printk locks, so section
  completion (A3) and any time bound are not established (RT-SCHED1). The exclusion that
  protects CPU-local state has a stated progress argument and a bound in the §6 kinds. A local
  lock is acceptable only with that argument. An owner-consumed queue is acceptable only with
  that argument. **"Lock-free" is not mandated and is not by itself an argument.**
* **SC-LOCK-3 — There is an explicit cross-CPU wake protocol.** **ENFORCED** (§16.4, §17.2). A
  remote wake publishes to the target CPU by a defined protocol, which must specify:
  * the remote-queue capacity, and the behaviour when it is full — never silent loss;
  * publication ordering against the reschedule IPI;
  * cancellation: a wake for an incarnation that died or was already woken;
  * lost-wakeup prevention, including the target entering idle concurrently with publication.
* **SC-LOCK-4 — Existing guarantees are preserved.** **ENFORCED** (§16.6, §17.4). The
  decomposition preserves:
  * exact task-incarnation authentication (`{tid, asid}` and generations);
  * queue membership (one place per runnable incarnation, SC-CTX-8 for RT-P1);
  * wake arbitration (exactly one waker wins);
  * `DispatchAuthority` and `DispatchMarkToken`;
  * the ascending lock order.
* **SC-LOCK-5 — Global coordination is separated from local dispatch.** **ENFORCED** (§16.2:
  1G, the atomic clock and bitmaps; the ambient `current_cpu` removed). Genuinely global state is owned separately from per-CPU dispatch and is never
  taken on a CPU's ordinary dispatch path. That state includes the clock owner's tick
  (SC-TIME-2), topology, admission (wake-only and balance-excluded sets), balanced placement and
  the ambient `current_cpu`.
* **SC-LOCK-6 — Remaining shared dependencies are inventoried.** **ENFORCED** (§16.7, §17.3).
  Splitting this one lock does not make scheduling bounded. The package inventories every shared
  dependency left on a dispatch path, and claims nothing about the whole scheduler's bound. The
  known ones are:
  * the rank-2 task table read by the acceptance filter (§6 W2);
  * `PRINTK_DRAIN_LOCK` (W7);
  * the IPC and timeout domains;
  * TLB shootdown waits (W4).
* **SC-LOCK-7 — The legacy restrictions are reconciled explicitly.** **ENFORCED** (§17.5): the
  D6 bullet, the guard and the rank table were revised in SCHED-LOCK1 itself, as recorded there.
  These restrict per-CPU scheduler lock types today:
  * `doc/AI_AGENT_RULES.md` §14.4, the D6 bullet: "no per-CPU scheduler lock types until the
    x86_64 SMP trampoline split lands and D2/D3 are smoke-stable";
  * `doc/KERNEL_UNLOCKING.md` §7.1 and §8, which restate that gate;
  * the source guard `src/kernel/syscall.rs` `stage106_d6_audit_no_per_cpu_scheduler_locking_started`,
    which rejects per-CPU scheduler lock type names in `runtime.rs` and `scheduler.rs`.

  The rank table in `doc/KERNEL_LOCKING.md` has a single rank-1 scheduler domain, while its
  "Stage 4" plans per-CPU lock domains.

  SCHED-LOCK1 must revise those rules, the guard and the rank table **explicitly**, in the same
  change and with stated justification. It must not route around them. This contract does not
  relax any of them. (Done by SCHED-LOCK1, which the brief explicitly authorized; §17.5.)
* **SC-LOCK-8 — Ordering in the roadmap.** **SPECIFIED** (unchanged; SCHED-LOCK1 now precedes
  KTHREAD1 and RT-SCHED1, neither of which is started).
  * SCHED-LOCK1 is scheduled **before** preemptible kernel threads are enabled, and **before** any
    claim of bounded RT scheduling latency.
  * Basic kernel-context preparation (KTHREAD1's stacks, entry ABI and cooperative switch) may
    proceed separately. It must not enable preemption that SCHED-LOCK1's exclusion rules would
    make unsafe.
* **SC-LOCK-9 — No lock is split before SCHED-LOCK1.** **DISCHARGED.** It held until SCHED-LOCK1
  (SCHED-CONTRACT1 and its correction changed no lock). SCHED-LOCK1 is the split, and it replaced
  the legacy guard with checks for the new ownership rules (§17.5).

---

## 13. Correction record: SCHED-CONTRACT1-CORRECTION

The delivered SCHED-CONTRACT1 model had two defects. Both were **reproduced by executed
regressions against the unmodified model** before either was fixed. The model at `e41b3be9` was
unchanged for that run, except for a read-only membership observer, plain helpers and an inert
report field; 0 lines were removed. All eight new regressions failed, and all 20 earlier tests
passed:

| Defect | Regression | Failure on the unmodified model |
|---|---|---|
| A — debt forgiven | `model_debt_beyond_one_replenishment_is_conserved` | `(remaining, debt) = (0, 0)` at t=10, want `(0, 5)` |
| A | `model_debt_repayment_cases_and_no_budget_accumulation` | debt 4: got `(0, 0)`, want `(0, 1)` |
| A (overflow) | `model_debt_overflow_saturates_and_is_reported` | `attempt to add with overflow` (would wrap in a release build) |
| B — exhausted thread kept its place | `model_exhausted_thread_rejoins_the_tail_only_at_replenishment` | after B blocks, A ran; C, ready before A's replenishment, must run first |
| B | `model_simultaneous_replenishments_rejoin_in_context_order` | order `[2, 1, 0]`, want `[2, 0, 1]` |
| B | `model_wake_while_exhausted_takes_no_position` | an exhausted Ready thread holds 1 queue position |
| B | `model_debt_consumed_replenishment_grants_no_position` | an exhausted Ready thread holds 1 queue position |
| B | `model_queue_membership_has_no_duplicates_or_stale_positions` | seed 1 step 14: an exhausted Ready thread holds a position |

**The repairs.**

* **A — conserved repayment.** SC-CTX-4 (`paid = min(B, debt)`) and SC-CTX-5 (checked
  accumulation, saturating with a report).
* **B — exhausted threads hold no queue position.** An exhausted Ready thread sits in an exhausted
  set with no position. It joins the tail only at a replenishment that leaves it budget, in
  SC-CTX-7 order. The window-boundary and higher-priority-preemption head placements are
  unchanged (SC-PRI-12a/e).

**Independent revert controls.** Each repair was reverted alone in the model source, and the full
suite was run against the frozen tests:

| Revert | Failing tests | Reason |
|---|---|---|
| A1 repayment (back to `B − debt`, clear) | the two debt-repayment regressions | debt forgiven: `(0, 0)` vs `(0, 5)`; debt 4 → `(0, 0)` vs `(0, 1)` |
| A2 overflow (back to a plain add) | the overflow regression | `attempt to add with overflow` |
| B queueing (back to push at exhaustion and wake) | the five queue regressions | A ran before C; order `[2, 1, 0]`; exhausted threads hold positions |

In each revert run every other repair's regressions still passed. The in-test mutation check
also failed, because its unmutated baseline no longer held. The in-test mutations
`ForgiveDebtAtReplenish`, `WrappingDebt` and `QueueOnExhaustion` now keep each defect killed
permanently.

**Qualification.** The frozen candidate `00e7788b` (tree `4b920962`) was qualified against
`e41b3be9`. The unmodified-model and revert controls above were rerun on the frozen tests with
the same results. The contract suite passed 28/28 twice. No production path changed, and the
default kernels are bitwise identical to base on all three ports. The full record is in
`doc/KERNEL_UNLOCKING.md` §0.8.

**These are model tests.** They make the specification executable and check its predicates. They
do not implement or qualify production RT scheduling, which remains SPECIFIED → RT-SCHED1.

---

## 14. Requirement status summary

* **ENFORCED by production:**
  * SC-CPU-1;
  * SC-CPU-3 (GP);
  * SC-PRI-1, SC-PRI-2, SC-PRI-3, SC-PRI-4;
  * SC-POOL-1;
  * SC-SEP-2 (mechanism);
  * SC-BND-1;
  * SC-INV-4 (as a known GP property);
  * SC-TIME-1, SC-TIME-2;
  * SC-GP-1 (differential, for the mechanisms exercised);
  * SC-KT-0;
  * SC-KT-5, SC-FP-1, SC-FP-2, SC-FP-3 (KERNEL-NOFP1);
  * SC-KT-1 (KTHREAD1, guarded since KTHREAD-CLOSURE1 Stage C, §18.10.3);
  * SC-KT-2, SC-KT-3, SC-KT-6, SC-KT-7, SC-KT-10, SC-KT-11 (KTHREAD1, §18); SC-KT-8 for
    interrupt-masking guards and, since KTHREAD-CLOSURE1 Stage B, plain `SpinLock` (§18.10.2); SC-KT-9 with the deviation stated in §8;
  * under the RT profile with budgets (RT-SCHED1B, §24.5): SC-CTX-1…4, SC-CTX-7, SC-CTX-8;
    SC-CTX-5 except its health report; SC-PRI-12 (f); SC-SEP-1 and SC-SEP-2 for budgets;
    SC-POOL-2 for contexts; SC-POOL-3 for the budgeted configuration; SC-EXEC-2, SC-EXEC-3 for
    kernel threads; SC-IPC-1 for budgets; SC-IPC-2. SC-EXEC-1 and SC-EXEC-4 are PARTIAL;
  * SC-LOCK-1, SC-LOCK-3…7 (SCHED-LOCK1). SC-LOCK-2 is PARTIAL: the lock order excludes the
    scheduler-lock deadlock cycles (§17.3) and admission is FIFO (SCHED-LOCK-FAIR1, §22), but
    section completion and time are not bounded.
* **DISCHARGED:** SC-LOCK-9 (it held until SCHED-LOCK1, which is the split).
* **SPECIFIED, with an implementing package:**
  * SC-LOCK-8 (roadmap order: SCHED-LOCK1 before KTHREAD1 kernel preemption and RT-SCHED1).
  * **KTHREAD1** (done, §18) left these open: SC-KT-1 (guard page), SC-KT-4 (asynchronous kernel
    preemption, not enabled) and SC-KT-8 for plain `SpinLock`, without an owner package (SC-KT-8 and
    SC-KT-1 were since closed by KTHREAD-CLOSURE1 Stages B and C, §18.10.2–3); SC-KT-12,
    SC-BND-2 and SC-EXEC-3 move to RT-SCHED1 / PARTITION1.
  * **RT-SCHED1:**
    * SC-CPU-2;
    * SC-PRI-10…13;
    * SC-CTX-1…5, SC-CTX-7, SC-CTX-8 (budgets: done by RT-SCHED1B, §24);
    * SC-SEP-1 (budget part done);
    * SC-IPC-1, SC-IPC-2 (budget part done);
    * SC-INV-2, SC-INV-3;
    * SC-EXEC-1, SC-EXEC-2, SC-EXEC-4 (charging done; classification partial);
    * SC-WCET-1, SC-WCET-2;
    * SC-GP-2.
  * **PARTITION1:**
    * SC-PART-1…7;
    * SC-POOL-2 (beyond contexts), SC-POOL-4;
    * SC-EXEC-5;
    * SC-TIME-5;
    * SC-CTX-5's health report and the epoch of SC-CTX-4;
    * SC-IPC-3;
    * SC-BND-3.
  * **FP-POLICY1:** SC-FP-4.
* **UNRESOLVED (missing fact and owner stated in place):**
  * SC-CTX-6;
  * SC-POOL-3 (GP and RT without budgets);
  * SC-EXEC-6;
  * SC-INV-1;
  * SC-TIME-3, SC-TIME-4, SC-TIME-6;
  * SC-FP-5 (hardware execution cost; the rest is measured).

---

## 15. Correction record: SCHED-OVERFLOW1

**Source finding.** In the model delivered at `04b94fc0`, SC-CTX-5 said an overflowed context
stays ineligible until recovery. The model **recorded** `debt_overflow`, but neither eligibility
nor replenishment consulted it. Its test checked saturation and the report only.

**What was executed on the unmodified model** (the three new regressions added, the model
unchanged; 0 lines removed):

| Test | Result on `04b94fc0`'s model | What it shows |
|---|---|---|
| `model_overflow_latch_holds_across_scheduling_events` (organic) | **passes** | organically overflowed, the context stayed ineligible — but only because its `remaining` stays 0 |
| `model_overflow_latch_refuses_restored_budget_constructed` | **fails**: "t=0 an overflowed context with restored budget ran" | eligibility ignores the overflow record |
| `model_overflow_latch_survives_replenishment_constructed` | **fails**: "the replenishment at t=10 restored an overflowed context: running Some(0), remaining 2" | replenishment repays and credits an overflowed context |

A scratch horizon experiment, not delivered, used the largest budget the model admits
(B = P = 2^63) and jumped time directly to just before each release. Its first replenishment
reached `release overflow`: the model's own time ended before any repayment of a saturated debt
could finish.

**Conclusion.** No *organically reached* overflowed context was observed to resume. The 64-bit
horizon makes that unreachable in this model. The defect is that ineligibility was **incidental
to the debt's magnitude** rather than enforced. The two constructed tests show that any restored
budget — from a narrower counter, a repayment past the horizon, or a recovery path — would have
run the context.

**Repair.**

* `overflow_latched(t)` is consulted by the budget-eligibility predicate before `remaining`.
* Replenishment skips a latched context; only its release instant advances.
* Nothing in the model clears the latch.
* The in-test mutation `IgnoreOverflowLatch` restores the delivered behaviour. It is killed by
  both constructed tests.

**Independent revert controls** (frozen tests, model source reverted one part at a time):

| Revert | Result | Failing |
|---|---|---|
| eligibility refusal only | 29/2 | `…refuses_restored_budget_constructed` ("ran"), mutation self-check |
| replenishment freeze only | 29/2 | `…survives_replenishment_constructed` ("remaining 2", context *not* running because the eligibility latch still refuses), mutation self-check |
| both | 28/3 | both constructed tests, mutation self-check |

**Qualification.** Frozen `adaad66e` (tree `c738e675`) was qualified against `04b94fc0`. The
controls above were rerun on the frozen tests with the same results, and the contract suite
passed 31/31 twice. No production path changed, and the default kernels are bitwise identical to
base on all three ports. The record is in `doc/KERNEL_UNLOCKING.md` §0.8.

**Unchanged.** Debt conservation, FIFO and exhausted-set membership, same-instant ordering, and
the production general-purpose differential are untouched, and every earlier test passes. These
remain **model tests**: SC-CTX-5 stays SPECIFIED → RT-SCHED1, with recovery owned by PARTITION1.

---

## 16. SCHED-LOCK1: ownership decomposition of the scheduler domain (design record)

This section was recorded from the delivered base `adf5fa63` **before any caller was converted**.
It names, for every field of the old rank-1 domain, its new owner, readers, mutation authority
and synchronization, and it fixes the cross-CPU protocol. §12 states the requirements
(SC-LOCK-1…9); the implementation and its evidence are recorded in §17.

### 16.1 Inventory of the old domain (base `adf5fa63`)

One `SpinLockIrq<SchedulerState>` (rank 1, `KernelState::scheduler_state`) held:

| Field (old) | Class | Production writers | Production readers |
|---|---|---|---|
| `SmpScheduler.schedulers[c]` — three FIFO rings (64 each), `current`, the 256-slot membership mirror | **CPU-local** | dispatch / preempt / block / exact clear / restore on `c`; enqueue and withdraw targeting `c` | every route on `c`; remote enqueue; the "anywhere" scans |
| `SchedulerState.ap_quanta[c]`, and the quantum half of `SchedulerState.timer` (c = 0) | **CPU-local** | `tick_on(c)`, `reset_quantum_on(c)`, `set_quantum_all` | `would_preempt_next_on(c)` |
| the tick half of `SchedulerState.timer` | **global time** | `tick_on(CLOCK_OWNER_CPU)` only (AP-SCHED1) | deadline arming and comparison on every CPU |
| `SmpScheduler.topology` (present / started / acknowledged / online) | **topology / admission** | boot bring-up; `set_present_cpu_bitmap` | `validate_online_cpu` on almost every route; bitmaps |
| `wake_only`, `balance_excluded` | **admission** | AP bring-up, `admit_pinned_dispatch`, `admit_dispatch` | enqueue refusal; balanced choice; shootdown sets |
| `next_balance_cpu` | **placement config** | balanced choice | balanced choice |
| `SchedulerState.current_cpu` | **ambient selector** | nine split writers (all also given an explicit `cpu`) | `split_terminal_route_admission`, the x86 `yarm.d6_genuine=1` knob paths, `yield_reverify_ready` (discarded), the hosted `executing_cpu_split` fallback, one log line, `KernelState::current_cpu()` on RISC-V and hosted |

Accessors: `SharedKernel::with_scheduler_split_mut` (65 production sites), the raw
`scheduler_split_mut_ptr_from_raw` reads (7), and the `KernelState` wrappers
(`with_scheduler_state{,_mut}`, `scheduler_state()`), which are reachable at run time only in boot
(exclusive `&mut KernelState`) and in hosted tests.

**Coherent transactions** (one acquisition today), all naming one CPU explicitly: enqueue commit
(`commit_enqueue_locked`), dequeue/withdraw, current install (`dispatch_next*`), block
(`block_current*`), yield and timer preempt (`preempt_reenqueue_only_on`, `on_preempt*`), exit
(`clear_current_exact`), rollback (`restore_exact_current_on`, `block_current_on` +
`enqueue_on_with_priority` on the same CPU), admission (`admit_*` — topology bits + that CPU's
slots), and remote wake (`enqueue_on_with_priority(target)` with an executing-CPU read).
`wake_tid_to_runnable_split` is the one transaction that read the executing CPU's slot and
mutated another CPU's queue in the same acquisition.

**Consumers of multi-CPU snapshots**, and how each is replaced:

| Consumer | Callers | Hotness | Replacement |
|---|---|---|---|
| FPU-home "current elsewhere" (`with_current_fpu_home_split`) | every user trap entry and return on x86/AArch64; RISC-V overtaken settle | hottest | own 1L + **current mirrors** of the other CPUs (Dekker argument, §16.4) |
| `placement_of` (`entering_frame_authority_split_read`, `recv_unwind_placement_outcome_split`, `yield_forfeited_placement_split_read`) | refused-switch and unwind settlements | rare | **coherent all-CPU snapshot** (§16.3) |
| `task_present_anywhere` / `tid_present_anywhere` for exit restore, reap, post-lock exit validation, `task_present_in_any_runqueue` | exit / reap / validation | rare | **coherent all-CPU snapshot** |
| `task_present_anywhere` for the direct-IPC receiver-membership check | every direct call / reply | hot | **per-CPU scan** (each CPU under its own 1L, one at a time); frozen-subject argument §16.4 |
| `live_cpu_bitmap_for_asid_split`, `address_space_loaded_cpus_split` | VMI2 shootdown targets, teardown | warm | each candidate's current under **its own 1L, one at a time** ∪ the hardware residency table (unchanged), §16.5 |
| `reap_shootdown_cpu_bitmap_split`, `split_terminal_route_admission`, `dispatching_cpu_count`, online/present counts | admission predicates | warm | **published admission bitmaps** (atomic, §16.2) |
| `balanced_choice` | home fixing at first placement | rare | 1G + **load mirrors** (§16.4) |

### 16.2 New owners

| State | Owner | Readers | Mutation authority | Synchronization |
|---|---|---|---|---|
| CPU `c`'s run queues, current slot, membership mirror | `CpuSched[c].rq` | routes on `c`; remote enqueuers; scans and snapshots | **current slot**: operations naming `c` (dispatch, preempt, block, exact clear/restore, rollback). **queues**: the same, plus remote enqueue and withdraw naming `c` | **1L[c]**, one `SpinLockIrq` per CPU |
| CPU `c`'s quantum | `CpuSched[c].quantum` | `would_preempt_next_on(c)` | `tick_on(c)`, `reset_quantum_on(c)`; quantum configuration | 1L[c] |
| scheduler tick (time) | `SchedDomain.clock` (`AtomicU64`) | everyone, lock-free | **only** `tick_on(CLOCK_OWNER_CPU)`, under 1L[0] | single writer; `fetch_add` Release, loads Acquire |
| topology, `next_balance_cpu` | `Admission` | admission paths | boot bring-up; `set_present_cpu_bitmap` | **1G** |
| published present / online / wake-only / balance-excluded bitmaps | `SchedDomain.topo` (atomics) | every validation, lock-free | admission transitions only | written under 1G **and** the affected CPU's 1L[c]; Release stores, Acquire loads. Hence a holder of 1L[c] sees `c`'s admission bits stable |
| current mirror[c] (tid + 1, 0 = none) and load mirror[c] (queued + current) | `SchedDomain.mirror[c]` | FPU "elsewhere", balanced choice | written **only** by the holder of 1L[c], when its guard is released (after every mutation it made) | SeqCst stores and loads |
| ambient `current_cpu` | **removed** from the scheduler domain | — | — | Production decisions use the explicit CPU each route was given. Hosted tests keep a hosted-only selector outside the scheduler (`#[cfg(feature = "hosted-dev")]`), and freestanding RISC-V `KernelState::current_cpu()` uses the hart's own identity |

### 16.3 Lock ranks and the projection rule

* **Rank 1G** — the scheduler admission lock (`SpinLockIrq<Admission>`). Never taken on an
  ordinary dispatch, enqueue, block, preempt or tick path.
* **Rank 1L** — the per-CPU scheduler locks. Several are held only by the coherent snapshot,
  which takes them in **ascending CPU index** and releases them in **descending** order (each
  guard restores the interrupt state saved by its own acquisition, so the first-acquired guard,
  which saved the caller's state, is released last).
* Order: 1G → 1L (ascending) → 2 (task) → 3 … unchanged. Nothing takes 1G while holding a 1L.
  Rank 2 nested inside a 1L (the acceptance filter, the FPU home) is unchanged from rank 2
  nested inside the old rank 1.
* **Projection.** A 1L guard dereferences to that CPU's `CpuSched` and to nothing else: no
  `&mut SmpScheduler`, `&mut SchedulerState` or other whole-domain reference is manufactured
  under a per-CPU lock. The only whole-domain view (`AllCpus`) exists while **every** 1L (and,
  for admission, 1G) is held, or under exclusive `&mut KernelState` at boot, where it borrows the
  cells through `get_mut` without locking.
* **`UnsafeCell` / `Send` / `Sync`.** Each `CpuSched` sits in its own `SpinLockIrq` (the
  existing `UnsafeCell` lock with `Sync for T: Send`). The atomics are `Sync` by construction.
  Guards are `!Send` (existing `PhantomData<*const ()>`), so a guard and the interrupt state it
  saved never leave the CPU that acquired it. A view's lifetime is bounded by the guard it
  borrows from; nothing returns a reference into a `CpuSched` past its guard.
* No guard is held across an architectural switch, a remote-completion wait (TLB shootdown,
  `send_to`), or an IPI: the wake IPI is sent after the enqueue guard is dropped, exactly as
  before.

### 16.4 Cross-CPU protocol

**Remote wake (no new mailbox).** The executing CPU `e` wakes task `t` (incarnation `{tid,
asid}`, already settled Runnable under rank 2 by the existing owners) to its home `d`:

1. *Reservation is the run queue itself.* Take 1L[d]; check `d`'s admission bits (online, not
   wake-only) and the queue capacity (`RingQueue` 64 per priority; `QueueFull` is returned
   **before** any mutation, as today); append and update the membership mirror; publish the
   mirrors; release.
2. *Publication → IPI.* `notify_enqueued(d)` is sent after the release. The destination's idle
   decision (`terminal_idle_on_cpu_split` and the per-port idle loops) reads `d`'s queue under
   the **same** 1L[d]. Either the idle check is ordered after the commit (it sees the work), or
   before it (the IPI is sent after the commit and the existing check-then-wait sequence on each
   port wakes on the pending interrupt). This is the base argument with the global lock replaced
   by the destination's lock — the only lock both sides take.
3. *Outstanding work* is the queued entry; its consumer is `d`'s own dispatch. Work is bounded by
   the queue capacity, and a drain is the existing per-selection scan (§6 W2).
4. *Full queue / refusal.* No wake is committed before the queue accepts it, so a full queue
   never makes a committed wake disappear. Each caller keeps its existing settlement of the
   refusal (QueueFull / WakeOnly / CpuOffline mapped to its existing error, rollback or
   withdraw).
5. *Duplicate, stale, cancellation.* Wake arbitration is unchanged and happens before step 1
   (the rank-2/IPC owners pick exactly one winner and settle the incarnation). The membership
   mirror refuses a second queue entry for a TID (`AlreadyQueued`), as today. A wake for an
   exited incarnation is refused by the same rank-2 checks that refused it before; teardown and
   reuse go through `withdraw_queued_tid_on` / exit clear on the CPU named by the token.
6. The executing-CPU read in `wake_tid_to_runnable_split` ("already current here") is taken
   under 1L[e] **before** 1L[d], and the two guards are never held together. The fact is stable:
   only routes executing on `e` change `e`'s current slot to or from a running task.

No path holds two 1L guards except the ascending coherent snapshot, and no path waits for an
interrupt or a remote completion while holding any 1L — so two CPUs never need each other's
scheduler locks.

**Mirrors.** `current mirror[c]` and `load mirror[c]` are rewritten by every 1L[c] guard at
release, so they equal the state after the last completed critical section on `c`.

* *FPU "current elsewhere".* Each CPU stores its own current mirror (SeqCst, at the release of
  the install) before it can reach a user return, and its check loads every other CPU's mirror
  (SeqCst) while holding its own 1L. If one incarnation were installed on two CPUs, the two
  store→load pairs are SeqCst, so at least one of the two checks observes the other: the
  duplicate is still refused, by at least one side, exactly as the coherent scan refused it.
* *Balanced choice.* Under 1G, the least-loaded admitted CPU by load mirrors. The decision is a
  placement heuristic: any CPU it returns is admitted, and the enqueue onto it re-checks
  admission under that CPU's 1L. Under serial execution it is identical to the base choice.

**Per-CPU scan (frozen subject).** The direct-IPC check asks whether a receiver that is
`Blocked` with a committed waiter has any queue or current membership. Such a receiver's
placement cannot change (nothing can wake it while both hold; there is no migration). A scan
that reads each CPU under its own 1L, one at a time, therefore returns exactly what the coherent
snapshot returned for every state the invariant allows; a violating membership that stays on one
CPU for the scan is still reported.

### 16.5 VMI2 coverage

The shootdown target set stays `(placement ∪ hardware residency) ∩ (online ∖ wake-only)`. The
placement half now reads each candidate CPU's current under that CPU's own 1L, one CPU at a time
(never two held together, released before the rank-2 ASID resolution), instead of one locked
scan; the residency half
(`address_space_loaded_bitmap`, set before ring 3 at every activation and cleared only at the
idle-root handoff) is unchanged and is what covers the dispatch gap (empty `current`, root still
loaded). Splitting the read therefore cannot recreate the empty-current / root-still-loaded
omission: that omission was closed by the residency term, not by the placement scan's
coherence.

The placement read is per-CPU locked, not a mirror read. A mirror is published when 1L[c] is
released, so while CPU `c` is in a section that changes its current task, its mirror still shows
the state before that section.

*What was reproduced.* During the first SCHED-LOCK1 qualification (candidate `155fd8d8`, RISC-V
SMP3 witness, fence attempt 18, recorded in KERNEL_UNLOCKING), the kernel's SMP3 verifier ended
the boot with `shoot_targets_inconsistent`. In that attempt the requester was CPU 1 and the
computed target mask was `0x1`: CPU 0 was a target. The placement input the computation recorded
for CPU 0 was its mirror, which showed no current task. The verifier checks the target set against
the placement facts it was computed from, and a CPU named while its recorded current named no task
of the address space is the disagreement it rejects. CPU 0 was in the set, so its fence was
requested.

*What was not reproduced.* No missed invalidation, no fence withheld from a CPU running the
address space, and no premature reclamation was observed. None is claimed. Whether a
mirror-based set can omit a CPU in some other interleaving was not established either way. The
delivered text called that set "safe"; that rested on the residency argument above, not on any
reproduction, and the word is withdrawn.

*The repair (delivered, unchanged).* Each candidate CPU's current is read under 1L[c], one CPU at
a time, so a section in progress completes first and the placement half again agrees with the
CPU's own state. Teardown's `address_space_loaded_cpus_split` uses the same read. Both are
cross-CPU operations and wait for the CPU they read. The concurrent test
`sl1_production_seams_on_cpu1_complete_while_cpu0_is_held` pins that they complete only after
CPU 0's section ends, while CPU 1's local operations do not wait. After the repair the SMP3
witness passed in its scheduled run on `00edb00f`.

*What recurred, and what it changes (SCHED-LOCK1-ACCEPTANCE qualification).* With the per-CPU
locked read in place, the same verdict recurred: RISC-V SMP3, scheduled run on `3403a1e9`, fence
attempt 8, kernel `SMP3_VERDICT result=fail reason=shoot_targets_inconsistent at=8`.
* That SMP3 image is byte-identical to `b7f33257`'s laid out on the candidate's line numbers
  (KERNEL_UNLOCKING, Q13).
* The requester was CPU 1, task C was confirmed current on CPU 0 just before the operation (record
  589), and the mask was `0x1` while the recorded current for CPU 0 was empty (record 593). CPU 0's
  fence was requested and completed (records 594–595).

The target set is the placement half OR the residency half. The SMP3 witness records only the
placement half, and its verifier requires the mask bit to equal "recorded current is C". So a
CPU named by residency alone — a dispatch gap: `current` empty, root still loaded, which is what
the residency half exists to cover — is refused as inconsistent.

The `155fd8d8` occurrence has the same signature. Its attribution to mirror lag is therefore not
established, and the repair is not shown to have removed this verdict. The repair stays: it reads
each CPU's own state, which is correct whatever the verifier models. The verifier's missing
residency input is an open witness defect, named here and not repaired by SCHED-LOCK1-ACCEPTANCE.
As before, no withheld fence and no premature reclamation was observed, and none is claimed.

*Repaired in the verifiers (SMP3-EVIDENCE1, §17.10).* The witness now records the decision's own
inputs, and both verifiers check the target set against the policy over them: a CPU named by
residency alone is fenced and owed its completion, and a valid gap attempt is uncredited
(`not_current`), not refused. This repairs the verifier only. It does not show that the per-CPU
read repair removed the verdict, and that claim stays withdrawn.

### 16.6 What is not changed

Scheduling policy (priorities, FIFO, selection filter, quanta), CPU admission order, fixed
placement and homes, task identities, `DispatchAuthority` / `DispatchMarkToken`, context
preservation, first-start consumption, FP/TLS/flags ownership, idle-root handoff, exit/reap
ordering, CPU 0's timekeeping role and each CPU's own preemption accounting. No kernel threads,
kernel preemption, RT priorities/budgets, migration or partition windows.

### 16.7 Retained shared dependencies and timing kinds

* W1 holds for every 1L and for 1G: TTAS, no fairness, no bound. *(Superseded for 1L and 1G
  by SCHED-LOCK-FAIR1, §22: FIFO, ≤ N − 1 earlier entrants.)* 1L contention now comes only
  from operations naming that CPU (its own routes, remote enqueues/withdrawals to it, the
  per-CPU scan, the coherent snapshot) instead of from every CPU's operations.
* W2 (rank-2 acquisitions inside the selection filter), W4 (shootdown waits, never under a 1L),
  W7 (logging inside scheduler closures) and W8 (membership probes ≤ 256) are unchanged.
* The coherent snapshot holds every 1L for one O(MAX_CPUS × 3 × 64) scan; it is used only on the
  rare paths in §16.1.
* Nothing here is a latency or WCET claim.

---

## 17. SCHED-LOCK1: implementation and evidence

§16 is the design record, written before any caller was converted. This section records what was
built against it, the arguments it rests on, and the evidence. Qualification results (counts,
runs, hashes) are in `doc/KERNEL_UNLOCKING.md` §0.8, bound to the commits that produced them.

### 17.1 What was built

* **`SchedDomain`** (`src/kernel/scheduler.rs`) replaces `SmpScheduler` and `SchedulerState`:
  * `cpus: [CpuCell; MAX_CPUS]` (boxed in hosted builds). Each `CpuCell` is `#[repr(align(64))]`
    and holds `lock: SpinLockIrq<CpuSched>` (rank **1L**: run queues, current slot, membership
    mirror, quantum) and `mirror` (current tid + 1 and load, SeqCst atomics).
  * `admission: SpinLockIrq<Admission>` (rank **1G**: topology, `next_balance_cpu`).
  * `topo`: the published present / online / wake-only / balance-excluded bitmaps (atomics).
  * `clock`: the scheduler tick, an `AtomicU64` advanced only by `tick_on(CLOCK_OWNER_CPU)`.
* **Access paths**, each projecting only what its authority owns:
  * `lock_cpu(cpu)` → `CpuSchedGuard` → `CpuView`: exactly one CPU's `CpuSched`. The guard's
    drop publishes that CPU's mirror while 1L is still held.
  * `lock_cpu_admission(cpu)` (1G then that CPU's 1L) → `admit_dispatch` /
    `admit_pinned_dispatch`.
  * `lock_all()` (1G, then every 1L ascending; released descending, then 1G) → `SchedAll`, the
    design record's "AllCpus". `exclusive(&mut self)` gives the same view without locking, for
    boot (exclusive `&mut KernelState`) and hosted tests.
  * The boot and hosted `KernelState` readers of one CPU's current task, `current_tid` and
    `current_tid_on_cpu`, take that CPU's 1L alone, not `lock_all`. Building the whole view for
    a one-CPU fact made a 1536-cycle hosted test 4.5 times slower than at base (2.1 s against
    0.45 s; 0.7 s after this change). That longer exposure let it hit a pre-existing race on a
    process-global flag in the parallel hosted suite (KERNEL_UNLOCKING, SCHED-LOCK1 findings).
  * Lock-free: `clock_now`, `topo()`, `current_mirror`, `load_mirror`, `current_elsewhere`.
* **`SharedKernel` seams** (`src/runtime.rs`): `with_cpu_sched_split(cpu, …)` (1L),
  `with_cpu_admission_split` (1G + 1L), `with_all_cpus_sched_split` (the coherent view; exactly
  five production callers: `placement_of` ×3, `tid_placed_anywhere_split`,
  `post_lock_exit_validation_split`), and `commit_enqueue_split`, **the** per-CPU enqueue commit
  (`task_enqueue::commit_enqueue_on_cpu_locked`, which refuses a plan naming another CPU).
* **The ambient `current_cpu` is removed** from the scheduler. Production routes use the CPU they
  were given. Hosted tests keep a selector outside the scheduler
  (`KernelState::hosted_ambient_cpu`, `#[cfg(feature = "hosted-dev")]`); freestanding RISC-V
  `KernelState::current_cpu()` reads the hart's own identity.
* **One implementation**, the default on all three ports. There is no fallback, knob or alternate
  legacy owner.

### 17.2 The cross-CPU protocol as implemented

| Question (brief §3) | Answer |
|---|---|
| Executing CPU | The CPU the route was given (its trap's `DispatchAuthority`, or the explicit `cpu` argument). |
| Destination | The task's home: its pinned affinity, else the home fixed at first placement (`fix_home_cpu_split`; the balanced choice runs under 1G alone). |
| Incarnation authority | Rank 2, before any 1L: the existing owners settle `{tid, asid}` and status and pick exactly one waker. A dead or replaced incarnation is refused there; the queue's membership mirror refuses a second entry (`AlreadyQueued`). |
| Commit | Under the destination's 1L only: admission bits and capacity are checked, then the append and the mirror update; the mirror is published at release. |
| Ordering | commit → mirror publish → 1L release → `notify_enqueued(d)` (wake IPI). No IPI is sent under any scheduler lock. |
| Wake IPI vs idle | The destination's idle decision reads its queue under the same 1L[d]. Either the decision is ordered after the commit and sees the work, or before it, and the IPI sent after the commit wakes the idle wait (§16.4 step 2). |
| Duplicate | `AlreadyQueued` under 1L[d]; the wake arbitration at rank 2 is unchanged. |
| Stale | Refused at rank 2 before any 1L (the planner requires the live incarnation's class and status). |
| Cancellation | `withdraw_queued_tid_on` under the destination's 1L; against a concurrent dispatch exactly one wins. |
| Teardown and reuse | Exit clears the current slot on the CPU named by the token (`clear_current_exact`), under that CPU's 1L; reaping checks absence through the coherent view. |
| Capacity | 64 per priority per CPU. `QueueFull` is returned **before** mutation, so a committed wake is never displaced and a refused one is never half-published. There is no mailbox: the run queue is the reservation. |
| Full-queue settlement | Each caller keeps its existing settlement (the mapped error, rollback or withdraw). The producer still owns a refused wake. |
| Bounded drain | The destination drains by its own selections; at most 229 entries per CPU (§6 W2, §23.4). |
| Mutual holding / waiting | No path holds two 1L guards except the coherent view, which takes them in ascending order. No path waits for an IPI, a remote completion or another CPU's lock while holding a 1L. `wake_tid_to_runnable_split` reads "already current here" under 1L[e], releases it, then takes 1L[d]. |
| Scanning fallback, migration, new switch | None. |

A source guard (`sched_lock1_d6_per_cpu_scheduler_ownership_rules` (6)) scans every production
scheduler-lock closure in `runtime.rs` and refuses one that reaches a notification, an IPI, a
shootdown, an address-space switch or cross-CPU work.

### 17.3 Progress, fairness and retained dependencies

* **What the lock order establishes (SC-LOCK-2).** Some deadlock cycles are excluded by
  construction:
  * No 1L section holds another CPU's 1L, except the coherent view, which takes every 1L in
    ascending order after 1G.
  * No 1L section takes 1G.
  * No 1L section waits for an IPI acknowledgement or a shootdown (W4 waits are never under a
    1L).

  That excludes cycles among the scheduler locks themselves and between them and shootdown
  waits. It is a statement about cycles, not about progress.
* **What it does not establish.** A 1L section is not free of waits on other CPUs. Inside some
  sections the code takes:
  * the rank-2 task-table lock (the selection filter and the planners);
  * `PRINTK_DRAIN_LOCK` (W7, logging inside scheduler closures).

  Each of those can be held by another CPU. So a section's completion depends on those locks
  being released, and on the holders of those locks progressing.

  A bounded amount of work per section does not make a waiter acquire 1L[c]. The locks are
  unfair TTAS `SpinLockIrq` (§6 W1): the waiter can lose every race to other CPUs, without
  bound, even when every section is short.

  Having finitely many CPUs does not bound the number of competing holders either: the same CPUs
  can return to 1L[c] again and again.

  **No starvation-freedom, latency, WCET or kernel-preemption property is claimed for 1L, 1G or
  the coherent view.** A fair-lock redesign is outside SCHED-LOCK1 and SCHED-LOCK1-ACCEPTANCE.
* **Fairness.** None (§6 W1, unchanged). *(Superseded by SCHED-LOCK-FAIR1, §22: 1L and 1G are
  FIFO ticket locks.)*
* **Who contends for 1L[c]:** routes executing on `c`; remote enqueues, withdrawals and
  "anywhere" scans that name `c`; the coherent view. Previously every CPU's every scheduling
  operation contended for the one rank-1 lock.
* **Retained shared dependencies** (unchanged, §16.7):
  * rank 2 (task table), inside the selection filter and the planners;
  * the IPC and timeout domains;
  * `PRINTK_DRAIN_LOCK` (W7, inside scheduler closures);
  * shootdown waits (W4, never under a 1L);
  * the coherent view (1G and every 1L) on five rare paths, all in `src/runtime.rs`:
    `entering_frame_authority_split_read`, `tid_placed_anywhere_split`,
    `post_lock_exit_validation_split`, `recv_unwind_placement_outcome_split` and
    `yield_forfeited_placement_split_read`.

  Removing those five paths and redesigning the locks for fairness are outside this package.

### 17.4 Invariants and where each is checked

| Invariant (brief §4) | Mechanism | Evidence |
|---|---|---|
| One placement per incarnation | membership mirror under 1L; rank-2 arbitration | `sl1_a_duplicate_wake_has_exactly_one_winner`, `sl1_the_coherent_placement_never_tears_against_local_moves`; witness trace replay (each task in at most one place) |
| No task running on two CPUs | current-elsewhere check (own 1L + SeqCst mirrors) | `sl1_a_duplicate_current_is_seen_by_at_least_one_side`; witness census |
| No lost or duplicate wake | commit before notify; `QueueFull` / `AlreadyQueued` before mutation | `sl1_opposite_direction_remote_wakes_neither_deadlock_nor_lose`, `sl1_a_wake_racing_idle_entry_is_never_stranded`, `sl1_capacity_exhaustion_…`; witness CLAIM ↔ ADD ↔ NOTIFY matching |
| No stale token affects a replacement | rank-2 incarnation checks before any 1L | `sl1_a_stale_incarnation_wake_is_refused_before_any_queue_mutation`; existing exit/reuse tests |
| No return through an unowned continuation; no parked result lost | unchanged owners (`DispatchAuthority`, `DispatchMarkToken`, parked-result settlement) on explicit CPUs | the converted hosted suite (CONTEXT1, overtaken, parked-result tests) |
| VMI2 coverage | per-CPU locked current reads ∪ hardware residency (§16.5) | `sl1_shootdown_targets_follow_each_cpus_settled_current`; VMI2 witness |
| First-start, FP/TLS/flags, idle-root handoff, exit/reap ordering | unchanged, on explicit CPUs | converted hosted suite; apsched witness (reap, idle-root records) |
| Explicit CPU authority, no ambient selector in production | `current_cpu` removed; guard (4), (7) | `sched_lock1_d6_per_cpu_scheduler_ownership_rules`; ambient-binding tests assert no binding |

### 17.5 Legacy restrictions, revised explicitly (SC-LOCK-7)

The brief explicitly authorized this.

* `doc/AI_AGENT_RULES.md` §14.4: the D6 bullet's prohibition of per-CPU scheduler lock types is
  replaced by the ownership rules (projection only, ascending acquisition, no waits under a
  scheduler lock, the coherent view only on named rare paths, no ambient selector). The §14.5
  seam rule names the new seams.
* `doc/KERNEL_UNLOCKING.md` §7.1.2 and §8 keep their historical text and point here.
* The source guard `stage106_d6_audit_no_per_cpu_scheduler_locking_started` is replaced by
  `sched_lock1_d6_per_cpu_scheduler_ownership_rules` (`src/kernel/syscall.rs`), which checks:
  (1) no whole-domain lock; (2) the per-CPU guard projects only its CPU; (3) ascending
  acquisition and descending release; (4) the retired seam and selector are gone; (5) exactly
  five production coherent-view callers; (6) no scheduler-lock closure reaches a notification,
  IPI, shootdown, switch or cross-CPU work; (7) the hosted selector is read by exactly one
  production function. The unrelated D6 fence (x86 core smoke default `-smp 1`) is unchanged.
* `doc/KERNEL_LOCKING.md` §4: rank 1 (numbered 2 there) becomes 1G / 1L (2G / 2L).

### 17.6 Evidence

* **Deterministic and concurrent hosted tests** (`src/kernel/sched_lock1_tests/tests.rs`, 19 tests, on
  the real `SchedDomain` and the real `SharedKernel` seams): projection; unauthorized access
  refused before mutation; the clock owner and per-CPU quanta; independence while another CPU's
  1L is held; mutual exclusion on one CPU; the coherent view; placement never tearing; the
  duplicate-current Dekker argument; the mirror balanced choice against the coherent one; the
  frozen-subject scan; duplicate wake; capacity before and after publication; withdrawal against
  dispatch; a refused candidate keeping its position; production seams on CPU 1 while CPU 0 is
  held; opposite-direction remote wakes; wake against idle entry; stale incarnation; shootdown
  targets. The concurrent tests use real threads; the serial hosted suite is a regression gate,
  not evidence of concurrency correctness.
* **Live witness** (default-off `<port>-sched-lock1-witness`, run by
  `scripts/qemu-sched-lock1-witness-smoke.sh`, graded by `scripts/grade-sched-lock1-witness.py`):
  * **Synchronized** (labelled): in phase A of the AP-scheduling workload (two spinners per CPU,
    rotated by timer preemption), CPU A holds its **actual** 1L inside its own production timer
    tick, interrupts masked, while observer CPU B runs its ordinary production scheduling. Every
    attempt, credited or not, is first validated (§17.8):
    * the schedule's pair and the attempt order;
    * A's cell from the cell map;
    * A's lock held, and interrupts masked, at begin and end;
    * exactly one 1L and no 1G;
    * no reacquisition;
    * A's own sections ordered around the hold;
    * a reported outcome consistent with its counters and the fixed bounds, with exactly as many
      `RELATED` records for it (0 or 1) as it reports;
    * every progress record linked to a real installation.

    A valid attempt is then **credited** for its round if:
    * it reported success;
    * no RELATED record (B touching A's lock) occurred;
    * its window holds ≥ 2 distinct genuine commits by B's own production owner on B's own cell;
    * one of them installed (selected or restored) a task;
    * that task's execution was then observed on B with the CPU's active address space.

    A valid attempt may stay uncredited (its bound, or interference); every round needs one credited
    attempt.
  * **Fixture synchronization** (labelled, not production behaviour): a hold starts only when B
    has a task current and another queued, and until the rounds are done the AP-scheduling
    witness withholds its preemption counts from the workload so phase A continues.
  * **Natural**: from SNAP (taken under the coherent view once phase-A spinners run on every
    CPU) to CENSUS (taken under the coherent view at the workload's last step), every mutating
    1L section is recorded with its CPU, executing CPU, cell, acquisition generation, the current
    slot before and after, and the queue entries added and removed. The grader:
    * replays the trace and requires it to reproduce the CENSUS exactly, each task in at most one
      place;
    * binds every remote CLAIM to the exact section that added its task, claimed once, and to the
      incarnation its owner staged;
    * requires that incarnation to agree with the address space the CPU had active when the task
      next ran;
    * requires every remote addition to be followed by its notification.
  * Every record carries a CRC, and redundant copies must be identical. The grader validates the
    whole trace, every attempt included, before awarding any coverage, and names the failed
    obligation. An observer record reserved after its hold's HOLD_END is validated but credits
    nothing; one naming a round that never began is invalid. The grader's own `--self-test` keeps
    a 7-case smoke set; the full 48-case corpus is `tests/fixtures/sched_lock1/mkcases.py`, run
    through the CLI by `tests/sched_lock1_grader_cli.rs`.
* **AP-scheduling witness parity (witness builds only).** Its grader accepts one benign race —
  the idle CPU's own timer dispatches a woken sleeper before the wake IPI arrives — only with a
  record that the IPI did arrive later. AArch64 recorded that; x86_64 and RISC-V did not, so an
  x86 run at 8 CPUs failed on that race. RISC-V now records a reschedule IPI taken from user mode
  with a sender; x86_64 records one from its vector-0xF1 arrival count between the timer dispatch
  and the CPU's next idle arrival, only when the TLB acknowledgement generation did not move (the
  vector also carries shootdowns). A wake whose IPI never came still fails.
* **Negative controls** (scratch mutations, never committed; results in the qualification
  record). Hosted: global serialization (one shared flag held inside every 1L section), dropped
  publication, dropped notification, substituted destination, substituted incarnation, duplicate
  consumption (the production selection installs the head but leaves it queued), capacity
  stranding (a full queue reports success). Live (RISC-V, `-smp 2`, graded): global
  serialization (while a CPU holds its lock in a witness hold, every other CPU's 1L section waits
  for it, as for one shared lock), dropped notification (every remote one), and — fired **once,
  inside the recording window**, so the failure is that obligation's own — a dropped remote
  publication, a substituted destination and a duplicate consumption. The first two reach the
  grader; a duplicate consumption wedges that CPU's selection (the task is current and still
  queued) before the dump, so it fails at the workload, and the grader's own duplicate check is
  exercised by its self-test fixtures and the hosted control.

### 17.7 Scope of the measured independence

What is shown: an unrelated CPU's local enqueue, selection, current-slot update and timer
preemption complete — and its task runs — while another CPU holds its own scheduler lock, on
all three ports, in both directions of every scheduled pair, at the CPU counts in the
qualification record.

What is **not** claimed:

* that the whole kernel is independently scheduled: rank 2 (task table), the IPC and timeout
  domains, `PRINTK_DRAIN_LOCK` and shootdown waits are still shared; the shootdown target and
  teardown sets read each candidate CPU's current under that CPU's own 1L and so wait for its
  section (§16.5); and the five coherent-view paths still serialize every CPU;
* any latency, contention or WCET bound (W1 unchanged), or anything about kernel preemption
  (KTHREAD1 is not started) or RT scheduling (RT-SCHED1);
* anything about hardware: all live evidence is QEMU TCG.

### 17.8 SCHED-LOCK1-ACCEPTANCE: the witness evidence contract

The delivered grader (`b7f33257`) accepted four kinds of trace that do not show what it credited.
Each was reproduced through its CLI on checksum-valid alterations of its own passing fixture and of
a real passing RISC-V boot log (KERNEL_UNLOCKING, SCHED-LOCK1-ACCEPTANCE). These are checker
defects, not scheduler failures:

1. **Wrong lock instance.** Every section naming a third address passed. The grader compared a
   section's instance only with the holder's self-declared one.
2. **Wrong claim identity.** A claim's ASID was ignored. A claim matched any earlier addition of
   the same TID, so two repetitions of one claim could be "matched" without either being bound.
3. **Invalid uncredited attempt.** An attempt whose holder did not hold its lock and held two
   locks was skipped because its success flag was 0. A later healthy attempt then covered the
   round.
4. **No scheduling mutation.** Sections with an unchanged current task and no queue change
   counted as the observer's commits, and a progress record naming that unchanged task completed
   the award.

**Witness instrumentation added (default-off, `sched-lock1-witness` builds only; production images
are unchanged):**

* `CELL` records the authoritative CPU → lock-instance map at SNAP and again at CENSUS. It is
  taken under the coherent view from the domain's own cell array (`witness_cell_addrs`); each
  record gives the cell and its lock. Section and hold instances are the cell of the lock their
  producer actually holds.
* Each wake owner stages the incarnation it places, `{tid, asid}`, from the authoritative TCB
  while it holds rank 2 (`stage_incarnation`, `stage_from_tcbs`). Five owners do so inside their
  own rank-2 closure: the two planners, the wake path, the shared-region wake and the
  reply-timeout wake. The two receiver seams do so in a rank-2 read beside their own class
  read.

  A claim consumes that staging. It also carries the generation and record number of the
  section on the same executing CPU that last added to the target's queue. A claim with no
  staging for its TID, or no such section, is recorded unbound. Nothing is looked up by bare TID
  after the commit.
* `RUN` records an installed task's first kernel entry on its CPU: the shared trap entry on
  x86_64 and AArch64, or the RISC-V trap entry. It gives the CPU's active address space (the
  activation table) and the installing section. `PROGRESS` carries the same link for the
  observer during a hold. (SCHED-LOCK1-SEAL, §17.9, binds both to the installation timeline and
  removed the tick-hook `RUN`.)
* `HOLD_BEGIN` and `HOLD_END` record the holder's interrupt-mask state.
* **One outcome per hold.** While a hold is in progress, its state carries its token (round and
  attempt) and, once decided, its outcome. A compare-and-swap from open decides the outcome
  exactly once, while A still holds 1L[A]:
  * **success**, by whichever CPU first sees the evidence complete: B at the commit or progress
    that completes it, or A spinning;
  * **`RELATED`**, by B's acquisition of A's lock, recorded with the token's round and attempt;
  * **the bound**, by A.

  `HOLD_END` reports that one outcome, so a success and a `RELATED` never coexist. A `RELATED`
  record may follow its `HOLD_END`. A's vCPU need not run while B completes the evidence: the
  lock is held regardless.

  Two earlier forms failed live (KERNEL_UNLOCKING, SCHED-LOCK1-ACCEPTANCE):
  * In the first freeze, A read its counters and cleared the hold after its decision. A
    `RELATED` landed in between, and `HOLD_END` reported success with `related=1`.
  * The first repair let only A decide success. On x86_64 at 2 CPUs under load, B repeatedly
    completed the evidence and then needed A's lock before A ran again, so every such hold
    closed as `RELATED`.

**Grader obligations** (each failure is `reason=<obligation>: …`):
* `validity`;
* `cell-map`;
* `lock-instance` (every section and every hold, credited or not);
* `no-op-section` (the producer suppresses them, and the verifier now refuses them);
* `natural`;
* `claim-commit`;
* `claim-incarnation`;
* `run`;
* `attempt` (every attempt, before coverage);
* `progress`;
* `coverage`.

The round population (2 rounds at 2 CPUs, `2n` otherwise), the attempt limit (3), the hold bound
(4·10⁸ spins) and the commit requirement (2) are fixed in the grader; the log cannot redefine
them.

**Limits.** A claim's incarnation is confirmed only if its task runs again inside the window, so
the grader reports the confirmed count. Over the 15 qualification boots, 1480 of 1485 claims
were confirmed; the other five tasks did not run again inside the window. (§17.9 replaces this
binding with the installation that consumed the claim's wake, and reports the unconfirmed claims
by reason.)
The confirmation relies on the activation table showing the running task's address space at a
kernel entry: kernel code runs with interrupts masked except in the idle halt loop, where no task
is current. A claim for a task without an address space is bound to its commit but carries no
ASID to confirm.

### 17.9 SCHED-LOCK1-SEAL: execution bound to the installation timeline

The delivered grader (`035d0f56`) accepted two more kinds of trace that do not show what it
credited. Each was reproduced through its CLI on checksum-valid alterations of its own passing
fixture, every record written twice identically (KERNEL_UNLOCKING, SCHED-LOCK1-SEAL). They are
verifier defects reproduced with synthetic evidence, not demonstrated scheduler failures:

1. **Execution after removal from current.** A genuine section cleared the observer's current
   right after an installation, before that installation's `RUN` and `PROGRESS`; current stayed
   empty through both, and the task was restored after the hold. The grader credited both
   rounds: it checked that the named installation had existed, not that it was still the
   installation in force when the execution was recorded.
2. **No-ASID bypass.** A claim's incarnation changed to "no address space" while its task's later
   `RUN` still named its user address space. The grader exempted such claims from comparison;
   the confirmed count fell from one to zero and the trace passed.

**What `RUN` and `PROGRESS` establish now.**

* **The installation is a scheduler fact with one state.** An installation is a section that
  makes a task other than 0 current on its CPU. Per CPU, the witness keeps one word for the
  installation in force: its installing record number and its state. Two transitions leave
  OPEN, each atomic and each taken once:
  * the first observed execution: compare-and-swap OPEN → OBSERVED, at a kernel entry on that CPU;
  * the end: the section that makes the task no longer current (cleared, replaced, blocked or
    requeued) ors in ENDED under that CPU's 1L, and records `UNINSTALL`, carrying the
    installation and whether it had been observed.

  So no execution is observed after the end, and the end says whether one was observed before
  it. A later reinstallation of the same task is a new installation with its own record number;
  nothing of the old one carries over.
* **`RUN` is the first kernel entry by the installation in force.** It is taken at the trap
  entry, from the CPU's published current and the installation word, without a lock. It
  records:
  * the task;
  * the activation table's address space;
  * the entry's origin: user or kernel mode, from the x86_64 trap context (`CS`), AArch64
    `SPSR_EL1.M` or RISC-V `sstatus.SPP`;
  * the acquisition generation of the CPU's 1L, read before the compare-and-swap;
  * the installation.

  The grader requires each of these:
  * a real installation of that task on that CPU, observed once, at a generation not before the
    installation's;
  * at its record, either that installation is still in force in the replay, or the
    installation has ended and its end reports it observed (the lock-free entry's record can be
    published after the end it raced). An end reporting "never observed" refuses any `RUN` of
    it, wherever it lies;
  * a generation no later than the ending section's;
  * every end reporting "observed" has its `RUN`.

  The tick-hook `RUN` (no origin) is removed. In the `3403a1e9` qualification every `RUN` was
  already the trap entry's.
* **`PROGRESS` is the installation in force, under the observer's own lock.** It is taken in the
  observer's tick, holding its 1L, from the installation word, never by matching the task
  against the hold's earlier installations. The producer previously took the first matching
  entry of its per-hold history, which names a superseded installation after a reinstallation;
  that is repaired. Sections on a CPU and its `PROGRESS` records are all reserved under that
  CPU's 1L, so the grader checks `PROGRESS` strictly at its record: the installation it names
  must be the one in force there, with that task current. No lag is admitted.

**Claims and the task's class.** A claim is bound to the installation that consumed its wake: the
first section on the target after the commit that removes the task from the queue, when that
section installs it. Four states are kept apart:
* **confirmed:** that installation's first kernel entry came from user mode, and the claim's
  incarnation equals the address space the CPU had active. The task executed in that space,
  activated before user entry.
* **refused:** the same user-mode entry with a different address space, or with a claim of "no
  address space". A task that executed in user mode has one; the claim cannot opt out by
  changing its own class.
* **unconfirmed, with its reason:**
  * still queued at the census;
  * withdrawn without installation;
  * installed but never entered;
  * entered only from kernel mode, where the active root is not evidence of the task's own space.
* **unbound** (no staged incarnation): refused as before.

No claim of "no address space" occurred in any qualification boot (every claim and every `RUN` of
`3403a1e9`'s matrix named a user address space). The class exists in the source (`tcb.asid` is an
`Option`), so the grader keeps it. Such a claim is confirmed by nothing (no user ASID is invented
for it) and refused by any user-mode entry of its installation.

**Grader obligations** add `installation` (every end recorded, by the section that ends it, and
by no other) to those of §17.8. `run`, `progress` and `claim-incarnation` carry the checks above.
The corpus (`tests/fixtures/sched_lock1/mkcases.py`) models the producer's end records itself,
independently of the grader. Each of the four new repairs, undone alone, re-admits its
regression.

**Limits.** The timeline is the record order of each CPU's 1L, which orders its sections and its
`PROGRESS`. Only the lock-free `RUN` may lag, and only behind an end that reports it observed.
Claims whose tasks do not run again in the window stay unconfirmed and are reported by reason;
they are not failures. A kernel-mode first entry neither confirms nor refutes a class.

### 17.10 SMP3-EVIDENCE1: the SMP3 evidence contract

The RISC-V SMP3 witness (QEMU-SMP3, KERNEL_UNLOCKING) had two evidence defects left open by
SCHED-LOCK1-ACCEPTANCE and SCHED-LOCK1-SEAL. Both were reproduced on delivered `0e21b2a6` before
any change (KERNEL_UNLOCKING, SMP3-EVIDENCE1 §1). Both are verifier defects. Neither is a
demonstrated kernel failure, and no production behaviour changes to satisfy the verifiers:

1. **Shootdown verification omitted loaded-root residency.** The verifier derived "resident" from
   `current == target`. It required the decision's bit for the target CPU to equal that, and owed
   a fence only then. Production names a CPU by placement OR loaded-root residency (§16.5), so a
   CPU named by residency alone was refused as inconsistent. That covers the dispatch gap (empty
   `current`, root still loaded) and another task of the same address space. This is the
   `shoot_targets_inconsistent` verdict of `155fd8d8` and `3403a1e9`. The claim that the
   SCHED-LOCK1 per-CPU read repair eliminated that verdict stays withdrawn (§16.5).
2. **IPI verification took record order for mailbox order.** A publication is recorded after its
   `fetch_or`, an arrival after its `swap`. The other CPU can act in between, so either side's
   record can land first. The verifier paired them by record order, with one allowance for a
   second fresh publication. So it refused legal traces: a merged publication recorded after
   the arrival that consumed its bit (`ipi_merge_inconsistent`, `64c9fdcf` seq 129), and a fresh
   publication recorded after its arrival.

**The shootdown decision, as its owner consumed it.** `live_cpu_bitmap_for_asid_split` hands the
witness the four values it computes with, from inside the computation:
* `online` and `wake_only`: the candidates are `online & !wake_only`;
* `placement`: CPUs whose current task, read under that CPU's 1L, is bound to the address space;
* `loaded`: `address_space_loaded_bitmap(asid) & candidates`.

It also hands over the per-CPU current tasks it read. It still returns `placement | loaded`; the
policy, its filters and the requester exclusion are unchanged, and nothing is re-read for the
witness. `complete_unmap_shootdown_from_split` records these as `ShootInputs` immediately before
its target set (`ShootTargets`), on the requester's CPU, then the fence request and its
completion as before.

Both verifiers check, for every decision on the witness page (its P3 and P4 operations, and every
settled page):
* the inputs and the target set are recorded by the operation's requester, for the operation's
  address space and page. A decision recorded by another CPU is not the operation's decision;
* `placement` and `loaded` lie within the candidates;
* the target set is exactly `(placement | loaded) & !requester`. A missing or extra CPU fails
  (`shoot_targets_not_the_policy`), and so does naming the requester;
* `placement` agrees with the current tasks the same computation read. An empty slot contributes
  no placement; a witness task contributes exactly when its address space is the operation's
  (`shoot_placement_inconsistent`). Residency is never inferred from the mask or from `current`;
* whenever the set is non-empty, one fence request on the requester names exactly those CPUs and
  exactly their harts (CPU ids and hart ids are distinct; the map is the roles' recorded harts).
  The requester's hart must not be in it. The request must complete successfully, once, under
  its own generation, inside the operation. Then come the acknowledgement and the one
  settlement. The checks are, in order:
  * a missing fence request fails (`fence_not_requested_for_the_targets`);
  * a substituted CPU set or hart map fails (`fence_targets_not_the_decision`,
    `fence_harts_not_the_targets`, `requester_fenced_itself`);
  * a failed, missing, duplicated or other-generation completion fails (`fence_failed`,
    `fence_completion_missing`, `fence_duplicate_completion`, `fence_stale_completion`);
  * settlement before completion fails.

An empty `current` does not discharge a loaded-root obligation, and neither does another task of
the address space: the CPU is named, so it is fenced. A CPU that left the address space and
flushed (the idle-root handoff clears its `loaded` bit) is represented by its recorded inputs.
It is excluded only with positive activation evidence before the target's observation, as
before.

**Coverage is separate and comes after.** An operation that fails any obligation fails its
attempt; coverage is never considered for it. For a valid P3 attempt:
* *fenced* (the target's CPU in the set) decides what the operation owed;
* *resident* (the decision's own snapshot had the target current) decides only coverage.

The uncredited reasons, in order:
* `not_ready`;
* `off_cpu`: not fenced, with activation evidence;
* `not_current`: fenced and completed, but the target was not current there. This covers the
  dispatch gap and another task of the address space;
* `interfered`.

P4 operations report `resident`, `off_cpu` or `not_current` and stay obligations.

**The mailbox protocol.** For one (source, target) pair, bit `source` of the target's mailbox is
set only by the source's `fetch_or` (`send_reschedule`, or `kick_self` for its own bit). It is
cleared only by the target's `swap` (`take_arrival`, after clearing SSIP). These are the
linearization points. Their modification order alternates:
* a **fresh** publication (bit 0 → 1) opens a group;
* any **merged** publications (bit already 1) join it;
* the next swap that sees the bit **consumes** the group (1 → 0).

So the k-th fresh publication of a pair opens group k, and the k-th consumption takes exactly
group k. Each side numbers its own events from its own operation:
* the publisher puts the group in its record (`IpiPublished.f[4]`), from its `fetch_or`'s result;
* the consumer records each consumed source bit right after its arrival (`IpiConsumed`: source,
  ordinal), from its swap's result.

No lock, no witness serialization and no masking change is involved. The legal interleavings are
all accepted:
* fresh, then its consumption;
* coalescing: fresh, merged…, one consumption;
* a new fresh publication after a consumption (a new group);
* either side's record landing first: a fresh or merged publication recorded after the arrival
  that consumed its group, or a fresh publication recorded between the swap that consumed the
  previous group and that swap's arrival record;
* empty arrivals: a request whose bit an earlier swap had already taken;
* both directions independently, and the self-kick pair.

**Accounting** keeps apart:
* publications (fresh and merged);
* firmware requests and their results;
* hardware arrivals (empty ones included);
* consumed source bits.

Both verifiers refuse, with the same codes and in the same order (one scan in record order, then
the population totals, then the hart check):
* a fresh publication that does not open its sender's next group, or a merged one outside its
  current group (`ipi_group_inconsistent`: stale or substituted identities);
* a firmware failure;
* an arrival whose consumption records do not follow it one for one, in order, or that skip an
  ordinal (`ipi_consumption_unbound`: missing consumption, wrong source);
* a group consumed twice (`ipi_duplicate_attribution`);
* a consumption of a group never opened (`ipi_unexplained_arrival`);
* a group never consumed (`ipi_undelivered`: a lost publication);
* more arrivals on a CPU than successful requests to it;
* a publication naming another hart than its target's.

**What a wake earns.** A wake is attributed to the arrival that consumed its group, found by group
and ordinal, never by record order. A consumption recorded before the waker's own preceding step
cannot be the wake's (`ipi_attribution_inconsistent`). If the wake opened its group (fresh), the
attribution is unique. If it merged into a group another publication opened, the arrival is not
uniquely its own; that is no failure, but it earns no coverage:
* P1 counts it apart (`p1_merged`), never as an IPI-driven dispatch;
* P2 grades it `merged_publication`.

The fixed thresholds are unchanged. A population violation is never forgiven for coverage.

**The two verifiers are one contract.** `smp3_record.rs` (which the kernel runs at its dump) and
`scripts/grade-riscv64-smp3-witness.py` (independent, from the raw sealed records) check the same
obligations in the same order, with the same codes. `tests/smp3_evidence_differential.rs` runs
the production Rust functions and the grader's records-only CLI on every case of a shared corpus
(`tests/fixtures/smp3_evidence`, built from a real boot record by named edits that keep each
CPU's program order). They must agree on acceptance, the first violated obligation and where,
every count and every graded attempt, and each case's verdict is stated independently in the
corpus builder.

**What stays unconfirmed.** QEMU shows no architectural barrier or timing. The record establishes
the order of each CPU's own operations and the mailbox causality above. It cannot show:
* which firmware request raised a given SSIP; with coalescing, that is unknowable from either
  side;
* that a completed SBI remote fence retired a translation on real hardware. Completion is the
  pinned OpenSBI's answer, and staleness is observed only as QEMU models TLBs.

---

## 18. KTHREAD1: independent kernel threads (cooperative)

KTHREAD1 adds kernel threads to production on x86_64, AArch64 and RISC-V, with no knob. A kernel
thread is a privileged continuation with its own stack, scheduled by the ordinary GP scheduler and
switched only at explicit scheduling points. Kernel-mode execution stays non-preemptive:
interrupts are taken while a kernel thread runs, serviced, and returned to the interrupted
instruction; a pending reschedule is honoured at the thread's next scheduling point. No RT
scheduling, partition window, budget, donation, inheritance, migration or asynchronous kernel
preemption is added. Code: `src/kernel/kthread.rs` (pool, state machine, scheduling points, wait
owner), `src/arch/kthread.rs` and `src/arch/<isa>/kthread.rs` (switch, first entry, vectors).

### 18.1 Ownership (base `298c591b` → KTHREAD1)

| Concern | Existing owner (kept) | KTHREAD1 addition |
|---|---|---|
| Creation / placement | user: `task_enqueue` planner → `enqueue_with_priority` under the target CPU's 1L → `notify_enqueued` | `KThreadPool::create`: slot from the free list (pool lock), incarnation and first frame written while Reserved (no id, no queue names it), then enqueue + Ready in ONE 1L section of the home CPU, then `notify_enqueued`; refused placement returns the slot at once |
| Run queues | `PriorityScheduler` per CPU under 1L | kernel-thread ids share the queues. The unfiltered dequeue/peek (`dequeue_highest`, `peek_highest`, the preferred-handoff scan) skip them in place |
| Balanced placement | `least_loaded` over each CPU's published load (queued + current) | the load counts user tasks only: a kernel thread is pinned to its home and runs cooperatively, so its passing presence in a queue does not steer the permanent home chosen for a user task. Unchanged when no kernel thread is queued |
| Selection | `queue_advance_select_step_split` (acceptance-filtered) | the filter admits a kernel thread by the pool's predicate (Ready, this incarnation, this home, no kernel-thread stack resident here); the step RUNS a selected kernel thread and selects again, so every queue-advancing drain (FutexWait, Yield, timer/IPI idle advance, D2 recv/send, U9-QA commit) runs kernel threads and still sees only user/idle outcomes |
| Current install | `d6_genuine_mark_running_via_task_seam` (TCB) | `dispatch_selected`: Ready→Running under the home 1L (confirmed current), quantum reset; no TCB, no ASID |
| Context | user `UserRegisterContext` + async-preempt tag in the TCB | `KSwitchContext` per slot and a dispatcher context per CPU: callee-saved + sp + return address |
| First entry | `enter_user` / exact-token resume | trampoline → `yarm_kthread_first_entry` → interrupts enabled → body → `exit` |
| Idle | diverging per-CPU primitive | unchanged; a CPU with only blocked kernel threads idles through the existing typed outcome |
| Block / exit | `block_current_exact`, `task_transition` | `block_current_exact(ktid)` under the home 1L with the slot state, then switch to the dispatcher |
| Kernel-origin interrupts | idle boundary or fatal (§1.9) | while a kernel thread runs, its CPU's vector base names kernel-thread vectors (RISC-V `stvec`; x86_64 a copy of the production IDT with the timer and 0xF1 gates replaced; AArch64 `VBAR_EL1`); timer and reschedule interrupts are authenticated and serviced on the thread's stack; every other trap is kernel-fatal |
| Stacks | per-CPU trap stacks, idle anchor | 32 stacks × 16 KiB reserved in `.bss`; the residency record (`running[cpu]`) is cleared only after the switch away; reclamation only by the dispatcher |
| Address space | `activate_asid` on every user resume; `leave_user_root` | the dispatcher leaves any user root before entering a kernel thread; residency bookkeeping (`ACTIVE_ASID`) therefore never names a CPU running one. x86_64 records its kernel root when secondary bring-up starts, so the root exists with one CPU |
| IRQ masking | trap context masked; `SpinLockIrq` saves/masks | a kernel thread's body runs unmasked; kernel-owner calls run in a `KMasked` section; a switch requires interrupts enabled and no section open |
| Preemption state | per-CPU quantum under 1L; clock on CPU 0 | a timer interrupt on a kernel thread ticks the same quantum and records `need_resched`; a reschedule IPI records it too |
| Executing CPU | RISC-V from the trap-stack sp; AArch64 `TPIDR_EL1`; x86_64 APIC map | RISC-V: `riscv_executing_cpu` resolves a kernel-thread stack to the CPU whose residency names its slot (repair, §18.6) |

### 18.2 Storage, identity, lifecycle

* Capacity `KTHREAD_CAPACITY = 32`; stacks `KTHREAD_STACK_BYTES = 16 KiB`, page-aligned slots,
  16-byte-aligned initial stack pointer; one static array per image (`KSTACKS`, 512 KiB of
  `.bss`, zero-initialised, never allocated at run time). The pool itself lives in
  `SharedKernel::kthreads`, initialised with the boot singleton.
* Id = tag `0x4B54` ≪ 48 | generation ≪ 16 | slot. User thread ids are small counters and never
  carry the tag. The generation is written before the slot leaves Reserved, so a stale id fails
  every check (`wake` → Stale, `state_of` → None) against a later incarnation.
* States: Free → Reserved → Ready ⇄ Running → (Blocked → Ready) … → Exited → Free. Every live
  transition is made under the home CPU's 1L with the queue change it implies.
* Exhaustion: `create` returns `Exhausted`, changing nothing. A refused placement (offline,
  wake-only, queue full) returns the slot immediately; that generation is never valid.
* A returning body reaches `exit`. The thread never frees its own stack: the dispatcher reclaims the
  slot after the switch away, once the slot is Exited, in no queue, not current and not resident.
* Stack use is MEASURED from the creation paint (`stack_high_water`) — observed depth, not a proven
  bound. **No guard page.** RISC-V runs the kernel space in Bare translation (`satp = 0`): there is
  no page table in which a page could be made non-present. x86_64 maps the kernel image window with
  2 MiB pages in the boot `PD` shared by every root, and AArch64 with block mappings; a 4 KiB guard
  needs splitting those shared kernel mappings, which KTHREAD1 does not do. Overflow is therefore
  not caught by hardware on any port (a canary would not be equivalent and is not claimed).
  *Superseded by KTHREAD-CLOSURE1 Stage C (§18.10.3): stacks now run in a guarded window.*

### 18.3 Scheduling points, deferral and safety

* Switches happen only in `yield_now`, `sched_point` (yields iff `need_resched` was set), a wait's
  park, and `exit`. A thread never switches inside a syscall, a lock, or an interrupt.
* Switch-safety check (`KThreadCtx::switch_check`), refused through `KTHREAD_SWITCH_REFUSED`:
  interrupts must be ENABLED (so no `SpinLockIrqGuard` — every one masks — and no interrupt context),
  no `KMasked` section open, this CPU's residency names the caller, the stack pointer is inside the
  caller's own stack, and the slot holds this incarnation as Running. A refusal changes nothing.
  Not covered mechanically: a plain (non-masking) `SpinLock` guard held with interrupts enabled —
  no kernel-thread operation takes one outside a masked section, but nothing counts them.
* Flags and per-CPU state: both sides of every switch run masked. The thread saves its interrupt
  state, masks, switches, and restores it when dispatched again; the dispatcher switches masked
  under its own section. Kernel threads never migrate, so the per-CPU base (AArch64 `TPIDR_EL1`,
  x86_64 `IA32_GS_BASE`, RISC-V `sscratch`) is the CPU's own and is never written per thread.
* IRQ mask, preemption eligibility and SMP ownership are separate: the mask is the CPU's; the
  eligibility is `need_resched` + an explicit point; ownership is the home CPU's 1L.
* No lost wake at the boundary: `need_resched` is swapped at the point with interrupts enabled; an
  interrupt after the swap sets it again for the next point.
* Cooperative limitation: a kernel thread that does not reach a scheduling point keeps its CPU; user
  tasks and other kernel threads of that CPU wait. No latency bound is claimed.

### 18.4 Kernel-origin interrupts

Accepted only when the interrupted stack is a pool stack, the slot's home is the CPU the hardware
names (RISC-V: `sscratch` is exactly that hart's canonical trap-stack top; x86_64: APIC id map;
AArch64: `TPIDR_EL1`), that CPU's residency names this slot, and the slot holds the resident
incarnation as Running. Otherwise `KTHREAD_IRQ_UNAUTHENTICATED` (fatal). The entry saves every
general register and the interrupted PC/status on the thread's stack and restores them exactly
(`sret` / `iretq` / `eret`). The handler never allocates, never touches user FP/TLS, and never
schedules; the timer and reschedule paths never log and take only the CPU's 1L (interrupt-safe).
Timer: the split route's tick,
acknowledgement and re-arm, plus `need_resched` on quantum expiry. Reschedule: RISC-V consumes the
mailbox (`take_arrival`, origin `KernelThread`); x86_64 continues into the production 0xF1 handler
(wake accounting, TLB-mailbox acknowledgement, EOI); AArch64 claims and completes the SGI. Idle stays
distinct: kernel threads never run at the idle anchor and the idle vectors are untouched.

Device interrupts (KTHREAD1-ACCEPTANCE §2, §18.9). An authenticated device interrupt is settled by
the owners the user and idle origins use, then the thread resumes and the reschedule waits for its
next scheduling point (`KThreadPool::note_device_interrupt`):
* RISC-V: the kernel-thread vector is a claim entry owner of its own, disjoint by origin from the
  U-origin bridge and the witness build's idle-origin entry. It reads the PLIC claim once
  (reachability by the walk of the ACTIVE `satp`, as the other owners: an unreachable or empty
  claim settles with nothing completed) and hands it to `settle_riscv_external_claim`, whose
  bridge owner writes the one completion.
* AArch64: a device SPI goes through `settle_external_interrupt_at_bridge` with the single-step
  completion (inert on this port); the bridge then writes the claim's one `GICC_EOIR`. Any other
  private interrupt (SGI/PPI) besides the timer and the reschedule SGI stays fatal.
* x86_64: the kernel-thread IDT routes every external line above the timer (0x21..0x5F) to a
  device bridge that settles through the same owner; its single step is the one LAPIC EOI. Before,
  those vectors kept the production gates, whose dispatch saw a nested trap and halted.

The device path delivers through `deliver_external_irq_split` (the IPC lock is a `SpinLockIrq`, so
a thread running with interrupts enabled holds none of it) and logs through the settlement's
markers (the console locks mask interrupts too). A refused delivery (a full notification queue) is
reported (`KTHREAD_DEVICE_IRQ_DELIVERY_REFUSED`) and the claim is completed anyway, as on the user
path. Device-register reachability: RISC-V walks whichever translation is active when the interrupt
arrives (the root the CPU held when the thread was entered); an unreachable claim register settles
as `Unavailable` with nothing completed, exactly as on the user path, and in the live cell every
kernel-thread claim was reachable. AArch64 and x86_64 reach the GIC/LAPIC/I/O APIC through the reserved privileged mappings every root
carries. The claim lives only from the vector's claim to its completion inside that one handler; a
kernel thread entered from an exception's drain never inherits it (AArch64 completes that claim
before the thread is entered, §18.4 above).

Entering a kernel thread from inside an exception: the dispatcher runs within the selection step of
the trap that selected it. On AArch64 that exception's GIC claim is completed before the thread is
entered (otherwise the running priority would hold off every timer and SGI until the vector tail);
the tail completes the claim only if it is still in flight, so each claim is completed exactly
once. On RISC-V and AArch64 an AP's parked timer is re-armed before the thread is entered.

### 18.5 Waiting

`KWaitQueue::wait_until(ctx, cond)`: the condition is evaluated under the queue's lock and the
waiter registers before releasing it; a waker changes the inputs and then `wake_all`, which takes
the same lock. A wake that reaches a registered thread before it parks sets `wake_pending` under the
home 1L, which the park consumes in the same 1L section that would block. Every return re-checks.
Covered: wake before registration, during park, after block, duplicate (one placement), stale
(generation), cross-CPU to an idle target (enqueue + IPI), exit/reuse with an old wake outstanding
(`wake_pending` reset at creation). No user ABI, IPC or capability change.

A wake is never refused for capacity (KTHREAD1-ACCEPTANCE §1). On the KTHREAD1 base `wake_all`
took the registration and then lost the waiter when its enqueue was refused (`QueueFull`): it
stayed Blocked with no owner. Each priority queue now reserves room for every kernel thread: a user
push is refused at `MAX_RUN_QUEUE` entries as before (kernel-thread entries count against it), a
kernel-thread push may use `KTHREAD_CAPACITY` more. A kernel thread is queued only on its home CPU
and at most once, so the reservation is a static bound, and a refusal for a Blocked live
incarnation is a broken invariant that fails closed (`KTHREAD_WAKE_INVARIANT`). `KWake::Refused` is
gone; no caller retries, spins or drops.

### 18.6 Re-audit of earlier assumptions

Every earlier assumption that "kernel mode is idle or a bug" was re-read against kernel threads.

| Area | Finding | Disposition |
|---|---|---|
| SMP3 mailbox / consumption windows | A reschedule IPI landing on a kernel thread is consumed by the same `take_arrival` (clear `SSIP`, swap the mailbox once) with origin `KernelThread`; the publication-before-notification order is unchanged. The woken work is dispatched at the thread's next scheduling point instead of at a user return. | holds |
| Per-CPU trap scratch | RISC-V `sscratch` is never written by the kernel-thread vector (it stays this hart's canonical trap-stack top and serves as the hardware identity). The drains' per-CPU deferral cells and the RISC-V resume decisions are set before / published after the selection step, never touched by a kernel thread or its interrupt handler. x86_64 `TRAP_DISPATCH_DEPTH` stays at the enclosing trap's value. | holds |
| Executing CPU on RISC-V | `riscv_executing_cpu` derived the CPU from the stack pointer's trap-stack region and named the boot CPU for any other stack, so `notify_enqueued` from a kernel thread on a secondary would have announced from the wrong CPU. | **repaired**: a pool stack resolves to the CPU whose residency names its slot |
| Current / root publication | While a kernel thread runs, its id is `current` (mirror included); it has no TCB and no ASID, so every consumer that maps current → task → ASID (shootdown targets, residency) finds nothing; `leave_user_root` already released `ACTIVE_ASID`. | holds |
| Logging and nesting | The kernel-thread interrupt path never logs and does not nest (hardware masks on entry). Thread bodies may log with interrupts enabled: the printk drain lock is interrupt-masking. | holds |
| Lock rank and IRQ restore | 1L and the printk drain lock are `SpinLockIrq` (save/mask/restore to the caller's state). The interrupt handler takes only its own CPU's 1L, which the interrupted thread cannot hold with interrupts enabled. Orders: wait-queue lock → 1L; free-list lock never nested with 1L; reclaim takes 1L then the free list, sequentially. | holds |
| Coherent-view operations | `lock_all` takes every 1L ascending; a kernel thread holds only its home 1L, briefly and masked. | holds |
| A parked call resumed on its own trap | The selection step now runs kernel threads, so the outgoing task's own blocking call can complete (a delivery, its deadline) while its drain is still selecting, and the drain can pick it. The bridge sees no task switch and installs the trap's provisional return. x86_64 already adopted the restored lanes (AP-SCHED4); RISC-V did not, and a deadline receive returned `WouldBlock` instead of `TimedOut` (RISC-V `-smp 8`). AArch64 publishes only a parked completion record, consumed at its resume boundary; its self-resume route was not separately exercised (AArch64 `-smp 8` passed). | **repaired** on RISC-V: the same-task arm adopts the restored lanes when an exact-token resume on this trap named the frame's owner and no completion consumer encoded the result |
| D2 drains on RISC-V | `NoneAcceptable` with nothing current returns through the stale frame (F1). Triggered in KT1 development when only kernel threads were queued; the trigger is gone (every selection now runs kernel threads). | **recorded, not repaired** (pre-existing; see F1) |

### 18.7 Evidence contract

**Deterministic (hosted).** `src/kernel/kthread_tests.rs` (20 tests) runs the production pool and
the real x86_64 switch on two hosted CPUs: tagged incarnation-exact ids, bounded creation and
exhaustion, refused placement, slot reuse against stale ids, alternation with intact stacks,
exit and reclamation by the dispatcher, measured stack use, every wait interleaving of §18.5
(including cross-CPU and exit/reuse with a wake outstanding), the switch-safety refusals (guard,
masked, foreign context, non-resident, wrong stack), a pending reschedule honoured only at the next
point, unfiltered selection never returning a kernel thread, balanced-placement load counting
user tasks only, no TCB or user root, and the drain
owner running kernel threads while reporting only user or idle outcomes. Interrupt
authentication is checked hosted against the right CPU, another CPU and a non-pool frame; the
vector entry and return are exercised live only (§18.4). KTHREAD1-ACCEPTANCE adds 13 tests (33 in all): eight
for the wake reservation (§18.5), one for timeout delivery while kernel threads run, and four for
the device-interrupt routes (§18.9); the D2 settlement tests are in
`src/kernel/boot/d2_settle_tests/tests.rs`.

**Live (QEMU, all three ports).** Feature `<isa>-kthread1-witness` (default-off; it also enables
the AP-scheduling witness, whose ordinary user workload runs alongside) builds
`src/kernel/kthread_witness.rs`. A director on CPU 0 declares the population and creates, per CPU,
a sleeper and two alternators, plus a waker. Alternators spin with patterned registers until an
interrupt of their own lands, check their private stack, and yield with a callee-saved check. One
alternator per CPU holds its CPU until another CPU wakes the sleeper there; it records its
decision input (reschedule pending) before its scheduling point. Then come the probes (a masked
section, an interrupt-masking guard, a lost wakeup, a stale id against the same slot's next
incarnation), create/exit/reuse cycles and pool exhaustion. Each record is written BEFORE the
action it describes when the action can be observed elsewhere (wake request, decision, reclaim),
so record order never contradicts causality. Records sit in per-CPU rings with one global sequence.
The set is dumped twice, because the console is shared with raw byte writers that take no line
lock (AArch64 `activate_asid`'s progress bytes); each line, the `KT1_SEAL` that closes each pass
included, carries an FNV-1a checksum.

`scripts/grade-kthread1-witness.py` grades validity (checksums, a contiguous sequence, the seal)
before coverage, and only from the sealed records. A damaged line counts for nothing and is never
repaired; a record whose every copy is damaged is missing, and the run is invalid. The coverage obligations are listed in its
header; each is required on every CPU of the declared population. `tests/kthread1_witness_grader.rs`
pins it: a real record set (`tests/fixtures/kthread1/base.rec`) passes, and named alterations are
refused, each for its own reason. KTHREAD1-ACCEPTANCE replaced the validity-then-coverage grade with a
lifecycle replay ahead of coverage, re-captured both fixtures, and added the one-CPU rules (§18.9). `scripts/qemu-kthread1-witness-smoke.sh` binds the image through
BUILD-GATES1 and prints `KT1W_SEAL`. Results are in the KTHREAD1 record of
`doc/KERNEL_UNLOCKING.md`.

**What the evidence does not show.** QEMU timing is not hardware timing. Stack depth is observed,
not bounded. No latency, fairness, starvation-freedom or WCET property of kernel threads is
established, and nothing here is a certification claim.

### 18.8 Limitations

* Cooperative only: no asynchronous kernel preemption (SC-KT-4). A kernel thread that never
  reaches a scheduling point keeps its CPU.
* No guard page on any port (SC-KT-1, §18.2). *Closed by KTHREAD-CLOSURE1 Stage C, §18.10.3.*
* No migration: a kernel thread runs only on its home CPU.
* A plain non-masking `SpinLock` held across a scheduling point is not detected (SC-KT-8).
  *Closed by KTHREAD-CLOSURE1 Stage B, §18.10.2.*
* Kernel threads run inside the selection step of the trap that selected them, on their own
  stacks. The enclosing trap resumes after the CPU has no runnable kernel thread left.
* No budget, priority beyond the GP levels, partition or donation (SC-KT-12, RT-SCHED1).
* No production subsystem uses kernel threads yet. The mechanism is in every build; only the
  witness creates threads.
* F1 (RISC-V D2 drain `NoneAcceptable` with nothing current) is repaired by KTHREAD1-ACCEPTANCE
  §3; one-CPU coexistence is shown by its §5 (§18.9).

### 18.9 KTHREAD1-ACCEPTANCE: repairs and the corrected evidence claims

Five acceptance items on the KTHREAD1 head `40132e1a`. Each defect was reproduced through the
production owners on that base before its repair; results and every failed candidate are in the
KTHREAD1-ACCEPTANCE record of `doc/KERNEL_UNLOCKING.md`.

| Item | Defect on `40132e1a` (owner) | Repair |
|---|---|---|
| §1 wake refusal | `KWaitQueue::wake_all` took the registration, `pool.wake` was refused `QueueFull`: the thread stayed Blocked with no owner; freeing capacity and a second `wake_all` resumed nothing (`kthread.rs`, `scheduler.rs` `RingQueue::push`) | per-priority room reserved for every kernel thread (§18.5); a refusal for a Blocked live incarnation fails closed; `KWake::Refused` removed |
| §2 device IRQs | RISC-V vector halted on SEI; AArch64 completed then panicked; x86_64 device vectors reached the production gate and halted as a nested trap (`arch/<isa>/kthread.rs`, x86 `descriptor_tables.rs`) | each vector settles through the existing claim/delivery/completion owners and returns to the thread (§18.4) |
| §3 F1 | both RISC-V D2 drains fell through a refusal (no acceptable candidate, rolled-back mark) to `ReturnToCurrent` with nothing current: an `sret` through the blocked caller's stale frame; the send drain published no provenance for a clean idle (`arch/riscv64/trap.rs`) | a refusal settles as typed `EnterKernelIdle { QueueAdvanceNoIncoming }` with its reason; the send drain's clean idle publishes `IpcSend` provenance; torn stays fatal |
| §4 grader | the delivered grader passed a set with every dispatch record deleted, one with all but one final deleted, and one with an interrupt appended for a reclaimed thread | a lifecycle replay (below) validates every event before coverage is awarded |
| §5 one CPU | the timeout pipeline ran only from trap epilogues: a user deadline starved while kernel threads stayed runnable (`kthread.rs` `dispatch_selected`) | every return from a kernel thread to its dispatcher runs `run_due_ipc_timeout_work` (masked, no lock held, cursor-bounded) |

**Lifecycle events: what each record is evidence of** (producer `kthread.rs` /
`kthread_witness.rs`, grader `scripts/grade-kthread1-witness.py` `replay`):
* `create` — the incarnation exists with this role, home and stack. Written inside
  `KThreadPool::create` before the enqueue, so nothing about the incarnation can precede it. A
  creation is a committed transition, not an intent: a refused creation writes nothing.
* `dispatch` — entry into execution on the home CPU (residency set, state Running), written
  immediately before the switch into the thread.
* `switch` — switch-away completed: the dispatcher has the CPU back and residency is cleared
  (f2 must be 0); reason yield, block or exit.
* `reclaim` — the slot returned to the free list after the exit switch, written before the slot is
  published, so no reuse can precede it.
* in-thread records (`run`, `yield`, `decide`, `resched`, `blip`, `woken`, `irq`, the lost-wake
  probe) — written by the thread, or by an interrupt it took, while it runs: each must fall inside
  one of its own running intervals on its home CPU.
* `final` — the director's observation at the end, carrying the role the thread was created with.
  "Gone" may precede the `reclaim` record (the slot is free before the record is written) but never
  the exit switch.

The director is the one thread with no `create` record: it declares itself as record 1 and is
exempt from the interval checks by that identity alone. The replay rejects impossible events
(an unknown or stale incarnation, a dispatch off home or while running, a switch while not running,
reclaim before the exit switch, reuse before reclaim or without a newer generation, a stack that is
not the slot's, an in-thread record outside its own interval, a duplicate final, a second director)
and reports missing ones (a created thread never dispatched, never reclaimed, or without a final).
Required populations derive from the anchored contract (capacity 32, stack 16 KiB, 5 rounds, 6
cycles) and the create records, not from a role field a later record reports. Transport redundancy
is unchanged: identical copies are allowed, one damaged copy is recovered from its intact twin,
conflicting valid copies, missing records and inconsistent seals fail.

**One-CPU coexistence** (§5). P, the AP-scheduling witness's user task, runs an S1 phase whenever
its CPU has no secondary: round k stores `k·0x9E3779B97F4A7C15 ⊕ 0x5151000000005151`, reads it back
and reports the value, then receives on an endpoint with a real deadline (NR 5), which must end
TimedOut. Each step is recorded from P's own DebugLog entry, authenticated by the trap path (TID and
ASID). The grader requires user rounds interleaved with kernel-thread turns, every receive timed
out, and at least one deadline delivered while kernel threads ran: kernel-thread records between
the arm and the timeout, more after it, no idle arrival in between, the deadline elapsed, and P's
next round after it.

**Device interrupts on a kernel thread** (§2). Default-off `kthread-irq-witness`, layered on each
port's UART witness, adds items 9..=12 to its eight idle/user items. A witness thread opens the
port's gate from a masked section and unmasks inside a register-patterned spin, so the device
interrupt is taken on that thread. `scripts/grade-kthread-irq-witness.py` requires twelve items
received exactly once with the bound label and the exact data, four kernel-thread entries each
naming the witness thread's incarnation and the gate opened for that item with the interrupted PC
inside the spin (from the ELF symbol table), every patterned register intact, one device interrupt
per item, a reschedule left pending and the thread resumed after its scheduling point, the order
injection → entry → thread record → receiver record, the port's own completion accounting (12
claims, 12 completions, 12 bytes; idle and user origins still 4 and 4), timer interrupts on kernel
threads after the last item, the post-disable user phase, and nothing fatal.

**Still open, not closed by this package:** no guard page on any port (SC-KT-1); the stack-depth
bound is not established (observed use is not a bound); a plain non-masking `SpinLock` held across
a scheduling point is not detected (SC-KT-8); cooperative only (SC-KT-4); no migration; QEMU timing
is not hardware timing; no latency, fairness or WCET property is claimed.

### 18.10 KTHREAD-CLOSURE1: the closure package

Five closures on the KTHREAD1-ACCEPTANCE head `a7da04f1`, delivered in stages, each qualified on
its own (records in the KTHREAD-CLOSURE1 record of `doc/KERNEL_UNLOCKING.md`). Cooperative
scheduling, fixed CPU placement, user scheduling and FP preservation, no-FP enforcement, broad-lock
retirement and the VM invalidation guarantees are unchanged.

#### 18.10.1 Stage A: evidence contracts

| Item | Hole on `a7da04f1` (reproduced through the real CLI or verifier) | Closed by |
|---|---|---|
| A2 one owner per CPU | the replay checked each thread's own interval, not the CPU's: thread B's dispatch moved before thread A's switch-away on CPU 0 passed; the director was exempt by identity | every record carries the CPU's execution stamp; the replay keeps one owner per CPU (below) |
| A2 timeout rounds | arms were indexed by round (a duplicate silently replaced the first) and any one delivered-looking round earned coverage: round 2's result moved before its arm passed | every round is validated before any coverage is awarded (below) |
| A3 SMP2 race | `sgi_unexplained_arrival`: the kernel and host verifiers let one arrival consume every earlier send of its pair, so two sends delivered as two arrivals left the second unexplained (4 of 16 fresh `a7da04f1` boots) | the per-pair rank rule, one corpus for both verifiers (below). No production defect: the order is legal |
| A3 SMP2 witness timing | under host load the witness itself raced: a P1 reply sent before its target CPU parked, a P2 call sent before its target was resident (or held for a fixed delay instead of until the SGI arrived), and a TLB-round target preempted by its timer failed the boot (base `a7da04f1` loaded: 11 of 20 not ok in run 1, 13 of 20 in run 2) | handshakes and void rounds (below). No production defect: every observed order is legal |

**The execution stamp** (producer `kthread_witness.rs` `record`, default-off). Every KT1 record
carries `res` (the kernel thread resident on the record's CPU, `KCpu.running`, 0 = none) and `ord`
(the CPU's kernel-thread dispatch ordinal, `KCpu.dispatches`), read in the same masked section as
the record's sequence number. Every record of a CPU is written on that CPU, so a CPU's records are
in its program order. `dispatch_selected` sets the resident and advances the ordinal before the
dispatch record, and clears the resident before the switch record.

**One execution owner per CPU** (grader `replay`). A record with a new ordinal opens an interval.
A dispatch must open one, with itself resident; until the CPU's next ordinal every record belongs
to that interval and must name its owner as resident (in-thread records, interrupts, the waker's
wake requests); the switch-away must be by the owner, and an interval may not end without it;
ordinals never run backwards. The director's dispatches are not recorded (it polls by yielding),
so an interval with no dispatch record is the director's and only the director may be resident in
it: its records are checked like any other, and none is exempt by identity. User records require
nothing resident and no kernel-thread interval open; a reclaim requires the CPU unowned; reuse
still follows retirement (KTHREAD1-ACCEPTANCE).

**Every user timeout round is valid.** P runs work(k) → arm(k) → timeout(k) → work(k+1), one system
call at a time, so that is the only legal sequence: each step once, rounds consecutive, one address
space, the deadline elapsed, the result TimedOut. Recording starts when the director is created,
asynchronously to P, so the first recorded round may begin at its arm or its result (and earns no
coverage); the director stops P's phase before recording ends, so the last round may end after its
work or its arm. That is valid unfinished work. Any other gap or repetition is an impossible
completed operation and fails, whatever other rounds deliver. Coverage (a deadline delivered while
kernel threads ran) is then counted from valid rounds only.

**SGI population** (kernel `smp2_record::check_sgi_population`, host
`scripts/smp2_sgi_population.py`). A send is recorded before its `GICD_SGIR` write and an arrival
after its `IAR` read. GICv2 keeps an SGI pending per (target, source): writes coalesce while it is
pending, and a write after the acknowledgement arrives again. Per (source, target), the k-th arrival
needs at least k sends recorded before it (else unexplained), and every send must be recorded
before the pair's last arrival (else undelivered); each arrival needs exactly one completion of its
own token before the target's next arrival. Arrival failures are reported before undelivered sends.
Both verifiers run the same 17 independently specified cases
(`tests/fixtures/smp2/sgi_population.cases`): coalescing, re-delivery, both directions, a self
kick, and each failure kind.

**SMP2 witness handshakes** (`smp2_witness.rs`, witness only; ported from QEMU-SMP3-SEAL). Each P1
call and reply waits, bounded and without a lock, until its target CPU is parked
(`wait_until_parked`). A P2 call waits until its target task is resident and the helper is parked
(`p2_ready`), and the target's window is held by the new `S_P2B_SENT` / `C_P2A_SENT` step until
that CPU has taken the call's SGI (`p2_await_arrival`, per (target, source) arrival counters),
replacing a fixed delay. Met and timed-out counts are printed on `SMP2_SYNC_P2`; a timeout is
reported, never treated as met.

**Void TLB rounds.** A serial TLB-round target that no longer reads its primed probe value after
the window had its translations reloaded: it was switched out during the round (measured: a timer
preemption under host load), so the round shows nothing about remote invalidation. It reports
`S_ROUND_VOID` / `C_ROUND_VOID` and the protocol continues. Both verifiers (kernel `smp2_record`
`tlb_round` / `tlb_coverage`, and the smoke grader) still require the requester's whole operation
(arm, probe repoint, invalidation and its own acknowledgement, displacement, settlement), exactly
one of observation or void, on the target's CPU, after the completion; a void counts for nothing,
and each direction needs one valid round. The void is self-reported by the witness task; that is
why it can only lose coverage, never earn it.

**KT1 workload placement (RISC-V).** The KT1 boots' user work is the AP-scheduling workload. Its
RISC-V program now tops its phase-A spinners up through ordinary placement until one has started
on CPU 0 and on every expected secondary (`P_W_COVER`), as the AArch64 program already did: an
8-hart boot placed none on CPU 0, phase A could not finish, and the kernel-thread window had no
user work.

**KT1 user progress.** A user task resumed from idle (`apsched_witness::note_idle_dispatch`) is a
user dispatch for the per-CPU progress check, as is one marked by the mark seam (an 8-CPU AArch64
boot otherwise reported `no_user_progress` for a CPU whose user work only ever resumed from idle).

#### 18.10.2 Stage B: plain locks at scheduling points (SC-KT-8)

**The hole on `a7da04f1` (unchanged through Stage A).** A plain `SpinLock` masks nothing, so `switch_check`'s
`irqs_enabled` test could not see one: a kernel thread holding a plain guard could yield, block or
exit, leaving the lock held by a thread that is not running (a deadlock for the next acquirer on
that CPU, and an exit that leaks the lock forever).

**Audit of every lock and guard mechanism reachable from kernel threads and their interrupt
handlers.**

| Mechanism | Masks interrupts | Scheduling point under it |
|---|---|---|
| `SpinLockIrq` and every guard built on it (per-CPU 1L `CpuSchedGuard`, `CpuAdmissionGuard`, `SchedAllGuard`, the pool's free list, wait queues, IPC, VM, printk drain, AArch64 console, slab classes) | yes | refused `irq_masked` (unchanged) |
| `KMasked` (a kernel thread's masked section) | yes | refused `guard_held` (unchanged) |
| `SpinLock` (plain; production users: the per-port last-invalidated-ASID records, the x86 CPU-identity writer, the boot command line, runtime and syscall transaction locks, the server-death token) | no | **refused `plain_lock_held` (new)** |
| RISC-V console line lock (hand-rolled) | yes, for the whole hold | the hold contains no scheduling point; any attempt would be `irq_masked` |
| boot-entry IRQ-description and staged-RAM locks (hand-rolled) | — | boot only, released before any kernel thread exists |
| one-shot claims and flags (`CONSUMED`, x86 fatal-log latch, audit/first-trap flags) | — | not locks: never released, nothing waits on them |
| syscall staging-buffer claim | — | syscall paths only; never held by a kernel thread |
| userspace allocator lock (`yarm-freestanding-alloc`) | — | not linked into the kernel |
| startup-slot test guard (`yarm-user-rt` `runtime::startup_slots_exclusive`, VFS-RING1 recovery) | — | `cfg(not(target_os = "none"))`: hosted builds only, held only by hosted tests; audited in KERNEL_UNLOCKING.md |

The set of hand-rolled sites is pinned (`tests/kthread_plain_lock_scope.rs`): a new one fails the
guard until it is audited here.

**The rule.** Every plain guard is counted against the kernel-thread stack it was taken on, and
released against that same stack. Attribution is by stack pointer, not by CPU or "current thread":
the acquisition finds the registered stack region containing its stack pointer (a table of pool
stack regions, registered under the pool lock before any thread of the pool runs) and increments
that slot's counter; the guard carries the counter's address and its release decrements exactly
that counter. Consequences:
* an interrupt handler running on a thread's stack (every port's kernel-thread vector) adds and
  removes its own balanced guards; a handler on another stack (a trap or exception stack) and
  another CPU never touch the thread's count; two CPUs never share a counter;
* `switch_check`, which `yield_now`, `sched_point`, the park behind every wait, and `exit` make
  first, refuses `plain_lock_held` while the count is non-zero and changes nothing (no queue,
  residency, state or registration change; only the refusal counter moves);
* interrupt masking, the plain count and inter-CPU ownership (the per-CPU 1L) stay three separate
  checks, in that order; no plain lock was converted to a masking one;
* failures latch: an overflow, a release with nothing counted, or a release on a different stack
  than the acquisition sets the counter to a poison value that is never decremented, so the thread
  is refused (`plain_lock_accounting`) at every later scheduling point, and its `exit` refusal is
  fatal. A slot reused with a non-zero count fails closed (`KTHREAD_PLAIN_LOCK_INVARIANT`);
* the lock path takes no lock, does not log and does not panic; it only counts and latches. The
  refusal is reported by the scheduling point through the log, whose own locks are all masking
  (pinned: no plain lock in printk or any console);
* escaping guards: a guard is `!Send` and released on its own stack; a guard that escapes by
  `mem::forget` keeps its thread ineligible forever (fail-closed, attributed to the stack it was
  taken on). Forget primitives exist only at three audited sites (pinned).

The global registry has no lock: entries are claimed with a compare-and-swap and read with acquire
loads; the lock path scans only the entries ever used (a production boot that creates no kernel
thread pays one atomic load per acquisition and per release).

**Evidence.** Hosted (`kthread_tests.rs`, real `SpinLock`s on real pool stacks): a guard held
across yield, block and exit is refused and changes nothing; nested and partial releases keep the
thread ineligible until the last guard; a handler running on the thread's stack balances its own
guards and handlers on other stacks never count; two CPUs holding different plain locks are
accounted independently; accounting failures latch and never restore eligibility; guards off every
kernel-thread stack are not counted; a slot reused with a live count fails closed. The scope guard
(`tests/kthread_plain_lock_scope.rs`) pins the check order, the lock-path rules and the audited
sites. Live (default-off `kthread1-witness`, three ports): the director takes two real plain locks
and records the refusal of a yield, a block, a nested-then-partial yield and a yield after a timer
interrupt taken on it with the guard live, the counts 1, 2, 1, 0, and that the final release
restores scheduling; with two CPUs or more a holder on the second CPU takes a plain lock (its
own yield refused) while the director's count stays 0, the holder's is 1 and the director still
switches. The grader requires exactly that.

**Cost** (hosted, opt-level 2, 2 000 000 lock/unlock pairs, three runs in qualification): ≈6.2–6.7 ns
per pair with no kernel-thread stack registered (every production boot that creates no kernel
thread) or with a guard off the registered stacks, ≈17.1–17.6 ns for a guard on a kernel-thread
stack. QEMU and hosted
timing are not hardware timing.


#### 18.10.3 Stage C: hardware stack protection for kernel threads (SC-KT-1)

**The hole on the Stage B head.** Kernel-thread stacks were 32 adjacent 16 KiB arrays in `.bss`
with nothing between them: a thread that descended below its stack wrote into its neighbour's (or
whatever `.bss` lay below the first) silently. Only the high-water paint observed depth afterwards.

**Why gaps, not single guard pages.** No kernel target compiles with stack probes (the custom x86_64
and AArch64 target specs set none; the built-in RISC-V target has none), and the images contain
single stack adjustments far larger than a page. A one-page guard is jumped by such a frame. Each
stack therefore sits alone at the bottom of its own `KSTACK_STRIDE` = 16 MiB of a kernel-only
window whose remainder is never mapped, and an image check bounds every single stack-pointer
decrement in the image well inside that gap.

**Layout.** Physical backing is unchanged (`KSTACKS`). Threads run on an alias of each stack:
slot `i` at `W + (i + 1) * 16 MiB`, 16 KiB; slot 0's gap is the window's first stride.

| ISA | Window `W` | Tables | Installed | Root a thread runs on |
|---|---|---|---|---|
| x86_64 | `0xFFFF_FF00_0000_0000` (PML4[510]) | PDPT, PD, 32 PTs (static) | into the canonical kernel root when the first user root is cloned from it; every root copies PML4[256..512] | unchanged: the kernel root the dispatcher already enters before a switch |
| AArch64 | `0x10_0000_0000` (L1[64], formerly an identity block over nothing) | L2, 32 L3s (static) | by `setup_bootstrap_mmu` before the MMU is on; every root copies L1[1..511] | unchanged: the kernel root the dispatcher already enters before a switch |
| RISC-V | `0xC000_0000` (root slot 3) | root, L1, 32 L0s (static) | built at the pool's first creation | NEW: the kernel-thread root (Sv39, ASID 0, never handed to an address space) instead of Bare; slot 0 devices (R/W), slot 2 the kernel-shared RAM gigapage, slot 3 the window, slot 255 the device window once a boot installs one |

Pages are kernel-only, read/write, never executable (x86_64 NX when EFER.NXE is on). The pool
fixes its run view at its first creation (before any thread exists) and uses it for stack
pointers, switch contexts, interrupt authentication, residency and the plain-lock registry; the
storage view serves creation (paint and the first frame, written through it) and the high-water
measurement. Contract §18.10.2's registry attributes guards in either view.

**RISC-V root activation.** The dispatcher already leaves the user root (Bare) before switching
into a thread; it now installs the kernel-thread root (with a full `sfence.vma`) right before the
switch and returns to Bare right after the thread switches back, with interrupts masked.
Residency bookkeeping is unchanged. The kernel-thread root carries the same RAM gigapage as every
user root, so the kernel's reach while a thread runs is what it already is on a user root plus the
devices below RAM. It also carries the device window (root slot 255), through which the kernel
reaches a registered device page under any translation other than Bare: `enter_root` copies the
window's root entry (the one every user root receives) into it, once, before its `satp` write and
full fence, since the window may be installed after the root is built and never changes after.
Without it a device access or PLIC claim on a kernel thread finds nothing (found by Stage C
qualification run 1: the device-interrupt witness's kernel-thread items never arrived).

**Fault paths (no push onto the faulting stack, no allocation).** The report line is formatted on
a fault stack into a fixed buffer, once per boot; it is written after a bounded attempt at the
printk drain lock and the console line lock (the faulting thread may hold either), then without
them; the CPU then halts with interrupts masked.
* x86_64: the kernel-thread IDT's #PF and #DF gates use the production IST slots (3 and 2), so the
  CPU never pushes onto the faulting stack. A #PF classifies CR2; a #DF its stack pointer.
* AArch64: the synchronous entry of the kernel-thread vector table, always fatal on a kernel
  thread, moves to this CPU's 16 KiB emergency stack (`YARM_AARCH64_KSTACK_EMERGENCY`, indexed by
  `TPIDR_EL1`) before any store and classifies by FAR (a data abort) or by the stack pointer. This
  is the load-bearing defence: every overflow is a store into a gap, hence a synchronous fault; a
  pre-indexed store that faults leaves `sp` where it was, possibly deep in the gap, so no handler
  may run on that stack. In addition, the current-EL/SPx entries test bit 14 of the stack pointer
  after reserving their 272-byte frame, without a store (the `sp`/`x0` arithmetic swap), and on a
  hit report from the emergency stack directly. Bit 14 is set only in the gap's top 16 KiB, so the
  test catches a shallow overflow at entry (an interrupt then reports the thread's own pc instead
  of a nested data abort in the vector); it is not load-bearing, and the live control that
  removes it alone still reports the overflow (§18.10.3, evidence).
* RISC-V: while a thread runs, `tp` holds its stack's low bound (the switch saves and restores the
  dispatcher's `tp`; kernel code never uses `tp`). The vector compares the frame's `sp` against
  `tp` with one branch before any store; a hit runs the report on the overflowed thread's own
  stack from its top (mapped, and abandoned). A load/store page fault into a gap is classified by
  `stval`.
* `KTHREAD_STACK_OVERFLOW arch=… cpu=… kthread=0x… slot=… guard=0x… sp=0x… pc=0x… cause=0x…
  result=fatal` names the gap's owner (its current incarnation); any other kernel-thread fault on
  these paths reports `KTHREAD_FAULT … result=fatal`.

**Bound.** `scripts/check-kthread-stack-adjustments.py` decodes an image and fails when any single
stack-pointer decrement exceeds `(16 MiB − 16 KiB − 4 KiB) / 2`, or when one cannot be resolved
outside the audited stack-switching code; then the gap exceeds two maximal frames plus a trap
frame, the deepest a thread can reach before its first store into the gap. That argument assumes
what compiled code does and the check does not prove: a function that reserves a frame and then
calls stores into that frame first (its return link or callee-saved registers; on x86_64 the call
itself stores), and a function that calls nothing reserves no further frame. The check bounds
stack-pointer decrements, not arbitrary negative offsets from the stack pointer (compiled code
addresses its own frame, above the stack pointer). Total depth is not bounded: any depth beyond
the stack faults in the gap; a stack-depth bound is still not established.

**Evidence.** Hosted (`kthread_tests.rs`): the window arithmetic (slot bounds, strides, the gap
owner of every address around each stack, the storage and run views of one pool). The image check
through its CLI (`tests/kstack_adjust_cli.rs`): decrements by an immediate and by a constant built
in a register on each ISA pass within the bound, one past it fails, an unresolvable one fails.
Live, on each ISA (`scripts/qemu-kstack-probe-smoke.sh`, default-off `kstack-probe-*` on the KT1
witness kernel, fatal by design): an access probe reads 4 KiB below its stack, a recursion probe
descends by 512-byte frames, a frame probe reserves one 64 KiB frame and stores at its bottom; each
must produce exactly one `KTHREAD_STACK_OVERFLOW` naming the probe thread and slot with its guard
address in that thread's own gap, and nothing else. Guard addresses reported (slot 0, low bound
`W + 16 MiB`): access `low − 0x1000` on all three; recursion `low − 0x108` (x86_64), `low − 0x140`
(AArch64), `low − 0xf8` (RISC-V); frame `low − 0xc1b8` (x86_64), `low − 0xc200` (AArch64),
`low − 0xc1b8` (RISC-V). Live controls, each a single defect: no window (threads on the contiguous
storage) — every ISA's access probe survives; x86_64 #PF/#DF gates without IST — the recursion
probe hangs (timeout, no report); RISC-V without the `tp` bound check — the recursion probe ends
in `KTHREAD_FAULT`, not an overflow report; AArch64 synchronous entry left on the faulting stack —
the frame probe (stack pointer deep in the gap, bit 14 clear) hangs; AArch64 with both defences
removed — the recursion probe hangs; RISC-V kernel-thread root without the device window — the
device-interrupt witness's four kernel-thread items never arrive. The AArch64 bit-14 test removed
alone still reports the overflow (declared to pass). The KT1 witness (1, 2, 4, 8 CPUs on every
ISA) records the run view's 16 MiB stride and its grader requires it; the device-interrupt witness
passes on all three ports with kernel threads on the window. On the default images and the KT1
witness images the largest single decrements are the boot path's `init_state_into` (x86_64
`0x51c500`, RISC-V `0x4dc150`) and `remove_asid_root` (`0x40228` to `0x42000`), all within the
bound `0x7fd800`; none is unresolved.

**Cost.** Memory: x86_64 34 table pages; AArch64 33 table pages and 8 × 16 KiB emergency stacks;
RISC-V 34 table pages (in a default RISC-V image only the root page is linked: nothing there
creates a pool). Time: one `satp` write with a full `sfence.vma` on entry to and exit from each
kernel-thread switch on RISC-V (as Bare entry already cost); the AArch64 entry test is seven
register instructions and a branch per vector entry, with no memory access; x86_64 none. QEMU timing is not hardware timing.

**Still open.** A stack-depth bound (observed use is still not a bound; overflow now faults). The
bound argument's compiled-code assumption above. Kernel threads remain cooperative (SC-KT-4).

#### 18.10.4 Closure state

| # | Closure | State | Rule | Live evidence on the final head |
|---|---|---|---|---|
| 1 | replay permits overlapping execution on one CPU | **closed** | §18.10.1: one owner per CPU from the execution stamp; no director exemption | KT1 at 1, 2, 4, 8 CPUs on three ISAs |
| 2 | single-CPU timeout grading skips invalid sequences | **closed** | §18.10.1: every round validated before coverage | KT1 at 1 CPU on three ISAs, idle and loaded host |
| 3 | AArch64 SMP2 verifier race | **closed** (verifier; the GIC order was legal) | §18.10.1: per-pair rank rule; void rounds earn nothing | 40 SMP2 boots, idle and loaded |
| 4 | no hardware stack protection for kernel threads | **closed** on three ISAs (SC-KT-1) | §18.10.3 | overflow probes 9/9; image check on default and witness images; device interrupts on kernel threads ×3 |
| 5 | plain non-masking locks held across scheduling points | **closed** (SC-KT-8) | §18.10.2 | KT1 plain-lock probes in every KT1 boot |

Still open after the package: asynchronous kernel preemption (SC-KT-4), a stack-depth bound (only
overflow detection is established), budgeted kernel-thread contexts (SC-KT-12, RT-SCHED1); QEMU
only, no hardware timing.

## 19. Scheduler design inputs (PRE-SCHEDULER-CLEANUP1)

Facts the next scheduler stage starts from. They are observations and constraints, not decisions;
RT policy, the scheduler lock design and the clock source are out of this record's scope.

### 19.1 Every placement owner reserves before it claims

With SR-PLACE1 the last discard of a refused enqueue is gone. Every owner that makes a blocked task
runnable reserves the task's home slot first (`reserve_enqueue_on_cpu_locked`, under that CPU's 1L
only), claims second, and fills the promised slot last (`commit_reserved_enqueue_on_cpu_locked`,
which capacity cannot refuse); a refused reservation claims nothing and the obligation stays with
its owner (an armed deadline, a parked death, an `Expired` futex key, or, for the shared-region
delivery, the sender's `WouldBlock` before anything is taken). Owners: FutexWake, the futex/sleep
timeout collector, the four IPC timeout / server-death owners, and the shared-region receiver wake
(both producers and the finalizer, broad and split). A new placement owner joins this contract; a
`QueueFull` that is merely returned after a commit is not a placement.

### 19.2 Capacity is occupancy, not population (from the 2026-11-11 ledger observation)

A task that exits while queued stays queued (`Exited`, placement `Queued`) until a dispatch reaches
and discards it. Its entry counts against `MAX_RUN_QUEUE` in the meantime, so a queue's occupancy
is not bounded by its live population, and a reservation can be refused on a queue whose live tasks
would fit. Consequences for the design:

* any capacity proof (e.g. "a push cannot be refused while live tasks ≤ N") must count dead
  entries, or exit must remove them — a removal from the exiting task's home queue, which may be
  another CPU's, under that CPU's 1L;
* a policy that sizes queues to `MAX_TASKS` does not by itself make placement infallible;
* the witnesses now report exactly what a refusal saw (§19.4), which is the measurement to use
  when evaluating either remedy.

### 19.3 Kernel-thread fairness under a user yield storm (KTHREAD1 observation)

While a CPU's user tasks rotate in a yield storm, a READY kernel thread homed there is not
dispatched until the storm ends: the rotation's unfiltered dequeue (`dequeue_highest`, behind
`dispatch_next_selection` and the rotation selections) skips kernel threads in place by design,
and only the acceptance-filtered selection owner runs one. Observed in the sched-time witness on
RISC-V and AArch64 (the kernel thread stops beating for the whole saturation window and resumes
when the fillers park); nothing is lost and it does not depend on a full queue. A scheduler that
gives kernel threads any service guarantee must make the rotation path able to select them (or
bound how long the filtered path can be bypassed); the sched-time witness's `STW_KTHREAD_BEAT`
markers measure the gap.

### 19.4 Saturation is measured at the refusal (SCHED-SAT-EVIDENCE1)

A spawn refusal names only its own target CPU, and rotation changes queue lengths every quantum, so
"spawning refused" or a filler count is no evidence that a given waiter's home queue was full. In
the witness builds (`sched-time-witness`, `futex-time-witness`) and hosted tests,
`reserve_enqueue_on_cpu_locked` records — inside its refusal, under the home CPU's 1L — that
queue's entries and promised slots at the waiter's priority (`kernel::sat_witness`), and the
refused owner logs `SATW_REFUSED class=sleep|futex|recv … queued reserved cap full … facts`. It
changes no decision. Measured on QEMU: a saturated home queue reads `queued=64` or `65` (the
returning occupant's rotation slot), `reserved=0`.

Two cautions for scheduler design, both seen in the qualification. A due receive timeout can be
drained by more than one CPU: an earlier deferral leaves it published, and the duplicate's claim is
refused as stale. So a refusal can read the home queue as full (`queued=63 reserved=1`) only because
another CPU's promise for the same wait is outstanding. Such a record proves fullness only when it
precedes the wait's single settlement, and the grader requires that. Second, the time needed to
saturate both queues varied from 56 s to 175 s between runs of the same RISC-V TCG image. Any
deadline that must fall inside saturation has to be measured from the saturation report, not fixed
before it (ledger, PRE-SCHEDULER-CLEANUP1).

Third, for placement policy: a balanced spawn cannot be aimed at a home queue. It chooses by the
user-load mirrors (user threads queued plus current), while admission refuses on the queue length,
which includes kernel threads. A CPU carrying a kernel thread can therefore look lighter and be chosen
repeatedly while it is full, even when another CPU has room (W3b). A futex wake does respect the
waiter's home, and refuses without loss when that home is full (FUTEX-WAKE-CAP1). A scheduler that
balances by mirror must decide whether the mirror and admission should count the same population.

### 19.5 Scheduler ticks are not wall time under saturation (QEMU TCG)

Tick-denominated deadlines (IPC receive timeouts, FutexWait's tick bound) advanced about 1.4× slower
in wall time under a saturated RISC-V TCG guest than when calibrated idle (≈ 42 ms vs ≈ 30 ms per
10 ms nominal tick). Nothing in the kernel assumes otherwise, but any test or policy that aligns a
tick deadline with `CLOCK_MONOTONIC` must allow for it; the sched-time witness enters its timed
receive only after saturation and holds for a 10× tick margin.

### 19.6 printk capacity floor

The default printk ring is 64 records (`PRB_SLOTS_DEFAULT`), the structural floor `MAX_CPUS`: below
it, a simultaneous record from every CPU could lap one still held in flight. Marker-heavy witnesses
keep 1024 (`printk-witness-ring`). A scheduler change that raises the default boot's burst rate (for
example, per-dispatch markers in a default image) must re-measure it.

## 20. SCHED-LOCK2A: home-CPU placement (structural SC-CPU-2)

Base `a1b06b2c`. The rule: **once an exact live task incarnation has a home, only that CPU may
reserve, commit or restore its scheduler placement.** A mismatch fails closed before any
irreversible claim or mutation, and every refusal is the existing `WrongObject` (from
`SchedulerError::CpuOffline`, the error a commit onto a CPU that cannot take a task already
returned), so no syscall ABI changes. GP policy, capacity refusal, same-home rollback, the lock
order and notification-after-publication are unchanged. VM shootdown targeting is untouched.

### 20.1 Owners

| Owner | Rank | What it decides |
|---|---|---|
| `ThreadControlBlock::incarnation` | — | A stamp unique for the kernel's life, assigned when the TCB is constructed (`task::next_incarnation`), never rewritten. `{tid, asid}` is not enough: sibling threads share an ASID, so a TID reused inside one address space would pass. |
| `task_enqueue::bind_home_locked` | 2 | An explicit placement of `tid` on `cpu`: records `cpu` as the home of a homeless incarnation, accepts the home it has, refuses (`OffHome`) any other with nothing written. Because the record is written under rank 2, two CPUs racing to place a task first record exactly one home; the loser's different CPU is refused. |
| `task_enqueue::plan_pinned_enqueue_locked` | 2 | Binds as its LAST step, after the reservation and class refusals, and stamps the plan. |
| `task_enqueue::plan_balanced_enqueue_locked` + `fix_home_locked` | 2 | Unchanged: a homed task plans `Pinned(home)`; a homeless one takes the balanced choice and `fix_home_locked` returns the winner's home. Stamps the plan. |
| `task_enqueue::admit_home_locked` | 2 nested in the committing CPU's 1L (ascending) | At the reserve, commit or restore step: the TID must still name the planned incarnation (else `Stale` — exit, reap, TID reuse) and its home must be this CPU (else `OffHome`; `Homeless` if no home was ever recorded). TID 0 is always admitted. An exited but unreaped incarnation keeps its home, so it is admitted there only. |
| `reserve_enqueue_on_cpu_locked`, `commit_enqueue_on_cpu_locked`, `commit_reserved_enqueue_on_cpu_locked`, `commit_enqueue_locked` | 1L (+2 nested) | Take the task table and run the admission first. A refused reserved commit releases its own promise (`ReservedCommit::Refused`). `commit_enqueue_locked` refuses a balanced plan for a live TID (it would place without recording a home). |
| `SharedKernel::with_cpu_sched_and_tcbs_split` | 1L then 2 nested | THE split seam for those steps. Broad twins nest `with_tcbs` inside the scheduler guard. |
| `set_task_home_cpu`, `smp_assign_task_home_cpu` | 2 | Initial assignments through the binding: a different existing home is refused. |

### 20.2 Production paths converted

* Every split enqueue built on the shared planners: `enqueue_task_split`, `enqueue_on_cpu_split`,
  `commit_enqueue_split`.
* Every reserve → claim → commit owner of §19.1: the FutexWake key path (`futex_wake_key_split`),
  the requeue preflight and placement (`futex_requeue_*_split`; the claim captures the claimed
  waiter's stamp in its own acquisition), the futex/sleep timeout collector, the receive-timeout
  drain and the IPC wake promises (`reserve_ipc_wake_split` / `commit_ipc_wake_split`, which carry
  the four IPC timeout / server-death owners), and the shared-region receiver placement
  (SR-PLACE1). Broad twins: `exec_state` futex wake and requeue, `ipc_state` `rtd_*`,
  `scheduler_state::enqueue_task` / `enqueue_on_cpu`.
* The split wake `wake_tid_to_runnable_split` (stamp captured at its rank-2 claim).
* The committed-receiver enqueue (`enqueue_committed_receiver_inner`, both direct-IPC seams): a
  caller-named CPU is bound as the home first; an off-home name is refused before that CPU's lock
  is taken; the admission runs in the same 1L as the enqueue and the reconciling withdrawal.
* The exact-current restore (`restore_current_exact_split`, used by the exit token's
  `restore_current_exact` and the receive unwind).
* Plan and commit under ONE nested 1L → 2 section, so no window: the x86_64 owner-revalidation
  rollback (`owner_revalidation_rollback_split`) and `enqueue_then_dispatch_on_cpu_split`
  (`yarm.ap_user_dispatch=1`).
* Dispatch, preempt-prefer and the queue-advancing selection only move a TID out of the CPU's
  OWN queue, so they inherit the queue's home placement; they are unchanged.

### 20.3 Remaining exceptions (none places a task incarnation off its home)

* **Kernel threads** (`kthread.rs`) enqueue through the per-CPU primitive with their own fixed
  home in the kthread record; they are not TCB incarnations (§18).
* **Witness fixtures** that plant raw entries: `riscv64-d2-settle-witness` (its own phantom entry,
  default-off), and hosted tests that plant a duplicate with `CpuView::enqueue_with_priority` to
  exercise fail-closed reconciliation. Raw primitives remain available to these; production
  placement goes through the owners above.
* **The committed-receiver seams' incarnation binding** is the TID's current incarnation, not a
  stamp captured by the caller: the direct-IPC transaction's exclusive endpoint-waiter claim
  (`{tid, asid}`) is what holds the receiver, and the home admission runs under the committing 1L.
  Threading the claimed stamp through `ack.server` / `ack.caller` is the SCHED-LOCK2B option.
  SCHED-LOCK2B does that (§21.2): the direct-IPC seam is now bound to the acknowledged stamp.
* **Hosted fixture rehome** (`rehome_unplaced_task_for_test`, `#[cfg(test)]`): models "first placed
  on CPU n" for an UNPLACED task and refuses a placed one. Production has no rehome.

### 20.4 Lock acquisitions

* Every reserve, commit and restore step now takes rank 2 nested inside the 1L it already held
  (ascending, the order the selection filter and the rollback already used). No new broad-lock,
  1G or all-CPU acquisition; no lock is waited for under a 1L that was not before (rank 2 was
  already taken inside 1L sections).
* **x86_64 SMP blocked-server oracle (the split blocking-receive route, per published block):**

  | | rank 2 (task) | rank 3 (IPC) | 1L | total |
  |---|---|---|---|---|
  | before, oracle off (every production recv-v2 block that publishes an ack — publication is unconfined on x86_64) | 1 | 1 | 64 (`present_anywhere_scan` over all `MAX_CPUS` cells, offline included) | 66 |
  | after, oracle off | 0 | 0 | 0 | 0 |
  | before = after, oracle armed | 1 | 1 | 64 | 66 |

  The facts are collected through `boot::oracle_gated_facts` under the existing
  `x86_ipccall_direct_smp_oracle_enabled()`; armed, the marker body receives exactly what it did
  before (P `sl2a_the_smp_oracle_facts_are_collected_only_when_armed`, S
  `sl2a_source_the_blocked_server_scan_sits_behind_the_oracle_predicate`).

### 20.5 Retained readers, and the invariant SCHED-LOCK2B can use

**H-HOME.** For a TID with a TCB, every queue entry and the current slot that names it lie on the
home of its CURRENT incarnation, and an incarnation without a home is placed nowhere. It follows
from §20.1: a placement is admitted only on the home of the incarnation the TID names at that
step; homes are never rewritten; a stale plan for a previous incarnation is refused by its stamp;
a homeless incarnation's 1L step is refused. An exited, unreaped incarnation keeps its home, so an
exited entry still queued is queued on that home, and the reaper's absence check finds it there.
Exceptions to H-HOME are only §20.3's raw-primitive fixtures. So any placement question about one
exact incarnation can be answered by that incarnation's home 1L alone (read the home under rank 2,
then lock that one CPU), instead of scanning every CPU.

| Reader (kept for SCHED-LOCK2B) | Question | What H-HOME gives it |
|---|---|---|
| `entering_frame_authority_split_read` (coherent) | Is the entering incarnation `Current` on this CPU, and resumable? | `Current` can only be on its home: if home ≠ this CPU the answer is "not this CPU's" without the coherent view; if home = this CPU, this CPU's 1L answers it. |
| `tid_placed_anywhere_split` (coherent; exit restore precondition) | Is the TID current or queued anywhere? | Only on its home: one 1L, home read under rank 2 first. |
| `post_lock_exit_validation_split` (coherent) | Exit validation: current/queued placement of the exiting incarnation. | Same: the home's 1L. |
| `recv_unwind_placement_outcome_split` (coherent) | Queued / executing / unreachable for the unwinding incarnation (`placement_of`). | `placement_of` restricted to the home answers all three; "executing elsewhere" can only mean executing on the home when the caller's CPU is not the home. |
| `yield_forfeited_placement_split_read` (coherent) | Same family, for a declined `Yield`. | Same. |
| `receiver_has_scheduler_membership_split_read` (per-CPU scan; direct-IPC preflights, reap) | Does a frozen subject hold any membership? | The home's 1L only. |
| reap's `task_present_in_any_runqueue` / the split membership check (`reap_txn`) | Absent everywhere before a TID is freed? | Absence on the home suffices for the incarnation being reaped (an exited entry still queued is on its home). |

These are kept unchanged in this pass; the five coherent reads remain the only coherent-view
callers (guard (5) of `sched_lock1_d6_per_cpu_scheduler_ownership_rules`). SCHED-LOCK2B converts every
row of this table (§21).

### 20.6 Evidence (candidate `189a890d`; `cabe3ccc` repairs one witness script)

* P: `sl2a_*` (15, `src/kernel/sched_lock2a_tests/tests.rs`). The two that use only
  pre-SCHED-LOCK2A seams fail on `a1b06b2c`: the off-home enqueue is accepted there, and in the
  race both first placements win (`left: 2, right: 1`).
* Hosted: the serial lib suite (6,697 passed), the integration suites, and focused subsets (each
  with tests: `sl2a_` 15, `task_enqueue` 9, `sl1_` 19, `sched_lock1` 20, `lock_order` 4, `abi` 271,
  `syscall_abi` 2, `u9exit` 71, `reap` 49, `futex_wake_cap1` 14, `ipc_timeout` 4, `sr_place1` 9,
  `census` 33, `stage199d` 427, `overtaken` 22, `qemu_context1` 21, `ap_sched1` 15, `u9spawn1` 25).
  Lock-order: the same 30 descending-pair types on the candidate and on `a1b06b2c`, none new.
* L: an ordinary x86_64 SMP 2 boot with the oracle off. Then the x86_64 SMP 2 direct request/reply
  witness (`result=blocked reason=ap_cross_cpu_ipc_oracle_not_wired`), and the oracle-armed
  request witness (`result=blocked reason=ap_saved_frame_restore_and_recv_v2_server_not_wired`, no
  `SERVER_BLOCKED` marker). Both results are identical on `a1b06b2c`. Then the AArch64 and RISC-V
  direct IPC smokes (`live_cells=2`, no duplicate reply or wake). No `SCHED_HOME_REFUSED` appears
  in any live log.
* The armed SMP oracle's facts are therefore proven equivalent by P and S, not live: on both trees
  the witness never reaches the marker's conditions (its AP-side server path is not wired).

## 21. SCHED-LOCK2B: exact-incarnation placement reads on the home

Base `c9fbc7ef`. The rule: **a placement question about one exact task incarnation is answered on
that incarnation's home alone, against a stamp captured where the caller's identity was
authoritative.** Production has no caller of the coherent view (1G plus every 1L), and no
functional direct-IPC or reap path walks every CPU. Outcomes, the syscall ABI, GP policy,
reserve → claim → commit, notification after publication and VM shootdown residency targeting are
unchanged.

### 21.1 The home section

`SharedKernel::with_incarnation_home_split(tid, stamp, f)`:

1. rank 2 alone — `task_enqueue::home_lookup_locked`: the TID's TCB, its stamp (the caller's must
   match when non-zero; `0` pins the one this acquisition sees) and its home. Released.
2. the home's 1L with rank 2 nested (ascending 1 → 2) — `task_enqueue::home_unchanged_locked`
   revalidates that the TID is still that incarnation on that home, then `f` runs.

| Result | Meaning |
|---|---|
| `Home { home, stamp, read }` | `f` ran under the home 1L; by H-HOME (§20.5) it saw every placement the incarnation has. |
| `Homeless { stamp }` | No home recorded (or a recorded home that names no CPU cell): every 1L placement step admits only on a recorded, existing home, so at that rank-2 instant it is placed nowhere. |
| `Stale` | No TCB (TID 0 and kernel-thread ids have none), a different incarnation than the caller's stamp, or the incarnation changed before its home 1L was held. Never read as "absent". |

Homes are never rewritten (§20.1), so a home that changes between the steps can only mean the
incarnation went away. On top of it: `incarnation_home_placement_split` (the four
`TaskPlacement` shapes, each naming the home), `incarnation_home_membership_split_read`
(`Absent | Present | Stale`), and `exact_status_and_home_placement_split` (status and placement as
one observation, `{tid, asid}` checked under the same nested rank 2). The broad twin for the broad
reap owner is `KernelState::incarnation_home_membership` (with_tcbs, then `lock_cpu(home)` with
with_tcbs nested — the SCHED-LOCK2A broad-twin shape).

**TID 0** is the per-CPU idle/supervisor sentinel: admitted on every CPU, never homed. H-HOME does
not localize it, and each CPU's TID 0 is its own; the readers that ask on behalf of a CPU (the
entering-frame authority, the receive unwind, the declined yield) answer TID 0 on that CPU's 1L
(rank 2 nested). The membership read answers TID 0 `Stale`: it is never a direct-IPC receiver or a
reap target.

### 21.2 Where each caller's stamp comes from

`ThreadControlBlock::incarnation` (§20.1). A stamp read after reacquiring a numeric TID cannot
authenticate an earlier task, so each is captured at the original authority boundary:

| Caller | Captured | Why the capture names the right incarnation |
|---|---|---|
| Receive family (`recv_block_phase_a_split`) | In the SAME section as the compare-and-clear: `cpu`'s 1L with rank 2 nested, with the ASID. Carried in `RecvBlockIdentity::stamp` / `RecvEnteringIncarnation::stamp`. | The slot names the TID at that instant; a current task's TCB cannot be reclaimed. (The ASID used to be read in a separate, earlier rank-2 acquisition.) |
| Futex park (`futex_wait_park_exact_timed_split`) | In its compare-and-clear section (1L, rank 2 nested). | Same. |
| Entering capture (`current_entering_incarnation_split_read`) | `{tid, priority}`, ASID and stamp in one 1L section with rank 2 nested (was 1L then rank 2). | Same. |
| Direct IPC acks (`BlockedServerAck::server_incarnation`, `BlockedCallerAck::caller_incarnation`) | At publication: the split route passes Phase A's stamp; the broad arm reads it under the broad guard its receive has held since the trap. Stored as payload `AckFields::waiter_stamp` — not in `AckWaiter`, so every `{tid, asid}` match, release and absence check is unchanged. | The endpoint-waiter claim names `{tid, asid}` only, which a TID reused inside the same address space would satisfy; the stamp is what pins the incarnation through the claim. |
| Exit token (`ClearedCurrentToken::stamp`) | In `clear_current_exact_split`'s 1L section with rank 2 nested, while the slot names the TID. | Same as Phase A. |
| Reap (`ReapClaim::incarnation`) | In the claim's own rank-2 acquisition. | The claim holds the TCB (`Dead`) until it retires. |
| Reap pre-claim, exit validation, entering-frame authority | `0` — pinned at the home lookup. | See 21.3. |

### 21.3 Per-path ownership

* **Direct request preflight (4a) and its rollback check** (`direct_server_exact_still_blocked`),
  **direct reply preflight (2b) and its rollback check** (`direct_caller_exact_still_blocked`):
  `incarnation_home_membership_split_read(tid, ack stamp)`. `Present` keeps the typed
  `ReceiverMembershipViolation` and discards the acknowledgement; `Stale` is the caller's existing
  non-mutating refusal — request: settle the lease and `WouldBlock`, as an inexact server at (4);
  reply: `WaiterLost`, as a lost waiter at (2). Both precede the first userspace-visible mutation.
  A rollback check answers `Absent` only, so a stale acknowledgement is never re-armed.
* **Committed-receiver enqueue (direct-IPC seam)**: `sr_enqueue_committed_receiver_reconciled_split`
  takes the ack stamp. A stamp that is no longer the TID's is refused before any home is bound for
  it, and again by `admit_home_locked(tcbs, tid, stamp, cpu)` under the committing 1L; the refusal
  is the existing `Rejected { CpuOffline }`, whose rollback is unchanged.
* **`restore_current_exact_split`** takes the caller's stamp (exit token, receive entering
  incarnation, futex park). The receive recovery's commit also compares the stamp, because a
  preempt-and-prefer may have installed whatever this CPU had queued under the TID.
* **Reap**: pre-claim `target_is_scheduled(tid, 0)` refuses on `Present` only — `Stale` (no TCB, or
  replaced between the steps) is not residency, and the claim then refuses `TaskGone` or wins the
  replacement; post-claim `target_is_scheduled(tid, claim.incarnation())` requires `Absent`, rolling
  the claim back otherwise. An exited entry still queued is on its home, so a still-placed task is
  never reclaimed. Eager queued-exit removal is not added.
* **Exit token restore precondition**: `incarnation_placement(tid, token stamp)` — `Present` →
  `PlacedElsewhere`, `Stale` → `IncarnationGone`, then the stamp-bound restore.
* **Post-lock exit validation**: the home section reads the facts; home = trapping CPU (every
  production exit) is one section, as coherent as before. Otherwise the trapping CPU's current
  slot is read under its own 1L: it is the only non-home slot this trap returns through, a
  contradiction there fails closed as `EXIT_TASK_EXITING_STILL_CURRENT`, and the replacement it
  names is re-resolved under that same 1L by `post_exit_replacement_restore_split`. The pinned
  stamp suffices because the only proceeding verdict ("terminal, identity intact, placed
  nowhere") is monotone for an exited incarnation, and a reaped one is absent by the reaper's own
  proof.
* **Entering-frame authority** (`{tid, asid}` from trap entry, stamp pinned): only
  `OwnsEnteringFrame` grants anything, and it requires `Current` on THIS CPU, whose slot only this
  CPU's own dispatch or exact restore installs; this CPU is executing the trap. Every other
  verdict forfeits.
* **Receive unwind classifier and declined yield**: the entering stamp.

### 21.4 Lock acquisitions per path

| Path | Before | After |
|---|---|---|
| Direct request (4a), request rollback check, reply (2b), reply rollback check — each | 64 1L, one at a time (`present_anywhere_scan` over `MAX_CPUS`) | rank 2, then 1L with rank 2 nested: 2 rank-2, 1 1L |
| Committed enqueue, direct seam | rank 2 (class), rank 2 (home bind), 1L + rank 2 | + 1 rank 2 (stamp precheck) |
| Reap pre-claim / post-claim, split — each | 64 1L sequential | 2 rank-2, 1 1L |
| Reap pre-claim / post-claim, broad — each | 1G + 64 1L | 2 rank-2, 1 1L |
| Exit token placement precondition | 1G + 64 1L | 2 rank-2, 1 1L |
| `clear_current_exact_split`, futex park clear, Phase A | 1L (Phase A: + 1 rank 2 before) | 1L with rank 2 nested |
| Post-lock exit validation | 1G + 64 1L, rank 2 nested | home = trapping CPU: 2 rank-2, 1 1L; otherwise + 1 1L |
| Entering-frame authority, receive unwind classifier, declined yield — each | 1 rank 2, then 1G + 64 1L | 2 rank-2, 1 1L (TID 0: 1 1L + rank 2 nested; homeless: 2 rank-2) |
| x86_64 broad blocked-server marker, oracle off | 1G + 64 1L | none (behind `oracle_gated_facts`, like the split route since SCHED-LOCK2A) |

Every nesting is 1L → 2 (ascending); no rank-2 section takes a 1L; no new pair type.

### 21.5 Retained all-CPU reads (census, guard (5))

* The coherent view (`with_all_cpus_sched_split`): **0** production callers; hosted tests only.
* `present_anywhere_scan` / `receiver_has_scheduler_membership_split_read`: the x86_64 SMP
  oracle's armed fact collection on the split route (inside `oracle_gated_facts`), and hosted
  tests. Unused in a hosted production build (`allow(dead_code)` outside tests).
* `SmpScheduler::placement_of`: hosted tests only.
* Broad `task_present_in_any_runqueue` (1G + every 1L under the broad guard): the x86_64 broad exit
  consumer (under the broad lock), the two x86_64 oracle markers (each behind its predicate), and
  the `#[cfg(test)]` rehome fixture.
* Raw-primitive fixtures (§20.3) are unchanged.

### 21.6 Remaining gaps

* **The generic committed-receiver seam** (`sr_enqueue_committed_receiver_split`: the queued-reply
  wake on the split route, and hosted fixtures) still admits the TID's current incarnation (`0`).
  Its caller holds the receiver as a rank-3 waiter record `{tid, asid}`, which carries no stamp;
  binding it needs the stamp in `EndpointWaiterRecord` (published at the receive's Phase C).
* **Exit validation and the entering-frame authority** pin the stamp at the lookup rather than
  carrying one from the disposition / trap entry; 21.3 gives why that suffices for each verdict.
  Carrying it needs a stamp in `PostLockTrapDisposition::CurrentTaskExited` and in each entering
  capture type (`EnteringFaultIncarnation`, the switch plan's outgoing identity).

### 21.7 Evidence (candidate `79e898e9`)

* P: `sl2b_*` (9). Seven are in `src/kernel/sched_lock2b_tests/tests.rs`:
  * same-ASID TID reuse across every reader and both stamp-bound owners;
  * the receive recovery bound to Phase A's stamp;
  * all distinct placement outcomes, including current-and-queued, which is planted through the
    `#[cfg(test)]` `CpuView::plant_second_placement_for_test`, since the membership mirror makes
    it unreachable otherwise;
  * an exited entry still queued, before and after the home dispatches it, for the exit
    validation and the reaper;
  * the trapping CPU's own slot when it is not the home;
  * TID 0 and kernel-thread ids;
  * a homeless incarnation racing its first placement.

  The other two are in the direct request/reply transaction modules: a stale request ack declines
  `WouldBlock` before mutation, and the real stamp is then delivered; a stale reply ack is
  `WaiterLost`. The second also checks that the published ack carries the caller's stamp.
* Negative controls, each on the candidate with the tree restored afterwards:
  * the home lookup ignoring the stamp: 4 of the 9 fail;
  * the request preflight reading `Stale` as absent: the request test fails.
* Hosted:
  * fmt; the serial lib suite (6,706 passed); the integration suites.
  * Focused subsets, each with a non-zero test count: `sl2b_` 9, `sl2a_` 15, `task_enqueue` 9,
    `sl1_` 19, `sched_lock1` 20, `lock_order` 4, `abi` 271, `syscall_abi` 2, `u9exit` 71,
    `reap` 49, `stage199d` 427, `stage199a2b2d` 23, `stage199a2b3` 37, `u9pf1` 38,
    `u9pagefault3` 14, `u9recvblock` 9, `u9_recv_block` 13, `overtaken` 22, `census` 33,
    `futex` 327, `ap_sched1` 15, `ipc_timeout` 4, `sr_place1` 9.
  * The contract gate and doc enforcement.
  * Lock order: the same 30 descending sequential-pair types on the candidate and on
    `c9fbc7ef`, none new.
* L, with the default artifacts for all three ports built:
  * x86_64 functional single-CPU direct request/reply (the cross-CPU oracle cell returned
    `blocked` on both SCHED-LOCK2A trees, so it contributes no coverage and is not run);
  * AArch64 and RISC-V direct request/reply (each `LIVE_SEAL … live_cells=2 duplicate_replies=0
    duplicate_wakes=0 result=ok`);
  * the AArch64 and RISC-V exit-current-task witnesses (`result=ok`). These exercise the split
    exit route: the token's clear and stamp, the exit validation on the home, and the queue
    advance.

  No `SCHED_HOME_REFUSED` appears in any live log. All five direct cells print
  `IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL … nr7_ok=0 … result=fail`, a diagnostic their scripts do
  not gate on, and `c9fbc7ef` prints it identically in all three ports (addendum A).

## 22. SCHED-LOCK-FAIR1: FIFO admission to the scheduler locks

SCHED-LOCK-FAIR1 replaces the acquisition primitive of exactly two lock kinds:
* every per-CPU scheduler lock (rank 1L);
* the admission lock (rank 1G).

Both become `kernel::ticket_lock::TicketLockIrq`. Every other kernel lock keeps the TTAS
`SpinLockIrq` (§6 W1 is unchanged for them). The following are unchanged:
* per-CPU independence (one lock per CPU, §16.2);
* the order 1G → 1L → rank 2;
* reverse release in the retained whole-domain paths;
* mirror publication before the 1L release and notification after it;
* GP scheduling and placement.

RT policy and the queued-reply incarnation (§21.6) are outside this pass.

### 22.1 The primitive

Two `u32` counters, `next` and `serving`, share one 64-byte-aligned line. That is the footprint
of the TTAS lock's padded flag: `size_of::<TicketLockIrq<()>>() == size_of::<SpinLockIrq<()>>() == 64`,
checked by a hosted test.

* **lock:**
  1. save and mask local interrupts;
  2. draw `t = next.fetch_add(1, Relaxed)`;
  3. spin, still masked, until `serving.load(Acquire) == t`.
* **unlock** (guard drop): `serving.store(t + 1, Release)`, then restore the saved interrupt state.
* **try_lock:**
  1. save and mask;
  2. read `s = serving` (Acquire);
  3. `CAS next: s → s + 1`.

  This succeeds only when nothing is held or queued. On failure nothing is published and the
  interrupt state is restored. A try-lock never takes a place ahead of a queued entrant and never
  leaves an unserved ticket. No kernel path try-locks a scheduler lock today. The path exists, and
  is tested, so that adding one cannot barge.

**Interrupts are masked before the draw.** Otherwise an interrupt taken between the draw and
service, whose handler takes the same lock, would queue behind its own interrupted context forever.
The wait stays masked for the same reason.

**Wraparound.** Only equality and the wrapping difference `t − serving` are used. Both are exact
while fewer than 2³² tickets are outstanding. At most one ticket per CPU per lock can be
outstanding:
* interrupts are masked from the draw to the release;
* no path re-acquires a scheduler lock it holds.

So at most `MAX_CPUS` = 64 tickets are outstanding. The try-lock's read→CAS window is the one ABA
exposure (A4).

**Ordering.** The Acquire load that sees `serving == t` synchronizes with the previous holder's
Release store, so each section happens-before the next. The draw is a Relaxed RMW: ticket
uniqueness and order come from the modification order of `next`, and no data is published through
it.

**Why a ticket lock, not MCS.**
* Both are FIFO with the same entrant bound.
* MCS needs a queue node per held lock per CPU. A CPU can hold up to 65 scheduler locks at once
  (1G, then all 64 1L in the coherent view), so that is 65 cache-padded nodes per CPU, or about
  266 KB of nodes at 64 CPUs.
* The ticket lock adds no state.
* MCS's advantage, local spinning, matters at contention levels these locks do not have: 1L is
  per CPU, and 1G is taken only by admission and the coherent view.

### 22.2 The contention bound

**Theorem (FIFO admission).** Let entrant E draw ticket `t` on a scheduler lock L. E is served
after exactly the entrants whose tickets precede `t` in `next`'s modification order and were
outstanding when E drew. No entrant that draws after E is served before E.

At most N − 1 earlier entrants exist, where N is the number of CPUs online. That follows from the
one-outstanding-ticket-per-CPU argument in 22.1.

**Proof sketch.** `serving` advances only by the holder's release, by exactly one, from `t` to
`t + 1`. A ticket `u` is served only when `serving == u`. So service follows ticket order without
gaps. A try-lock takes ticket `s` only when `next == serving == s`, so it never takes a place
ahead of anyone.

**What this bounds.** The number of sections that complete before E's, which is at most N − 1.
Unlike W1, the wait cannot be lost to the same CPUs again and again.

**What this does not bound.** Time. E's wait is the sum of at most N − 1 sections, each of which
must itself complete (22.3).

### 22.3 Assumptions for those holders to progress

* **A1 — holders run.** A holder runs with interrupts masked and is never descheduled inside a
  section. True by construction on every port (no kernel preemption, §18.3).
* **A2 — no IPI-acknowledgement wait under 1L, 1G or a lock nested in them.**
  * Kernel traps already run masked (§6 W3).
  * Shootdowns are fire-and-forget:
    * x86_64 queues the IPI, and the reaper submits and continues;
    * AArch64 uses broadcast TLBI;
    * the RISC-V SBI remote fence is served by M-mode firmware, which S-mode masking does not
      affect.
  * The x86 `wait_for_ack` has test callers only.

  So the masked wait adds no dependency on this CPU taking an interrupt. A2 must hold for any
  future code under these locks, including code under rank 2 or 3 taken inside a 1L.
* **A3 — every section terminates in bounded work.** **Open.** It needs the section inventory
  below and the per-rank bounds of the locks nested inside.
* **A4 — no try-lock ABA.** `next` would have to advance by exactly 2³² during one masked
  read→CAS window. With at most 64 outstanding tickets and masked sections, that needs 2³² complete
  acquisitions inside a few instructions.

### 22.4 Critical-section inventory (landed tree)

The census covers 124 sections, rerun on the candidate (121 on the base; the 3 new ones are the
witness probe's):
* `with_cpu_sched_split`;
* `with_cpu_sched_and_tcbs_split`;
* `with_cpu_admission_split`;
* `lock_cpu`, `lock_cpu_admission` and `lock_all`;
* the broad `scheduler_state` and `with_scheduler_state[_mut]`;
* the kthread and witness sections.

They break down as follows:
* **Nested rank 2 (task table):** 35 sections. These are:
  * the selection filter (W2);
  * the planners;
  * the `*_and_tcbs_split` family.

  Rank 2 is a TTAS `SpinLockIrq`, so the time a 1L holder waits for it is W1-unbounded. This is
  the first open bound.
* **Nested rank 3 (IPC):** `commit_blocking_send_split`. Rank 3 is TTAS as well.
* **Queue scans:**
  * W2 selection: at most 192 candidates, each with a rank-2 TCB lookup of at most 512;
  * W8 membership: at most 256 probes;
  * W9 `RingQueue::remove_tid`: at most 64 shifts.

  (As landed for SCHED-LOCK-FAIR1. RT-SCHED1A corrects W2 to 229 candidates and W9 to 97 link
  steps, §23.4.)

  `queue_advance_select_step_split`, `enqueue_committed_receiver_inner`,
  `withdraw_queued_tid_on`, the witness idle scan and a test-only walk are the 5 scanning sections.
* **Kernel-thread admission:** lock-free (atomics), outside 1L.
* **The coherent view:** takes 1G and then every 1L in ascending order. That is 65 FIFO waits in
  sequence; its own bound is 65 × (N − 1) sections. Production has no caller (§21).
* **Synchronous printk (W7).** 12 sections logged under 1L on the base. SCHED-LOCK-FAIR1 moves every
  scheduler-only diagnostic whose facts can be captured under the guard to after the release (22.5).
  9 sections still log under the lock:
  * the fatal `FIRST_USER_PIN_VIOLATION` (owner revalidation and `enqueue_then_dispatch`). An
    `assert!` follows it; a deferred line would never print.
  * `IPC_RECV_PROOF_SENDER_WAKE_WAITER_PRESENT` in `commit_blocking_send_split`. It is a
    knob-gated proof marker, under rank 3, whose ordering against the IPC proof is part of its
    grader.
  * `DEBUG_*` logs, compiled out (`const false`).
  * The broad-path sections in `boot/exec_state.rs`, `boot/scheduler_state.rs` and
    `boot/ipc_state.rs`. They run under the broad lock with every 1L held.
  * `PriorityScheduler`'s "failed to re-enqueue preempted task". The SCHED-FULL-ROT1 capacity
    proof makes it unreachable.

  Each of those takes `PRINTK_DRAIN_LOCK` (TTAS) and may wait on the UART (W7). This is the
  second open bound.

### 22.5 Diagnostics moved after the release

The facts are captured under the guard and printed after it, in the order raised:
* `D6_LOCAL_DISPATCH_STEP_SPLIT` (`d6_genuine_local_dispatch_observe`);
* `D6_GENUINE_MUT_DISPATCH_STEP_SPLIT` and `DISPATCH_STEP_REFUSED_CPU_MISMATCH`
  (`d6_genuine_local_dispatch_step_mut`);
* `DISPATCH_STEP_REFUSED … reason=cpu_offline` and `DISPATCH_STEP_NONE_ACCEPTABLE`
  (`queue_advance_select_step_split`);
* `SCHED_BLOCK` (`commit_blocking_send_split`, when the outcome is `Committed`);
* `BOOTSTRAP_ENQUEUE_VERIFY` (`enqueue_then_dispatch_on_cpu_split`);
* `SCHED_ENQUEUE_DENIED_WAKE_ONLY` and the AArch64 `AARCH64_WAKE_ONLY_AP_QUEUE_REJECTED`, raised
  inside `CpuView::enqueue_with_priority`.

The last two are deferred through the per-CPU `DeferredDiags` buffer, which holds 4 entries plus a
dropped count reported as `SCHED_DEFERRED_DIAG_DROPPED`:
* `CpuSchedGuard::drop` publishes the mirror, takes the buffer, releases 1L, then prints;
* `SchedAllGuard::drop` collects every CPU's buffer while releasing in reverse, releases 1G, then
  prints;
* the exclusive (lock-free) view prints when it is dropped.

Every moved line keeps its text and its order relative to the operation it reports. Each is
printed before the function returns, so a grader that reads it after the operation sees the same
sequence.

### 22.6 Witness and checks

**Hosted.** The `fair1_*` tests (`src/kernel/sched_fair1_tests/tests.rs`) run on the real
`SchedDomain` locks:
* **1L:** three peers queue in a known order on 1L[1], each started only after the previous one is
  seen queued through the lock's outstanding-ticket count. The holder then releases and re-acquires
  at once. The service order, recorded under the lock, is `[P1, P2, P3, H]` with consecutive
  tickets.
* **1G:** the same, with the peers on the production admission path (1G, then 1L).
* **The coherent view:** it queues on a held 1L in order and leaves no ticket unserved.
* **Negative control:** the order check rejects a sequence in which a known earlier entrant is
  overtaken.
* **IRQ state:** interrupts are masked before the draw and restored on release, through a hosted
  IRQ model, since the hosted `irq_save` is a no-op.
* **Wraparound:** a base of `u32::MAX − 2`.
* **The try-lock:** it never barges and never strands a ticket.
* **The entrant bound:** 8 threads × 2000 rounds never find more than N − 1 entrants ahead.
* **Footprint.**

**Live.** The SCHED-LOCK1 witness (§17.8), extended under the same feature, boot and grader. Each
holder counts under the lock it holds:
* acquisitions;
* contended acquisitions;
* the maximum number found ahead;
* service gaps;
* A-B-A yields;
* queued handoffs.

Before the measurement window opens, a deterministic probe runs on 1L[0] and on 1G:
1. CPU 0 holds ticket `t1` until a peer CPU has announced that it is drawing and the lock shows a
   second outstanding ticket;
2. CPU 0 records `FAIR_HOLD`, releases, and draws `t2` at once;
3. the peer records `FAIR_PEER(ty)` under the lock.

Record sequence numbers are reserved under the lock, so the record order is the service order; it
is never inferred from serial-log arrival. The grader requires:
* `t1 < ty < t2`, by wrapping difference;
* `ty` among the tickets outstanding at the release;
* `t2` drawn after all of them;
* the peer's record before the re-acquisition's;
* no gap on any lock;
* at most N − 1 entrants ahead;
* every 1L and 1G acquired;
* both probes contended and proved.

The grader self-test has 9 fair cases (one valid trace and 8 negative controls); the fixture
corpus has 6 fair negative controls. The same boot still grades SYNCHRONIZED independence and the
NATURAL trace, including remote enqueues, notifications and idle wakes.

### 22.7 Status

* **SC-INV-1 / W1 for 1L and 1G:** the wait is now FIFO, with at most N − 1 earlier entrants
  (22.2). No time bound is claimed. A3 is open because of the nested rank-2 and rank-3 TTAS waits
  and synchronous printk (22.4).
* **SC-LOCK-2:** a progress argument now exists for the scheduler locks themselves: FIFO plus A1,
  A2 and A4. It still needs A3 for a bound, so it remains **PARTIAL**.
* **QEMU timings** in the evidence are measurements, not bounds.

### 22.8 Evidence (candidate `b7263d21`)

The runner and addendum A were hashed before they ran (`qual/predeclared.sha`), and every log was
kept. Unrelated coverage reuses the SCHED-LOCK2B evidence (§21.7). No historical matrix was run.

* **Hosted:**
  * fmt;
  * the serial lib suite: 6,715 passed;
  * `--tests`: 43 binaries, 7,112 passed;
  * the grader CLI corpus.
  * Focused subsets, each with its test count: `fair1_` 9, `sched_lock1` 20, `sl1_` 19,
    `lock_order` 4, `census` 33, `abi` 271, `stage199d` 427, `u3_ed` 27, `kthread` 42,
    `ap_sched1` 15, `sl2b_` 9, `sl2a_` 15, `task_enqueue` 9, the wake-only policy guard 1,
    `overtaken` 23, `reap` 49, `futex` 327, `ipc_timeout` 4, `sr_place1` 9. The `apsched` filter
    matched no hosted test; the AP-scheduling workload runs live below.
  * The contract gate and doc enforcement.
  * The witness feature cross-checked on all three targets.
* **Lock order:** the same 30 descending sequential-pair types on the candidate and on `dce48596`,
  none new.
* **Live** (the SCHED-LOCK1 witness, extended, SMP2, one boot per port). Each seals
  `SL1W_SEAL … result=pass`. Every boot also passes the AP-scheduling workload, with
  `idle_wakes=3_ipi`, and replays its NATURAL trace exactly.

  | port | kernel / initramfs | acquisitions | contended | max ahead | gaps | probe 1L[0] t1/ty/t2 | probe 1G t1/ty/t2 | remote adds / notifications |
  |---|---|---|---|---|---|---|---|---|
  | x86_64 | `b67c4c64…` / `305736ed…` | 8,492 | 16 | 1 | 0 | 6195/6196/6197 | 45/46/47 | 23 / 36 |
  | AArch64 | `34bac2f0…` / `6a535fe9…` | 8,544 | 9 | 1 | 0 | 5836/5837/5838 | 24/25/26 | 20 / 85 |
  | RISC-V | `9c5cb234…` / `32a08478…` | 8,126 | 6 | 1 | 0 | 5680/5681/5682 | 25/26/27 | 18 / 32 |

  The boot times (60.0 s, 16.8 s, 10.8 s under QEMU TCG) are measurements, not bounds. A second
  topology was not needed: SMP2 exercises every required case.
* **Negative controls,** each on the candidate with the tree restored (porcelain 0):
  * masking after the draw: the IRQ test fails;
  * a try-lock that takes `next` while the lock is held: the try-lock test fails;
  * a barging (TTAS-like) draw in place of `fetch_add`:
    * hosted, 6 of the 9 `fair1_` tests fail, including both rapid-reacquire tests;
    * live x86_64 (kernel `1d8faf8c…`): the workload still passes, since mutual exclusion is
      intact, but no probe ever saw a second outstanding ticket in 8 attempts (4 per lock). The
      grader fails it with `fair-coverage`.
  * W1's own live log mutated, with the CRC recomputed: a re-acquire that drew the peer's ticket,
    and a service gap on 1L[1]. Both are `fair-order`.
* **Sizes** (default builds of C and B with each port's own artifact script; B reproduces the
  SCHED-LOCK2B x86_64 kernel `03430ead…`):

  | port | `.text` B → C | data/bss symbols | out-of-line 1L lock |
  |---|---|---|---|
  | x86_64 | 1,302,494 → 1,313,822 (+11,328, +0.87 %) | +8,192 (`BOOTSTRAP_SHARED_KERNEL`) | TTAS 67 B → ticket 61 B |
  | AArch64 | 1,001,648 → 952,724 (−48,924, −4.88 %) | +8,192 (same) | TTAS inlined at every site → ticket out of line, 72 B |
  | RISC-V | 746,996 → 757,120 (+10,124, +1.36 %) | +8,192 (same; +6,184 net with merged-global churn) | TTAS 56 B out of line → ticket inlined (`amoadd.w` 21 → 185) |

  Scheduler state (hosted layout; every port is LP64):
  * the lock is 64 B, unchanged;
  * `CpuSched` 5,496 → 5,608 (+112: the deferred-diagnostic buffer);
  * `CpuCell` 5,632 → 5,760 (+128 at 64-byte alignment), so +8,192 B for 64 CPUs;
  * `Admission` 40 and `SchedDomain` 192, unchanged.
* **The uncontended path changed.**
  * Acquire is still one atomic RMW and one load, but in the other order, with interrupts masked
    first:
    * x86_64: TTAS was a load, then `cli`, then `lock cmpxchgb`. The ticket lock is `cli`, then
      `lock xaddl`, then a load of `serving`.
    * AArch64 (no LSE): an `ldxr`/`stxr` add loop, then `ldar`.
    * RISC-V: `amoadd.w`, then an acquire load.
  * Release stores `t + 1` in place of `false`.
  * TTAS restored interrupts and re-spun while the lock was held. The ticket lock spins masked.
* **Inherited outside the `yarm` package:**
  * `yarm-server-runtime`'s `runtime_reexports_curated_runtime_surfaces`;
  * a `yarm-control-plane-servers` doctest.

  Both fail identically on `dce48596`, in a development `--workspace` run.

---

## 23. RT-SCHED1A: fixed-priority RT selection on the shared owners

RT-SCHED1A puts the RT-P1 selection rules (SC-PRI-10 to SC-PRI-13) on the production paths that
GP already uses. It adds no second dispatcher (SC-GP-2). The profile is a deployment
configuration: `yarm.sched_profile=rt|gp` on the boot command line. Unset means GP, and GP
decisions are unchanged.

The pass covers one active scheduling domain. It does not implement:
* scheduling contexts, budgets, replenishment or overrun debt (SC-CTX-1…8; RT-SCHED1B, §24);
* partition windows and the window-boundary rules (SC-PART-*, SC-PRI-12 (e));
* budget exhaustion (SC-PRI-12 (f));
* asynchronous preemption of kernel code, including kernel threads (they stay cooperative,
  §18.3);
* any time bound (23.6).

### 23.1 What is implemented

| Rule | Implemented as | Owner |
|---|---|---|
| SC-PRI-10: 32 levels, 0 highest | `TaskPriority(u8)`, `LEVELS = 32`; GP keeps levels 0, 1, 2 (`High`, `Normal`, `Low`) with the same indices | `crates/yarm-kernel/src/scheduler.rs` |
| SC-PRI-10: priority fixed at configuration, bound to the context | TCB `sched_priority`, written only by `task_enqueue::configure_priority_locked` before the incarnation's first placement; sealed by the placement that binds its home (`bind_home_locked` / `fix_home_locked`); a later configuration is refused `Sealed` | `task_enqueue` (rank 2) |
| Kernel-thread priority | the level given to `KThreadPool::create`, stored per incarnation and re-used by every wake and yield | `kthread` |
| SC-PRI-11: FIFO at equal priority, no time-slicing | per-level FIFO lists; under RT a tick preempts only for a strictly higher queued entry (`CpuView::tick`, `would_preempt_next`) | `scheduler` (1L) |
| SC-PRI-12 (a): preempted by strictly higher → head | `PriorityScheduler::requeue_current_at_head` (`preempt_reenqueue_head_only`), run by `SharedPreemptOwners` in the one yield transaction | `scheduler`, `yield_txn` |
| SC-PRI-12 (b): explicit yield → tail | unchanged NR 0 transaction (`SharedYieldOwners`); kernel threads: `yield_now` | `yield_txn`, `kthread` |
| SC-PRI-12 (c): block → removed | unchanged | `task_transition` |
| SC-PRI-12 (d): wake → tail | unchanged enqueue, at the incarnation's own level | `task_enqueue` planners + commit |
| SC-PRI-13: a wake is a scheduling point | local wake: `hal::notify_enqueued` raises this CPU's own reschedule interrupt; remote wake: the existing reschedule IPI after the 1L release; arrival on a running CPU: `syscall_split::settle_rt_reschedule`; on a kernel thread: `sched_point` | below |
| Kernel threads in the real selection | the unfiltered selection never skips a higher-priority kernel thread for a lower user entry (§19.3 rule, now enforced across levels) | `scheduler` |

**IPC handoffs.** No IPC path switches directly to a receiver. A receiver woken by IPC is placed
through the same planners and commit seams (`wake_tid_to_runnable_split`,
`sr_enqueue_committed_receiver_split` and its reconciled twin) at **its own** configured level,
read by `task_priority_split_read` / `priority_of_locked`. The receive path's entering priority is
the scheduler's own record of the current entry. Nothing inherits or donates a priority or a
budget; a higher receiver then preempts the sender at the sender's next scheduling point, exactly
as any wake does.

**GP.** With the profile unset or `gp`:
* the class rule (`priority_for_class`) is the only source of a level, and no task is configured;
* a wake never displaces the running task (SC-PRI-4) and nothing is raised locally;
* quantum expiry requeues at the tail (SC-PRI-3);
* a kernel thread's scheduling point rotates it to the tail.

The one GP-visible change is the unfiltered-selection rule above, and no GP kernel thread is
created at a different level from user work (every creator uses `Normal`).

### 23.2 The wake path to a scheduling point

1. **Publication.** The waker commits the enqueue on the target's home CPU through the existing
   planner (reserve → claim → commit, home incarnation checked under the target's 1L). The
   scheduler lock is released.
2. **Notification after unlock.** `hal::notify_enqueued(target)`:
   * remote target: the existing reschedule IPI (x86_64 vector 0xF1, AArch64 SGI, RISC-V SSIP
     with the per-CPU pending bit);
   * local target, RT only: the same interrupt raised on this CPU (x86_64 ICR self shorthand,
     AArch64 SGI to its own mask, RISC-V own pending bit + `sip.SSIP`). Interrupts are masked at
     every caller, so it stays pending until the CPU next leaves masked kernel code.
3. **Arrival.**
   * On a running user task (x86_64: the 0xF1 stub hands a ring-3 arrival to the shared trap
     path when `RT_USER_RESCHED_HANDOFF` is set; AArch64 / x86_64: the SGI branch of
     `trap_entry`; RISC-V: the IPI block off the idle boundary): `settle_rt_reschedule` re-reads,
     under that CPU's 1L, whether a strictly higher entry is queued. If not, `Declined`: nothing
     moves (an equal-priority wake keeps FIFO). If so, it runs the SAME transaction a preempting
     tick runs — the exact `Running → Runnable` of the entering incarnation, the head requeue,
     the one-shot Yield deferral — and the existing post-lock drain selects through the one
     selection owner. The interrupted frame is the outgoing task's (captured by the bridge on
     x86_64 and AArch64; the asynchronous-preemption snapshot on RISC-V, the timer arm's owner).
   * On a running kernel thread: the arrival sets `need_resched`; the thread's next
     `sched_point` re-checks under its 1L and yields to the head only for a strictly higher
     entry (`rt=true`), else keeps the CPU.
   * At the idle boundary: the existing idle advance.
4. **Coalescing and races.** Several raises coalesce into one arrival; the arrival decides from
   the queue as it is then, so a wake whose task already ran, blocked or was withdrawn settles as
   `Declined`. A transaction that cannot commit (a deferral already held, a refused transition)
   settles `Deferred` and mutates nothing; the higher entry stays queued and the next scheduling
   point (arrival, tick, the task's own block or yield) asks again.

The cost: under RT every local enqueue raises an interrupt, including equal and lower ones that
then decline. The RT core smokes count them (23.7).

### 23.3 Storage: one pool per CPU, 32 linked FIFOs

| Representation | Per CPU | 64 CPUs |
|---|---|---|
| Base: 3 rings × 128 slots | 3 × 1,040 B = 3,120 B | 195 KiB |
| 32 rings of the same capacity | ≈ 33 KiB | ≈ 2.1 MiB |
| **RT-SCHED1A: one 256-entry pool, 32 singly linked FIFOs** | ≈ 2.8 KiB (`POOL_SLOTS × (8 + 2)` + `32 × 6` + bitmap) | ≈ 180 KiB |

Thirty-two fully provisioned rings would hold capacity no admission rule can fill. The pool is
sized by occupancy instead (23.4). Push at either end and pop at the head are O(1); the highest
non-empty level is one `trailing_zeros` of a 32-bit bitmap; removing an entry walks only its own
level. The measured `size_of` deltas are in 23.7.

### 23.4 Occupancy bounds (correcting "192")

Admission keeps the per-level rule (`len + reserved < MAX_RUN_QUEUE = 64`) and adds a per-CPU total
over every level: user queued + reserved < `MAX_RUN_QUEUE_TOTAL = 3 × (64 + 1) = 195`.

* **It refuses nothing GP admitted.** SCHED-FULL-ROT1 bounds each level at 64 + 1 user entries,
  so reaching 195 over three levels needs every level at 65, which the per-level rule already
  refuses. Under RT it is what stops 32 × 64 entries.
* **Entries per CPU**, all levels: `MAX_QUEUED_PER_CPU = 195 + 1 + 32 + 1 = 229 ≤ 256`:
  * 195 admitted user entries — exited entries that stay queued until a dispatch discards them
    count here, since they were admitted;
  * 1 rotation slot (the occupant requeued without admission);
  * 32 kernel threads (`KTHREAD_CAPACITY`; each queued only on its home, at most once);
  * 1 for the AP idle placeholder.

  Reservations hold no entry until filled, and their fill was admitted when reserved.
* **Per level** the physical bound stays `MAX_QUEUED_PER_PRIORITY = 64 + 1 + 32 = 97`.

The old "192 per CPU" (§1.1, the §2 path inventory, §6 W2/W8, §17.2 and §22.4) counted three rings of 64. It was already
wrong for the base: each level could also hold the rotation slot and up to 32 kernel threads, so
the base bound was 3 × 97 = 291. The corrected bounds:

| Item | Base | RT-SCHED1A |
|---|---|---|
| W2 accepted selection | ≤ 291 candidates (stated 192), each a rank-2 TCB scan ≤ 512 | ≤ 229 candidates, each a rank-2 TCB scan ≤ 512 |
| W8 membership linear fallback | ≤ 291 + 1 (stated 192 + 1) | ≤ 229 + 1 |
| W9 remove one entry | ≤ 64 shifts (ring) | ≤ 97 link steps (its own level) |
| Highest level | 3 probes | one `trailing_zeros` |

### 23.5 Kernel threads

Kernel threads go through the same selection. The unfiltered `dequeue_highest` / `peek_highest`
return nothing when the highest non-empty level holds only kernel threads, so a user entry at a
lower level can never be selected past them: a user yield storm cannot bypass a ready
higher-priority kernel thread (§19.3, now across levels). The drain owner runs it.

Kernel threads remain cooperative. A higher-priority wake while one runs is honoured at its next
`sched_point`, which yields to the head of its level; `yield_now` goes to the tail. Under GP a
pending reschedule still rotates it to the tail.

### 23.6 What still prevents a time bound

* Nested waits inside 1L: rank-2 (task) and rank-3 (IPC) TTAS locks (§22.4), unbounded.
* The masked selection itself: ≤ 229 candidates × a 512-entry TCB scan (W2).
* Synchronous printk under masked sections (W7), on every tick and on the RT markers
  (`RT_RESCHED_DECLINED`, `RT_PREEMPT_COMMITTED`).
* The whole masked trap (W3), firmware calls (W5) and frame allocation (W6).
* Kernel threads: a higher wake waits for the running thread's next `sched_point`, whose
  distance is the thread's own code.
* Observed live, not a defect: under RT the level-0 supervisor's one-tick receive-timeout poll,
  with its synchronous logging, takes nearly all of each 10 ms RISC-V TCG tick on CPU 0, so
  level-20 work there progresses only in slivers. GP's quantum rotation hides this. RT gives the
  supervisor what its level asks for.

### 23.7 Evidence (candidate `67351f6b`)

The runner was hashed before it ran, with the grader and the witness runner
(`qual/predeclared.sha`), and every log was kept. Unaffected coverage reuses the SCHED-LOCK-FAIR1
evidence (§22.8). No historical matrix was run.

* **Hosted:**
  * fmt;
  * the serial lib suite: 6,732 passed;
  * `--tests`: 43 binaries, 7,129 passed;
  * `yarm-kernel` crate: 10 passed (the `TaskPriority` tests);
  * the grader self-test: one passing record and 14 mutants, each caught by its rule.
  * Focused subsets, each with its test count: `rt1a_` 15, `kthread` 43, `sched_full_rot` 15,
    `run_queue` 7, `the_seam_reuses` 1, `sched_lock1` 20, `sl1_` 19, `fair1_` 9, `lock_order` 4,
    `census` 33, `abi` 271, `stage199d` 427, `u3_ed` 27, `ap_sched1` 15, `sl2b_` 9, `sl2a_` 15,
    `task_enqueue` 9, `overtaken` 23, `reap` 49, `futex` 327, `ipc_timeout` 4, `sr_place1` 9.
  * The contract gate and doc enforcement.
  * The default kernel and the witness feature cross-checked on all three targets.
* **The `rt1a_` tests** drive the production owners (`CpuView`, the planners and commit,
  `configure_priority_locked`, the yield transaction over its split owners,
  `settle_rt_reschedule`, the IPC receiver seams, genuine hosted kernel threads):
  * priority extremes (level 0 first, level 31 last);
  * equal-priority FIFO;
  * wake and yield at the tail;
  * head requeue on a strictly higher wake and on a preempting tick;
  * an equal or lower wake declined;
  * a full level still taking back its preempted occupant at the head (SCHED-FULL-ROT1);
  * the per-CPU total admission;
  * the configured priority bound to the incarnation and sealed at its first placement;
  * IPC receivers at their own level;
  * GP quantum rotation and non-preempting wakes;
  * a higher wake honoured at a running kernel thread's `sched_point`, an equal one not
    rotating it, and GP still rotating.
* **Lock order:** the same 30 descending sequential-pair types on the candidate and on `bf06be4c`,
  none new.
* **Live: the RT witness, SMP2, one boot per port,** `yarm.sched_profile=rt`. Each seals
  `RTW_WITNESS_SEAL … result=pass`, inside a core smoke that passes under the RT profile. Every
  rule passes (ID, SEAL, PHASES, A, B, C, D) and no record line is damaged.

  | port | kernel / initramfs | records | A: UA yields at H0's 3 runs | B cause | C head-position cause | RT commits / declines |
  |---|---|---|---|---|---|---|
  | x86_64 | `422d6f8e…` / `4263535a…` | 67 | 920, 1418, 2004 | 1 | 1 | 376 / 117 |
  | AArch64 | `9917dfd1…` / `828b7bca…` | 66 | 69, 106, 138 | 1 | 1 | 38 / 126 |
  | RISC-V | `8b5e0782…` / `a5a11dd5…` | 79 | 2, 2, 3 | 1 | 1 | 1,279 / 193 |

  RISC-V's UA counts are the supervisor starvation in 23.6. The runs took 640 s, 43 s and 269 s
  under QEMU TCG; the x86_64 and RISC-V core smokes run QEMU to their budget. These are
  measurements, not bounds.
* **Default (GP) and RT core smokes** of the default C kernels, SMP2 on each port: all pass.
  * GP prints no `YARM_SCHED_PROFILE` and no RT marker.
  * RT prints `YARM_SCHED_PROFILE profile=rt route=construction`. Its only RT markers are local
    `RT_RESCHED_DECLINED cpu=0 cause=1` (486, 124 and 3,960): equal or lower wakes declining,
    the cost noted in 23.2.
* **Negative controls,** each on the candidate with the tree restored (porcelain 0):
  * **position** — a strictly-higher preemption requeues at the TAIL:
    * hosted: 3 `rt1a_` tests fail (the two head-requeue tests and the full-level one);
    * live RISC-V: the witness fails C and PHASES. E took CPU 1 as soon as H1 parked, ahead of
      UB, so the yield request never came.
  * **preemption** — an EQUAL priority preempts (and a tick rotates equals):
    * hosted: 4 `rt1a_` tests fail;
    * live RISC-V: the witness fails ID and SEAL. The level-0 system servers then preempt one
      another on every wake (12,688 commits), CPU 0 never reaches idle, and the witness never
      leaves its first phase. The grader's own `c_preempt` mutant covers the targeted rule.
* **Sizes** (default builds of C and B with each port's own artifact script). B reproduces the
  SCHED-LOCK-FAIR1 kernels `5412473e…`, `94889606…`, `b59e0040…`.

  | port | `.text` B → C | `.bss` B → C |
  |---|---|---|
  | x86_64 | 1,313,822 → 1,331,726 (+17,904, +1.36 %) | 24,596,496 → 24,576,129 (−20,367) |
  | AArch64 | 952,724 → 894,276 (−58,448, −6.13 %) | 75,448,960 → 75,429,312 (−19,648) |
  | RISC-V | 757,120 → 759,450 (+2,330, +0.31 %) | 92,138,328 → 92,116,776 (−21,552) |

  The AArch64 `.text` drop is measured, not analysed: code generation around the pool replaced
  the ring code.

  Scheduler state (hosted layout; every port is LP64):
  * `RunQueues` 2,760 B;
  * `PriorityScheduler` 5,472 → 5,160 (−312);
  * `CpuSched` 5,608 → 5,296;
  * `CpuCell` 5,760 → 5,440 (−320 at 64-byte alignment), so −20,480 B over 64 CPUs;
  * `Admission` 40 and `SchedDomain` 192, unchanged.
* **Development history.** Every failed development run is kept with the evidence (`dev/`):
  * a no-FP exclusion the image check refused;
  * an initramfs from an older dirty tree, refused by the artifact binding;
  * the grader's first A, C and D rules, which assumed no level-0 load on CPU 0, cause 1 only,
    and the first resume after the wake;
  * seven source-guard failures in the first full run. Four were re-derived for new,
    classified sites: one timer drive, the ninth broad-skip arm, the selection owner's window in
    two guards. The RISC-V mailbox guard now enumerates `raise_local_reschedule`. Two were met in
    code: the RT scheduling point's 1L read moved to `runtime.rs`, and the test fixture uses
    `set_task_status_for_test`.

### 23.8 Remaining gaps

* **The queued-reply incarnation gap (§21.6) is unchanged.** `sr_enqueue_committed_receiver_split`
  still admits the TID's current incarnation (`0`). It now reads that incarnation's configured
  priority, which inherits the same gap: a TID reused before the commit is placed at its own
  configured level.
* Priorities are configured by the kernel's deployment provisioning only; there is no user ABI.
  The GP classes keep their levels (0, 1, 2) under RT, so any configured level > 2 runs below
  every system server.
* One scheduling domain; no scheduling contexts, budgets or partitions (above).

## 24. RT-SCHED1B: budgeted fixed-priority scheduling in one domain

RT-SCHED1B adds scheduling contexts and budgets (SC-CTX-1…8) to the RT-SCHED1A profile. It runs
in one active scheduling domain, through the owners §23 qualified:
* the enqueue planners and commit;
* the yield transaction over its preemption owners;
* the RT scheduling point `settle_rt_reschedule`;
* the preempting tick;
* the one selection owner;
* a kernel thread's `sched_point`.

It adds no lock and no second dispatcher. GP stays the default, and GP decisions are unchanged:
no GP CPU binds a context or charges anything.

It does not implement:
* partitions, windows or the per-frame system allowance (PARTITION1: SC-PART-*, SC-EXEC-5);
* earliest-deadline timer programming (SC-TIME-5);
* sub-tick enforcement (SC-CTX-6);
* a health monitor or any recovery owner for a latched context;
* a user ABI for budgets.

### 24.1 The configuration that enables enforcement

Budget enforcement is on exactly when the boot command line carries **both**
`yarm.sched_profile=rt` **and** `yarm.sched_budget=on` (or `=1`).

| Command line | Result |
|---|---|
| neither | GP: no contexts, nothing charged |
| `yarm.sched_profile=rt` | RT-SCHED1A selection, no budgets (unchanged) |
| `yarm.sched_profile=rt yarm.sched_budget=on` | **RT with budgets** on every online CPU |
| `yarm.sched_budget=on` without the RT profile | **refused, fail closed**: `SchedDomain::set_budget(true)` returns `false` under GP and nothing is enabled |

The boot prints one line with the outcome and the clock it measures in, for example:

```text
YARM_SCHED_BUDGET req=on profile=rt result=enforced route=construction clock=global_scheduler_tick owner=cpu0 grain=1tick enforce=tick period_ns=10000000 pool=32 default=64/64
```

`result=` is `enforced`, `refused_gp` or `off`. `route=` names the boot order. x86_64 reads its
command line before the domain exists, so the construction applies the request. AArch64 and
RISC-V read it after, so `install_sched_budget_on_live_domain` applies it to the live domain.

**Where budgets come from.** The kernel's deployment provisioning is the only configuration owner,
as for priorities (§23.8).
* A user thread's budget is written by `task_enqueue::configure_budget_locked` (rank 2) before
  the incarnation's first placement. It is sealed by the same seal as its priority, so a later
  configuration is refused `Sealed`. `BudgetParams::validate` refuses `B = 0`, `B > T` and
  `T > 2^32`, and nothing is written on a refusal.
* A kernel thread's budget is given to `KThreadPool::create_budgeted`; `create` passes none.
* **Every other thread placed on a budgeted CPU is bound to the default template `B = T = 64`
  ticks:** system servers, ordinary tasks, the witness's own helpers. It is accounted like any
  context. It can never be exhausted by execution alone, because its last tick is charged at the
  release instant that replenishes it (SC-CTX-7).

### 24.2 Clocks and timer programming

**One clock measures both execution and release instants: the global scheduler tick**
(`SchedDomain.clock`). Only `CLOCK_OWNER_CPU` (CPU 0) advances it, one per clock-owner timer
interrupt (SC-TIME-1/2). Every CPU reads the same atomic.

`CLOCK_MONOTONIC` is not used. On x86_64 it is a global nondecreasing clamp over per-CPU TSC
readings. The QEMU `qemu64` CPU reports no invariant TSC, and cross-CPU TSC synchronization is not
established (SC-TIME-4). So a difference of two `CLOCK_MONOTONIC` reads taken on one CPU is clamped
by other CPUs' readings, and is not a valid elapsed-time measurement there. AArch64's system
counter and RISC-V's `time` are architecturally shared, but they are not calibrated against a
discovered frequency either (SC-TIME-3). The global tick is the one clock with a validity argument
on every port:
* it has a single writer and is monotonic;
* every CPU reads the same value;
* an elapsed interval on a CPU is the difference of two reads of that one counter.

Nothing depends on per-CPU counters or on their synchronization. The cost is the unit: one tick,
whose wall-time length drifts with the interrupt-to-rearm latency (SC-TIME-3/6 stay open).

**Accounting telescopes.** Every 1L section of a budgeted CPU begins with `budget_sync`:
* it charges `now − acct` to whoever was `current` during the interval: its context, the idle
  ledger (no current, or the idle placeholder), or the **unaccounted** ledger (a thread with no
  context, which the default binding makes impossible);
* it sets `acct = now`;
* it then applies every due release.

`current` changes only inside 1L sections, so consecutive intervals cover the CPU's time exactly
once. On each CPU every elapsed tick is charged once, to one owner, across switch, block, idle,
exit and reuse. The sync runs from:
* `CpuSchedGuard::view`;
* `SchedAll::cpu`;
* `SchedAllGuard::view` and `SchedDomain::exclusive` (every CPU);
* the clock owner's `CpuView::tick`, again after it advances the clock.

**No new timer event is programmed.** Each CPU's existing periodic tick is its enforcement point,
and it keeps running while the CPU is idle: the idle advance of §17 and U9-TIMER5. Exhaustion and
releases are therefore detected at the first 1L section on that CPU after the clock reaches them,
which is at the latest its next tick.

The legacy cadence is untouched:
* `BOOTSTRAP_TIMER_DEADLINE_TICKS`, the quantum and the clock owner's increment are unchanged;
* IPC timeouts keep their tick deadlines; futex timeouts were tick deadlines too until
  FUTEX-ABS-BITSET1 made them `CLOCK_MONOTONIC` instants (§25), collected by the same collector at
  the same points. Budgets never read that clock.

**Granularity and lateness.**
* Granularity is one tick of the global clock (S).
* A release on CPU *n* is applied at most one CPU-*n* tick after the clock reaches it. In
  clock-owner ticks that is 1 + the phase skew between the two CPUs' timers (S in ticks; time
  **N**).
* Observed lateness, every graded cycle on every port: 24.7.
* An exhaustion takes effect at the CPU's next scheduling point (24.4). The overrun this costs is
  charged as debt (SC-CTX-5).

### 24.3 Contexts and the ledger

* **Storage.** Contexts live in each CPU's scheduler state, under that CPU's 1L. They are a
  fixed pool of `CTX_PER_CPU = 32` (`BudgetLedger`, SC-POOL-2). A binding beyond it is the typed
  refusal `SchedulerError::ContextPoolFull`, mapped to `KernelError::SchedulerFull`, and the
  placement fails. Nothing falls back to an unbudgeted thread.
* **A context** is `{home CPU, priority (the incarnation's configured level), B, T}`, with
  exactly one thread. It is bound to one exact incarnation (its stamp) on its home, in the same
  1L section as that incarnation's first placement:
  * user threads in `commit_enqueue_on_cpu_locked` and `commit_reserved_enqueue_on_cpu_locked`;
    a refused bind releases the reserved slot;
  * kernel threads at creation.

  The context id is `(CPU, slot)`.
* **Reuse.** A bind of a TID whose context carries a different stamp replaces it with a fresh
  context: an earlier incarnation's budget or debt is never inherited. A context is released:
  * when its incarnation is reaped (`retire_reap_claim`, both owners; the split owner takes the
    home's 1L after rank 2 is released);
  * when a kernel thread is reclaimed.

  Reap already requires the incarnation to be neither current nor queued on its home (§21), so
  a released context never leaves a queue entry behind.
* **Charging.** The rules are SC-CTX-4/5:
  * `use = min(remaining, elapsed)`; the rest is overrun, added to debt with checked arithmetic;
  * on overflow the debt saturates at `u64::MAX` and the latch is set;
  * exhausted means `remaining == 0` or latched.
* **Who is charged.**

  | Execution | Charged to |
  |---|---|
  | User execution | the running thread's own context (SC-CTX-2) |
  | Synchronous syscall and fault work | the trapping thread's context: it stays `current` for its whole trap (SC-EXEC-2) |
  | A kernel thread (an independent worker) | its own context, budgeted or default (SC-EXEC-3) |
  | Idle | the CPU's idle ledger |
  | Interrupt top halves, IPI service, the tick, selection and switch | inside the tick of whoever was current, at tick granularity; **counted** per CPU as essential work (`essential_ticks`, `essential_arrivals`). Separating their time and enforcing the per-frame allowance is PARTITION1 (SC-EXEC-5) |

### 24.4 Exhaustion, parking and the rejoin

* **At the next legal scheduling point an exhausted current loses the CPU, whatever its
  priority** (SC-CTX-3). `rt_preempt_wanted` is true for an exhausted current, even with nothing
  else queued. The scheduling points:

  | Point | Path |
  |---|---|
  | timer | `CpuView::tick` → preempting tick → yield transaction (head owners) |
  | IPI / reschedule arrival | `settle_rt_reschedule`, which also counts the arrival as essential work |
  | kernel thread | `sched_point` sees `rt=true` and yields; the thread stays cooperative and settles only there |
  | its own block or yield | unchanged transitions |

* **Parking** (SC-CTX-8). Where an exhausted Ready thread would get a queue position, it is
  PARKED instead:
  * the head or tail requeue of a preempted or yielding current;
  * an enqueue or reserved fill from a wake;
  * an IPC receiver placement through the same seams (SC-IPC-1).

  A parked thread:
  * has no queue position;
  * keeps its membership-table entry, so nothing places it twice, and a wake while it is parked
    preserves readiness without granting a position or budget;
  * holds a guaranteed rejoin slot. A user thread holds one reservation at its level
    (`reserved[p]`, counted by admission). A kernel thread uses the kernel-thread headroom of its
    level.
  * Withdrawal or release unparks it and returns the slot.
* **Releases** are at fixed instants `bind + kT`. The per-context epoch is its binding instant
  until PARTITION1 fixes the system epoch `E` (SC-POOL-4).
  * Each release pays `min(B, debt)` and leaves `remaining = B − paid`. The rest of the debt is
    carried, and the previous `remaining` is discarded.
  * Several due instants are applied in one O(1) step with the same result as one at a time.
  * A latched context advances its instants and is credited nothing (SC-CTX-4/5).
* **Same instant** (SC-CTX-7). Each section:
  1. charges the elapsed interval;
  2. applies the due releases in ascending slot order: each parked context left with budget
     rejoins its level's TAIL once, after giving back its reservation;
  3. then the scheduling decision runs.

  A running thread exhausted and replenished at the same instant therefore never becomes
  ineligible and keeps the CPU.
* **Capacity** (SC-POOL-3 for the budgeted configuration).
  * Every live incarnation placed on a budgeted CPU holds one of its 32 contexts: current,
    queued, parked, or exited but still queued and not yet reaped. So budgeted work holds at most
    32 entries plus parked slots per CPU, below one level's admission bound (`CTX_PER_CPU <
    MAX_RUN_QUEUE`, a compile-time assertion).
  * A pending reservation beyond that belongs to a wake whose commit must still bind a context.
    It either binds or is refused `ContextPoolFull`, and its slot is released.
  * A parked thread's slot was taken when it parked. For admission and for the physical pool it
    occupies exactly the slot it would hold if queued, so the §23.4 bounds (≤ 229 ≤ 256 entries
    per CPU, ≤ 97 per level) are unchanged.
  * Its rejoin consumes that slot (`push_unchecked_capacity`) and needs no admission. **A due
    replenishment cannot be refused, and cannot strand ready work**, by other parked threads,
    pending reservations or retained exits.
  * When the CPU is full, the pool refuses before any queue does
    (`rt1b_a_due_replenishment_cannot_be_stranded_by_a_full_cpu`).

### 24.5 Contract clauses

| Clause | Status after RT-SCHED1B |
|---|---|
| SC-CTX-1 | **ENFORCED** (RT + budget): one context per incarnation on its home, `0 < B ≤ T`, fixed priority; the partition field → PARTITION1 |
| SC-CTX-2 | **ENFORCED** at tick granularity: only the current thread's context is charged |
| SC-CTX-3 | **ENFORCED**: an exhausted context is ineligible at the next scheduling point, whatever its priority |
| SC-CTX-4 | **ENFORCED**: fixed instants, conserved repayment, no accumulation (epoch = binding instant until PARTITION1) |
| SC-CTX-5 | **ENFORCED** for debt, checked saturation and the latch. **PARTIAL** for reporting: overrun and exhaustions are counted per context and visible to the witness, but there is no health-monitor event (PARTITION1) |
| SC-CTX-6 | **UNRESOLVED**: enforcement is to one tick (measured, 24.7); sub-tick needs SC-TIME-3 |
| SC-CTX-7 | **ENFORCED** per CPU: charge, releases in ascending context id, then the decision. Contexts never cross CPUs; the cross-CPU step 4 order matters only for window boundaries (PARTITION1) |
| SC-CTX-8 | **ENFORCED**: exhausted Ready threads are parked with no position; membership prevents duplicates |
| SC-SEP-1 | budget eligibility **ENFORCED**; partition eligibility → PARTITION1 |
| SC-SEP-2 | **ENFORCED, by membership**: an exhausted thread is never a candidate, so the existing single-pass selection needs no new filter and no second loop |
| SC-POOL-2 | contexts: **ENFORCED** (fixed 32 per CPU, typed refusal); partitions, windows, health records → PARTITION1 |
| SC-POOL-3 | **RESOLVED for the budgeted configuration** (24.4); GP and RT without budgets unchanged |
| SC-EXEC-1 | **PARTIAL**: every tick has an owner (context, idle, or unaccounted, which stays 0 live); essential work is counted, not timed |
| SC-EXEC-2 | **ENFORCED** at tick granularity |
| SC-EXEC-3 | **ENFORCED**: kernel threads run under their own (budgeted or default) contexts |
| SC-EXEC-4 | **PARTIAL**: the counted essential items are named (tick, reschedule arrival); the full enumeration is PARTITION1's allowance |
| SC-EXEC-5, SC-EXEC-6 | unchanged (PARTITION1; UNRESOLVED) |
| SC-IPC-1 | **ENFORCED for budgets**: an IPC wake goes through the same planners and commit and parks an exhausted receiver; windows → PARTITION1 |
| SC-IPC-2 | **ENFORCED**: no donation; every server pays under its own context |
| SC-TIME-3, SC-TIME-4, SC-TIME-6 | **UNRESOLVED**, now with a stated scope: the budgeted configuration avoids SC-TIME-4 by measuring only the global tick, and inherits SC-TIME-3/6 as its unit |
| SC-TIME-5 | **SPECIFIED → PARTITION1** (the periodic tick is kept; lateness ≤ one tick of the enforcing CPU) |
| SC-PRI-12 (f) | **ENFORCED**: exhaustion removes the thread from the queues; it rejoins at the tail once |
| SC-BND-2 (budget part) | **ENFORCED** for kernel threads: exhaustion takes effect only at `sched_point` |

### 24.6 What still prevents a time bound

The time-bound gaps of §23.6 are carried forward unchanged:
* nested rank-2/3 waits inside 1L;
* the masked selection (W2);
* synchronous printk (W7);
* the whole masked trap (W3);
* firmware calls (W5);
* frame allocation (W6).

RT-SCHED1B adds:
* **Overrun per exhaustion.** It is bounded in ticks by the distance to the next scheduling
  point. On a user thread that is the CPU's next tick, plus the masked trap in progress (W3,
  **N**). On a kernel thread it is the distance to its next `sched_point` (its own code,
  **N**). The hardware WCET of either is not established.
* **Nested locks.** The sync adds O(32) work to every 1L section: the charge, and a release scan
  only when the earliest release has arrived. It adds no lock. The nested rank-2/3 waits inside
  1L stay unbounded (§22.3 A3).
* **Cooperative safe point.** A kernel thread's exhaustion waits for its `sched_point`, so a
  thread that never reaches one is never enforced. The bound is its code (SC-KT-4: no
  asynchronous kernel preemption).
* **Interrupt work.** Its time is charged inside the interrupted thread's tick (24.3) until
  PARTITION1's allowance separates it.

### 24.7 Evidence (candidate `d2027640`; `1e6cfd40` corrects one witness rule)

Both runners were hashed before they ran, with the grader, the witness runner and the
negative-control patches (`qual/predeclared.sha`, `addB/predeclared.sha`). Every log was kept,
failures included. Unaffected coverage reuses the RT-SCHED1A evidence (§23.7). No historical
matrix was run.

* **Hosted** (on `d2027640`):
  * fmt;
  * the serial lib suite: 6,750 passed;
  * `--tests`: 43 binaries, 7,147 passed;
  * `yarm-kernel` crate: 10 passed;
  * the grader self-test: two passing records (budget off and on), 15 selection mutants and 11
    budget mutants (on `1e6cfd40`), each caught by its rule;
  * focused subsets, each with its count: `rt1b_` 18, `sched_budget` 5, `rt1a_` 15,
    `kthread` 43, `sched_full_rot` 15, `sched_lock1` 20, `sl1_` 19, `fair1_` 9,
    `lock_order` 4, `census` 33, `abi` 271, `stage199d` 427, `u3_ed` 27, `u9timer` 34,
    `ap_sched1` 15, `sl2b_` 9, `sl2a_` 15, `task_enqueue` 9, `overtaken` 23, `reap` 49,
    `futex` 327, `ipc_timeout` 4, `sr_place1` 9, `run_queue` 7, `boot_command_line` 40;
  * the contract gate and doc enforcement;
  * the default kernel and the witness feature cross-checked on all three targets.
* **The `rt1b_` tests** drive the production owners: `CpuView`, the planners and commit, the
  yield transaction, `settle_rt_reschedule`, the IPC wake (`wake_tid_to_runnable_split`), reap
  and genuine hosted kernel threads.
  * An exhausted high task yields to lower work and returns only at its release.
  * A wake while exhausted keeps it Ready with no position and no budget.
  * Same-instant exhaustion and replenishment keeps the selected thread running.
  * Simultaneous releases rejoin in context-id order.
  * Debt of 8 against 3/5 repays as (0, 5), (0, 2), (1, 0).
  * Unused budget is discarded.
  * A latched context never rejoins (constructed state).
  * Exit and TID reuse carry no budget or debt.
  * The configuration is validated and sealed, and the pool is bounded.
  * A due replenishment is not stranded by a full CPU.
  * Every elapsed tick is charged exactly once.
  * GP refuses budgets and binds nothing.
  * The knob parses.
  * A budgeted kernel thread is charged and settles at its `sched_point`.
* **Lock order:** the same 30 descending sequential-pair types on the candidate and on
  `5360efdd`, none new.
* **Core smokes** of the default C kernels, SMP2, on each port. Every one passes:
  * GP prints no profile or budget line and no RT marker.
  * RT is unchanged from §23.7: no budget line, and only declined local raises (485, 101,
    3,611).
  * RT + `yarm.sched_budget=on` prints `YARM_SCHED_BUDGET … result=enforced
    clock=global_scheduler_tick`, with `period_ns` 800,000,000 (x86_64), 50,000,000 (AArch64)
    and 10,000,000 (RISC-V).
  * **Fail closed:** GP + `yarm.sched_budget=on` on RISC-V prints `result=refused_gp` and no RT
    marker.
* **Live: the RT witness with budgets, SMP2, one boot per port** (`yarm.sched_profile=rt
  yarm.sched_budget=on`). Every rule passes: CFG, ID, SEAL, PHASES, A–D, IPI, E, F, LEDGER. No
  record line is damaged. Over the three ports:
  * release lateness is 0 ticks in every E and F cycle;
  * UH's heartbeat is flat in every parked interval;
  * there are no unaccounted ticks on either CPU.

  | port | witness kernel | records | E: UB heartbeats while UH parked | remote-wake causes B/C/E | observed overrun (UH) | ledger CPU 0 / CPU 1: idle, essential ticks, arrivals, contexts |
  |---|---|---|---|---|---|---|
  | x86_64 | `afe62ae1…` | 159 | 11,883 / 12,102 / 12,506 | 1 / 1 / 1 | 0 | 1, 74, 153, 17 / 3, 74, 4, 4 |
  | AArch64 | `08dc8174…` | 157 | 1,097 / 1,292 / 1,737 | 1 / 1 / 1 | 0 | 1, 98, 158, 17 / 27, 72, 4, 4 |
  | RISC-V (addendum B) | `dffbd9eb…` | 157 | 243 / 336 / 62 | 1 / 1 / 2 | 3 ticks in all, 1 in one graded cycle, repaid (debt 0) | 1, 541, 210, 17 / 450, 274, 4, 4 |

  * The initramfs images are RT-SCHED1A's (`4263535a…`, `828b7bca…`, `a5a11dd5…`).
  * In F, the kernel thread K exhausts its 2/10 budget three times. Each time, its next
    `sched_point` reports `rt=true` and it parks there. It rejoins at `bind + k·10` and resumes
    from the same scheduling point (its progress counter equals the parked value).
  * The runs took 665 s, 54 s and 291 s under QEMU TCG.
  * **Without budgets:** the RISC-V witness (W4) passes A–D and IPI with no budget phase and no
    budget record.
* **Negative controls,** each on the candidate with the tree restored (porcelain 0):
  * **forgive debt** (replenishment clears the debt): hosted, the two debt tests fail.
  * **exhausted runs** (an exhausted context is never ineligible):
    * hosted: 7 `rt1b_` tests fail;
    * live RISC-V (addendum B): the witness fails E, F, LEDGER, PHASES and SEAL. UH is never
      parked (0 rejoins) and keeps CPU 1, its exhaustion records overflow the buffer, and the
      phase times out.
* **Sizes** (default builds of C and B; B reproduces the RT-SCHED1A kernels `f2b28b64…`,
  `34cbd4db…`, `5ba362f9…`). C kernels: `2408e75e…`, `f74eb230…`, `7ee9c405…`.

  | port | `.text` B → C | `.bss` B → C |
  |---|---|---|
  | x86_64 | 1,331,726 → 1,363,742 (+32,016, +2.40 %) | 24,576,129 → 24,793,089 (+216,960) |
  | AArch64 | 894,276 → 911,632 (+17,356, +1.94 %) | 75,429,312 → 75,649,432 (+220,120) |
  | RISC-V | 759,450 → 770,646 (+11,196, +1.47 %) | 92,116,776 → 92,335,690 (+218,914) |

  Scheduler state (hosted layout; every port is LP64):
  * `SchedContext` 96 B;
  * `BudgetLedger` 3,136 B (32 × 96 + 64);
  * `PriorityScheduler` 5,160 → 8,296;
  * `CpuSched` 5,296 → 8,432;
  * `CpuCell` 5,440 → 8,576 (+3,136), so +200,704 B over 64 CPUs, most of the `.bss` delta;
  * `RunQueues` 2,760, `Admission` 40 and `SchedDomain` 192, unchanged.
* **Failed runs kept with the evidence.**
  * **Main run W3 (RISC-V) failed E.** The budget facts were all correct: parks at exhaustion,
    UH flat while parked, rejoins on the grid with lateness 0, UB preempted at each rejoin. What
    failed was per-cycle heartbeat progress. CPU 1's vCPU logged nothing from tick 511 to 515
    while the clock advanced. Earlier, it took five interrupts at one global tick, whose
    synchronous logging consumed the slivers UH had. The rule now checks the scheduling facts
    per cycle and the progress summed over the cycles (`1e6cfd40`).
    * The same log passes the corrected rule (addendum B2).
    * Addendum B3 is a fresh boot of the same kernel.
  * **Main run NC2b was invalid,** not a result. `SKIP_BASE=1` reused an initramfs built from
    the clean tree, so the artifact binding refused the patched tree before boot. It was redone
    with a full base build (addendum B4).
  * **Development runs** (`dev/`):
    * RISC-V passed every rule but CFG, because the budget line's format changed mid-run (it
      had been cut at the 192-byte printk limit);
    * AArch64 failed B, because its two CPUs' ticks are nearly phase-aligned with the driver,
      so a CPU 1 tick reached H1 before the IPI. B now accepts either legal scheduling point,
      and the new IPI rule requires at least one remote wake per boot settled at the arrival;
    * the first full `--tests` run failed one source guard, because `KThreadPool::create`'s
      body moved to `create_budgeted`. The guard now checks `create_budgeted` and that
      `create` delegates to it.

### 24.8 Remaining gaps

* **The time bound.** §24.6 and §23.6.
* **Partitions and the system epoch.** SC-PART-*, the system allowance (SC-EXEC-5/6), health
  reports for overrun and the latch, SC-TIME-5 — all PARTITION1.
* **Sub-tick enforcement.** SC-CTX-6, which needs SC-TIME-3.
* **No user ABI** for priorities or budgets: deployment provisioning only.
* **The queued-reply incarnation gap (§21.6).** `sr_enqueue_committed_receiver_split` admits the
  TID's current incarnation, so a reused TID placed there binds or uses that incarnation's
  context.
* **The latch is reached in hosted tests only,** and only by constructed state: no live path
  overflows a 64-bit debt.
* **Wake-while-exhausted is not observed live.** It and the IPC-handoff park are covered by
  hosted tests on the production owners only. The live witness's budgeted threads never block
  while exhausted.

## 25. Absolute futex deadlines and selective wake (FUTEX-ABS-BITSET1)

ABI v13 (`SYSCALL_ABI.md`, *Futex safety contract*). NR 9's timed form takes an ABSOLUTE
`CLOCK_MONOTONIC` deadline, and NR 9 / NR 10 take a `u32` wake mask. Both extend the owners
FUTEX-TIME1, FUTEX-REQUEUE-ATOMIC1 and FUTEX-WAKE-CAP1 qualified: the one waiter table, the one
compare-and-register, the one wake loop, the one collector. No second waiter structure, no second
dispatch path, no new lock and no new timer event.

### 25.1 The deadline domain

* **One domain, named in the record.** A timed record holds `FutexDeadline::MonotonicNs(d)`: the
  instant the caller passed, with its clock. `FutexDeadline::reached(now)` is the only comparison
  and reads `now.mono_ns` (NR 18's clock); the scheduler tick that `FutexNow` also carries is
  diagnostic only. The clock is never inferred from the key: a requeue (`rekey`) writes the key and
  VA only, so the instant and its domain survive requeue, `Pending`, `Expired` and every collector
  retry.
* **Never early, never untimed.** No monotonic reading at admission refuses the wait
  (`Unavailable`, nothing published); a collector pass with no reading expires nothing. A deadline
  is a lower bound; it ends at the first collector pass after it (each CPU's next timer tick at the
  latest), plus scheduling latency. No sub-tick latency is claimed.
* **Unchanged:** budgets (§24) and IPC deadlines stay on the global scheduler tick; the timer
  cadence and the quantum are unchanged. `ClockNanosleep` (NR 20) uses the same domain and the same
  collector, and keeps its success result; a futex cycle's result is `TimedOut`.

### 25.2 Admission (the compare-and-register hold)

Validate (decode precedence: undefined flag, width, alignment, mask), then resolve the key, load
and compare the word (`ValueChanged` = `0`), then read the deadline's clock: no reading →
`Unavailable`; `now >= deadline` → `TimedOut`. Neither publishes anything. Otherwise the record is
registered with its mask and, in the same hold, armed with its deadline. A zero mask reaching the
owner is refused (`InvalidMask`) before anything is published.

### 25.3 Selective wake

`futex_masks_match(wait, wake) = wait & wake != 0`. The wake loop (`next_futex_waiter_masked_locked`)
walks the key oldest first and passes over a live non-matching waiter IN PLACE; non-matching
waiters keep their positions and do not consume the count. Per matching waiter it reserves a
placement on the waiter's home CPU before it claims, and stops at the first matching waiter it
cannot place (never bypassing it), so the result is the number actually claimed, and `0` may be a
capacity refusal. `MATCH_ANY` (`u32::MAX`) is every unmasked waiter's and every unmasked wake's
mask: an ordinary wake releases masked waiters, and unmasked untimed behaviour is v12's. NR 17's
wake portion and robust exit cleanup are `MATCH_ANY`; the records NR 17 moves keep their masks. The
condition-variable broadcast protocol is unchanged and uses no masks.

### 25.4 Settlement and capacity

Unchanged owners, exact tokens and generations: one terminal owner (wake or timeout) and one
completion per cycle. A timeout whose home queue is full still wins (`Expired`: a kernel-private
key, the instant and the mask kept), and the later placement returns `TimedOut` once; the collector
stays bounded (64 timed records, 8 due waiters, one wrap per pass). With budgets enforced, a waiter
settled while its budget is exhausted is made Ready but budget-parked by the reserved commit (its
reservation becomes the parked slot, §24.4); its replenishment rejoins it once, and no second
completion is made.

### 25.5 Evidence (candidate `a8d7952d` against `e1aee62d`)

The runner, the negative-control patches and the candidate's grader, smoke script and cell were
hashed before the run (`qual/predeclared.sha`); every log is kept, the development boots included,
on `wip/futex-abs-bitset1-evidence`.

* **Hosted.** Serial lib 6,769 passed; `--tests` 43 binaries, 7,166 passed; `yarm-kernel` 10,
  `yarm-user-rt` 113, `yarm-ipc-abi` 211; 23 focused subsets, each non-empty (`abs_bitset1` 18,
  `time1` 73, `sleep1` 18, `futex` 346, `futex_requeue1` 201, `stage199d` 427). The new tests drive
  the production owners: admission order and the unavailable clock (ab01), the zero mask (ab02),
  the exact instant (ab03), NR 9/10 through `dispatch` (ab04), disjoint and overlapping masks, FIFO
  and the count (ab05/06), the capacity stop (ab07), the split masked wake (ab08), repeated
  requeue preservation (ab09), NR 17's MATCH_ANY wake portion (ab10), `Expired` ownership (ab11),
  wake/timeout and requeue/timeout races in the phase windows (ab12–14), reuse (ab15), robust exit
  and teardown (ab16), RT+budget settlement while exhausted (ab17), unchanged unmasked behaviour
  (ab18), and Sleep versus futex isolation (sleep1 c18).
* **Lock order.** 30 descending-pair types on the candidate and on `e1aee62d`, none new.
* **Gates.** Contract and doc-enforcement gates pass; the gate's v13 block catches a runtime flag
  that disagrees with the kernel's (a control, exit 1 at that check).
* **Builds.** Default and witness kernels and the witness init check on all three targets. The
  baseline kernels are byte-identical to RT-SCHED1B's. `.text` +176 B (x86_64), −1,332 B
  (AArch64), −116 B (RISC-V).
* **Core smokes** on the candidate's default kernels, SMP2, each port: GP, RT and RT+budget
  (`result=enforced`) pass.
* **Live witness**, SMP2, GP, each port (`FUTEX_TIME_WITNESS_SEAL … result=ok`, every rule):

  | port | G woken / parked timed out | windows woke | idle A collections | E proof |
  |---|---|---|---|---|
  | x86_64 | 13 / 19 | 15 | 3 | 1 |
  | AArch64 | 12 / 20 | 8 | 3 | 2 |
  | RISC-V | 12 / 18 | 10 | 1 | 1 |

  On every port: P was refused at admission with nothing published; M's mask-`0x2` wake passed W
  over twice and woke S2, and W was woken only by its own mask; C's moved record kept mask `0x4`
  (a disjoint wake passed it over) and timed out on the target at its registered instant; D's
  ordinary wake released a masked waiter; E's timeout won while W's home queue was proven full
  (`SATW_REFUSED … full=1`) and was placed once later.
* **Negative controls.** Hosted, each on `futex_requeue1::` (expected failures): wrong clock after
  rekey 6 tests; ignored wake mask 8; mask reset on requeue 3; deadline reset on requeue 8;
  duplicate settlement (expiry leaves the record on its user key) 2. Live, the ignored wake mask on
  RISC-V (a full build): M and C fail, no completion. The tree was restored after each (porcelain
  0).
* **Witness development** (kept, not graded for qualification): the first boots showed that a
  1 ms absolute deadline usually passes before admission under TCG (the cell's own log line), that
  spawning the E fillers outlasts a 60 s deadline on RISC-V, and that a monotonic deadline is
  collected by whichever CPU traps first, not by the tick owner. The cell now leads G by a few
  timer periods, takes E's deadline after the saturation, settles 1 s before A and adds a third G
  signaller. The grader gained only the `S3` name; no rule was relaxed.

### 25.6 Remaining gaps

* A timed mutex and timed condition-variable waits are user-runtime functions on this ABI,
  FUTEX-SYNC-TIME1 (`SYSCALL_ABI.md`, *Timed mutex and condition-variable waits*).
* No priority inheritance, `FUTEX-SEAL1` or EDF; no partitions.
* Deadline lateness is bounded only by the collector cadence (§23.6, §24.6): no sub-tick
  enforcement and no time bound.
