<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# The base, run

`6b5a106f` with `base/observation-hooks-and-tests.patch`: six `race_hook` sites, one test-only reader of the root decision, one function made visible to
the tests, and the new test file (`base/queued_wake-tests.rs`). No behaviour of a production build changes. Two runs, the same verdicts:
14 tests fail, 4 pass. First failing assertion of each in `base/first-failures.txt`.

| Finding | Test | First failing assertion |
|---|---|---|
| **Q1**: an old wake ends a later wait | `q1_a_deadline_{before,after}_the_answer`, `q1_a_collected_deadline_…` (four) | 36 of 48 schedules (30 of 30 with a deadline collected before the send). The receiver was told `TimedOut`, ran, took the old message and slept on another endpoint, generation 2. The old wake made it `Runnable`, queued it, cleared its new deadline and, before the answer, wrote `WouldBlock` for generation 2 into its registers. Its record stayed on the endpoint |
| Q1 on NR 7 | the 12 remaining schedules | **not reachable**: the accepted reply has settled the call, so its deadline cannot win. The wake wins in all 12 |
| **Q2a**: accepted, `Runnable`, nowhere | `q2_legacy_receiver_and_a_full_{level,cpu}`, `q2_a_receiver_that_appeared_…`, `q2_others_…`, `q2_an_end_…` | "the message was accepted, places are free, and nobody queues its receiver (Runnable without a place)" |
| **Q2b**: the released place is taken | `q2_the_released_place_is_taken`, `q2_a_deadline_while_…` | the same; a deadline does not help, the wake has cleared it |
| **Q2c** (new): a refused reply cannot be sent again | `control_q2_a_reply_that_is_not_accepted_…` | NR 7 answers `Internal` (255) with a full queue and says `authority_restored=1`; the same reply then answers `InvalidCapability` (3). The caller sleeps on, without a deadline for ever |
| **R** (new): the revoke report wakes without an answer | `a_revoke_report_wakes_its_receiver_with_an_answer` | the receiver resumes with success and length 0 instead of `WouldBlock` |
| **V1**, modelled | `v1_a_page_whose_invalidation_is_under_way` | the old page is read in `Installed`, `Delayed`, `Silent`; not in `Acknowledged`, nor in `GivenUp` (the flag of VM-COPYOUT3) |

Controls that pass on the base: the deadline after the wake; the receiver's exit at both sites; a later message does not overtake; a request or send
that is refused for want of a place can be sent again. Such a direct NR 6 answers `Internal`, NR 1 and the other NR 6 answer `WouldBlock`.

V1's CPU is a model: one cached frame number, dropped by an acknowledgement or by a root load. The root record, the flag, the page tables, the delivery and
the question asked at dispatch are the kernel's. No live stale read was produced or claimed.

35 existing tests of the same module (the parked edges and P1 to P3) pass with the hooks in place: `base/existing-parked.txt`.
