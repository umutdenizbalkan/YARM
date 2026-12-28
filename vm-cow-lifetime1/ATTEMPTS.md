<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Attempts

Nothing here was rerun until it passed. Each failure has a cause and a change.

## Development (incremental builds; not qualification)

| Attempt | Outcome | Cause and change |
|---|---|---|
| first hosted build | not finished | my 118 s limit on a cold build; rebuilt in the background |
| lifetime tests 1, base and candidate | hang | the ownership check of the test took the capability lock while it held it. It now collects first |
| lifetime tests 2 | candidate 5 of 9 fail, `StillScheduled` | the test's helper did not take the child off its queue. It uses the scheduler's own withdrawal now |
| lifetime tests 3, base | hangs | a failed assertion left the stopped copy waiting. It is released on every way out, and each schedule is a case of its own |
| new test with real threads, first form | round 5 fails | a copy could begin before the failing fork had cloned, and the page is copied only once. The writer waits for that clone |
| lifetime tests 4, candidate | 6 of 72 cases fail (`Bare`, `Undone`) | the expectation was wrong: an unmap does not free a frame that has no object, on the base either. The case expects the allocation to remain |
| `yarm` suite 1 (`dev/suite1`) | 4 fail | three guards that quote source and one list of pause steps: (1) the rollback guard named the old inverse; (2) a list of files that may use the scheduler's withdrawal; (3) `mem::replace` is forbidden outside one module, also in tests; (4) the new pause `Observed` before the bytes are read |
| all `boot::` tests in one process | 29 fail | invalid: these tests share global state and the repository runs each in a process of its own. Suite 1 and 2 pass every one of them |
| `yarm` suite 2 (`dev/suite2`) | 7498 of 7498 | – |
| boots, two CPUs, each port (`dev/live-*`) | pass | on the working tree that became the candidate |
| boot, three CPUs, first | refused, no boot | I committed between build and boot, so the images no longer matched the source. The runner is right to refuse. Rebuilt: pass (`dev/live-x86_64-smp3`) |
| base with only the new tests, final form (`baseline/`) | 9 of 96 fail, as intended | the seven of the lifetimes, the renamed listing test, and the sentence of the ABI |

## Trials of the negative controls

All fifteen hosted controls (`dev/controls-*`) failed the assertion they were written for (`dev/controls-verdict.txt`).
A first reading, before the last one had finished, reported that one as missing.

## Qualification

| Attempt | Outcome |
|---|---|
| 1, candidate `548cb066`, 21:08:56 to 21:20:46 UTC | every step and every control as expected; `results/verdict.txt`: failures=0 |

During the run I counted the invalidations in a three-CPU boot that had not finished (76), and compared them with the
archived boot (386). The finished log has 362. This was a reading error; nothing was run again.

## Afterwards

| Attempt | Outcome | Cause and change |
|---|---|---|
| sizes 1 | stopped by me | I took a worktree for a clean copy of the base. It was at `main` with a modified linker script. I moved it to the base commit, saw the modification, and put it back to its commit with the modification intact |
| sizes 2 | **invalid** | the base's AArch64 and RISC-V builds took under a second: cargo took a reused build directory for fresh, and the kernels were those of one pass earlier. They showed a growth of 512 bytes that does not exist. `tools/sizes.sh` now refuses an existing directory |
| sizes 3 | `results/sizes.txt` | – |

The qualification is not affected by that: its lanes build in new directories, and the core smokes compare the images with the source.
