# Hosted negative controls — each in its own detached worktree of C4 `0e2bdbe7`

| NC | Patch | Test | Failed on (intended assertion) |
|---|---|---|---|
| NC1 | `NC1.patch` (release on Consumed does not retire) | store `lease1_release_after_consume_permanently_forbids_restore` | "a retired receive's acknowledgement is never re-armed" |
| | | `lease1_retired_receive_ack_is_not_resurrected_by_a_delayed_restore` | "no acknowledgement is claimable for a receive that no longer exists" |
| | | `lease1_cancelled_receive_ack_is_retired_not_restored` | "a cancelled receive's lease is never re-armed" |
| NC2 | `NC2.patch` (receive generation ignored by the waiter-receive predicate and the F3 claim) | `lease1_stale_descriptor_cannot_claim_a_later_receive_into_the_same_buffers` | "A's authority does not reach B, even into the same buffers". The stale NR 6 succeeded into B. |
| | | `lease1_nr7_stale_descriptor_cannot_claim_a_later_receive_into_the_same_buffers` | Same assertion. The stale NR 7 succeeded into B. |
| NC3 | `NC3.patch` (restore always refuses) | `lease1_retryable_rollback_restores_the_live_receive_lease` | `ipccall_direct_ack::is_claimable(..)`: the live receive's lease was not re-armed |
| | | `lease1_post_waiter_claim_rollback_restores_the_live_receive_lease` | Same |
| NC4 | `NC4.patch` (restore ignores `seq`) | store `lease1_stale_operations_never_touch_a_reused_slot` | `!s.restore(seq_old)`: a stale restore re-armed the reused slot |

All four controls **PASS**. Each failed its intended assertion, with no compile error.

**NC4, attempt 1.** The predeclared patch script did not apply, because its anchor matched two
sites: `retire_consumed` has the same predicate (`NC4.apply.attempt1-failed.log`). The anchor was
narrowed to the predicate inside `restore`, which is the same control as predeclared
(`apply.attempt2.py`, `../nc4.sh`). It was re-run in the same isolated worktree, reset to C4.
