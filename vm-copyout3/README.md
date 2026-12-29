<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# VM-COPYOUT3 — delivery into a parked receiver: evidence

Base: `39ef879892b693dd9d795da8404ffd691d9df042` (dev and `wip/vm-copyout2a`). Work: `wip/vm-copyout3`. Started 2026-12-29 14:42:09 UTC.

| File | Content |
|---|---|
| `ROUTES.md` | who owns a sleeping receive on each route, read from the base |
| `FAILURES.md` | failure table, with the first failing assertion of each reproduction on the base |
| `base/` | `baseline.patch` (tests and observation hooks only, applies to the base), raw logs of two runs, exit codes |

| `DISPOSITION.md` | who owns the receive now, and what was done about each finding |
| `ATTEMPTS.md` | every failed or repeated run, and the development logs I lost |
| `PREDECLARATION.md`, `-2.md`, `-3.md` | what each run had to show, each pushed before it |
| `RESULTS.md`, `DELIVERY.md` | the result, its limits, and what was pushed |
| `results/`, `live/`, `live-2/` | verdicts, CI, sizes, cost; raw boot logs of the run and of the two boots repeated |
| `dev/`, `tools/`, `controls/` | development record; scripts; temporary defects |
| `MANIFEST.sha256` | every file; `tools/manifest.sh check ROOT` |

`ROUTES.md`, `FAILURES.md` and `base/` were committed before any production change was drafted.
