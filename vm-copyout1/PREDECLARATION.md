<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Predeclaration

Pushed before any qualification run. **Candidate `6517c59c220273bd27159fd4c89fba4251950716`** on `wip/vm-copyout1`, base
`8354ec96ddf03393e600ee6582ac3b8f6f07b7e8`. Runner: `tools/run_all.sh CANDIDATE QROOT`. Verdict: `tools/verdict.py`,
which holds the exact expectations. Estimate: 15 to 35 minutes on 4 CPUs; the slowest path is the x86_64 lane.
Toolchain: `rustc 1.103.0-nightly (087137af9 2026-12-26)` (the repository's `rust-toolchain` settings), `QEMU 8.2.2`.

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
| clock copy-out tests, unpatched | 21 pass |
| x86_64 core smoke, one CPU | pass |
| optional-FS smoke, strict, x86_64 and AArch64 | pass |
| **witness, strict, two CPUs, each port** | core smoke passes; L1 to L9, TEARDOWN and CLOCK pass; the grader fails no rule |
| **NR 18, each port** | seven calls and seven attempts, `ret0=0 err=0` each, no `VS2_CLOCK_REFUSED` in the boot; two of them by the sibling on CPU 1 inside a fork held on CPU 0 (`BeforeClone`, `Protected`), both holds ended by that call. Counted a second time by the verdict, without the grader |
| the old teardown limit, each port | as in VM-REAP1: three listed teardowns, every reference returned |
| ring witness `ring-quiet`, each port | pass, both FORKWIN lines byte for byte as before |
| storage transport witness, x86_64 | pass |

How many *other* clock calls meet a copy-on-write page depends on timing. The number is reported, not judged.

## Negative controls

One change each (`controls/`). A control counts only if the named assertion fails. A build failure, a timeout or
another failure alone does not count. Other tests or rules may fail too; all are recorded.

| Control | The defect | Test and assertion |
|---|---|---|
| `old_refusal` | copy-on-write memory is refused, as on the base | `one_call_into_a_page_a_fork_left_shared_succeeds`: `Err(PageFault)`. **Also live**: CLOCK, "a clock call was refused … err=PageFault" by init |
| `shared_frame` | the answer goes into the frame the fork shares, no copy is made | the same test: "0x600000 is writable". **Also live**: CLOCK, the child of the `during` fork sees the parent's answer |
| `asked_twice` | the cell makes each call twice | **live only**: CLOCK, "one attempt each and in order" |
| `first_page_only` | the second page is not judged before the first byte | `a_refused_call_changes_nothing`: objects and frames differ |
| `two_holds` | each half of the answer has its own hold | `a_resource_that_runs_out_at_the_second_page_leaves_every_byte`: byte `0x600ff8` changed |
| `no_recheck` | a copy is installed over whatever is there | `a_fault_that_was_overtaken_does_not_undo_a_finished_call`: "the answer stands" |
| `no_stamp` | a second write protection goes unnoticed | `a_copy_older_than_a_second_write_protection_is_not_installed`: "the first copy was dropped" |
| `no_fence` | the copy does not wait for the other CPUs | `the_copy_waits_for_the_other_cpus_answer`: "no byte was read" |
| `overtaken_leak` | an overtaken copy is not given back | `a_failed_forks_unwind_wins_over_a_copy_in_progress`: "the dropped copy left nothing" |
| `early_free` | the old page is released without the other CPU's answer | `an_unanswered_second_invalidation_fails_the_call_and_keeps_the_old_page`: the old page is no longer held (`(2, 1, 0)`, not `(2, 1, 1)`) |
| `stale_mark` | a mark stays under a new read-only page, as on the base | `a_mark_does_not_outlive_its_page` |
| `store_ends_thread` | a store into a page made writable meanwhile is terminal, as on the base | `a_store_that_faulted_before_the_copy_is_run_again` |

The grader proves itself before each boot: 79 one-change edits of each port's fixture, 24 of them for CLOCK (refused,
missing, doubled, cut-off, unrelated and mismatched records, a wrong child view, partial output, no real copy), each
refused by the rule that owns it.

The memory-ownership mutants stay hosted. The three live controls run on x86_64 only.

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
