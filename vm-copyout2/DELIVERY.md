<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Delivery

`claude/yarm-kernel-unlock-u0-f2zh8p` moved by a normal fast-forward from `1086ce9e887ff3a982081c6b579aeecfd27bde5e` to
`5b04313ec66739f55d784b494d2be8443e844018`. No other existing ref changed (`results/delivery/refs-*.txt`). The base and the candidate
`6613870d40b517d7424002b8f05fd03a95a7a2ed` are ancestors of it. It differs from the candidate in `doc/KERNEL_UNLOCKING.md` and in one
comment of a test, as the second addendum of `PREDECLARATION.md` says.

On the delivery commit: CI `compatibility-gates` 52461394859 (22 jobs, `yarm` 7521 of 7521 in each profile) and `core-qemu-smoke`
52461392711 (6 jobs) pass; locally eight of eight guards, the design document's 42 anchors, and `yarm` 7521 of 7521
(`results/delivery/`). One job of the second workflow spent 14 minutes installing packages on its runner; nothing was run again. After the
move, dev's own `compatibility-gates` 52463734608 passes (22 jobs).

`main` is unchanged at `8671981e4e6405cb978893d59b9c49b01e07fadd`.
