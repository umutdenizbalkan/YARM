<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Predeclaration

Pushed before any qualification run. **Candidate `ecbe2c36d56281cecae21febedfafaa566bccc14`** on `wip/vm-cow-order1`, base
`cffc1446fbb00a6ed38af31e62b7b48929a0582f`. Runner: `tools/run_all.sh CANDIDATE QROOT`. Verdict: `tools/verdict.py`,
which holds the exact expectations. Estimate: 15 to 35 minutes on 4 CPUs; the slowest path is the x86_64 lane.
Toolchain: `rustc 1.103.0-nightly (087137af9 2026-12-26)`, `QEMU 8.2.2`.

## Inputs

Each lane checks the candidate out into a new worktree and builds in a new directory of its own. The runners refuse to
start if either exists, and record the commit, the number of modified files (0) and the image hashes. The core smokes check
the features in the images (`ARTIFACT_BINDING`). The three-CPU boot uses the images of the two-CPU witness boot just before it. Development
builds are not used.

## Expected

| Check | Expected |
|---|---|
| CI `compatibility-gates` on the candidate | every job passes: guards, the `yarm` suite in two profiles, control-plane |
| CI `core-qemu-smoke` on the candidate | every job passes |
| guards run locally | nine of nine |
| suites `yarm-user-rt`, `yarm-ipc-abi`, `yarm-fs-servers`, `yarm-driver-servers` | selected = passed; one fs test is ignored, on the base too |
| `cow_order_tests`, unpatched | 14 pass |
| x86_64 core smoke, one CPU | pass |
| optional-FS smoke, strict, x86_64 and AArch64 | pass |
| **witness, strict, two CPUs, each port** | core smoke passes; L1 to L9, TEARDOWN, CLOCK and ORDER pass; no rule fails |
| **witness, strict, three CPUs, x86_64** | the same, with the case `race` |
| ring witness `ring-quiet`, each port; storage transport witness, x86_64 | pass |

What each boot can establish:
- *Two CPUs:* a real store through the fault route inside another CPU's fork; whether it asks before it copies; two
  whole forks inside another one that then fails; which frames everyone has; isolation. It **cannot** show the lost
  store of concern A, which needs a third CPU.
- *Three CPUs:* that order. The third thread's store must fault while the sibling's copy is in hand.
- A hold that ends by its time bound, a missing record or a store at another time is inconclusive, and fails.

## Negative controls

One change each (`controls/`). A control counts only if the named assertion fails.

| Control | The defect | Test and assertion |
|---|---|---|
| `no_fence` | a fault copies without an invalidation, as on the base | `a_store_through_an_old_translation_is_in_the_private_copy`: the store was lost. **Live, three CPUs**: `lost=1024`, `child_saw=1024` |
| `no_stamp` | a second protection goes unnoticed by a fault, as on the base | `a_fault_does_not_install_a_copy_older_than_a_second_protection` |
| `undo_shared` | a failed fork takes back shared pages, as on the base | `a_forks_child_stays_private_when_an_overlapping_fork_fails`: a frame is writable and shared. **Live, two CPUs**: `child_saw=64` |
| `undo_any_frame` | rollback restores whatever is mapped, as on the base | `a_rollback_leaves_a_page_that_is_no_longer_the_forks_alone` |
| `rely_on_pending` | a fork relies on an unfinished one, as on the base | `a_child_is_not_published_while_a_page_it_inherits_can_be_written` |
| `stale_mark` | a mark outlives its page, as on the base | `a_page_mapped_where_a_shared_one_was_is_not_copy_on_write` |
| `cap_gone_fails` | a fork is refused for a capability given up meanwhile, as on the base | `a_fork_goes_on_when_a_copy_it_overtook_gives_its_capability_back` |
| `unanswered_is_done` | the copy goes on without an answer | `an_unanswered_invalidation_fails_closed_at_each_side_of_the_copy` |
| `always_fence` | every fault asks before it copies (cost) | `only_a_fault_during_a_fork_asks_before_it_copies` |
| `forks_in_turn` | the competitor never overlaps | **live only**: "not inside the hold" |

The grader first proves itself: 96 one-change edits of each fixture, 17 of them for ORDER, and 9 more for three CPUs.
Ownership mutants that could damage memory at random stay hosted. The live controls run on x86_64 only.

## Reuse

CI counts only for the candidate's exact commit. The delivery commit may differ from the candidate only in `doc/`; the
documentation guards and the tests that read documents run again on it, and CI must pass on it.

## Stop rules

- A failed expectation stays in `ATTEMPTS.md`. It is not run again without a cause, a change and a new predeclaration.
- An environmental failure is recorded as invalid, with its proof.
- dev moves only by fast-forward, if every expectation holds, dev still equals the base, and the base and the
  candidate are ancestors of the delivery.
