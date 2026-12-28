<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Results

Candidate `2c2f24e3f5d0e70dc79fab44de6a198cf22f37f1`. **Every predeclared expectation held in the first run**
(`results/verdict.txt`, 0 failures; 10:56 to 11:09 UTC, 2026-12-28). CI on the same commit: `results/ci-candidate.txt`.

## Per port: a process that dies owning more than 32 objects

| Port | Teardown | References | Distinct objects | Past the 32nd | of those, gone | Returned |
|---|---|---|---|---|---|---|
| x86_64 | V, round 1 | 121 | 119 | 87 | 38 | 121 |
| x86_64 | V, round 2 | 123 | 121 | 89 | 38 | 123 |
| x86_64 | Q (L8) | 92 | 92 | 60 | 2 | 92 |
| aarch64 | V, round 1 | 114 | 112 | 80 | 37 | 114 |
| aarch64 | V, round 2 | 117 | 115 | 83 | 37 | 117 |
| aarch64 | Q (L8) | 88 | 88 | 56 | 2 | 88 |
| riscv64 | V, round 1 | 115 | 113 | 81 | 38 | 115 |
| riscv64 | V, round 2 | 118 | 116 | 84 | 38 | 118 |
| riscv64 | Q (L8) | 90 | 90 | 58 | 3 | 90 |
| x86_64, control old_limit | V, round 1 | 121 | 119 | 87 | 0 | 32 |
| x86_64, control old_limit | V, round 2 | 123 | 121 | 89 | 0 | 32 |
| x86_64, control old_limit | Q (L8) | 92 | 92 | 60 | 0 | 32 |

"Gone" excludes objects that init or the backend still holds: most of what V names is inherited from init, which lives.
`results/over-the-limit.txt` names one excluded object past the limit for each teardown, with its slot and its counts
before and after. The boot logs list every object (`VS2_DEBTS`).

- V's own 24 ordinary and 12 excluded objects are gone after each round, except the one it shared with init.
- Init reads V's bytes in that one after the reap, writes its own, reads them back and releases it. Then it is gone.
- Around each round, objects, slots and free frames move by exactly the number of copy-on-write pages init and the
  backend took.
- At each of the checkpoints on each port, every live object's count equals the slots that name it.
- In the control, 32 references come back from each of the three teardowns, whatever was owed.

To run `tools/verdict.py` on this branch, first unpack a copy of `live/` with `gunzip -r`.
