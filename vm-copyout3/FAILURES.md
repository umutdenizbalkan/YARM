<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# What fails on the base

Hosted, at `39ef8798` with `base/baseline.patch`, which adds tests, two observation hooks and access for tests to the production routes.
No production behavior is changed. Every step goes through the shared trap entry, `dispatch_trap_entry_with_shared_kernel`. 23 tests, each in its own process, twice:
**3 pass, 20 fail, with the same first assertion both times** (`base/first-failures.tsv`, `base/exit.txt`).

Each matrix runs its writable case first, and it passes there: with memory that nobody shares, plain messages, grants, calls and replies reach
a sleeping NR 2 and NR 5 with the right bytes, lanes and capability.

| | What happens on the base | Reproduced by, first failing case |
|---|---|---|
| **P1a** | A sibling's fork shared the buffer before the send. The kernel refuses a write that the receiver's own store could do. The sender gets `PageFault` or `InvalidArgs` | `p1_plain`, `p1_grant`, `p1_call`, `p1_reply`, `p1_reply_with_grant`: NR 2, metadata page shared |
| **P1b** | After such a refusal by a deferred producer nobody returns the claim. The next send is *accepted*, queued, and its wake left to a claimant that no longer exists. The receiver never runs again | `p1_a_refused_delivery_gives_the_receive_back`: queue 1, still blocked. *Not message loss for the first sender*: it was told. The second was told "sent" |
| **P2a** | A fork between validation and output. The drain fails with `InvalidArgs`, which leaves the trap entry on its fatal channel: the kernel stops. The sender already had success in its frame | `p2_fork_during_plain`, `p2_fork_during_grant`, `p2_fork_during_reply_with_grant`: before byte 0 |
| **P2b** | The same for the direct writers: an error to the sender or replier | `p2_fork_during_call`, `p2_fork_during_reply`: before byte 0 |
| **P2c** | The receiver's capability table is full: the drain fails with `Internal`, also fatal | `p2_no_slot_for_the_capability` |
| **P3a** | A deadline takes a receive that a delivery holds: after the claim, before the output, and collected before the claim | `p3_deadline_after_the_claim`, `p3_deadline_before_the_output`, `p3_deadline_collected_before_the_claim` |
| **P3b** | The receiver times out, sleeps again, and the old delivery completes the new receive | `p3_an_old_delivery_and_a_new_receive` |
| **L1** | A sleeper without saved state (NR 2 without metadata) is taken for a claimed one. The message is queued, and it is never woken | `legacy_nr2_is_woken` |
| **L2** | A caller that sleeps for its reply without metadata has no acknowledgement. The replier is told `WouldBlock` for as long as it asks | `a_caller_without_metadata_gets_its_answer` |
| **D1** | A reply with a capability answers `Complete`, and the entry of x86_64 and AArch64 returns without the drain. The caller stays asleep until some later trap on that CPU | `a_reply_with_a_grant_arrives_with_the_reply`; passes when drained as RISC-V does (`control_…_when_it_is_drained`) |
| **D2** | If the replier's next call is itself a delivery, it overwrites the one waiting. The first caller never wakes and its capability is gone | `two_grants_in_a_row_both_arrive` |

L1, L2, D1 and D2 were not in the assignment's list. They concern the same ownership.

**Controls that pass:** an unclaimed deadline expires; a reply beats the deadline of the wait it answers; a drained reply with a capability arrives.

## From source only

| Case | Argument |
|---|---|
| fault report to a sleeping handler whose page is shared | the plain producer; its error becomes "no report" and the claim stays (P1b) |
| fault report while the handler's receive is claimed | the buffered lane refuses any waiter, so the report is dropped |
| capability producer: metadata refused after the envelope was taken | the error arm finds no envelope; the capability is not delivered and the sender sees the error |
| x86_64: a legacy NR 2 sleeper's context keeps the result lanes of an earlier call | `exec_state.rs:4746`: no state means "answered" |
| payload written, metadata refused | two separate writes on every route, so a fork between them has one without the other |
| replaced address space | the snapshot carries an ASID, no incarnation, and the output is not tied to the claim |

## What these tests do not show

One host process: no translation buffers, no second CPU resuming the receiver. x86_64 lanes only. The live witness is for that.
