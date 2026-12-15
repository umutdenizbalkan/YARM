# IPC-SEAL1 — Q1 predeclaration (offline; no QEMU, no workspace qualification)

Candidate: `wip/ipc-seal1` = `ddcfb4f9` + the doc-only audit commit. No kernel, runtime, script,
grader, checker or fixture is changed; Q1 therefore qualifies the AUDIT'S CLAIMS, not a repair.

Inputs (immutable, streamed from git; never copied):

| ref | what |
|---|---|
| `5c4350e` (`wip/vfs-ring1r-evidence`) | qual-4 ×3 arch, qual-5 riscv64 boots (`sample.tsv`) |
| `09adf0cf` (`wip/storage-transport1-evidence`) | history: qual-5 W_1b x86, W_st1 aarch64, S_core x86 |
| `7fcaee4b` (`wip/vfs-session1-evidence`) | history: qual-1 P2_verbose x86 |
| `scripts/fixtures/d2-publish-race/*.txt` @ candidate | the four real D2 fixtures |

Budget: ≤ 20 min wall. Every check runs ONCE; a failure is recorded, not retried.

| id | check | pass condition |
|---|---|---|
| Q1.1 | hosted lib tests, filtered: `direct_ack_store`, `direct_ipc_counters`, `direct_ack_census`, `terminal_ownership`, `direct_disposition`, `direct_eligibility` (`cargo test -q --lib -- --test-threads=1 <filter>`, own target dir) | every filter `test result: ok`, ≥1 test each |
| Q1.2 | D2 checker: `cargo test -q --test d2_publish_race_checker` and `scripts/check-d2-publish-race.py --self-test` over the fixtures | both ok |
| Q1.3 | `tools/run_sample.py` over `sample.tsv` | 37/37 rc=0; 0 truncated records; every recomputed `ok()` condition equals the printed flag; quiet boots report MISSING with `KCONSOLE_MODE mode=quiet` |
| Q1.4a | NR 6 `no_orphaned_lease` failures | in every failing boot: `excess = consume+release+cancel+live−reserve > 0`, `|excess − (consume − rel_after_consume)| ≤ 1`, `excess ≤ count(IPCCALL_DIRECT_TO_BUFFERED)`; in every passing boot `excess = 0` |
| Q1.4b | NR 7 `terminals_balance` failures | in EVERY attested boot: `(preflight+pre_txn+completed+failed+fallback) − attempts = count(IPCREPLY_DIRECT_REFUSED_PRE_LOCK … reason=)` |
| Q1.4c | `fuses_clear` failures | each is explained by a named nonzero fuse counter printed in `ACK_FUSES` |
| Q1.5 | `tools/d2_controls.py` (unmodified checker) | gaps are exactly C1, C2, C3, C8, C9 on each plain fixture and none on the capability fixture |
| Q1.6 | `tools/ack_model.py` (transcribed store state machine) | reproduces: restore ⇒ +1 excess and +1 `consume−rel_after_consume`; release-before-restore ⇒ a live lease with no waiter, an `EndpointAlreadyLive` refusal on re-block, and a later consume returning the departed receive's descriptor; a `restores` counter closes the identity in every explored interleaving |
| Q1.7 | scope | candidate diff vs `ddcfb4f9` is exactly `doc/IPC_SEAL_AUDIT.md` + `doc/KERNEL_UNLOCKING.md`; the seven `doc/YARM_*.md` remain untracked and unmodified |

A Q1 failure is reported as an unresolved invariant; it is not a reason to re-run or to edit inputs.
