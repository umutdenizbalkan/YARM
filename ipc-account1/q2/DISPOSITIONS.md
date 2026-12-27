# IPC-ACCOUNT1 Q2: dispositions

Final candidate `31a00e4ee893b4ff1153b28a29411db10a9dcb19`. Table: `SUMMARY.md` (`tools/summary.py`).

| Run | Candidate | Verdict | Where |
|---|---|---|---|
| Phase A | `5b6b8302` | **FAILED** (A4 owner-closure guard; an A2 filter that matched nothing) | `A-qual1/` |
| Phase A | `7e67bdd2` | passed | `A/` |
| P2_verbose riscv64 | `7e67bdd2` | **FAILED** (D2 unverified, 26 records lost) | `B/` |
| P2_verbose x86_64, aarch64 | `7e67bdd2` | passed; superseded, extra observations only | `B/` |
| T_settle, three ports | `7e67bdd2` | passed; carried, images byte-identical | `B/`, `carry/CARRY.txt` |
| Phase A | `31a00e4e` | passed | `A3/` |
| P2_verbose, W_fd, W_life, three ports; SMP1 core | `31a00e4e` | passed, 10 of 10 | `B2/` |

No job was run twice on one candidate. Times: `*/run.txt`, `chain.out`.

## Release anomalies (reported, not gating, as predeclared)

Shape, from the boot order around every marked event of P2_verbose x86_64: the receiver prints
`D2_RECV_WAITER_PUBLISHED`; a send or queued reply enqueues on that endpoint and takes the waiter; its
release reaches each store before that receive's lease is committed there.
- Slot still `Reserved`: `not_committed`.
- Slot not yet reserved: it still holds the previous receive's, `Released`
  (`duplicate_other_receive`) or consumed (`spent_other_receive`).
Then the late publication finds no live receive and cancels.

| Boot | store | not_committed + duplicate_release (+ spent_other) | cancel |
|---|---|---|---|
| P2_verbose x86_64 | request | 7 + 5 | 12 |
| P2_verbose x86_64 | reply | 0 + 0 (+ 12) | 12 |
| T_settle x86_64 | request | 4 + 2 | 6 |
| T_settle x86_64 | reply | 5 + 7 | 12 |
| W_life x86_64 | reply | 1 + 0 | 1 |

- `spent_other` 12 is `rel_after_consume - consume` (28231 - 28219). It has no counter line of its own;
  8 are marked.
- T_settle x86_64, reply store: 7 duplicates, 3 marked. The cap is 8 markers per store and the other 5
  went to `not_committed`. The class of the other 4 is an inference from the cancel sum.
- `endpoint_live=0`, `committed_other_receive` never printed, bijection and census exact, D2 ok.
- These counts are higher than in the archived IPC-LEASE1 boots of the same profiles (0 to 3). The
  archived boots show the same T_settle shape. Host timing differs, and P2 now has the larger printk
  ring. No boot separates the two, so no cause is claimed.
- The x86_64 seals `nr6_ok=0` / `nr7_ok=0` come from these fuses alone. The full seal is not clean on
  those three boots.

## P2_verbose riscv64 on `7e67bdd2`

See PREDECLARATION Addendum 2. The re-run on `31a00e4e` lost no record. It also met no publish race.
