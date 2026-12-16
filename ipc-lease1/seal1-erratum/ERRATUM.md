# IPC-SEAL1 Q1 erratum (verified during IPC-LEASE1)

Source checked: `wip/ipc-seal1-evidence` at `6b04fe28`, files `ipc-seal1/q1/sample.log`,
`ipc-seal1/q1/TABLE.tsv` and `ipc-seal1/tools/seal_extract.py`. The original evidence is not changed.

## 1. Boot counts

`ipc-seal1/Q1-RESULT.md` (rows Q1.3, Q1.4b) says "30 attested boots" and "7 quiet boots MISSING".
The archived files say otherwise:

| Count | Value | Source |
|---|---|---|
| boots | 37 | `sample.log` (37 lines); `TABLE.tsv` (37 distinct boots, one row per direction) |
| seal printed | 31 | `sample.log` lines whose verdict is not `"MISSING"` |
| seal `result=ok` | 17 | `sample.log` |
| seal `result=fail` | 14 | `sample.log` |
| seal missing | 6 | `sample.log` `"MISSING"`; `TABLE.tsv` 12 MISSING rows = 6 boots × 2 directions |

Corrected statement: **37 boots, 31 printed seals (17 pass, 14 fail), 6 missing.** The Q1.3 and Q1.4b
checks ran over the 31 printed seals, not 30.

## 2. Conditions that were not recomputed

Q1.3 says "every recomputed `ok()` condition equals the printed flag". Two of the `ok()` conditions
cannot be recomputed from the printed seal counters, and the extractor did not recompute them:

- `eligibility_balances` = `attempts == eligible + declined_preflight && declined_ineligible_mode <=
  declined_preflight` (`src/kernel/direct_ipc_counters.rs:282` at `3b26ef59`). The quiescent seal line
  `IPC_DIRECT_PRODUCTION_QUIESCENT` prints `attempts` and `preflight` but neither `eligible` nor
  `declined_ineligible_mode`. Only the flag `eligibility=` is printed.
- `terminals_mutually_exclusive` = `store.crossed_terminal_rejection_count() == 0`
  (`direct_ipc_counters.rs:422`). The crossed-terminal count is not in any of the
  `IPC_DIRECT_PRODUCTION_*` lines (the FUSES line has capacity, endpoint_live, stale_generation,
  foreign_waiter, not_committed, duplicate_consume, duplicate_release and spent_probes). Only the
  flag `exclusive=` is printed.

`seal_extract.py:128-135` sets both recomputations to `None` and takes the printed flags
(`seal_extract.py:143,146`). So for these two conditions Q1 shows only what the kernel printed. It
does not independently confirm them.

The verdict of IPC-SEAL1 (an audit; no code delivered) is unchanged by either correction.
