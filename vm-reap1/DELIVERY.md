<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Delivery

| | |
|---|---|
| base (dev before) | `d9d2282da1b821a18883c03f0c4daefc4afc2a82` |
| qualified candidate | `2c2f24e3f5d0e70dc79fab44de6a198cf22f37f1` |
| delivery (dev after) | `8354ec96ddf03393e600ee6582ac3b8f6f07b7e8` |

- The delivery differs from the candidate only in `doc/KERNEL_UNLOCKING.md` (24 added lines). Three documentation
  guards were run on it locally; CI ran everything on that exact commit and passed (`results/ci-delivery.txt`).
- dev was read again just before the push and still equalled the base. The base and the candidate are ancestors of the
  delivery. It was a normal push, fast-forward.
- main, earlier evidence and recovery branches were not touched.
