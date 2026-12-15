# SMP-PLACEMENT1 — where YARM's tasks run, and why

Audit only. Baseline: dev `4a5a5cc`. Evidence: `wip/smp-placement1-evidence`
(`smp-placement1/`, commit `e9eaecf6` and the Q1 result after it). No kernel, runtime,
scheduler, affinity, server, ABI or boot-path code changed in this stage (§13.4 statement at the
end of §1).

Line references are to `4a5a5cc`. "Selection" means that a CPU's scheduler chose a task
(a `*_DEQUEUE_OK cpu=C incoming=T` or `D2_RECV_GENUINE_DISPATCH_DONE result=switch cpu=C
incoming=T` record). Counts of selections are events, **not time**. Nothing in this document is a
CPU-utilization figure.

---

## 1. Executive summary

* YARM admits every booted secondary CPU into balanced scheduling on all three ports, up to
  8 CPUs. The balancer works as written: a least-loaded choice with round-robin ties.
* Production workloads hardly use it. **Every process created through NR 23 or NR 29 is
  `TaskClass::SystemServer`** (hard-coded), **and every `SystemServer` main thread is homed on
  CPU 0** by two separate pins. A home never changes (SC-CPU-2).
* The result: init, supervisor, PM, VFS, every RAMFS instance, blkcache, virtio-blk, ext4,
  driver_manager and every other spawned process run only on CPU 0. Only NR 11 threads and NR 12
  fork children reach the balancer.
* The archived boots built from today's kernel source confirm this on x86_64, AArch64 and
  RISC-V:
  * in every production-placement boot of the 18 sampled, every spawned process was selected on
    CPU 0 only;
  * the only task ever selected on CPU 1 was one VFS lane thread;
  * all 10–18 spawned tasks per boot carried `class=SystemServer`.
* The class also carries privileges: the realtime clock, the session-alive op, initramfs slices
  and the cnode size. NR 23 has no caller gate, so placement cannot simply be fixed by changing
  the class. Privilege and placement have to be separated first.
* The pin's original reason (May 2026) was that init ran before supervisor/PM blocked in
  `recv()`. That reason is very probably obsolete: today an NR 6 caller with no waiting receiver
  parks. This has not been verified live.
* Even with the pins removed, the home rule fixes a task's CPU at first placement, from an
  instantaneous load snapshot that ignores blocked tasks.
  * General-purpose workloads with churn or skewed exits would leave CPUs idle while others are
    loaded.
  * A hosted model of the exact algorithm projects 18–30 % "idle while another CPU has ≥ 2
    runnable" under churn, and 47 % in an adversarial exit pattern.
  * These are model projections, not measurements.
* RT and RT+budget need the no-migration rule (contexts, ledgers, budgets and wake reservation
  are per home). GP does not need it in principle. But every lock-order and incarnation proof of
  SCHED-LOCK2A/2B assumes one home for every task.

**Recommendation, smallest safe step first:**
1. Add a readiness check for the bootstrap ordering, then narrow the pin to what needs it.
2. Separate privilege from class, and give spawns a placement that the requester can state
   (balanced by default).
3. Add placement and utilization telemetry.
4. Only then consider GP wake-time placement for homeless or explicitly migratable GP tasks.
5. Consider GP stealing last, as a separate contract revision. RT stays statically partitioned.

**§13.4 statement.** This stage changes no behaviour. Its only tracked changes are this document
and a stage record appended to `doc/KERNEL_UNLOCKING.md`. Source-scan coverage
(`tools/source_scan.sh`, output in `source-scan/` on the evidence branch) lists every:
* `TaskClass` producer and match (73 and 387 sites);
* enqueue call site (312);
* AP-admission call (42);
* home writer (22);
* balanced-choice use (23);
* bootstrap-pin reference (118);
* CPU-ceiling constant (60);
* scheduler boot parameter (19);
* migration/steal/rebalance function (1, a test name only);
* kernel-thread creation outside the kthread module (0).

Every row tagged `prod?` was read and classified in §3–§4.

## 2. Direct answer

**Does YARM distribute production workloads across CPUs? Not in practice.**

| Architecture | Profile | Secondary CPUs admitted for balanced placement | What actually spreads |
|---|---|---|---|
| x86_64 | GP (default) | yes: `X86_AP_SCHED_ADMITTED … mode=production` (`src/arch/x86_64/smp.rs:2795`) | NR 11 threads and NR 12 children only; every NR 23/29 process and the three bootstrap tasks stay on CPU 0 |
| AArch64 | GP | yes: `AARCH64_AP_SCHED_ADMITTED … mode=production` (`src/arch/aarch64/smp.rs:562`) | same |
| RISC-V | GP | yes by default: `RISCV_AP_SCHED_ADMITTED … mode=production` (`src/arch/riscv64/boot.rs:3654`). With `yarm.ap_user_dispatch=1` the APs are pinned-only instead (`:3595`) | same, when admitted |
| all | RT (`yarm.sched_profile=rt`) | same admission; RT changes selection, not placement | same; the sampled RT boots selected no user task on CPU 1 at all |
| all | RT + budget | same; each context is bound to its home CPU's ledger | same |

The balancer itself (`SchedDomain::balanced_choice_and_note`, `src/kernel/scheduler.rs:1953`) is
reachable in production for:
* NR 11 threads (`src/runtime.rs:4376`);
* NR 12 children (`src/kernel/syscall/fork_txn.rs:407`, because
  `REMOTE_ENQUEUE_NOTIFIED` is true on all three ports, `src/arch/hal.rs:273`);
* any homeless task's first wake (never in practice: every task gets a home at creation).

## 3. Task creation and placement

### 3.1 Matrix

Columns:
* **Class / who picks:** the class and who selects it.
* **Priority:** `priority_for_class`, `src/kernel/task_enqueue.rs:256`: SystemServer → High;
  Driver/App → Normal. A configured RT-SCHED1A priority overrides it until first placement.
* **Initial placement**.
* **Home fixed:** when the home becomes immutable.
* **Balanced reachable?**
* **Wake CPU:** always the home (SC-CPU-3).
* **Migration:** never (SC-CPU-2).

| Path | Requester | Class / who picks | Priority | Initial placement | Home fixed | Balanced reachable? | Consequence |
|---|---|---|---|---|---|---|---|
| Bootstrap supervisor (tid 2), PM (3), init (1). x86 `src/arch/x86_64/boot.rs:921/946/1318`; AArch64 `src/arch/aarch64/boot.rs:8166/8202/8581`; RISC-V `src/arch/riscv64/boot.rs:2677/2702/3078` | kernel boot | `SystemServer`, hard-coded in the image spec | High | CPU 0: `spawn_txn.rs:1061` `should_pin` and `exec_state.rs:4507-4513` | at publication (`publish_spawned_image_locked`), before the enqueue | no | the three control-plane tasks share CPU 0 with everything below |
| NR 23 `SpawnProcess`, split `src/kernel/syscall_split.rs:11199` (class at `:11306`), broad `src/kernel/syscall/process.rs:235` | **any task**: no class/TID gate (`doc/SYSCALL_ABI.md:277`). In-tree callers: PM (initramfs_srv, devfs, VFS) | `SystemServer`, hard-coded | High | CPU 0, same two pins | at publication | **no** | every NR 23 process is a CPU-0, High, privileged process |
| NR 29 `SpawnFromMemoryObject`, split `syscall_split.rs:11332` (class at `:11474`), broad `process.rs:703` | PM only (tid 3, `MissingRight` otherwise) | `SystemServer`, hard-coded | High | CPU 0, same two pins | at publication | **no** | driver_manager, blkcache, virtio_blk, every ramfs, ext4, test images: all CPU 0 |
| NR 11 `SpawnThread`, `Runtime::try_spawn_thread_split` (`src/runtime.rs:4329`, enqueue `:4376`) | any thread, in its own process | inherited from the process (`parent_facts_locked`) | the process's | balanced: `enqueue_task_split` → `plan_balanced_enqueue_locked` (`task_enqueue.rs:426`) → `balanced_choice_and_note` → `fix_home_locked` (`:475`) | at first enqueue | **yes** | VFS lanes, settle/role threads, and app threads spread |
| NR 12 fork, `fork_txn.rs:194` (class), `:406-410` (placement) | any process | inherited (`parent.class`) | the parent's | balanced on all three ports (`REMOTE_ENQUEUE_NOTIFIED`); the parent's CPU in hosted builds | at first enqueue | **yes** | fork children spread |
| Kernel threads, `kthread::create` → `create_budgeted` | kernel | none (no class) | Normal | the creating call names the CPU | at creation | no | no production creator exists (§18.8 of the contract; source scan: 0 call sites outside the module) |
| VFS dispatcher | PM via NR 23 (image 6) | SystemServer | High | CPU 0 | publication | no | the single VFS dispatcher is CPU 0 |
| VFS lanes | VFS dispatcher (lane 0) and lane 0 (lanes ≥ 1), NR 11 | inherited (SystemServer) | High | balanced | first enqueue | yes | archived: lane 0 → CPU 1; lanes 1 and 2 → CPU 0, chosen from lane 0 on CPU 1 when CPU 0 had load 0 (§7) |
| File-system servers (ramfs, ext4, fat) | PM, NR 29 | SystemServer | High | CPU 0 | publication | no | eight ramfs instances in the perf boots, all on CPU 0 |
| blkcache, virtio-blk, driver_manager | PM, NR 29 | SystemServer | High | CPU 0 | publication | no | the block stack is serialized on CPU 0 |
| Network and UI servers, apps | none in the production image table (`process.rs:323-349`: images 0–13 have no network or app server) | — | — | — | — | — | not placed at all today |
| Restart / replacement | supervisor → PM respawn (a new NR 23/29); kernel `restart_task` (`src/kernel/boot/restart_state.rs:317`) re-enqueues the same TCB | new process: SystemServer; restart: unchanged | High | new process: CPU 0. Restart: the old home (the TCB keeps `cpu_affinity`) | — | no | a restarted server returns to CPU 0 |
| Wakes (IPC, futex, timeout, notification, exit-joiner) | any CPU | — | unchanged | the home: `resolve_plan_home_split` → `Pinned(home)`; homeless → executing CPU (`exit_txn.rs:717-721`, `scheduler_state.rs:755-765`) | already fixed | no | remote wake = commit on home + `hal::notify_enqueued` (`src/arch/hal.rs:210`) |
| Preemption / yield republication (`src/arch/trap_entry.rs:1512`, `src/arch/riscv64/trap.rs:1983`) | the running CPU | — | — | the home (the CPU it ran on) | — | no | none |
| Witness placements: `nr6-settle-witness` (`scheduler.rs:1960`, `runtime.rs:4375`), x86 AP-sched workload (`src/arch/x86_64/smp.rs:3396`), RT witnesses | witness code | as the witness sets | — | directed | — | directed | **never** production evidence |

**Is `TaskClass::App` ever created in production?** No. Every `class: TaskClass::App` in `src/`
and `crates/` is inside a `#[cfg(test)]` module:
* the trap tests;
* the `syscall.rs` tests (`:2756`);
* the posix_compat tests.

The `UserImageSpec::default()` class (`src/kernel/boot/types.rs:87`) is `App`, but every
production spec (the three `boot.rs` files) sets `class` explicitly. **`TaskClass::Driver` has no
producer at all.** So the Driver affinity rule (`task_enqueue.rs:451`, "a Driver with no affinity
is pinned to the current CPU") is dead in production.

**Privileges tied to `SystemServer`** (they must be separated from placement before the class can
change):

| Privilege | Gate |
|---|---|
| NR 19 `clock_set_realtime` | `src/kernel/syscall/clock.rs:212` (broad), `:268` (split) |
| `IPC_CALLER_SESSION_OP_ALIVE` | `src/kernel/syscall/session.rs:45`, `:84` |
| `create_initramfs_file_slice_mo` | `src/kernel/syscall/initramfs.rs:32`, `syscall_split.rs:10682` |
| Non-default cnode size at creation (App refused) | `src/kernel/boot/task_policy_state.rs:233-259` |
| Resize any process's cnode (control plane) | `src/kernel/boot/orchestrator_state.rs:2969-2978` |
| GP priority High | `task_enqueue.rs:256` |

Because NR 23 has no caller gate and always yields a SystemServer child, any task can create a
process holding all of these. Today every task already holds them, so this adds nothing. It does
mean that introducing an unprivileged class without also gating NR 23 would leave an escalation
route (SMP-F03).

### 3.2 The balancing algorithm

Path: `enqueue_task_split` (`runtime.rs:4415`) → plan (rank 2) → `resolve_plan_home_split`
(`:4537`) → for a Balanced plan:
1. `home_cpu_split` (`:4480`) calls `balanced_choice_and_note` (rank 1G), then `fix_home_locked`
   (rank 2);
2. `commit_enqueue_split` (`:4431`) takes the target's 1L and runs `admit_home_locked`
   (`task_enqueue.rs:229`) and `commit_enqueue_on_cpu_locked` (`:526`);
3. after release, `hal::notify_enqueued(target)` is called.

`balanced_choice_and_note` (`scheduler.rs:1953-1968`):
* It locks 1G (`Admission { topology, next_balance_cpu }`).
* It calls `SchedTopo::least_loaded(start = next_balance_cpu, load_mirror)` (`:1739-1758`), which
  scans **all MAX_CPUS = 64 slots** from `start`:
  * it skips CPUs that are offline, `wake_only` or `balance_excluded`;
  * it reads `load_mirror(idx)` (a SeqCst atomic per CPU, `:1910`) only for eligible CPUs;
  * it keeps the **first strict minimum**.
* It then sets `next_balance_cpu = chosen + 1`.

| Question | Answer (source) |
|---|---|
| What counts as load | `CpuSched::load()` = `rq.user_load()` (`scheduler.rs:1561`): queued user tasks **plus the current one**, kernel threads excluded. Published to the mirror at every 1L release (`publish`, `:1627-1631`) |
| Is the running task included | yes |
| Are blocked tasks included | **no**: a server blocked in `recv()` weighs 0 however busy it is when woken |
| Effect of priority / RT | none: a High task and a Normal task weigh 1 each, and RT contexts are not considered. Budgets and RT priorities do not influence the choice |
| Staleness | the mirror is read under 1G but the commit happens later under the target's 1L, so two simultaneous spawns can both see the old load. The rotation (`start = previous + 1`) makes the second one start one CPU further, so ties split. A stale choice only picks a less-than-ideal home; it never moves a homed task (`fix_home_locked` comment) |
| Ties | round-robin through `next_balance_cpu` |
| Idle while loaded | possible and permanent for that placement: no stealing, no periodic rebalance, no wake-time rebalance. A CPU with an empty queue idles while another CPU's queue holds several runnable tasks |
| Full home queue | `MAX_RUN_QUEUE` capacity refusal at commit (contract §1.1). The planner does not try another CPU; the creation fails and is rolled back |
| Complexity | O(MAX_CPUS) = 64 iterations per balanced placement regardless of online CPUs (cheap per iteration: two bitmap tests, one atomic load when eligible). Done under the **global** 1G, which every first placement of every CPU serializes on. Ordinary dispatch never takes 1G |
| 1G contention | proportional to the rate of thread creation and fork, not to scheduling. At ≤ 8 CPUs negligible; never measured |

### 3.3 Projection at 2/4/8/16/64 CPUs (model, not measurement)

`tools/placement_model.py` re-implements the algorithm above, the home rule and the production
pin. It runs synthetic workloads; `model.tsv` holds the full output. Two metrics:
* **makespan**: completion time divided by the ideal;
* **idle-while-loaded**: the fraction of CPU-ticks one CPU idles while another has ≥ 2 runnable.

| Scenario | Policy | 2 | 4 | 8 | 16 | 64 |
|---|---|---|---|---|---|---|
| S1: 2N independent CPU-bound processes (NR 23/29) | production pin | 2.0× / 0.50 | 4.0× / 0.75 | 8.0× / 0.88 | 16× / 0.94 | 64× / 0.98 |
| S1 | balanced first placement | 1.0× / 0 | 1.0× / 0 | 1.0× / 0 | 1.0× / 0 | 1.0× / 0 |
| S2: one process, 2N CPU-bound threads | (balanced today) | 1.0× / 0 | 1.0× / 0 | 1.0× / 0 | 1.0× / 0 | 1.0× / 0 |
| S3: 2N threads blocked when placed, then busy | balanced | 1.12× / 0 | 1.12× / 0 | 1.12× / 0 | 1.12× / 0 | 1.16× / 0 |
| S4: thread churn, mixed lengths | balanced, no migration | 1.01× / 0 | 1.48× / 0.30 | 1.34× / 0.24 | 1.25× / 0.18 | 1.37× / 0.26 |
| S5: half the threads exit right after placement | balanced, no migration | 1.9× / 0.47 | 1.9× / 0.47 | 1.9× / 0.47 | 1.9× / 0.47 | 1.9× / 0.47 |

Reading:
* The production pin makes independent processes scale not at all (S1). It is the dominant
  effect.
* Balanced first placement alone fixes S1–S3.
* Without migration, churn (S4) and skewed exits (S5) leave capacity unused. These need wake-time
  placement or stealing (§10).
* Above 8 CPUs the production ports would not admit the extra CPUs anyway
  (`PRODUCTION_CPU_CEILING = 8`). The 16/64 columns are what the algorithm would do, not what
  YARM does.

## 4. CPU admission per architecture

States (`SchedTopo`, `scheduler.rs:1681ff`):
* **present:** found by the platform.
* **booted:** running kernel code.
* **online:** in `online`.
* **wake-only:** in `wake_only`; accepts no placement, only wakes for idle.
* **balance-excluded:** accepts explicit placement only.
* **pinned-only:** an AP admitted with `pinned_only = true`, which sets `balance_excluded`.
* **admitted:** online and neither wake-only nor balance-excluded.

The one transition: `admit()` (`scheduler.rs:2123`) moves a CPU from wake-only to dispatching. It
requires:
* online;
* `wake_only` set;
* no current task, or the idle placeholder;
* an empty queue.

It sets `balance_excluded = pinned_only` and clears `wake_only`. It is called through
`admit_ap_dispatch_split` (`runtime.rs:4117`; production, balanced) or
`admit_ap_pinned_dispatch_split` (`:4101`; pinned-only).

| | x86_64 | AArch64 | RISC-V |
|---|---|---|---|
| Discovery / start | ACPI MADT plan (`src/arch/x86_cpu_admission.rs`), INIT-SIPI | PSCI `CPU_ON` (`src/arch/aarch64_cpu_admission.rs`) | SBI HSM hart start (`src/arch/riscv64/boot.rs:3926`), limited to `HANDOFF_SLOTS = 16` (`QEMU_VIRT_HSM_SECONDARY_HART_LIMIT`) |
| Ceiling | `PRODUCTION_CPU_CEILING = 8` (`x86_cpu_admission.rs:36`); beyond it `beyond_production_cpu_ceiling` | 8 (`aarch64_cpu_admission.rs:45`) | 8 (`riscv_hart_admission.rs:49`); the lowest eligible harts are admitted |
| Production admission | the BSP owes it (`owe_production_admission`, `smp.rs:2622`); the AP runs `yarm_x86_ap_production_main` → `admit_ap_dispatch_split` (`smp.rs:2795`), "Production: no knob" | always production (`smp.rs:562`) | `riscv_secondary_production_admission` (`boot.rs:3638`, admit at `:3654`) **unless** `yarm.ap_user_dispatch=1` |
| Pinned-only path | none in production | none | `yarm.ap_user_dispatch=1` → `admit_ap_pinned_dispatch_split` (`boot.rs:3595`): balance-excluded |
| Marker | `X86_AP_SCHED_ADMITTED … mode=production wake_only=0 balance_excluded=0` | `AARCH64_AP_SCHED_ADMITTED … mode=production …` | `RISCV_AP_SCHED_ADMITTED … mode=production wake_only=0 balance_excluded=0` |
| Knobs that do not change admission | `yarm.smp_ready` (mirror markers only, `boot_command_line.rs:1272`; its comment at `smp.rs:821-823`, "stays PARKED … BSP-only is unchanged", is stale), `yarm.x86_ap_rust` (scaffolding, `:1236`) | — | — |

Boot parameters affecting scheduling (`src/kernel/boot_command_line.rs`):

| Parameter | Line | Effect |
|---|---|---|
| `yarm.sched_profile=rt\|gp` | 1217 | selection policy |
| `yarm.sched_budget=on` | 1212 | budgets; RT only |
| `yarm.sched_quantum_ticks` | 1207 | GP quantum |
| `yarm.ap_user_dispatch` | 1512 | default off. RISC-V: pinned-only APs; x86: AP-dispatch diagnostic paths |

None of them changes **placement**.

**Does QEMU `-smp 2/4` make all CPUs available?**
* Up to 8, yes, on all three ports: each started AP runs the production admission.
* Every archived production qualification sampled here ran `-smp 2` (the scripts' default
  `QEMU_SMP=2`), and every one shows exactly one admitted AP.
* `-smp 4/6/8` admission is witnessed by the AP-scheduling stages (`doc/KERNEL_UNLOCKING.md`
  §AP-SCHED records and CI profiles `smp4-core`/`smp6-core`, `scripts/run-ci-profiles.sh:69-120`).
* Production **workload placement** above 2 CPUs has not been recorded (SMP-F14).

| Configuration | Admission | Placement |
|---|---|---|
| production | as above | the matrix in §3 |
| debug (`DEBUG_DISPATCH_CONTEXT_LOG`, a `const false`) | unchanged | unchanged; only adds markers |
| hosted (`hosted-dev`) | the test domain; `REMOTE_ENQUEUE_NOTIFIED = false` | fork children go to the parent's CPU; spawn pin compiled the same |
| x86 SMP oracle | unchanged | adds `present_anywhere_scan` (§16.4) for fact collection |
| witnesses | `nr6-settle-witness`: rotation, load ignored, role thread on CPU 1; AP-sched witness: pinned-only AP with a scripted workload; RT witnesses: tasks pinned per test | directed |

## 5. GP vs RT vs RT + budget

| | GP (default) | RT (`yarm.sched_profile=rt`) | RT + budget (`yarm.sched_budget=on`) |
|---|---|---|---|
| Selection | priority-ordered quantum round-robin. A wake never preempts (contract §1.5), so High starves Normal/Low only at selection points | 32-level fixed priority, preemptive (§23) | as RT, plus each context's `{home, priority, B, T}` (§24.3) |
| Priority source | class (`priority_for_class`) | configured (RT-SCHED1A, sealed at first placement) or class | same |
| Placement | §3 (identical in all three) | identical | identical; the context's ledger lives with the home's 1L |
| What depends on no-migration | wake commit on the home only (SC-CPU-3), exact-incarnation admission (SCHED-LOCK2A §20), placement reads on the home (SCHED-LOCK2B §21) | the above, plus RT selection per CPU | the above, plus: one ledger per CPU charged every tick once (§24.2); replenishment applied by the home ≤ 1 home tick after the clock (§24.2); debt/overrun per context; reap retires the context under the home's 1L (§24.3) |

**Why SC-CPU-2 forbids migration and what depends on it:**
* **1L ownership:** a task's queue entry, current slot and restore are touched only under its
  home's 1L (`admit_home_locked`). Every proof in SCHED-LOCK1/2A/2B that "no other CPU can hold
  this task" rests on it.
* **Reservation and commit:** futex wake, requeue, IPC wake promises, receive-timeout drain and
  SR-PLACE1 reserve on one CPU and commit later under the same CPU's lock (`reserve_enqueue_on_cpu_locked`
  `task_enqueue.rs:567`, `commit_reserved_enqueue_on_cpu_locked` `:618`). A home change between
  them would need a re-plan.
* **Exact incarnation:** `admit_home_locked` refuses `Stale`/`OffHome`/`Homeless`. Migration
  would need a third state ("moving") or a two-lock handover.
* **Same-home rollback:** spawn, fork and the x86 owner-revalidation rollback undo on the CPU they
  committed to.
* **IPC/futex wakes and timeout collectors:** remote wakes are committed on the home and
  announced by IPI. Collectors find the waiter's queue by its home.
* **Pending-ready and IPIs:** `hal::notify_enqueued(home)` assumes the home is where the task
  will run.
* **Budget ledgers, replenishment and debt** (RT + budget): per home CPU. A migrating context
  would need its remaining budget and debt carried, with the replenishment owner changed
  atomically.
* **VM residency and TLB:** shootdown targets are computed from where an ASID may be live. More
  CPUs per process means more shootdown targets; migration adds "was live on" history.
* **User context ownership:** the context is captured on the CPU that trapped and published
  after capture (`trap_entry.rs:1500-1515`). A migration must not publish before capture
  completes.

**GP migration with static RT partitioning.** RT contexts (and every budgeted context) keep their
home: they are a deployment's partition. GP tasks could be made migratable. That would need:
* a per-task "migratable" property, only for GP and only for unbudgeted contexts;
* a migration primitive holding the source and target 1L in ascending order (the existing order),
  checked under rank 2 for an exact incarnation that is neither current nor reserved;
* revision of SC-CPU-2 (scoped to RT/budget), of SCHED-LOCK2A's `admit_home_locked`
  (home → home-or-in-transit), of SCHED-LOCK2B's placement reads, and of the §19.1
  reservation owners (re-plan on `OffHome` instead of failing);
* the lock-order contract (§16) and SCHED-LOCK-FAIR1 (§22): two 1L acquisitions on a hot path;
* a new no-lost-wake proof for the migration window, and the VM shootdown target set.

This is a contract revision, not a patch, and it is not needed for the first three passes of §11.

## 6. Bootstrap dependency history

| Commit | Date | Change |
|---|---|---|
| `c0f1c5d5` | 2026-04-20 | "pin first non-idle task enqueue to BSP cpu": the first user task goes to the BSP when nothing else is runnable |
| `a4fec93e`, `013192e5` | 2026-04-20 | the first-user enqueue is forced to the BSP; the bootstrap tid is hard-pinned to CPU 0 (`FIRST_USER_ENQUEUE_DECISION` diagnostics) |
| **`1063ddd0`** | **2026-05-12** | "correct AArch64 user entry ABI and boot dispatch order". **Widened to every `SystemServer`.** Stated failure: "supervisor and PM went to `enqueue_balanced` which placed them on secondary CPUs. This caused init to run before supervisor/PM could block on recv()". Goal: CPU 0's queue in order `[idle, supervisor, PM, init]` |
| `e4655c7d` | 2026-06-18 | process syscalls extracted to `process.rs`, already with `class: SystemServer` for NR 23/29 |
| `792a48cf` | 2026-09-03 | U9-SPAWN-TXN3: the pin moved into the spawn transaction (`spawn_txn.rs:1056-1104`), comment unchanged |
| `3a78a5ae` | 2026-05-14 | "aarch64: decode SVC at ELR…": a second pin, writing `cpu_affinity = BOOTSTRAP_CPU` for every `SystemServer` (or tid 1) when the spawned image is published. `792a48cf` moved it into `publish_spawned_image_locked` (`exec_state.rs:4507-4513`) |

**Does the reason still apply?**
* In May 2026 a call to an endpoint without a waiting receiver did not wait.
* Today the NR 6 split path parks a caller untimed when no receiver waits
  (`syscall_split.rs` around `:8700-8776`, `IPCCALL_PARK_SPLIT_PUBLISHED`), and init retries
  `WouldBlock` where the post-lock drain cannot complete.
* A spawned task's service endpoint is provisioned by the spawn itself (`UserImageSpec`
  `service_recv_cap`, `src/kernel/boot/types.rs`), before the task first runs.
* So the ordering is very probably no longer required for correctness. **Not verified live**
  (SMP-F12).

**Is the scope wider than the reason?** Yes. The reason concerned three tasks at boot. The rule
pins every NR 23/29 process for its whole life, because every one is `SystemServer` and the pin
is keyed on the class.

**Do supervisor, PM and init depend on execution order today?** In source, their startup
handshakes are message exchanges (supervisor's startup query, PM's spawn replies to init), and
they tolerate a not-yet-ready peer as described above. No readiness token is explicit. A
directed test is needed (pass P1).

**Which tasks genuinely need affinity:**
* **Device servers with an IRQ:** the IRQ is routed to one CPU; locality is desirable, not
  required for correctness. Notification wakes target the waiter's home wherever the IRQ lands.
* **RT/budgeted contexts:** required (§5).
* **Cache affinity of VFS lanes to their backend ring:** desirable.

None is "CPU 0". The bootstrap ordering, if still needed, needs order, not a CPU.

## 7. Archived evidence

Tools: `tools/placement_extract.py` and `tools/run_sample.py` on `wip/smp-placement1-evidence`.
Output: `sample/*.json`, `sample/SUMMARY.tsv`. Logs are streamed from git, not copied.

**Provenance.** qual-5 (`5c4350e`) and VFS-FORK1 q4 (`273af9f`) were built from source trees
`3d4c3d5…` and `ab4183b…`, whose `src/` equals `4a5a5cc`'s exactly. The other refs are older
kernels with the same placement rules: the pin dates from `792a48cf`, and the planners and
balancer did not change.

| Boot (ref:path) | Arch | Mode | Profile | APs admitted | Spawn classes | Tasks selected off CPU 0 |
|---|---|---|---|---|---|---|
| `5c4350e` qual-5 `W_1b_riscv64` | RV | production | GP | 1 | 11 × SystemServer | 10007 = VFS lane 0 |
| `5c4350e` qual-5 `P2_verbose_riscv64` | RV | production | GP | 1 | 18 × SystemServer | 10007 = VFS lane 0 |
| `5c4350e` qual-4 `W_1b_aarch64` | A64 | production | GP | 1 | 11 × SystemServer | VFS lane 0 |
| `5c4350e` qual-4 `W_1b_x86_64` | x86 | production | GP | 1 | 11 × SystemServer | VFS lane 0 |
| `5c4350e` qual-4 `P2_verbose_aarch64` / `_x86_64` | A64 / x86 | production | GP | 1 / 1 | 18 × SystemServer | VFS lane 0 |
| `39f027f4` vfs-ring1 qual-1 `W_1b_x86_64` | x86 | production | GP | 1 | 11 × SystemServer | VFS lane 0 |
| `8676f26a` rt-sched1a `S_gp_x86_64`, `S_rt_riscv64` | x86 / RV | production | GP / RT | 1 / 1 | 11 × SystemServer | none |
| `356281b3` rt-sched1b `S_rtb_aarch64`, `S_gpb_riscv64` | A64 / RV | production | RT+budget / GP | 1 / 1 | 10–11 × SystemServer | none |
| `273af9f` q4 `R_quiet_{x86_64,aarch64,riscv64}` | all | production | GP | 1 each | (quiet console: not printed) | no selection records (quiet) |
| `7fcaee4b` vfs-session1 `G4-aarch64`, `G5-riscv64` sync-quiet | A64 / RV | production | GP | 1 each | (quiet) | no selection records (quiet) |
| `5c4350e` qual-5 `T_settle_riscv64`, qual-4 `T_settle_x86_64` | RV / x86 | **DIRECTED** (`nr6-settle-witness`) | GP | 1 | 18 × SystemServer | lane 1, a ramfs role thread: **excluded from production claims** |

**Per-task facts from `P2_verbose_riscv64` (production, today's source).**
* Every boot task and every NR 23/29 process was selected **only on CPU 0**: init, supervisor,
  PM, initramfs_srv, devfs_srv, the VFS dispatcher, driver_manager, blkcache, virtio_blk,
  ext4_srv and eight ramfs_srv.
* VFS lane 0 (tid 10007) was selected only on CPU 1.
* Lanes 1 and 2 (10008, 10011) were selected only on CPU 0.
* No task was selected on two CPUs, consistent with SC-CPU-2.

**Why the lanes split that way.**
* Lane 0 is started by the dispatcher, which runs on CPU 0. CPU 0's load was ≥ 1 (the
  dispatcher itself), so CPU 1 won.
* Lanes ≥ 1 are started by lane 0 on CPU 1. CPU 1's load was ≥ 1 (lane 0) and CPU 0's was 0, so
  CPU 0 won.
* A lane's home is decided by whoever happened to be runnable at that instant.

**The supervisor.**
* In `W_1b_riscv64`, tid 2 logs 12,814 `SUPERVISOR_CONTROL_POLL_EMPTY` and is selected 26,971
  times by `YIELD_DISPATCH_DEQUEUE_OK` and 25,498 times by `TIMER_IDLE_ADVANCE_DEQUEUE_OK`, all
  on CPU 0.
* So the supervisor's idle loop polls and yields rather than blocking. This keeps it runnable on
  CPU 0 and makes CPU 0 look loaded to the balancer.
* Its CPU-time cost is **not measured** (counts are events).

**`FIRST_USER_ENQUEUE_DECISION`.**
* It is compiled out (`DEBUG_DISPATCH_CONTEXT_LOG = false`, `spawn_txn.rs:331`; gated since at
  least `a53669e2`).
* It appears in none of the three sampled archives that could carry it (0 occurrences).
* When enabled, it prints `chosen_cpu=<bootstrap>` for `reason=scheduler_default` as well, which
  is wrong for a balanced placement (`spawn_txn.rs:1063-1074`). It cannot serve as placement
  evidence either way.

**Missing measurements:**
* per-task home at creation (never printed in production);
* per-CPU busy and idle time;
* run-queue length over time;
* remote-wake / IPI counts per CPU pair (the per-CPU IPI markers exist only in verbose
  configurations);
* any `-smp > 2` production workload boot;
* quiet-console boots carry no placement at all.

## 8. Findings

Severity: **High** limits correctness, security or scalability on today's production path.
**Medium** is a material limit or a latent hazard. **Low** is a minor or diagnostic issue.
Confidence: **confirmed** (source and evidence), **source** (source only), **unverified**.

| ID | Severity / confidence | Title | Affected path | Consequence | Evidence | Closure criterion |
|---|---|---|---|---|---|---|
| SMP-F01 | High / confirmed | Every NR 23/29 process is `SystemServer` | `syscall_split.rs:11306`, `:11474`; `process.rs:235`, `:703` | class carries no meaning for placement, priority or privilege; no `App`/`Driver` exists in production | source scan (`class_producers.tsv`); `SPAWN_RESERVE_OK class=SystemServer` for every spawn in all 13 non-quiet sampled boots | the spawn requester states the class (or a placement and privilege set) and the kernel validates it against the requester's authority; a boot shows non-SystemServer tasks |
| SMP-F02 | High / confirmed | Every `SystemServer` main thread is homed on CPU 0, at two sites | `spawn_txn.rs:1061-1100`; `exec_state.rs:4507-4513` | spawned processes never use another CPU; process-level parallelism is nil (S1 model: N× slower at N CPUs) | §7: all NR 23/29 tasks selected on CPU 0 only, on three architectures | both sites changed together; a production boot shows spawned processes homed by the balancer (with a new home record, P3) |
| SMP-F03 | High / source | Privileges coupled to the placement class; NR 23 has no caller gate | §3.1 privilege table; `SYSCALL_ABI.md:277` | the class cannot be changed for placement without changing privileges. Once an unprivileged class exists, NR 23 would let any task mint a privileged child | source | privileges become explicit rights (capabilities or a separate privilege set) granted by the spawner within its own authority; NR 23 gated; tests for "an App cannot spawn a privileged child" |
| SMP-F04 | Medium / confirmed | Homes are permanent for GP too (no stealing, rebalance or wake balancing) | SC-CPU-2; `fix_home_locked` `task_enqueue.rs:475` | churn and skewed exits leave CPUs idle while others are loaded (model S4: 0.18–0.30; S5: 0.47 idle-while-loaded) | source; model | **deliberate constraint** today; closure only if P4/P5 revise the contract for GP |
| SMP-F05 | Medium / confirmed | The load signal is an instantaneous runnable count | `scheduler.rs:1561`, `:1953` | servers blocked at creation weigh 0; homes follow whoever was runnable at that instant (the lane 1/2 placement in §7) | §7 lanes; source | a placement hint from the requester (P2), or a decayed load, with a test for the lane pattern |
| SMP-F06 | Medium / confirmed (counts) | The supervisor's idle loop polls and yields on CPU 0 | supervisor event loop (control-plane crate) | keeps CPU 0 runnable and High-priority; skews the balancer; costs CPU 0 time (unmeasured) | 12,814 `SUPERVISOR_CONTROL_POLL_EMPTY` in `W_1b_riscv64` | the supervisor blocks on a notification or a timeout; a boot shows bounded polls |
| SMP-F07 | Medium / source | All user tasks are High under GP; kernel threads are Normal | `task_enqueue.rs:256` | GP priority carries no information. The first production kernel thread would run only when no user task is runnable (wakes do not preempt, §1.5) | source | priority follows a stated policy, not the privilege class; a test for kthread progress under user load |
| SMP-F08 | Low / confirmed | The Driver affinity rule is dead, and pins to the creator's CPU | `task_enqueue.rs:451` | no effect today; if `Driver` were produced it would pin drivers to wherever their spawner ran, not to their IRQ | source scan: no producer | remove it, or replace it with an explicit placement hint |
| SMP-F09 | Low / source | O(64) scan under a global lock per first placement | `scheduler.rs:1739`, `:1953` | fine at ≤ 8 CPUs; a serialization point for spawn/fork/thread creation at larger counts | source; model scan count | scan only the online mask (`trailing_zeros` iteration); measure 1G hold time if CPU counts grow |
| SMP-F10 | Low / confirmed | Production CPU ceiling is 8 | the three `*_admission.rs` | CPUs beyond 8 are ignored | source | **deliberate constraint**; lift only with stack and MAX_RUN_QUEUE sizing review |
| SMP-F11 | Low / confirmed | Misleading diagnostics and stale comments | `spawn_txn.rs:1057-1074` (pin comment says "supervisor, PM, init"; decision marker prints the bootstrap CPU for balanced placement); `fork_txn.rs:399` ("RISC-V" only; the constant is all ports); `src/arch/x86_64/smp.rs:821-823` ("stays PARKED … BSP-only") | misleads readers and any future log-based audit | source; §7 | corrected with the pass that touches each site |
| SMP-F12 | Medium / unverified | The bootstrap ordering requirement is undocumented and probably obsolete | `spawn_txn.rs:1056-1060`; supervisor/PM/init startup | the pin cannot be narrowed safely until it is known whether init still needs supervisor/PM to be blocked first | history (§6); NR 6 park path | P1 directed test passes with supervisor and PM placed off CPU 0 at `-smp 2/4` on all ports, 3/3 runs each |
| SMP-F13 | Medium / confirmed | No production placement or utilization telemetry | — | utilization, imbalance and IPI cost cannot be measured from archives | §7 missing measurements | P3 telemetry: home records and per-CPU busy/idle tick counters in a parseable record |
| SMP-F14 | Low / confirmed | Production workloads have never been recorded above 2 CPUs | qualification scripts default `QEMU_SMP=2` | placement behaviour at 4–8 CPUs unknown | sample | P3 qualification at `-smp 4` and `-smp 8` |
| SMP-F15 | Medium / confirmed | Multiple RAMFS instances and the block stack serialize on CPU 0 | NR 29 path | "multiple RAMFS rings" give no CPU parallelism; one CPU carries all server work | §7 | follows from F02 |

## 9. Confirmed defects vs deliberate constraints

| Defects (behaviour exceeds or contradicts its stated reason) | Deliberate constraints (stated, enforced, with dependents) |
|---|---|
| F01: the spawn class is hard-coded, no producer of `App`/`Driver` | F04: SC-CPU-2 no migration (SCHED-LOCK2A/2B, RT-SCHED1B depend on it) |
| F02: the pin covers every spawned process, for life, at two sites | F10: 8-CPU production ceiling |
| F03: privilege tied to the placement class, NR 23 ungated | RT/budget contexts bound to one home (§24.3) |
| F06: supervisor busy-poll | wake-only / balance-excluded admission states |
| F08: dead Driver rule | GP wakes do not preempt (§1.5) |
| F11: misleading marker, stale comments | |
| (F12 is unverified, not yet a defect) | |

## 10. Recommended architecture

### 10.1 Workloads

| Workload | Parallelism today | Restriction | What would help | Scheduler limit or server limit? |
|---|---|---|---|---|
| Independent CPU-bound apps (NR 23/29 processes) | none: all on CPU 0 | F01/F02 | balanced first placement | scheduler policy (pin) |
| One app, many threads (NR 11) | spreads at creation | homes fixed by an instantaneous snapshot; no rebalance on churn | wake-time placement for homeless or migratable GP threads (D), stealing (E) | scheduler |
| VFS clients on independent mounts | clients spread only if they are threads or forks; VFS's dispatcher is on CPU 0; lanes spread by chance | F02, F05 | lanes placed deliberately (a placement hint) | both: the single dispatcher is a server limit |
| Multiple RAMFS rings | none: every ramfs on CPU 0 | F02 | balanced placement of server processes | scheduler policy |
| Block storage with outstanding requests | blkcache and virtio-blk on CPU 0 | F02; single-threaded servers | placement, then per-queue threads | mostly server |
| Multiqueue NVMe | not present | — | per-queue threads homed to their IRQ CPU (C) | server + placement hint |
| Networking | no network server in the image table | — | as NVMe | — |
| CPU-bound mixed with latency-sensitive | GP: all High, wakes do not preempt | F07, §1.5 | RT partition for the latency-sensitive tasks (exists: RT profile) on reserved CPUs (F) | policy |

Measurements needed for each:
* per-CPU busy/idle;
* home per task;
* run-queue length;
* wake-to-run latency per CPU pair;
* IPI counts;
* throughput at `-smp 1/2/4/8`.

### 10.2 Alternatives

| | What | Benefit | Risk | Locking | RT impact | Mechanism vs policy | Complexity | Validation |
|---|---|---|---|---|---|---|---|---|
| **A** Narrow pin | pin only tids 1–3 (or none after G), everything else balanced | fixes F02 for every server and app at once | boot ordering if G is not done first | none new | none | still a hard-coded rule | tiny (two sites) | P1 directed test + core smokes at `-smp 2/4` |
| **B** Correct classification + balanced placement | the requester states the class; privileges separated (F03); placement no longer keyed on class | fixes F01/F02/F03 properly | ABI change for NR 23/29 (privileged extension slots) | none new | none | mechanism in the kernel, class/privilege policy in PM/supervisor | medium | negative tests (App cannot mint privilege), boots with mixed classes |
| **C** Deployment affinity / CPU sets | spawn carries an optional placement (a CPU set or a "home = X"); kernel validates against admitted CPUs | IRQ locality, partitioning, deterministic lane placement | misconfiguration pins work badly | bind at first placement (exists: `bind_home_locked`) | enables RT partitions | pure mechanism; policy in PM/config | small–medium | tests for refusal of non-admitted CPUs; directed boots |
| **D** GP wake balancing | a GP task that is not current and not queued may be re-homed at wake to the least-loaded CPU | fixes churn imbalance with no extra lock hot path (the wake already plans) | breaks SC-CPU-2 for GP; budget/RT must be excluded; reservations must re-plan | the 1G choice + target 1L, plus rank 2 to rewrite the home of an exact, homeless-in-practice incarnation | none if limited to unbudgeted GP | mechanism + a per-task "migratable" flag | medium–high | new SCHED-LOCK2A/2B tests; lost-wake model; RT boots unchanged |
| **E** GP stealing / periodic rebalance | an idle CPU takes a queued migratable GP task from a loaded one | fixes idle-while-loaded | two 1L on hot paths; ping-pong; TLB shootdown widening | ascending two-lock handover, FAIR1 admission | none if limited to GP | mechanism | high | full SCHED-LOCK proof revision, stress at `-smp 4/8` |
| **F** Static RT partition + GP balancing | RT/budget contexts on reserved CPUs; GP balanced on the others | latency isolation | partition sizing | per-CPU profile bitmaps exist (`SchedTopo` `profile`, `budget`) | the point of it | policy in configuration | medium | RT witness boots with GP load on other CPUs |
| **G** Readiness handshakes | supervisor/PM publish readiness; init waits for it (or relies on parking IPC, tested) | removes the reason for the pin | none if parking already covers it | none | none | userspace protocol | small | P1 |

### 10.3 Staged roadmap

Initial placement is separated from runtime migration. Passes P1–P3 change only initial placement
and keep SC-CPU-2 intact. P4–P5 are the migration question.

## 11. Ordered passes

1. **P1 — readiness (G) and the narrow pin (A).**
   * Add a directed boot test that places supervisor and PM off CPU 0 and checks that init's
     first calls complete.
   * If it passes, remove the class-keyed pin at both sites. Keep or remove the tid 1–3 pin as
     the test shows.
   * Correct the F11 comments at the touched sites.
2. **P2 — separate privilege from class (B), and add a spawn placement hint (C).**
   * Gate NR 23 like NR 29.
   * Turn the SystemServer-gated privileges into explicit grants.
   * Let PM state class and placement (balanced by default; a CPU set; or "near the IRQ" left to
     userspace policy).
   * No server names in the kernel.
3. **P3 — telemetry and multi-CPU qualification.**
   * Add a home record at first placement and per-CPU busy/idle tick counters, printed in quiet
     mode as one summary record.
   * Qualify at `-smp 2/4/8` on all ports.
   * Fix F06 (supervisor blocking) and F07 (priority policy) here, with measurements.
4. **P4 — GP wake-time placement (D)**, behind a contract revision of SC-CPU-2 for unbudgeted GP
   only. RT and budgeted contexts are unchanged (F).
5. **P5 — GP stealing (E)**, only if P3/P4 measurements show residual idle-while-loaded worth
   the lock cost.

## 12. Qualification plan per pass

| Pass | Hosted | Live | Negative controls | Accept when |
|---|---|---|---|---|
| P1 | `task_enqueue`/`scheduler`/`sl2a` suites unchanged; a test that a SystemServer spawn takes a balanced plan | directed boot: supervisor/PM homed on CPU 1, 3/3 runs × 3 ports at `-smp 2` and `-smp 4`; core smokes; the VFS perf and fd workloads | the pin restored but the test inverted (must detect the ordering if it still matters) | all pass; spawned servers observed on CPU ≠ 0 via selection records |
| P2 | class/privilege matrix tests; "App cannot obtain clock/session/initramfs/cnode privilege"; NR 23 refusal for non-PM | core smokes all ports; existing workloads | an App asking for a privileged child; an off-admitted CPU hint | refusals as specified; no workload regression |
| P3 | parser tests for the new records | `-smp 2/4/8` production workloads, quiet and verbose | a fabricated home record refused by the grader | per-CPU busy/idle reported; placement table reproducible |
| P4 | revised `sl2a_*`/`sl2b_*`; a model of the migration window (no lost wake, no double queue) | RT/RT+budget witnesses unchanged; GP churn workload | migrating a budgeted context (must refuse); a wake racing a migration | RT evidence identical; GP idle-while-loaded reduced (measured, P3 telemetry) |
| P5 | two-lock handover tests; FAIR1 interaction | stress at `-smp 4/8` | ping-pong detector | measured gain greater than the lock cost |

## 13. Remaining unknowns

* Whether supervisor/PM/init still depend on execution order (F12). Closed by P1.
* CPU-time cost of the supervisor's polling (F06). Needs P3 telemetry.
* Actual utilization and imbalance on any workload. No archive can answer it (F13).
* 1G hold time and contention at > 2 CPUs. Never measured.
* Production workload behaviour at `-smp 4/8` (F14).
* Whether any deployment wants a server pinned for IRQ locality. Nothing in the image table needs
  it today.
