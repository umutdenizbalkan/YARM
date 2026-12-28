<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Results

Candidate `ecbe2c36d56281cecae21febedfafaa566bccc14`, one attempt, 15 minutes 27 seconds (17:51:07 to 18:06:34 UTC,
2026-12-28). `results/verdict.txt`: **failures=0**, after one correction to the checker itself (`ATTEMPTS.md`).

CI on the candidate: `compatibility-gates` 52351118261, all 22 jobs pass, `yarm` 7486 of 7486 in each of two profiles (3
ignored, as on the base), control-plane 293 of 293; `core-qemu-smoke` 52351464452, all 6 jobs pass (`results/ci/`).
Locally: nine of nine guards; user-rt 176, fs 666 (one ignored, as on the base), driver 103, ipc-abi 229, all passed.
Smokes: x86_64 core with one CPU; optional filesystems on x86_64 and AArch64; `ring-quiet` on each port; storage on x86_64.

## The new live cases

Init (task 1, CPU 0) forks and is held; the sibling (task 10011, CPU 1) acts inside the hold. Every hold ended because the
event was observed, none by its time bound. In every case the parent lost no store and the child saw none.

| Boot | Asked before the copy | Case | Hold, ms | What happened inside |
|---|---|---|---|---|
| x86_64, 2 CPUs | yes | `store` | 87 | a store fault, committed |
| | | `early` / `late` | 772 / 142 | a whole fork (child 10032 / 10034), then init's fork failed |
| x86_64, 3 CPUs | yes | `store` | 8 | a store fault, committed |
| | | `early` / `late` | 220 / 155 | whole forks (10033 / 10035) |
| | yes, both | `race` | 142 | the sibling's copy in hand for 5 ms; the thread on CPU 2 faulted and committed; the sibling's copy was overtaken; both stores are in the page |
| AArch64, 2 CPUs | not needed | `store` | 20 | a store fault, committed |
| | | `early` / `late` | 75 / 86 | whole forks (10032 / 10034) |
| RISC-V, 2 CPUs | yes | `store` | 29 | a store fault, committed |
| | | `early` / `late` | 214 / 359 | whole forks (10032 / 10034) |

The holds are the witness's own and are absent from a normal build. L1 to L9, TEARDOWN and CLOCK pass in all four boots,
with seven clock calls, each on its only attempt.

## Controls

Live, x86_64:

| Control | CPUs | Result |
|---|---|---|
| `no_fence` | 3 | `label=race lost=1024 child_saw=1024` |
| `undo_shared` | 2 | `label=early` and `late`, `child_saw=64` |
| `forks_in_turn` | 2 | "not inside the hold", early and late |

Hosted: 14 of 14 pass unpatched; each of nine controls fails its named assertion (`controls-results/hosted-controls/`).

## Cost

| | Base | Candidate |
|---|---|---|
| Requests to other CPUs for an ordinary store fault | 1, after the install | the same (`only_a_fault_during_a_fork_asks_before_it_copies`) |
| … while a fork of the same process is unfinished | 1 | 2 |
| Holds of ranks 5 and 6 for a successful fork, x86_64 and RISC-V | n | n + 1, short |
| Kernel state | – | 16 bytes per address space; one byte per CPU on x86_64 |
| Text, x86_64 / AArch64 / RISC-V | 1 633 188 / 1 177 921 / 943 911 | +85 344 / +512 / +2 766 |
| Stack of the fork function, x86_64 / AArch64 / RISC-V | 3800 / 3952 / 2288 | 3848 / 3984 / 2336 |
| Stack of a private copy, same order | 408 / 384 / 416 | 360 / 384 / 432 |

The x86_64 text growth is mostly the compiler's: it is spread over many functions that this pass does not change, while small helpers
disappeared into their callers. Rollback there shows 8392 bytes of stack for 376, because its largest callee (8296)
is now inside it: the chain is 280 bytes shallower.

No time was measured, so "no measurable regression" is not claimed; the emulated boots passed within their usual bounds.
