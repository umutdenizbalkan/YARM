<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Results

Candidate `a7a26d98ec8e39dcdd391d15d75476c0d3deb749`, one attempt, 23 minutes 50 seconds (10:06:10 to 10:30:00 UTC, 2026-12-29).
`results/verdict.txt`: 93 checks, **failures=0**.

CI on the candidate: `compatibility-gates` 52496590319, 22 of 22 jobs, `yarm` 7530 of 7530 in each of two profiles (3 ignored, as on the
base); `core-qemu-smoke` 52496777683, 6 of 6 jobs (`results/ci/`). Locally: ten of ten guards; user-rt 176, fs 666 (one
ignored, as on the base), driver 103, ipc-abi 229, all passed. Every boot of `PREDECLARATION.md` passes.

## F1: a receive kept a message for a reason that was not its own

| Case | Base | Candidate | Proof |
|---|---|---|---|
| link table full, shared page | first call 255, kept, next sender asleep; second call 255, consumed: 4 of 4 | first call consumes, the sender goes on | hosted, table filled by 4096 real grants. Reachable by programs in production by capacity (2048 links, 512 slots each: five receivers); not run live |
| another thread made the page private meanwhile, table full | kept: 12 of 12 | consumed | hosted schedule |
| another receiver took A, B is first now, the page is a sibling's | B kept: 6 of 48 cases, all with a sibling's page and a grant | B judged by itself | hosted schedule |
| this call's own page took the slot | kept | kept, whichever message is first | hosted, one and two pages, grant and CALL |
| immediate retry of that, still no slot | consumed (writable page, full table) | the same | hosted; stated in the ABI text |
| one free slot, page still shared | kept each time | the same | hosted |
| notification count at its limit | not run | not run | excluded by the size of the tables |

## T1: the waiting CALL

Old logs: 8 queued and 12 waiting calls on each port, 12 completions, 12 resumptions; 12 requests at the child, one at the parent, **seven
nowhere**. The old proof of waiting and waking stands; the claim that each request arrives did not have one.

Now, on each port: 8 queued and 12 waiting, 12 completions and 12 resumptions paired by send generation, 20 requests in order at the
child, 8 of them after the last call had returned, each with the kernel's record and capability; 20 answers, 20 refusals of a second
use; the endpoint empty before and after the replies. Request 12 waited for room and arrived in two copy-on-write pages. The grader
refuses 19 edits of each port's log.

## T2: failure boundaries

- *Objects*: exhausted with frames and slots to spare, at the first and at a later page. What is missing is measured, not read from the error.
- *Invalidation after the install refused*: 7, message kept, page private and writable, old frame held for good; the next receive delivers at once
  while the other CPU is still silent. Safe for memory: the old frame is never used again. Until that CPU handles the request it may
  still read old bytes there. This is reasoned from source; a hosted test has no translation buffer.
- *Fork during the output*: 504 schedules, every byte cut of 110 and 70 for NR 2 in two layouts and samples for the rest. In each one the
  clone was seen waiting for the writer's lock. A fork made to run afterwards is refused by the test in all 504, with correct bytes.

## Controls

78 of 78 pass unpatched. Each of 13 controls fails its named tests by the named assertion (`results/controls/`).

## Cost

| | Base → candidate |
|---|---|
| locks, waits, rounds, allocations, invalidations, copies | unchanged; the hold covers the same steps |
| text, x86_64 / AArch64 / RISC-V | +64 / 0 / −114 bytes |
| data | 0 / 0 / 0 |
| BSS | 0 / 0 / +599 bytes, and +152 in the sum of static symbols on RISC-V: the linker groups existing variables differently. No static variable was added |
| stack of the hold (`Next::settle`) | 1144 / 1136 / 1168 → 1144 / 1136 / 1184 |

Sizes were taken on `548c91f1`, whose kernel sources equal the candidate's. No time was measured, and nothing is claimed about latency.

## Not shown

- The full link table was not produced in a live boot, and neither was any schedule of F1.
- The full-endpoint witness runs one CPU, and its receiver never sleeps. A receiver that parks is VM-COPYOUT3.
- The refusal of a second reply is seen as an error other than "not now"; its number is not checked.
