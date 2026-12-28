<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Who owns both frames during a private copy

Base `3e712420`, `src/runtime.rs`, `cow_private_copy_split`. A store fault and NR 18 (`fence_writers`) use the same
function. No lock is held in the steps marked ○.

| Step | Base: destination | Base: source | Now: destination | Now: source |
|---|---|---|---|---|
| look at the page (ranks 5, 6) | – | its mapping | – | its mapping **and a hold of the copy's own** |
| ○ wait for other CPUs, if a fork is pending | – | its mapping, if nobody removes it | – | hold |
| take a frame | object + **capability in the process** | " | the transaction | hold |
| ○ copy the bytes | object + capability | " | the transaction | hold |
| compare and install | + mapping | mapping → identity hold (object only) | object, capability and mapping, at once | mapping → identity hold; no object: the copy's hold goes on |
| ○ wait for other CPUs | mapping | identity hold; **nothing** without an object | mapping | identity hold, or the copy's |
| settle | mapping | released if acknowledged | mapping | released if acknowledged |
| not installed | slot and object taken back; **a child's copy of the capability stays** | – | frame given back | hold given back |

## F1. The destination

The fork's list is taken at rank 4 after the clone (`snapshot_inheritable_caps_split`), then each capability is delegated.
`baseline/base.log.gz`, test `no_child_gets_the_page_of_a_copy_in_progress`: 56 schedules, of which 5 fail on the base.

| Copy held | The fork | Copy goes on | Base: the child gets |
|---|---|---|---|
| before the install | protects another writable page, so overtakes | after the delegation (`BeforePublish`, `AfterPublish`) | the abandoned page. The link's source slot is gone; the object lives until the child exits |
| before the install | finds every page marked, so does not overtake | after the list (`AfterCapSnapshot`, `BeforePublish`, `AfterPublish`) | the parent's private page, still being prepared when it was listed |
| before the install | overtakes | `AfterCapSnapshot`: listed, not yet delegated | nothing: the rescan of VM-COW-ORDER1 |
| before the install | any | before the list | nothing, or the committed page: ordinary inheritance |
| before the copy | any | any | nothing: the object does not exist yet |
| any | fails | any | no child; the unwind takes every delegation back |

Admission lets every row happen: nothing serializes a fork with a fault of another thread. The clone does not wait for a
copy, and a fork that protects nothing leaves the copy valid. `copies_that_are_overtaken_leave_nothing_however_often`: with
two copies in hand the base's child has two such capabilities after one round (7 against 5). There is no bound of one.

Now the object, the slot and the mapping appear in one hold of ranks 4, 5 and 6 (`boot/private_page.rs`). The list is
taken at rank 4, so it is before that hold or after it. The only capability that a child can get is of a page that the
parent has committed: that is ordinary inheritance, which stays as it was.

## F2. The source

`retire_mapping_to_hold_locked` starts at the replacement; before it only the mapping counted. What can remove the last
mapping while the copy waits or reads:

| Event | How the frame becomes free | Tested as |
|---|---|---|
| NR 14 unmap, after the capability is released | the last map reference goes; the object is reclaimed after the invalidation | `Unmapped` |
| the same, and NR 13 at the same address | " | `Replaced` |
| a sibling's own private copy, and the sharer exits | " | `Copied` |
| the fork that shared the page is undone, and then unmap | " | `Undone` |
| the last sharer's teardown, for a frame without an object | freed because no address space maps it | `Bare` with each of the above |

Does waiting for the invalidation protect the read? The remover waits until every CPU has dropped its translation, but
the read does not go through a translation of the user page. On x86_64 the copying CPU does not answer an interrupt while
they are masked, which delays the remover by accident; it does answer from its own wait in the second step. RISC-V's
firmware answers for it, and AArch64's broadcast needs no answer. So there is no rule to rely on, and the frame gets a count.

`a_page_stays_its_own_until_it_has_been_read`: 3 kinds of backing × 4 events × 3 steps × 2 routes = 72 cases. When the
event is over, the test takes every free frame of the allocator. On the base the page that is being read is
among them in each case that has a free path: 66. In the other 6 (`Bare`, `Undone`) the frame is not freed by an unmap
at all; there the test expects the allocation to remain. 22 of the 66 are after the last byte was read and before the install; they
were harmless and are listed because the hold covers them. Bytes are not judged: the hosted memory model is keyed by address
space and address and would show old data either way.

Borrowed memory (initramfs pages) does not belong to the allocator. `hold_frame_locked` takes nothing there, and
nothing is given back.

## Every way out

| Outcome | Destination | Source hold | Test |
|---|---|---|---|
| no space, absent, writable, not marked | none yet | none yet | existing |
| identity changed; no answer before the copy | none yet | `drop_source` | `every_ending_gives_the_page_back_once` |
| no frame | none | `drop_source` | " |
| overtaken; copy failed | `rollback` | `rollback` | " |
| object table or capability space full; mapping refused | `withdraw_locked` in the hold, `rollback` | `rollback` | `a_copy_that_cannot_commit_leaves_nothing` |
| installed, object | mapping | in the installing hold | `every_ending…`, `a_replaced_page_waits_for_every_cpu` |
| installed, no object | mapping | after the acknowledgement; kept without one | `a_replaced_page_waits_for_every_cpu` |

## Capabilities (D1)

Nothing changed in the policy or the code. `a_released_capability_is_inherited_only_if_the_fork_had_taken_it` releases a
capability with NR 22 at each step of a fork, once with the object mapped and once without. Released before the delegation:
the child does not have it, the fork succeeds, and an unmapped object is gone. After: the child has its own, which keeps the
object until the child exits. `a_delegation_that_fails_for_another_reason_still_fails_the_fork` fails the first, second and third
delegation: `CapabilityFull`, and every owner is as before.
