# Verdicts

## Candidate 1: `4eb20ae4f46cb101c017bcb22a2d08dcf38ff026` - NOT QUALIFIED

- compat-gates 52120654413: 21 of 22 jobs pass, every count as predeclared, no missing-tool or
  missing-path line. `phase5-boundary-gates` failed exactly at the declared E0004 in
  `yarm-compat-servers`; all its earlier steps passed. Real defect, not waived.
- core-qemu-smoke 52120652414 (dispatched): the changed prerequisite passed in all six jobs and all
  six QEMU smokes passed. The three strict jobs then failed in their extra verification steps, which
  look for markers these boots do not print: x86_64 `YARM_TIMER_IRQ_DELIVERED` (its smoke counts 74
  serviced ticks through the split-path markers), aarch64 and riscv64 `[ui] boot-to-shell marker` (no UI server is
  staged in the initramfs). The workflow file and the smokes are unchanged from the base, and
  acceptance rules were out of scope. Reported, not waived.
- Queue: compat jobs started 2 to 58 s after creation. Run: compat 14:10:32 to 14:15:49 UTC (5 min 17 s),
  smoke 14:10:31 to 14:13:24 UTC (2 min 53 s).

## Work tip: `99a32fa90aaa018f459534d0d2aa258a4510b02d` - NOT QUALIFIED (same declared blocker)

- compat-gates 52121542706: 21 of 22 jobs pass; failed: phase5-boundary-gates. Counts are in the logs under `ci/run-52121542706/`.
- Run: 2026-12-27T14:17:52Z to 2026-12-27T14:23:23Z.
- The dev branch was not moved.

## Candidate 3: `47bc6cf6728d2d3a862e3a887d59458677c86b01` - QUALIFIED

- compat-gates [52125516381](https://github.com/umutdenizbalkan/YARM/actions/runs/52125516381): 22 of 22 jobs, first attempt, every count as predeclared (`results/grade-52125516381.txt`). Queue 3 to 33 s; 14:50:22 to 14:54:22 UTC (4 min 0 s).
- core-qemu-smoke [52125515957](https://github.com/umutdenizbalkan/YARM/actions/runs/52125515957): 6 of 6 jobs, first attempt (`results/grade-52125515957.txt`). Queue 25 to 44 s; 14:50:21 to 14:53:53 UTC (3 min 32 s).
  - x86_64 strict: 74 serviced and re-armed interrupts, ticks 1 to 74, 4 attributed, `seal_ok=1`.
  - aarch64 strict: ordered core services, mounts, init park, idle PASS; `YARM_INIT_DONE` found.
  - riscv64 strict: smoke passed; `RISCV_WORKLOAD_CENSUS workload=core ... nrs=none`.
  - D2 publish-race verdict ok, 0 defects, in all six.
- The only `skipped` lines are an unused internal step of the pinned toolchain action and the names of passing smoke checks.
- Grader correction: its first version counted the UI marker twice, because the gate echoes the matching line as `4:USER_LOG ...`. The pattern now matches only the server's own line. The older run 52120654413 shows the same two lines. No CI check or threshold changed.

## Final record: `8671981e4e6405cb978893d59b9c49b01e07fadd` - QUALIFIED AND DELIVERED

- compat-gates [52126138305](https://github.com/umutdenizbalkan/YARM/actions/runs/52126138305): 22 of 22 jobs, first attempt, same counts (`results/grade-52126138305.txt`). Queue 2 to 24 s; 14:55:30 to 14:59:07 UTC (3 min 37 s).
- core-qemu-smoke 52125515957 carried over: the diff from 47bc6cf6 is exactly `doc/KERNEL_UNLOCKING.md`.
- Dev `claude/yarm-kernel-unlock-u0-f2zh8p` fast-forwarded from e5189770fc692b095cb8302a64e259d91bb09724 by a normal push at 14:59:38 UTC, after confirming the remote tip and ancestry.
