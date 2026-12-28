<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Attempts

Nothing here was rerun until it passed. Each failure has a cause and a change.

## Development (incremental builds; not qualification)

| Attempt | Outcome | Cause and change |
|---|---|---|
| hosted suite on the first stage 1 draft | 5 failures | guards that pin ABI numbers and failure-site lists; updated to v17 and nine sites |
| hosted suite on `1b463b2` | 7422 of 7422 | – |
| CI `compatibility-gates` on `34d836c`, `1fb5bbe` | **failed**, one test | `stage163b_fork_reports_failure` pins the text of `fork()`, which the decoder fix had moved into `decode_fork_return`. The local suite had run one commit earlier. The guard now follows the shared decoder (`2d3b524`). |
| x86_64 dev1 to dev5 | witness failed or incomplete | mistakes in the witness itself: relinquishing an endpoint capability is refused; capability slots are not filled in order; the ledger was taken before boot had settled; NR 1 prefixes its opcode; a guard page refuses an adjacent anonymous mapping; one queued message was left behind; the 32-object teardown bound (FINDINGS) |
| x86_64 dev6; AArch64 dev1; RISC-V dev1 | L1 to L9 pass | AArch64's and RISC-V's core smokes still failed: refused probes and the intended fault were not declared to them |
| strict1 on all ports | pass, core smokes and RISC-V census included | – |
| CI on `0991e0f` | `compatibility-gates` and `core-qemu-smoke` pass | superseded by later commits; not counted |

## Trials of the negative controls (at `0991e0f`)

They are why the candidate changed again.

| Control | Found | Change |
|---|---|---|
| `early_check` (hosted) | **passed every test** | a second hook looks at the moment the checking section is left; new test `the_child_exists_when_the_section_that_checked_is_left` |
| `unacked_release` (hosted) | **passed every test** | the control removed a redundant second protection. The one that matters is the hold NR 4 keeps on an unacknowledged page; the control now removes that |
| `child_maps` (live) | failed nine rules, **not L2** | L2 now requires the child's own probe and the kernel's view of the child |
| `child_maps`, `run_head` (live) | the run did not end | a child that survives L9's touch now says so and exits |
| `write_protect` (live) | stopped by hand: the ring page diverged too, so nothing could report | the control spares the one-page ring |
| `no_queue_check`, `bare_cap`, `child_cap`, `run_head`, `decode` (live) | caught by the intended rule | – |

A second trial, at the candidate's own commit, ran the clean image and the changed controls. All passed
(`dev/control-trials/second.txt`).

## Qualification

| Attempt | Outcome |
|---|---|
| 1, 2026-12-28 06:48 to 07:15 UTC | every expectation held; no step was repeated |
