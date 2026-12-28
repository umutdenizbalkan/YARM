<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Size, table and stack cost

Freestanding release builds of the base and the candidate, both with `size-probe.patch` (one static that holds
`size_of` values, read back from the image) and `-Zemit-stack-sizes`. `sizes.txt` has the values,
`stack-and-text.txt` the rest.

**Structures and tables, the same on all three ports.** A MemoryObject slot stays 64 bytes, an envelope slot 136, an
address space 4112 (its 128 runs stay 32 bytes each). So no table grew. The memory subsystem gains 8 bytes, one
counter of excluded objects, and the whole `KernelState` is unchanged in size because that fits its padding.

**Code.** 4 to 6 KB more text per port. An earlier x86_64 pair, without the probe, differed by 88 KB; the base alone
moved by 82 KB when the probe was added. No single function accounts for more than 3 KB of it, so it is a
difference in inlining, not in the change.

**Stack.** The largest frame is unchanged on every port. The fork transaction grows by 112 to 128 bytes. On AArch64
the compiler now inlines the address-space drain (a 4 KB array, returned by value) into several callers, among them the
rollback of a clone. Their frames grow to 8.3 KB, which is what the rollback already uses on x86_64 and RISC-V. L7 runs that path live on every port,
on the trap stacks, which already hold the reaper's 187 KB frame.

**Locks and lookups.** Publishing a transfer adds one comparison under the lock it already holds. Fork adds one pass
over the object table and, only while an excluded object exists, reads of the 64 envelopes. No ordinary I/O path
gains a syscall, a copy, a mapping, a lock or a shared atomic. No timing was measured and no speedup is claimed.
