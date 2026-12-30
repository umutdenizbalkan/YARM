<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# What was done about each finding

Base facts: `ROUTES.md`, `BASE-RESULTS.md`. Contract now: `doc/IPC.md`, "A message queued beside a sleeping receiver wakes that wait, once". Locks: `doc/KERNEL_LOCKING.md` §0.7c.
Code: `src/kernel/boot/queued_wake.rs`.

| | Disposition | Proof | Control |
|---|---|---|---|
| **Q1** an old wake ends a later wait (NR 1, legacy NR 2, timed NR 5, NR 6 settled beside a waiter) | repaired: one hold ends exactly the recorded, unclaimed wait generation, with result, record, deadline and status | `q1_*` | `wake_by_identity` |
| Q1 on NR 7 | not reachable on the base: the accepted reply has already settled the call. There the hold that queued the reply also took the waiter record. The record now stays until the wake, which can be late, so that hold claims and commits the call's terminal instead | the NR 7 cases of `q1_*`, `q2_a_deadline_…` | `reply_leaves_the_call_open` |
| **Q2a** accepted, `Runnable`, on no queue | repaired: the place first; without one the wait goes on and the wake is owed to that wait | `q2_legacy_*`, `q2_a_receiver_that_appeared_*` | `wait_ends_without_a_place`, `owed_and_not_paid` |
| **Q2b** the place released by a refused delivery is taken | the same owner; the wake asks for a place of its own | `q2_the_released_place_is_taken` | the same |
| **Q2c** a refused direct NR 7 loses its capability | repaired: the place before the claim. A caller without one gets the reply on the queue | `control_q2_a_reply_*`, `a_full_queue_nr7_*` | `direct_place_last`, `promise_not_used` |
| direct NR 6, the same order | the place before the claim. `WouldBlock` (it was `Internal`) | `a_full_queue_nr6_*` | `promise_not_used` |
| **R** the revoke report wakes by TID without an answer | repaired: the same owner | `a_revoke_report_*` | `report_wakes_by_number` |
| order | a delivery beside a queued message could pass it once a wake can be late. Closed: such a receive cannot be claimed | `q1_a_later_message_*` | `delivery_passes_the_queue` |
| **V1**, modelled | repaired on its own (`b8060b5`): x86_64 loads its root again at dispatch while any private copy is between install and answer | `v1_*` | `copy_under_way_not_counted` |
| **G2** | the grader matches wait, endpoint generation, capabilities, record generation, result and queue place; all 39 single edits (nine kinds and more, three ports) passed before and fail now, each for its own reason | `base/g2-premise.txt` | 61 mutations for each log |

## Who owns the wake now

| Moment | Owner |
|---|---|
| the message is on the queue, nobody has the claim | the sender's call, until it has a place and ends the wait, or writes the wake down |
| a delivery has the claim | the claimant: it completes the receive, or gives it back and is then the owner |
| no place | the wait itself (`queued_wake_owed` = endpoint and wait generation in the TCB). Any trap's deadline scan pays. The wait's own deadline may end it first, when that finds a place |
| the wait is over by any other way | nobody: the generation no longer fits |

## Differences from `EXPECTED.md`

One row was sharpened, none dropped. "No place, and the deadline comes: one of the two ends it" holds for a message or request. A caller whose **reply** has been accepted is not timed
out any more: it is told to receive again. The deadline of a call is there for a missing reply.

## A correction to the previous record

`RESULTS.md` of VM-COPYOUT3 calls the live row `reply` "a caller asleep in NR 6". It is not. In `vm_shared2_witness.rs` the caller sends its request with NR 6 (`call_numbered`), which
returns, and then sleeps in a separate NR 2 (`sleep_in`) on the reply endpoint. The replier answers with NR 7. The previous evidence is left as it is.

## Exclusions

VM-REAP2, NR 3 over an existing page, a running thread's own translation in the interval of V1, the broad owners that no trap reaches, shared-region messages, NR 30, the mailboxes. ABI v17.
