<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# VM-COPYOUT2 evidence

Evidence only; it shares no history with the kernel. Work: `wip/vm-copyout2`, from `1086ce9e887ff3a982081c6b579aeecfd27bde5e`.
Start with `TRANSACTION.md` (each route of a receive, what the base did, and the design, written before the code), then
`PREDECLARATION.md`, `RESULTS.md`, `ATTEMPTS.md` and `DELIVERY.md`. `tools/manifest.sh check ROOT` checks every file.

- `baseline/`: the base with the same tests (`hosted/`) and the same witness (`live/`); `d2/` has the one test that needs a hook in the
  base's own code; `base-with-tests-and-witness.patch` is all that was added to the base.
- `dev/`: development runs, which do not count for the qualification.
- `controls/`, `results/`: the negative controls with their expected tests, and the qualification.
- `live/`: raw logs of every qualification boot. Built images are kept as hashes, and `boot.norm.log` is left out: it is `boot.log` with each CR made a line break.
