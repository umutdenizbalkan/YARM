# Phase A — hosted, on clean detached C4 `0e2bdbe7` (porcelain 0)

| Step | Result |
|---|---|
| A1 lib | 6880 passed, 1 failed: the pre-existing `bl5b4_riscv_terminal_fault_service_obligation::the_cell_derives_and_fails_by_name_rather_than_exempting` (fails identically on `3b26ef59`). **PASS** under the predeclared exception. |
| A2 | `ipc_lease1` 13/13; store `lease1_` 7/7. **PASS** |
| A3 | direct_ack_store 24, direct_ack_census 12, direct_ipc_counters 7, direct_eligibility 27, direct_disposition 9, terminal_ownership 31, ipccall_direct 29 — all pass. The predeclared `ipcreply_direct` filter **matched 0 tests** (a filter-name error in the runner). Declared supplement, run after Phase A on the same build: `reply_direct` 1/1 and `direct_reply` 37/37 (the NR 7 transaction modules). Every one of these also ran in A1. **PASS** |
| A4 | Integration: 47 targets. The only failure is the same bl5b4 test, because `--tests` includes the lib target. `d2_publish_race_checker` passes. **PASS** |
| A5 | D2 checker self-test rc 0. **PASS** |
| A6 | 7 guards rc 0; `cargo fmt --check` rc 0. **PASS** |
| A7 | Production builds: `B_core_*` steps in Phase B. |
| A8 | Grader self-test: 14 mutations, 0 failures. **PASS** |
| A9 | user-rt, ipc-abi, driver-servers and fs-servers pass; control-plane feature checks pass. The control-plane crate fails `sup_l5b_crash_test_binary_and_staging_are_test_gated` and `sup_l6b_runtime_handoff_markers_and_guardrails_are_wired`, both failing identically on `3b26ef59` (pre-existing). **PASS** under the predeclared exception. |
