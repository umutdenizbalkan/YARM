# qual-2 Phase A: hosted, on clean detached C5 `7aa2ea31` (porcelain 0)

Run by `../phaseA2.sh`. Every step records `head=7aa2ea316017 porcelain=0` in `STATUS`.

| Step | Result |
|---|---|
| A1 lib | 6883 passed, 1 failed. The failure is the pre-existing `bl5b4_riscv_terminal_fault_service_obligation::the_cell_derives_and_fails_by_name_rather_than_exempting`, which fails identically on `3b26ef59`. **PASS** under the predeclared exception. |
| A2 | `ipc_lease1` 16/16 (C1's 13 plus C5's three publication-window tests); store `lease1_` 7/7. **PASS** |
| A3 | All pass: direct_ack_store 24, direct_ack_census 12, direct_ipc_counters 7, direct_eligibility 27, direct_disposition 9, terminal_ownership 31, ipccall_direct 29, reply_direct 1, direct_reply 37. The `ipcreply_direct` filter matches 0 tests, as recorded in qual-1; the NR 7 transaction modules are covered by `reply_direct` and `direct_reply`. **PASS** |
| A4 | 47 integration targets. The only failure is the same bl5b4 test, because `--tests` includes the lib target. `d2_publish_race_checker` passes. **PASS** |
| A5 | D2 checker self-test rc 0. **PASS** |
| A6 | 7 guards rc 0; `cargo fmt --check` rc 0. **PASS** |
| A7 | Production builds: the `B_core_*` steps in Phase B (all rc 0). |
| A8 | Grader self-test: 14 mutations, 0 failures. **PASS** |
| A9 | user-rt, ipc-abi, driver-servers, fs-servers and the control-plane feature checks pass. The control-plane crate fails `sup_l5b_crash_test_binary_and_staging_are_test_gated` and `sup_l6b_runtime_handoff_markers_and_guardrails_are_wired`. Both fail identically on `3b26ef59`. **PASS** under the predeclared exception. |
