# IPC-LEASE1 Q2 qual-2 (candidate C5 `7aa2ea31`): Phase B

Started 2026-12-16T10:19:00Z (`START2`); Phase B ended 2026-12-16T12:48:12Z (`END2`). Two lanes, at most two boots at a time (Addendum 2).
Every step records `head=7aa2ea316017 porcelain=0` (the live NC records `porcelain=1`, its patch).

| Step | rc | Secs | Verdict | D2 | Seal scan |
|---|---|---|---|---|---|
| B_core riscv64 / x86_64 / aarch64 | 0 | 19 / 18 / 22 | builds | | |
| B_core x86_64 timer-contract-witness | 0 | 20 | builds | | |
| B1 SMP1 x86_64 | 0 | 61 | pass | ok, 0 races | clean |
| S_core strict SMP2 riscv64 | 0 | 905 | pass | ok, 0 | clean |
| S_core strict SMP2 x86_64 | 0 | 904 | pass | ok, 0 | clean |
| S_core strict SMP2 aarch64 | 0 | 11 | pass | ok, 0 | clean |
| T_settle riscv64 | 0 | 3013 | pass | ok, 18 races recovered | clean |
| T_settle x86_64 | 0 | 844 | pass | ok, 78 races recovered | clean; 4 anomaly markers, Q1–Q3 |
| T_settle aarch64 | 0 | 822 | pass | ok, 24 races recovered | clean; one refused restore, Q4 |
| P2_verbose riscv64 | 0 | 4722 | pass | ok, 13 races recovered, `lost_records=1` | clean; L1 |
| P2_verbose x86_64 | 0 | 647 | pass | ok, 1 race recovered | clean |
| P2_verbose aarch64 | 0 | 683 | pass | ok, 0 | clean |
| W_lease1 riscv64 | 0 | 275 | pass, 4/4 cross-CPU windows | ok | clean |
| W_lease1 x86_64 | 0 | 288 | pass, 4/4 cross-CPU windows | ok | clean |
| W_lease1 aarch64 | 0 | 60 | pass, 4/4 cross-CPU windows | ok | clean |
| live NC1 x86_64 | 1 | 325 | **FAIL, as intended** | ok | `endpoint_live=4`, as intended |

"Clean" means `seal_scan.py` reports no ownership failure for the boot (`seal_scan.txt`). Its one
`OWNERSHIP_FAIL` line is the live NC's `endpoint_live=4`, which is intended. For every other boot:
- `endpoint_live=0` in both stores;
- `d <= 0` (no unaccounted reservation);
- NR 6 terminals balance; NR 7 over-count equals the pre-lock refusals (IPC-SF03, out of scope);
- census `receive_mismatch=0`, bijection ok.

`ack_accounting.txt` adds, per boot and store:
- `reserve = commit + cancel` holds exactly in every boot, including the live NC;
- census `live_leases = waiters_current` in every boot.

No step was re-run. No step lost its verdict to infrastructure.

## The D2 S6 shape did not recur

qual-1's D2 finding (a raced queued call answered by a committed queued reply, which S6 does not
recognize) did not appear: every D2 verdict is `ok`, `defects=0 unverified=0 lost_records=0`.

This does not show the checker gap is closed. The shape is load-dependent and rare. It stays an
open finding for IPC-D2-SETTLE1, and the checker is unchanged.

## Q1: T_settle x86_64, `request not_committed` + `reply duplicate_other_receive`, receive 130

Server 10002 (VFS), endpoint 10, boot lines 59988 and 59990. In boot order:
1. `D2_RECV_WAITER_PUBLISHED tid=10002`, receive 130.
2. Queued caller 10015 enqueues (`IPC_EP_ENQ q=10/1/21 sender=10015 kind=call`). Its settlement
   takes the waiter and wakes the server
   (`IPCCALL_QUEUED_SPLIT_SETTLED found=receiver_blocked woken=10002`).
3. That removal releases both stores for receive 130:
   - **request store, `not_committed`.** Receive 130's NR 6 reservation was in flight (`Reserved`).
     Nothing changes; the class is counted.
   - **reply store, `duplicate_other_receive seq=388 slot_rgen=129`.** Receive 130's NR 7
     reservation did not exist yet. The release met receive 129's already-`Released` slot and
     changed nothing.
4. Both publications then enter their IPC-lock section. The waiter is gone, so they **cancel**.

This is the qual-1 D3 interleaving. On C4 it ended in a commit for an ended receive and an
`endpoint_live` refusal at receive 131. On C5 it ends in cancels.

Evidence that nothing was committed:
- NR 6: `reserve 45821 = commit 45820 + cancel 1`.
- NR 7: `reserve 45821 = commit 45818 + cancel 3`. Receive 130's late reply reservation is the
  third cancel.
- No `committed_other_receive` and no `OVERWRITE_FUSE` anywhere in the boot.
- `endpoint_live=0` in both stores; census `live_leases=14 = waiters 14`, `receive_mismatch=0`.

**Disposition.** Both markers are recorded as IPC-SF05 classes, not suppressed and not
reclassified:
- `not_committed` is a removal meeting an in-flight reservation. It is harmless only because the
  locked section now refuses the commit (C5). `lease1_a_removal_before_the_publication_cancels_it`
  pins it.
- `duplicate_other_receive` is a removal reaching a store before its own receive's reservation.
  It meets the previous receive's `Released` slot and changes nothing. It is not a double release
  of one lease. qual-1 D3 had the same companion (rgen 113/114).
  It is the boot's NR 7 fuse `duplicate_release=1`. The fuse is reported, not suppressed. Under
  Addendum 1 it is outside the ownership defect: no lease was released twice, and the
  `Released` slot it met was unchanged. It is recorded as an open IPC-SF05 finding for the next
  stage: a removal can reach a store before its own receive's reservation.

## Q2, Q3: T_settle x86_64, `reply not_committed`, receives 2115 and 2999

Server 10002, endpoint 10, boot lines 778598 and 1079336. Same shape for both:
1. The receive publishes (`D2_RECV_WAITER_PUBLISHED`).
2. Client 10008 sends a plain message to endpoint 10: `IPC_EP_ENQ q=10/1/564` and
   `q=10/1/721 sender=10008 kind=msg`.
3. The send boundary takes the waiter (`SCHED_WAKE tid=10002 undelivered_recv_v2=1`). Its
   reply-store release meets the in-flight NR 7 reservation: `not_committed`. The request-store
   release found the NR 6 lease already committed and released it normally (no marker).
4. The NR 7 publication's locked section finds no live receive and cancels. These are the other
   two NR 7 cancels.

**Disposition.** As in Q1: recorded, counted, harmless only because of C5's locked section.

## Q4: T_settle aarch64, one refused restore (no marker)

There are no anomaly markers or fuses. The counter identity still shows the repaired IPC-SF01
window being hit once in production:
- `d = reserve − (consume + release + cancel + live)` equals minus the number of re-armed
  direct-to-buffered restores. Each re-arm (IPC-SF02, out of scope) lets one reservation
  reach two terminal counts.
- This boot has 1058 `IPCCALL_DIRECT_TO_BUFFERED` hand-offs but `d = −1057`. Exactly one restore
  was refused: its slot was no longer `Consumed` with that sequence because the waiter's removal
  had retired it first.
- The witness calibrates the identity in the same build: W_lease1 has 4 hand-offs, all restores
  refused (`delayed_restore=refused`), and `d = 0`. The live NC1 has 4 hand-offs, all re-armed
  (`delayed_restore=rearmed`), and `d = −4`.
- Every other boot has `d = −(hand-offs)` exactly: T_settle x86_64 1169, riscv64 469; P2_verbose
  riscv64 3486, x86_64 3474, aarch64 3483.
- No new logging was added to name the refused restore (§5). The inference rests on the counters
  above.

**Disposition.** This is the IPC-SF01 race, handled as designed:
- no overwrite fuse, no `endpoint_live`;
- no stale delivery: D2 ok;
- census exact.

## L1: P2_verbose riscv64, two announced printk losses

The boot announces `PRINTK_RECORDS_LOST … count=1` twice (`total_dropped=2`), at lines 14877545
and 14877740 of 16.4 M. This is the BL5d mechanism: a genuine ring overwrite under the verbose
console, counted and announced. The neighbouring records are scheduler and receive-block trace.
- D2 attributes every race one-to-one: `unverified=0 defects=0`, so no D2 obligation is among the
  lost records.
- The seal, fuses, counters and census are printed once at quiescence, after the losses, and are
  complete.
- Every release-anomaly class has a counter: `endpoint_live`, `not_committed`,
  `duplicate_release` and `duplicate_consume` are 0. So no ownership marker can be among the lost
  records.
- `d = −3486` equals the 3486 printed hand-offs.
- The perf grader accepts the boot (`VFS_PERF_GRADE … result=ok failures=0`).

**Disposition.** Recorded. Not an ownership event, and no verdict depends on the two lost
records.

## `spent_probes` (reported, not a fuse)

Nonzero in the NR 6 store on S_core riscv64 and x86_64 (1 each), T_settle (riscv64 1149,
x86_64 133, aarch64 277) and P2_verbose (riscv64 290, x86_64 69, aarch64 74).
- A probe that finds a spent (`Consumed` or `Released`) slot returns `AckConsume::Spent`. It is a
  reported count, not a fuse (IPC-SEAL1 3A).
- Every entitled consumer of a spent slot would count `duplicate_consume`, which is 0 in every
  boot.

## IPC-SF02: the NR 6 seal deficit (out of scope)

The `d` deficit on T_settle and P2_verbose is the IPC-SF02 shape: a re-armed restore lets one
reservation reach two terminal counts. The deficit equals the re-armed restores exactly (Q4). It
stays separate, as required, and is never `d > 0`.

## Live NC1 x86_64 (FAIL, as predeclared)

Patch `N_live_NC1.patch` (NC1: release on Consumed does not retire), applied to C5 and booted
with the witness. The grader fails on the predeclared rule:
- all 4 windows: `a_state=consumed delayed_restore=rearmed`;
- B's publication was refused: `endpoint_live_refusals=1`, `b_lease_intact=0`;
- seal `endpoint_live=4`;
- `committed_other_receive=4` release-anomaly markers;
- `IPC_LEASE1_WITNESS_VERDICT … result=fail`.

The stale drain still delivered nothing (`delivered=0`, WouldBlock). That is consistent with
receive-generation binding (C3) holding independently of the store repair.
