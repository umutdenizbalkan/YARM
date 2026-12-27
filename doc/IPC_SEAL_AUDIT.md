# IPC-SEAL1 — why `IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL` fails

Audit only. Baseline `ddcfb4f9`. No kernel, runtime, ABI, scheduler, smoke script, grader, D2
checker or fixture was changed, and no boot ran. Evidence branch `wip/ipc-seal1-evidence`
(`ipc-seal1/`): tools, model, controls, outputs, the Q1 predeclaration and result, and a SHA-256
manifest. Archived boots were streamed from git and not copied.

> **Erratum (IPC-LEASE1).** The counts below are corrected by a recount of `ipc-seal1/q1/sample.log`
> and `TABLE.tsv` at `6b04fe28`: 37 boots, **31** printed seals (17 pass, **14** fail), **6**
> missing. The text said 30 attested and 7 missing. Separately, Q1.3's "every recomputed `ok()`
> condition equals the printed flag" does not cover two conditions:
> - `eligibility_balances` needs `eligible` and `declined_ineligible_mode`, and the quiescent
>   lines print neither.
> - `terminals_mutually_exclusive` needs the crossed-terminal count, which the quiescent lines do
>   not print.
>
> `seal_extract.py` took both from the printed flags. The verdicts and findings are unchanged, and
> the evidence branch is untouched. Details: `wip/ipc-lease1-evidence`,
> `ipc-lease1/seal1-erratum/ERRATUM.md`.

## 1. Executive summary

The seal is not failing for one reason. In 37 archived boots across three ports it fails in
**14 of 30 attested boots**, through four independent mechanisms:

| # | first failing `ok()` condition | where | cause | class |
|---|---|---|---|---|
| 1 | NR 6 `no_orphaned_lease`, by EXCESS | every P2_verbose and T_settle boot, all three ports | `DirectAckStore::restore` re-arms a consumed lease and counts nothing | B, accounting (IPC-SF02) |
| 2 | NR 7 `terminals_balance` | every W_fd and W_life boot, all three ports | `nr7_refuse_preflight` charges `preflight` and then `failed` for one trap | B, accounting (IPC-SF03) |
| 3 | `fuses_clear` (`not_committed`) | W_1b x86_64 (first failure); also T_settle x86_64 and history P2 x86_64 behind their first failure | a waiter removed while its lease was still Reserved: a race the store documents as handled | E, diagnostic (IPC-SF04) |
| 4 | `fuses_clear` (`endpoint_live`, `duplicate_release`) | T_settle x86_64 and aarch64 | `endpoint_live`: a lease re-armed AFTER its server left (IPC-SF01). `duplicate_release`: unresolved (IPC-SF05) | A and F |

**One genuine ownership defect was found (IPC-SF01, High).** The NR 6 drain restores a consumed
acknowledgement by publication sequence alone (`ipccall_direct_txn.rs:146-149` →
`direct_ack_store.rs:1006`). If the server's waiter was removed between the settle check
(`ipccall_direct_txn.rs:345`) and the restore, `release` found the slot `Consumed` and left it
unchanged (`direct_ack_store.rs:944-948`). The restore then resurrects a lease describing a
receive that no longer exists.

The archived q4 T_settle_x86_64 boot shows the whole chain (§9.1):
1. A claim-lost NR 6 restored a lease after a competing NR 1 delivery had removed server 10002's
   waiter.
2. 10002's next receive was refused its own lease (`IPCCALL_DIRECT_ACK_OVERWRITE_FUSE`).
3. The next NR 6 consumed the resurrected lease. It delivered into that next receive using the
   destination pointer and length the store had captured for the previous receive.
4. The buffers happened to be identical, so no wrong write occurred in that boot.

The same consume would write to a stale address, with a stale length bound, for any server whose
receive buffers differ between receives. The NR 7 drain has the same restore shape
(`ipccall_direct_txn.rs:1400-1402`); no NR 7 instance was observed.

The D2 secondary (§8) is confirmed. S6 counts `resolution=commit` as a commit without reading
`settled=`, which is the result of the commit CAS. Controls on all three real plain-reply
fixtures show the unmodified checker accepting `settled=0`, a missing `settled`, a malformed
`settled` and `settled=0 result=fail`. It also misreports a refused commit followed by a real one
as a duplicate. The capability path is correct. No `settled=0` occurs in any sampled boot.

## 2. The exact answer

"Why does qual-4/5 P2_verbose print `nr6_ok=0 nr7_ok=1 census_ok=1 result=fail`?"

The first false `ok()` condition is NR 6 `no_orphaned_lease`. It holds no orphan: the identity
`reserve == consume + release + cancel + live` is wrong by +3473…+3487. The left side lacks one
term per successful `restore`.

In qual-5 P2_verbose_riscv64, the excess is 3486 and `consume − rel_after_consume` is also 3486.
There are 3486 `IPCCALL_DIRECT_TO_BUFFERED reason=Some(RecordFull)` hand-offs and no claim
losses. Removing them gives (28368 − 3486) + 83324 + 0 + 13 = 108219 = `reserve`, exactly.
`IPCCALL_DIRECT_SPLIT_OK` equals 24882, which is `rel_after_consume`.

The trigger is the direct-to-buffered hand-off:
1. The ack is consumed at `syscall_split.rs:7888`.
2. The transaction declines `RecordFull` before claiming the receive (`ipccall_direct_txn.rs`, 4b/5).
3. `settle_lease_pre_claim` restores the lease because the server is still blocked.
4. The request goes to the buffered lane (`syscall_split.rs:7940-7963`), which delivers to that
   same blocked server. The waiter removal then `release`s the restored lease, so `releases`
   rises instead of `rel_after_consume`.

Every attempt reached exactly one terminal (`terminals_balance=1`), nothing leaked (census and
bijection exact, `live` equal to the census's waiters) and no delivery was lost or duplicated.
It is incorrect accounting, not a delivery defect, in that boot. It is not inherited noise
either: it has failed on every P2_verbose boot since at least VFS-SESSION1 (`7fcaee4b`, excess
3473). It is the same family as the probe misclassification repaired in 3A
(`KERNEL_UNLOCKING.md` "3A"), which that repair did not cover.

## 3. Inputs and method

| ref | content used |
|---|---|
| `5c4350e` `wip/vfs-ring1r-evidence` | qual-4 x86_64/aarch64/riscv64 and qual-5 riscv64: P1_quiet, P2_verbose, R1/R2/R3, T_settle, W_1b, W_fd, W_life, W_st1, S_core |
| `09adf0cf` `wip/storage-transport1-evidence` | history: qual-5 W_1b x86_64, W_st1 aarch64, S_core x86_64 |
| `7fcaee4b` `wip/vfs-session1-evidence` | history: qual-1 P2_verbose x86_64 |

**Identity.** The qual-4 boots record `source=clean:cb91330b…` and the qual-5 boots
`source=clean:3d4c3d5…`. Both are source-tree hashes whose `src/` tree is
`f3d67c0a…`, identical to `ddcfb4f9:src`. Every finding drawn from those boots is therefore about
today's kernel. The two history refs differ in `ipccall_direct_txn.rs`, `syscall_split.rs`,
`runtime.rs`, `boot/mod.rs` and `terminal_ownership.rs`, and are used for history only.

**Method.** `tools/seal_extract.py` reads one boot in a single streaming pass. It takes the last
record of each kind of the attestation family: QUIESCENT, QUIESCENT_FLAGS, ACK_QUIESCENT,
ACK_FLAGS, ACK_FUSES, WAITER_CENSUS, WAITER_BIJECTION, DISABLED_SEAL* and QUIESCENT_SEAL*.

For each record it then:
- checks every required field, so a truncated record is reported and never read as clean;
- recomputes each `ok()` condition from the printed numbers and compares it with the printed flag;
- counts the route markers that explain the numbers.

The original grade and binding of each boot are kept beside it (`sample/<id>.json`). Records
appearing more than once and the final line are reported, as truncation checks.

## 4. The contract

### 4.1 Producers and consumers

`DirectPathCounters` (`direct_ipc_counters.rs:60-92`) holds one set of counters per direction:
`REQUEST` is NR 6 and `REPLY` is NR 7. All increments are `Relaxed`; reads are `Acquire`.

| counter | producer(s) | meaning |
|---|---|---|
| `attempts` | `syscall_split.rs:7733` (NR 6), `:8901` (NR 7) | one per trap that entered the direct helper |
| `eligible` | `:7776`, `:9011` | passed the preflight |
| `declined_preflight` (+ `ineligible_mode`, `not_admitted`, `transfer_cap`, `arbitrated`) | `:7766-7775` (NR 6), `note_declined_preflight_reply` at `:8962` (NR 7) | refused before any mutation; **a terminal** |
| `declined_pre_transaction` | none on the current routes (kept for the balance) | terminal |
| `completed` | `note_disposition(Completed)`: `:7964`, `:8252`, `:8345`, `:8612`, `:8771`, `:9392`, `:9497`, `:9610`, `:10127` | terminal |
| `failed_by_code[*]` | `note_failed`: the NR 6 helper (`:7802-7881`), the buffered lane's `refuse` (`:8067`), delivery refusal (`:8506`), park refusal (`:8719`); NR 7 `nr7_refuse` (`:10183`), `nr7_refuse_preflight` (`:9710`), `:9095`, `:9296`, `:9465` | terminal |
| `legacy_fallback_after_decline` | `note_disposition(DeclinedBeforeMutation)`; no current route reaches it (both helpers divert the decline first) | terminal, must be 0 |
| `broad_entries` | `:7471` (NR 6), `:6531` (NR 7): the dispatcher fall-through | must be 0 |

`DirectAckStore` (`direct_ack_store.rs`) has one slot per endpoint index. Each slot holds a word
packing (generation, state); the states are Vacant, Reserved, Committed, Consumed and Released.

| edge | transition | counters |
|---|---|---|
| `reserve` 643 | Vacant/Consumed/Released → Reserved; refused from Reserved/Committed | `reserves++ live++`; refused: `endpoint_live_refusals++` or `capacity_refusals++` |
| `commit` 717 | Reserved → Committed, new `seq` | `commits++` |
| `cancel` 768 | Reserved → Vacant | `cancels++ live--` |
| `consume` 798 | Committed → Consumed | `consumes++ live--`. A probe of a spent slot counts `spent_probes` (3A). An entitled consumer of a spent slot counts `duplicate_consume`. A Released slot counts `crossed`. |
| `release` 921 | Committed (same waiter) → Released | `releases++ live--`. On Consumed: **no change**, `releases_after_consume++`. On Released: `duplicate_release++`. On Reserved: `not_committed++`. |
| `restore` 1006 | Consumed (same `seq`) → Committed | `live++`; **no counter** |

The consumer is `quiescent_verdict` (`direct_ipc_counters.rs:400-434`). Its only caller is
`maybe_emit_quiescent_attestation` (`:468-565`), which is called once, from the DebugLog
`INIT_IDLE_PARK_BEGIN` match (`syscall_split.rs:6808-6823`). There the independent census
(`direct_ack_lease_bijection`, `runtime.rs`) is computed first, from the waiter table and not the
counters.

### 4.2 Every `ok()` condition

| condition | definition | what it protects | legitimately nonzero/false when |
|---|---|---|---|
| `terminals_balance` | `attempts == preflight + pre_txn + completed + failed + fallback` | exactly one terminal per attempt | never; a mismatch is double counting (+) or a lost terminal (−) |
| `eligibility_balances` | `attempts == eligible + preflight && ineligible_mode <= preflight` | preflight partition | never |
| `completed_positive` | `completed > 0` | the production path ran | never in an enabled boot |
| `no_confinement_decline` | `not_admitted == 0` | oracle confinement off in production | never |
| `no_fallback_after_terminal` | `fallback == 0` | no trap taken twice | never |
| `reserve_resolves` | `reserve == commit + cancel` | every reservation resolved | a reservation in flight at the sampling instant (transient) |
| `no_orphaned_lease` | `reserve == consume + release + cancel + live` | every lease ended by one edge or still live | **as implemented, after any restore** (IPC-SF02); a transient in flight |
| `terminals_mutually_exclusive` | `crossed == 0` | no consume of a released lease | never |
| `watermark_bounded` | `hwm <= 256` | capacity | never |
| `fuses_clear` | capacity, endpoint_live, stale_generation, foreign_waiter, duplicate_consume, duplicate_release, not_committed all 0 | fail-closed refusals | `not_committed` by design (IPC-SF04); the others only on a defect |
| `no_broad_entry` | `broad_entries == 0` | no terminal broad dispatch | never |

`ack_live_zero` and `terminal_edges_balance` are reported but not required. The contract
deliberately allows **live leases held by blocked resident servers**, and the census proves them
legitimate: every eligible waiter has exactly one lease and every lease has exactly one waiter.
In every attested boot, `live` equals the census `live_leases` equals `waiters_current`. No
legitimately live lease was ever counted as an orphan.

The distinction the audit adds is that "orphaned" is the wrong word for both directions of the
`no_orphaned_lease` mismatch:
- **A deficit** would be a lease with no terminal edge: a real orphan or leak.
- **The observed excess** is a terminal edge counted for a lease that was then re-armed.

Neither the counters nor the seal line can tell the two apart.

### 4.3 Attempts, requests, deliveries

- An *attempt* is one trap.
- One *logical client request* can take several attempts. A claim-lost `WouldBlock` or a
  buffered-lane `waiter_ordering`/`no_delivery_owner` refusal returns `WouldBlock`, and user-space
  retries.
- NR 6 `completed` means an *accepted send*: delivered directly, enqueued, delivered to a blocked
  waiter by the buffered lane, or published as a parked sender. It is not a request delivery,
  because a buffered request is delivered later by the server's receive.
- NR 7 `completed` means a *committed reply*: payload delivered, queued reply committed, or
  capability reply settled.

The NR 6 / NR 7 counts are therefore not comparable as request/reply pairs. In P2_verbose
they differ by 4: 28514 against 28518.

## 5. Per-boot table: every `ok()` condition

Generated by `tools/doc_tables.py` from `q1/sample/*.json`. A cell is the printed flag; a
recomputation from the printed numbers agrees with every printed flag in every boot. For a
failing condition the cell adds:
- the terminal over-count (`term`);
- the lease excess (`orphan`);
- the nonzero fuses (`fuses`).

The seal column is `nr6_ok/nr7_ok/census_ok`.

| boot | dir | term | elig | done>0 | conf | fb | r=c+x | orphan | excl | hwm | fuses | broad | first failing | seal |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| q4 P2_verbose_aarch64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | **0** (+3485) | 1 | 1 | 1 | 1 | no_orphaned_lease | `0/1/1` fail |
| q4 P2_verbose_aarch64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q5 P2_verbose_riscv64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | **0** (+3486) | 1 | 1 | 1 | 1 | no_orphaned_lease | `0/1/1` fail |
| q5 P2_verbose_riscv64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q4 P2_verbose_riscv64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | **0** (+3487) | 1 | 1 | 1 | 1 | no_orphaned_lease | `0/1/1` fail |
| q4 P2_verbose_riscv64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q4 P2_verbose_x86_64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | **0** (+3473) | 1 | 1 | 1 | 1 | no_orphaned_lease | `0/1/1` fail |
| q4 P2_verbose_x86_64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q4 R2_verbose_aarch64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/1/1` ok |
| q4 R2_verbose_aarch64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q5 R2_verbose_riscv64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/1/1` ok |
| q5 R2_verbose_riscv64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q4 R2_verbose_riscv64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/1/1` ok |
| q4 R2_verbose_riscv64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q4 R2_verbose_x86_64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/1/1` ok |
| q4 R2_verbose_x86_64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q4 S_core_aarch64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/1/1` ok |
| q4 S_core_aarch64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q5 S_core_riscv64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/1/1` ok |
| q5 S_core_riscv64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q4 S_core_x86_64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/1/1` ok |
| q4 S_core_x86_64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q4 T_settle_aarch64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | **0** (+1005) | 1 | 1 | **0** (duplicate_release=1) | 1 | no_orphaned_lease | `0/1/1` fail |
| q4 T_settle_aarch64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q5 T_settle_riscv64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | **0** (+360) | 1 | 1 | 1 | 1 | no_orphaned_lease | `0/1/1` fail |
| q5 T_settle_riscv64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q4 T_settle_riscv64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | **0** (+256) | 1 | 1 | 1 | 1 | no_orphaned_lease | `0/1/1` fail |
| q4 T_settle_riscv64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q4 T_settle_x86_64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | **0** (+1030) | 1 | 1 | **0** (endpoint_live=1,not_committed=2) | 1 | no_orphaned_lease | `0/0/1` fail |
| q4 T_settle_x86_64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | **0** (not_committed=1,duplicate_release=1) | 1 | fuses_clear |  |
| q4 W_1b_aarch64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/1/1` ok |
| q4 W_1b_aarch64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q5 W_1b_riscv64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/1/1` ok |
| q5 W_1b_riscv64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q4 W_1b_riscv64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/1/1` ok |
| q4 W_1b_riscv64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q4 W_1b_x86_64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | **0** (not_committed=1) | 1 | fuses_clear | `0/1/1` fail |
| q4 W_1b_x86_64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q5 W_fd_riscv64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/0/1` fail |
| q5 W_fd_riscv64 | nr7 | **0** (+1) | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | terminals_balance |  |
| q4 W_fd_x86_64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/0/1` fail |
| q4 W_fd_x86_64 | nr7 | **0** (+1) | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | terminals_balance |  |
| q4 W_life_aarch64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/0/1` fail |
| q4 W_life_aarch64 | nr7 | **0** (+2) | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | terminals_balance |  |
| q5 W_life_riscv64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/0/1` fail |
| q5 W_life_riscv64 | nr7 | **0** (+2) | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | terminals_balance |  |
| q4 W_st1_aarch64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/1/1` ok |
| q4 W_st1_aarch64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q5 W_st1_riscv64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/1/1` ok |
| q5 W_st1_riscv64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q4 W_st1_riscv64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/1/1` ok |
| q4 W_st1_riscv64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| q4 W_st1_x86_64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/1/1` ok |
| q4 W_st1_x86_64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| ST1 q5 S_core_x86_64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/1/1` ok |
| ST1 q5 S_core_x86_64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| ST1 q5 W_1b_x86_64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/1/1` ok |
| ST1 q5 W_1b_x86_64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| ST1 q5 W_st1_aarch64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — | `1/1/1` ok |
| ST1 q5 W_st1_aarch64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |
| VS1 q1_P2_verbose_x86_64 | nr6 | 1 | 1 | 1 | 1 | 1 | 1 | **0** (+3473) | 1 | 1 | **0** (not_committed=1) | 1 | no_orphaned_lease | `0/1/1` fail |
| VS1 q1_P2_verbose_x86_64 | nr7 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | 1 | — |  |

No attestation (console-quiet; `KCONSOLE_MODE mode=quiet`): q4 P1_quiet_aarch64, q4 P1_quiet_riscv64, q4 P1_quiet_x86_64, q5 P1_quiet_riscv64, q5 R1_quiet_riscv64, q5 R3_quiet_riscv64.

| boot | dir | attempts | completed | failed | preflight | arbitrated | reserve | commit | consume | release | rel_after_consume | cancel | live | excess | consume−rac | TO_BUFFERED (RecordFull/WouldBlock) | CLAIM_LOST | REFUSED_PRE_LOCK answer/edge | OVERWRITE_FUSE |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| q4 P2_verbose_aarch64 | nr6 | 28508 | 28508 | 0 | 0 | 0 | 73758 | 73758 | 28378 | 48851 | 24893 | 0 | 14 | 3485 | 3485 | 3485 (3485/0) | 0 | 0/— | 0 |
| q5 P2_verbose_riscv64 | nr6 | 28514 | 28514 | 0 | 0 | 0 | 108219 | 108219 | 28368 | 83324 | 24882 | 0 | 13 | 3486 | 3486 | 3486 (3486/0) | 0 | 0/— | 0 |
| q4 P2_verbose_riscv64 | nr6 | 28514 | 28514 | 0 | 0 | 0 | 110569 | 110569 | 28055 | 85987 | 24568 | 0 | 14 | 3487 | 3487 | 3487 (3487/0) | 0 | 0/— | 0 |
| q4 P2_verbose_x86_64 | nr6 | 28508 | 28508 | 0 | 0 | 0 | 68762 | 68762 | 28433 | 43788 | 24960 | 0 | 14 | 3473 | 3473 | 3473 (3473/0) | 0 | 0/— | 0 |
| q4 T_settle_aarch64 | nr6 | 19821 | 19821 | 0 | 0 | 0 | 51520 | 51519 | 19374 | 33136 | 18369 | 1 | 14 | 1005 | 1005 | 1008 (996/12) | 12 | 0/— | 0 |
| q5 T_settle_riscv64 | nr6 | 19821 | 19821 | 0 | 0 | 0 | 73354 | 73354 | 18511 | 55190 | 18151 | 0 | 13 | 360 | 360 | 360 (353/7) | 7 | 0/— | 0 |
| q4 T_settle_riscv64 | nr6 | 19823 | 19823 | 0 | 0 | 0 | 73733 | 73733 | 17883 | 56093 | 17627 | 0 | 13 | 256 | 256 | 257 (253/4) | 4 | 0/— | 0 |
| q4 T_settle_x86_64 | nr6 | 19822 | 19822 | 0 | 0 | 0 | 45635 | 45633 | 19530 | 27119 | 18501 | 2 | 14 | 1030 | 1029 | 1030 (1024/6) | 6 | 0/— | 1 |
| q4 T_settle_x86_64 | nr7 | 19838 | 19804 | 16 | 18 | 18 | 45636 | 45633 | 19765 | 25854 | 19766 | 3 | 14 | 0 | -1 | — | — | 0/18 | 0 |
| q4 W_1b_x86_64 | nr6 | 119 | 119 | 0 | 0 | 0 | 265 | 264 | 118 | 136 | 118 | 1 | 10 | 0 | 0 | 0 (0/0) | 0 | 0/— | 0 |
| q5 W_fd_riscv64 | nr7 | 349 | 346 | 2 | 2 | 1 | 1426 | 1426 | 336 | 1079 | 336 | 0 | 11 | 0 | 0 | — | — | 1/1 | 0 |
| q4 W_fd_x86_64 | nr7 | 349 | 347 | 2 | 1 | 0 | 843 | 843 | 344 | 488 | 344 | 0 | 11 | 0 | 0 | — | — | 1/0 | 0 |
| q4 W_life_aarch64 | nr7 | 130 | 128 | 2 | 2 | 0 | 367 | 367 | 128 | 225 | 128 | 0 | 14 | 0 | 0 | — | — | 2/0 | 0 |
| q5 W_life_riscv64 | nr7 | 131 | 127 | 3 | 3 | 1 | 474 | 474 | 126 | 335 | 126 | 0 | 13 | 0 | 0 | — | — | 2/1 | 0 |
| VS1 q1_P2_verbose_x86_64 | nr6 | 28510 | 28510 | 0 | 0 | 0 | 68714 | 68713 | 28433 | 43739 | 24960 | 1 | 14 | 3473 | 3473 | 3473 (3473/0) | 0 | 0/— | 0 |

| boot | IPCCALL_PARK_SPLIT_PUBLISHED | U6 committed / reply-authority reclaimed | TERMINAL_CLAIM commit settled=1 | other TERMINAL_CLAIM | CAP_SETTLED committed=1 |
|---|---|---|---|---|---|
| q4 P1_quiet_aarch64 | 0 | 0 / 0 | 1 | 0 | 0 |
| q4 P1_quiet_riscv64 | 0 | 0 / 0 | 0 | 0 | 0 |
| q5 P1_quiet_riscv64 | 0 | 0 / 0 | 0 | 0 | 0 |
| q4 P1_quiet_x86_64 | 0 | 0 / 0 | 1 | 0 | 0 |
| q4 P2_verbose_aarch64 | 3 | 6 / 0 | 28367 | 0 | 42 |
| q5 P2_verbose_riscv64 | 3 | 6 / 0 | 28406 | 0 | 42 |
| q4 P2_verbose_riscv64 | 3 | 6 / 0 | 28367 | 0 | 42 |
| q4 P2_verbose_x86_64 | 3 | 6 / 0 | 28414 | 0 | 42 |
| q5 R1_quiet_riscv64 | 0 | 0 / 0 | 0 | 0 | 0 |
| q4 R2_verbose_aarch64 | 0 | 0 / 0 | 561 | 0 | 39 |
| q5 R2_verbose_riscv64 | 0 | 0 / 0 | 565 | 0 | 39 |
| q4 R2_verbose_riscv64 | 0 | 0 / 0 | 561 | 0 | 39 |
| q4 R2_verbose_x86_64 | 0 | 0 / 0 | 568 | 0 | 39 |
| q5 R3_quiet_riscv64 | 0 | 0 / 0 | 0 | 0 | 0 |
| q4 S_core_aarch64 | 0 | 0 / 0 | 44 | 0 | 14 |
| q5 S_core_riscv64 | 0 | 0 / 0 | 43 | 0 | 15 |
| q4 S_core_x86_64 | 0 | 0 / 0 | 44 | 0 | 15 |
| q4 T_settle_aarch64 | 3 | 6 / 0 | 19627 | 0 | 42 |
| q5 T_settle_riscv64 | 3 | 6 / 0 | 19703 | 0 | 42 |
| q4 T_settle_riscv64 | 3 | 6 / 0 | 19645 | 0 | 42 |
| q4 T_settle_x86_64 | 3 | 6 / 0 | 19704 | 0 | 42 |
| q4 W_1b_aarch64 | 0 | 0 / 0 | 105 | 0 | 14 |
| q5 W_1b_riscv64 | 0 | 0 / 0 | 103 | 0 | 14 |
| q4 W_1b_riscv64 | 0 | 0 / 0 | 102 | 0 | 14 |
| q4 W_1b_x86_64 | 0 | 0 / 0 | 103 | 0 | 14 |
| q5 W_fd_riscv64 | 0 | 0 / 0 | 318 | 0 | 18 |
| q4 W_fd_x86_64 | 0 | 0 / 0 | 326 | 0 | 18 |
| q4 W_life_aarch64 | 0 | 0 / 0 | 93 | 0 | 35 |
| q5 W_life_riscv64 | 0 | 0 / 0 | 92 | 0 | 34 |
| q4 W_st1_aarch64 | 1 | 2 / 0 | 407 | 0 | 21 |
| q5 W_st1_riscv64 | 1 | 2 / 0 | 404 | 0 | 21 |
| q4 W_st1_riscv64 | 1 | 2 / 0 | 409 | 0 | 20 |
| q4 W_st1_x86_64 | 1 | 2 / 0 | 411 | 0 | 21 |
| ST1 q5 S_core_x86_64 | 0 | 0 / 0 | 44 | 0 | 13 |
| ST1 q5 W_1b_x86_64 | 0 | 0 / 0 | 106 | 0 | 13 |
| ST1 q5 W_st1_aarch64 | 1 | 2 / 0 | 408 | 0 | 19 |
| VS1 q1_P2_verbose_x86_64 | 3 | 6 / 0 | 28406 | 0 | 42 |

**First failing invariant**, per failing boot, before any theory:
- NR 6 `no_orphaned_lease`: every P2_verbose (x86_64, aarch64, riscv64 ×2, history x86_64) and
  every T_settle (x86_64, aarch64, riscv64 ×2).
- NR 7 `terminals_balance`: every W_fd and W_life (x86_64, aarch64, riscv64 ×2).
- NR 6 `fuses_clear` (`not_committed=1`): q4 W_1b x86_64, whose NR 7 passes.
- Secondary fuse failures behind a first failure: T_settle x86_64 (NR 6 `endpoint_live=1
  not_committed=2`; NR 7 `not_committed=1 duplicate_release=1`), T_settle aarch64 (NR 6
  `duplicate_release=1`) and history P2 x86_64 (NR 6 `not_committed=1`).

## 6. Cross-architecture comparison

| workload | x86_64 | aarch64 | riscv64 (q4 / q5) | traffic signature |
|---|---|---|---|---|
| P2_verbose | NR 6 excess 3473 | 3485 | 3487 / 3486 | ~3.5k `TO_BUFFERED RecordFull`, 0 claim lost |
| T_settle | NR 6 excess 1030 + fuses (both dirs) | 1005 + fuse | 256 / 360 | RecordFull hand-offs plus 4–12 claim losses |
| W_fd | NR 7 +1 | not sampled | NR 7 +1 (q5) | 1 `REFUSED_PRE_LOCK … reason=` |
| W_life | not sampled | NR 7 +2 | NR 7 +2 (q5) | 2 such refusals |
| W_1b | fuse `not_committed=1` | ok | ok / ok | one removal-while-Reserved |
| R2_verbose, W_st1, S_core | ok | ok | ok | no hand-off, no answer-refusal |
| P1/R1/R3 quiet | absent | absent | absent | `console-quiet` suppresses `yarm_log!` |

The failures are workload- and traffic-specific, not architecture-specific:
- NR 6 fails wherever the RecordFull hand-off occurs. That is the reply-record pressure of the
  P2 and T_settle loops; the R2 run is shorter and never hits it.
- NR 7 fails wherever a reply is refused at the preflight with a reason: a dead caller in fd and
  lifetime tests.
- The fuse failures are concentrated on x86_64, which has the tightest cross-CPU interleaving in
  these boots. The single overwrite fuse is x86_64 only.

**Truncation.** No record in any attested boot was truncated or repeated, and every attested boot
has an `INIT_IDLE_PARK_BEGIN` line before the attestation. The quiet boots reach
`INIT_IDLE_PARK_BEGIN` but print nothing: `KCONSOLE_QUIET suppressed=N` lines replace the
`yarm_log!` family. Their seal is **unobserved**, not clean (IPC-SF10).

## 7. Route matrix

### 7.1 NR 6

From `note_attempt` (`syscall_split.rs:7733`) to the one terminal:

| # | route | charged | hand-off | state mutated | user-visible | post-work can change it |
|---|---|---|---|---|---|---|
| 1 | preflight decline (no current task / mode / admission / payload / transfer cap) `:7766-7775` | attempts, preflight | — | none | canonical error | no |
| 2 | eligible; `nr6_validate_in_broad_order` fails `:7802` | eligible, failed | — | none | that error | no |
| 3 | x86 SMP early `WouldBlock` `:7815` | eligible, failed | — | none | `WouldBlock` (retry) | no |
| 4 | inline/source fault/snapshot `:7848/:7864/:7881` | eligible, failed | — | none | error | no |
| 5 | no claimable ack `:7888` → buffered lane | eligible, then the lane's terminal | yes, uncounted | none before the lane | lane's | lane's |
| 6 | ack consumed, txn `Ok` `:7964` | eligible, completed | — | delivered, server enqueued | ok | no |
| 7 | ack consumed, txn `Failed` `:7964` | eligible, failed | — | rolled back (txn) | error | no |
| 8 | ack consumed, txn `DeclinedBeforeMutation` (RecordFull, WouldBlock incl. F3 claim lost, CallerGone, SendEndpoint, ReplyEndpoint, EndpointGenerationChanged, ServerCnodeMissing, MintFailed, LeaseNotClaimed) `:7940` | eligible, then the lane's terminal | **yes, uncounted**; lease restored if the server is still blocked, else discarded | lease re-armed (**no counter**: SF02; TOCTOU: SF01) | lane's | lane's |
| 9 | lane: reply-cap / caller-cnode refusal `:8087/:8095` | failed | — | none | error | no |
| 10 | lane: recv-v2 waiter → `nr6_deliver_to_blocked_waiter`: produced `:8612` | completed | drain copies, wakes | delivered | ok | receiver-side copy only; sender already answered |
| 11 | lane deliver: declined / error / resource refusal `:8506` | failed | — | compensated | `WouldBlock` or error | no |
| 12 | lane deliver: claim lost (VR1-F3) → continues to 13ff | (no charge at the loss) | — | none consumed | — | — |
| 13 | lane: record/mint/stash/framing refusal `:8173-8235` | failed | — | compensated | error | no |
| 14 | lane: `Enqueued` `:8252` | completed | wake | enqueued | ok | no |
| 15 | lane: `WaiterAppeared` → settled `Enqueued` `:8345` (VR1-F2) | completed | wake taken receiver | enqueued | ok | no |
| 16 | lane: settled `BehindSenders`/`QueueFull` → park | see 18 | — | — | — | — |
| 17 | lane: endpoint missing / incarnation / ordering / original-refuse | failed | — | compensated | error / `WouldBlock` | no |
| 18 | lane: `QueueFull` → `nr6_park_sender`; no drainer → `:8719` | failed | — | none | `WouldBlock` | no |
| 19 | park published `:8771` | **completed** | U6 drain commits the sender `Blocked` | stash | caller parked | **yes**: the U6 commit can refuse (`runtime.rs:12808-12814` → `ImmediateReturn`) and the caller then sees an error that was charged `completed` (IPC-SF08) |
| 20 | broad entry (dispatcher fall-through) `:7471` | broad_entries | — | — | — | must not happen |

Every route reaches exactly one charged terminal. In every attested boot NR 6 has
`terminals_balance=1` and `broad=0`. Leads 7733, 7938 and 8772 from the assignment are
confirmed as written. The handoff (row 8) is deliberately uncounted, which is right for the
terminal identity. The defect is in the lease identity: the hand-off re-arms a lease without
recording it.

Neither VR1-F2 (row 15) nor VR1-F3 (row 12, and the transaction's own 4c claim) breaks the
terminal identity; each charges once. F3 matters here differently: its transaction-side loss
(`IPCCALL_DIRECT_RECEIVE_CLAIM_LOST … result=admit`) feeds row 8 with `WouldBlock`, and that is
the path on which the release-before-restore race of IPC-SF01 was observed.

### 7.2 NR 7

| # | route | charged | user-visible |
|---|---|---|---|
| 1 | preflight decline, record not externally invokable (deterministic edge) `:8962`, `:8988-9007` | attempts, preflight | `WrongObject` |
| 2 | preflight decline, any other reason → `nr7_refuse_preflight` `:9009` → `answer` `:9710` | attempts, preflight, **failed** | the reason's canonical error |
| 3 | eligible `:9011` → validation / claim refusals `:9095`, `:9296`, `:9465`, `nr7_refuse` `:10183` | eligible, failed | error |
| 4 | txn `Ok` / committed outcomes `:9610` | eligible, completed | ok |
| 5 | txn `DeclinedBeforeMutation` → `nr7_settle_declined_transaction` `:9590` → queued commit `:10127`, or a refusal through `nr7_refuse` | eligible, completed or failed | ok / error |
| 6 | the cap-bearing settle `:9392`, `:9497` | eligible, completed | ok |

Route 2 is the only double charge. It is IPC-SF03, the "x86 nr7 `failed=2 preflight=2`" noted as
inherited in `KERNEL_UNLOCKING.md`'s VFS-LIFETIME1 record. Across every attested boot,
(terminal sum − attempts) equals the number of `IPCREPLY_DIRECT_REFUSED_PRE_LOCK` lines that carry
`reason=`, which only route 2 prints. Route 1 prints the same marker without `reason=` and
balances. That is why P2/T_settle, with 18–19 arbitrated route-1 declines, pass. The historical
NR 7 queued-reply repair at `:10127` charges exactly once and is intact.

## 8. Snapshot coherence

| question | answer |
|---|---|
| trigger | the first `INIT_IDLE_PARK_BEGIN` DebugLog (`syscall_split.rs:6808`), on whichever CPU init runs |
| `service_chain_healthy` | the literal `true` (`:6820`). It guarantees only that init finished spawning. Servers and clients keep running: P2_verbose_riscv64 prints 44k more lines after the attestation. |
| locks | none. Each counter is one `Acquire` load (`direct_ipc_counters.rs:400-434`); the census takes rank 3 and rank 2 one endpoint at a time. |
| other CPUs | keep reserving, consuming, releasing and restoring throughout |
| ack vs census instant | the census runs first (`:6809`), the counters afterwards (`:483-484`) |
| verdict vs printed | the printer re-reads every counter (`:628-635`); the verdict and the printed numbers are two samples. In 30 boots they never disagreed. |
| one-shot latch | `QUIESCENT_ATTESTED.swap` keeps the first sample, transients included, for the rest of the boot |

**Can it preserve a transient?** Yes, in principle:
- `reserve` increments `reserves` and then `live`. A reservation that lands between the
  verdict's load of `reserves` and its load of `live` makes `no_orphaned_lease` read +1.
- A release that lands between the loads of `releases` and `live` reads −1.
- The reply direction's `consume − rel_after_consume = −1` in four boots (VS1 P2 x86_64, T_settle
  x86_64/aarch64, W_1b x86_64), with excess 0, is exactly this skew, on a pair of counters the
  verdict does not use.

**Did a transient cause any observed failure?** No. Every failing value is structural:
- excesses of 256–3487 tracking the hand-off count;
- exact preflight double counts;
- monotonic fuse counters.

A ±1 skew could at most mask or mimic one unit. No model or reproducer was needed beyond
`tools/ack_model.py` to show that the identities hold at rest. The sampling question is
documented as IPC-SF06 and repaired by sampling, not by serializing IPC.

**Since IPC-SEAL2** this section describes the past: the verdict and the printed numbers are one record,
the census is taken between two equal readings, and a transient is `inconclusive` instead of latched. The
sampling proposed here (two equal reads) is not sufficient by itself, because a writer paused between its
exchange and its counts holds still for both; see `doc/IPC.md`, "The quiescent verdict".

## 9. The defect and the accounting, in detail

### 9.1 IPC-SF01: the observed resurrection (q4 T_settle_x86_64, `5c4350e`)

All of the following is in the raw boot log, filtered by endpoint 10 and tid 10002:

| line | event |
|---|---|
| 436237 | 10002 blocks on endpoint 10, `payload_ptr=0x7ffb1d9fc1f0 len=130 meta_ptr=0x7ffb1d9fd858`, `wait_gen=2125`; its ack is published |
| 436359-436364 | CPU 1: tid 10008's NR 1 plain send claims 10002's receive (`IPC_RECV_DELIVER_TO_WAITER`) |
| 436370 | CPU 0: tid 10014's NR 6 consumed the ack; its transaction lost the receive claim (`IPCCALL_DIRECT_RECEIVE_CLAIM_LOST server_tid=10002 … result=admit`); 10002 is still Blocked, so the settle decides "restore" |
| 436374-436376 | CPU 1 clears 10002's waiter and wakes it. The ack is `Consumed`, so `release` counts `rel_after_consume` and **leaves the slot Consumed** |
| 436377 | the NR 6 drain has returned: `IPCCALL_DIRECT_TO_BUFFERED … reason=Some(WouldBlock)`. The restore ran in between and matched the unchanged `seq` |
| 436384 | 10014's request is enqueued (`IPCCALL_QUEUED_SPLIT_OK`) |
| 436526-436533 | 10002 blocks again on endpoint 10, `wait_gen=2126`; `reserve` refuses: **`IPCCALL_DIRECT_ACK_OVERWRITE_FUSE slot=server`** (the slot is Committed, live) |
| 436562 | tid 10012's NR 6 consumes the resurrected lease: `IPCCALL_DIRECT_SPLIT_OK … server_tid=10002 endpoint=10`, delivered into the `wait_gen=2126` receive using the `wait_gen=2125` descriptor |

The seal reports the same event as `endpoint_live=1` (`fuses_clear=0`). The transaction copies
to `ack.payload_user_ptr` and `ack.meta_user_ptr` (`ipccall_direct_txn.rs:611`, `:627`).
`BlockedServerAck` carries no receive generation (`ipccall_direct.rs:280-302`). The incarnation
stamp names the task, not the receive, so membership checks pass for the next receive.
`direct_server_exact_still_blocked` cannot detect "a different receive of the same server".

The model reproduces the chain: `M4_release_before_restore` gives
`orphan_after_restore=1 endpoint_live=1 consumed_recv_gen=1 current_recv_gen=2 stale_descriptor=1`.
Across 20,000 random interleavings, every live Committed slot without a blocked server required
a release that observed Consumed followed by a restore of the same seq.

### 9.2 IPC-SF02: the restore is uncounted

The model's `M2` (RecordFull, restore, buffered delivery) gives `excess=1 consume−rac=1`. A
`restores` counter closes `reserve + restores == consume + release + cancel + live` in every
fixed and explored scenario.

In the archive (Q1.4a), every NR 6 `no_orphaned_lease` failure satisfies:
- excess > 0;
- |excess − (consume − rel_after_consume)| ≤ 1;
- excess ≤ `TO_BUFFERED`, since a discard restores nothing.

Every passing boot has excess 0. Some T_settle boots have excess < `TO_BUFFERED`
(1005/1008, 256/257). Those are the discards: hand-offs whose server had left.

## 10. D2 S6 (`scripts/check-d2-publish-race.py`)

| question | answer |
|---|---|
| what `resolution=commit` means | the producer *decided* to commit, from the transaction outcome (`syscall_split.rs:9534-9553`) |
| what `settled` means | whether `commit_reply_terminal_locked` won the `Reserved(owner) → Completed(owner)` CAS (`terminal_ownership.rs:520-535`). `settled=0` with `commit` means **no terminal was committed**: the cell was not this owner's `Reserved` (stale epoch, another claimant, recycled record). |
| is `settled=0` possible | yes, by construction (fail-closed CAS); no current path is known to produce it in a healthy boot |
| does `result=ok` prove commitment | no; it is a constant in the format string |
| does S6 accept insufficient evidence | **yes**: `:182` files any `resolution=commit` under `commits` and never reads `settled`, while the capability path (`:187`) requires `terminal_committed=1` |
| historical occurrences | none: every `IPCREPLY_DIRECT_TERMINAL_CLAIM` in the 37 sampled boots is `resolution=commit settled=1 result=ok` (counts in §5) |

`tools/d2_controls.py` loads the unmodified checker and mutates the raced record's S6 evidence
in each real fixture (`q1/S6_CONTROLS.tsv`):

| control | plain fixtures (aarch64, riscv64, x86_64) | contract | cap fixture |
|---|---|---|---|
| C0 committed + settled | ok | ok | ok |
| C1 `settled=1→0` | **ok** | defect | (C1c `terminal_committed=0`) defect ✓ |
| C2 `settled` missing | **ok** | defect or unverified | defect ✓ |
| C3 `settled=x` | **ok** | defect or unverified | — |
| C4 release instead of commit | unverified (U) ✓ | unverified | — |
| C5 duplicate commit | defect S6 ✓ | defect | defect ✓ |
| C6 wrong record generation | defect S6 ✓ | defect | defect ✓ |
| C7 plain and cap claim one terminal | defect S6 ✓ | defect | defect ✓ |
| C8 `settled=0 result=fail` | **ok** | defect | — |
| C9 a refused commit, then a settled one | **defect S6 (false "committed 2 times")** | ok | — |

The earlier report that a synthetic `settled=1→0` mutation was accepted is reproduced on all
three real fixtures. The checker's own self-test passes (105 cases) because none of its cases
varies `settled`.

**Smallest repair (proposal; the checker is not changed here).**
- At `:182`, count the line as a commit only when `resolution == "commit" and settled == "1"`.
- Collect `resolution=commit` with `settled == "0"` as refused commits. When the record has no
  other commit, S6 reports it as a defect: "commit refused".
- Treat a missing or malformed `settled` as **unverified** (U). It is undecidable evidence, not a
  pass.

**Validation plan:**
- Add C1, C2, C3, C8 and C9 as self-test cases on every plain fixture, and keep the existing 105.
- Replay the archived S6-bearing boots and confirm that no verdict changes, since every archived
  line is `settled=1`.
- Q1-class only: no boot is needed.

**Status (IPC-D2-SETTLE1).** The repair is implemented, together with the queued-reply route and
bound-responder attribution. It qualified offline on `ed48b0ee`: the controls above now give C1
and C8 defect, C2 and C3 unverified, and C9 ok. See `doc/KERNEL_UNLOCKING.md`, "IPC-D2-SETTLE1".
This audit record is otherwise unchanged.

## 11. Findings

Severity: High = can corrupt delivery or ownership; Medium = makes a production gate unusable or
wrong; Low = diagnostic. Confidence is in the stated root cause.

### IPC-SF01: a consumed NR 6 acknowledgement can be re-armed after its receive completed (A)

- **Severity:** High. **Confidence:** high on the mechanism (source, model, one archived
  instance); medium on how often a harmful variant occurs.
- **Source:**
  - `ipccall_direct_txn.rs:146-149` (drain restore), `:345-351` (settle check);
  - `direct_ack_store.rs:944-948` (release on Consumed changes nothing), `:1006-1032`
    (restore matches seq only);
  - `ipccall_direct.rs:280-302` (no receive generation in the ack);
  - the NR 7 twin at `:1400-1402`.
- **Where:** observed on x86_64 T_settle (q4). The mechanism is port-independent and needs only a
  cross-CPU removal inside the settle-to-restore window.
- **Evidence:** §9.1; `endpoint_live=1`; model M4.
- **Expected:** a lease is re-armed only while the exact receive it describes is still published.
- **Root cause:** a time-of-check/time-of-use window between `direct_server_exact_still_blocked`
  and `STORE.restore`. `release` leaves a Consumed slot unchanged, so the restore cannot see that
  the waiter has gone. In the claim-lost case the restore is also pointless, because the receive
  already belongs to the competing delivery.
- **Consequences:**
  - The server's next receive is refused its own lease.
  - The resurrected lease is consumed, and the payload and meta are written to the previous
    receive's addresses, with the previous receive's length bound. With identical buffers, as in
    every observed server, nothing goes wrong. With different buffers, the payload is written
    where the server no longer expects it and the receive reports a message its buffer never
    received.
  - The damage stays inside the server's own address space.
  - The seal's `endpoint_live` fuse fires.
- **Smallest repair:** make `release` on a Consumed slot retire it (Consumed → Released, still
  counting `rel_after_consume`), so a later `restore(seq)` finds Released and refuses. In the
  claim-lost branch, discard rather than restore.
  - Defence in depth, separate: carry the receive's `wait_gen` in `BlockedServerAck` and verify it
    in the transaction's membership step.
  - Apply the same change to the NR 7 store.
- **Negative control:**
  - A hosted race-hook test: consume, then release (AlreadyConsumed), then `restore(seq)` must
    return false, and the next `reserve` must succeed.
  - Reverting the release change must make it fail.
  - Model M4 must yield `stale_descriptor=0` under the repaired transition.
- **Closure scope:** hosted store and transaction tests; the T_settle family on three ports with
  `ACK_FUSES endpoint_live=0` and no `IPCCALL_DIRECT_ACK_OVERWRITE_FUSE`; a directed race witness
  is advisable, because the window is narrow.

### IPC-SF02: `restore` is not counted, so `no_orphaned_lease` fails by excess (B)

- **Severity:** Medium: it makes the seal fail on every P2_verbose and T_settle boot.
  **Confidence:** high.
- **Source:** `direct_ack_store.rs:1006-1032`; `direct_ipc_counters.rs:415-419`.
- **Where:** all three ports, whenever the RecordFull hand-off occurs.
- **Evidence:** Q1.4a over 9 failing boots; qual-5 P2 exact closure (§2); model M2.
- **Expected:** `reserve + restores == consume + release + cancel + live`.
- **Root cause:** the 3A repair reclassified spent probes but left the restore edge out of the
  identity.
- **Consequences:**
  - The seal fails without a defect.
  - A real orphan (a deficit) on a hand-off boot would be netted against the excess and hidden.
- **Smallest repair:**
  - Add `restores` to the store, incremented on a successful restore.
  - Use it in `no_orphaned_lease`; print it in `ACK_QUIESCENT`.
  - Mirror both in `tools`/graders that recompute the line.
- **Negative control:** a hosted test where restore without the counter fails the identity and
  with it passes. Reverting the counter must fail it.
- **Closure:** hosted counters/store tests; P2_verbose on three ports with `no_orphan=1`.

**Status (IPC-ACCOUNT1).** Repaired. `restore` counts each won re-arm, and `no_orphaned_lease` and
`terminal_edges_balance` credit it. `restores` is on a companion line, not in `ACK_QUIESCENT`, which
has no room for it. The verdicts above stand for the boots they describe.

### IPC-SF03: NR 7 preflight refusals are charged twice (B)

- **Severity:** Medium: the seal fails on every W_fd and W_life boot. **Confidence:** high.
- **Source:** `syscall_split.rs:8962` (preflight), `:9009` → `:9706-9721` (`answer` →
  `note_failed`).
- **Where:** all three ports, whenever a reply is refused at the preflight with a reason.
- **Evidence:** Q1.4b; `KERNEL_UNLOCKING.md` noted the x86 instance as inherited.
- **Expected:** one terminal per attempt.
- **Root cause:** the refusal helper's `answer` charges `failed`, as `nr7_refuse` does for
  post-preflight refusals, but its caller has already charged the preflight decline. Only the
  deterministic edge (`:8988-9007`) returns without a second charge.
- **Consequences:** the seal fails without a defect; the failed-by-code histogram double-reports.
- **Smallest repair:**
  - Drop `note_failed` from `nr7_refuse_preflight`'s `answer`, because the preflight bucket is
    already this attempt's terminal.
  - Or move the preflight charge into the edge and charge `failed` only. Either way, exactly one
    bucket.
- **Negative control:** a hosted counter test driving one `answer` refusal must keep
  `terminals_balance`. Restoring the double charge must fail it.
- **Closure:** hosted; W_fd and W_life on three ports with `terminals=1`.

**Status (IPC-ACCOUNT1).** Repaired as the first option: `preflight` is the attempt's one terminal.

### IPC-SF04: `not_committed` is a fuse for a race the store handles by design (E)

- **Severity:** Low–Medium: it fails the seal on W_1b x86_64. **Confidence:** medium. The comment
  at `direct_ack_store.rs:962-965` and `boot/mod.rs:7974-7982` (re-verify, then cancel) shows the publisher
  cancels. In every affected boot `not_committed ≤ cancel` and the census is exact. That the
  publisher's re-verify and commit are atomic with respect to waiter removal was not
  independently proved.
- **Repair:** report `not_committed` beside the fuses, as with 3A's `spent_probes`. Keep
  `reserve_resolves` (every reservation committed or cancelled) and the census as the guarantees.
- **Negative control:** a hosted race-hook test where removal while Reserved, then cancel, keeps
  the verdict ok. A removal while Reserved followed by a commit must still fail (census or
  `reserve_resolves`).
- **Closure:** hosted.

**Status (IPC-SEAL2).** Repaired, but not by dropping the fuse. `not_committed` mixed a probe, an entitled
consume and removals. Each is now its own class; only the probe and a removal whose reservation is then
cancelled are accepted. The verify and the commit are one IPC-lock section since IPC-LEASE1 (C5), which
answers the open question above. A commit after a removal is counted and fails.

### IPC-SF05: `duplicate_release` in T_settle (F, unresolved)

- **Observed:** NR 6 `duplicate_release=1` (q4 T_settle aarch64); NR 7 `duplicate_release=1` with
  `not_committed=1` (q4 T_settle x86_64).
- No marker records the release, so the cause is not established.
- Hypotheses: a second waiter-removal call for one waiter; or the removal of a waiter whose own
  reservation was refused, finding the previous waiter's Released slot.
- **Next step:** a marker on `AckRelease::AlreadyReleased` naming endpoint, generation and
  waiter. The census was exact in both boots, so no lease leaked.

**Status (IPC-SEAL2).** Explained by source and by deterministic tests, and repaired. The second hypothesis
is close: a delivery removes a waiter before its own receive is reserved, and the removal finds the ended
lease of the receive before it. That is `dup_other` (or `spent_other`). A second release of the same receive
is `dup_same` and still fails. Archived events that printed no marker stay inferred.

### IPC-SF06: the attestation samples an unsynchronized system at one instant and keeps it (C)

- **Severity:** Low. No observed verdict depends on it.
- **Evidence:** §8; the NR 7 `consume − rac = −1` skew.
- **Repair:**
  - Compute the verdict from ONE read set and print exactly that set.
  - Read the store's counters with a bounded re-read until two consecutive reads agree.
  - Sample the census at the same point.
  - No lock, no global serialization.
- **Closure:** hosted.

**Status (IPC-SEAL2).** Repaired; the contract is in `doc/IPC.md`, "The quiescent verdict".

### IPC-SF07: S6 counts a refused terminal commit as a commit (D)

As §10. **Severity:** Medium for a grader: a commit that did not happen would pass S6.
**Confidence:** high. Not historically triggered.

### IPC-SF08: NR 6 `completed` is charged before the parked sender is committed (B/E)

- **Severity:** Low. **Confidence:** high on source; frequency unknown.
- **Source:** `syscall_split.rs:8768-8774` charges `Completed`. The U6 drain can still refuse
  (`runtime.rs:12808-12814`, marker `U6_BLOCKING_SEND_REPLY_AUTHORITY_RECLAIMED`), returning an
  error to the caller.
- §5 gives the park and U6 counts per boot: parks were published (3 per P2_verbose and
  T_settle boot, 1 per W_st1 boot), and no sampled boot contains a refused park
  (`U6_BLOCKING_SEND_REPLY_AUTHORITY_RECLAIMED` = 0). The mis-charge is latent. More generally,
  NR 6 `completed` aggregates five different publications.
- **Repair:** charge the park terminal from the drain's disposition (Completed on
  `SenderCommittedBlocked`, Failed on `ImmediateReturn`), or add a `parked` bucket.

**Status (IPC-SEAL2).** Repaired: the proposal names its attempt and the drain charges the one terminal. A
refusal is forced in hosted tests; none has been seen live.

### IPC-SF09: the hand-off diagnostics cannot explain the lease numbers (E)

- `reason=Some(RecordFull)` covers two different refusals: link capacity (4b) and record
  reservation (5).
- Restore versus discard is not logged.
- `ACK_QUIESCENT` has no `restores`.
- **Repair:** a `restored=0|1` field on `IPCCALL_DIRECT_TO_BUFFERED`, distinct reasons, and SF02's
  counter.

**Status (IPC-ACCOUNT1).** Repaired. The link check answers `ReverseLinkUnavailable` and the record
reservation `RecordFull`. The line carries `rearm=rearmed|refused|none`, taken from the
transaction's own restore; one bit could not tell a refused restore from none attempted.

### IPC-SF10: console-quiet boots never show the seal (E)

- The family is `yarm_log!`, which `console-quiet` suppresses.
- P1/R1/R3 quiet boots carry no seal at all. Their absence was graded as expected; it must never
  be read as clean.
- **Repair:** emit the one-line `QUIESCENT_SEAL` with `yarm_log_always!`, leaving the detail lines
  quiet.

**Status (IPC-SEAL2).** Repaired by a new line, `IPC_DIRECT_SEAL_SUMMARY`; the old one keeps its text and
stays verbose. Quiet boots from before it remain unobserved.

## 12. Prioritized repairs and qualification scope

| order | repair | findings | qualification |
|---|---|---|---|
| 1 | release retires a Consumed slot; claim-lost discards; (then) receive generation in the ack | SF01 | hosted store/txn race tests with reverted-repair negative controls; T_settle ×3 ports (`endpoint_live=0`, no overwrite fuse); P2_verbose ×3; a directed claim-lost witness |
| 2 | `restores` counter in the lease identity and in `ACK_QUIESCENT` | SF02, SF09 | hosted; P2_verbose and T_settle ×3 ports reach `nr6_ok=1` |
| 3 | NR 7 preflight charged once | SF03 | hosted; W_fd and W_life ×3 ports reach `nr7_ok=1` |
| 4 | S6 reads `settled` | SF07 | checker self-test plus C1/C2/C3/C8/C9; archive replay; no boot |
| 5 | `not_committed` reported, not fused | SF04 | hosted |
| 6 | single-read-set sampling; quiet one-line seal; park charge at the drain | SF06, SF10, SF08 | hosted; one quiet and one verbose boot per port |
| 7 | `duplicate_release` marker, then diagnose | SF05 | one T_settle boot per port |

Orders 1 to 4 were done by IPC-LEASE1, IPC-ACCOUNT1 and the D2 settlement work, 5 to 7 by IPC-SEAL2.

Repairs 2 and 3 are accounting-only and could land together. Repair 1 changes ownership and
deserves its own stage.

## 13. Does any finding block the SMP placement repairs?

**IPC-SF01 does, in the sense that matters.** SMP-PLACEMENT1's roadmap spreads servers and
clients across CPUs, which multiplies exactly the cross-CPU removal-versus-restore interleavings
that produce it. It should be repaired before, or as the first step of, placement work that moves
servers off CPU 0.

None of the others blocks placement:
- SF02 and SF03 make the seal fail regardless of placement. Placement qualification should judge
  the seal by its first failing condition, or after repairs 2 and 3, rather than by `result=`
  alone.

## 14. Unknowns

- How often IPC-SF01 occurs. One overwrite fuse in four T_settle boots, none in P2. Whether any
  current server varies its receive buffer between receives was not surveyed.
- The cause of IPC-SF05. *Closed by IPC-SEAL2.*
- Whether the publisher's re-verify and commit are atomic with respect to waiter removal
  (IPC-SF04). *Closed: one IPC-lock section since IPC-LEASE1.*
- The NR 7 restore window (the twin of SF01): the mechanism is identical; no instance was
  observed.
- The quiet profiles' counter values are unobserved. *Observable from IPC-SEAL2 on, as one summary line.*

## 15. Verification

The predeclared offline Q1 (`ipc-seal1/Q1-PREDECLARATION.md`) is recorded in
`ipc-seal1/Q1-RESULT.md`:
- targeted hosted tests;
- the D2 checker's integration test and self-test;
- the 37-boot extraction and its invariants;
- the S6 controls;
- the store model;
- the scope guard.

No QEMU boot, no full workspace qualification and no image rebuild was run.
