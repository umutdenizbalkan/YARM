<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# A step that cannot be built, and the one that takes its place

Written at 06:13 UTC, while the first run was still going, before any result of the new step.

**`sched-lock1` is withdrawn.** It was not in any earlier qualification of this series; I declared it without trying it. Its feature does not compile: three casts of `TaskPriority` in
`src/kernel/schedlock1_witness.rs`, a type that has not been castable since the RT priorities came. **The base `6b5a106f` gives the same three errors** (checked with `cargo check`, AArch64), and
the file is the same there. The three steps are kept as failed (`results/failed/sched-lock1/`). Repairing an old witness is not part of this pass; it is reported.

**In its place: `scripts/qemu-sched-time-witness-smoke.sh`** (SCHED-SAT-EVIDENCE1), which is the repository's live check of scheduler saturation: sleep, clock and the rotation of a full run queue,
with occupancy and promised places read under the scheduler's lock. This is closer to Q2 than the step it replaces. `tools/saturation.sh`, each port, two CPUs, one after the other.

**Expected:** exit 0 on each port, `result=ok`, nothing killed for memory. It has no entry in `known-lines.tsv`; a printed failure line is looked at and fails the step unless it is shown on the base too.
I have not tried this one before either. If it fails, the same step runs on the base: the same rule failing there means the step says nothing about this change, and it is then reported as
not available, not as passed. Any other failure leaves dev at the base.

Everything else is as in `PREDECLARATION.md` and `PREDECLARATION-2.md`.
