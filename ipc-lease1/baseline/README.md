# Baseline evidence

- `H_full_on_3ec72987.log`: the full hosted suite on C1, the regression tests on top of baseline
  `3b26ef59` without the repair. The IPC-LEASE1 regression tests fail there, which shows the
  defect.
- `c3d-full.log`: the full hosted suite on C3 before its final amend. 6878 passed, 1 failed, and
  the one failure is the pre-existing `bl5b4_riscv_terminal_fault_service_obligation::the_cell_derives_and_fails_by_name_rather_than_exempting`,
  which fails identically on `3b26ef59`.
- Pre-existing on `3b26ef59` (observed while preparing C4): `cargo test -p
  yarm-control-plane-servers --lib` fails `sup_l5b_crash_test_binary_and_staging_are_test_gated`
  and `sup_l6b_runtime_handoff_markers_and_guardrails_are_wired`. This stage does not touch either.
