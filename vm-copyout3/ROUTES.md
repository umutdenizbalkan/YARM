<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Who owns a sleeping receive, on the base

Read from source at `39ef8798`; line numbers are of that commit. "Hosted" marks what `base/` also shows by running it.

## 1. Going to sleep

`try_split_blocking_ipc_recv_into_frame` (`syscall_split.rs:4030`), after the immediate lane has found the queue empty:

| Step | Effect | Undone by |
|---|---|---|
| defer the CPU's queue advance | the trap will switch away | the unwind |
| A, rank 1 | the task is no longer current | exact unwind |
| B, rank 2 (`recv_block_phase_b_split`, `runtime.rs:7649`) | new `blocked_recv_generation`, `Blocked(EndpointReceive(cap))`, deadline, saved `BlockedRecvState` or none | exact unwind |
| C, rank 3 | waiter record `{tid, asid, generation}`; a caller's reply terminal is armed | `QueueNonEmpty`, another receiver: exact unwind, then the immediate lane again |
| after C | the deadline token of a reply wait; acknowledgements for direct NR 6 and NR 7, only with a recv-v2 state | – |
| return | frame says `WouldBlock`, `QueueAdvanceCommitted`; the trap entry saves the context, then switches | – |

**From C on the receiver can be answered by any CPU, before its own context is saved.** x86_64 saves everything but the result lanes if
`blocked_recv_state` is gone, and re-applies a recorded completion; AArch64 and RISC-V consume the record at resume
(RISC-V re-applies it after its capture).

| Receive | Saved state | Where the output goes | Acknowledged for direct NR 6 / 7 |
|---|---|---|---|
| NR 2 with metadata | `RecvV2` | payload and 40 bytes; lanes zero | yes |
| NR 5, ticks > 0, metadata in args 4, 5 | `RecvV2` and a deadline | the same | yes |
| NR 5, ticks > 0, no metadata | `LegacyTimeout` and a deadline | payload; sender, length, capability in lanes | no |
| NR 2 without metadata | **none, by design** (KERNEL_UNLOCKING, U9-RECV-QUEUE1 §1) | nothing: it can only be told to ask again | no |

A probe (NR 5, 0 ticks) and a receive that finds a message never reach B. Those are the routes of VM-COPYOUT2 and 2A.

## 2. The claim

`claim_endpoint_receive_locked` (`ipc_state.rs:5807`): rank 2, rank 3 inside. It matches endpoint generation where given, the waiter record, tid, ASID, status and
wait generation, then takes `blocked_recv_state`. Nothing else records the claim. `endpoint_receive_claimed_locked` infers
it: *blocked, right generation, no state*. A legacy NR 2 sleeper always looks like that.

| Who asks | What it does for "claimed" |
|---|---|
| `wake_waiter_for_endpoint_split` | leaves the sleeper to the claimant |
| `settle_request_after_waiter_appeared_locked` | enqueues and leaves the sleeper alone |
| `collect_due_ipc_timeout_work`, `drain_recv_timeout_post_work` (`runtime.rs:19028`, `19676`) | **does not ask** |
| `complete_blocked_waiter_delivery_split` (`runtime.rs:6182`) | **does not ask; matches by TID, then the current ASID** |
| x86_64 park capture (`exec_state.rs:4718`) | keeps the old result lanes |

## 3. Who delivers into it

| Route | Claims | Executes | Order | On a refusal after the claim |
|---|---|---|---|---|
| NR 1 plain (`runtime.rs:15236`) | yes | drain of the sender's trap | payload, metadata | envelope settled, error to sender; **claim stays** |
| NR 1 ordinary capability (`15376`) | yes | drain | payload, metadata; capability first | as above; the envelope is taken before metadata is judged |
| NR 1 / 6 reply capability (`15872`) | yes | drain | as above | NR 6 undoes record, capability, envelope; **claim stays** |
| NR 6 direct (`ipccall_direct_txn.rs`) | yes | in the call | payload, metadata | claim returned, then a queued message wakes it |
| NR 6 queued → waiter (`syscall_split.rs:8560`) | yes | drain | as the reply-capability row | as that row |
| NR 7 inline, direct | yes | in the call | payload, metadata | claim, record, lease returned |
| NR 7 with a capability (`syscall_split.rs` `DeliverBlockedWithCap`) | yes | drain | as the ordinary-capability row | record, terminal, envelope returned; **claim stays** |
| NR 7 to a caller that is not acknowledged | no | – | – | `WouldBlock`, "caller not yet blocked" |
| fault report (`runtime.rs:8395`) | yes, plain producer, sender 0 | drain of the fault's trap | payload, metadata | report dropped; **claim stays** |
| fault report, buffered lane | no | – | – | refused if a waiter exists; never wakes |
| shared region | yes | drain | own transaction | outside this pass |

- *The drain is not always run.* NR 1 and NR 6 answer `PostWorkCommitted` and fall through to it. NR 7 answers `Complete`, and the shared entry of x86_64
  and AArch64 returns there (`trap_entry.rs:1725`). RISC-V drains explicitly (`trap.rs:3798`, VFS-LIFETIME1), and its
  comment says the other two fall through. They do not. The stash holds one item and `store` overwrites.
- *An error of the drain is fatal.* `trap_entry.rs:2008` and `riscv64/trap.rs:2278, 3811` pass it on; x86_64 halts
  (`descriptor_tables.rs:1881`), AArch64 stops in a `wfe` loop (`boot.rs:7513`), RISC-V prints `RISCV_TRAP_HANDLE_FAILED`.
- *The sender's result.* Set before the drain. On AArch64 it is also already exported into the saved context.

**Earliest irrevocable step.** For the deferred routes the claim: nothing on their error paths returns it. For capability routes the envelope, taken before the drain. For the direct
routes the record's `Consumed`; everything before is undone.

## 4. What else ends a sleeping receive

| End | Checks | Against a claim |
|---|---|---|
| ordinary deadline | tid, ASID, generation, status, deadline, no token | wins, although a delivery holds the receive (hosted) |
| deadline of a reply wait | record, terminal, generation, exact waiter | the terminal decides; the reply holds it (hosted, control) |
| server death | the same terminal | the same |
| exit of the sleeper, or of its process | status leaves `Blocked` | the claim's identity check fails; a deferred copy still goes to the ASID in the snapshot |
| endpoint destroyed | takes the waiter | the claimant's completion still runs, by TID |

## 5. Left out, with the reason

- *The broad producers and `complete_blocked_recv_for_waiter`* (`syscall.rs`, `syscall/ipc.rs`, `boot/ipc_state.rs` 7503–8579). The production trap entry has
  no broad acquisition left (`trap_entry.rs:1819–1860`); only hosted tests and raw adapters call them.
- *Receives that take a message themselves.* They never publish a waiter. Repaired by VM-COPYOUT2 and 2A, whose tests stay.
- *Shared regions, NR 30.* Excluded by the assignment.
