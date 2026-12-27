| Boot | head | rc wrapper/scan | s | restores nr6/nr7 | excess without restores | hand-offs | nr7 preflight/failed | not_committed nr6/nr7 | duplicate_release nr6/nr7 | nr6_ok nr7_ok seal | D2 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| T_settle_aarch64 | 7e67bdd2 | 0/0 | 1066 | 982/0 | 982/0 | ReverseLinkUnavailable/rearmed=979 WouldBlock/none=1 WouldBlock/rearmed=3 | 18/86 | 0/0 | 0/0 | 1 1 ok | verdict=ok races=19 |
| T_settle_riscv64 | 7e67bdd2 | 0/0 | 3189 | 575/0 | 575/0 | ReverseLinkUnavailable/rearmed=570 WouldBlock/none=2 WouldBlock/rearmed=5 | 19/15 | 0/0 | 0/0 | 1 1 ok | verdict=ok races=8 |
| T_settle_x86_64 | 7e67bdd2 | 0/0 | 957 | 1148/0 | 1148/0 | ReverseLinkUnavailable/rearmed=1145 ReverseLinkUnavailable/refused=1 WouldBlock/none=2 WouldBlock/rearmed=3 WouldBlock/refused=1 | 18/39 | 4/5 | 2/7 | 0 0 fail | verdict=ok races=76 |
| P2_verbose_aarch64 | 31a00e4e | 0/0 | 1316 | 3485/0 | 3485/0 | ReverseLinkUnavailable/rearmed=3485 | 18/3 | 0/0 | 0/0 | 1 1 ok | verdict=ok races=0 |
| P2_verbose_riscv64 | 31a00e4e | 0/0 | 6590 | 3487/0 | 3487/0 | ReverseLinkUnavailable/rearmed=3487 | 19/4 | 0/0 | 0/0 | 1 1 ok | verdict=ok races=0 |
| P2_verbose_x86_64 | 31a00e4e | 0/0 | 1541 | 3473/0 | 3473/0 | ReverseLinkUnavailable/rearmed=3473 | 18/89 | 7/0 | 5/0 | 0 1 fail | verdict=ok races=101 |
| W_fd_aarch64 | 31a00e4e | 0/0 | 111 | 0/0 | 0/0 | 0 | 1/0 | 0/0 | 0/0 | 1 1 ok | verdict=ok races=4 |
| W_fd_riscv64 | 31a00e4e | 0/0 | 2207 | 0/0 | 0/0 | 0 | 2/0 | 0/0 | 0/0 | 1 1 ok | verdict=ok races=2 |
| W_fd_x86_64 | 31a00e4e | 0/0 | 726 | 0/0 | 0/0 | 0 | 1/2 | 0/0 | 0/0 | 1 1 ok | verdict=ok races=2 |
| W_life_aarch64 | 31a00e4e | 0/0 | 78 | 0/0 | 0/0 | 0 | 2/0 | 0/0 | 0/0 | 1 1 ok | verdict=ok races=0 |
| W_life_riscv64 | 31a00e4e | 0/0 | 1298 | 0/0 | 0/0 | 0 | 3/0 | 0/0 | 0/0 | 1 1 ok | verdict=ok races=0 |
| W_life_x86_64 | 31a00e4e | 0/0 | 666 | 0/0 | 0/0 | 0 | 2/0 | 0/1 | 0/0 | 1 0 fail | verdict=ok races=0 |
| SMP1_core_x86_64 | 31a00e4e | 0/0 | 105 | 0/0 | 0/0 | 0 | 0/0 | 0/0 | 0/0 | 1 1 ok | verdict=ok races=0 |
