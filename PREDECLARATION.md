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
