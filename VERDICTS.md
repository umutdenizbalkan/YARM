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
