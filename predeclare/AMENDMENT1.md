# IPC-D2-SETTLE1 — predeclaration amendment 1 (candidate ed48b0ee)

Written and pushed before the replay of `ed48b0ee`. It supersedes the candidate identity in
`PREDECLARATION.md`. Everything else there stands: the corpus, commands, expectations and pass
rule.

## Why the candidate changed

The replay of f5dcfabd started at 16:37:10Z. At the same time, step 3, the IPC-SEAL1 C0–C9
harness, was run on f5dcfabd. It passed with 0 GAP, but it showed C2c (`terminal_committed`
dropped from the capability settle) as `defect S6`. That contradicts the rule as the candidate
itself documents it (§14.3, the checker's S6 docstring): a reply-terminal line with a missing,
malformed, repeated or contradictory field is unverified, never a commit or its absence.

For the capability settle, f5dcfabd read a missing or non-0/1 `terminal_committed` as "no
commit". The producer (`runtime.rs` `IPC_REPLY_DIRECT_CAP_SETTLED`) prints it as a `u8`, so
only 0 and 1 are readable.

The replay was stopped at 16:38:10Z, after 153 of 1144 blobs.
- Its partial output is kept in `superseded/replay_f5dcfabd_partial.jsonl.gz`.
- In those 153 blobs it changed no verdict.
- It showed one message delta: blob `e7430e68`,
  `ipc-d2-rule1/evidence/dev/dev3-x86_64/smoke.log.gz`. That log is 26 concatenated runs of one
  x86_64 boot. Both checkers return `defect` with the same 107 findings. The 26 S6 "committed 26
  times (lines […])" findings differ only by the `, routes […]` suffix the candidate appends.
- It was not stopped because of a result. It was stopped because the candidate under test was
  wrong by its own rule.

## Candidate 2

| item | identity |
|---|---|
| candidate | `ed48b0ee5c26ebfab3fd5c6c43d565cfdede2f1e` (tree `beab27e77408e06218e32fb224f5eadcd5d8ea41`) = f5dcfabd + one commit |
| candidate checker @ ed48b0ee | sha256 `f6782ac3e7e586b8efc2534732f6bb7fcaeb711b978cd2e0b07c066a94089ca6` |

The change touches only the capability branch of `classify_terminal`:
- a missing or repeated required field, or `terminal_committed` other than 0 or 1, is now
  unreadable (unverified);
- `terminal_committed=0` is no commit, as before;
- `terminal_committed=1 result=ok` is a commit, as before.

It adds four capability-fixture controls: field missing, field malformed, committed reporting
failure, and an uncommitted settle followed by one committed settle.

## Runner change

`tools/replay.py` now marks a message difference as `wording_only` when the messages are
identical after removing the candidate's `, routes […]` suffix. Any other message difference
stays `messages`. Raw messages are still recorded in full. Every wording-only delta will be
listed.

## Pre-replay observations on ed48b0ee (not corpus)

- Self-test: `synthetic=81 fixtures=5 cases=177 s6_settle=32`, rc 0.
- Hosted `cargo test --test d2_publish_race_checker`: 3/3. `cargo fmt --check`: clean.
- Settle controls:

  | judge | controls | match | gap |
  |---|---:|---:|---:|
  | candidate | 63 | 63 | 0 |
  | baseline | 63 | 19 | 44 |

  The 4 new baseline gaps are on the capability fixture:
  - field missing → defect;
  - field malformed → defect;
  - committed with `result=fail` → ok;
  - an uncommitted then committed settle → verdict ok, but the baseline names no commit line.
- IPC-SEAL1 harness, `tools/d2_controls.py`:
  - Run on a tree with the ed48b0ee checker and the four fixtures it was written for. The tool,
    unchanged from IPC-SEAL1, assumes the call's enqueue prints before the race, and stops with
    `StopIteration` on the new queued fixture, where the enqueue prints after it on another CPU.
    C1–C9 are plain-reply controls; the queued fixture is covered by the settle controls.
  - Result: 36 controls, 0 GAP. C2c is now `unverified U`, inside its `defect_or_unverified`
    contract.

## Expected replay result (unchanged, restated)

- Exactly one changed verdict: blob `4a38417d`, from `defect` to `ok`. Race 916787, record
  ('3','261'), `terminal=reply_queued`, `commit_line=916875`.
- No other verdict, finding or attribution change.
- Wording-only deltas are allowed and listed; `e7430e68` is the one already known.
- The candidate does not crash on any blob.
