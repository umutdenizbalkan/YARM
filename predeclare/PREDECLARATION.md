# IPC-D2-SETTLE1 — qualification predeclaration

Written and pushed before any corpus replay of the candidate. The only runs before it were on
data that is not corpus: the candidate's own self-test and fixtures, the hosted test, the
settle-control comparison below, and a two-fixture runner smoke check (`replay.py` on the
candidate's `x86_64.txt` and `aarch64-queued-reply.txt` fixture blobs).

## Identities

| item | identity |
|---|---|
| baseline (dev) | `d6ef864c5faef1d3f5c0bcd9a562e26d349e8213` |
| baseline checker `scripts/check-d2-publish-race.py` @ d6ef864c | sha256 `1c895a8e00b36579d1431f3bea8b2b46fad4dcd6818a62d15e025a733f2f34a8` |
| candidate (`wip/ipc-d2-settle1`) | `f5dcfabd` (tree `d92d9f1d801aa197802179b48abbb4be1f76cce1`), the only commit on top of d6ef864c |
| candidate checker @ f5dcfabd | sha256 `0ba8996159225c04157f42554658741247751278a87b60f6efba6bb66f11a2a4` |
| corpus list `predeclare/corpus.tsv` | sha256 `7e22b4a1f8e7c643193012b4db357a00c95a060ebdf62ee239c8e756b3ef8e93` (1441 rows, 1144 unique blobs) |
| original failed boot | `wip/ipc-lease1-evidence` @ `5ce5f7df`, `ipc-lease1/q2/B-qual1/T_settle_aarch64/boot.norm.log.gz`, blob `4a38417d6c61376f8ea3ae30332ac3ca8d7af1cb`, sha256 `77e13abfaa529b433ea4c99fb66cff3bf533324350598a89e42055d4a078aa81` |

## Corpus

Every `.log` / `.log.gz` blob on these evidence branches at the commits given. These are
immutable references; each row of `corpus.tsv` records the blob id and the raw blob's SHA-256.
Logs without races replay as `races=0` under both checkers, so the selection is a superset
and selects nothing by outcome.

| branch | commit | files | unique blobs |
|---|---|---:|---:|
| `wip/ipc-d2-rule1-evidence` (archived D2 cases) | `3b209df1a01a84a03efe2e6c5aa6bde360cb7d87` | 361 | 261 |
| `wip/ipc-lease1-evidence` (includes the original failed boot) | `5ce5f7df8e8b081ad3a1d2086c99f454f935edd8` | 163 | 140 |
| `wip/ipc-rollback1-evidence` (includes all five IPC-ROLLBACK1 boots) | `35d3d43e083b6d1dd4011825d9115330252fed30` | 65 | 61 |
| `wip/storage-transport1-evidence` | `09adf0cf474262afb70e4a2254c3ff77f4b9a322` | 538 | 472 |
| `wip/vfs-lifetime1-evidence` | `42b1e460c90a7f7064e60a14100bb916e2b187e1` | 314 | 252 |

The five IPC-ROLLBACK1 boots are these files under `q1/B/`:
- `B1_smp1_x86_64.boot.norm.log.gz` (`4a0ce7c3`);
- `S_core_aarch64.boot.norm.log.gz` (`c9e72006`);
- `S_core_riscv64.boot.norm.log.gz` (`64bda40a`);
- `S_core_x86_64.boot.norm.log.gz` (`422ece71`);
- `W_lease1_x86_64/boot.norm.log.gz` (`75cded4b`).

The three-port S6 fixtures and the candidate's two route fixtures are
`scripts/fixtures/d2-publish-race/{x86_64,aarch64,riscv64,riscv64-cap-reply,aarch64-queued-reply}.txt`
at f5dcfabd.

## Commands

The working copies are `ds` (the candidate worktree at f5dcfabd) and `dsev/check_baseline.py`
(`git show d6ef864c:scripts/check-d2-publish-race.py`).

1. Corpus (already run, output committed):
   `tools/corpus_inventory.sh ds <branch>=<commit> …`, which writes `corpus.tsv`.
2. Replay: `python3 -I tools/replay.py ds dsev/check_baseline.py ds/scripts/check-d2-publish-race.py predeclare/corpus.tsv replay.jsonl 3`.
   - Each blob is streamed from git and gunzipped in memory; nothing is written to disk.
   - Both checkers' `check_text` produce verdicts, rule-tagged messages and per-race (line,
     receiver, record, recovered, sender).
   - The candidate's added keys `terminal` and `commit_line` are excluded from the attribution
     diff.
3. IPC-SEAL1 C0–C9 harness on the candidate: `python3 -I tools/d2_controls.py`, run on the
   candidate tree. This is the same tool that wrote `baseline/S6_CONTROLS_dev.tsv`.
4. Settle controls on both checkers, already run as the regression demonstration:
   `tools/settle_controls_vs.py ds/scripts/check-d2-publish-race.py {dsev/check_baseline.py|ds/scripts/check-d2-publish-race.py} <5 fixtures>`.
5. Gates, run on the candidate tree:
   - `python3 -I scripts/check-d2-publish-race.py --self-test scripts/fixtures/d2-publish-race/*.txt`;
   - `cargo test --test d2_publish_race_checker`;
   - `cargo fmt --check`;
   - the seven source/doc guards: `scripts/check-{contract-doc-enforcement,current-contracts,
     kernel-arch-boundary,proc-vfs-codec-freeze,service-arch-boundary,service-domain-ownership,
     tid-allocation-policy}.sh`;
   - the doc-reading hosted tests on the docs-only record, which run after the record commit;
   - `scripts/grade-vfs-fd-witness.py --self-test`;
   - a scope check: `git diff --name-only d6ef864c f5dcfabd` lists only the checker, its fixtures
     and README, the hosted checker test, and the two rule documents.

## Controls already observed (regression demonstration, `regression/`)

| judge | settle controls | match | gap |
|---|---:|---:|---:|
| candidate | 59 | 59 | 0 |
| baseline d6ef864c | 59 | 19 | 40 |

The 40 baseline gaps are the two errors and their consequences:
- C1, C8 and the other refused-commit cases are accepted, because `settled` is ignored;
- C2, C3 and the unreadable or contradictory fields are accepted;
- C9 is rejected as two commits;
- a commit by another replier is accepted;
- queued replies count as no reply. This gives false S6 on the real fixture and on `woken`, and
  wrong rules on the contradictory queued markers.
- Mixed-route and withdrawn-plus-queued duplicates are missed.

The baseline's 19 matches include the queued wrong-generation and wrong-replier controls. These
match only because the baseline counts no queued commit at all.

## Expected results

- Replay: **exactly one changed verdict**, on blob `4a38417d`, from `defect` to `ok`.
  - Its only S6 message, "record ('3','261') … none was committed" at race line 916787, clears.
  - That race's `recovered` goes from False to True. Candidate attribution: `terminal=reply_queued`,
    `commit_line=916875`.
  - No other verdict, message or race attribution changes.
- Every archived boot whose direct replies are all `settled=1` keeps its verdict. IPC-SEAL1
  found no `settled=0` in its 37 sampled boots; that coverage is not claimed for the rest of the
  corpus.
- Any other delta is unexpected. It will be investigated and dispositioned from the log's own
  lines. If the log cannot decide it, it is reported as unverified. No delta is suppressed, and
  no run is repeated to change an outcome.
- The candidate does not crash on any blob.
- `d2_controls.py` on the candidate: 0 GAP rows. C1, C8 → defect S6; C2, C3 → unverified;
  C9 → ok.
- Every gate in step 5 passes.

Qualification passes only if every expectation above holds, or every deviation is dispositioned
as a baseline error named in the assignment. It fails on any candidate crash or any unexplained
delta.
