<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Predeclaration

Pushed before any qualification run. **Candidate `25fd5783b38cf88cbdd3b10d44f85121095e696f`** on `wip/vm-copyout3a`, base `6b5a106f5cfd59df20f2b50ce96b21fba461d83c`.
Runner: `tools/run_all.sh CANDIDATE QROOT`. Verdict: `tools/verdict.py QROOT/out CANDIDATE`, which holds the exact expectations.

**Scope.** Every route that queues a message, the direct routes, the run-queue placement, the deadline scan and, on x86_64, the return to a resident root change. So every
boot of these owners runs on each port it exists for, in new trees and new build directories.

**Time.** Last time's critical path was RISC-V: 2817 s of settlement boot after 2100 s of others. The settlement now has a lane of its own, so 50 to 75 minutes. Bound: 130
minutes; a step that is not finished then has failed.

**Memory.** A settlement boot starts only with 9 GB free, x86_64 and AArch64 one after the other. Processes killed for memory are counted for each step; one fails the verdict.

## Bindings

Every step starts from `git status` clean at the candidate, checked again at the end. For the VM-SHARED2, parked and settlement boots the kernel, the image with its symbols
and the initramfs are hashed after the boot. The names and hashes must be the ones in the boot's own `ARTIFACT_BINDING` line: `kernel_boot.elf` and `kernel_boot.debug.elf`,
`yarm-aarch64.bin` and `.elf`, `yarm-riscv64.bin` and `.elf`. A name that is missing fails, a hash that differs fails.

## Expected

| Check | Expected |
|---|---|
| CI `compatibility-gates` and `core-qemu-smoke` on the candidate | every job passes; the `yarm` suite in two profiles |
| guards run locally | eleven of eleven |
| suites `yarm-user-rt`, `yarm-ipc-abi`, `yarm-fs-servers`, `yarm-driver-servers`, `yarm-control-plane-servers` | selected = passed |
| hosted, unpatched | `recv_copyout_tests` 92 (19 of them new), `cow_order_tests` 15, `cow_lifetime_tests` 11, `clock_copyout_tests` 22, `direct_request_txn` 24, `direct_reply_txn` 30 |
| x86_64 core smoke, one CPU; optional-FS smoke, strict, x86_64 and AArch64 | pass (AI_AGENT_RULES §13) |
| **parked witness, strict, two CPUs, each port** | nine rows, as below |
| VM-SHARED2, strict, two CPUs on each port, three on x86_64 | L1 to L9, TEARDOWN, CLOCK, ORDER, RECV pass; direct seal and D2 check `ok` |
| full endpoint, queued capability, competing receiver, reply deadline, server death, scheduler records (SCHED-LOCK1), NR 6 settlement, each port | pass |
| lease, x86_64; D2 settlement, RISC-V; `ring-quiet`, each port; storage transport, x86_64 | pass |

**Exit codes are not enough.** `scripts/qemu-riscv64-core-smoke.sh` can print failures and exit 0. For every step but a live control, `tools/lines.py` collects each `[fail]`, `[error]`, STOP-SHIP and
blocker line of every output. A line passes only if the accepted run of VM-COPYOUT3 printed the same for the same step (`tools/known-lines.tsv`, made from its archive, 47 lines).
The three main boots of each port must also have a clean direct-route registration, and on RISC-V a workload census with result `ok` and 0 failures.
`tools/refusal_proof.py` shows that this refuses the withdrawn case (inner smoke exit 0, 659 census failures, made again with the scripts of `b623e0fb` on its archived boot),
with and without its printed lines, and a missing or different kernel, debug image or initramfs on each port. Output: `base/refusal-proof.txt`.

`known-lines.tsv` has no entry for `sched-lock1`: it was not run then. If it prints a failure line, the verdict fails and the line is looked at.

**Parked witness**, read twice, by the repository's grader and by `verdict.py`. The eight rows of VM-COPYOUT3 as before. The ninth, `full`: an NR 2 sleeps, its process has
no free capability slot, init sends a grant. One refusal, `NotReady(CapabilityFull)`, for that wait; the message on the queue; one `SCHED_WAKE` for that thread, endpoint and wait
generation; `WouldBlock` with nothing written; then an ordinary receive gets the grant. The `again` row must have its one matched wake too.

## Negative controls

Hosted, one change each (`controls/`, by `tools/make_controls.py`). One counts only if the named test fails with the assertion in `tools/expected-failures.txt`.

| Control | The defect |
|---|---|
| `wake_by_identity` | Q1: the wake asks for the thread, not for the wait; three tests |
| `wait_ends_without_a_place` | Q2: the wait ends although there is no place; two tests |
| `owed_and_not_paid` | an owed wake is written down and never paid; two tests |
| `delivery_passes_the_queue` | a later message is delivered past the queued one |
| `reply_leaves_the_call_open` | an accepted reply does not settle the call; two tests |
| `direct_place_last` | direct NR 7 finds the queue full after its slots are gone; two tests |
| `promise_not_used` | the final enqueue wants room beside its own promise; two tests |
| `report_wakes_by_number` | the revoke report wakes by TID, without an answer |
| `ended_thread_is_queued` | a promised place is used for a thread that has ended |
| `copy_under_way_not_counted` | V1 |
| `inferred_claim`, `claim_not_returned`, `no_wake_on_give_back`, `deadline_takes_a_claimed_receive`, `shared_page_refused`, `not_ready_is_an_error`, `resident_root_trusted` | those of VM-COPYOUT3 whose mechanism this pass touches |

Live: `not_ready_is_an_error` on x86_64 must fail the row `full`; `inferred_claim` on RISC-V must fail the row `again`. Both by rule PARK.

All seventeen have been tried once before this declaration (`results/pilot/`); they run again on the candidate.

## Carried

Nothing is carried as a result. Not repeated, and not claimed for this candidate: the other nine hosted controls of VM-COPYOUT3 (the output's own hold, slot rule, park capture and so on;
`src/kernel/boot/parked_delivery.rs` differs from that candidate by one comment and one test-only hook). Their positive tests are among the 92.

## Hosted only

Every race: a deadline, an exit, a replaced endpoint or a second sender against the wake; a full level or a full CPU; the place that is taken after its release; the owed wake; NR 6 and NR 7 whose receiver
appears; the settled reply; the revoke report. V1 is a model of translation state, not a live read. Live is one CPU-0 sender and one sleeper at a time.

## Stop rules

A failed step, control or line leaves dev at the base. A failed run is kept. It is repeated only with a written cause and a new declaration. dev moves only by a normal fast-forward from
`6b5a106f`, after CI on the candidate and on the delivery.
