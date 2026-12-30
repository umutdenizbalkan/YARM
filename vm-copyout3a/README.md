<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# VM-COPYOUT3A — a queued message still needs a wake: evidence

Base: `6b5a106f5cfd59df20f2b50ce96b21fba461d83c` (dev and `wip/vm-copyout3`). Work: `wip/vm-copyout3a`. Started 2026-12-30 04:51:46 UTC.

| File | Content |
|---|---|
| `ROUTES.md` | who owes a sleeping receiver its wake, route by route, read from the base |
| `EXPECTED.md` | what must happen, written before production code changed |
| `BASE-RESULTS.md`, `base/` | the base with observation hooks and tests: patch, tests, two raw runs, first failures |
| `PREDECLARATION.md` | candidate, bindings, checks, controls and stop rules, before qualification |
| `PREDECLARATION-2.md` | one boot again, and why |
| `PREDECLARATION-3.md` | a step that does not build on the base either, and its replacement |
| `PREDECLARATION-4.md` | a module in the wrong mode, a second witness that does not build, a wrong pattern |
| `PREDECLARATION-5.md` | my collector ran out of memory; one settlement again |
| `tools/`, `controls/` | the runners and the verdict; the seventeen controls as patches and what each must fail |
| `base/g2-premise.*` | the old grader accepts every edit of §5, the new one refuses each |
| `base/refusal-proof.txt` | the verdict refuses the withdrawn 659-failure case and a wrong kernel image |
| `results/pilot/` | runs before the declaration: whole suite, integration tests, controls |
| `RESULTS.md`, `DISPOSITION.md`, `ATTEMPTS.md`, `DELIVERY.md` | what was found, what was done, what went wrong, what was delivered |
| `live/`, `results/` | raw logs of the judged boots and runs, the verdict, CI, sizes; `results/failed/`: the steps that did not pass at first |
| `MANIFEST.sha256` | every file of this branch; check with `tools/manifest.sh check ROOT` |
