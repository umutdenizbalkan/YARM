# CI-RESTORE1 evidence

Base `e5189770`, delivery branch `wip/ci-restore1`. `PREDECLARATION.md` was pushed before the candidate.

## Baseline: what each job checked at e5189770

Runs 52112273372 and 52112805843 (raw logs in `baseline/`), same shape in both.

| Job | Result | What it really checked | Cause |
|---|---|---|---|
| ci-workflow-enforcement | red | stopped at rg | missing tool |
| arch-boundary-check | GREEN | nothing (16 missing-rg lines) | missing tool read as "no match" |
| service-boundary-check | red | nothing | missing tool |
| service-domain-ownership-check | GREEN | nothing (7 missing-rg lines; retired `src/services` paths) | missing tool, stale paths |
| fs / driver / network / ui runtime-entrypoint | green | 1 test and `cargo check --bins` each | - |
| phase5-boundary-gates | red | stopped at rg; its compile checks were never reached | missing tool, hiding a product defect |
| tid-allocation-policy-gates | green | 4 tests | - |
| roadmap-readiness-check | red | nothing | missing tool |
| phase2-driver-gates | GREEN | 2 tests in 9 commands | stale names, empty selection |
| phase3-network-gates | GREEN | 1 test in 8 commands | stale names, empty selection |
| phase4-ui-gates | green | 5 tests in 6 commands | one stale name |
| phase4-ui-smoke-marker | red | ran display_srv into tee; rg missing | missing tool, hiding a check that could not pass (hosted `user_log!` prints nothing) |
| phase3-4-strict-runtime-gate | red | the same | the same |
| mount-failure-matrix-sim-gate | GREEN | 0 tests | names deleted with `src/kernel/sim.rs` |
| storage-contract-fast-lane | GREEN | 0 tests | tests moved to other packages |
| kernel-nofp-gates | green | 20 tests | - |
| core-profile | red | library only; 33 then 27 failures; 46 integration targets never reached | shared test state, one stale guard |
| posix-compat-profile | red | the same; 29 then 26 | the same |

core-qemu-smoke: its six jobs provision through `provision-nofp-tools.sh`, and its `rg` verify steps already fail without rg.

## Hosted suites

| Run (same revision, toolchain) | default | posix-compat |
|---|---|---|
| one process, parallel (CI's old form) | 39, 46 failures | 42, 47 failures |
| one process, serial | 1 (bl5b4, stale guard) | 1 (bl5b4) |
| one process per test | 1 (bl5b4) | 1 (bl5b4) |
| candidate, one process per test, all targets | 7362 of 7362 | 7362 of 7362 |

`results/repetitions.txt`: small groups sharing one resource (frame pool, per-CPU deferral slots) fail 10 of 10 runs in one process; the 103 tests that ever failed (CI's 58 and 45 more seen locally) pass 2060 of 2060 isolated runs. `suite-d-local` ends `result=fail` only because my ignored list had a wrong module path, corrected before the candidate; all 7362 tests passed.

## Controls

- `controls/original-guards.txt`: the original guards on a scratch export miss IPC_REGISTER_WORDS without rg, and an FS import in yarm-network-servers with rg.
- `controls/guard-controls-local.txt`: 64 controls of the repaired gates and the test runner.
- The sup_l6b guard carries nine controls that each remove one protection from an in-memory copy.

## Follow-ups (product, not changed here)

- `followups/compat-servers-errno.patch`: smallest fix for the compat crate. Applied to a scratch copy, the check passes. The errno choice belongs to the owner of that ABI.
- `followups/baseline_mount_plan_completes.rs`: init's baseline mount plan returns WrongObject with no injected failure (the ext4 probe writes; ext4_srv is read-only). `.out` is its failing output.

## A false pass found and discarded

The scratch copy with that patch shared a Cargo target directory with the work tree, and phase5 then passed locally from the stale artifact. Repeated with a fresh directory it fails. No other result used the scratch copy.

Tools: rustc 1.103.0-nightly (087137af9), cargo 1.103.0-nightly, ripgrep 14.1.0, Python 3.13.18, 4 CPUs.

## Continuation: the open items above, closed

The sections above describe the first stage and are left as written. The provisional errno patch was rejected by the owner and not used.

- `controls/continuation/`, each control with its own fresh Cargo target directory:
  - `base.txt`: the errno tests on the 99a32fa9 library do not compile (E0004).
  - `both-inval.txt`: the provisional patch fails exactly `server_died_is_eio` and `unavailable_is_eagain`.
  - `ignored-missing.txt`: an ignored case and a missing case are both refused.
  - `old-probe.txt`: the previous ext4 probe fails the full four-mount case and the no-fallback matrix.
  - `seven-mutations.txt`: seven workflow weakenings, accepted by the old gate, rejected by the new one for the named reason (`tools/seven-mutations.py`).
  - `guard-controls-local-110.txt`: all 110 guard controls.
- `results/grade-*.txt`: each CI run graded against the predeclaration by `tools/grade-run.py compat|smoke ci/run-ID SHA`.

Not covered: the live mount path (the plan is a hosted simulation), a guest UI boot, `legacy-tests`, full unit suites of the fs, network, driver, ui and compat crates in CI, and the retired DNS, DHCP and service-role behaviors.
