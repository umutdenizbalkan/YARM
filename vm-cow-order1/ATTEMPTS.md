<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Attempts

Nothing here was rerun until it passed. Each failure has a cause and a change.

## Development (incremental builds; not qualification)

| Attempt | Outcome | Cause and change |
|---|---|---|
| the first tests on the base | **5 of 5 fail**, as intended | `baseline/`. The first form of the overlap test failed for reasons of the test: a CPU the model did not play, and a child queued on a CPU that was off. Both were fixed before the run that counts |
| `yarm` suite at `4949eca0` (also CI) | 2 fail | two guards that quote source. One forbids a VM lock in the function that waits for CPUs: the new note after the last answer moved to a function of its own. The other counts who may answer a CPU's TLB request: the new wait is the second place, and also answers only for its own CPU |
| `yarm` suite at `6c9d3c3a` (also CI) | pass | – |
| boots 1, two CPUs, each port (`dev/*-1`) | all three new cases pass; the old grader fails them | the grader and the RISC-V census did not know the new case. The cell also printed a fixed `epoch=2` for the sibling's fork, which it had not measured; it now prints the fork's two times |
| boots 2 (`dev/*-2`), two CPUs each port and three on x86_64 | pass | the fixtures are made from these |
| CI at `53276990` | 2 fail | (1) the grader's own test expected three fixtures, and there are four. (2) **`overlapping_forks_and_stores_on_real_threads`: a fork returned `InvalidCapability`** (`dev/ci-53276990-core-profile.txt.gz`). This is a real defect: a sibling's overtaken copy gives back a capability that the fork had already listed. Local runs had not met it. It has a forced test now, which fails without the repair, and the test's storing thread is now a third thread. Before, it stored as the thread that forked, which cannot happen |
| CI at `46e5c891` | 1 fails | the grader's test again; the race was not met this time |

## Trials of the negative controls

All eight hosted controls (`dev/hosted-*`) and three live ones (`dev/ctl-*`) failed the assertion they were written for. The live
trials ran on a local tree with the same kernel and cell; only the runner's self-test gate was off, because the
fixtures were being made. `cap_gone_fails` was tried by taking the repair out by hand.

## Qualification

| Attempt | Outcome |
|---|---|
| 1, candidate `ecbe2c36`, 17:51:07 to 18:06:34 UTC | every step and every control as expected |
| verdict on attempt 1, first reading (`results/verdict-as-run.txt`) | **1 failure, in the checker**: "no other step". `verdict.py` lists the steps it accepts, and the list lacked `vm-shared2-smp3`. That boot is in the predeclaration, `qualify_arch.sh` ran it, and the same script grades it in two other lines, which passed. The name was added to the list, which also makes the step required. Nothing was run again and no other expectation changed (`results/verdict.txt`). The omission was known before the run and should have been fixed before the predeclaration |
