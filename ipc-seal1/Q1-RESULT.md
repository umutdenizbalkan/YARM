# IPC-SEAL1 — Q1 result

**PASS**, one run, 68 s wall. Started 19:53:59 UTC on candidate
`3b26ef59630f995cfd4041d6e8b7551d114337e9` (baseline `ddcfb4f9`). Runner: `tools/q1.sh`.
Raw log: `q1/RUN.log`. Per-check lines: `q1/RESULTS.txt`. No check was re-run.

| id | verdict | observed |
|---|---|---|
| Q1.1 | PASS | hosted `--lib` filters: direct_ack_store 17, direct_ipc_counters 7, direct_ack_census 11, terminal_ownership 31, direct_disposition 9, direct_eligibility 27 passed; 0 failed (`q1/H_*.log`) |
| Q1.2 | PASS | `cargo test --test d2_publish_race_checker` rc=0; `--self-test` `result=ok synthetic=49 fixtures=4 cases=105` |
| Q1.3 | PASS | 37/37 boots extracted, 0 truncated records, every recomputed `ok()` condition equals the printed flag in all 30 attested boots, 7 quiet boots MISSING with `KCONSOLE_MODE mode=quiet` |
| Q1.4a | PASS | 9 NR 6 `no_orphaned_lease` failures. Each has excess > 0, \|excess − (consume − rel_after_consume)\| ≤ 1 and excess ≤ `TO_BUFFERED`. Every passing boot has excess 0. |
| Q1.4b | PASS | 4 NR 7 `terminals_balance` failures. In all 30 attested boots the terminal over-count equals the `REFUSED_PRE_LOCK … reason=` count. |
| Q1.4c | PASS | 5 `fuses_clear` failures, each with a named nonzero fuse |
| Q1.5 | PASS | S6 gaps exactly C1/C2/C3/C8/C9 on aarch64, riscv64 and x86_64 fixtures; none on the cap fixture |
| Q1.6 | PASS | M2 `excess=1 consume-rac=1`; M4 `endpoint_live=1 stale_descriptor=1`; 20,000 interleavings, 177 orphan runs, 0 violations |
| Q1.7 | PASS | candidate diff = `doc/IPC_SEAL_AUDIT.md`, `doc/KERNEL_UNLOCKING.md`; the seven `doc/YARM_*.md` untracked |

**Consistency.** The audit's tables (`doc/IPC_SEAL_AUDIT.md` §5) were spliced from the pre-Q1
extraction. Regenerated from `q1/sample` they are byte-identical (`q1/TABLES.md`). The
pre-Q1 `d2/S6_CONTROLS.tsv` is also byte-identical to `q1/S6_CONTROLS.tsv`.

**What Q1 does not qualify.** No repair exists, so none is qualified. The frequency of IPC-SF01,
the cause of IPC-SF05 and the quiet profiles' counters remain unknown (audit §14). No QEMU boot,
full workspace test or image rebuild was run.
