<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# VM-COPYOUT2A evidence

Evidence only; it shares no history with the kernel. Work: `wip/vm-copyout2a`, from `5b04313ec66739f55d784b494d2be8443e844018`.
Start with `DISPOSITION.md` (what became of a failed receive on the base, and the repair), then `PREDECLARATION.md`,
`RESULTS.md`, `ATTEMPTS.md` and `DELIVERY.md`. `tools/manifest.sh check ROOT` checks every file.

- `baseline/`: the base's kernel with the new hosted tests (`hosted/`); the three old logs of the full-endpoint witness
  under the new delivery rules (`park-old/`, the interval of the witness only).
- `dev/`: development runs, which do not count for the qualification, and sizes.
- `controls/`, `results/`: the negative controls with their expected tests, and the qualification.
- `live/`: raw logs of every qualification boot. Built images are kept as hashes; `boot.norm.log` is left out, as it is `boot.log` with each CR made a line break.
