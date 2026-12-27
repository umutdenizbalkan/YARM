# IPC-SEAL2 Q2 dispositions

Candidate `6e4019fc4c6bee12bf1fbf5c44eb6894b0d9fb22`.

| Step | Verdict | Disposition |
|---|---|---|
| A1 to A7 | pass | |
| A8, attempt 1 (`A/A8_focused.txt`) | **fail**, kept | the runner read per-test lines that `verified-tests.py` does not print; every line reads 0. No test failed. Corrected step predeclared as attempt 2 |
| A8, attempt 2, first run (`A8-wrong-directory/`) | **fail**, kept | started with the wrong directory argument; ran nothing |
| A8, attempt 2 (`A8/`) | **fail**, kept | 11 filters pass; `ipcreply_direct` selects no test, a wrong filter. Replacement predeclared as attempt 3 |
| A8, attempt 3 (`A8-3/`) | pass | `direct_reply`, 37 of 37 |
| NC, 14 controls (`A/NC_STATUS`) | all `DETECTED` | |
| B, nine boots (`B/STATUS`) | all pass, first run | no job was repeated |
| CI on the candidate (`CI/`) | 22 of 22, 6 of 6 | |

Not qualification: the development boots before the predeclaration, and `perf/`, a comparison with the
base made after the matrix.

The work commits `f9d3d0b5` and `a04fec9d` have red compatibility-gates runs (52158972452, 52159269356):
source guards that quote the changed expressions follow only in `9434c54f`. They were never candidates.
