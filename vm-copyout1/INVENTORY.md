<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Syscall outputs that go to user memory

Production callers of the user-copy helpers at the base, found by name and read one by one. **Only the first row was
tested here.** Every other row is a reading of the source; none was changed. "Refuses" means `UserMemoryFault` for a
page a fork left copy-on-write, whatever the owner's rights.

| Group | Helper (call sites) | Destination | Copy-on-write | What a refusal has to settle |
|---|---|---|---|---|
| NR 18 clock | all-or-nothing, split and broad (`syscall/clock.rs`; no other caller) | caller | **repaired** | nothing: no byte is written on an error |
| Ordinary receive (NR 2, 5): payload; recv-v2 metadata, then payload | `copy_to_user_split` (`recv_core.rs`, two write-back boundaries); broad twins in `syscall.rs` | the receiver. It is the caller when it took the message itself; a **foreign task** when a sender or a wake completes its blocked receive | refuses | the message has left the queue. Metadata may be written when the payload fails |
| Shared-region receive (NR 2, 5) metadata | `copy_to_user_split` (`syscall/recv_shared_region_split.rs`) | caller | refuses | the received capability is revoked and the sender is released |
| NR 30 receive, request record | `copy_to_user_split` (`syscall/recv_v3_split.rs`); broad twin `recv_shared_v3.rs`, `shared_region_txn.rs` | caller | refuses | the installed region and capability are rolled back by its transaction |
| NR 23, 29: admin endpoint out-address | the spawn owners' `copy_to_user` (`spawn_image_txn.rs`: probe, then final write) | caller | refuses; the probe comes before anything exists | a refusal at the final write unwinds the spawn. A fork by another thread between the two can cause it |
| Spawn: startup arguments, child stack | the same owners' `copy_to_user` (`spawn_txn.rs`) | a **new** process | cannot be shared: no fork has seen it | unwinds the spawn |
| Exec and image loading | `copy_to_user_locked` (`exec_state.rs`, four sites) | a new image | cannot be shared | fails the load |

Not outputs, and not examined: copies *from* user memory (a copy-on-write page is readable), futex words and robust-list
updates, which have their own access paths.

**What it means.** The receive rows have the clock's defect in principle: a thread that receives into a buffer not
stored to since a sibling's fork can be refused, and unlike the clock's this refusal can cost the message. The runtime's
receive wrappers fill their buffers just before the call, which hides it on one CPU. It was not reproduced. A foreign
destination needs its own design: the private copy must be made for a task that is not running on this CPU, and possibly
while its sender holds a reservation.
