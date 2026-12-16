# IPC-LEASE1 Q2 qual-2 on C5 `7aa2ea3160176a41378f85197b347d0dabad1fda`: PASSED

Rules: `../PREDECLARATION.md` ("Acceptance (stage)", Addendum 1 and Addendum 2), pushed before
any qual-2 step ran.

**Wall time.** From 2026-12-16T10:19:00Z (`B2/START2`) to 2026-12-16T12:48:12Z (`B2/END2`):
**2 h 29 min 12 s**.
- Phase A and the hosted NCs ran alongside lane `rv`.
- Lane `rv` (riscv64) was the critical path: S_core 905 s, T_settle 3013 s, P2_verbose 4722 s,
  witness 275 s.
- The 20–90 min target was not met. The predeclaration warned that archived riscv64 T_settle and
  P2_verbose boots take 57–113 min each.
- qual-1 on C4 (failed) ran earlier, from 06:39:10Z. Its results are in `B-qual1/`.

| Phase | Result | Record |
|---|---|---|
| A (A1–A9) | pass. Only the predeclared pre-existing failures: bl5b4 (lib), and 2 control-plane tests. | `A2/RESULT.md` |
| Hosted NC1–NC5 | all fail on their intended assertions | `NC2/RESULT.md` |
| B: B_core ×3 + timer-witness build | pass | `B2/DISPOSITIONS.md` |
| B: SMP1 x86_64 core smoke | pass | |
| B: strict SMP2 core smoke ×3 | pass, D2 ok | |
| B: T_settle ×3 | pass, D2 ok (18 / 78 / 24 races, all recovered) | |
| B: P2_verbose ×3 | pass, D2 ok | |
| B: W_lease1 witness ×3 | pass, 4/4 cross-CPU windows each | |
| B: live NC1 x86_64 | fails as intended (`delayed_restore=rearmed`, `endpoint_live=4`) | |

**Acceptance (stage).**
- **No stale overwrite.** `DIRECT_ACK_OVERWRITE_FUSE` appears 0 times in every boot except the
  live NC (4).
- **`endpoint_live=0`** in every boot and in all three witnesses (`B2/seal_scan.txt`).
- **No stale-generation delivery or misplaced write.**
  - Every witness window reports `STALE_RESULT delivered=0 … b_lease_intact=1`.
  - `stale_generation=0` and `foreign_waiter=0` everywhere.
- **No double release or double consume.**
  - `duplicate_consume=0` everywhere.
  - The one `duplicate_release` (T_settle x86_64, NR 7) is a `duplicate_other_receive`: a
    removal met the previous receive's `Released` slot and changed nothing. It is dispositioned
    (Q1) and recorded as an IPC-SF05 finding, not suppressed.
- **Everything accounted for.**
  - `reserve = commit + cancel` in every boot and store.
  - `d ≤ 0`, and equals minus the re-armed restores (IPC-SF02 shape).
  - NR 6 and NR 7 terminals balance (`term_over=0` in every boot).
  - Census exact: `live_leases = waiters_current`, `receive_mismatch=0`, bijection ok
    (`B2/ack_accounting.txt`).
- **D2 clean.** Every verdict `ok`, `defects=0 unverified=0`.
  - P2_verbose riscv64 announces 2 lost printk records (L1). D2 still attributes every race.
  - qual-1's S6 shape did not recur. It remains an open finding for IPC-D2-SETTLE1.
- **Exactly-once delivery.**
  - Core and perf graders pass.
  - Witness `SEAL delivered=1` and `IPCL1_WITNESS_DONE rounds_ok=5` on all three ports.
- **Parked servers keep their leases.** Census `live_leases = waiters` at every quiescent seal.

**Ownership anomalies, each dispositioned in `B2/DISPOSITIONS.md`.**
- Q1–Q3: T_settle x86_64, `not_committed` ×3 and `duplicate_other_receive` ×1. All are removals
  that met an in-flight publication, which then cancelled in its IPC-lock section (C5).
- Q4: T_settle aarch64. One production restore was refused because the waiter's removal had
  retired the slot first: the IPC-SF01 window, handled.

**Overhead.** T_settle aarch64, baseline `3b26ef59` vs C5, same profile, verbose console:
- p50 statx 18.1 → 20.3 ms, read 19.5 → 19.9 ms, open 19.9 → 19.7 ms;
- inline sweep 5.31 → 5.15 ms, relay sweep 16.3 → 15.9 ms.

These are within host noise in both directions. C5 adds no lock acquisition: the commit CAS moves
into the IPC-lock section that already verified the receive. The x86_64 baseline perf file was
lost to the disk-allowance event (qual-1 baseline diagnostics).

`MANIFEST.sha256` lists every file under `A2/`, `NC2/` and `B2/`.
