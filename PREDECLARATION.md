# CI-RESTORE1 predeclaration 1

Written before the candidate was pushed.

- Candidate: the SHA below, branch `wip/ci-restore1`, base `e5189770fc692b095cb8302a64e259d91bb09724`
- FULL_SHA: 4eb20ae4f46cb101c017bcb22a2d08dcf38ff026
- Allowed scope: `.github/workflows`, `scripts/`, `tests/`, `crates/*/tests/`, `#[cfg(test)]` code, `doc/`, and one doc-comment fence in `supervisor/service.rs`. No production code.

## Runs

1. `compat-gates` started by the push: all 21 existing jobs plus the new `control-plane-hosted-suite`.
2. `core-qemu-smoke`, dispatched on the same SHA. `provision-nofp-tools.sh` is a shared prerequisite and changed. That workflow's state on the base is unknown (its last runs were on older revisions and failed), so a failure is judged by its cause: in the changed prerequisite it fails this candidate; elsewhere it is reported with its log, not waived.

## Required counts (selected = passed, failed = 0)

| Job | Required |
|---|---|
| core-profile | 7362 tests, 47 targets, ignored exactly the 3 in `scripts/ci/ignored-tests.txt`, doctests ok |
| posix-compat-profile | the same |
| control-plane-hosted-suite | 293 |
| kernel-nofp-gates | 20 |
| phase2-driver-gates | 7 + 2 + 8 = 17 |
| phase3-network-gates | 1 + 11 + 2 = 14 |
| phase4-ui-gates | 6 |
| phase3-4-strict-runtime-gate | 2, then the UI marker |
| mount-failure-matrix-sim-gate | 3 |
| storage-contract-fast-lane | 2 + 7 = 9 |
| tid-allocation-policy-gates, phase5-boundary-gates | 4 each |
| the four runtime-entrypoint jobs | 1 each, plus `cargo check --bins` |
| ci-workflow-enforcement | enforcement ok, and `CI_GUARD_CONTROLS cases=64 failed=0` |
| arch, service, ownership, roadmap | their `[ok]` line |
| phase4-ui-smoke-marker | `USER_LOG [ui] boot-to-shell marker` from the freestanding `display_srv` |

Exact test identities are the names in the gate scripts at the candidate SHA; the runner rejects any that is missing, ignored or not reported as one pass.

Log scan: no `command not found`, `No such file or directory` or `os error` from a check, outside the controls that provoke them.

## Known blocker, declared in advance

`phase5-boundary-gates` is expected to FAIL at its last step, `cargo check -p yarm-compat-servers --features posix-compat`: the crate does not compile (E0004, `SyscallError::ServerDied` and `Unavailable` have no errno mapping). That is a production defect outside this brief. Every earlier step of the job must pass. The failure is real, is not waived, and prevents the fast-forward of the dev branch.

## Failure criteria

Any other failed job, any count below the table, or any missing-tool or missing-path diagnostic fails the candidate. No re-run of a failed job. A correction gets a new SHA and an amended predeclaration first.

Time budget: compat-gates 45 min, core-qemu-smoke 90 min, queue time reported separately.

---

# Predeclaration 2 (amended, before the push of the record commit)

- FULL_SHA: 99a32fa90aaa018f459534d0d2aa258a4510b02d, one commit above candidate 1, which keeps its verdict. It changes only `doc/KERNEL_UNLOCKING.md`.
- Run: compat-gates started by the push. Same jobs, counts and failure criteria as predeclaration 1, including the declared `phase5-boundary-gates` failure. core-qemu-smoke is not repeated: none of its inputs change.
- This run cannot qualify the branch for the fast-forward; it shows the record did not break a documentation-sensitive test.

---

# Predeclaration 3 (continuation; written before the candidate was pushed)

- FULL_SHA: 47bc6cf6728d2d3a862e3a887d59458677c86b01, branch `wip/ci-restore1`, on top of 99a32fa9, base `e5189770fc692b095cb8302a64e259d91bb09724`
- Scope added by the owner: the compat errno policy (ServerDied to EIO, Unavailable to EAGAIN) and its tests; the three strict post-smoke checks and their enforcement; the simulated ext4 mount probe and its tests.
- Candidates 1 and 2 keep their verdicts. The `phase5-boundary-gates` failure they expected is no longer expected: that job must pass.

## Runs, one each, both with head SHA equal to FULL_SHA

1. `compat-gates`, started by the push: 22 of 22 jobs succeed, none skipped.
2. `core-qemu-smoke`, dispatched once: 6 of 6 jobs succeed, none skipped.

## Required in compat-gates: the table of predeclaration 1, with these rows replaced

| Job | Required |
|---|---|
| phase5-boundary-gates | 4, the compile check, then the 5 cases of `yarm-compat-servers` `test:errno` with `posix-compat` |
| mount-failure-matrix-sim-gate | 4 in `test:mount_failure_matrix` (new: `full_baseline_plan_mounts_all_four_without_fallback`) + 2 in `yarm-fs-servers` (ext4 refuses writes) |
| ci-workflow-enforcement | enforcement ok, and `CI_GUARD_CONTROLS cases=110 failed=0` |

The new errno cases: `server_died_is_eio`, `unavailable_is_eagain`, `every_other_syscall_error_keeps_its_errno`, `errno_values_negate_and_round_trip`, `abi_numbers_are_unchanged`.
Both hosted profiles stay at 7362 and the control-plane suite at 293.

## Required in core-qemu-smoke

- all six: the architecture's smoke exits 0 and prints its final verdict; fatal-marker, D2 and (riscv64) census checks unchanged.
- x86_64 strict: `[ok] strict smoke: N serviced timer interrupts, all re-armed` with N > 0; `timer contract witness` with attributed ticks and `seal_ok=1`; `timer IRQ + EOI + scheduler tick progression verified`.
- aarch64 strict: the ordered core-services, mounts, init park, idle PASS line, then `YARM_INIT_DONE` found by the last step.
- riscv64 strict: `qemu-riscv64-core-smoke passed` and its census line.

## Failure criteria

Any failed, cancelled or skipped job, a count that differs, a missing line above, or a missing-tool, missing-path or zero-selection line outside the controls that provoke them. No re-run. A changed candidate gets a new SHA and predeclaration first.

## Carry rule for the final record commit

One commit may follow, changing only `doc/KERNEL_UNLOCKING.md`. It must get its own complete 22 of 22 compat-gates run with the same counts. The six smoke jobs carry over only if `git diff --name-only FULL_SHA FINAL` is exactly that file. Tests are its only readers (`include_str!` in test code); no build or smoke script reads it. The commit id itself enters the build only as a recorded label.

Then, only if remote dev is still e5189770 and an ancestor of FINAL: a normal fast-forward push of dev. Budget: 45 min per compat run, 90 min smoke, queue reported separately.

---

# Predeclaration 4 (before the push of the final record commit)

- FULL_SHA: 8671981e4e6405cb978893d59b9c49b01e07fadd, one commit above 47bc6cf6. `git diff --name-only` between them is exactly `doc/KERNEL_UNLOCKING.md`.
- Run: compat-gates started by the push; 22 of 22 and the same counts as predeclaration 3. core-qemu-smoke run 52125515957 carries over under predeclaration 3's rule.
- Graded by `tools/grade-run.py`.
