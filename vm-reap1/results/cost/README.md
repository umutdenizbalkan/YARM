<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Size and stack cost

Freestanding release kernels of the base and of commit `72ffc73`, both with `size-probe.patch` and
`-Zemit-stack-sizes`. The candidate has the same kernel code: the commits after `72ffc73` change init's witness and a
document.

- **Structures:** all probed sizes are equal on the three ports: object slot 64 bytes, memory subsystem, IPC
  subsystem, TCB and the whole `KernelState`. No global buffer was added.
- **Code:** +3.3 KB on x86_64, -2.1 KB on AArch64, +0.1 KB on RISC-V.
- **Stack,** summed over the frames of the deepest chain (the reap transaction, the settlement, one batch):

| Port | NR 31, base | NR 31, repaired | change |
|---|---|---|---|
| x86_64 | 187512 + 1096 + 328 = 188936 | 187672 + 1320 + 120 = 189112 | +176 bytes |
| AArch64 | 187568 + 1120 + 352 = 189040 | 187728 + 1424 + 128 = 189280 | +240 bytes |
| RISC-V | 187632 + 1120 + 352 = 189104 | 187792 + 1360 + 144 = 189296 | +192 bytes |

  The 187 KB frame of the transaction is the base's own. The batch is a 512-byte array, as before.
- **Work:** slots are read outside every lock. Rank 4 is held for two scans of the record table, one of the space table and one move. Each
  rank-6 hold makes at most 32 lookups in the 512-entry object table. A production CNode of 512 slots needs at most 16
  batches, the largest legal one (65,536) at most 2048. That largest case, full, takes 57 ms in an unoptimized hosted test.
  Nothing else was timed and no speed is claimed.
