<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# The ordering contract, before and after

Line numbers are the candidate's. "Hold a/b" means one acquisition of those lock ranks (5 VM, 6 memory).

## Who may do what at once

Nothing excludes two threads of one address space from both being in a fork. The production route is
`try_split_fork_into_frame` (`syscall_split.rs:11168`) → `spawn_owners_for_caller` → `fork_process_cow`
(`syscall/fork_txn.rs:159`). It checks that the caller is the running task of its CPU, reserves a TID for the child,
and takes no lock, flag or count for the parent. A thread that faults or calls NR 18 meets no check about a fork
either. So the overlap is admitted by design, on every port. The hosted overlap test drives this same function and
fails if the second fork does not commit inside the first. Live, `VS2_ORDER_FORK` gives the second fork's two times
inside the hold of the first.

## A fork, step by step

| Step | Owner | Locks | Can fail after it? |
|---|---|---|---|
| parent snapshot, TID, reservation, claim | `fork_txn.rs` 1 to 3b | each its own | yes |
| **clone**: map the child, protect and mark the parent's pages, count the fork | `clone_address_space_cow_locked`, `cow_clone.rs:284` | hold 5/6 | yes |
| on AArch64 the same hold broadcasts `tlbi … is` and waits (`dsb ish`) | `vm.rs`, the port's page-table code | in the hold | – |
| **every CPU drops its old translation** (x86_64: interrupt and answer; RISC-V: firmware fence) | `complete_cow_write_protect_shootdown_split`, `runtime.rs:4894` | none | yes: `shootdown` |
| *new:* the fork counts as completed | `note_cow_write_protect_completed_split`, `runtime.rs:4936` | hold 5/6 | yes |
| capabilities listed, then delegated one by one | `fork_txn.rs` 6 | 4, 6 | yes |
| pending transfers judged, **child published** | `publish_forked_child`, `fork_txn.rs:393` | 2, 3, 4, 6 | yes |
| **enqueue: the child may run** | `fork_txn.rs` 8 | 1 | yes: `enqueue` |
| rollback, from any of these | `rollback_cow_clone_locked`, `cow_clone.rs:496` | hold 5/6 | – |

The child's view is fixed by the clone's hold for every store that has reached memory by then, and by the last answer
for stores through old translations. The child cannot run before that answer.

## A store fault and NR 18

Both use `cow_private_copy_split` (`runtime.rs:8962`): read mapping, stamp and pending state in one hold of rank 5; check mark and task;
**(new for the fault) complete an invalidation if a fork is pending**; allocate; copy with no lock; install in a hold 5/6
that compares mapping, mark and **(new for the fault) the stamp**; invalidate; release the old frame's hold only after the answer.
The broad route has a page-fault arm too (`KernelState`, `user_memory_state.rs`). No port reaches it: the terminal
broad acquisition for page faults was removed earlier. It holds the whole kernel, so no other kernel route can interleave.

| Question | Answer |
|---|---|
| what keeps the source frame alive during the copy | its mapping's reference; the copy itself reads through the direct map. If the mapping goes away meanwhile, the bytes read may be another owner's, but the install then finds another mapping and drops the copy |
| what stops a stale writer | a completed invalidation. Before this pass, on the fault route: nothing, until after the install |
| what stops a competing private copy | the compare in the installing hold (since VM-COPYOUT1) |
| what stops protected → writable → protected | the stamp `write_protections`, a counter of the address space. Before this pass: not looked at by faults |
| whose may undo a protection | the failed fork, for pages that are still its own. Before this pass: for whatever was at the address |
| address-space reuse | the completion compares the incarnation; the rollback too; the fault checks the task's address space |

## The two bad orders, before and after

**A.**
1. CPU 2 has a writable translation of page P. CPU 0 clones: P is read-only and marked. No CPU has been told.
2. CPU 1 stores to P, faults, and copies P.
3. CPU 2 stores to P through its old translation. The store completes in the shared frame.
4. CPU 1 installs its copy. Before: step 3 is missing from it, and the child has it. After: between 1 and 2 CPU 1 asks
   every CPU, so CPU 2 faults in step 3 and takes or finds the private page. If it was first, CPU 1's copy is dropped and its instruction runs again.

With the same two CPUs, step 3 can be the *same* CPU 0 or 1 only if another thread is dispatched there in between. The
witness therefore uses three CPUs.

Progress: an instruction runs again only if another thread completed a copy, an unmap or a fork in between. Nothing waits
for another thread.

**B.**
1. A clones: P is protected, frame F is shared with A's child.
2. B clones: P is already read-only. F is shared with B's child. B commits; its child runs.
3. A fails. Before: P becomes writable and unmarked, still on F, and the parent's next store is in B's child. After: a later
   fork exists, so P stays read-only and marked, and the next store makes a private copy.

Variants, each with a hosted test: P has a private copy by then; P was unmapped and mapped again, writable or read-only;
B fails too, in both orders; P was shared by an older fork. The same when A succeeds.

A second part of B: in step 2 B's own invalidation left P out, because B did not protect it. B's child could run while
a CPU still wrote to F. After: B asks for the pages it inherits while an earlier fork is pending.

## What each kind of evidence shows

| | Model | Forced hosted order, production code | Live |
|---|---|---|---|
| A, x86_64 | – | base fails, candidate passes | three CPUs: fails with the repair taken out, passes with it |
| A, RISC-V | – | the same port-neutral code | the invalidation before the copy is observed; the losing order needs a third CPU and is not run |
| A, AArch64 | reasoning: the broadcast is finished inside the clone's hold | – | the store case; no invalidation is owed |
| stamp compare | – | base fails | not forced |
| B | – | base fails, all variants | two CPUs, each port, two late failures; x86_64 also with the repair taken out |
| B, inherited pages | – | base fails | not forced |
| fork refused because of a sibling's copy | – | base refuses, and CI's run of the real-thread test met it | not forced |
| two requesters at one TLB mailbox | reasoning from the source | – | not forced |

Hosted remote CPUs are played by a small model of translations (`Tlb` in the tests). Its translations are dropped only
by requests that the production code makes.
