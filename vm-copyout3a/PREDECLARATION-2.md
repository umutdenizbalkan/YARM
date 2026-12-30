<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# One boot again

Written at 06:10 UTC, pushed before the repeat. The AArch64 step `vm-shared2` **failed** its grader: rule RECV found 15 `VS2_RECV` lines, not 16. Kept in `results/failed/aarch64-vm-shared2/`.

**Cause: the log lost that one line.** Line numbers are of `boot.log`.

- The missing line belongs to init's first receive. Its second half, `VS2_RECV_PAGES tid=1`, which the next statement of the same function writes, is there (176255). So are the
  answer (`ret=1/66/… err=0 payload=1`), both private copies and `VS2_CASE case=RECV ok=1`. All cases passed in user space.
- CPU 0's last line before it is `YARM_SPLIT_RECV_PROBE step=outcome`. In the child's receive, `VS2_RECV` is the next line of that CPU. Here CPU 0 wrote nothing more until 176255. At 174862 the log
  says itself: `PRINTK_RECORDS_LOST first_seq=164039 count=1`.
- At 175945 it says so again: `first_seq=165063`. That is 1024 later, the size of the ring: the same slot. CPU 0 had taken number 164039 and was held up, most likely by the host, while it copied the
  text; CPU 1, yielding all the time, went once around the ring and used the slot; then CPU 0 finished and wrote over it. Both records are gone, and the ring counts both.

`src/kernel/printk.rs` is the same as on the base, and so is `src/kernel/vm_shared2_witness.rs`. No other boot of this run until then, nor of the archive of VM-COPYOUT3 has lost a record. The host ran five
lanes on four CPUs. The grader is right to refuse a log with a hole in it, and is not changed.

**Repeated once:** the whole step, the same candidate `25fd5783`, a new tree and a new build directory, after the other lanes have finished. **Expected:** as in `PREDECLARATION.md`, and no
`PRINTK_RECORDS_LOST` in the log. It then stands in for the failed step in `verdict.py`; nothing else changes. If it fails for any reason, dev stays at the base. A second hole in the log would be a finding of its own, not a reason for a third try.
