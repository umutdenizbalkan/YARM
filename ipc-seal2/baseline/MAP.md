# IPC-SEAL2 baseline map (dev 8671981e)

Provenance of each fact: **S** source at the base, **L** archived log (commit and path given),
**T** a hosted test on the work branch.

## Writers and readers of the affected state

| State | Writers | Readers | Ordering at the base | Prov. |
|---|---|---|---|---|
| slot word (generation, state) | reserve, commit, cancel, consume, restore, retire, release, each one exchange | probe/claim, census, snapshot | AcqRel exchange, Acquire load | S |
| slot identity (endpoint generation, waiter, wait generation, seq) | the reservation's owner, after the word is `Reserved` | claim, release classification, census | Relaxed, published by commit | S |
| store counters | after the exchange that decided them | the seal only | Relaxed | S |
| `not_committed` | consume and release, both on `Reserved` | seal, `fuses_clear` | Relaxed | S |
| `duplicate_release`, class counters | receive-bound release | seal (total only); markers | Relaxed | S |
| NR 6/NR 7 path counters | the split routes, one attempt then one terminal | seal | Relaxed | S |
| waiter table | publisher, removal, displacement; all under the IPC lock | claim, publisher's verify, census | lock | S |
| `BlockingSendCommit` | NR 6 park, NR 1 park, in-lock producer | the U6 drain, once | per-CPU stash | S |

Consumers of the printed seal: three witness smokes, `grade-ipc-lease1-witness.py`,
`grade-vfs-perf.py` (quiet mode line), the RISC-V capacity test. (S)

## What was wrong

* **SF04/SF05.** One counter for four operations meeting `Reserved` (a probe, an entitled consume, a
  removal of the same receive, of another) and one for every second release; the seal refused both
  totals whole. `reserve` exposed `Reserved` before the identity was stamped, with wait generation 0. (S)
* **SF08.** `nr6_park_sender` charged `Completed` when it stashed the proposal; the drain could refuse
  it afterwards. NR 1 shares the drain and has no attempt. (S; the refusal itself only T)
* **SF06.** Census, then verdict, then a second set of counter reads for the printed lines; other CPUs
  running throughout; the verdict latched from the first sample. (S)
* **SF10.** Every seal line is `yarm_log!`, a dead branch under `console-quiet`. (S)

## The three failing boots (`wip/ipc-account1-evidence` c616fbd9, `ipc-account1/q2/B2`, T_settle in `B`)

| Boot, direction | not_committed, duplicate_release | cancel | Markers printed | Read directly | Inferred |
|---|---|---|---|---|---|
| P2_verbose NR 6 | 7, 5 | 12 | 4 not_committed, 4 duplicate_other_receive | 4, 4 | 3, 1 |
| P2_verbose NR 7 | 0, 0 | 12 | 8 spent_other_receive | 8 | 4 of an estimated 12 |
| T_settle NR 6 | 4, 2 | 6 | 4, 2 | 4, 2 | none |
| T_settle NR 7 | 5, 7 | 12 | 5, 3 | 5, 3 | 0, 4 |
| W_life NR 7 | 1, 0 | 1 | 1 | 1 | none |

In every printed marker the slot's waiter is the removal's waiter and its wait generation is exactly one
less (duplicate, spent), or the slot was a reservation not yet stamped (not_committed). (L)
The census is exact, 14 waiters and 14 leases, in all three. (L) What the unprinted events were is **not
established**: equal totals (7+5 = 12) are consistent with one cancel each and identify nothing.

## Rate against IPC-LEASE1 (`baseline/rates.txt`, by `rate.py`; x86_64 SMP2)

Events per 10 000 reservations, both classes together:

| Workload | IPC-LEASE1 (5ce5f7df) | IPC-ACCOUNT1 (c616fbd9) |
|---|---|---|
| T_settle NR 6 | 0.22, 0.22; its baseline binary 3b26ef59: 1.31 | 1.31 |
| T_settle NR 7 | 0.43, 0.65; its baseline binary: 0.44 | 2.62 |
| P2_verbose NR 6 | 0 | 0 and 1.74 (two boots, candidates 7e67bdd2 and 31a00e4e) |
| P2_verbose NR 7 | 0 | 0 and 0 |

**Bounded explanation.** The events are races between a publisher and the removal of its waiter. The same
workload gave 0.22 and 1.31 within IPC-LEASE1 itself, and two IPC-ACCOUNT1 boots of P2_verbose gave 0 and
1.74, so the spread between boots covers most of the difference between the stages; NR 7's 2.62 is above
every earlier value. One boot per cell, host scheduling not controlled, and the P2 image gained a larger
console ring in between: neither a higher underlying rate nor its absence can be concluded. Causation
stays open, and this assignment does not depend on it.
