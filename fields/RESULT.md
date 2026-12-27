# IPC-D2-SETTLE1 field-parsing correction — result: PASSED

- Candidate `1d7f3481`; docs-only record `c1b2c301`; dev fast-forwarded `362da202..c1b2c301`.
- Replay 2026-12-27T07:42:08Z to 2026-12-27T08:02:08Z: 1144/1144 blobs, 0 SHA-256
  mismatches, 0 crashes, 0 blobs differing in verdict, findings, race attribution, terminal or
  commit line (ok 1065, defect 75, unverified 4; 800 races).
- Self-test cases=192; 15 new field controls: baseline 15 gaps, candidate 0.
- Gates: hosted checker test 3/3, doc_fragmentation_guard 7/7, broad_lock_census_guard 17/17,
  lib tests reading KERNEL_UNLOCKING.md 121/121 (filtered), fmt, seven guards, fd-witness grader
  self-test. No QEMU.
