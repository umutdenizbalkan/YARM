# IPC-ACCOUNT1: Q2 predeclaration (pushed before the qualifying run)

| | commit |
|---|---|
| baseline (dev) | `c1b2c301870869b39ee3e29d2819fbbb6e7136b8` |
| C1 tests only | `47bb188` (6 of 7 fail on dev's behaviour: `baseline/`) |
| C2 SF02 / C3 SF03 / C4 SF09 | `6f5598e` / `0c9a440` / `d2d2c08` |
| C5 test seams moved out of guarded files | `5b6b830` |
| **candidate (frozen)** | **`5b6b830295eba6075e2beedf8d69d65d10800533`** |

A docs-only record follows qualification; it may change only `doc/`, checked by diff.

## Commands

    q2/phaseA.sh <repo> <candidate> <baseline> <workdir> <outdir>
    q2/phaseB.sh <repo> <candidate> <lane worktree> <outdir> <evidence worktree>   # two lanes, one queue

No path is built in. Phase B starts only if phase A passes. Input hashes: `q2/INPUTS.sha256`.

## Phase A: cheap gates, once

| Step | Pass rule |
|---|---|
| A1 whole lib suite (N processes, each `--test-threads=1`; selected = accounted) | only failure: `bl5b4_riscv_terminal_fault_service_obligation::the_cell_derives_and_fails_by_name_rather_than_exempting` |
| A2 focused filters, counted from A1 | each selects > 0, none fails |
| A4 integration and bins | rc 0 |
| A5 D2 self-test, A6 seven guards and fmt, A8 grader and scanner self-tests | rc 0 |
| A9 five crates | only `sup_l5b_crash_test_binary_and_staging_are_test_gated` and `sup_l6b_runtime_handoff_markers_and_guardrails_are_wired` fail |
| A0 on clean dev | the same three fail, for the same reason |

## Phase B: 13 boots, once each

P2_verbose, T_settle, W_fd (wide), W_life (witness) on x86_64, aarch64 and riscv64, SMP2,
`QEMU_SMOKE_STRICT=1`; and the x86_64 SMP1 core smoke (not strict, the §13.2 floor).

| Profile | TIMEOUT_SECS | Expected seconds |
|---|---|---|
| P2_verbose / T_settle | 14400 (default 900 is too short; stopped after the witness seal) | riscv64 4722 / 3013, x86_64 647 / 844, aarch64 683 / 822 |
| W_fd / W_life riscv64 | 1800 / 1200, as in VFS-RING1 qual-5 (this port runs to the bound) | 1800 / 1200 |
| W_fd / W_life x86_64, aarch64 | 600 / 600 (x86_64 runs to the bound) | 600 / 600, aarch64 less |
| SMP1 core | wrapper default | 61 |

Estimate: phase A about 8 minutes, phase B about 2 h 10 min on two lanes.

A boot passes when **both** hold:
1. the unmodified wrapper exits 0 (its own strict core smoke, witness graders and D2);
2. `tools/account_scan.py` exits 0. It recomputes every identity from the printed fields. Its rules
   are in its header; P2_verbose and T_settle are kind `lease` (restores > 0 required), W_fd and
   W_life are kind `refusal` (a reason-carrying NR 7 preflight refusal before the seal required).

Also gating there: `no_orphan=1` and `terminals=1` in both directions, exact census, reservations
resolved, `endpoint_live` and the other gating fuses 0, no broad entry, D2 `ok`. The hand-offs that
say `rearm=rearmed` before the seal must number exactly the sealed NR 6 `restores`; a shortfall of at
most 3 is accepted only if the D2 checker reports that this console lost records, and is reported.

## Reported, never gating here

- `not_committed` and `duplicate_release`, with their release-anomaly markers (IPC-SF05; the removal
  meets another receive's in-flight or already released reservation; see IPC-LEASE1 Q2, Q1-Q3).
  They clear `fuses_clear`, so `nr6_ok` / `nr7_ok` and the full seal can be 0 while this pass's
  accounting is right. `nr6_ok`, `nr7_ok` and the full seal are reported separately, as printed.
- `rearm=refused` and `rearm=none` hand-offs: counts, whatever they are, including zero.

Any other failed rule blocks delivery until it is explained. Nothing is re-run until it passes: a
failure keeps its verdict, and a correction is a new, separately declared candidate.

## Controls (already run on this candidate's source, `nc/`)

| Control | Trips |
|---|---|
| NC1 a successful restore is not counted | 7 tests, on the restore count or `no_orphaned_lease` |
| NC2 a refused restore is credited | 3: the two refused-restore races and the store refusals |
| NC3 the NR 7 double charge is back | 2: one terminal per attempt |
| NC4 both capacity checks say `RecordFull` | 3: the cause |
| NC5 a refused restore reported as re-armed | 1: the outcome |

`account_scan.py --self-test` adds 25 synthetic logs. `representative/` runs it on an archived
IPC-LEASE1 boot: rejected as printed (no `rearm`, no restores line), accepted once the new fields are
filled in, with excess 3474 = its 3474 hand-offs.

# Addendum 1 (pushed before the second candidate's run)

Phase A **FAILED** on `5b6b8302` (`q2/A-qual1/`). No boot was started on it.
- A4: `qemu_lock1_owner_closure::every_sender_identity_traces_to_the_executing_cpu` failed. The two
  hosted entry points this pass added to `syscall_split.rs` pass a CPU and have no production
  caller. The gate is right, and it is unchanged. They moved into that file's `mod tests`.
- A2: the filter `server_reply_link` selects no test, so the "each selects > 0" rule failed. No test
  has that name; the filter is now `reverse_link`. This was an error in the plan, not in the code.
  A1 had run the whole suite.

**New candidate: `7e67bdd27ad6aa072f29535dd385eec1fb067377`.** Its diff from `5b6b8302` is test code only. All of phase A is run again on
it, and the five controls too. A4 now runs its test binaries three at a time (each still
`--test-threads=1`), requiring a result from every binary. Every other rule, and phase B, is unchanged.
