<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# What did not go right

| | What | Cause | What was done |
|---|---|---|---|
| before | CI on `6c78b0c9` and `1c0c5730`: one test in each `yarm` profile | `tests/vm_shared2_witness_grader.rs` pinned "3 logs"; the grader has six now. My local suite ran the library tests only | pin changed (`25fd5783`); all 46 integration tests run locally |
| before | a control (`reply_leaves_the_call_open`) did not fail its second test | the test accepted an empty list of winners | the test asks for exactly one, `Reply` (`1c0c5730`); the control fails it now |
| before | two guards | `No space left on device`: they built on the nearly full disk | the same guards again with the build in memory: both pass |
| before | `scheduling_contract` aborted in my own loop | too little stack: I had not set `RUST_MIN_STACK` | set, 31 of 31 pass; CI too |
| 1 | AArch64 `vm-shared2` | the log ring lost one line and says so | `PREDECLARATION-2.md`; the repeat passes, no record lost |
| 2 | `sched-lock1`, three ports | the witness does not compile, on the base either | `PREDECLARATION-3.md`: withdrawn, reported |
| 3 | `sched-time`, three ports | init's part does not compile, a file with no change since the base | `PREDECLARATION-4.md`: run with a one-line patch to the witness |
| 4 | `direct_reply_txn` in my runner | one process-wide store, two test threads. Under one load: base 75 of 200 runs fail, candidate 71 of 200; one thread 0 of 200 | `PREDECLARATION-4.md`: one thread, 24 and 30 pass |
| 5 | x86_64 live control in my verdict | I had written `ready=1` into the pattern; the boot says 0 | the pattern, not the control. The control fails as declared |
| 6 | x86_64 `settle`: no line list, one process killed | my line collector took 5 GB | `PREDECLARATION-5.md`: collector repaired, step repeated |

The clock times written into `PREDECLARATION-2` to `-5` were estimates and up to eleven minutes late. They were corrected afterwards to the times of their commits; nothing else in them changed.

No kernel change was made after the candidate was declared.
