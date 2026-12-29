<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Predeclaration

Pushed before any qualification run. **Candidate `a7a26d98ec8e39dcdd391d15d75476c0d3deb749`** on `wip/vm-copyout2a`, base
`5b04313ec66739f55d784b494d2be8443e844018`. Runner: `tools/run_all.sh CANDIDATE QROOT`. Verdict: `tools/verdict.py QROOT/out CANDIDATE`,
which holds the exact expectations.

**Scope.** Targeted Q2. In the default kernel only `src/kernel/boot/recv_commit.rs` and one match arm of `src/runtime.rs` change. In
the default init only the cell of the full-endpoint witness changes, which runs with its own command line. The boots of the previous pass run again, because
every ordinary receive goes through the changed file. New is the full-endpoint witness on each port.

**Time.** The previous run took 22 min 32 s and the three witness boots after it about 3 min each; they are in the lanes now. The critical path is the
x86_64 lane. Estimate: 25 to 30 minutes on 4 CPUs. Bound: 60 minutes; a step that is not finished then has failed.

## Expected

| Check | Expected |
|---|---|
| CI `compatibility-gates` and `core-qemu-smoke` on the candidate | every job passes: guards, the `yarm` suite in two profiles (7530 tests), control-plane |
| guards run locally | ten of ten, with the self-tests of the D2 checker and of the new grader (60 cases) |
| suites `yarm-user-rt`, `yarm-ipc-abi`, `yarm-fs-servers`, `yarm-driver-servers` | selected = passed; one fs test is ignored, on the base too |
| `recv_copyout_tests` (31), `cow_order_tests` (15), `cow_lifetime_tests` (11), `clock_copyout_tests` (21), unpatched | 78 pass |
| x86_64 core smoke, one CPU; optional-FS smoke, strict, x86_64 and AArch64 | pass |
| VM-SHARED2 witness, strict, two CPUs on each port, three on x86_64 | L1 to L9, TEARDOWN, CLOCK (seven single attempts), ORDER, RECV (sixteen single attempts) pass; direct seal and D2 check `ok`, no record lost |
| **full-endpoint witness, one CPU, each port** | `result=ok`, as below |
| queued capability, each port; lease, x86_64; D2 settlement, RISC-V | pass |
| `ring-quiet`, each port; storage transport, x86_64 | pass |

**Full-endpoint witness**, read twice, by `scripts/grade-ipc-residual2-park-witness.py` and by `verdict.py`: 20 calls (NR 6) of init, at least 8 of
which wait for room. Each wait is committed, completed with 0 and resumed once, under one send generation. The child
receives numbers 0 to 19 once each and in order, those still queued when init's last call returned included. The
record of each call (index, generation) is bound to the child, and the capability the kernel made for it is the one the child names. The child
answers each once and a second try is refused. The endpoint is empty before the replies and after them. Request 12 waited, and arrives by NR 5
in two pages that are copy-on-write when the call begins and private when it ends, with every other byte of them unchanged.

What this cannot show: a receiver that sleeps in NR 2 or NR 5 (another route), more than one CPU, or a requester that waits for
its reply (it has made all its calls before it reads one).

## Negative controls, hosted

One change each (`controls/`), made by `tools/make_controls.py`. A control counts only if the named test fails with the named assertion.

| Control | The defect |
|---|---|
| `as_on_the_base` | the whole decision of the base; three tests |
| `links_count_as_slots` | a full table of links keeps the message |
| `someone_elses_page_counts` | a page that another thread made private keeps it |
| `own_page_does_not_count` | the exception is gone |
| `always_kept` | every missing slot keeps the message |
| `second_invalidation_ignored` | the caller hears nothing of an unanswered invalidation after the install |
| `any_fork_counts`, `fork_too_late` | two premises of the fork test: a fork that did not overlap is counted; a fork that comes later has correct bytes and must still be refused |
| `failed_copy_takes`, `split_outputs`, `no_wake_on_failure`, `no_slot_rule`, `remembers_the_message` | from VM-COPYOUT2, where this pass touches their code or their test |

The live control is the old witness: its three archived logs are refused by the new grader's delivery rules (`baseline/park-old/`), and pass its
rules PUBLISH and ADMIT.

## Carried forward, with the reason

- *Nine other controls of VM-COPYOUT2*: the code they change and the tests that catch them are the same. The tests run.
- *Controls of VM-COW-ORDER1 and VM-COW-LIFETIME1, the RISC-V census*: no line of theirs changes. Their tests run in CI.
- CI counts only for the candidate's exact commit. The delivery commit may differ from it only in `doc/`; guards, the
  `yarm` suite and CI run on it again.

## Stop rules

- A failed expectation stays in `ATTEMPTS.md`. It is not run again without a cause, a change and a new predeclaration.
- An environmental failure is recorded as invalid, with its proof.
- dev moves only by fast-forward, if every expectation holds, dev still equals the base, and the base and the
  candidate are ancestors of the delivery.
