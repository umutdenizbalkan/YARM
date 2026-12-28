# Attempts and dispositions

| Attempt | Candidate | Result | Disposition |
|---|---|---|---|
| 1 | `55b4d3694287fb625701af7e2e120dc7dd37259c` | 16 of 16 steps reported ok | **invalid.** The candidate's build directory was a copy of the probe build. Cargo judged it fresh, so the three `yarm` steps (guards, record readers, kernel tests) ran binaries of the probe tree. Noticed because they took 0–1 s. Runner defect; the candidate is unchanged. |

Before attempt 1, while the files were being written: an amended commit on the work branch was refused by the
harness and replaced by a normal follow-up commit; no history was rewritten.

## Attempt 2, declared before it runs

Same candidate, tests, expectations and limits. Changes to the runner only: all three build directories must not
exist beforehand; new step Q6 checks that every test binary embeds its own tree's path, that the candidate's
library tests contain the new record and no probe, and the probe build the reverse. Q6's control swaps the two
trees and must fail. 18 steps. Q6 rejects the attempt-1 directories (checked before this was pushed).

| Attempt | Candidate | Result | Disposition |
|---|---|---|---|
| 2 | `55b4d3694287fb625701af7e2e120dc7dd37259c` | 18 of 18 steps ok, 82 s | **valid** |

**After the candidate:** `d772b4da94a6a29af7d69e668f9eef715b6680da` adds five lines to `doc/KERNEL_UNLOCKING.md` (the result). Rerun on it, all
passing: the document check, the documentation guard (7) and the 74 record readers (`results/post-candidate/`).
The remaining selections do not read that file.
