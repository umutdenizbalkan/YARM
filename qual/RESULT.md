# IPC-D2-SETTLE1 — qualification result: PASSED

Tested candidate: `ed48b0ee5c26ebfab3fd5c6c43d565cfdede2f1e`, branch `wip/ipc-d2-settle1`. Its
checker has sha256 `f6782ac3…89ca6`.

Baseline: dev `d6ef864c`, checker sha256 `1c895a8e…f34a8`.

The pass criteria were predeclared in `predeclare/PREDECLARATION.md` (pushed at `2ffaa747`) and
`predeclare/AMENDMENT1.md` (pushed at `8bbc74bf`). Both were pushed before the replays they
govern.

## Timeline (UTC, 2026-12-16)

| time | event |
|---|---|
| 16:37:07 | predeclaration pushed (candidate f5dcfabd) |
| 16:37:10 → 16:38:10 | replay of f5dcfabd. Stopped after 153 of 1144 blobs, because f5dcfabd broke its own documented rule; see `superseded/` and AMENDMENT1 |
| 16:39 | candidate 2 `ed48b0ee` and amendment 1 pushed |
| 16:39:34 → 16:52:03 | replay of ed48b0ee over the full corpus (**12 min 29 s**) |
| 16:52 → 16:54 | marker census (1 min 06 s), fixture replay, summaries |

The qualification window, including the superseded run, was 16:37:10 → 16:54:04 (**16 min 54 s**).
No QEMU, kernel build or performance run was used. No run was repeated to change an outcome.

## Replay of the corpus (1441 files, 1144 unique blobs, five evidence branches)

- Every blob was replayed: 0 missing.
- Every raw blob's SHA-256 equals its `corpus.tsv` entry: 0 mismatches.
- Neither checker crashed on any blob: 0 errors.

| baseline → candidate | unique blobs |
|---|---:|
| ok → ok | 1064 |
| defect → defect | 75 |
| unverified → unverified | 4 |
| **defect → ok** | **1** |

Totals:
- blobs with at least one publish race: 97;
- races: 800;
- recovered races: 452 under the baseline, 453 under the candidate.

Candidate race terminals:

| terminal | races |
|---|---:|
| `reply_direct` | 105 |
| `reply_cap` | 6 |
| `reply_queued` | 1 |
| `caller_exit` | 12 |
| `queued_message_delivered` (rule Q) | 329 |
| no terminal (unrecovered, or not a call) | 347 |

**Every changed verdict, finding and attribution:**

| blob | file | change |
|---|---|---|
| `4a38417d` (sha256 `77e13abf…aa81`, 8 805 167 lines) | `wip/ipc-lease1-evidence:ipc-lease1/q2/B-qual1/T_settle_aarch64/boot.norm.log.gz` | `defect` → `ok`. Removed finding: "S6: line 916787 tid=10006: record ('3', '261') owes a reply and none was committed". Race 916787 (receiver 10006, sender 10008, record ('3','261')): `recovered` False → True, with `terminal=reply_queued commit_line=916875`. The other 41 races are unchanged. |

That is exactly the predeclared change. The original failed boot clears on its own evidence:
- line 916875 is `IPC_REPLY_QUEUED_SPLIT_OK record_index=3 record_generation=261 replier_tid=10006 …
  endpoint=22 … woken=0 result=ok`;
- it is the only reply-terminal line for (3, 261) in the boot;
- 10006 is the record's one bound responder.

The baseline verdict is preserved: `baseline/aarch64_qual1_baseline.txt`, and the replay row for
`4a38417d`.

**Wording-only deltas (7).** Each is an x86_64 `smoke.log.gz` holding the full smoke run. Both
checkers return the same `defect` with identical findings. The only difference is that the
candidate's S6 duplicate-commit message adds `, routes [...]`:

| blob | file |
|---|---|
| `e7430e68` | ipc-d2-rule1 `evidence/dev/dev3-x86_64/smoke.log.gz` |
| `c3d8aa66` | ipc-d2-rule1 `evidence/qual-2/W_fd_strict_smp2_x86_64_b/smoke.log.gz` |
| `5f3fd1f2` | storage-transport1 `evidence/dev/dev1-x86_64/smoke.log.gz` |
| `17e18076` | storage-transport1 `evidence/dev/dev5-x86_64-strict/smoke.log.gz` |
| `a2f1dfb6` | storage-transport1 `evidence/dev/devnc-nc-cache-echo-x86_64/smoke.log.gz` |
| `d83ec2d0` | storage-transport1 `evidence/qual-3/W_fd_x86_64/smoke.log.gz` |
| `69893a6d` | vfs-lifetime1 `evidence/qual-4/W_fd_x86_64/smoke.log.gz` |

**Named boots.**
- The five IPC-ROLLBACK1 boots at `35d3d43e` (`q1/B/` B1_smp1_x86_64, S_core_{aarch64,riscv64,
  x86_64}, W_lease1_x86_64) are `ok → ok`. Each has 0 publish races, so they do not exercise S6.
- The four unverified blobs are unchanged rule-Q findings from storage-transport1: "a message that
  owes no reply … carries no identity". They are `dev1-riscv64/{boot,core-smoke}.log.gz` and
  `qual-4b/W_st1_riscv64/{boot,core-smoke}.log.gz`.

**Fixtures** (`replay/replay_fixtures.jsonl`).
- `x86_64`, `aarch64`, `riscv64` and `riscv64-cap-reply` are `ok → ok`, with no attribution
  change.
- `aarch64-queued-reply` is `defect → ok`. It is the regression fixture from the qual-1 boot.

## Marker census of the corpus (`replay/marker_census.tsv`)

| marker | lines | blobs |
|---|---:|---:|
| `IPCREPLY_DIRECT_TERMINAL_CLAIM … resolution=commit settled=1` | 648 777 | — |
| `… resolution=commit settled=0` (refused) | **0** | 0 |
| `… resolution=release` | **0** | 0 |
| `IPC_REPLY_DIRECT_CAP_SETTLED … terminal_committed=1` | 32 133 | — |
| `… terminal_committed=0` | 0 | 0 |
| `IPC_REPLY_QUEUED_SPLIT_OK` | 6 178 | 338 |

## Controls

- **Settle controls** (`regression/`; `tools/settle_controls_vs.py`): 63 controls. Each asserts its
  verdict, its rule and the affected record, and C9 also asserts the one commit line.
  - candidate: 63 match;
  - baseline d6ef864c: 19 match, 44 gap.

  Every baseline gap is one of the two root causes, or a consequence of them:

  | baseline gap | reason |
  |---|---|
  | C1, C8 and every refused or released-after-refusal commit → `ok` | `settled` ignored |
  | C2, C3, repeated, contradictory or non-Reply fields, missing replier, unattributable lines → `ok` | unreadable evidence counted |
  | C9 → "committed 2 times" | refused attempt counted |
  | another replier → `ok` | responder not checked |
  | every queued answer → S6 "none was committed" | queued route unknown |
  | mixed-route and withdrawn-plus-queued duplicates missed | queued route unknown |
  | cap field missing or malformed → `defect`; cap `result=fail` → `ok`; no commit line named | cap evidence unread |

  The baseline's matches on the queued wrong-generation and wrong-replier controls are accidental:
  the baseline counts no queued commit at all.
- **IPC-SEAL1 C0–C9 harness** (`qual/S6_CONTROLS_candidate.tsv`): 36 controls, **0 GAP**. Under the
  baseline the same harness had 15 GAPs (`baseline/S6_CONTROLS_dev.tsv`).
  - C1 and C8 → defect S6.
  - C2 and C3 → unverified U.
  - C9 → ok.
  - C2c → unverified U, inside its `defect_or_unverified` contract.
  - The harness was run on a tree holding the candidate checker and its four original fixtures.
    It assumes the enqueue prints before the race and stops on the queued fixture; see AMENDMENT1.
- **Self-test**: `synthetic=81 fixtures=5 cases=177 s6_settle=32`, rc 0. All 105 prior cases are
  retained.

## Gates on ed48b0ee (`qual/gates/`)

All passed:
- the D2 self-test;
- `cargo test --test d2_publish_race_checker` (3/3);
- `cargo test --test doc_fragmentation_guard` (7/7);
- the five lib tests that `include_str!` the edited docs (5/5, 6890 filtered out);
- `cargo fmt --check`;
- the seven source/doc guards (`check-{contract-doc-enforcement,current-contracts,
  kernel-arch-boundary,proc-vfs-codec-freeze,service-arch-boundary,service-domain-ownership,
  tid-allocation-policy}.sh`);
- `grade-vfs-fd-witness.py --self-test`.

Scope (`gates/scope.txt`): `git diff --name-only d6ef864c ed48b0ee` lists only:
- `doc/AI_AGENT_RULES.md`;
- `doc/IPC.md`;
- `scripts/check-d2-publish-race.py`;
- `scripts/fixtures/README.md`;
- `scripts/fixtures/d2-publish-race/aarch64-queued-reply.txt`;
- `tests/d2_publish_race_checker.rs`.

No kernel, runtime, ABI, logging, workload, smoke-exclusion or other grading-rule change.

## Coverage limits

- **Error A has no archived occurrence.** The corpus has 0 refused (`settled=0`) or released
  direct terminals. The false acceptance is shown on mutated evidence only: C1–C3, C8 and C9 on
  the three real port fixtures plus the synthetic trace. The replay shows the repair changes no
  archived verdict through that path.
- **The queued route** answers one raced call in the whole corpus: race 916787. The other queued
  rules (wrong generation or responder, duplicates, mixed routes, unreadable fields, woken≠0) are
  proven on controls only.
- **The IPC-ROLLBACK1 boots** have no publish race, so they show only that the candidate does not
  disturb a race-free boot.
- **Unchanged rules.** Rules B, F, D, S1–S5, W, Q, O and U are untouched except where S6 feeds
  them. The 75 defect and 4 unverified archived verdicts are unchanged. By the candidate's rules,
  the 75 defects are:
  - 67 F only: whole-smoke logs whose shell xtrace quotes the `IPC_RECV_BLOCK_SPLIT_FAILED_CLOSED`
    pattern;
  - 10 F+S5+S6: whole-smoke logs with 25, 26 or 52 races, in which one record (index,
    generation) recurs as the logged runs restart;
  - 6 S4: four `boot.log.gz` and two `core-smoke.log.gz`.

  The checker is meant to grade one boot's log; these files are not that input. Their verdicts
  are identical under both checkers, and they are not re-adjudicated here.
- **`tools/d2_controls.py`** cannot read a fixture whose enqueue prints after the race. It was not
  modified, because it is IPC-SEAL1's archived tool.
