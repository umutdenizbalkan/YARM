<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Predeclaration

Pushed before any qualification run. **Candidate `b623e0fbbb0e41eb4949b32d56a8ceb5cb43de26`** on `wip/vm-copyout3`, base
`39ef879892b693dd9d795da8404ffd691d9df042`. Runner: `tools/run_all.sh CANDIDATE QROOT`. Verdict: `tools/verdict.py QROOT/out CANDIDATE`,
which holds the exact expectations.

**Scope.** Q2, wider than in the previous pass: deliveries, wakes, deadlines, the park capture, the page-fault classes and, on x86_64, the return
to a resident address space change. So the boots of all neighbours run on each port they exist for.

**Time.** The previous run took 23 min 50 s. New are the parked witness, the competing receiver, the reply deadline and the server death, the settlement of NR 6 and two live controls. The critical path
is the RISC-V lane, whose settlement boot alone has built-in stalls of 5 minutes. Estimate: 60 to 75 minutes on 4 CPUs. Bound: 120 minutes; a step that is not finished then has failed.

## Expected

| Check | Expected |
|---|---|
| CI `compatibility-gates` and `core-qemu-smoke` on the candidate | every job passes, with the `yarm` suite in two profiles |
| guards run locally | eleven of eleven, with the self-tests of the D2 checker and of two graders (132 cases for the full endpoint) |
| suites `yarm-user-rt`, `yarm-ipc-abi`, `yarm-fs-servers`, `yarm-driver-servers` | selected = passed; one fs test is ignored, on the base too |
| `recv_copyout_tests` (73), `cow_order_tests`, `cow_lifetime_tests`, `clock_copyout_tests`, unpatched | 121 pass |
| x86_64 core smoke, one CPU; optional-FS smoke, strict, x86_64 and AArch64 | pass |
| **parked witness, strict, two CPUs, each port** | `result=ok`, as below |
| VM-SHARED2 witness, strict, two CPUs on each port, three on x86_64 | L1 to L9, TEARDOWN, CLOCK, ORDER, RECV pass; direct seal and D2 check `ok`, no record lost |
| full endpoint, queued capability, competing receiver (16 deliveries, 16 wakes), reply deadline, server death, NR 6 settlement, each port | pass |
| lease, x86_64; D2 settlement, RISC-V; `ring-quiet`, each port; storage transport, x86_64 | pass |

**Parked witness**, read twice, by `scripts/grade-vm-copyout3-witness.py` and by `verdict.py`. Eight receives sleep. Each is seen asleep by the
kernel, with its wait generation and with the state of its two pages, before a sibling's fork and after it: writable before, shared and copy-on-write
after. Then another thread delivers into exactly that wait, both pages become private in new frames, and the call that slept returns with every byte.
Rows: `writable` (no fork; no copy), `plain`, `grant`, `timed` (NR 5, delivered by the child process), `legacy` (NR 5 without metadata), `again` (NR 2 without
metadata: told to receive again, by design), `call` (NR 6, direct), `reply` (NR 7, to the caller asleep in it). Seven stores, twelve private copies.

What this cannot show: the fork always comes *before* the delivery. A fork during the output, no frame, object or slot, an unanswered invalidation, a deadline, an
exit and a replaced endpoint are hosted schedules on the real code. A reply with a capability, a CALL by the queued-style route and a fault
report have no live row. The verdict counts none of these as live.

## Negative controls

Hosted, one change each (`controls/`), made by `tools/make_controls.py`. A control counts only if the named test fails with the assertion in `tools/expected-failures.txt`.

| Control | The defect |
|---|---|
| `inferred_claim` | L1, as on the base: no saved state means claimed |
| `claim_not_returned` | P1b, as on the base: nobody gives the receive back |
| `shared_page_refused` | P1a, P2, as on the base: a shared page fails the delivery; two tests |
| `deadline_takes_a_claimed_receive` | P3, as on the base; two tests |
| `outputs_apart` | P2: payload and metadata in two holds; two tests |
| `no_wake_on_give_back` | a message that came meanwhile wakes nobody |
| `record_not_asked` | the output is written whether or not the endpoint still names this wait |
| `no_slot_rule` | the page takes the capability's slot |
| `unanswered_ignored` | nobody hears of an unanswered invalidation after the install |
| `not_ready_is_an_error` | the sender is told what the receiver lacks |
| `capability_first` | a capability is visible before the delivery is certain |
| `live_frame_wins` | the park capture overwrites a result that came earlier |
| `completed_without_the_deadline` | the completed receive keeps its deadline |
| `read_ends_the_thread`, `resident_root_trusted` | the two prerequisites are gone |
| `fork_too_late` | a premise of the fork test: without an overlap the case must not count |

Live, on the parked witness, refused by its rule `PARK`: `shared_page_refused` on x86_64 and `inferred_claim` on RISC-V.

## Carried forward, with the reason

- *Controls of VM-COPYOUT2 and 2A, VM-COW-ORDER1 and VM-COW-LIFETIME1*: the decisions they change are the same text (`recv_commit.rs` only shares three functions now).
  Their tests run in CI and here.
- CI counts only for the candidate's exact commit. The delivery commit may differ from it only in `doc/`; guards, the
  `yarm` suite and CI run on it again.

## Stop rules

- A failed expectation stays in `ATTEMPTS.md`. It is not run again without a cause, a change and a new predeclaration.
- An environmental failure is recorded as invalid, with its proof.
- dev moves only by fast-forward, if every expectation holds, dev still equals the base, and the base and the
  candidate are ancestors of the delivery.
