<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Attempts

Nothing here was rerun until it passed. Each failure has a cause and a change.

## Development (incremental builds; not qualification)

| Attempt | Outcome | Cause and change |
|---|---|---|
| the new tests on the base | **18 of 20 fail**, as intended | `baseline/` |
| `no_clone_ever_holds_half_an_answer`, first form | sometimes `WouldBlock` | the test's cloner shared the page again inside every one of the 16 copies, which the documented limit allows. Each clone now waits for a call to end; refusals are counted. Eight of eight repeats pass |
| `yarm` suite 1 | 6 fail | guards that quote source of the function that was split. They now read the new function; the rules are the same and one was added (an overtaken copy is given back) |
| `yarm` suite 2 | 1 fails | the witness grader's test still had old fixtures for two ports. Regenerated from the boots below |
| x86_64 boot 1 | L1 to L9 pass, runner says fail | the tree held the grader of before CLOCK. The new grader passes the same log (`dev/x86_64-1/regrade.txt`) |
| RISC-V boot 1 | pass | – |
| AArch64 boot 1 | all witness rules pass, **core smoke fails** | the wrapper allows L7's injected failure by an exact line, and the kernel cuts a long log line. Init holds more than 99 capabilities by then, so the line lost its last letter. The pattern allows the last word to be cut |
| AArch64 boot 2 | pass | – |
| `yarm` suite 3, at the candidate | 7472 of 7472 pass, eight of eight guards | – |

## Trials of the negative controls (`92ea77dd` live, `7eb3582a` hosted)

All eleven hosted and three live controls failed the assertion they were written for (`dev/control-trials/`).
`old_refusal` and `shared_frame` also fail DONE live, because the cell itself notices.
A first hosted trial was started before all patches were written, stopped, and its output removed.

## Qualification

| Attempt | Outcome |
|---|---|
| 1, 2026-12-28 15:55 to 16:11 UTC, candidate `6517c59c` | every expectation held; no step was repeated |
