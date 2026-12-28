<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Audit against the design

Hosted tests are in `src/kernel/boot/fork_exclusion_tests/tests.rs`; `vm::` ones in `src/kernel/vm.rs`. L-numbers are
the live cases.

## §2.6 What a child can do with inherited authority

| Path | Now | Shown by |
|---|---|---|
| inherited capability, sent to itself | not inherited: filtered from the snapshot, asked again at the reference | `adjacent_objects_…`, `the_reference_commit_asks_again`; L4 |
| region queued on an inherited endpoint | the fork is refused | `a_pending_transfer_…`; L5 |
| object created or received between clone and capability copy | excluded from birth, so not inherited | `a_capability_acquired_during_the_fork_is_not_inherited`; L6 |
| second mapping of the object | covered: the policy follows the object | `splits_remaps_and_aliases_follow_the_object` |
| NR 13 | cannot name an existing object | source, unchanged |
| NR 3 | needs an AddressSpace capability, never inherited | source, unchanged |
| DmaRegion | never inherited; a queued one over excluded memory refuses the fork | `a_dma_region_over_excluded_memory_counts` |
| NR 4 with a child alive | the parent releases, the frames are reused, the child sees nothing | `the_parent_can_release_and_reuse_the_frames_while_the_child_lives`; L8 |
| NR 22 | drops one slot; the mapping stays excluded | `relinquishing_the_capability_keeps_the_mapping_excluded` |
| exit | the backend's own references keep the frames until it lets go | L8 |

## §5.1 Where the policy lives

| Question | Shown by |
|---|---|
| aliases, partial maps, subranges | `splits_remaps_and_aliases_follow_the_object`, `adjacent_objects_keep_their_own_policy_in_both_orders` |
| descendants | `a_deliberate_grant_to_the_child_works_and_its_own_fork_excludes_again`; L8's grandchild |
| mappings in the peer | the same test: the holder's own fork excludes too |
| queued capabilities | the envelope names the object; the object is asked (no copied bit is needed) |
| registration racing the fork | L6; `a_send_at_every_step_of_the_fork` |
| existing memory cannot be converted | there is no interface that changes the field; `nr13_mode_3_creates_an_excluded_object_on_both_routes` |
| ABI: `0x1` ordinary, `0x2` ignored, `0x3` excluded, undefined bits refused | the same test, `nr13_bit_1_without_bit_0_is_still_ignored`, `src/kernel/boot/storage_transport_tests/tests.rs` |

## §5.4 Failure

| Failure | Shown by |
|---|---|
| refused in the preflight | `inconsistent_ownership_is_refused_before_any_mutation`, `run_budgets_at_capacity` |
| part-way through the clone | `a_clone_that_fails_part_way_never_touched_the_excluded_pages` |
| shootdown not acknowledged | `an_unacknowledged_invalidation_refuses_only_a_fork_that_owes_one`; L7 (injected) |
| reservation, publication, enqueue | `a_fork_that_fails_at_any_step_leaves_no_trace`; L7 (injected) |
| the ordinary page a sibling wrote stays on its private frame, bytes kept | `a_sibling_write_survives_a_failed_fork_on_its_private_frame` |
| release not acknowledged | the same test as for the shootdown: object and frames stay held |

## Structure

Runs of different policy never merge (`vm::tests::runs_never_mix_fork_policies`: all 120 arrival orders, bridge, split,
replacement). `MemoryObject` stays 64 bytes and a run 32; both are compile-time assertions, so every freestanding
build checks them.
