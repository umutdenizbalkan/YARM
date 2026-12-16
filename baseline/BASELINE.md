# IPC-D2-SETTLE1 — both S6 errors reproduced on unmodified dev

Opening refs (2026-12-16T16:23:36Z):

| ref | commit |
|---|---|
| dev `claude/yarm-kernel-unlock-u0-f2zh8p` | `d6ef864c5faef1d3f5c0bcd9a562e26d349e8213` |
| main | `b81e03179fc8b5a0b069f9e5f5949a5b85888986` |
| `wip/ipc-seal1-evidence` | `6b04fe28e108654f1389ea9d30b76e8521d5e08c` |
| `wip/ipc-lease1-evidence` | `5ce5f7df8e8b081ad3a1d2086c99f454f935edd8` |
| `wip/ipc-rollback1-evidence` | `35d3d43e083b6d1dd4011825d9115330252fed30` |
| `wip/ipc-d2-settle1`, `wip/ipc-d2-settle1-evidence` | did not exist |

Checker under test: `scripts/check-d2-publish-race.py` at `d6ef864c` (unmodified).

## A. IPC-SF07: a refused direct commit is accepted (MUTATED evidence)

- Producer `src/kernel/syscall_split.rs:9572-9605`:
  - `resolution=` is the decision (`commit` or `release`) derived from the transaction outcome;
  - `settled=` is the return of `commit_direct_reply_terminal_split` /
    `release_direct_reply_terminal_split`, i.e. whether the terminal cell's
    `Reserved(owner) → Completed(owner)` CAS won;
  - `result=ok` is a constant in the format string.
- Checker `:179-182` files every `resolution=commit` under `commits` and never reads `settled`.

The harness `tools/d2_controls.py` is the IPC-SEAL1 tool, copied unchanged from `6b04fe28`
(blob `c05956da`). It was run on the dev tree, and its output `S6_CONTROLS_dev.tsv` is
byte-identical to IPC-SEAL1's `q1/S6_CONTROLS.tsv`. On each plain fixture (aarch64, riscv64,
x86_64):

| control | dev verdict | required |
|---|---|---|
| C1 `settled=1→0` | ok | defect |
| C2 `settled` missing | ok | unverified (or defect) |
| C3 `settled=x` | ok | unverified (or defect) |
| C8 `settled=0 result=fail` | ok | defect |
| C9 refused `settled=0` commit, then a settled one | defect S6 "committed 2 times" | ok |

That is 15 gaps. All of them are mutated evidence; no archived boot shows `settled=0` (see the
replay).

## B. IPC-LEASE1 qual-1: a committed queued reply is rejected (OBSERVED boot)

- Boot: `wip/ipc-lease1-evidence` `5ce5f7df`,
  `ipc-lease1/q2/B-qual1/T_settle_aarch64/boot.norm.log.gz` (blob `4a38417d6c61`, sha256
  `77e13abfaa529b433ea4c99fb66cff3bf533324350598a89e42055d4a078aa81`). It is streamed through
  `git show | zcat` and never modified.
- Dev checker: `verdict=defect races=42 recovered=41 defects=1 lost_records=0`, with
  `DEFECT S6: line 916787 tid=10006: record ('3', '261') owes a reply and none was committed`
  (`aarch64_qual1_baseline.txt`). This is identical to the original disposition D2.

The evidence for record 3/261 (`aarch64_qual1_record_3_261_lines.txt`):
- line 916789 `IPCCALL_QUEUED_SPLIT_OK tid=10008 endpoint=21 … record_index=3 record_generation=261`;
- line 916807 `IPC_RECV_REPLY_CAP_RESPONDER_BOUND reply_index=3 reply_gen=261 responder_tid=10006`;
- line 916873 `IPC_REPLY_QUEUED_AUTHORITY_RECLAIMED … replier_tid=10006 …`;
- line 916875 `IPC_REPLY_QUEUED_SPLIT_OK record_index=3 record_generation=261 replier_tid=10006
  endpoint=22 endpoint_generation=1 len=24 woken=0 result=ok`;
- line 916871 `IPC_EP_ENQ q=22/1/154 sender=10006 kind=msg`;
- line 917261 `IPC_RECV_QUEUED_DELIVERED tid=10008 q=22/1/154`.

Source: `IPC_REPLY_QUEUED_SPLIT_OK` (`syscall_split.rs:10128`) is printed only in the `Ok` arm
of `commit_queued_reply_split` (`runtime.rs:20699`). Its owner `commit_queued_reply_locked`
(`ipc_state.rs:2003`) checks the following in one rank-3 acquisition:
- the exact record `(index, generation)`;
- the record is `Available`;
- the record is bound to this replier `{tid, asid}`;
- the reply endpoint and its generation;
- the endpoint incarnation is live.

It then enqueues and moves the record `Available → Consumed`: the one-shot is spent. The marker
therefore proves the commit of that exact record by its bound replier. The checker at `:191-192`
reads the marker only as a "no-reply enqueue on endpoint X" (rule Q's unverified case), never
as an S6 commit.
