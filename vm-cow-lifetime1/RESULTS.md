<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Results

Candidate `548cb06644fff78dbf3a13941cc08b7778153e0d`, one attempt, 11 minutes 50 seconds (21:08:56 to 21:20:46 UTC,
2026-12-28). `results/verdict.txt`: **failures=0**.

CI on the candidate: `compatibility-gates` 52384356968, all 22 jobs pass, `yarm` 7498 of 7498 in each of two profiles (3
ignored, as on the base), control-plane 293 of 293; `core-qemu-smoke` 52385657399, all 6 jobs pass (`results/ci/`).
Locally: nine of nine guards; user-rt 176, fs 666 (one ignored, as on the base), driver 103, ipc-abi 229, all passed.
Smokes: x86_64 core with one CPU; optional filesystems on x86_64 and AArch64; `ring-quiet` on each port; storage on x86_64.

## The findings

| | On the base | Now | Shown by |
|---|---|---|---|
| **F1** a child gets the page of a copy in progress | 5 of 56 schedules; two such pages after one round of two copies | 0 of 56 | `no_child_gets_the_page_of_a_copy_in_progress`, `copies_that_are_overtaken_leave_nothing_however_often`, `nobody_can_name_a_copy_in_progress` |
| **F2** somebody else can have the page that is being read | 66 of 72 cases; 44 of them before the last byte is read | 0 of 72 | `a_page_stays_its_own_until_it_has_been_read` |
| each hold is given back once, on every ending | 9 of 15 endings fail | 0 of 15 | `every_ending_gives_the_page_back_once`, `a_copy_that_cannot_commit_leaves_nothing`, `a_replaced_page_waits_for_every_cpu` |
| **D1** when a capability is inherited | the text promised more than NR 22 and the code | text corrected; no code | three tests, both orders and other failures |
| **T1** thirteen single edits of one log | 11 accepted | 13 refused, each by the rule for its reason | `checker/single-edits-*.txt` |
| **T2** threads that run one after the other | counted as overlapping | not counted | `threads_that_take_turns_do_not_count_as_overlapping` |

These are hosted tests of the production functions, with the copy on a real thread. No boot, before or now, showed a bad byte or a reused
frame, and the boots here do not prove their absence.

## Boots

L1 to L9, TEARDOWN, CLOCK (seven calls, each on its only attempt) and ORDER pass in all four under the corrected grader.

| Boot | Hold, ms: `store` / `early` / `late` | `race` |
|---|---|---|
| x86_64, 2 CPUs | 90 / 889 / 196 | |
| x86_64, 3 CPUs | 68 / 614 / 384 | 91: the thread on CPU 2 committed while the sibling's copy was in hand for 10 ms; that copy was overtaken |
| AArch64, 2 CPUs | 28 / 182 / 100 | |
| RISC-V, 2 CPUs | 26 / 378 / 495 | |

Every hold ended because its event was observed.

Archived logs of VM-COW-ORDER1 (`checker/replay.txt`): the four original boots pass and the three live controls fail, with the
old grader and with the new one, by the same named assertions.

## Controls

26 of 26 pass unpatched. Each of 15 controls fails its named assertion (`controls-results/`).

## Cost

| | Base | Candidate |
|---|---|---|
| Requests to other CPUs, waits | – | the same |
| Holds of rank 6 for a copy that commits | 7 | 4 |
| Holds of rank 4 for the same, after the process's capability space is found | 2 | 1 |
| The installing hold | ranks 5 and 6 | ranks 4, 5 and 6, and it also fills an object and a capability slot: longer |
| Temporary memory | one frame, one object, one slot | one frame |
| The source frame lives until | its last mapping and object go | that, and the copy that reads it ends; without an object, every CPU has answered |
| Kernel state (sum of all static data) | – | the same |
| Text, x86_64 / AArch64 / RISC-V | 1 718 532 / 1 178 433 / 946 677 | +4 528 / −11 160 / +958 |
| Stack of a private copy, same order | 360 / 384 / 432 | 344 / 368 / 416 |
| Stack of its installing step | 136 / 160 / 144 | 168 / 208 / 240 |

If another CPU never answers, a frame without an object is kept for good, as an object already was. The text change on AArch64
was not traced to single functions. No time was measured, so "no measurable regression" is not claimed.

## Not covered

- **x86_64 mailbox.** The two boots have 328 and 362 complete send, handle and acknowledge sequences. Nothing forces two CPUs to ask
  the same target at once. The mailbox drives the local APIC and is only in freestanding builds, so no existing harness reaches it. A
  follow-up for x86_64.
- An ordinary delegation fills the child's slot before it counts the reference. A release between the two was read in the
  source, not forced.
- A frame without an object that every sharer has replaced is not returned, as before (the `Bare`, `Undone` cases).
- `try_handle_cow_fault`, the copy under the broad lock, is unchanged. No port's fault route reaches it.
