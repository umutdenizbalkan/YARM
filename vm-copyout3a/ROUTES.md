<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Who owes a sleeping receiver its wake, on the base

Read from source at `6b5a106f`; line numbers are of that commit. `base/` shows by running what is marked **run**.
"Record" is the endpoint's waiter record `{tid, asid, wait generation}` (rank 3). "Claim" is `claimed_recv_generation` (rank 2).

## 1. The wake after a queued message

| Step | Owner | What it knows of the wait |
|---|---|---|
| the message goes on the queue | the route, rank 3 | – |
| find the record; if a delivery holds the claim, leave the receiver to it; else **take the record** | `wake_waiter_for_endpoint_split` (`runtime.rs:15861`), ranks 2 → 3 | everything, but `take_endpoint_waiter` returns only `{tid, asid}` |
| *no lock held* | nobody can find the wait by its record now. The deadline can still end it: it looks at the TCB only | – |
| publish `WouldBlock` for any blocked endpoint receive of `{tid, asid}` | `wake_taken_endpoint_waiter_split` (`:15915`), rank 2 | identity. The generation is read from the TCB *now* |
| *no lock held* | status still `Blocked`, deadline still armed | – |
| `Runnable`, deadline and reply token cleared | `wake_tid_to_runnable_split` (`:6776`), rank 2 | **the TID.** Accepts Blocked, Runnable and Running. Runs also when nothing was published |
| a place in the run queue | the same, rank 1 | can be refused (`QueueFull`) after the status is `Runnable` |

## 2. Route by route

| Route | Queues at | Wake | A failed wake |
|---|---|---|---|
| NR 1, no saved state (legacy NR 2) | `syscall_split.rs:3270` | §1 | discarded, `:3339` |
| NR 1, delivery refused `NotReady` or claim lost | the same | give-back first (row below), then §1 | discarded |
| NR 6 queued, no waiter seen | `:8332` | §1 | discarded, `:8357` |
| NR 6 `WaiterAppeared` | `settle_request_after_waiter_appeared_locked` (`ipc_state.rs:5945`), ranks 2 → 3 in one hold with the exact generation: message, `WouldBlock`, record removed. **Status and deadline stay** | second half of §1 by identity, `:8447` | logged |
| NR 7 queued, with a grant or without | `commit_queued_reply_locked` (`ipc_state.rs:2005`), rank 3: message, record taken without asking for a claim, one-shot spent | second half of §1 by identity, `:10250` | logged |
| fault report beside a waiter | `runtime.rs:8547` | §1 | discarded, `:8557` |
| exit report to supervisor and PM | `runtime.rs:2416` | §1 | discarded |
| transfer-revoke report | `capability_lifecycle_state.rs:1478`, rank 3: message, record taken without asking for a claim | **by TID only, and no answer is published** | discarded |
| a parked delivery gives the receive back | – | `give_back_receive_split` (`parked_delivery.rs:270`), after the promised place was **released** (`:343`) | discarded |
| a direct NR 6 / NR 7 gives it back | – | §1 (`ipccall_direct_txn.rs:690`, `:1329`) | discarded |

A second sender during a claim queues and leaves the wake to the claimant (`ENDPOINT_WAKE_LEFT_TO_CLAIMANT`). The claimant owes it from then on,
and has given up its place when it pays.

## 3. The place in the run queue

| Who | Reserves | Refused |
|---|---|---|
| parked delivery (NR 1, NR 6 ordinary, fault report) | before the claim | `WouldBlock` to the sender; nothing happened |
| receive, send and reply deadlines, server death | before their claim | later pass, the deadline stays armed |
| the wake of §1 | **never** | the receiver is `Runnable` and nowhere |
| direct NR 6 | never; enqueues last | whole publication rolled back, `Internal` to the caller |
| direct NR 7 | never; enqueues last | rolled back **after both reply capability slots were revoked** (`ipccall_direct_txn.rs:1477`): `authority_restored=1`, `Internal`, and the capability is gone |

A full queue is reachable by ordinary load: a level of one CPU holds 64 user entries (`MAX_RUN_QUEUE`), and 65 ready threads of one priority with
that home CPU are enough. The limit per CPU (`MAX_RUN_QUEUE_TOTAL`, 195) is reachable with priorities of the RT profile. The tests fill the
queue with registered tasks through `enqueue_on_cpu`, not with reservations.

## 4. The rivals

| Rival | Finds the wait by | Can it win between the two holds of §1? |
|---|---|---|
| ordinary deadline (`drain_recv_timeout_post_work`, `runtime.rs:19432`), collected before or not | TCB: tid, asid, generation, blocked, unclaimed, deadline | **yes** |
| reply deadline (token of a call) | the call's terminal | no, on NR 7's route: the accepted reply has spent the record. The timed NR 7 cases in `base/` never see it win |
| server death | the same record | no, as above |
| exit of the receiver | TCB | yes; the old wake then finds no blocked receive and an `Exited` status, and stops |
| another delivery | the record | no: the record is gone |
| end of the endpoint | the record | broad owner only (`destroy_endpoint`); no production trap reaches it. Used in one hosted test |

So NR 7's own taken receiver cannot be overtaken by a second wait, NR 6's settled one can, and a shared helper is not the proof: each was run.

## 5. The page of another writer (V1)

`cow_private_copy_split` (`runtime.rs:9096`): the new mapping is visible when the install hold ends (`Step::Installed`). The invalidation is requested
after that, with no lock. `note_unacknowledged` is set only once the request has failed (`:17279`).

| Port | What ends the old translation on the CPU that ran the receiver | In the interval |
|---|---|---|
| AArch64 | broadcast `tlbi` and `dsb ish` inside the install hold | closed before the hold ends |
| RISC-V | every dispatch of a user thread writes `satp` and fences | the receiver's dispatch is the fence |
| x86_64 | its answer to the request, or a CR3 load at dispatch, **which is skipped for a root that is loaded already** (`x86_user_root_resident`) | open: flag not set, request not posted, waiting for the mailbox, or posted and not taken |

An x86_64 request that is already pending when the CPU returns to user mode is taken before the first user instruction. That closes "posted and pending",
not "not yet posted" and not "mailbox busy".

## 6. Not in this pass

- The broad owners (`KernelState::wake_waiter_for_endpoint` and its callers in `restart_state.rs`, `scheduler_state.rs`, `fault_state.rs`, `ipc_state.rs`): the
  production trap entry has no broad IPC route; they serve hosted tests and boot.
- Shared-region delivery (`shared_region_txn.rs:1070`): takes the record of a receive it completes, does not queue beside it.
- A page replaced by a *mapping* call of the receiver's own process (NR 3 over an existing page) has the same interval. That thread replaces the
  buffer of its own waiting receive. Recorded, not examined further.
- A thread that is running, receives for itself and returns without a dispatch on its CPU has no fence at all in the interval of §5 except its
  answer. That is the receiver's own copy-out, not a delivery to a sleeper. Recorded.
