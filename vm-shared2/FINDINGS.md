<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# The three source questions

Paths and line numbers are at the candidate. Tests named here are in
`src/kernel/boot/fork_exclusion_tests/tests.rs` unless a path is given.

## A. Which transfers cross the fork boundary?

**Answer.** Exactly those whose envelope was written before the child is published, that the child could receive,
and that would give it an excluded object. The check and the publication are one critical section.

**How a transfer is published.** Every capability-carrying send, call and reply writes an envelope first. There
are two writers: `stash_transfer_envelope` (`src/kernel/boot/transfer_state.rs:14`, broad) and
`stash_transfer_envelope_split` (`src/runtime.rs:16000`, split). Both hold the IPC lock (rank 3). Queued,
delivered-directly and parked messages all refer to an envelope that already exists.

**The gap in the proposal.** §5.2 checked the queue (row 6) and published the child (row 7) in separate
acquisitions. A send between them would have been neither refused nor clearly a new grant. The implementation
holds task, IPC and memory (ranks 2, 3, 6) over both. Its body copies no user memory, waits for nothing and
touches no run queue.

| Case | Outcome | Test |
|---|---|---|
| envelope written before the section, takeable by the child | `WouldBlock`, no child, envelope unchanged; it drains once; the retry succeeds | `a_pending_transfer_refuses_the_fork_then_drains_once_and_the_retry_succeeds` |
| envelope written after | the fork succeeds; the transfer is a new grant on a shared endpoint | `a_send_at_every_step_of_the_fork` |
| a sender in the kernel that has not written its envelope | counts as after. **A limit, not consent.** | the same, with the send at every step |
| drained before the section | the fork succeeds | `a_transfer_drained_before_the_check_does_not_refuse` |
| a send racing the section itself | cannot enter it | `no_transfer_can_be_published_between_the_check_and_the_child` |
| ordinary object, unrelated endpoint, send-only right, bound receiver, reply | the fork succeeds | `transfers_that_cannot_reach_the_child_do_not_refuse_it` |
| the envelope carries an endpoint's receive right | followed to that endpoint, to a fixed point | `a_transferred_receive_right_is_followed` |
| the endpoint slot was reused | may refuse once too often, never too seldom: the receive path matches by slot too | `an_envelope_of_an_earlier_endpoint_in_the_slot_still_counts` |

**A capability without a region.** An inline message can carry a MemoryObject capability with
`shared_region = None`. The receiver gets the same authority. Only the region *pin* depends on the descriptor. The
check therefore reads the capability the envelope names and ignores the descriptor. Live, L5 shows both: the
region holds one pin while queued, the bare capability none, and both refuse the fork.

**Bindings.** A send that finds a waiting receiver, and every reply (NR 7), is bound to that thread. A child
has no waiting thread, so it cannot take one. NR 6 envelopes carry a Reply capability, never memory.

## B. How does the caller see a refusal?

**Confirmed defect.** AArch64 and RISC-V export the error code in `x0`/`a0` (`src/arch/aarch64/trap.rs:833`,
`src/arch/riscv64/trap.rs:932`), and their `raw_syscall` always sets `error = 0`. The typed `fork()` tested only
`error`, so a refused fork (`WouldBlock`, 7) became `Some(7)`: a parent holding a child that does not exist.

**The outcomes can be told apart.** Error codes are 1 to 11 and 255. A child's TID comes only from
`allocate_dynamic_tid_locked`, which starts at `INITIAL_DYNAMIC_TID` = 10 000. The child itself gets 0. So the
existing ABI is enough.

**Fix**, in its own commit (`34d836c`): `decode_fork_return` returns `None` for an error lane or for 1..10 000.
`fork_raw()` keeps its lanes. The epoch advances before and after every attempt, refused ones included. Tests:
`a_refused_fork_cannot_look_like_a_child` (kernel side) and `a_refused_fork_is_not_a_child`
(`crates/yarm-user-rt/tests/fork_epoch.rs`). The live rule is RETURN, on each port.

## C. Which frames have an owner?

**Answer.** A frame without a MemoryObject is legitimate and stays ordinary: program images, stacks, boot mappings.
Borrowed initramfs slices have objects that may overlap each other; `frame_owner_slot_locked` skips them on purpose.
Both keep working (`borrowed_and_undescribed_frames_still_fork`).

**What is refused**, with `WrongObject` and before anything is written (`inconsistent_ownership_is_refused_before_any_mutation`,
both routes):

- a page of an excluded object mapped as ordinary;
- a page mapped as excluded that no excluded object owns;
- an excluded object whose extent overlaps any other live object, borrowed ones included;
- an excluded page marked copy-on-write;
- a count of excluded objects that does not match the table.

The check covers whole extents and every page of an excluded run, so interior pages, partial views, read-only
aliases and peer mappings are all covered (`splits_remaps_and_aliases_follow_the_object`,
`adjacent_objects_keep_their_own_policy_in_both_orders`, `a_deliberate_grant_to_the_child_works_and_its_own_fork_excludes_again`).

## Found on the way, not changed

1. **32 objects per exiting process.** `CspaceMemoryRefs` (`src/kernel/boot/cnode_state.rs`) returns the references
   of at most 32 distinct memory objects when a process's CNode is torn down. Any more keep their reference and are
   never freed. This leaks. It never frees early.
2. **Forking leaves the parent extra objects.** After a fork, the parent's first write to a page takes a new frame, a
   new object and a new capability, and the capability to the old object stays. Together with 1, a process that
   forks often and then exits leaks frames. The witness runs L8's exiting owner first, so that it is inside the
   bound.
3. NR 4 returns success when an invalidation is not acknowledged and quarantines the frames. Existing contract; also
   tested for excluded memory.
