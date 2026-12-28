<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Attempts

Nothing here was rerun until it passed. Each failure has a cause and a change.

## Development (incremental builds; not qualification)

| Attempt | Outcome | Cause and change |
|---|---|---|
| ten regressions on the base | **6 fail**, as intended | the defect (`baseline/`) |
| `yarm` suite, first draft | 2 of 7439 fail | a guard that counts the collectors of Notification references (now one shared owner, not two); a guard that took the new test file for production code. The test's one `create_notification` call moved to `boot/tests.rs`; the guard is unchanged |
| new tests, first run | 2 fail | mistakes in the tests: a hosted thread without its process id; a child still queued when it was reaped |
| `yarm` suite and guards at `63b0db7` | 7451 of 7451, eight of eight | – |
| x86_64 `live-x1` | pass | – |
| AArch64 and RISC-V, first start | **invalid** | the wrapper script was edited while it ran |
| RISC-V `live-riscv642` | pass | – |
| AArch64 `live-aarch642` | **L6 fails**; TEARDOWN passes | two races of the VM-SHARED2 witness itself. A hold counted an object whose creation began just before it, and a clock reading was refused after a fork (FINDINGS 5). The hold now waits for one that begins inside; the reading is taken again |
| `live-*3` on all ports | pass | on x86_64 one reading was still refused eight times in a row: the CPU used its old translation. The retry now outlasts the shootdown |
| `live-aarch644`, `live-riscv644`, `live-x86_645` | pass, no refused reading left | – |
| x86_64 `invalid-x86_64-shared-target` | **invalid** | it shared a build directory with the live control's tree, and cargo reused the control's kernel. It failed exactly as the control does. Every qualification tree has its own directory |

## Trials of the negative controls (at `63b0db7` hosted, `72ffc73` live)

All ten hosted controls and the live one failed the assertion they were written for (`dev/control-trials/`). In the live
one L8 failed as well: it now runs under pressure, and its dead client's objects leaked.

## Qualification

| Attempt | Outcome |
|---|---|
| 1, 2026-12-28 10:56 to 11:09 UTC, candidate `2c2f24e3` | every expectation held; no step was repeated |
