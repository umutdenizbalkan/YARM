<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# When an ordinary receive keeps the message

Subject: NR 2 and NR 5 on the split route of `5b04313ec66739f55d784b494d2be8443e844018`, from
`recv_user_message_split` (`src/runtime.rs`) through `receive_into_user_memory_split`, `Next::settle`,
`make`, `take` and `undo` (`src/kernel/boot/recv_commit.rs`) to the frame.

**Order of work.** The base results below come from unmodified kernel logic (`baseline/hosted`: new tests
and a test-only lock hook). The assignment asks for this table before any change to production code. A
draft of the repair was already in an uncommitted working tree when the table was published. It was not
committed, and it did not influence a base result.

## 1. Outcomes on the base

"Refill" is the first waiting sender's message moving into the freed place and that sender being woken.
"Kept" means: same position, same envelope, same pins and notification references, no link, no reply record
change, no refill, no wake. A page that this call made private stays private in every row.

| # | Cause | Message | Refill | Capability, link, record | User bytes | Error in the frame |
|---|---|---|---|---|---|---|
| 1 | delivered | taken once | yes | one slot; a grant has its link, a CALL its bound record | all | none |
| 2 | empty | – | – | – | none, no page touched | NR 2 parks; NR 5 with 0 ticks `WouldBlock` 7; finite: parks, later `TimedOut` 9 or a message |
| 3 | endpoint gone or replaced, no right | not touched | no | – | none | as the look-up says |
| 4 | a page cannot be made private: frames (or entries for their owners), objects, slots (`MemoryObjectFull`, `CapabilityFull`) | **kept** | no | untouched | none | `Internal` 255 |
| 5 | one free slot, a COW page and a message with a capability (two-slot rule) | **kept** | no | untouched | none | 255 |
| 6 | another CPU did not acknowledge an invalidation, before or after the install | **kept** | no | untouched | none | `WouldBlock` 7 |
| 7 | 16 rounds without a commit | **kept** | no | untouched | none | 7 |
| 8 | the receiver's table is full when the capability is made, and no `for_syscall()` succeeded in this call | consumed | yes | envelope ended; pin, notification reference given back; a CALL's record is ended | none | 255 |
| 9 | as 8, but this call's own private page took a slot | **kept** | no | undone completely | none | 255 |
| 10 | **as 8, but a recheck in this call returned Ok without installing a page** | **kept – wrong** | no | undone completely | none | 255 |
| 11 | the table of delegation links is full, no page prepared | consumed | yes | mint undone | none | 255 |
| 12 | **as 11, with a page prepared in this call** | **kept – wrong** | no | mint undone | none | 255 |
| 13 | a notification's reference count is at its limit (`u32`) | as 11 / 12 | as 11 / 12 | nothing minted | none | 255 |
| 14 | the envelope is stale, a reply sent as a grant, a CALL withdrawn by its caller | consumed | yes | none; nothing to answer | none | `WrongObject` 5, or what the envelope says |
| 15 | bad metadata pointer | consumed | yes | undone | none | `PageFault` 8 |
| 16 | short buffer | consumed | yes | undone | v2: metadata only, without a capability | `InvalidArgs` 2 |
| 17 | bad payload pointer | consumed | yes | kept by the receiver, named in the metadata | v2: metadata; no payload prefix | `PageFault`, and the fault is recorded |

NR 5's deadline that an earlier step left is used up by every answer. Rows 4 to 9 are answers: the caller is
not parked and has no deadline any more. A finite wait is not continued.

**Producers of `CapabilityFull` in `make`.** Three: no slot (`install_cnode_slot_locked`; a mint into an
existing table fails for no other reason), no entry in the table of links
(`record_delegation_link_locked`, after the mint, which it undoes), and the notification count. The base
gives all three the same `Mint(CapabilityFull)`, so row 9's test cannot tell them apart.

**The flag.** `prepared` was set by every `for_syscall()? == Ok`: also for `RefusedOvertaken`,
`AlreadyWritable`, `NotCowMarked` and `MappingAbsent`, where this call installed nothing. It lasted for
the call.

## 2. What the frame says

`CapabilityFull` and `MemoryObjectFull` both become `SyscallError::Internal`, 255. The code is all that
reaches the frame: x86_64 and AArch64 at `src/arch/trap_entry.rs:1765` (AArch64 then copies it to x0 and
zeroes x1 to x5, `src/arch/aarch64/trap.rs:833`), RISC-V at `src/arch/riscv64/trap.rs:2070` (a0, and
zero in a1 and a2). So **255 does not say whether the message is still there**, in the base or after the
repair. A caller may try again. It may get the kept message, or the next one, or see it lost by row 8, or find
that another receiver has it. `WouldBlock` 7 means "empty" for NR 5 with 0 ticks and also rows 6 and 7:
`ipc_recv_v2_timeout_quiet` and `ipc_recv_with_deadline` turn 7 and 9 into `Ok(None)`, so **`Ok(None)` can
mean that work is still queued.** A loop that polls gets it later. Code that takes one `Ok(None)` as "drained" may
be wrong.

## 3. The two-slot rule

A private page takes a slot of the receiver's table, and so does the capability. With one free slot the page would
take it, and the *next* call, with a writable page and a full table, would lose the message by row 8. So no page
is made private for a message with a capability unless two slots are free (row 5). This is stable: the call
can be repeated, always 255, always kept, until slots come free or the page stops being copy-on-write. Until
then the message blocks the endpoint's head and its waiting senders. That is the cost of the rule, and it stands.

Row 9 is the race that the rule cannot see: two slots at the look, one page installed, and someone takes the
other. It is kept **for this call only**. The page is writable now, so if the caller asks again before a slot
comes free, that is row 8 and the message is consumed (shown on the base: `a_slot_that_goes_during_the_call`).

## 4. Reproduced on the base

All with production owners, a distinct sender and receiver, and the same assertions for base and candidate.

| Test | Base | Reachable by programs? |
|---|---|---|
| `a_full_link_table_ends_the_message_on_the_first_call` | 4 of 8 cases fail: the four with a shared page. First call `Err(255)`, still queued, sender not woken; second call `Err(255)`, consumed, woken. With a writable page the first call consumes | **Yes, by capacity.** The table is filled by 4096 real grants (NR 1, NR 5) into four other processes (1024 slots each, 4096 links). The production profile has 512 slots and 2048 links, so five receivers of grants do it. Links go when a holder is reaped, by NR 22 or by revocation |
| `a_copy_that_installed_nothing_keeps_nothing` | 12 of 12 cases fail | yes: a sibling prepares the page while this call copies |
| `the_next_message_is_judged_by_itself` | 6 of 48 cases fail: a sibling's page kept B, whatever A was | yes: another receiver takes A |
| `a_slot_that_goes_during_the_call`, `a_full_table_and_a_writable_page_cost_the_message`, `a_private_page_does_not_take_the_capabilitys_slot` | pass | – |
| notification count at `u32::MAX` | not run | no: 2^32 live references do not fit in the tables |

The fourth failure in `baseline/hosted` (`a_page_that_cannot_be_prepared_costs_no_message`, 72 cases) is a mistake in
the new test, not in the kernel: its check of what was used up counted free frames, but the hosted allocator runs out of
entries for owners first, and its objects were never taken. It is corrected before the candidate.

## 5. Repair

The decision is about one cause, so it is made from that cause. In `settle`:

* `make` reports a missing slot by its own name, `MintRefusal::NoSlot`. Links and notification counts stay `Mint`.
* the call remembers only that **it installed a page** (`CowRecovery::Committed`), i.e. took a slot from the table.
* `NoSlot` and such a page: row 9, kept. Everything else: consumed, and the next sender goes on (rows 8, 11).

Rows 10 and 12 become rows 8 and 11. Row 9 does not depend on which message the page was prepared for. The page
took a slot from the receiver's table, and without that the present message, A or B, would have fitted. So no
message is compared with an earlier one, by bytes or otherwise.

Not changed: ABI v17, error numbers, D1, D2, FIFO, locks and their order, the number of rounds.

Not chosen: keep on every failure (a full link table would block the endpoint for good); drop row 9 (it would
lose a message for a page this very call made); reserve the slot in the copy (a VM change).
