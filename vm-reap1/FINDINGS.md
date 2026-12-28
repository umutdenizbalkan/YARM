<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# VM-REAP1: findings

Base `d9d2282da1b821a18883c03f0c4daefc4afc2a82`. The design and the exactly-once argument are in
`doc/KERNEL_UNLOCKING.md` ("VM-REAP1") on the work branch.

## 1. What the base loses

Ten regressions were written first and run against unmodified production code of the base
(`baseline/base-log.txt.gz`, the test file as run, the binary's hash). Four pass (0, 1, 31, 32 objects), six fail.
Two kinds of capability are lost:

- every capability to the 33rd and any further *distinct* object, in slot order. Repeats of a remembered object still
  counted;
- every `DmaRegion` capability, at any count. It is charged to its memory object like any other, but the collector
  looked at `MemoryObject` only. No live path was seen losing one; this is a hosted result.

NR 31's production route, base. The repaired kernel returns 0 / 0 / 0 in every row.

| distinct objects | occupied slots | references omitted | objects retained | owned frames retained | excluded objects left |
|---|---|---|---|---|---|
| 32 | 33 | 0 | 0 | 0 | 0 |
| 33 | 34 | 1 (object 34, the 33rd in slot order) | 1 | 3 | 0 |
| 64 | 69 | 35 | 32 | 64 | 16 |
| 200 | 205 | 171 | 168 | 88 | 44 |
| 511 (the whole object table but one) | 516 | 482 | 479 | 88 | 44 |

References, objects and frames differ because an object can be named twice and because objects past the 120th in these
tests borrow their backing. `baseline/pre.txt` names each retained object with its slot order, what was owed and its
counts afterwards; `baseline/post.txt` is the repaired kernel on the same workload.

## 2. Owners and callers

| Route | Reached by | Production | On the base |
|---|---|---|---|
| `SharedReapOwners::reap_process_cspace` | NR 31, `run_reap_transaction` | yes | loses |
| `BroadReapOwners::reap_process_cspace` | the same transaction under the broad lock | no production caller | loses |
| `SharedKernel::reap_process_cnode_split` | spawn and fork rollback, through `cancel_spawn_reservation` | yes, see below | loses |
| `maybe_cleanup_process_cnode_for_pid_noalloc_reap` | its broad twin | no | loses |
| `maybe_cleanup_process_cnode_for_pid` | `mark_task_dead`: `join_thread`, `reap_if_detached` | broad only | whole: it revokes each capability first |
| `release_process_cnode_grant_locked` | a spawn that fails at once | yes | nothing owed: the space was just made and is empty |

- *Rollback in production.* A failed fork gives its delegated references back one by one before the space goes, so
  today the rollback removes an **empty** space (live: `slots=0` for each of L7's and L5's children). The loss on that
  route needed a caller that leaves capabilities behind. The hosted tests call it with a full space.
- *Last thread.* `process_has_live_threads_locked` gates the whole process half of NR 31. A non-final thread changes
  nothing. Mutant `not_the_last`.
- *Identity.* PID and CNode are paired in an earlier hold, so the removal checks the pair again. Mutant `stale_pair`.
- *Prior release.* NR 4, NR 22 and a revoke clear the slot at rank 4 and debit afterwards at rank 6. The teardown
  cannot see such a slot, so there is no second debit.
- *Late charge.* A fork charges some references after the mint, but its child cannot be reaped until it is published.
  NR 13 and the split mints charge first.
- *Other holds.* Address spaces are drained before the CNode, so the dead process's mappings are already gone. A
  pending transfer and an unacknowledged invalidation hold *pins*, which a capability debit does not touch.

## 3. The archived lead

At VM-SHARED2's checkpoint 10 the listed capability counts add up to 449, 405 and 400, and the ledger's slots are 214, 209
and 210. The two numbers count different things:

- the sum covers `cap_refcount` of objects made after checkpoint 0 only;
- the slots cover every occupied slot of every CNode, of every capability type. In the new witness, 94 of 218 slots
  name memory at that checkpoint on x86_64.

So the difference is neither a leak size nor a bound. But each object's count can never exceed the slots that name it once
nothing is in flight, and at most that number of slots existed. The excess was therefore real: references of children
that were gone. The same logs show it directly. As P grew, its children's teardowns stop at
`REAP_GRANT_REFS_RELEASED released=32`. The old verdicts stay as recorded: none of them claimed anything about teardown
capacity, and L8 ran first on purpose.

The witness now compares like with like: for each live object, its count and the slots in all CNodes that name it. They
agree at every checkpoint, on every port.

## 4. What still grows, and why

After every teardown is reconciled, objects still increase during the cell. Each one is a private page that a
copy-on-write fault gave to **living** init or the backend, with one capability in its own CNode. TEARDOWN checks this
to the frame around each round: objects, slots and free frames move by exactly the number of
`VM_COW_SPLIT_COMMITTED` lines of those processes. Init keeps the capability to the page a copy replaced even when
nothing maps it any more. That is existing copy-on-write behaviour, not a teardown loss, and it ends when the process
does. A long-lived service that forks often would still grow.

## 5. Found on the way, not changed

- **NR 18 can refuse a valid address during another thread's fork.** The fork makes the caller's stack page
  copy-on-write; the kernel's copy-out then finds it read-only and returns `UserMemoryFault` instead of copying the
  page. Seen on all three ports, and present in the archived VM-SHARED2 logs (`t1=0`). On x86_64 a user store does not repair it at
  once, because the CPU may still use the old translation until it takes the shootdown. Other syscalls that write to
  user memory probably share this; that was not tested. The witness's clock helper now takes a refused reading again.
- `release_memory_object_slot_locked` ignores an error of `free_contiguous`. If the free-extent table were full, an
  extent would be lost. Not observed.
- `revoke_capability_direct_in_process_cnode` debits even if the revoke fails for lack of heap. The slot then stays and
  a later teardown would debit once more. The new check refuses that debit when it is not covered.
