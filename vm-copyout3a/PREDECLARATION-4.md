<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# One test module in the wrong mode, and a second witness that does not build

Written at 06:58 UTC, before the two runs below.

**1. `direct_reply_txn` failed one of 30 tests** (`a_full_queue_nr7_…`, `WaiterLost`) in my hosted runner, and nothing else in it failed. Kept in `results/failed/direct-reply/`. The module uses one process-wide store,
`ipcreply_direct_ack::STORE`, and its tests reset it. CI runs each test in a process of its own; my runner used two threads. Measured under one and the same load, failed runs of the module with
two threads: **base 75 of 200, candidate 71 of 200**; with one thread 0 of 100 each; the base with four threads 40 of 40 (`parallel.txt`). The mode was wrong, not the kernel. The module was new in my runner.

*Again:* `direct_request_txn` and `direct_reply_txn` on the candidate, one thread each, a new tree. **Expected 24 and 30 pass.** The other four modules passed as declared and are not repeated.

**2. `sched-time` does not build either**, on any port: `R_EP` is an `AtomicU32` and holds a `u64` capability, in `init/service.rs`, a file this pass has not touched. The error is in the base's
text, word for word. So, by `PREDECLARATION-3.md`, the step as it stands says nothing about this change.

*Instead:* the same step with `base/sched-time-builds.patch`: that one static becomes `AtomicU64`. It is in init's witness code only, no kernel file, no grader. **Expected:** exit 0 and `result=ok` on each port. It is evidence about the candidate's
kernel with a patched test program, and is reported so. If a port fails, the base with the same patch runs on that port: a failure of the same rule there means "not available"; any other leaves dev at the base.
The repository is not repaired: both witnesses are reported.

**3. An expectation of mine was written wrongly.** `verdict.py` looked for `ready=1 sent=0` in the x86_64 live control. The boot says `ready=0 sent=0`: the send is refused, so the sleeper is never woken and never reports. The declared condition, "must fail
the row `full`, by rule PARK", holds: `VS2_PARK_CASE label=full … sent=0 … ok=0`, `rules_failed=DONE,PARK`, and the eight other rows pass. The pattern now asks for `sent=0 … ok=0` in that row and for eight good rows.
