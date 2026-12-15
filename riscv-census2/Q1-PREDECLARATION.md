# RISCV-CENSUS2 — Q1 offline qualification, predeclared

Written and pushed before any Q1 step runs. A failed step keeps its disposition. It is never
reinterpreted after the fact.

## Candidate and baseline

- Baseline: `abe8963` (dev, VFS-FORK1 qualification record).
- Candidate: `a8221de` on `wip/riscv-census2`. Its commits on top of the baseline:
  - `cec1626`: library, declarations, smoke, replay tool;
  - `a60e89e`: fixtures, tests;
  - `a8221de`: binding authority, adversarial cases, witness attribution.
- Tree under test: `git archive a8221de scripts` (the replay) and the `a8221de` checkout (tests).

## Corpus

`JOBS.txt` on this branch has 120 boots:
- the 117 RISC-V boots of the qual-5 replay (`wip/vfs-ring1r-evidence` `5c4350e`, REPLAY-JOBS),
  read from their immutable commits 37dc6aa, 39f027f, 7fcaee4, d14b312 and 727c71a;
- the three VFS-FORK1 RISC-V boots at `273af9f` (`vfs-fork1/evidence/q{2,3,4}/R_quiet_riscv64`).

Each log is streamed from git into a temporary file per job, for the shell's `rg`, and deleted
afterwards. Python reads it in one pass.

Baseline replay: `q1/baseline-abe8963/`. It is `scripts/riscv64-census-replay.sh` from the
candidate, driving the BASELINE tree's extracted `riscv64_split_census` and
`riscv64_registration_obligation`. Its 117 qual-5 rows reproduce the qual-5 REPLAY-TABLE c5
census and registration verdicts exactly (117/117).

## Exploratory run (not a qualification)

An earlier replay of `a60e89e` (`exploratory-a60e89e/`) gave the same census and registration
verdict as the baseline on all 120 boots. It had one rule-attribution difference:
- `k2dev3-riscv64-nc-f16-leak` gained a secondary NR29_COUNT failure. That boot's witness failed
  (no VP1_SEAL), so `perf` returned early without declaring the exited clients init named.
- `a8221de` declares them before the witness return. The self-test has a regression case for
  this, and the boot's own census now owes 12 NR 29, as the baseline did.

## Steps and acceptance criteria

Q1 PASSES only if every step below passes.

1. `cargo test --test riscv_split_census` (CARGO_TARGET_DIR outside the tree): all tests pass, at
   least 40 (baseline 39; the baseline's tests are kept, some extended).
2. `python3 -I scripts/riscv64-workload-obligations.py --self-test`: `result=ok`, cases >= 257
   (baseline 209).
3. Source guards and syntax:
   - `bash -n` on the smoke and the replay script;
   - `py_compile` on both Python files;
   - `rustfmt --edition 2024 --check` on the test file;
   - `git diff --name-only abe8963 a8221de` lists only these files:
     - scripts/riscv64_census.py, scripts/riscv64-census-replay.sh,
       scripts/riscv64-workload-obligations.py, scripts/qemu-riscv64-core-smoke.sh;
     - the four fixtures (storage-transport-witness, vfs-perf-witness, vfs-perf-settle-witness,
       vfs-perf-refuse-control);
     - tests/riscv_split_census.rs.
     Nothing under src/, crates/, init/, the D2 checker or any grade-*.py may change.
   - Every original line of each augmented fixture is kept, in order: the old body is a
     subsequence of the new.
4. Focused new tests: these are part of 1 and 2, and must all be present and pass:
   - the §8 adversarial set, each with its required reason;
   - the binding-authority Rust test;
   - the VS1 lane, exit and endpoint negatives.
5. Differential replay of all 120 boots: candidate tree vs `q1/baseline-abe8963/TABLE.tsv`.
   - Required: every boot's candidate census verdict (0 / non-0) and registration verdict equal
     the baseline's.
   - Expected from the exploratory run: zero verdict differences and zero rule-attribution
     differences.
   - Any verdict difference fails Q1 unless it is shown with evidence to be one of:
     - a baseline false positive (with the boot's lines);
     - a newly detected defect (with the boot's lines and a regression fixture).
     Such a difference is never silently reclassified.
   - Every rule-attribution difference is listed and explained.
   - Every negative control (`nc-*`, `N_*`) the baseline rejects must still be rejected, with
     the baseline's rules.
   - All 120 boots must produce a row (no NO_EVIDENCE / NO_PROFILE).
6. Observations only, no acceptance threshold: the summed replay time and the per-boot peak RSS,
   baseline vs candidate.

On PASS: commit the record, update doc/KERNEL_UNLOCKING.md, and re-verify that remote dev is
still `abe8963` and an ancestor of the result. Then fast-forward dev normally.
