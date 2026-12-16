# IPC-ROLLBACK1 — Q1 result: PASSED

- Candidate `fe88e936c46e59852804e9d56990afa6cf8f4f1c`, baseline `0f5a7991`. Every step records
  `porcelain=0`.
- Predeclaration `PREDECLARATION.md`, pushed at evidence `b7556c76` before the run.
- Run window: 14:10:01Z → 14:40:51Z, **30 min 50 s**. Phase A (hosted) took about 8 min; Phase B
  then ran two parallel lanes for about 22 min. There were no retries.

## Phase A (hosted) — `A/STATUS`

| step | result | verdict |
|---|---|---|
| A1 lib | 6891 passed, 1 failed: inherited bl5b4 | PASS (predeclared exception) |
| A2 | `rollback1_` 8/8, `ipc_lease1` 24/24, store `lease1_` 7/7 | PASS |
| A3 | direct_ack_store 24, direct_ack_census 12, direct_ipc_counters 7, direct_eligibility 27, direct_disposition 9, terminal_ownership 31, ipccall_direct 29, reply_direct 1, direct_reply 37, reply_record 13, reply_cap 136, server_death 27, lock_order 4, scheduler 120. `exit_txn` and `server_reply_link` match 0 tests and are recorded as no coverage. | PASS |
| A4 | 47 integration targets; only the same bl5b4 failure (lib target); D2 checker passes | PASS |
| A5 / A6 / A8 | D2 self-test, 7 guards, `cargo fmt --check`, LEASE1 grader self-test: rc 0 | PASS |
| A9 | user-rt, ipc-abi, driver-servers, fs-servers, cp features rc 0; control-plane: only the two inherited `sup_l5b_*` / `sup_l6b_*` | PASS (predeclared exception) |
| A0 | on clean `0f5a7991`: bl5b4 fails; both control-plane tests fail | inherited, confirmed |

## Phase B (live) — `B/summary.txt`, `B/STATUS-*`

| step | rc | secs |
|---|---|---|
| B_core_x86_64 / timer-witness build / aarch64 / riscv64 | 0 / 0 / 0 / 0 | 23 / 19 / 17 / 22 |
| B1 x86_64 SMP1 core smoke | 0 | 61 |
| S_core strict SMP2 x86_64 | 0 | 904 |
| S_core strict SMP2 aarch64 | 0 | 13 (a full boot: 18 688 lines, `BOOT_COMPLETION result=complete`) |
| S_core strict SMP2 riscv64 | 0 | 905 |
| W_lease1 x86_64 SMP2 | 0 | 281: `IPC_LEASE1_WITNESS_VERDICT … windows=4 cross_cpu_windows=4 … result=ok` |

**R1** (`markers.txt`): `IPC_DIRECT_REQUEST_RECORD_RECLAIM_REFUSED` is 0 in all five live boots. **PASS**

**R2** (informational): `ENQUEUE_REJECTED`, `ENQUEUE_UNRECONCILED` and `SERVER_REPLY_LINK_REGISTER_FAIL`
are 0 in every boot. The NR 6 success path ran 57–59 times per boot (`IPCCALL_DIRECT_SPLIT_OK`). No
live boot reached a post-commit rollback branch. Those branches, and every competing owner, are
covered by the hosted tests only, as predeclared.

## Controls

`../nc/`: NC1 (old cancel) failed 6 tests and NC2 (index-only reclaim) failed 4, exactly the
predicted sets.
