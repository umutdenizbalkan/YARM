# IPC-LEASE1 Q2 qual-1 (candidate C4 `0e2bdbe7`): FAILED

Phase B started 2026-12-16T06:39:10Z. The stage is not delivered on C4: two required steps fail
under the predeclared rules, and one of them is an ownership failure.

| Step | rc | Verdict | Disposition |
|---|---|---|---|
| B_core riscv64 / x86_64 / aarch64 | 0 | pass | builds |
| B1 SMP1 x86_64 | 0 | pass | |
| S_core strict riscv64 | 0 | pass | |
| S_core strict aarch64 | 0 | pass | |
| S_core strict x86_64 | 1 (0 s) | no boot | D1, runner error |
| S_core strict x86_64 r2 | 0 | pass | the corrected run of D1 |
| T_settle x86_64 | 0 | smoke passes; **seal fails** | **D3, ownership failure** |
| T_settle aarch64 | 1 | **fail** (D2 STOP-SHIP) | **D2** |
| W_lease1 riscv64 | 0 | pass (4/4 windows) | |
| W_lease1 x86_64 | 0 | pass (4/4 windows) | run after D3 was found; for the record only |
| T_settle riscv64, P2_verbose ×3 | — | no verdict | D4 (container reclaim), then D5 (stopped) |
| W_lease1 aarch64, live NC1 | — | not run | D5 |

`seal_scan_qual1.txt` is the Addendum 1 scan of every finished boot. It reports
`ownership_failures=2`, both in T_settle x86_64 (D3).

## D1: S_core strict x86_64, runner error (no boot)

`phaseB.sh` built the x86_64 core artifacts without `timer-contract-witness`, which the strict x86_64
core smoke requires. Its artifact binding refused to boot (rc 1 after 0 s). No kernel ran. The
correction (`B_core_x86_64_timer_witness`, then `S_core_strict_smp2_x86_64_r2`) passed: rc 0,
D2 ok, seal clean.

## D2: T_settle aarch64, D2 S6 defect (STOP-SHIP)

`DEFECT S6: line 916787 tid=10006: record ('3', '261') owes a reply and none was committed`.

- Caller 10008 queued a call (`IPCCALL_QUEUED_SPLIT_OK … record_index=3 record_generation=261`,
  endpoint 21). It raced server 10006's receive block; the D2 unwind recovered.
- The server received it (`RESPONDER_BOUND`), then answered through the **queued reply** route:
  - `IPC_REPLY_QUEUED_AUTHORITY_RECLAIMED … caller_ok=1`;
  - `IPC_REPLY_QUEUED_SPLIT_OK … endpoint=22 woken=0`.
  The caller had not yet armed its reply terminal (NR 7 `QueueUnblocked`).
- The caller received the reply exactly once (`IPC_RECV_QUEUED_DELIVERED tid=10008 q=22/1/154`).
- S6 recognizes only direct terminal commits:
  - `IPCREPLY_DIRECT_TERMINAL_CLAIM resolution=commit`;
  - `IPC_REPLY_DIRECT_CAP_SETTLED terminal_committed=1`;
  - a caller exit.
  A committed queued reply (`commit_queued_reply_split`) is not counted. The trace is not lossy
  (`lost_records=0`), so this is a defect, not an unverified case.

**Not an ownership failure.**
- The call was queued, not direct: no acknowledgement was published, consumed or claimed for it.
- The queued-reply route is untouched by C1–C4 (`git diff 3b26ef59 0e2bdbe7` changes no NR 7
  routing, terminal or queued-reply code).

**Why it surfaced now.**
- A raced queued call that owes a reply is rare: 1 in all archived T_settle boots
  (x-qual-4, answered directly), and 1 here.
- Queued replies to calls scale with host load (`analysis/qreply_origin.txt`; replier 10006 →
  caller 10008, reply endpoint 22):

| Boot | Load | Queued replies |
|---|---|---|
| baseline `3b26ef59` aarch64 | 1–2 other jobs | 5 |
| baseline `3b26ef59` x86_64 | 3 jobs | 113 |
| C4 aarch64 | 4 lanes | 396 |
| C4 x86_64 | 4 lanes | 406 |

- NR 6 and NR 7 direct totals are identical to the archived boots. The routing is unchanged; only
  the reply's arrival relative to the caller's re-block differs.

**Disposition.**
- This is a D2 checker coverage gap: S6 does not recognize a committed queued reply. It is recorded
  as an open finding for IPC-D2-SETTLE1. This stage does not change the checker, and no D2 rule is
  weakened.
- The failed step stands. It is not replaced by a rerun.

## D3: T_settle x86_64, `endpoint_live=1` in both stores (ownership failure)

The smoke passed (rc 0, D2 ok). The production seal has:
- `IPC_DIRECT_PRODUCTION_ACK_FUSES dir=nr6 endpoint_live=1 not_committed=1`;
- `IPC_DIRECT_PRODUCTION_ACK_FUSES dir=nr7 endpoint_live=1 not_committed=1 duplicate_release=1`.

Addendum 1 fails the stage on any `endpoint_live` refusal.

**NR 6, server 10002, receive 114, endpoint 10.** In boot order:
1. `D2_RECV_WAITER_PUBLISHED tid=10002` (wait_gen 114).
2. Queued caller 10015's settlement finds the receiver blocked, takes its waiter and wakes it
   (`IPCCALL_QUEUED_SPLIT_SETTLED found=receiver_blocked woken=10002`). That removal's release meets
   receive 114's still-`Reserved` request-store slot:
   `IPC_DIRECT_ACK_RELEASE_ANOMALY store=request class=not_committed … rgen=114`.
3. The server's publication, which had already checked the live receive, **commits anyway**.
4. Receive 115's publication is refused: `IPCCALL_DIRECT_ACK_OVERWRITE_FUSE slot=server`.
5. Its release meets 114's live lease:
   `class=committed_other_receive seq=341 slot_rgen=114 … rgen=115`.

**NR 7, server 10006, receive 2216, endpoint 21.** The same order:
- `store=reply class=not_committed … rgen=2216`;
- `IPCREPLY_DIRECT_ACK_OVERWRITE_FUSE slot=caller` at 2217;
- `class=committed_other_receive seq=10437 slot_rgen=2216 … rgen=2217`.

**Root cause.**
- Both publication bodies reserved, verified the live receive in one rank-3 IPC-lock section, and
  committed **after leaving it**. A waiter removal landing between the verify and the commit found
  `Reserved` and could release nothing; the commit then published a lease for an ended receive.
- That is IPC-SF01 step H (an old acknowledgement blocks the next receive's publication), reached
  through the publication window instead of a delayed restore.
- The store's own comment claimed the commit "re-verifies the waiter identity under the IPC lock".
- The window predates IPC-LEASE1. Baseline `3b26ef59` T_settle x86_64 shows the same in-flight
  releases (`not_committed=5`), though not the overwrite in that boot.

**Repair: C5 `7aa2ea31`.**
- Verify and commit inside one IPC-lock section, the lock every waiter removal holds.
- The NR 6 and NR 7 regression tests fail under NC5 (C4's check-then-commit) on "no acknowledgement
  is claimable for a receive that no longer exists".

**The companion anomalies in this boot (IPC-SF05, each recorded).**
- `request not_committed rgen=114` and `reply not_committed rgen=2216`: the D3 removals meeting the
  in-flight reservation.
  - C4: harmful, because the commit followed.
  - C5: the commit is refused, because the removal precedes the locked section.
  - The class is still counted. It is not reclassified.
- `reply duplicate_other_receive seq=339 slot_rgen=113 … rgen=114` (the NR 7 `duplicate_release=1`):
  - receive 114's removal reached the reply store before 114's reply-store reservation existed;
  - it met receive 113's already-`Released` slot and changed nothing;
  - it is a release ahead of its own reservation, not a double release of one lease;
  - it is recorded, not suppressed.
- `committed_other_receive` ×2: the D3 overwrites themselves.

## D4: container reclaim at about 07:32Z

The session container was reclaimed while these steps ran: T_settle riscv64 (36 min in),
P2_verbose x86_64, aarch64 and riscv64. All were killed with no verdict. Their partial outputs (build
features and boot-log tails) are in `interrupted-0732/`.

## D5: lanes stopped after D3

Once D3 showed that C4 cannot qualify, the remaining C4 steps were stopped to save budget:
- T_settle riscv64 (rerun, killed mid-boot);
- P2_verbose ×3, W_lease1 aarch64 and the live NC1, which were not run.

W_lease1 x86_64 was already booting and finished (pass).

## Baseline diagnostics (`baseline-3b26ef59/`)

T_settle on `3b26ef59`, run only to compare routes:
- aarch64: rc 0, D2 ok.
- x86_64: rc 1, caused by the session's disk allowance running out during grading
  (`OSError: [Errno 28]`). This is an infrastructure failure with no verdict on the boot. The
  boot log was complete, and the D2 checker run on it separately reports ok.
