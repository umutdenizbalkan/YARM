<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Predeclaration

Pushed before any qualification run. **Candidate `6613870d40b517d7424002b8f05fd03a95a7a2ed`** on `wip/vm-copyout2`, base
`1086ce9e887ff3a982081c6b579aeecfd27bde5e`. Runner: `tools/run_all.sh CANDIDATE QROOT`. Verdict: `tools/verdict.py QROOT/out CANDIDATE`,
which holds the exact expectations.

**Scope.** Targeted Q2, extended: the pass before changed one VM function, this one changes how every ordinary receive ends. So the
live witnesses of the queued capability (each port), of the acknowledgement lease (x86_64) and of the RISC-V D2 settlement are added.
Not a full Q2: senders, direct calls, parking and completion by a sender did not change.

**Time.** The previous run took 11 min 50 s. The x86_64 lane is the longest path now: it gains two witnesses with a kernel build
each, in trials 5.5 and about 4 minutes on a busy machine. Estimate: 20 to 30 minutes on 4 CPUs. Bound: 60 minutes; a step
that is not finished then has failed. Toolchain: `rustc 1.103.0-nightly (087137af9 2026-12-26)`, `QEMU emulator version 8.2.2`.

## Inputs

Each lane checks the candidate out into a new worktree and builds there. The runners refuse to start if one exists, and record the
commit, the number of modified files (0) and the image hashes. The core smokes check the features and the source of the images
(`ARTIFACT_BINDING`). The three-CPU boot uses the images of the two-CPU boot just before it.

## Expected

| Check | Expected |
|---|---|
| CI `compatibility-gates` on the candidate | every job passes: guards, the `yarm` suite in two profiles, control-plane |
| CI `core-qemu-smoke` on the candidate | every job passes |
| guards run locally | nine of nine, with the self-test of the D2 checker |
| suites `yarm-user-rt`, `yarm-ipc-abi`, `yarm-fs-servers`, `yarm-driver-servers` | selected = passed; one fs test is ignored, on the base too |
| `recv_copyout_tests` (23), `cow_order_tests` (15), `cow_lifetime_tests` (11), `clock_copyout_tests` (21), unpatched | 70 pass |
| x86_64 core smoke, one CPU | pass |
| optional-FS smoke, strict, x86_64 and AArch64 | pass |
| **witness, strict, two CPUs, each port** | core smoke, L1 to L9, TEARDOWN, CLOCK (seven single attempts), ORDER and **RECV** pass; the direct seal and the D2 check are `ok`, no record lost |
| **witness, strict, three CPUs, x86_64** | the same, with the case `race` |
| queued capability witness, each port | pass: a capability in a queued message arrives, no broad entry |
| `lease1` witness, x86_64, two CPUs; D2 settlement witness, RISC-V | pass |
| ring witness `ring-quiet`, each port; storage transport witness, x86_64 | pass |

**RECV**, read twice, by the grader and by `verdict.py`: sixteen raw calls (NR 2 and NR 5, each plain and with metadata, NR 5 with
0 and 200 ticks), into two pages prepared before the fork and not touched since. Each is the only call its thread makes for
that message. Each answers with its own message: the first for init or its sibling, the second for the child. Thirty private copies, each
committed. One receive runs on CPU 1 while init's fork is held before its clone, so its child has all of the output. Another
runs after the clone: its child has none. No refusal line.

The boots show the first attempt on real page tables. They **cannot** show R2, D1 or D2: no boot stops a receive between two bytes. The
hosted tests own those schedules.

## Negative controls, hosted

One change each (`controls/`). A control counts only if the named test fails with the named assertion (`tools/verdict.py`).

| Control | The defect |
|---|---|
| `cow_refused_late` | R1, as on the base: a shared page is found out after the take |
| `failed_copy_takes` | a page that cannot be made private costs the message |
| `split_outputs` | R2, as on the base: the payload is written after the hold that wrote the metadata |
| `no_wake`, `no_wake_on_failure` | the next sender is not woken; the second is D1, as on the base |
| `endpoint_by_number` | D2, as on the base |
| `no_slot_rule` | a private page may take the last capability slot |
| `remembers_the_message` | what was seen before the private copy is delivered after it |
| `prepares_the_whole_buffer` | pages the message does not reach are copied |
| `grant_not_undone`, `envelope_kept` | a capability or an envelope is left behind |
| `metadata_last` | the payload is overwritten where the two overlap |
| `deadline_kept` | an answered NR 5 leaves its deadline to the next wait |
| `two_looks_only` | a valid destination is given up |

The live control is the base itself: the same witness on `1086ce9e` fails `RECV` on every port (`baseline/live/`). The runner's self-test
refuses 148 edits of each fixture, 33 of them of `RECV`, and 19 more with three CPUs, before each boot.

## Carried forward, with the reason

- *Controls of VM-COW-ORDER1 and VM-COW-LIFETIME1*: the private copy, the clone and their rollback are unchanged but for test
  hooks (`git diff BASE CANDIDATE`: `cow_clone.rs` changes only under `cfg(test)`). Their tests run.
- *IPC-SEAL2's own boots*: its counters and verdict are unchanged. The seal is read in every witness boot here.
- *Census of RISC-V*: the function is unchanged; its fixture is replaced by a boot with the new calls. Its test runs in CI.
- CI counts only for the candidate's exact commit. The delivery commit may differ from it only in `doc/`; the
  documentation guards and the `yarm` suite run again on it, and CI must pass on it.

## Stop rules

- A failed expectation stays in `ATTEMPTS.md`. It is not run again without a cause, a change and a new predeclaration.
- An environmental failure is recorded as invalid, with its proof.
- dev moves only by fast-forward, if every expectation holds, dev still equals the base, and the base and the
  candidate are ancestors of the delivery.

## Addendum, 05:33 UTC, while the run above was going and before any boot of this kind

No boot above, in development or in the plan, contains a sender that waits for room and is woken by a receive of this path: the marker
`IPC_RECV_V2_SENDER_WAKE_ORDER_OK … phase=after_commit` is missing from all of them. The repository's witness for a full endpoint has
such senders. It runs once on each port with one CPU, after the run above, from a clean tree at the same candidate:
`scripts/qemu-ipc-residual2-park-witness-smoke.sh ARCH`. Expected: `IPC_RESIDUAL2_PARK_SEAL … result=ok`, no failed call, at least one
such marker, and none with `phase=before_writeback`. If it fails, the candidate is not qualified.

## Second addendum, 05:36 UTC, before any result but the three default builds

`a_waiting_sender_goes_on` leaves out a CALL that waits for room, with the comment "NR 6 never waits for room". That is wrong: NR 6
parks in production. Hosted builds have no such route (`try_split_ipccall_into_frame` is a stub there), so the test cannot make that case.
The addendum above covers it: in that witness every waiting sender is a CALL, and each request must arrive with its one-shot reply
capability. The delivery corrects the comment. So it may differ from the candidate in `doc/` **and in that one comment**; no
instruction of the kernel or of a test changes, and the whole suite runs on it in CI.
