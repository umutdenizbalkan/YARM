<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Delivery

| | |
|---|---|
| base | `39ef879892b693dd9d795da8404ffd691d9df042` |
| boots and hosted runs | `b623e0fbbb0e41eb4949b32d56a8ceb5cb43de26` |
| qualified candidate (+ two grader files) | `551b337d06f6eebf8795220d09e308248dd940eb` |
| delivery (+ `doc/KERNEL_UNLOCKING.md` only) | `6b5a106f5cfd59df20f2b50ce96b21fba461d83c` |

CI on the delivery, on `wip/vm-copyout3`: `compatibility-gates` 52622140836 and `core-qemu-smoke` 52622139080, every job passes.

At 22:02 UTC on 2026-12-29 dev was read at the base and moved to the delivery by a normal fast-forward. dev CI on it: `compatibility-gates` 52623249253, 22 of 22 jobs. `core-qemu-smoke` runs
only on request; it passed on this commit on the work branch.

`main` stayed at `8671981e4e6405cb978893d59b9c49b01e07fadd`. No force push, tag, pull request or deleted branch.
