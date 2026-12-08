
### aarch64 — 2 quiet boots: P1_quiet_aarch64, P3_quiet_aarch64

| size | method | boots | samples | ops/s (pooled; per-boot range) | bytes/s | p50 µs (per-boot range) | p99 µs | requests/op | IPC payload B/op | copies B/op | map calls/op |
|---|---|---|---|---|---|---|---|---|---|---|---|
| 103 | relay | 2 | 64 | 171 (152–196) | 17609 | 1712–2246 | 2299–3250 | 1 | 206 | 0 | 0 |
| 103 | inline | 2 | 64 | 910 (688–1342) | 93729 | 599–1234 | 913–1738 | 1 | 103 | 103 | 0 |
| 103 | reg_amortized | 2 | 64 | 1053 (909–1252) | 108500 | 645–835 | 1096–1566 | 1 | 0 | 0 | 0 |
| 103 | reg_unamortized | 2 | 64 | 176 (160–194) | 18087 | 4276–6172 | 8128–9993 | 1 | 0 | 0 | 2 |
| 104 | relay | 2 | 64 | 184 (176–192) | 19112 | 1737–1844 | 2347–2961 | 1 | 208 | 0 | 0 |
| 104 | inline | 2 | 64 | 960 (823–1152) | 99813 | 633–645 | 2592–3634 | 1 | 104 | 104 | 0 |
| 104 | reg_amortized | 2 | 64 | 978 (825–1201) | 101742 | 647–891 | 1221–1332 | 1 | 0 | 0 | 0 |
| 104 | reg_unamortized | 2 | 64 | 195 (186–205) | 20287 | 4416–4790 | 7258–8321 | 1 | 0 | 0 | 2 |
| 105 | relay | 2 | 64 | 147 (132–165) | 15434 | 3080–3406 | 3848–6054 | 2 | 210 | 0 | 0 |
| 105 | inline | 2 | 64 | 668 (553–843) | 70118 | 1060–1878 | 1227–2363 | 2 | 105 | 105 | 0 |
| 105 | reg_amortized | 2 | 64 | 1005 (872–1185) | 105515 | 736–1090 | 883–1897 | 1 | 0 | 0 | 0 |
| 105 | reg_unamortized | 2 | 64 | 187 (158–227) | 19598 | 4141–6977 | 5043–8560 | 1 | 0 | 0 | 2 |
| 512 | relay | 2 | 64 | 81 (78–83) | 41265 | 8051–8448 | 11838–15542 | 5 | 1024 | 0 | 0 |
| 512 | inline | 2 | 64 | 346 (345–348) | 177373 | 2713–2739 | 3554–3559 | 5 | 512 | 512 | 0 |
| 512 | reg_amortized | 2 | 64 | 1349 (1322–1377) | 690540 | 595–633 | 812–871 | 1 | 0 | 0 | 0 |
| 512 | reg_unamortized | 2 | 64 | 210 (191–234) | 107460 | 4052–4322 | 6249–8985 | 1 | 0 | 0 | 2 |
| 4096 | relay | 2 | 64 | 14 (14–14) | 55792 | 63970–64596 | 117134–127981 | 40 | 8192 | 0 | 0 |
| 4096 | inline | 2 | 64 | 39 (38–41) | 160153 | 20782–23354 | 38272–45828 | 40 | 4096 | 4096 | 0 |
| 4096 | reg_amortized | 2 | 64 | 1367 (1364–1370) | 5598946 | 612–614 | 687–805 | 1 | 0 | 0 | 0 |
| 4096 | reg_unamortized | 2 | 64 | 215 (198–235) | 880068 | 4064–4619 | 5012–7698 | 1 | 0 | 0 | 2 |
| 8192 | relay | 2 | 64 | 6 (6–7) | 53060 | 130822–148810 | 214397–237247 | 79 | 16384 | 0 | 0 |
| 8192 | inline | 2 | 64 | 20 (19–21) | 163558 | 42475–43662 | 84168–89434 | 79 | 8192 | 8192 | 0 |
| 8192 | reg_amortized | 2 | 64 | 987 (890–1108) | 8084500 | 654–802 | 2158–5276 | 1 | 0 | 0 | 0 |
| 8192 | reg_unamortized | 2 | 64 | 200 (196–205) | 1639675 | 4413–4521 | 7392–8220 | 1 | 0 | 0 | 2 |

Separately accounted (one each per boot; per-boot range, µs):
- OPEN through VFS to a delegated session (VS1_D_OPEN lat): 3594–3793 over 2 boots
- warm rd_inline: n=64 bytes, 1475–1816 µs; requests 1, IPC payload 64 B, copies 64 B, map calls 0
- warm wr_inline: n=50 bytes, 1110–1639 µs; requests 1, IPC payload 50 B, copies 50 B, map calls 0
- warm rd_tail: n=70 bytes, 667–669 µs; requests 1, IPC payload 70 B, copies 70 B, map calls 0
- warm rd_reg: n=4000 bytes, 2287–2345 µs; requests 1, IPC payload 0 B, copies 0 B, map calls 0
- warm wr_reg: n=3000 bytes, 751–1002 µs; requests 1, IPC payload 0 B, copies 0 B, map calls 0
- warm rd_reg_eof: n=7840 bytes, 642–696 µs; requests 1, IPC payload 0 B, copies 0 B, map calls 0
- backend: steady-state map calls 0, registration map calls 1
- registration cost: reg_unamortized − reg_amortized at equal size (table above); teardown: the CLOSE phase (vfs-perf-report.py k=close) and VS1_D_END closed/released_windows

### riscv64 — 2 quiet boots: P1_quiet_riscv64, P3_quiet_riscv64

| size | method | boots | samples | ops/s (pooled; per-boot range) | bytes/s | p50 µs (per-boot range) | p99 µs | requests/op | IPC payload B/op | copies B/op | map calls/op |
|---|---|---|---|---|---|---|---|---|---|---|---|
| 103 | relay | 2 | 64 | 111 (107–115) | 11432 | 2451–2480 | 10471–10938 | 1 | 206 | 0 | 0 |
| 103 | inline | 2 | 64 | 1048 (982–1123) | 107919 | 568–581 | 5298–5309 | 1 | 103 | 103 | 0 |
| 103 | reg_amortized | 2 | 64 | 1078 (1043–1116) | 111073 | 510–601 | 3491–7026 | 1 | 0 | 0 | 0 |
| 103 | reg_unamortized | 2 | 64 | 198 (184–214) | 20405 | 3814–4543 | 9403–10786 | 1 | 0 | 0 | 2 |
| 104 | relay | 2 | 64 | 104 (77–158) | 10800 | 2021–3707 | 6274–10362 | 1 | 208 | 0 | 0 |
| 104 | inline | 2 | 64 | 718 (698–739) | 74688 | 908–957 | 6264–7962 | 1 | 104 | 104 | 0 |
| 104 | reg_amortized | 2 | 64 | 685 (665–706) | 71212 | 901–1064 | 6303–6789 | 1 | 0 | 0 | 0 |
| 104 | reg_unamortized | 2 | 64 | 153 (125–198) | 15920 | 3715–6206 | 12487–12834 | 1 | 0 | 0 | 2 |
| 105 | relay | 2 | 64 | 70 (57–91) | 7326 | 4736–7404 | 18368–19086 | 2 | 210 | 0 | 0 |
| 105 | inline | 2 | 64 | 711 (665–764) | 74645 | 927–1004 | 5836–6336 | 2 | 105 | 105 | 0 |
| 105 | reg_amortized | 2 | 64 | 944 (709–1410) | 99077 | 507–951 | 4667–6758 | 1 | 0 | 0 | 0 |
| 105 | reg_unamortized | 2 | 64 | 150 (128–183) | 15776 | 3924–6138 | 11789–16311 | 1 | 0 | 0 | 2 |
| 512 | relay | 2 | 64 | 36 (34–39) | 18570 | 19714–20782 | 31497–32020 | 5 | 1024 | 0 | 0 |
| 512 | inline | 2 | 64 | 235 (212–265) | 120539 | 2444–3516 | 10313–11337 | 5 | 512 | 512 | 0 |
| 512 | reg_amortized | 2 | 64 | 753 (738–768) | 385353 | 865–873 | 5892–6267 | 1 | 0 | 0 | 0 |
| 512 | reg_unamortized | 2 | 64 | 223 (214–233) | 114211 | 3587–3776 | 7063–10166 | 1 | 0 | 0 | 2 |
| 4096 | relay | 2 | 64 | 6 (5–7) | 24898 | 126629–186372 | 204574–207536 | 40 | 8192 | 0 | 0 |
| 4096 | inline | 2 | 64 | 34 (33–35) | 140190 | 26506–27435 | 49910–61247 | 40 | 4096 | 4096 | 0 |
| 4096 | reg_amortized | 2 | 64 | 693 (601–818) | 2838798 | 611–1101 | 6228–7191 | 1 | 0 | 0 | 0 |
| 4096 | reg_unamortized | 2 | 64 | 132 (112–162) | 542354 | 4390–6970 | 12924–18294 | 1 | 0 | 0 | 2 |
| 8192 | relay | 2 | 64 | 3 (3–4) | 25848 | 245669–359783 | 403194–429456 | 79 | 16384 | 0 | 0 |
| 8192 | inline | 2 | 64 | 17 (15–20) | 141175 | 47516–59323 | 101177–104923 | 79 | 8192 | 8192 | 0 |
| 8192 | reg_amortized | 2 | 64 | 741 (554–1116) | 6069110 | 564–1059 | 7397–9739 | 1 | 0 | 0 | 0 |
| 8192 | reg_unamortized | 2 | 64 | 182 (169–197) | 1488770 | 4081–4689 | 11294–12265 | 1 | 0 | 0 | 2 |

Separately accounted (one each per boot; per-boot range, µs):
- OPEN through VFS to a delegated session (VS1_D_OPEN lat): 5460–9641 over 2 boots
- warm rd_inline: n=64 bytes, 1101–2744 µs; requests 1, IPC payload 64 B, copies 64 B, map calls 0
- warm wr_inline: n=50 bytes, 778–1220 µs; requests 1, IPC payload 50 B, copies 50 B, map calls 0
- warm rd_tail: n=70 bytes, 452–632 µs; requests 1, IPC payload 70 B, copies 70 B, map calls 0
- warm rd_reg: n=4000 bytes, 1263–1322 µs; requests 1, IPC payload 0 B, copies 0 B, map calls 0
- warm wr_reg: n=3000 bytes, 672–1028 µs; requests 1, IPC payload 0 B, copies 0 B, map calls 0
- warm rd_reg_eof: n=7840 bytes, 548–661 µs; requests 1, IPC payload 0 B, copies 0 B, map calls 0
- backend: steady-state map calls 0, registration map calls 1
- registration cost: reg_unamortized − reg_amortized at equal size (table above); teardown: the CLOSE phase (vfs-perf-report.py k=close) and VS1_D_END closed/released_windows

### x86_64 — 2 quiet boots: P1_quiet_x86_64, P3_quiet_x86_64

| size | method | boots | samples | ops/s (pooled; per-boot range) | bytes/s | p50 µs (per-boot range) | p99 µs | requests/op | IPC payload B/op | copies B/op | map calls/op |
|---|---|---|---|---|---|---|---|---|---|---|---|
| 103 | relay | 2 | 64 | 115 (112–118) | 11825 | 2793–2900 | 5992–6918 | 1 | 206 | 0 | 0 |
| 103 | inline | 2 | 64 | 828 (735–946) | 85239 | 969–1033 | 1230–2135 | 1 | 103 | 103 | 0 |
| 103 | reg_amortized | 2 | 64 | 675 (523–952) | 69575 | 954–1810 | 1206–2386 | 1 | 0 | 0 | 0 |
| 103 | reg_unamortized | 2 | 64 | 175 (163–188) | 17981 | 5145–5174 | 5860–11401 | 1 | 0 | 0 | 2 |
| 104 | relay | 2 | 64 | 108 (107–109) | 11205 | 2700–2882 | 4509–4969 | 1 | 208 | 0 | 0 |
| 104 | inline | 2 | 64 | 961 (936–987) | 99922 | 929–958 | 1035–1369 | 1 | 104 | 104 | 0 |
| 104 | reg_amortized | 2 | 64 | 965 (943–987) | 100352 | 923–970 | 1023–1370 | 1 | 0 | 0 | 0 |
| 104 | reg_unamortized | 2 | 64 | 190 (186–194) | 19723 | 4998–5009 | 5608–8927 | 1 | 0 | 0 | 2 |
| 105 | relay | 2 | 64 | 91 (85–99) | 9603 | 5195–5390 | 6138–11326 | 2 | 210 | 0 | 0 |
| 105 | inline | 2 | 64 | 398 (314–542) | 41770 | 1757–3013 | 1930–3319 | 2 | 105 | 105 | 0 |
| 105 | reg_amortized | 2 | 64 | 699 (539–993) | 73349 | 932–1711 | 990–1813 | 1 | 0 | 0 | 0 |
| 105 | reg_unamortized | 2 | 64 | 143 (112–199) | 15018 | 4912–8737 | 5538–10563 | 1 | 0 | 0 | 2 |
| 512 | relay | 2 | 64 | 43 (38–49) | 21926 | 12763–18591 | 21527–22665 | 5 | 1024 | 0 | 0 |
| 512 | inline | 2 | 64 | 163 (134–206) | 83333 | 4453–7274 | 8230–8720 | 5 | 512 | 512 | 0 |
| 512 | reg_amortized | 2 | 64 | 710 (567–951) | 363619 | 958–1609 | 1146–1772 | 1 | 0 | 0 | 0 |
| 512 | reg_unamortized | 2 | 64 | 148 (118–199) | 75792 | 4916–8283 | 5259–9494 | 1 | 0 | 0 | 2 |
| 4096 | relay | 2 | 64 | 7 (6–9) | 29619 | 102775–164713 | 134214–173163 | 40 | 8192 | 0 | 0 |
| 4096 | inline | 2 | 64 | 22 (19–26) | 90743 | 36839–63050 | 49357–67963 | 40 | 4096 | 4096 | 0 |
| 4096 | reg_amortized | 2 | 64 | 999 (986–1013) | 4093377 | 897–932 | 996–1099 | 1 | 0 | 0 | 0 |
| 4096 | reg_unamortized | 2 | 64 | 196 (196–196) | 803988 | 4906–5002 | 5533–6715 | 1 | 0 | 0 | 2 |
| 8192 | relay | 2 | 64 | 4 (4–4) | 33100 | 225942–235195 | 322038–323748 | 79 | 16384 | 0 | 0 |
| 8192 | inline | 2 | 64 | 12 (12–13) | 100881 | 74427–75040 | 103524–131848 | 79 | 8192 | 8192 | 0 |
| 8192 | reg_amortized | 2 | 64 | 932 (924–940) | 7634637 | 947–975 | 1076–1516 | 1 | 0 | 0 | 0 |
| 8192 | reg_unamortized | 2 | 64 | 190 (185–196) | 1556405 | 4948–5268 | 6038–6462 | 1 | 0 | 0 | 2 |

Separately accounted (one each per boot; per-boot range, µs):
- OPEN through VFS to a delegated session (VS1_D_OPEN lat): 4891–6853 over 2 boots
- warm rd_inline: n=64 bytes, 1866–3653 µs; requests 1, IPC payload 64 B, copies 64 B, map calls 0
- warm wr_inline: n=50 bytes, 1395–2129 µs; requests 1, IPC payload 50 B, copies 50 B, map calls 0
- warm rd_tail: n=70 bytes, 957–1531 µs; requests 1, IPC payload 70 B, copies 70 B, map calls 0
- warm rd_reg: n=4000 bytes, 1735–2694 µs; requests 1, IPC payload 0 B, copies 0 B, map calls 0
- warm wr_reg: n=3000 bytes, 984–1740 µs; requests 1, IPC payload 0 B, copies 0 B, map calls 0
- warm rd_reg_eof: n=7840 bytes, 1133–1528 µs; requests 1, IPC payload 0 B, copies 0 B, map calls 0
- backend: steady-state map calls 0, registration map calls 1
- registration cost: reg_unamortized − reg_amortized at equal size (table above); teardown: the CLOSE phase (vfs-perf-report.py k=close) and VS1_D_END closed/released_windows
