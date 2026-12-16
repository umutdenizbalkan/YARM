# IPC-ROLLBACK1 — baseline proof (before any production edit)

- Baseline (dev): `0f5a7991daab942858422f93e94c650907c53fb9`
- Test commit C1 (tests only, on `wip/ipc-rollback1`): `465fc88e`
- Host: `cargo test --lib` (hosted, `RUST_MIN_STACK` from `.cargo/config.toml`), `--test-threads=1`.

## Finding under test: IPC-LEASE1-N1

NR 6 (`ipc_call_direct_request_txn`) commits the reply record Reserved → Available at step (11),
before registering the reverse link (11b) and enqueuing the server (12). Every later failure calls
`cancel_direct_reply_record_split`, which acts only on a `Reserved` record, so the committed
record is left `Available` with no reverse link, no server capability, and nothing that delivers
or retires it until the CALLER exits (`exit_txn.rs` caller-record sweep).

## Commands

```
cargo test --lib rollback1_ -- --test-threads=1        > rollback1_baseline.txt          (rc 101)
cargo test --lib ipc_lease1:: -- --test-threads=1      > ipc_lease1_module_baseline.txt  (rc 101)
probe (probe_counts_source.rs, temporarily inserted, NOT committed)  > probe_counts_baseline.txt
```

## Result: CONFIRMED

| test | branch reached | baseline failure |
|---|---|---|
| `rollback1_a_link_failure_reclaims_the_exact_record` | (A) `Err(RecordCommitFailed)`, server Blocked, lease re-armed | record 0/1 still `Available` after the failure |
| `rollback1_b_recoverable_enqueue_rejection_reclaims_the_exact_record` | (B) `Err(EnqueueRejected(CpuOffline))` | record 0/1 still `Available` |
| `rollback1_b_repeated_recoverable_failures_never_consume_capacity` | (B) ×N | attempt **512** returns `Err(RecordFull)` with 512 live records — cumulative exhaustion of the whole table by one caller |
| `rollback1_c_unreconciled_rejection_reclaims_and_fails_closed` | (C) `Err(EnqueueRejectedUnreconciled(RefusedCurrent))` | record 0/1 still `Available` |
| `lease1_post_waiter_claim_rollback_restores_the_live_receive_lease` (baseline moved before the attempt) | (A) | `live_records` 1 ≠ 0 |

The other 15 `ipc_lease1::` tests pass on the baseline.

## Per-branch record counts (probe)

| branch | before | after failure | after retry | after reply | allocatable |
|---|---|---|---|---|---|
| A link failure | 0 | 1 (0/1 Available) | 2 | 1 (0/1 Available) | 511 / 512 |
| B recoverable | 0 | 1 (0/1 Available) | 2 | 1 (0/1 Available) | 511 / 512 |
| C unreconciled | 0 | 1 (0/1 Available) | — (server Runnable; terminal) | — | — |

No other owner reclaims the record during the retry or the reply. The leaked record names the
server as responder and its (revoked) provisional cap; the reverse link is gone, so server
teardown cannot find it; direct requests carry no reply timeout. Caller exit is the only
remaining owner.

## Reachability

- (A) is FORCED: the test occupies the server's single reverse link from the `waiter_claimed`
  hook. In production the link is probed before publication, so (A) needs a concurrent
  registration of a link for the same server between the probe and (11b).
- (B) uses the fixture's cfg(test) rehome to a present-but-offline CPU. In production the same
  recoverable reasons (offline / stale home, queue full, wake-only) come from real placement.
- (C) uses the cfg(test) post-copy membership injection on an online second CPU. In production it
  is a concurrent placement/dispatch of the receiver on SMP.
