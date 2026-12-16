# qual-2 hosted negative controls, on C5 `7aa2ea31`

As Addendum 2 declares, the controls ran one at a time in one detached worktree at C5, reset
between controls. `../nc/apply2.py` applies each patch (`../nc2.sh`). Every control records
`head=7aa2ea316017 porcelain=0` before it is applied. Each test exits rc 101 on the intended
assertion, with no compile error.

| NC | Patch | Test | Failed on (intended assertion) |
|---|---|---|---|
| NC1 | release on Consumed does not retire | store `lease1_release_after_consume_permanently_forbids_restore` | "a retired receive's acknowledgement is never re-armed" |
| | | `lease1_retired_receive_ack_is_not_resurrected_by_a_delayed_restore` | "no acknowledgement is claimable for a receive that no longer exists" |
| | | `lease1_cancelled_receive_ack_is_retired_not_restored` | "a cancelled receive's lease is never re-armed" |
| NC2 | the waiter-receive predicate and the F3 claim ignore the receive generation | `lease1_stale_descriptor_cannot_claim_a_later_receive_into_the_same_buffers` | "A's authority does not reach B, even into the same buffers" |
| | | `lease1_nr7_stale_descriptor_cannot_claim_a_later_receive_into_the_same_buffers` | Same assertion. The stale NR 7 returned `Ok(IpcReplyDirectSuccess…)` into B. |
| NC3 | restore always refuses | `lease1_retryable_rollback_restores_the_live_receive_lease` | `ipccall_direct_ack::is_claimable(fx.eidx, fx.egen)` |
| | | `lease1_post_waiter_claim_rollback_restores_the_live_receive_lease` | Same |
| NC4 | restore ignores `seq` | store `lease1_stale_operations_never_touch_a_reused_slot` | `!s.restore(seq_old)` |
| NC5 | C4's publication: verify in one IPC-lock section, commit after leaving it (both bodies) | `lease1_a_removal_cannot_land_between_the_publication_check_and_its_commit` | "no acknowledgement is claimable for a receive that no longer exists" |
| | | `lease1_nr7_a_removal_cannot_land_between_the_publication_check_and_its_commit` | "no reply acknowledgement is claimable for a receive that no longer exists" |

All five controls **PASS**.

`lease1_a_removal_before_the_publication_cancels_it` has no control. Its removal lands before
the locked section, so it cancels the reservation under C4 and C5 alike. It pins the
`not_committed` + cancel accounting that the live T_settle x86_64 boot shows (`../B2/DISPOSITIONS.md`).
