<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Two boots run again

The first qualification run of `b623e0fbbb0e41eb4949b32d56a8ceb5cb43de26` **failed**: 127 checks held, 4 did not. All 4 come from one step, the NR 6 settlement boot,
on x86_64 and RISC-V. AArch64 passed it. The failed run stays in `results/first-verdict/` and `live/`. The candidate, its images and every check stay as they are.

| | Cause | Proof | Change |
|---|---|---|---|
| x86_64 | the machine ran out of memory while the script graded a finished boot. The kernel killed two of its shells at 20:29:50 UTC; the script then counts a marker as absent | `x86_64-memory-kills.txt`; the boot ended with `VP1_SEAL result=ok` at 20:28:10 (`stop.txt`); every rule of the witness grader but the script's exit code held | finished build trees removed before the boot (9 GB free, was under 5) |
| RISC-V | the time limit in `qualify_arch.sh`, 1800 s, was too short for this boot. I set it from a wrong reading of the earlier run | the qualified run of IPC-SEAL2 was still in its last sweep at guest time 2293 s. This run made the same progress up to line 464 of that run's 486, then was stopped | limit 3000 s |

An exact replay of the x86_64 script on the archived log was tried first. It ran out of memory too and proves nothing about the kernel, except that the markers it
missed are in the log 41569 to 54379 times.

**Run:** `tools/settle_rerun.sh`, once for each of the two ports, in the qualification's own clean trees. Bound: 65 minutes.
**Expected:** rc=0, no process killed for memory, and the settlement checks of `verdict.py` hold with these two outputs in place of the first. Everything else is judged on the first run.
If either fails, there is no third run without a new cause; dev stays at the base.
