<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# VM-COPYOUT3A — a queued message still needs a wake: evidence

Base: `6b5a106f5cfd59df20f2b50ce96b21fba461d83c` (dev and `wip/vm-copyout3`). Work: `wip/vm-copyout3a`. Started 2026-12-30 04:51:46 UTC.

| File | Content |
|---|---|
| `ROUTES.md` | who owes a sleeping receiver its wake, route by route, read from the base |
| `EXPECTED.md` | what must happen, written before production code changed |
| `BASE-RESULTS.md`, `base/` | the base with observation hooks and tests: patch, tests, two raw runs, first failures |
