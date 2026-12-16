# IPC-ROLLBACK1 — Q1 predeclaration (written and pushed before the qualifying run)

## Identities

| | commit |
|---|---|
| baseline (dev) | `0f5a7991daab942858422f93e94c650907c53fb9` |
| C1 tests (fail on baseline) | `465fc88e` |
| C2 focused repair | `1ffb09bb` |
| C3 primitive / claimed-reply tests + cfg(test) hook | `fe88e936` |
| **candidate (frozen)** | **`fe88e936c46e59852804e9d56990afa6cf8f4f1c`** |

The docs-only record (C4) follows qualification. It changes nothing under `src/`, `scripts/`,
`tests/`, `user/` or `Cargo.*`, and that is checked by diff before delivery.

## Controls (already run, on the candidate's exact source; outputs in `../nc/`)

| control | mutation | predicted | observed |
|---|---|---|---|
| NC1 | the old cleanup: `cancel_direct_reply_record_split` in place of the exact reclaim | A, B, B-repeat (RecordFull at 512), C, C-raced (the reply's reservation destroyed), LEASE1 post-waiter: 6 fail; primitives pass | 6 fail, 18 pass, exactly those |
| NC2 | the primitive reclaims by index alone | C-raced and the three primitive tests fail; the real-transaction tests pass | 4 fail, 20 pass, exactly those |

## Hosted (Phase A, `phaseA.sh fe88e936 0f5a7991`, clean detached worktree, `--test-threads=1`)

| step | verdict rule |
|---|---|
| A1 full lib | PASS iff the only failure is the inherited `bl5b4_riscv_terminal_fault_service_obligation::the_cell_derives_and_fails_by_name_rather_than_exempting` |
| A2 `rollback1_` (8), `ipc_lease1` (24), store `lease1_` (7) | all pass |
| A3 focused filters: direct_ack_store, direct_ack_census, direct_ipc_counters, direct_eligibility, direct_disposition, terminal_ownership, ipccall_direct, reply_direct, direct_reply, reply_record, reply_cap, server_death, exit_txn, server_reply_link, lock_order, scheduler | all pass (a filter matching 0 tests is recorded, not counted as coverage) |
| A4 integration (`--tests`) + D2 checker | only the same bl5b4 failure (`--tests` includes the lib target) |
| A5 D2 self-test, A6 seven guards + `cargo fmt --check`, A8 LEASE1 grader self-test | rc 0 |
| A9 user-rt, ipc-abi, driver-servers, fs-servers, control-plane feature checks | rc 0 |
| A9 control-plane lib | only the inherited `sup_l5b_crash_test_binary_and_staging_are_test_gated` and `sup_l6b_runtime_handoff_markers_and_guardrails_are_wired` |
| A0 | the three inherited failures fail identically on the clean baseline `0f5a7991` |

## Live (Phase B, `phaseB.sh fe88e936 x` and `phaseB.sh fe88e936 r` in parallel)

| step | verdict rule |
|---|---|
| B_core_{x86_64,aarch64,riscv64}, timer-witness build | rc 0 |
| B1 x86_64 SMP1 core smoke | rc 0 |
| S_core strict SMP2 on x86_64, aarch64, riscv64 | rc 0 (the smokes' own strict criteria, unchanged) |
| W_lease1 x86_64 SMP2 | rc 0 (the IPC-LEASE1 grader, unchanged) |
| R1 (`markers.sh`) | `IPC_DIRECT_REQUEST_RECORD_RECLAIM_REFUSED` = 0 in every live boot log |
| R2 (informational) | counts of `ENQUEUE_REJECTED`, `ENQUEUE_UNRECONCILED`, `SERVER_REPLY_LINK_REGISTER_FAIL`, `IPCCALL_DIRECT_SPLIT_OK` reported. A zero rollback count means that branch was covered only by the hosted tests, and is reported that way. |

There are no retries. A failure is dispositioned, not re-run until green. The D2 checker, the
census, the seals and the graders are unchanged.

Not run (proportionate, unrelated to this change): T_settle, P2_verbose, the riscv64 long runs,
the VFS matrix, benchmarks, W_lease1 on aarch64/riscv64, and live NCs.

## Coverage: hosted vs live

- Forced only in hosted tests: (A) link-registration failure (link occupied at the waiter claim),
  (B) recoverable rejection (cfg(test) rehome to an offline CPU), (C) unreconciled rejection
  (cfg(test) post-copy membership injection), the raced NR 7 claim (cfg(test) hook), armed cell,
  parked death, slot reuse, unrelated call.
- Live: the repaired code is on every NR 6 publication path, so the live runs show that the
  success path and the D2, seal and witness criteria are unchanged. Live boots are not expected
  to reach a rollback branch.
