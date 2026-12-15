#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""SMP-PLACEMENT1 — hosted ANALYTIC MODEL of YARM's first placement + home rule. A PROJECTION.

Nothing here is measured on YARM. It reimplements, from source at 4a5a5cc:
* `SchedTopo::least_loaded` (src/kernel/scheduler.rs:1738): scan all MAX_CPUS=64 slots from the
  rotating `start`, skip offline / wake_only / balance_excluded, keep the FIRST strict minimum;
* `SchedDomain::balanced_choice_and_note` (:1953): start = next_balance_cpu; then
  next_balance_cpu = chosen + 1;
* load = `CpuSched::load()` = runnable user tasks queued + current (:1561); a BLOCKED task counts 0;
* `fix_home_locked` (src/kernel/task_enqueue.rs:475): the first placement is the home forever
  (SC-CPU-2): no migration, no stealing, no wake balancing;
* the production pin (src/kernel/syscall/spawn_txn.rs:1055): every NR 23/29 main thread is
  `SystemServer` and is placed on the bootstrap CPU (0); NR 11 threads and NR 12 children are
  balanced.

Each CPU runs its own home queue round-robin (one unit per tick). Two numbers per scenario:
* `makespan_ratio` = time to finish all work / ideal (total work / N, or the longest job);
* `idle_while_loaded` = fraction of CPU-ticks a CPU idled while some other CPU had >= 2 runnable
  tasks (work that a migrating scheduler could have run).
"""
import random

MAX_CPUS = 64


class Domain:
    def __init__(self, ncpu):
        self.n = ncpu
        self.next_balance = 0
        self.scans = 0

    def least_loaded(self, load):
        best = None
        for off in range(MAX_CPUS):
            idx = (self.next_balance + off) % MAX_CPUS
            self.scans += 1
            if idx >= self.n:  # not online
                continue
            l = load(idx)
            if best is None or l < best[0]:
                best = (l, idx)
        self.next_balance = (best[1] + 1) % MAX_CPUS
        return best[1]


def simulate(ncpu, jobs, policy, seed=0):
    """jobs: list of (arrival_tick, work_ticks, blocked_until_tick, kind) where kind is 'main'
    (NR 23/29 main thread) or 'thread' (NR 11 / NR 12). A job blocked at its arrival counts zero
    load until `blocked_until_tick` (a server that waits in recv() before its work arrives)."""
    rnd = random.Random(seed)
    dom = Domain(ncpu)
    home = {}
    remaining = {}
    t = 0
    pending = sorted(range(len(jobs)), key=lambda j: jobs[j][0])
    pi = 0
    queues = [[] for _ in range(ncpu)]
    idle_loaded = 0
    busy = 0
    total = sum(j[1] for j in jobs)
    while pi < len(pending) or any(remaining.values()):
        while pi < len(pending) and jobs[pending[pi]][0] <= t:
            j = pending[pi]
            pi += 1
            arrival, work, blocked_until, kind = jobs[j]

            def load(c):
                return sum(1 for x in queues[c] if jobs[x][2] <= t and remaining[x] > 0)

            if policy == "production" and kind == "main":
                cpu = 0
            else:
                cpu = dom.least_loaded(load)
            home[j] = cpu
            remaining[j] = work
            queues[cpu].append(j)
        runnable = [[x for x in q if remaining[x] > 0 and jobs[x][2] <= t] for q in queues]
        overloaded = any(len(r) >= 2 for r in runnable)
        for c in range(ncpu):
            if runnable[c]:
                x = runnable[c][0]
                remaining[x] -= 1
                busy += 1
                q = queues[c]
                q.remove(x)
                if remaining[x] > 0:
                    q.append(x)
            elif overloaded:
                idle_loaded += 1
        t += 1
        if t > 10_000_000:
            raise RuntimeError("runaway")
    ideal = max(total / ncpu, max(j[1] + max(j[0], j[2]) for j in jobs))
    return {"makespan_ratio": round(t / ideal, 2),
            "idle_while_loaded": round(idle_loaded / (t * ncpu), 3),
            "home_histogram": [sum(1 for h in home.values() if h == c) for c in range(ncpu)],
            "scan_steps_per_placement": round(dom.scans / max(1, len(home) - sum(
                1 for j, h in home.items() if policy == "production" and jobs[j][3] == "main")), 1)
            if dom.scans else 0}


def scenarios(ncpu, rnd):
    out = {}
    # S1: 2N independent CPU-bound processes (NR 23/29 mains), equal work, all at t=0.
    out["S1_independent_processes_2N"] = [(0, 200, 0, "main") for _ in range(2 * ncpu)]
    # S2: one process with 2N CPU-bound threads (NR 11).
    out["S2_one_process_2N_threads"] = [(0, 200, 0, "thread") for _ in range(2 * ncpu)]
    # S3: 2N threads that are BLOCKED when placed (servers waiting in recv), then all busy:
    # load ignores blocked tasks, so placement is pure rotation -> even, by luck of rotation.
    out["S3_threads_blocked_at_spawn"] = [(i, 200, 50, "thread") for i in range(2 * ncpu)]
    # S4: churn — Poisson arrivals of short and long threads; homes fixed at arrival.
    jobs = []
    t = 0
    for _ in range(12 * ncpu):
        t += rnd.expovariate(ncpu / 30.0)
        jobs.append((int(t), rnd.choice([10, 20, 400]), 0, "thread"))
    out["S4_thread_churn_mixed_lengths"] = jobs
    # S5: adversarial for the home rule — 2N threads placed while all runnable, then the ones that
    # landed on odd CPUs finish at once; the even CPUs keep 2 each, odd CPUs sit idle.
    out["S5_skewed_exit_after_placement"] = [
        (0, 20 if i % 2 else 400, 0, "thread") for i in range(2 * ncpu)]
    return out


def main():
    rnd = random.Random(20261215)
    rows = []
    for n in (2, 4, 8, 16, 64):
        for name, jobs in scenarios(n, rnd).items():
            for policy in ("production", "balanced_all"):
                if policy == "production" and not any(j[3] == "main" for j in jobs):
                    continue  # identical to balanced_all: only threads
                r = simulate(n, jobs, policy)
                hist = r["home_histogram"]
                rows.append(f"{n}\t{name}\t{policy}\t{r['makespan_ratio']}\t{r['idle_while_loaded']}"
                            f"\t{min(hist)}..{max(hist)}\t{r['scan_steps_per_placement']}")
    print("# PROJECTION from an analytic model of least_loaded + home rule; NOT a YARM measurement.")
    print("# MAX_CPUS=64 scan per balanced placement regardless of online count; production admits <= 8.")
    print("cpus\tscenario\tpolicy\tmakespan/ideal\tidle_while_loaded\thomes_per_cpu(min..max)\tscan_steps")
    print("\n".join(rows))


if __name__ == "__main__":
    main()
