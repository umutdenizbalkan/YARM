<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Results

Candidate `6613870d40b517d7424002b8f05fd03a95a7a2ed`, one attempt, 22 minutes 32 seconds (05:33:03 to 05:55:35 UTC,
2026-12-29), and the boots of the first addendum (05:55:46 to 06:04:23).
`results/verdict.txt`: **failures=0**.

CI on the candidate: `compatibility-gates` 52457028310, all 22 jobs pass, `yarm` 7521 of 7521 in each of two profiles (3 ignored, as
on the base), control-plane 293 of 293; `core-qemu-smoke` 52457026947, all jobs pass (`results/ci/`).
Locally: nine of nine guards; user-rt 176, fs 666 (one ignored, as on the base), driver 103, ipc-abi 229, all passed. Smokes: x86_64
core with one CPU; optional filesystems on x86_64 and AArch64; `ring-quiet` and the queued capability on each port; storage and lease on
x86_64; D2 settlement on RISC-V.

## The findings

| | On the base | Now | Shown by |
|---|---|---|---|
| **R1** a valid copy-on-write destination costs the message | first call: 45 of 66 cases for each of plain, grant and CALL (every case with a shared page), and 18 of 18 in a child. The message is gone, a capability may stay, the sender was already woken | 0 | hosted tests; **live** on each port: 15 of 16 first receives lose their message on the base, none now |
| **R2** a fork gets a part of the output | 144 of 144 forks during the output get in between; a child then has part of it | 0 of 144; the fork waits for the hold | hosted only |
| **D1** a capability that cannot be made leaves the next sender asleep | 24 of 24 | 0 of 24 | hosted only |
| **D2** an endpoint replaced between look-up and take is read | the receiver got the other endpoint's nine bytes (`baseline/d2/`, with a hook in the gap) | the call is refused, that message stays | hosted only |

D1 and D2 were found while the route was traced. Each belongs to the same step and is repaired by it.

The queue at the take: a head alone, a head and a waiting sender, no head but a waiting sender (it saw a full queue and waited after it was
drained), and nothing. All four are reachable and tested.

## Boots

L1 to L9, TEARDOWN, CLOCK (seven single attempts), ORDER and RECV pass in all four. In each, all sixteen receives succeed on their only
attempt with their own message, after 30 private copies (two of the sixteen receivers' pages were already private in the row `first`).
The direct seal is `ok` and no record was lost.

| Boot | One receive on CPU 1 inside init's held fork, before its clone / after it: hold in ms | D2 publish races |
|---|---|---|
| x86_64, 2 CPUs | 11 / 10 | 0 |
| x86_64, 3 CPUs | 11 / 61 | 0 |
| AArch64, 2 CPUs | 8 / 18 | 0 |
| RISC-V, 2 CPUs | 115 / 91 | 2, both recovered |

Every hold ended because the receive was observed. The child of the first fork has all of the output, that of the second none.

The base with the same witness (`baseline/live/`): on every port, 15 of 16 receives answer `PageFault` with nothing written, and the
endpoint is empty afterwards. The sixteenth had pages that its fork had not shared yet.

**A waiting sender** (first addendum, `results/park.txt`): passes on each port. Twenty calls of init on a full endpoint; twelve of
them wait. Each of the twelve is woken once by the receive that made room (`phase=after_commit`), after its message was taken with
the output already written, and each request arrives in order with its one-shot capability. No marker of the old order. The archived logs end 4000 lines after the
witness: from there its child only yields until the runner's timeout, 47 to 238 MB of it. `sha256.txt` names the whole log.

## Controls

70 of 70 pass unpatched. Each of 14 controls fails its named tests by the named assertion, 17 of 17 (`results/controls/`).

## Cost

| | Base | Candidate |
|---|---|---|
| writable destination, `n` output bytes: rank 5 | `n` acquisitions, each byte written after its own | one |
| rank 3 | once to look up, once to take | once, and held over ranks 5 and 6 |
| rank 2 | the receiver's process and address space | one more read (process of the receiver); one more for the source of a grant, and with it a second look |
| capability of the message | separate holds of 3, 4 and 6 | inside the one hold |
| extra copies, invalidations, waits, memory: writable | 0 | 0 |
| **each** shared page: private copy | – (the call failed) | one frame, one memory object, one capability slot, 4096 bytes copied |
| each shared page: invalidations | – | those of `cow_private_copy_split`: one before the copy, one after the mapping is replaced; each waits for the CPUs that use the address space, with no lock held |
| each shared page: looks at the endpoint | – | one more |
| looks at most | 1 | 16 |
| an empty endpoint | no page looked at | the same |
| kernel state (sum of all static data) | 25 117 669 / 75 958 251 / 92 663 049 | the same |
| text, x86_64 / AArch64 / RISC-V | 1 723 060 / 1 167 273 / 947 635 | −1 368 / +14 280 / +352 |
| data | 218 840 / 174 616 / 172 384 | −48 / 0 / 0 |
| BSS | 41 713 664 / 107 314 944 / 109 259 596 | +3 904 / −640 / −795: layout, the variables are the same size |
| stack frames: receive step | 1 416 / 1 472 / 1 472 | 2 040 / 2 128 / 2 224, and 1 144 / 1 136 / 1 168 below it for the hold |

**The price that matters.** Rank 3 is held while ranks 5 and 6 are waited for. A fork's clone holds those two for its whole body, so
while one runs, a receive with output waits with rank 3 held, and every other IPC operation waits behind it. On the base only the receiver did. No
time was measured, so no statement about latency is made. The text growth on AArch64 was not traced to single functions.
Sizes were taken on `652bfcff`; the candidate differs from it in tests and one sentence.

## What was left out of the tests, and why

- NR 5 with 0 and with 200 ticks give the same answers for bad arguments by the same code, so that table runs NR 2 and one form of NR 5.
- A CALL that waits for room: hosted builds have no route that parks an NR 6. The park witness has it live, on each port.
- A shared-region message and a receiver without user memory go to routes that did not change; the existing tests cover them.
- The real copy, 16 lost rounds and a silent CPU are driven through hooks in one process, not by several real CPUs.
