# SMP-PLACEMENT1 — Q1 result (offline): PASSED

Candidate: `wip/smp-placement1` `ddcfb4f9` (base `4a5a5cc`). Predeclared in
`Q1-PREDECLARATION.md` (evidence `e9eaecf6`). Runner: `tools/q1.sh`; about 2 minutes.

## Final run

```
Q1.1 PASS only the two docs; KERNEL_UNLOCKING append-only
Q1.2 PASS check-contract-doc-enforcement.sh rc=0
Q1.3 PASS summary identical
Q1.4 PASS 89/89 on 4a5a5cc; candidate src/crates identical
Q1.5 PASS 5c4350e_vfs-ring1r_evidence_qual-5_W_1b_riscv64 identical
Q1.5 PASS 5c4350e_vfs-ring1r_evidence_qual-4_T_settle_x86_64 identical
   refs checked=100 commits checked=16 unresolved=[]
Q1.6 PASS every path:line and commit resolves
Q1.7a PASS seven recovery docs untracked and unchanged
Q1.7b PASS no model identifier or personal e-mail in the candidate diff
Q1.7c PASS none in evidence files
Q1 RESULT: PASSED
```

## First run (recorded, superseded)

The first run failed Q1.6 on one item: `tools/source_scan.sh`, which the audit cites as an
**evidence-branch** path. The checker had resolved every cited path against the candidate tree
only. The audit text was right. The checker was corrected to resolve `tools/…` against the
evidence tree, and the run was repeated with no other change. Every other item passed on the
first run as well. Output:

```
Q1.1 PASS only the two docs; KERNEL_UNLOCKING append-only
Q1.2 PASS check-contract-doc-enforcement.sh rc=0
Q1.3 PASS summary identical
Q1.4 PASS 89/89 on 4a5a5cc; candidate src/crates identical
Q1.5 PASS 5c4350e_vfs-ring1r_evidence_qual-5_W_1b_riscv64 identical
Q1.5 PASS 5c4350e_vfs-ring1r_evidence_qual-4_T_settle_x86_64 identical
   refs checked=100 commits checked=16 unresolved=['tools/source_scan.sh']
Q1.6 FAIL unresolved reference
Q1.7a PASS seven recovery docs untracked and unchanged
Q1.7b PASS no model identifier or personal e-mail in the candidate diff
Q1.7c PASS none in evidence files
Q1 RESULT: FAILED
```

## Scope notes

* Q1.6 checks that each `path:line` names an existing file with at least that many lines, and
  that each cited short commit resolves. The content at each line was verified by reading it
  during the audit, not by the checker.
* No boot, smoke, kernel rebuild or full workspace test ran (§12 of the stage brief). Total
  automated verification: hosted build and tests about 1.5 min, archived sample about 10 min,
  Q1 about 2 min.
