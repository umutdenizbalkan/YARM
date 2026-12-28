<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# The base, `8354ec96`

`hosted-base-raw.txt.gz` is the whole output of the new tests against the base's own production code. The base has no
such test file, so `tools/baseline_shim.py` adds it with a test-only hook that base code never calls, and drops the one
argument (the CPU) and the one test that name things the repair introduced. No production line differs. Test binary
SHA-256 `89df0a88…77c12`.

20 tests: 2 pass, 18 fail.

| Tests | What the base did |
|---|---|
| 12, first of them `one_call_into_a_page_a_fork_left_shared_succeeds` | `Err(PageFault)` for a page that is the caller's own, writable by its rights, present, and in the copy-on-write set |
| `no_clone_ever_holds_half_an_answer` | "a clone holds half an answer": `left: 74, right: 73`. The helper checked and wrote byte by byte |
| `a_fault_that_was_overtaken_does_not_undo_a_finished_call` | a clock answer was replaced by an older copy of the page |
| `a_mark_does_not_outlive_its_page` | a new read-only page was treated as copy-on-write |
| `a_fork_gets_the_bytes_from_before_the_write_or_all_of_it`, `a_page_that_is_unmapped_or_replaced_is_judged_again`, `a_writable_page_is_written_in_one_step` | no evidence of a defect: they act at the repair's steps, which the base does not reach |
| `a_refused_call_changes_nothing`, `excluded_memory_stays_the_owners_alone` | pass: refusals were right before and stay as they were |

`archived-refusals.txt`: the refused NR 18 in the archived VM-REAP1 boots, counted from the raw logs with
`tools/count_refusals.py`, one per dispatch: three on x86_64, five on AArch64, four in `dev/live-aarch642`, all on CPU 1
between the L5 and L6 markers. RISC-V prints no such line, so nothing can be said about it. The lines do not name an
address. What supports the reason now is that the same cell, asking once, makes private copies for the sibling's
readings at that place (`VS2_CLOCK_COPY … tid=10011`) and no reading fails.
