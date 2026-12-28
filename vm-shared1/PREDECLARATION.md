# VM-SHARED1 — predeclaration (written before any qualification run)

**Candidate** `55b4d3694287fb625701af7e2e120dc7dd37259c` on `wip/vm-shared1`; base `efc8d1c8d386d3dea4fe18e2c3a416798a3cd84d`. Documentation only:
`doc/VM_SHARED_DESIGN.md`, `doc/KERNEL_UNLOCKING.md`, `doc/DOCUMENTATION_MAP.md`.

**Command** `vm-shared1/scripts/qualify.sh OUT CANDIDATE_WORKTREE PROBE_WORKTREE 55b4d3694287fb625701af7e2e120dc7dd37259c BUILD_ROOT`

| Step | Expected |
|---|---|
| Q1 | exactly three documents changed, nothing deleted from the two existing ones, no private file, every anchor's text on its line at the base, the three `Window::forged` callers |
| Q1 controls | a shifted anchor and an added source file each make the check fail (exit 1) |
| Q2 | 20 cases match their expected values; 17 controls each fire the named assertion; every one of 16 rules has a control; two runs are byte-identical |
| Q3 | contract-doc and roadmap checks pass; two repository guard suites pass |
| Q4 | 74 hosted tests that read the changed record, 86 kernel fork/COW/release/object tests, the runtime fork-epoch suite, 12 ring tests, 28 storage tests: each named test runs alone and passes; no zero selection |
| Q5 | base plus `probes/probes.patch`: 4 probes pass and print `remap phys_same=1 writable=1`, `no_cap refused=1 mapped=0`, `merge runs=1 objects=2`, `failed_fork diverged=1` |

The three controls named in the assignment: stale-frame success = `excl_keep_parent` / `A_STALE_WRITE`;
child access through retained authority = `excl_filter_caps` / `A_CHILD_SEES`; premature reuse =
`reuse_checks_maps` / `A_REUSE`.

**CI.** `compatibility-gates` runs on the push. Every job must succeed on the revision delivered to dev.

**Limits.** The model checks rules (see ASSUMPTIONS.md). The probes are hosted. No QEMU, no timing, no live claim.

**Seen before this file was pushed.** The model, its controls, the document check and the probes were run while they
were being written, and passed in their present form. No repository guard or hosted selection has been run
on the candidate.

**Stop rules.** Any failed step stops qualification and is recorded in ATTEMPTS.md with its cause. A document
defect needs a new candidate and a full new run. A runner defect needs a new recorded attempt. An unexplained
result blocks delivery. Expected time 5–20 minutes; stop at 40. If dev moves, hold delivery.
