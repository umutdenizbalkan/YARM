# IPC-SEAL2 Q2 summary

**PASSED** on `6e4019fc4c6bee12bf1fbf5c44eb6894b0d9fb22`. Failed steps and their causes: `DISPOSITIONS.md`.

One boot each. "Kernel" is the seal the kernel printed, "independent" the recomputation by
`tools/seal2_scan.py`. Pairs are NR 6 / NR 7. Every event below printed its marker, so classes are read, not
inferred. For quiet boots only the kernel's line exists; the independent check there is of its consistency.

| Boot | Kernel | Independent | D2 | Seconds | Reservations | Cancel | not_committed | duplicate_release | Benign | Fatal | Unprinted |
|---|---|---|---|---|---|---|---|---|---|---|---|
| T_settle_x86_64 | ok | ok | ok | 810 | 45920 / 45920 | 2 / 2 | 2 / 0 | 0 / 2 | rsv_same=2 / dup_other=2 | 0 / 0 | 0 / 0 |
| T_settle_aarch64 | ok | ok | ok | 796 | 49813 / 49813 | 1 / 1 | 1 / 0 | 0 / 0 | rsv_same=1 / spent_other=1 | 0 / 0 | 0 / 0 |
| P2_verbose_x86_64 | ok | ok | ok | 589 | 68688 / 68688 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| Q_quiet_riscv64 | ok | ok | n/a | 122 | not printed | not printed | not printed | not printed | 0 / 0 | 0 / 0 | not printed |
| T_settle_riscv64 | ok | ok | ok | 2471 | 73939 / 73939 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| Q_quiet_x86_64 | ok | ok | n/a | 156 | not printed | not printed | not printed | not printed | 0 / 0 | 0 / 0 | not printed |
| Q_quiet_aarch64 | ok | ok | n/a | 92 | not printed | not printed | not printed | not printed | 0 / 0 | 0 / 0 | not printed |
| SMP1_core_x86_64 | ok | ok | ok | 82 | 133 / 133 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| W_life_x86_64 | ok | ok | ok | 631 | 312 / 312 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
