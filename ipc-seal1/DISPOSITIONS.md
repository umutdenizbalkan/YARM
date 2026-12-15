# IPC-SEAL1 dispositions

All source references are at `ddcfb4f9`. All boot references are `sample/<id>.json` / `q1/sample/<id>.json`.

| id | class | disposition | evidence | source |
|---|---|---|---|---|
| IPC-SF01 | A, High | **genuine ownership defect**; not repaired (assignment is audit-only); repair first, before SMP placement | q4 T_settle_x86_64 boot lines 436237–436562 (`5c4350e`, `vfs-ring1r/evidence/qual-4/T_settle_x86_64/boot.log.gz`); `ACK_FUSES nr6 endpoint_live=1`; `ack_model.py` M4 | `ipccall_direct_txn.rs:146-149, 345-351, 611, 627, 1400-1402`; `direct_ack_store.rs:944-948, 1006-1032`; `ipccall_direct.rs:280-302` |
| IPC-SF02 | B, Medium | accounting defect; cause of every NR 6 `no_orphaned_lease` failure | Q1.4a (9 boots); qual-5 P2 exact closure; M2 | `direct_ack_store.rs:1006-1032`; `direct_ipc_counters.rs:415-419`; `syscall_split.rs:7888, 7940-7963` |
| IPC-SF03 | B, Medium | accounting defect; cause of every NR 7 `terminals_balance` failure | Q1.4b (4 failing boots; equality holds in all 30) | `syscall_split.rs:8962, 9009, 9706-9721` |
| IPC-SF04 | E | by-design race fused; first failure of q4 W_1b_x86_64 | `not_committed ≤ cancel` wherever nonzero; census exact | `direct_ack_store.rs:958-966`; `boot/mod.rs:7974-7982` |
| IPC-SF05 | F | **unresolved**: `duplicate_release=1` (q4 T_settle aarch64 nr6, x86_64 nr7) | no marker exists | `direct_ack_store.rs:950-954` |
| IPC-SF06 | C | latent sampling skew; caused no observed verdict | nr7 `consume−rac=−1` in 4 boots; printed flags agree with recomputation in all 30 | `syscall_split.rs:6808-6822`; `direct_ipc_counters.rs:400-434, 478-486, 628-635` |
| IPC-SF07 | D, Medium | grader gap, reproduced; not historically triggered | `S6_CONTROLS.tsv` C1/C2/C3/C8/C9; 0 `settled=0` in 37 boots | `scripts/check-d2-publish-race.py:179-188`; `syscall_split.rs:9532-9568`; `terminal_ownership.rs:520-535` |
| IPC-SF08 | B/E | latent mis-charge (park counted before the U6 commit); no refused park observed | park/U6 table in the audit §5 | `syscall_split.rs:8768-8774`; `runtime.rs:12808-12814` |
| IPC-SF09 | E | diagnostic gap | `TO_BUFFERED` cannot distinguish restore from discard (1008 vs 1005) | `syscall_split.rs:7944-7950`; `ipccall_direct_txn.rs` 4b/5 |
| IPC-SF10 | E | quiet profiles: seal unobserved, never clean | 7 quiet boots, `KCONSOLE_MODE mode=quiet`, no family records | `direct_ipc_counters.rs:553-563` (`yarm_log!`) |
| — | — | NR 7 restore window (twin of SF01) | no instance; no NR 7 overwrite fuse in any boot | `ipccall_direct_txn.rs:1349, 1369, 1400-1402` |
| — | — | the `RECEIVE_CLAIM_LOST` path restores a lease whose receive belongs to the competitor | observed as the SF01 trigger | `ipccall_direct_txn.rs` (4c) |
