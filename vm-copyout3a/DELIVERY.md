<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Delivery

| | |
|---|---|
| base | `6b5a106f5cfd59df20f2b50ce96b21fba461d83c` |
| qualified candidate | `25fd5783b38cf88cbdd3b10d44f85121095e696f` |
| delivery (+ `doc/KERNEL_UNLOCKING.md` only) | `bf9193059b91f6bf702dbe6171383f4bfbdda79b` |

CI on the delivery, on `wip/vm-copyout3a`: `compatibility-gates` 52704146435, 22 of 22 jobs; `core-qemu-smoke` 52704144924, 6 of 6. A second `core-qemu-smoke` on the candidate, 52703891568, was started by mistake; it passed too.

At 07:41 UTC on 2026-12-30 dev was read at the base and moved to the delivery by a normal fast-forward. dev CI on it: `compatibility-gates` 52705046799, 22 of 22 jobs. `core-qemu-smoke` runs only on
request; it passed on this commit on the work branch.

`main` stayed at `8671981e4e6405cb978893d59b9c49b01e07fadd`. Compared with `base/refs-at-start.txt`, only dev and the two new branches of this pass differ. No force push, tag, pull request or deleted branch.
