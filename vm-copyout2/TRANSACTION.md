<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# VM-COPYOUT2 · the receive transaction, written before any code

Base `1086ce9e887ff3a982081c6b579aeecfd27bde5e`. Everything in §1–§3 is read from source at that
commit; `RESULTS.md` says what was then observed.

## 1. Routes

| Route | Entry | Argument slots | In scope |
|---|---|---|---|
| NR 2, message available | `try_split_ipc_recv_queued_plain_into_frame` | 1/2 payload, 3/4 metadata | yes |
| NR 5, ticks 0 or > 0, message available | `try_split_ipc_recv_timeout_immediate_into_frame` | 1/2 payload, 3 ticks, 4/5 metadata | yes |
| message that raced a park (`QueueNonEmpty`) | the same two entries, called again | same | yes, same code |
| receive that parked and is completed by a sender or a reply | `complete_blocked_recv_for_waiter` and its split forms | saved state | no: another task's memory |
| shared-region message (`OPCODE_SHARED_MEM`) to a user receiver | `complete_recv_boundary_shared_region` | same | no; keeps its route and its order |
| NR 30, NR 23/29 | own files | — | no |
| broad NR 2 / NR 5 (`syscall/ipc.rs`) | `dispatch`, hosted tests only: the live family entry cannot answer `NotHandled` for a recognized receive | same | retained adapter, unchanged |
| witness-only notification probe (NR 5, three IRQ witness features) | `witness_notification_probe_into_frame` | 4/5 metadata | retained adapter, unchanged |

All three ports reach the two entries through `try_split_dispatch_into_frame`; the slots do not
differ by port. A caller with no address space (kernel-register receiver) has no user output and
keeps its own arm.

What the queue can look like at the take (`endpoint_take_with_refill_locked`, one rank-3 hold):

| Head | Waiting sender | Today | Reachable for the caller |
|---|---|---|---|
| yes | no | dequeue | yes |
| yes | yes | dequeue, the first live waiter's message takes the free slot, its sender is owed a wake | yes |
| no | yes | the waiter's message is delivered without passing the queue, wake owed | yes: `commit_blocking_send_split` publishes the waiter without looking at the queue again, so a queue that was full when the sender looked can be empty by then |
| no | no | `Empty`: probe answers `WouldBlock`, anything else parks | yes |

## 2. What the base does, in order

rank 3 endpoint resolve · rank 3 take and refill (**the message is gone here**) · rank 3 envelope
consumed · ranks 2/4 source and receiver CNode · rank 3/6/4 mint and delegation link, or rank 4
reply mint then rank 3 alias · frame lane · ranks 2/1 sender woken · for v2, 40 single-byte writes
of metadata, each with its own rank-5 and rank-6 hold · size check · one such write per payload
byte.

| Outcome in the base | Message | Capability | User memory | Answer |
|---|---|---|---|---|
| all written | delivered | kept | metadata, payload | ok |
| envelope, source, rights, CNode or slot failure | consumed | none | nothing | that error; **the owed sender wake is dropped** (see D1) |
| v2 metadata not writable, copy-on-write included | consumed | rolled back | prefix of metadata | `PageFault` |
| buffer shorter than the message, plain | consumed | rolled back | nothing | `InvalidArgs` |
| the same, v2 | consumed | rolled back | metadata, naming the capability that was rolled back | `InvalidArgs` |
| payload not writable, copy-on-write included | consumed | kept | metadata, prefix of payload | syscall returns, frame says `PageFault`, fault recorded |

`IPC_RECV_QUEUED_TAKE_ROLLED_BACK` in the log means "consumed and not delivered". It never means
that the queue was restored.

So R1: `copy_to_user_split` refuses a copy-on-write page with the error of an invalid pointer, after
the take. R2: up to 168 separate holds, and a fork's clone (one hold of ranks 5 and 6) fits between
any two of them.

**D1**, found while reading: `recv_queued_split_phase_a_split` and
`complete_recv_boundary_ordinary_cap` return on a materialization failure without applying
`wake_tid`. The sender's message was refilled into the queue or delivered, its waiter entry is gone,
and nobody wakes it. The broad route wakes right after the take (`ipc_recv_with_optional_deadline`)
and does not have this. It belongs to settlement, so this pass repairs it for these two entries.

**D2**, found while reading: the endpoint is resolved (index and generation) in one rank-3 hold and
taken from by index alone in the next. An endpoint destroyed and replaced in between would be read
by a capability to the old one.

## 3. Is "wake before writeback" a contract?

`KERNEL_LOCKING.md` §56.5 and the markers say `phase=before_writeback`. The rule was written so that
the split route matched the broad route line by line. What it protects is: a sender whose message
was accepted is woken whatever the receiver's copy does. `IPC.md` and `SYSCALL_ABI.md` promise no
order between a sender's wake and the receiver's user memory. A sender has no way to see that
memory unless it shares the receiver's address space, and then it saw *less* under the old order: it
could run before the bytes were there.

The literal order cannot be kept together with R1. Waking needs ranks 2 and 1, so all higher ranks
have to be released between the take and the write. A fork in that gap shares the pages again, the
write needs new private copies, and those can fail for lack of memory after the message has been
consumed. The choice is therefore: commit, then wake, before the syscall returns and on every
outcome that took. Nothing that is promised to users changes. This is not an incompatible choice, and
no decision is needed. The markers of these two entries say `phase=after_commit`; the shared-region,
NR 30 and broad owners keep their order and their text.

## 4. The transaction

```
read, no lock kept:  receiver's TID, ASID, process; endpoint object {index, generation}
repeat at most 16 times:
  one hold of ranks 3 → 4 → 5 → 6 (rank 4 only if the message carries a capability)
     endpoint still {index, generation}?                      no → that error, nothing changed
     look at the head, else the first live waiter's message   none → Empty, no page looked at
     shared region                                            → take, hand to its own route
     capability from a task whose process is not known yet    → release, read it at rank 2, repeat
     project the message; compute the outputs it really has
     judge every page of all of them                          one needs a private copy → release,
                                                                 cow_private_copy_split, repeat
     COMMIT: take and refill · consume envelope · mint, link or alias · write metadata, payload
  after the hold: frame, wake the sender, log
```

* **Input identity.** Nothing observed in one round is used in the next, except the source task's
  process ID, which never changes for a TID, and it is matched against the envelope again. The
  message that is delivered is whatever is next in the hold that commits. Two messages with equal
  bytes need no comparison.
* **A competing receiver, an endpoint replacement, a fork, an unmap** can only come before or after
  the committing hold. Each of them needs rank 3 or rank 5.
* **Fork.** The clone holds ranks 5 and 6 throughout, so a child has all of the output or none.
  Capabilities are listed later, at rank 4, one by one: a child forked just before the commit may
  still inherit the new capability while its memory does not name it. That is the ordinary
  per-capability inheritance and is not changed.
* **Discarded grants.** A mint that is undone is undone inside the same hold. No rank-4 reader sees
  it.
* **Overlap.** Metadata is written first and the payload over it, as before.
* **Lock order** is ascending. No remote CPU is waited for under a lock: `cow_private_copy_split`
  runs between holds and keeps its source hold, protection stamp and acknowledgements.

What is judged:

| Case | Outputs judged | Outputs written |
|---|---|---|
| plain, fits | payload | payload |
| plain, short | none | none |
| v2, fits | metadata, payload | metadata, payload |
| v2, metadata pointer invalid | metadata | none |
| v2, short | metadata | metadata |
| v2 or plain, payload pointer invalid | metadata | metadata |
| payload of length 0 | metadata if v2 | metadata if v2 |

## 5. Proposed outcomes

| Outcome | Message | Refill and wake | Capability | User memory | Answer |
|---|---|---|---|---|---|
| success | delivered once | done, woken once | one, named in the metadata | all | ok, first call |
| private copy impossible: no memory, slot or object (`MemoryObjectFull`) | **stays, same position** | none | none; envelope and pins untouched | unchanged bytes; pages already made private stay private | that error |
| private copy: another CPU did not answer | stays | none | none | same | `WouldBlock` |
| 16 rounds without a commit | stays | none | none | same | `WouldBlock` |
| the capability slot is missing only because this call used slots for private pages | stays | none | none | same | `CapabilityFull` |
| endpoint gone | — | none | none | nothing | as before |
| empty | — | none | none | no page touched, none made private | as before: `WouldBlock`, or park |
| failed materialization, otherwise | consumed | done, **woken** (D1) | none | nothing | as before |
| v2 metadata pointer invalid | consumed | done, woken | none (undone) | nothing | as before, `PageFault` |
| short, plain | consumed | done, woken | none (undone) | nothing | as before, `InvalidArgs` |
| short, v2 | consumed | done, woken | none (undone) | metadata, with "no capability" where the base named the one it had taken back | as before, `InvalidArgs` |
| payload pointer invalid | consumed | done, woken | kept, named in the metadata | metadata if v2; the base could also leave a prefix of the payload, now none | as before, frame `PageFault`, fault recorded |

Two visible differences outside the repaired cases, both in calls that fail: no payload prefix
before an invalid page, and no dead capability number after a short buffer (`SYSCALL_ABI.md` already
says the field holds the sentinel when no capability was materialized).

NR 5's pre-read deadline is consumed on every answer and left alone when the caller goes on to park,
as before. A recoverable failure is an answer. The caller is not parked and keeps no deadline.

Cost to account for: a page made private before a failure, or before the message was taken by
someone else, stays private with the same bytes, one frame, one object and one capability slot. That
is the VM-COPYOUT1 clock rule.

## 6. Changes made while it was built (2026-12-29, 05:20 UTC, before qualification)

The text above is as it was written before any code. Three things differ now.

* **The slot rule is stricter.** A private page takes a capability slot, and so does the message's
  capability. If exactly one slot is free, the page would take it, and the *next* call would find a
  writable page and a full table and lose the message. So a page is not prepared for a message with a
  capability unless two slots are free. The answer is then `CapabilityFull` inside the kernel and
  `Internal` (255) for the caller. The message stays. A full table with pages that are already
  writable consumes the message, as on the base.
* **Lock cost not named above.** Rank 3 is now held while ranks 5 and 6 are taken. A fork's clone
  holds those two for its whole body, so while one runs, a receive with output waits for it with rank 3
  held, and every other IPC operation waits behind it. On the base only the receiver waited.
* **D2** (an endpoint destroyed and replaced between look-up and take) is shown on the base with a test hook in
  that gap: the receiver got the other endpoint's nine bytes (`baseline/d2/`). The shared test
  `a_replaced_endpoint_is_not_read` fails on the base too, but for R1: its pages are shared.
