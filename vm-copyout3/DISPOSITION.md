<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Who owns a sleeping receive, and what was done about each finding

Base facts: `ROUTES.md`, `FAILURES.md`. Contract now: `doc/IPC.md` §8.6.1. Code: `src/kernel/boot/parked_delivery.rs`.

## Ownership

| | Base | Now |
|---|---|---|
| who holds the receive | whoever took the saved state; "no state" was read as "held" | whoever wrote the wait's generation into the receiver's TCB (rank 2, with 3 inside) |
| what decides between a delivery, a deadline, an exit, a replaced endpoint | nothing single: TID, ASID, status | the endpoint's waiter record `{tid, asid, wait generation}`, found and removed in the hold that writes the output |
| earliest irrevocable step | the claim, before the output was looked at | that hold: capability, payload, metadata, envelope, record |
| after a refusal | nobody | the claimant gives the receive back, and wakes it if a message came meanwhile |

## Findings

| | Disposition |
|---|---|
| P1a, P2b shared pages | repaired: private copies between two looks, by the requesting CPU, with the receiver named by claim and record |
| P1b claim never returned | repaired |
| P2a, P2c fatal drain after a success | repaired: the delivery is finished or refused inside the sender's own call |
| P3a, P3b deadline and old delivery | repaired: a deadline leaves a claimed receive alone; completion names the exact wait |
| L1, L2 legacy sleepers | repaired: the claim is written down, not inferred. An NR 2 without metadata is told to receive again, as designed |
| D1, D2 reply with a capability | repaired: it delivers in the call; the deferred step is left to shared regions |
| read during a page's replacement; resident root on x86_64 | prerequisites, own commits, own tests and controls |
| retired address spaces run out after 32 | reported, not repaired: general reclamation is outside this pass |

## The one choice where two outcomes were possible

*The receiver lacks something for the moment* (frame, object, slot, an answer from a CPU, or it lost 16 rounds). Either the sender hears of it, or the message is
queued and the receiver is told `WouldBlock`. The second was chosen. The sender can do nothing about the receiver's memory, a queued message has an
owner, and the receiver's next call follows the rules of VM-COPYOUT2. Memory that is not there, or a buffer that is too short, stays the sender's error as before, and the
receiver sleeps on.

A one-shot reply is used up when it is queued: it has been admitted. It can not be sent twice.

## Exclusions

NR 30, shared-region messages, NR 23, NR 29, the x86_64 mailboxes, reclamation and the ordinary inheritance of capabilities by a fork: not changed. ABI v17.
