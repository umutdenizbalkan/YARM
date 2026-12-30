<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Results

Candidate `25fd5783b38cf88cbdd3b10d44f85121095e696f`. **Qualified: 219 checks, none failed** (`results/verdict.txt`), with the repeats and replacements of `PREDECLARATION-2` to `-5`. What did not pass at first is in `ATTEMPTS.md`.

| Check | Result |
|---|---|
| CI on the candidate | `compatibility-gates` 52690127386, 22 jobs; `core-qemu-smoke` 52690144100, 6 jobs: all pass (`results/ci/`) |
| `yarm` suite, two profiles | each: 7596 selected, 7596 passed, 3 ignored |
| receive, VM and direct-route tests, unpatched | 92 + 15 + 11 + 22 + 24 + 30 = 194 pass |
| negative controls | 17 patches, 26 pairs of patch and test, each with its own assertion |
| live controls | x86_64 `not_ready_is_an_error`: row `full` fails, the eight others pass. RISC-V `inferred_claim`: row `again` fails |
| parked witness, two CPUs, three ports | nine sleeps, seven outputs by the deliverer, twelve private copies, two queued messages with one matched wake each |
| VM-SHARED2, full endpoint, queued capability, competing receiver, reply deadline, server death, lease, D2, storage, `ring-quiet`, core and optional FS | pass |
| settlement boot, three ports | pass, no failure line; RISC-V census ok, 0 failures |
| **scheduler saturation**, three ports, with a one-line patch to the witness's user program | pass: 7855, 22684 and 1925 placements refused by a full queue (x86_64, AArch64, RISC-V), each owner tried again and placed once |
| guards, suites | 11 of 11; 5 of 5 |
| the verdict refuses what an earlier one let through | `base/refusal-proof.txt`: the 659-failure case, a missing or different kernel, debug image or initramfs on each port |

## What is live and what is hosted

| | |
|---|---|
| live, each port | a refused delivery for want of a capability slot, the message queued, one wake for that thread, endpoint and wait generation, the next ordinary receive has the grant; the same wake for a legacy NR 2; in the settlement boots 37, 58 and 89 more wakes beside a queued message (x86_64, AArch64, RISC-V) |
| **hosted only** | a deadline, an exit, a replaced endpoint or a second sender between the message and its wake; a full level or a full CPU at the wake; the place that is taken after its release; **an owed wake and its payment** (no live boot had one: `QUEUED_WAKE_OWED` 0 times); NR 6 and NR 7 whose receiver appears; the reply that settles its call; the revoke report |
| model only | V1: the stale translation is one cached frame number in a test. The root record, the flags, the page tables and the question asked at dispatch are the kernel's. No live stale read was seen |

## Live rows, corrected

| Row | Receive | Sender | Route |
|---|---|---|---|
| `reply` | the caller has sent its request with NR 6, which returned, and sleeps in **a separate NR 2** on the reply endpoint | NR 7 | direct |
| `call` | NR 2 | NR 6 | direct |
| `again` | NR 2 without metadata | NR 1 | queued, told to receive again |
| `full` (new) | NR 2 with metadata, no free slot | NR 1 with a grant | refused, queued, told to receive again |

The record of VM-COPYOUT3 calls the first "a caller asleep in NR 6". That was wrong, there and in its table of live rows.

## Cost

| | Base | Now |
|---|---|---|
| wake beside a queued message | holds of rank 2→3, 2, 2, 1 | 2→3, 1, 2→3, 1 |
| its promise of a place | none | from before the end of the wait to the enqueue: one hold of ranks 2→3 and the retirement of a reply deadline in between |
| direct NR 6 or NR 7 | enqueue at the end | one more hold of rank 1 before the claim. The promise lasts to the enqueue, through the copy to the receiver; both ends are in the sender's own call |
| no place | the thread was lost | one hold of rank 2 to write the wake down, and one try for each scan that finds it, at most 8 in a scan |
| deadline scan | – | one `Option` more to look at for each TCB in its window of 64 |
| x86_64 dispatch while any private copy is between install and answer | the root could stay | the root is loaded |

| Release kernel | text, base | text, now | bss |
|---|---|---|---|
| x86_64 | 1741204 | 1745148 (+3944) | +15860 |
| AArch64 | 1199921 | 1202757 (+2836) | +15104 |
| RISC-V | 964389 | 965537 (+1148) | +14758 |

Stack (`results/sizes/`): the deadline scan's frame grows by 448 bytes, to at most 1936, on all three ports. `init_state_into`, which runs once at boot, grows by 16384 bytes on AArch64 and RISC-V for the new TCB field.
Output times of the parked rows are in `results/cost.txt`; the ports are emulated, so nothing is said about hardware.

## Limits

1. A receiver that is told to receive again can find that another receiver took the message.
2. An owed wake waits for a trap on some CPU, and for its window of 64 TCBs. It is bounded by progress and not by time.
3. A direct NR 7 can still be refused last if its caller's CPU goes offline within the call. Its slots are gone then, as before.
4. V1 covers private copies only. NR 3 over an existing page has the same interval; a running thread's own reads end with its own invalidation. Recorded, not repaired.
5. 32 retired address spaces, as before: VM-REAP2, separate and next. A zero count of reclaimed objects in a grant's log does not show that all frame returns have ceased.
6. Two witnesses in the repository do not compile, on the base either: `sched-lock1` (three casts of `TaskPriority`) and `sched-time` (`R_EP` as 32 bits; `base/sched-time-builds.patch` is enough). CI builds neither.
7. The log ring can lose a line when a CPU is held up while it writes one. It says so, and a grader then refuses the boot. Seen once in this pass.
