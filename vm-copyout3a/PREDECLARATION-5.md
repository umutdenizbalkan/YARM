<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# My own collector ran out of memory

Written at 07:17 UTC, before the repeat.

`settle` on x86_64 ended with exit 0 and `result=ok`. Then my `tools/lines.py`, which reads what the step printed, loaded its logs whole, took 5 GB and was killed at 06:55:24 (pid 31486, `python3`; the only
kill of the day in `results/failed/x86_64-settle/kills.txt`). Two builds of mine were in memory at the time. So the step has no list of printed failure lines, and it counts one process killed for memory. By
`PREDECLARATION.md` that fails the verdict. The boot is not at fault, and the rule stays.

**Changed:** `lines.py` reads line by line. On seven finished steps of three ports its output is the same as before, byte for byte, with 13 MB.
**Again:** `settle` on x86_64, the whole step, the same candidate, a new tree, by `tools/qualify_arch.sh`. **Expected** as in `PREDECLARATION.md`. It stands in for the first.

`sched-time` on x86_64 was running at that moment, so its line counts the same kill. Its own processes all lived: exit 0, `result=ok`, its lines collected afterwards. The verdict accepts the count 1 for that step only, and only
if the kernel's list names no other kill.
