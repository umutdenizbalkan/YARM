<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# What must happen

Written before any production code was changed. "The message" has been accepted: it is on the queue.

| Situation | Sender | Message | The wait | Its thread | Afterwards |
|---|---|---|---|---|---|
| nothing else happens | success | queued once, behind older ones | ends once, `WouldBlock` | one place in a queue | receives it |
| the deadline ends the wait first, wherever the wake is | success | stays | ends once, `TimedOut` | one place | the wake changes nothing: not a later wait on this or another endpoint, its registers, record, buffers, deadline, token, status or place |
| the wake ends the wait first | success | stays | `WouldBlock` | one place | the deadline changes nothing |
| the receiver ends | success | stays with the endpoint | over | none | – |
| a delivery holds the claim | success | stays | the claimant's: completed, or given back and then ended with `WouldBlock` | one place | – |
| **no place to run** | success | stays, has an owner | goes on: blocked, record and deadline as before, wake owed | none, and not called ready | when a place is free the kernel ends the wait, without another send |
| no place, and the deadline comes | success | stays | one of the two ends it once there is a place | one place | – |
| no place, and more messages come | success | behind it; none is delivered past it | as above | – | order kept |
| no place, and another receiver takes the message | success | taken once | ends with `WouldBlock` all the same | one place | finds nothing. **This is a limit of "try again", and the contract has to say so** |
| no place, message not accepted | an error, nothing happened | the sender's | goes on | none | the same send, with the same reply capability, works later |
| NR 7, accepted | success | queued once, grant in its envelope | as above | – | the one-shot is spent once; a second use is refused |
| V1: page private, invalidation under way | success | delivered | completed | dispatched | its CPU reads the message, not the old page |

No promised place is left over in any row. ABI v17, the order of a queue, the rights of a grant and the meaning of a deadline do not change.
