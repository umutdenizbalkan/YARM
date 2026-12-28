<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Predeclaration

Pushed before any qualification run. **Candidate `548cb06644fff78dbf3a13941cc08b7778153e0d`** on `wip/vm-cow-lifetime1`, base
`3e712420f06648b4166f7e7d61999f158840237d`. Runner: `tools/run_all.sh CANDIDATE QROOT`. Verdict: `tools/verdict.py QROOT/out CANDIDATE`,
which holds the exact expectations. Targeted Q2: the runtime changed in one function that every store fault uses.

**Time.** The run before this one took 15 min 27 s, with the x86_64 lane as its longest path. That lane loses its three
live controls. The hosted controls are now the longest path: 16 builds with their tests, about 75 s each, in two lanes. Estimate: 13 to
20 minutes on 4 CPUs. Bound: 40 minutes; a step that is not finished then has failed.
Toolchain: `rustc 1.103.0-nightly (087137af9 2026-12-26)`, `QEMU emulator 8.2.2`.

## Inputs

Each lane checks the candidate out into a new worktree and builds in a new directory of its own. The runners refuse to
start if either exists, and record the commit, the number of modified files (0) and the image hashes. The core smokes check
the features and the source of the images (`ARTIFACT_BINDING`). The three-CPU boot uses the images of the two-CPU boot just before it.

## Expected

| Check | Expected |
|---|---|
| CI `compatibility-gates` on the candidate | every job passes: guards, the `yarm` suite in two profiles, control-plane |
| CI `core-qemu-smoke` on the candidate | every job passes |
| guards run locally | nine of nine |
| suites `yarm-user-rt`, `yarm-ipc-abi`, `yarm-fs-servers`, `yarm-driver-servers` | selected = passed; one fs test is ignored, on the base too |
| `cow_order_tests` and `cow_lifetime_tests`, unpatched | 26 pass, each named test among them |
| x86_64 core smoke, one CPU | pass |
| optional-FS smoke, strict, x86_64 and AArch64 | pass |
| **witness, strict, two CPUs, each port** | core smoke passes; L1 to L9, TEARDOWN, CLOCK (seven single attempts) and ORDER pass under the corrected grader |
| **witness, strict, three CPUs, x86_64** | the same, with the case `race` |
| ring witness `ring-quiet`, each port; storage transport witness, x86_64 | pass |

The boots show that nothing of VM-SHARED1 to VM-COW-ORDER1 is lost and that the new hold and the one-step publication work on
real page tables. They **cannot** show F1 or F2: a wrong inheritance or a frame that is reused for a moment leaves no trace in these
logs. Those are shown by the hosted tests, which own the schedule.

## Negative controls, hosted

One change each (`controls/`). A control counts only if the named assertion fails (`tools/verdict.py`).

| Control | The defect | Test |
|---|---|---|
| `early_capability` | F1, as on the base: object and capability before the copy | `no_child_gets_the_page_of_a_copy_in_progress` |
| `no_source_hold` | F2, as on the base | `a_page_stays_its_own_until_it_has_been_read` |
| `hold_too_short` | the hold ends before the bytes are read | the same |
| `rollback_keeps_source`, `refusal_keeps_source` | a hold is never given back | `every_ending_gives_the_page_back_once` |
| `bare_goes_early`, `bare_ignores_silence` | a frame without an object is given back before, or without, every answer | `a_replaced_page_waits_for_every_cpu` |
| `no_withdrawal` | a refused mapping leaves its object and capability | `a_copy_that_cannot_commit_leaves_nothing` |
| `cap_gone_fails` | D1: a release before its turn fails the fork | `a_released_capability_is_inherited_only_if_the_fork_had_taken_it` |
| `any_failure_skipped` | D1: an unrelated failure is ignored | `a_delegation_that_fails_for_another_reason_still_fails_the_fork` |
| `whole_run_counts` | T2: what is outside the interval counts | `threads_that_take_turns_do_not_count_as_overlapping` |
| `no_fence`, `no_stamp`, `undo_shared`, `rely_on_pending` | the two ordering repairs of VM-COW-ORDER1, taken out | its named tests |

T1 is offline: `checker/` has the grader before and after, the thirteen single edits against both, and a replay of the four
original boots and three live controls from `wip/vm-cow-order1-evidence` at `b992b44f`. The self-test of the runner refuses 115
edits of each fixture and 19 more with three CPUs, before each boot.

## Carried forward, with the reason

- *Live controls of VM-COW-ORDER1* (`no_fence`, `undo_shared`, `forks_in_turn`): replayed offline, not booted. The clone, its
  rollback, the count of pending forks and the condition of the invalidation are byte for byte the base's, and the hosted controls run again.
- *Its hosted controls `undo_any_frame`, `stale_mark`, `always_fence`, `unanswered_is_done`*: the lines they change are
  unchanged; the tests themselves run.
- *D2, seal and the RISC-V census*: no file of theirs changed. `check-d2-publish-race` and CI run them on the candidate.
- CI counts only for the candidate's exact commit. The delivery commit may differ from it only in `doc/`; the
  documentation guards and the `yarm` suite run again on it, and CI must pass on it.

## Stop rules

- A failed expectation stays in `ATTEMPTS.md`. It is not run again without a cause, a change and a new predeclaration.
- An environmental failure is recorded as invalid, with its proof.
- dev moves only by fast-forward, if every expectation holds, dev still equals the base, and the base and the
  candidate are ancestors of the delivery.
