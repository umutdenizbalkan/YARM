#!/usr/bin/env python3
"""IPC-SEAL2 negative controls. Each edits one production rule in a clean candidate worktree and names
the test that must fail and a text its panic must carry. `python3 -I make.py <worktree> <name>` applies
one; `--list` prints name, kind, test, text (tab separated)."""
import sys

STORE, SEAL, CNT, RT, SPLIT = ("src/kernel/direct_ack_store.rs", "src/kernel/direct_ipc_seal.rs", "src/kernel/direct_ipc_counters.rs",
                              "src/runtime.rs", "src/kernel/syscall_split.rs")
T, B = "kernel::direct_ipc_seal::tests::", "kernel::boot::tests::ipc_lease1::seal2::"
# name: (kind, [(file, old, new)], test, text in the panic)
NC = {
    # The seal passes something it must refuse.
    "FA1_pardon_true_duplicate": ("false-accept", [(STORE, "            | Self::DuplicateSameReceive\n            | Self::LaterReceive", "            | Self::LaterReceive"),
                                                   (STORE, "            Self::SpentOtherReceive\n            | Self::DuplicateOtherReceive", "            Self::SpentOtherReceive\n            | Self::DuplicateSameReceive\n            | Self::DuplicateOtherReceive")],
                                  T + "the_archived_races_seal_and_stay_visible", "right: (Fail, 1, 1)"),
    "FA2_missing_census_is_clean": ("false-accept", [(SEAL, "    let census = census();\n", "    let census = Some(census().unwrap_or_default());\n")],
                                    T + "a_missing_census_is_unobserved_and_never_a_pass", "right: (Unobserved, 256, 1)"),
    "FA3_census_nets_out": ("false-accept", [(SEAL, "        if disagreements > explained {", "        if c.waiters_without_lease != c.leases_without_waiter && disagreements > explained {"),
                                             (SEAL, "        } else if !c.ok() {", "        } else if c.eligible_waiters != c.live_leases {"),
                                             (SEAL, "self.census.is_some_and(|(a, b)| a.ok() && b.ok())", "self.census.is_some()")],
                            T + "a_lost_lease_and_an_extra_one_do_not_cancel_out", "others=0"),
    "FA4_equal_reads_are_enough": ("false-accept", [(SEAL, "d.path.unrecorded().into_iter().chain(store.unrecorded())", "d.path.unrecorded()"),
                                                    (SEAL, "    out |= gap_reason(store.slots.in_flight() as i64, others);\n", ""),
                                                    (SEAL, "    out |= gap_reason(marks.abs(), others);\n", "    let _ = marks;\n")],
                                   T + "a_paused_writer_is_never_sealed_over", "right: (Inconclusive, 128, 10)"),
    "FA5_retry_a_failure": ("false-accept", [(SEAL, "if grade.result != SealResult::Inconclusive || samples == MAX_SAMPLES", "if grade.result == SealResult::Ok || samples == MAX_SAMPLES")],
                            T + "an_unstable_sample_is_retaken_and_a_violation_ends_the_sampling", "right: (Fail, 1)"),
    "FA6_commit_after_removal_uncounted": ("false-accept", [(STORE, "            self.commits_after_removal.fetch_add(1, Ordering::Release);\n", "")],
                                           T + "every_ownership_violation_fails_at_once", "published after its waiter left"),
    "FA7_park_charged_at_proposal": ("false-accept", [(SPLIT, "attempt: crate::kernel::dispatch_post_work::BlockingSendAttempt::Nr6Request,\n",
                                                       "attempt: {\n            crate::kernel::direct_ipc_counters::note_disposition(&crate::kernel::direct_ipc_counters::REQUEST, crate::kernel::direct_disposition::DirectDisposition::Completed);\n            crate::kernel::dispatch_post_work::BlockingSendAttempt::Uncounted\n        },\n")],
                                     B + "seal2_a_refused_park_is_one_failure_with_the_error_its_caller_gets", "one failure, no success"),
    "FA8_print_live_counters": ("false-accept", [(CNT, "        path.attempts,\n        path.completed,\n", "        REQUEST.attempts(),\n        path.completed,\n")],
                                T + "mutation_after_the_sample_does_not_reach_the_printed_verdict", "fn emit_quiescent( reads REQUEST"),
    # The seal refuses something legitimate.
    "FR1_gate_on_raw_totals": ("false-reject", [(CNT, "                && store.fatal_events() == 0,", "                && store.not_committed() == 0\n                && store.duplicate_release() == 0,")],
                               T + "the_archived_races_seal_and_stay_visible", "left: (Fail, 1, 1)"),
    "FR2_earlier_receive_is_a_violation": ("false-reject", [(STORE, "            | Self::LaterReceive\n            | Self::UnboundReserved", "            | Self::LaterReceive\n            | Self::DuplicateOtherReceive\n            | Self::UnboundReserved"),
                                                            (STORE, "            Self::SpentOtherReceive\n            | Self::DuplicateOtherReceive", "            Self::SpentOtherReceive")],
                                           T + "the_archived_races_seal_and_stay_visible", "left: (Fail, 1, 1)"),
    "FR3_in_flight_is_a_failure": ("false-reject", [(SEAL, "Ok(n) if n <= other_cpus => why::UNSETTLED,", "Ok(n) if n <= other_cpus => why::MISCOUNT,")],
                                   T + "a_paused_writer_is_never_sealed_over", "left: (Fail, 4, 1)"),
    "FR4_live_must_be_zero": ("false-reject", [(CNT, "            no_orphaned_lease: entered == resolved.wrapping_add(store.live),", "            no_orphaned_lease: entered == resolved,")],
                              T + "a_settled_system_seals_in_one_sample", "right: (Ok, 0, 1)"),
    "Q1_summary_uncapped": ("quiet", [(SEAL, "self.0.min(999_999_999)", "self.0")],
                            T + "the_summary_line_fits_the_console_at_its_widest", "IPC_DIRECT_SEAL_SUMMARY"),
    "Q2_summary_suppressed": ("quiet", [(CNT, "crate::yarm_log_always!(\"{}\", crate", "crate::yarm_log!(\"{}\", crate")],
                              T + "the_summary_is_emitted_once_through_the_always_visible_path", "right: 1"),
}

if __name__ == "__main__":
    if sys.argv[1:] == ["--list"]:
        for n, (k, _, t, x) in NC.items():
            print(n, k, t, x, sep="\t")
        sys.exit(0)
    wt, name = sys.argv[1:3]
    for path, old, new in NC[name][1]:
        p = f"{wt}/{path}"
        s = open(p).read()
        if s.count(old) != 1:
            sys.exit(f"{name}: {path}: {s.count(old)} matches of {old!r}")
        open(p, "w").write(s.replace(old, new))
