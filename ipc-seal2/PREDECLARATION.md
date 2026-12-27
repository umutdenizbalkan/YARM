# IPC-SEAL2 predeclaration (attempt 1)

Written and pushed before any qualifying run. Nothing below is changed afterwards; a correction is a new
attempt with its own section.

* **Candidate** `6e4019fc4c6bee12bf1fbf5c44eb6894b0d9fb22` on `wip/ipc-seal2`, on base `8671981e4e6405cb978893d59b9c49b01e07fadd`.
* **Tools** `env/versions.txt`. **Runners** `q2/phaseA.sh`, `q2/phaseB.sh`; **checker** `tools/seal2_scan.py`
  (it runs the unchanged IPC-ACCOUNT1 `tools/account_scan.py` first); **controls** `nc/make.py`.
* Seen before this file: hosted tests, and unqualified development boots of the quiet profile.

## A. Hosted and static gates: `phaseA.sh` (about 20 min)

| Step | Passes when |
|---|---|
| A1, A2 suite, default and `posix-compat` | `VERIFIED_TESTS … failed=0 result=ok` |
| A3 control-plane lib | the same |
| A4 D2 checker self-test, A5 contract and boundary gates, A6 fmt, A7 grader self-tests | rc 0 |
| A8 focused selections | every line ok > 0, notok = 0 |
| NC, 14 controls | every one `DETECTED`: it compiles, the one named test runs and fails, and its panic carries the predeclared text (`nc/make.py --list`). Eight false acceptances, four false rejections, two quiet-line defects |

## B. Live matrix: `phaseB.sh`, two lanes, every job once

| Job | Command | Bound | Prior time |
|---|---|---|---|
| T_settle, riscv64, x86_64, aarch64 | strict SMP2 `qemu-vfs-perf-smoke.sh ARCH 2 sync-settle` | 7200 s | 3189, 957, 1066 s |
| P2_verbose x86_64 | strict SMP2 `… sync-verbose` | 7200 s | 765 to 1541 s |
| W_life x86_64 | strict SMP2 `qemu-vfs-lifetime-witness-smoke.sh x86_64 2 witness` | 600 s | 666 s with build |
| Q_quiet, three ports | strict SMP2 `qemu-vfs-perf-smoke.sh ARCH 2 sync-quiet` | 7200 s | none on record |
| SMP1_core x86_64 | `QEMU_SMP=1 qemu-x86_64-core-smoke.sh` | script default | 105 s |

A verbose job passes only if **all** hold: wrapper rc 0 (its existing checks, including SETTLE with both
interleavings on T_settle, and the new IPC_SEAL rule on the benchmark profiles); D2
`verdict=ok`; the kernel's `IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL … result=ok`; one clean
`IPC_DIRECT_SEAL_SUMMARY`; `seal2_scan.py` `independent=ok`, which recomputes every condition in both
directions. The core job has no wrapper beyond the core smoke.

A quiet job passes only if: wrapper rc 0, which requires one clean summary outside every timed phase;
`seal2_scan.py --quiet` ok. A quiet console prints nothing else to recompute; the decision behind the
line is the hosted-tested `grade`, the same code as in the verbose boots.

`inconclusive`, `unobserved`, missing or malformed evidence is a failure of the job. T_settle is the
verbose seal test of its port. P2_verbose is not repeated on aarch64 or riscv64.

## C. CI

`compatibility-gates` on the candidate and `core-qemu-smoke` dispatched on it: every job success, with the
`VERIFIED_TESTS` counts and the smoke verdicts read from the job logs.

## Dispositions

No retry until green. A failed or unverified job keeps its verdict and its log. A re-run needs a named cause
and a new section here first. Results carry to a later commit only if that commit changes documentation
alone, or if the complete kernel, initramfs and boot artifacts of the job are byte-identical and its
workload, grader and bounds unchanged; any change to shared kernel code needs fresh boots.

## Only hosted tests exercise

A refused NR 6 park; every inconclusive, unobserved, skipped and failing grade; paused writers; the disabled
mode; exhausted marker budgets.

---

# Attempt 2, step A8 only

**A8 of attempt 1 failed** and keeps that verdict: every line reads `ok=0`. Cause: `phaseA.sh` looks for
libtest's per-test lines in the A1 log, and `verified-tests.py` does not print them. The runner is at
fault; the tests themselves ran in A1. No other step reads those lines.

Same candidate, same twelve filters. `q2/phaseA8.sh` lists each filter's tests from the candidate's own
binary and runs exactly those by name. Passes when every line ends `result=ok`, with `selected` above 0.

# Attempt 3, step A8, one filter

**A8 of attempt 2 failed.** Its first run was given the wrong directory and ran nothing
(`q2/A8-wrong-directory`). In its second (`q2/A8`), eleven filters passed and `ipcreply_direct` selected no
test: no test path contains it, so the filter was badly chosen. The eleven results stand.

The reply direction's tests are under `direct_reply`. `FILTERS=direct_reply q2/phaseA8.sh`, same candidate; it
passes when the line ends `result=ok` with `selected` above 0. (37 tests were listed, none run, before this
was written.)
