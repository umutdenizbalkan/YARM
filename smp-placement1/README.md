# SMP-PLACEMENT1 — evidence

Audit-only stage on dev `4a5a5cc`. Nothing here changes the kernel. The audit itself is
`doc/SMP_PLACEMENT_AUDIT.md` on `wip/smp-placement1`.

## Contents

| Path | What | Kind |
|---|---|---|
| `tools/source_scan.sh` | every class producer, enqueue site, AP-admission call, home writer, balanced-choice use, pin site, CPU ceiling, boot parameter, migration word and kthread creation in `src/` and `crates/` | source scan (§13.4 coverage) |
| `source-scan/` | its output at `4a5a5cc`: `SUMMARY.txt` and one TSV per pattern, each row tagged `prod?` / `witness` / `test` by path. The audit classified every `prod?` row by reading it | source scan |
| `tools/placement_extract.py` | one archived boot log on stdin → compact JSON: AP admission lines, scheduler profile/budget lines, every task's role, creator (boot / NR 29 / NR 11 / NR 12) and class (`SPAWN_RESERVE_OK`), and the CPUs on which the scheduler **selected** it (`*_DEQUEUE_OK cpu= incoming=|tid=`, `D2_RECV_GENUINE_DISPATCH_DONE result=switch`) | archived-evidence extraction |
| `tools/run_sample.py` | runs the extractor on 18 archived boots streamed from git (never copied); marks `nr6-settle-witness` boots DIRECTED | archived-evidence extraction |
| `sample/` | one JSON per boot and `SUMMARY.tsv` | archived evidence (measured, from logs) |
| `tools/placement_model.py`, `model.tsv` | an analytic re-implementation of `least_loaded` + the home rule + the production pin, run on synthetic workloads at 2/4/8/16/64 CPUs | **projection, not a measurement** |
| `hosted/H1_targeted_scheduler_tests.log` | `cargo test --lib -- scheduler::tests task_enqueue::tests sl2a sched_lock` on `4a5a5cc`: 89 passed | hosted tests |
| `Q1-PREDECLARATION.md`, `Q1-RESULT.md` | the offline qualification | qualification |

## Reading rules

* A selection count is the number of times a CPU's scheduler chose that task. It is **not time and
  not utilization**; no percentage is derived from it.
* A task selected on exactly one CPU had that CPU as its home (SC-CPU-2 forbids migration). The
  production kernel never prints the home itself; `FIRST_USER_ENQUEUE_DECISION` is compiled out
  (`DEBUG_DISPATCH_CONTEXT_LOG = false`, `spawn_txn.rs:331`) and prints `chosen_cpu=0` even for
  a balanced decision when enabled, so it is not used.
* A syscall marker's `cpu=` is where that syscall ran. Only the scheduler's own selection records
  are used for placement.
* `DIRECTED` boots (kernel feature `nr6-settle-witness`) rotate balanced placement and ignore load
  (`scheduler.rs:1960`) and also place a role thread on CPU 1 (`runtime.rs:4375`). They are listed
  only to show the difference and are **never** evidence of production balancing.
* Quiet-console boots (`console-quiet`) print no selection records; they show admission only.
* `qual-5` (`5c4350e`) and VFS-FORK1 `q4` (`273af9f`) boots were built from source trees whose
  `src/` is byte-identical to `4a5a5cc` (`git diff 3d4c3d5 4a5a5cc -- src` and
  `git diff ab4183b 4a5a5cc -- src` are empty). The RT-SCHED1A/1B, VFS-SESSION1 and VFS-RING1
  boots are older kernels; they are used only for facts the placement code did not change.

## Reproduce

```
tools/source_scan.sh <tree-at-4a5a5cc> source-scan
python3 -I tools/run_sample.py <yarm-repo-with-evidence-refs> sample
python3 -I tools/placement_model.py > model.tsv
```
