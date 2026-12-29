<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Attempts

Nothing was run again until it passed. Each failure has a cause and a change, or a proof that the run was invalid.

## Order

The route inventory, the failure table and the base reproductions were pushed at 15:03:15 UTC (`2e39ec9`), before any production code was drafted.

## Development (not qualification)

| Attempt | Outcome | Cause and change |
|---|---|---|
| live witness, AArch64, boot 1 (`dev/aarch64-1-hung/`) | init killed by `PAGE_FAULT_UNHANDLED … access=Read` | **a defect of the base**, not of this pass: a sibling read a page while another CPU was replacing it. Repaired as prerequisite 1 |
| live witness, x86_64 and RISC-V, boot 1; AArch64, boot 2 | pass | – |
| RISC-V core smoke for the new image | refused: unknown workload | the census declares the workload now |
| x86_64 `reply-timeout` | "forbidden marker present: FATAL" | the script searches for the bare word and finds `IPC_DIRECT_PRODUCTION_ACK_FATAL` with six counts of zero. The base fails the same way (`dev/rt-base/`). `tools/rt-x86.sh` is the script with exactly that all-zero line left out; the candidate passes with it (`dev/rt-exact/`). The repository's script is not changed |
| `displace1`, three ports | delivered 16 of 16, but "kernel IPC wakes of R1: 0" | **mine**: the wake through a promised place did not log `SCHED_WAKE_ENQUEUE`. It does now; again 16 of 16 on x86_64 and AArch64 (`dev/displace1-*`) |
| `server-dies`, AArch64, run 1 | rc=1, message lost | **invalid, my mistake**: I started another batch in the same worktree, which moved HEAD at 16:42:33 while this ran (16:41 to 16:44), and the script checks HEAD. Its log holds the complete death chain. Run 2, on the next commit, passes. The message was lost because the script empties its log directory |
| CI on `9cd0ab22` | six tests fail in each profile, `core-qemu-smoke` not used | **mine**: five guards take files not called `tests.rs` for production code; one reads the RISC-V fence call literally and I had re-indented it. Files renamed, arms put back in `b623e0f0` |
| `settle`, RISC-V | cut off after 900 s in its second of three full rounds | my limit. A qualified run of IPC-SEAL2 has the same times and needs 1027 s and more. The limit is 1800 s now; the step is part of the qualification |
| two builds of hosted tests | killed | too little memory: too many builds at once |

## Development logs that I lost

At 16:58 UTC I deleted development outputs whose copy had just failed: a target name was already a file, and my command went on. Gone are the
raw logs of the first `vm-shared2` (x86_64, RISC-V), `reply-timeout` (three ports), `displace1` (three ports), `settle` (three ports) and `server-dies` runs. What had been
printed before is in `dev/excerpts.txt`, with its times, and is all there is for them. The failure of `displace1` was reproduced on the same commit
(`dev/displace1-aarch64-2fae1357/`), the one of `reply-timeout` on the base. No qualification result rests on a lost log: all of these run again there.

## Trials of the negative controls

| Trial | Outcome | Cause and change |
|---|---|---|
| 1, sixteen controls | thirteen fail as intended | `unanswered_ignored`: the test kept every later request unanswered, which hid the control. There are cases now with exactly one silent request. `record_not_asked`: failed by an assertion of the kernel, and its second test is protected by the claim as well. The patch takes that assertion out, the second test is no longer named. `completed_without_the_deadline`: nothing looked at the deadline after the delivery. A test does now |
| 2, those three | the third still passes | my assertion was in a test whose caller has a deadline token, not the field. Moved to the timed receive |
| 3, that one | fails as intended | – |

## Interruption

The machine was restarted between about 17:05 and 19:32 UTC. Builds and scratch output in memory were lost; branches, tools and evidence were on disk. A
second base run of `tools/rt-x86.sh` and a RISC-V `settle` of the candidate were cut off by it; neither is counted. No qualification had begun.

## Qualification

| Run | Outcome | Cause |
|---|---|---|
| 1, `b623e0fb`, 19:40 to 20:47 UTC | **failed**, 127 checks hold, 4 do not (`results/first-verdict/`) | settlement boot: x86_64 out of memory while grading; RISC-V, my time limit. `PREDECLARATION-2.md` |
| a replay of the x86_64 smoke | false failures | out of memory again; not counted |
| 2, those two boots, 20:51 to 21:38 | both pass; `result=ok`, **withdrawn** (`results/second-verdict/`) | my change moved a line, and the RISC-V census failed 659 times without an exit code. My verdict tool looked only at exit codes. `PREDECLARATION-3.md` |
| 3, `551b337d`: the smoke on the three archived boots, census replay, CI | **passes**, 138 checks (`results/verdict.txt`) | – |

A commit of the record failed once because the disk was full, and by the same command `core-qemu-smoke` was started a second time on `551b337d` (run 52621821582). It is not evidence for the delivery.
