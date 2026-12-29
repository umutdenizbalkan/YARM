<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Attempts

Nothing here was rerun until it passed. Each failure has a cause and a change.

## Development (not qualification)

| Attempt | Outcome | Cause and change |
|---|---|---|
| new hosted tests on the base's kernel (`baseline/hosted/`) | 27 of 31 pass | three failures are F1. The fourth is my test: it counted free frames, but the hosted allocator runs out of entries for owners first, and its way to use up objects took none |
| the same four on the repair (`dev/hosted/cand-h1.txt`) | three pass; the fourth fails as before | my test, as above. Frames are now counted by taking them, and the object table is filled with entries that need no frame |
| build with that change | does not compile | two missing imports |
| the fourth again (`dev/hosted/cand-h3.txt`) | passes | – |
| order of work | the repair was drafted in an uncommitted tree before `DISPOSITION.md` was published | recorded there and in the report |
| three old logs under the new delivery rules (`baseline/park-old/`) | refused | intended: 12 of 20 requests reached the child, one the parent, seven nobody. My first grader also refused their completions, because it read the last `result=` of a line; it reads the first now |
| full-endpoint witness, boots 1 (`dev/park-1/`) | x86_64 and AArch64 pass; RISC-V did not boot | its core smoke refuses a kernel and an initramfs that disagree on `vm-shared2-witness`. The kernel half has its own name for this witness now, `ipc-park-pages-witness` |
| boot 2, RISC-V (`dev/park-2/`) | pass | – |
| `yarm` suite 1 on `548c91f1` | two source guards fail | right in both cases. (1) Replies in one attempt are counted: the first answer uses the retrying form now, and only the refused second one is a single attempt; "not now" no longer counts as a refusal. (2) The witness feature may be named once: the guard now knows the alias, in the kernel's manifest and in this one script only. The new grader's self-test joined the suite |
| CI on `548c91f1` | the `yarm` jobs fail for the same two guards; `core-qemu-smoke` passes | not used. 7527 of 7529 in each profile |
| `yarm` suite 1 | stopped by me before its end | the tree had changed under it, and CI had the same result |
| full-endpoint witness, AArch64, with the changed replies (`dev/park-3/`) | pass | – |

## Trials of the negative controls

| Trial | Outcome | Cause and change |
|---|---|---|
| 1, eight controls (`dev/control-trials/trial-1.txt`) | seven fail as intended; `second_invalidation_ignored` **passes** | my control: a refused invalidation after the install is an outcome of its own, not `Committed`. The patch names it now |
| 2, that control | fails, but does not count | I wrote the patches again in the same tree while it was being built |
| 3, that control and the five of VM-COPYOUT2 | all fail as intended | – |
