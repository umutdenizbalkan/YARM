<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Predeclaration

Pushed before any qualification run. **Candidate `56ca1ebf3f081c8f8d05413495545e5bc3da2a27`** on `wip/vm-shared2`,
base `d772b4da94a6a29af7d69e668f9eef715b6680da`. Runner: `tools/run_all.sh`. Verdict: `tools/verdict.py`, which holds
the exact expectations. Estimate: about 50 minutes on 4 CPUs.

## Inputs

Each lane checks the candidate out into a new worktree and builds in a new directory. The runners refuse to start if
either exists, and record the commit, the number of modified files (0) and the image hashes. The core smokes check
that the kernel and the initramfs carry the declared features (`ARTIFACT_BINDING`). Development builds are not used.

## Expected

| Check | Expected |
|---|---|
| CI `compatibility-gates` on the candidate | every job passes: guards, the `yarm` suite in two profiles, control-plane |
| CI `core-qemu-smoke` on the candidate | every job passes: ordinary and strict core boots |
| guards run locally | nine of nine |
| suites `yarm-user-rt`, `yarm-ipc-abi`, `yarm-fs-servers`, `yarm-driver-servers` | selected = passed, none selected is a failure; one fs test is ignored, on the base too |
| x86_64 core smoke, one CPU (`doc/AI_AGENT_RULES.md` §13) | pass |
| optional-FS smoke, strict, x86_64 and AArch64 | pass. The change is not filesystem-facing; run because init and PM carry the witness's code when it is enabled |
| **fork-exclusion witness, strict, two CPUs, each port** | core smoke passes; L1 to L9 pass; the grader fails no rule |
| ring witness `ring-quiet`, each port | pass, with both FORKWIN lines byte for byte as in `doc/KERNEL_UNLOCKING.md` |
| storage transport witness, x86_64 | pass |

## Negative controls

One change each (`controls/`). A control counts only if **the named assertion** fails, not merely the run. Other
rules may fail too, since one defect has many consequences; all of them are recorded.

| Control | The defect | Hosted: failing test | Live: failing rule | Live on |
|---|---|---|---|---|
| `child_maps` | the child gets the excluded pages | `adjacent_objects_…` "the child has no page here" | L2, the child's probe finds memory | all three |
| `child_cap` | the child inherits the capability | `the_reference_commit_asks_again` | L4, two names lead to excluded memory | all three |
| `write_protect` | the parent's excluded data pages are write-protected | `adjacent_objects_…` "with its permission" | L1, the WRITE after the fork is stale | all three |
| `run_head` | runs merge across policies and their head decides | the same | L1, the same | all three |
| `no_queue_check` | pending transfers are ignored | `a_pending_transfer_…` | L5, the region does not refuse the fork | all three |
| `bare_cap` | only a transfer with a region counts | the same | L5, the capability does not refuse; the region still does | all three |
| `decode` | `fork()` reads only the error lane | `a_refused_fork_is_not_a_child` | RETURN, "child 7" | AArch64, RISC-V (x86_64 has an error lane) |
| `early_check` | the queue check has its own section | `the_child_exists_when_the_section_that_checked_is_left` | – | hosted only |
| `unacked_release` | NR 4 settles a page nobody acknowledged | `an_unacknowledged_invalidation_…` "quarantined, not freed" | – | hosted only |

The last two stay hosted. A gap of a few instructions cannot be forced live without a delay, and freeing a frame
under a live translation would corrupt the machine that has to report it. **So the §8.1 control "release on an
unacknowledged shootdown" is shown by a hosted test, not by L8.**

With `decode`, init then waits for a child that does not exist, so that run ends at its time limit after the
named line. That is the defect's own effect.

## Reuse

CI results count only for the candidate's exact commit. Nothing is taken over from development runs. The delivery
commit may differ from the candidate only in `doc/`; the documentation guards and the tests that read documents run
again on it, and CI must pass on it.

## Stop rules

- A failed expectation stays recorded in `ATTEMPTS.md`. It is not run again without a cause and a change, and a new
  predeclaration.
- An environmental failure (disk, a missing tool, QEMU killed from outside) is recorded as invalid, with its proof.
- dev moves only by fast-forward, if every expectation holds, dev still equals the base, and the base and the
  candidate are ancestors of the delivery.
