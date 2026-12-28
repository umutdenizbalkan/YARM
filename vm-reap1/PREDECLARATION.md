<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Predeclaration

Pushed before any qualification run. **Candidate `2c2f24e3f5d0e70dc79fab44de6a198cf22f37f1`** on `wip/vm-reap1`, base
`d9d2282da1b821a18883c03f0c4daefc4afc2a82`. Runner: `tools/run_all.sh CANDIDATE QROOT`. Verdict: `tools/verdict.py`,
which holds the exact expectations. Estimate: 30 to 45 minutes on 4 CPUs; the slowest path is the x86_64 lane.
Toolchain: `rustc 1.103.0-nightly (087137af9 2026-12-26)` (nightly from the repository's `rust-toolchain` settings), QEMU emulator version 8.2.2 (Debian 1:8.2.2+ds-0ubuntu1.20).

## Inputs

Each lane checks the candidate out into a new worktree and builds in a new directory of its own. The runners refuse
to start if either exists, and record the commit, the number of modified files (0) and the image hashes. The core smokes
check that the kernel and the initramfs carry the declared features (`ARTIFACT_BINDING`). Development builds are not used.

## Expected

| Check | Expected |
|---|---|
| CI `compatibility-gates` on the candidate | every job passes: guards, the `yarm` suite in two profiles, control-plane |
| CI `core-qemu-smoke` on the candidate | every job passes: ordinary and strict core boots |
| guards run locally | nine of nine |
| suites `yarm-user-rt`, `yarm-ipc-abi`, `yarm-fs-servers`, `yarm-driver-servers` | selected = passed, none selected is a failure; one fs test is ignored, on the base too |
| teardown tests, unpatched | 22 pass |
| x86_64 core smoke, one CPU | pass |
| optional-FS smoke, strict, x86_64 and AArch64 | pass |
| **witness, strict, two CPUs, each port** | core smoke passes; L1 to L9 pass; TEARDOWN passes; the grader fails no rule |
| **over the old limit, each port** | three listed teardowns: V twice and L8's Q. Each names more than 32 distinct objects; every reference is returned; V's 12 excluded objects and Q's 2 lie past the 32nd in slot order; at least 35 objects past it are gone after each round of V. No `REAP_GRANT_REFS_REFUSED` in the boot |
| ring witness `ring-quiet`, each port | pass, both FORKWIN lines byte for byte as before |
| storage transport witness, x86_64 | pass (the grant lifetime regression: it ends in process teardowns) |

## Negative controls

One change each (`controls/`). A control counts only if the named assertion fails. A build failure, a timeout or
another failure alone does not count. Other tests or rules may fail too; all are recorded.

| Control | The defect | Test and assertion |
|---|---|---|
| `old_limit` | objects after the 32nd are dropped, as on the base | `thirty_three_objects`: one reference and one object left. **Also live on x86_64**, same workload: TEARDOWN, 32 references returned in each of the three listed teardowns, and the cell still runs to `VS2_DONE ok=1` |
| `count_once` | a repeated capability is returned once | `thirty_two_objects`: one reference left |
| `omit_one` | one debit per batch is left out | `one_object`: one reference left |
| `extra_debit` | a surviving holder loses one more | `each_hold_alone_keeps_the_object`: its count is not 1 |
| `free_borrowed` | borrowed backing goes to the allocator | `borrowed_backing_never_reaches_the_allocator`: "no frame was freed" |
| `early_reuse` | mappings and pins are ignored | `each_hold_alone_keeps_the_object`: "a mapping" |
| `window_ignored` | `DmaRegion` is not collected, as on the base | `a_window_capability_is_a_reference_too` |
| `stale_pair` | the PID and CNode pair is not checked again | `a_stale_or_shared_identity_takes_nothing` |
| `saturate` | an uncovered debit is taken anyway | `a_debit_that_is_not_covered_changes_nothing` |
| `not_the_last` | any thread's reap takes the space | `only_the_last_thread_and_only_once` |

The grader proves itself before each boot: 55 one-change edits of each port's fixture (lost, doubled, mismatched and
cut-off records among them), each refused by the rule that owns it.

The mutants stay hosted, except the first: the others would free memory that the reporting system is using, or leak in
the way the first already shows.

## Reuse

CI results count only for the candidate's exact commit. Nothing is taken over from development runs. The delivery
commit may differ from the candidate only in `doc/`; the documentation guards and the tests that read documents run
again on it, and CI must pass on it.

## Stop rules

- A failed expectation stays recorded in `ATTEMPTS.md`. It is not run again without a cause, a change and a new
  predeclaration.
- An environmental failure (disk, a missing tool, QEMU killed from outside) is recorded as invalid, with its proof.
- dev moves only by fast-forward, if every expectation holds, dev still equals the base, and the base and the
  candidate are ancestors of the delivery.
