<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Results

Candidate `6517c59c220273bd27159fd4c89fba4251950716`, one attempt, 15 minutes 44 seconds
(15:55:32 to 16:11:16 UTC, 2026-12-28). `results/verdict.txt`: **failures=0**. Raw logs: `live/`, `controls-results/`.

CI on the candidate: `compatibility-gates` 52330993757, all 22 jobs pass, `yarm` 7472 of 7472 in each of two profiles,
control-plane 293 of 293; `core-qemu-smoke` 52330991592, all 6 jobs pass (`results/ci/`).
Locally: nine of nine guards; user-rt 176, fs 666 (one ignored, as on the base), driver 103, ipc-abi 229, all passed.

## NR 18, every call on its only attempt

`before` and `after`: the two pages, writable / marked copy-on-write. Times are the kernel's, from the first judgement to
the result, with trace lines being printed on a serial port in between: they show the order, not the cost.

### x86_64

| Caller | Address | Fork | Before | After | Result | Kernel time, µs |
|---|---|---|---|---|---|---|
| init, CPU 0 | `0x3a680040` | over | 0/1, 0/1 | 1/0, 0/1 | ok | 2930 |
| init, CPU 0 | `0x3a680ff8` | over | 1/0, 0/1 | 1/0, 1/0 | ok | 356 |
| child 10027, CPU 0 | `0x3a680080` | over | 0/1, 0/1 | 1/0, 0/1 | ok | 6648 |
| sibling, CPU 1 | `0x3a680ff8` | held, `BeforeClone` | 1/0, 1/0 | 1/0, 1/0 | ok | 42 |
| child 10028, CPU 0 | `0x3a680080` | over | 0/1, 0/1 | 1/0, 0/1 | ok | 773 |
| sibling, CPU 1 | `0x3a680ff8` | held, `Protected` | 0/1, 0/1 | 1/0, 1/0 | ok | 21397 |
| child 10029, CPU 0 | `0x3a680080` | over | 0/1, 0/1 | 1/0, 0/1 | ok | 528 |

Children read: alone fork: before, first fork: answer, during fork: before. Refused in the whole boot: 0.
Ordinary readings elsewhere that met a copy-on-write page: 6 copies, task 10011 6; outcomes committed 13 (all copies).

### aarch64

| Caller | Address | Fork | Before | After | Result | Kernel time, µs |
|---|---|---|---|---|---|---|
| init, CPU 0 | `0x3a680040` | over | 0/1, 0/1 | 1/0, 0/1 | ok | 1177 |
| init, CPU 0 | `0x3a680ff8` | over | 1/0, 0/1 | 1/0, 1/0 | ok | 617 |
| child 10027, CPU 0 | `0x3a680080` | over | 0/1, 0/1 | 1/0, 0/1 | ok | 916 |
| sibling, CPU 1 | `0x3a680ff8` | held, `BeforeClone` | 1/0, 1/0 | 1/0, 1/0 | ok | 56 |
| child 10028, CPU 0 | `0x3a680080` | over | 0/1, 0/1 | 1/0, 0/1 | ok | 3106 |
| sibling, CPU 1 | `0x3a680ff8` | held, `Protected` | 0/1, 0/1 | 1/0, 1/0 | ok | 1307 |
| child 10029, CPU 0 | `0x3a680080` | over | 0/1, 0/1 | 1/0, 0/1 | ok | 729 |

Children read: alone fork: before, first fork: answer, during fork: before. Refused in the whole boot: 0.
Ordinary readings elsewhere that met a copy-on-write page: 2 copies, task 10011 2; outcomes committed 9 (all copies).

### riscv64

| Caller | Address | Fork | Before | After | Result | Kernel time, µs |
|---|---|---|---|---|---|---|
| init, CPU 0 | `0x3a680040` | over | 0/1, 0/1 | 1/0, 0/1 | ok | 1287 |
| init, CPU 0 | `0x3a680ff8` | over | 1/0, 0/1 | 1/0, 1/0 | ok | 1132 |
| child 10027, CPU 0 | `0x3a680080` | over | 0/1, 0/1 | 1/0, 0/1 | ok | 3264 |
| sibling, CPU 1 | `0x3a680ff8` | held, `BeforeClone` | 1/0, 1/0 | 1/0, 1/0 | ok | 28 |
| child 10028, CPU 0 | `0x3a680080` | over | 0/1, 0/1 | 1/0, 0/1 | ok | 1224 |
| sibling, CPU 1 | `0x3a680ff8` | held, `Protected` | 0/1, 0/1 | 1/0, 1/0 | ok | 11431 |
| child 10029, CPU 0 | `0x3a680080` | over | 0/1, 0/1 | 1/0, 0/1 | ok | 1453 |

Children read: alone fork: before, first fork: answer, during fork: before. Refused in the whole boot: 0.
Ordinary readings elsewhere that met a copy-on-write page: 3 copies, task 10011 3; outcomes committed 10 (all copies).

In `BeforeClone` the write finishes before the snapshot and the child inherits the answer. In `Protected` the snapshot
exists and the child keeps the bytes from before. In both the sibling ran on CPU 1 while the fork was held on CPU 0.

## Controls

| Control | Where | Caught by |
|---|---|---|
| `old_refusal` | live, x86_64 | CLOCK: `a clock call was refused: VS2_CLOCK_REFUSED tid=1 cpu=0 err=PageFault` |
| `shared_frame` | live, x86_64 | CLOCK: `view=answer, not before: USER_LOG tid=1 msg=VS2_CLOCK_CASE label=during child=10029 ready=1 kept=128 still=1 view=answer child_kept=-1/-1 reaped=1 ok=` |
| `asked_twice` | live, x86_64 | CLOCK: `one attempt each and in order, not [('1', '0x3a680040'), ('1', '0x3a680040'), ('1', '0x3a680ff8'), ('1', '0x3a680ff8'), ('10027', '0x3a680080'), ('100` |
| `old_refusal` | hosted | `one_call_into_a_page_a_fork_left_shared_succeeds` |
| `first_page_only` | hosted | `a_refused_call_changes_nothing` |
| `shared_frame` | hosted | `one_call_into_a_page_a_fork_left_shared_succeeds` |
| `two_holds` | hosted | `a_resource_that_runs_out_at_the_second_page_leaves_every_byte` |
| `no_recheck` | hosted | `a_fault_that_was_overtaken_does_not_undo_a_finished_call` |
| `no_stamp` | hosted | `a_copy_older_than_a_second_write_protection_is_not_installed` |
| `no_fence` | hosted | `the_copy_waits_for_the_other_cpus_answer` |
| `overtaken_leak` | hosted | `a_failed_forks_unwind_wins_over_a_copy_in_progress` |
| `early_free` | hosted | `an_unanswered_second_invalidation_fails_the_call_and_keeps_the_old_page` |
| `stale_mark` | hosted | `a_mark_does_not_outlive_its_page` |
| `store_ends_thread` | hosted | `a_store_that_faulted_before_the_copy_is_run_again` |
