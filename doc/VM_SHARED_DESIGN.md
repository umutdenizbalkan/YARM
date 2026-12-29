<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->

# Fork, shared memory and registered I/O (VM-SHARED1)

**Status: stages 1 and 2 are implemented (VM-SHARED2); stages 0, 3, 4 and 5 are not.** The kernel has the
fork-excluded object, and a witness proves it live on all three ports. **No production service or runtime
path uses it yet.** RAMFS windows, rings and storage buffers are still ordinary memory, and the runtime
still refuses them after a fork.
Qualification: `doc/KERNEL_UNLOCKING.md`, VM-SHARED2.

Sections 1 to 11 are the approved proposal, written before the code and in its tense. **§13 says where the
implementation is more precise than, or differs from, that text, and §13 wins.** The contracts in force are
`doc/SYSCALL_ABI.md` (NR 4, 12, 13, 22), `doc/VFS.md` §3.8 (registered memory across fork),
`doc/KERNEL_LOCKING.md` and `doc/TLB_INVALIDATION_POLICY.md`. Source facts in §2 are from `efc8d1c8`; the
anchors of §12 give the same text at its VM-SHARED2 lines.

## 1. The decision

**Default: unchanged.** Memory stays private and copy-on-write across fork (PRIVATE_COW).

**First implementation: a "fork-excluded" MemoryObject (DONTFORK, on the object).** The process that
creates the memory asks for it, once, at creation. The kernel then guarantees, for the object's life:

1. **The parent keeps its frame.** Fork does not write-protect the object's pages, so the client and the
   backend go on using the same memory.
2. **The child gets nothing.** It receives neither a mapping nor a capability for the object. Its copy of
   the address range is a hole.
3. **Nobody can turn it off**, and nobody can turn it on later for memory that already exists.

The smallest enforceable change is one flag bit on NR 13 object mode, one field on the object, and three
checks in fork: skip the pages, filter the capabilities, refuse while such an object is queued to an
endpoint the child would inherit. The runtime adopts it afterwards (§9).

**Why the object and not the mapping.** A child whose mapping was removed can get the frame back. It
inherits the object's capability and, usually, an endpoint pair; it sends the capability to itself and maps
the frame writable at an address of its choice. This is the decisive counterexample. It runs today against
the real kernel code in a hosted test (§10). An exclusion attached to a mapping or an address range does
not hold.

**Fallback when ownership cannot be proven.** Memory without the attribute keeps today's rule: the
runtime refuses every pre-fork window, lease and queue after a fork (VFS-FORK1). The kernel never guesses
that memory is registered. If fork itself finds inconsistent ownership for a page, it fails before it
changes anything.

**Rejected for now:** SHARED, refusing fork, draining, and private snapshots (§3).

| Finding | What this proposal does |
|---|---|
| VR1-F1: the client leaves the backend's frame | cannot happen for excluded memory; the runtime keeps refusing plain memory |
| VF1-F2: storage registrations are outside the runtime check | closed by using excluded memory for the client buffer and for blkcache's staging buffer (stage 4) |
| VF1-F3: a READ accepted before fork is visible to the child | closed: the child never maps the frame and holds no authority for it |

## 2. What happens today

Each statement is marked **[S]** read from source, **[T]** covered by an existing test or recorded run,
**[P]** shown by this pass's hosted probe, **[W]** needs a future live witness.

### 2.1 How a successful transfer can be wrong (VR1-F1)

NR 12 gives the child every parent page at the same address and frame, without write permission, and removes
write permission from the parent's writable pages too. Object-backed pages are not treated differently
[S: A1, A2]. A write fault then always takes a new frame, a new object and a new capability [S: A3]. There is
no "sole owner keeps the page" path. So the first write after a fork moves the writer off the shared frame.
The backend still maps the old one.

| Step | Client's page | Backend's page |
|---|---|---|
| before fork | frame F, bytes `old` | F, `old` |
| fork, then the client writes `new` | private frame G, `new` | F, `old` |
| registered WRITE | reports success | stores `old`: **stale bytes in the file** |
| registered READ of `file` | reports success, still shows `new` | wrote `file` into F: **invisible to the client** |

Both were reproduced on the pre-VFS-FORK1 runtime: `w=0 file=1` and `r=0 dest=1` [T].

VFS-FORK1 closes this for supported calls. The runtime keeps a fork epoch that `fork` and `fork_raw` advance
before entering NR 12 and again after it returns, whether or not it succeeded. A `RegBuf` records the epoch
before it is mapped. Every later use compares it and refuses with `Forked` before it consumes a request id,
sends a message or writes a queue entry [S: A20–A27].

**Exact checks a future implementation must pass** (the live FORKWIN case, `doc/KERNEL_UNLOCKING.md`,
VFS-FORK1). While windows stay plain, these lines must not change:

```text
VR1_LIFE case=forkwin st=0 forked=1 pre=1 w=393216 file=0 r=393216 dest=1 cw=393216 cursor=1
VF1_FORKWIN ring=327684 pool=393217 lease=327684 fresh=1 fresh_ring=1 cleanup=127 d_created=1 d_accepted=1 d_refused_owner=0
```

For excluded windows the same case must instead show the transfer working: status 0 for WRITE and READ, the
file holding the parent's post-fork bytes, the destination holding the file's bytes, and the child refused.
Status 0 with `file=1` or `dest=1` is the defect.

### 2.2 The runtime boundary

- **Covered:** `register`, `read_window`, `write_window`, `BufPool::add` and `lease`, `RingQueue::create`,
  `submit` and `publish`; `reap` returns nothing [S: A21–A30].
- **Allowed after a fork on purpose:** `unregister`, `destroy`, session close. They are authenticated calls
  that name the registration.
- **Not covered:**
  - NR 12 issued without the wrappers does not move the epoch.
  - `RegBuf::adopt` (unsafe) trusts the epoch it is given.
  - An operation that has passed its check continues. That is safe today because it holds the window
    exclusively.
- **`Window::forged()`** stamps the *current* epoch, so a window it makes always passes the check [S: A23].
  Callers: `session_witness.rs:516`, `session_ring_e2e.rs:216` and `tests/fork_epoch.rs:82`. It is public
  and only hidden from the documentation. **Separate follow-up: restrict it to tests and witnesses.** This
  pass leaves it unchanged.
- **Several calls read the control page without a fork check:** `ready`, `wait`, `unaccepted`, `header`, and
  `destroy` when its RPC fails [S: A29–A31]. `Window::bytes` and `BufPool::bytes` read the window the same
  way. This is harmless today. In a child that has a hole there, each one faults. The runtime must fix this
  *before* it uses excluded memory (stage 3).

### 2.3 A failed fork is not free

A failed fork restores the parent's permissions, not its frames [S: A4]. If a sibling thread wrote a page
after the clone and before the failure, the parent stays on its private copy [P]. So the runtime is right to
invalidate plain windows after a failed fork: the memory may really have moved. Since VM-COW-ORDER1 permissions
come back only on pages that are still the failed fork's alone: if another thread forked in the meantime, the pages
stay copy-on-write.

The rollback also ignores the result of its second shootdown [S: A5]. That is safe. A stale translation
there is only more restrictive, and the fault handler answers a write fault on a writable page with a retry.

### 2.4 The storage path (VF1-F2)

| Memory | Mapped by | Written by | Owner check |
|---|---|---|---|
| client buffer | the client, blkcache | blkcache only, while it handles that client's request | blkcache, from the reply capability |
| staging buffer (2 slots of 4 KiB) | blkcache, the block service | both | the block service, blkcache's identity |

- The block service never maps a client buffer. A late block-service write therefore lands in a staging
  slot, never in client memory [S: A34–A37].
- A timed-out request leaves its slot quarantined. The slot is reused after its late reply, after a later
  completed exchange with the same service, or after the staging object is released [S: A38].
- The exposure is the same as VR1-F1. A client that forks with a live registration gets stale sectors. If
  blkcache itself forked, the staging buffer would split.
- **Nobody does this today** [S]. The only client of the registered block path is the storage witness. It
  retires every registration before it forks, and its child registers its own buffer. No production server
  forks.

§8.2 specifies the test that would close the finding.

### 2.5 A READ in flight at the fork (VF1-F3)

The backend writes through its own mapping, so the parent takes no write fault. If the child has only read
its page, it still maps the original frame. The backend's bytes then appear in the child [S]. The same holds
for the parent until it writes, so a delayed READ does reach the parent in that case.

In the other direction, a delayed WRITE takes whatever the frame holds when the backend reads it. Under
copy-on-write a client that writes early no longer changes that frame, so the backend stores the bytes from
before the fork.

**Decision: only the parent may observe such data.** It asked for the transfer, and the child never did.
The kernel enforces this by giving the child no mapping and no capability.

### 2.6 What a child can do with inherited authority

NR 12 copies capabilities in a later, separate step: Endpoint, Notification, Reply and MemoryObject are
inherited, the other kinds are not [S: A6–A8]. It does not look at the mappings.

| Path | Result for a child without the mapping |
|---|---|
| inherited MemoryObject capability, sent to itself | **regains the frame, writable** [P] |
| a region queued on an endpoint whose receive right it inherited | **may take the parent's queued region** [S] |
| an object created between the clone and the capability copy | capability inherited, mapping not [S] |
| a second mapping (alias) of the same object in the parent | cloned like the first [S] |
| NR 13 with the object | cannot name an existing object [S] |
| NR 3 `VmMap` | needs an AddressSpace capability, which is not inherited [S] |
| DmaRegion | not inherited [S] |

**Release paths.**

- *NR 4 TransferRelease* unmaps the caller's range, then revokes the capability and every copy made from it,
  including the backend's and the child's, together with the mappings those copies registered [S: A13]. A
  page the child got by *cloning* is not such a mapping. It stays mapped, and its reference keeps the frame
  from being reused. That is safe for reuse but not for privacy.
- *NR 22 CapRelinquish* drops one slot. It keeps the copies made from it and unmaps nothing. A parent that
  relinquishes its handle does not take the backend's away [S].
- *Exit* removes the process's own mappings and capabilities. It clears delegation links but does not revoke
  the copies other processes hold [S: A14]. The backend keeps the frame alive until its own cleanup.
- *Reuse* needs all three counts at zero: capabilities, mappings, pins [S: A11]. Object ids are never reused.

**Can forked memory be registered later?** Not reliably. The runtime refuses it, and re-registering fails
because the ticket goes to a private copy while the backend reads the old frame. The attribute avoids the
question: it exists from creation, so an excluded page has never been part of a fork.

**What the kernel can observe.** Object creation, delegation, mappings, pins and queued regions. It cannot
see that a mapping is *registered*, that a request is outstanding, or that a ring is live. Those are messages
and memory words between two processes. A kernel rule must not depend on them.

### 2.7 Architectures and limits

All three ports use the same fork, clone, fault and release code on the split path; only the shootdown
differs. AArch64 broadcasts. x86_64 and RISC-V wait for the other CPUs, once per page [S: A9].

| Limit | Value | Anchor |
|---|---|---|
| runs per address space | 128 on all three ports | A15 |
| address spaces | 32 (hosted 16) | A15 |
| memory objects | 512 | A16 |
| queued transfer envelopes | 64 (hosted 256) | A17 |
| delegation links | 2048 (hosted 4096) | A18 |
| pages per NR 13 object | 16 | A12 |
| copy-on-write marks | no fixed limit; one ordered-set entry per page and side | A10 |

`doc/SYSCALL_ABI.md` still says copy-on-write tracking is limited to 1024 or 256 pages. That constant no
longer exists. The correction belongs with stage 1.

**Two objects can share one run.** The address-space table merges neighbouring pages that agree in address,
frame and flags, whatever object they belong to [S: A19] [P]. Fork write-protects whole runs. An
implementation that asks only about a run's first page would treat a neighbour by the wrong policy (§5.2).

## 3. The options compared

| Option | Correct for the parent's I/O | Child | Progress | Cost and bound | Verdict |
|---|---|---|---|---|---|
| **PRIVATE_COW** (today) | no; needs the runtime to refuse | sees data until a side writes | windows must be rebuilt after every fork | clone, marks, shootdown and later copies per page | default for ordinary memory |
| **DONTFORK on the object** | yes | no access | fork never waits for I/O, I/O never waits for fork | one lookup per page at fork; less work than today | **recommended** |
| DONTFORK on a mapping | yes | regains access through the capability | same | same | unsafe alone |
| SHARED | yes | reads and writes live I/O memory | same | same as DONTFORK | rejected as a default |
| Refuse fork while a writer exists | yes | no access | a ring is registered for the session's life, so fork would never succeed | bounded | rejected |
| Drain first | no: the next write after fork still diverges | sees data after fork | depends on a backend that may be dead | needs a deadline and a new protocol | not sufficient |
| Private snapshot | no: the backend keeps the old frame | gets a possibly torn copy | same | one copy per page | ruled out |

**Snapshots.** The copy in a write fault runs without a lock [S: A3], and nothing stops a backend from
writing the source meanwhile. Half-old, half-new bytes are possible. A coherent copy would need every writer
stopped for its duration, which is draining plus a copy. It would still leave the parent on the wrong frame.

**SHARED** also gives a ring a second producer: the child inherits the queue's private state and could write
the same entry. A process that wants to share with its child can already say so by sending the child a region
after the fork. That is explicit, names the memory, and has rights.

## 4. Policy per kind of memory

"Excluded" is the proposed attribute. "Peer" is the backend.

| Memory | Parent after fork | Child after fork | Peer | Who submits / completes | Remaps allowed | Lifetime and cleanup |
|---|---|---|---|---|---|---|
| Ordinary anonymous | private copy-on-write, RW | the same | none | – | as today | process exit |
| Plain object mapping | copy-on-write, RW | copy-on-write; inherits the capability | – | – | by capability, as today | last capability, mapping, pin |
| Mapped grant of a plain object | copy-on-write if writable | the same | owner unaffected | – | by capability | NR 4 by receiver or owner |
| RAMFS data window (excluded) | same frame, RW | hole | ramfs, RW or RO by direction | parent / ramfs | parent and peer only | unregister, session end, owner exit |
| Ring control and completion page (excluded) | same frame, RW | hole | ramfs, RW | parent is the only submitter; ramfs the only completer | parent and peer only | destroy, session end |
| Storage client buffer (excluded) | same frame, RW | hole | blkcache | parent / blkcache | as above | unregister, sweep of a dead owner |
| Staging buffer (excluded, owned by blkcache) | same frame, RW | hole | block service, RW | blkcache / block service | as above | quarantine rules of §2.4 |
| Future DMA buffer (excluded) | same frame | hole | a device | driver / device | none while the device may write | pinned until the device is known to be done (§7) |

**Two different permissions.** Sending a region to a backend shares it with that backend, with the rights
sent. It says nothing about children. The attribute controls inheritance only. After a fork the parent may
still send an excluded region to its child deliberately. That is an ordinary, explicit grant.

**One producer, one consumer.** The child has no ring mapping, so it cannot write an entry or a completion
index. The backend also refuses the child's requests, because the owner is a process id with its incarnation.

## 5. The mechanism

### 5.1 Where the policy lives

- **ABI:** NR 13 `args[4]` bit 1, valid only with bit 0 (object mode). Today's kernel refuses bit 0 with any
  other bit [S: A12], so an old kernel answers `InvalidArgs` and the caller can fall back. No new syscall
  number. The ABI version increases by one.
- **State:** one immutable field on the MemoryObject, written when the slot is created at rank 6, before any
  capability or mapping exists.
- **Authority:** the creator decides. No capability holder, peer or supervisor can change it.

| Question | Answer |
|---|---|
| Aliases of the same frame | covered: fork asks for the frame's object, not the address |
| A partly mapped or partly registered object | the whole object is excluded; registration of a part changes nothing |
| Subranges and offsets | covered: ownership is by containment in the object |
| Descendants | a grandchild cannot get what the child never had; each process may create its own |
| Mappings in the peer | also excluded if the peer forks |
| Queued capabilities | the envelope carries a copy of the immutable bit; §5.2 step 6 |
| Registration racing the fork | the object is born excluded, so no interleaving has an unprotected moment |
| Existing memory | cannot be converted; allocate and copy |

### 5.2 Fork, step by step

Rows 2 and 3 share one acquisition. Every other row takes and releases its own locks, and no lock is held
between rows. New work is **bold**.

| # | Step | Lock rank | On failure |
|---|---|---|---|
| 1 | snapshot the parent; allocate the child's id; reserve the child | 2; 2; 4→2 | nothing to undo, or cancel the reservation |
| 2 | **preflight: for every page find the owning object and its policy; count the entries the parent's table needs if a mixed run is split** | 5→6 | **refuse; nothing changed** |
| 3 | clone: map non-excluded pages into the child, write-protect and mark them. **Skip excluded pages: no child mapping, no mark, no change to the parent's entry** | the same 5→6 acquisition as step 2 | undo inside the acquisition |
| 4 | shootdown for the pages that were write-protected. **Excluded pages owe none** | none held | roll back, return `WouldBlock` |
| 5 | snapshot the inheritable capabilities (4); **drop those naming an excluded object (6); check again where the child's reference is taken (6)** | 4; 6 | roll back |
| 6 | **scan the queued regions: if one names an excluded object and sits on an endpoint whose receive right is in the snapshot, refuse** | 3 | roll back, return `WouldBlock` |
| 7 | publish the child | 2 | roll back |
| 8 | enqueue the child | 1 | remove the child, then roll back |

**Mixed runs.** The flag should also stop two runs with different policies from merging, by carrying it in
the entry as a cached copy. Then most forks split nothing. The object stays authoritative; if the copy and
the object disagree, fork refuses in step 2.

**Why step 6 is enough.** A region queued before the capability snapshot is either still queued, so fork
refuses, or a parent thread has taken it. A region sent after the snapshot was sent after the child's
authority was fixed, which makes it an explicit send. A refused fork can be retried once the queue is
drained. Fork never waits.

**Generations and pins.** Capability ids carry a slot generation and object ids are never reused, so a stale
name resolves to nothing and is not inherited. An address space cannot be recycled under a rollback: the
rollback names its clone and refuses a missing parent. Fork takes no pin on an excluded object, because the
child holds nothing that needs one.

### 5.3 When fork takes effect

| Against | Point | Excluded memory |
|---|---|---|
| admission of new I/O | none | the parent's transfers stay valid before, during and after |
| completion of old I/O | none | lands in the frame the parent still uses |
| revocation (NR 4) on another CPU | rank 5, then rank 4 | either order gives the child nothing |
| registration on another CPU | object creation at rank 6 | always excluded |
| the child existing | step 7 | authority was fixed in steps 5 and 6 |

**Other CPUs.** A sibling thread can submit, complete, map and release throughout. It can wait only for the
short rank 5→6 section, as today. Excluded pages take no write fault and no shootdown, so I/O on them does
not stop for a fork.

### 5.4 Failure

| Failure | Kernel | Runtime |
|---|---|---|
| refused in step 2 | no change | treat plain windows as stale; excluded windows stay valid |
| shootdown not acknowledged in step 4 | roll back; no child | the same |
| any later step | roll back in reverse order; excluded pages were never touched | the same |
| the wrapper cannot tell failure from success | – | the epoch moves in any case |
| unmap or release not acknowledged | the frame stays held (existing quarantine) | the buffer is not reused |

**Two separate mechanisms.** Kernel rollback restores permissions exactly but not frames (§2.3). The runtime's
invalidation after a failed fork therefore stays necessary for plain memory. For excluded memory it is
unnecessary, because fork changed nothing.

### 5.5 Who enforces what

| Property | Kernel | Runtime | Backend |
|---|---|---|---|
| parent and backend stay on one frame | ● | | |
| the child has no mapping and no authority | ● | | |
| no reuse while a capability, mapping or pin exists | ● | | |
| no reuse of a range or slot while a request may touch it | | ● leases | ● quarantine |
| plain windows are refused after a fork | | ● | |
| the child's calls return an error instead of faulting | | ● | |
| only the owner submits | | | ● owner and incarnation |
| exactly one producer and one consumer | ● no child mapping | ● one queue owner | ● |

A backend cannot tell whether a client's object is excluded, and does not need to. A client that registers
plain memory and forks harms only its own data.

## 6. Costs

Per page of registered memory, from source. Times need a live measurement.

| | Today | Excluded |
|---|---|---|
| at fork | 1 child mapping, 2 marks, 1 write-protect share, 1 shootdown | 1 owner lookup (at most 512 slots) |
| later, per side that writes | 1 fault, 1 frame, 4 KiB copied, 1 object, 1 capability, 1 shootdown | 0 |
| rebuilding windows after a fork | 1 map, 1 registration (3 messages) per window | 0 |

- **Worst case today.** One ramfs instance allows 16 registrations of 4 pages: 64 pages. If both sides then
  write them all, the copies need 128 new objects out of 512 in the whole system. Excluded memory needs none.
- **Metadata.** One byte per object (at most 4 KiB for 512 slots after padding, expected to fit existing
  padding), one bit per run and one per envelope. Size assertions must confirm this.
- **Fork.** At most one more owner scan per page. The child's mapping already does one, so the scan can
  usually be shared. Step 5 adds one scan per inherited memory capability. Step 6 reads at most 64 envelopes.
- **Steady state.** No added syscall, message, copy, mapping call, shared atomic or lock. The runtime keeps
  its one atomic load and compare per operation, on a different counter. Direct RAMFS transfers and rings keep
  their current path.
- **Tables.** The child needs fewer of its 128 runs. The parent may need up to two more entries per mixed run;
  the preflight refuses if they do not fit.

## 7. Future DMA

This is a requirement list, not a device design.

- DMA memory must be excluded. A copy-on-write move would leave the device on the old frame.
- The device is an actor the counts do not see. A pin must be held from submission until the device is known
  to have stopped: a completion, a queue reset, or removal of its translation with acknowledgement.
- A timeout is not proof. The buffer stays quarantined, as staging slots do.
- Owner exit must not release the frame while the device may write. The pin has to belong to the driver, not
  to the client.
- DmaRegion capabilities are not inherited today and must stay so.

## 8. Acceptance tests for the implementation

§8.1 exists: `scripts/qemu-vm-shared2-witness-smoke.sh`, graded by `scripts/grade-vm-shared2-witness.py`
(VM-SHARED2). `scripts/qemu-vm-copyout3-witness-smoke.sh` uses its set-up for deliveries into a sleeping receiver. §8.2 belongs to stage 4 and does not exist. Both were specified before the code, as fixed criteria.

### 8.1 Live witnesses (strict SMP2, x86_64, AArch64 and RISC-V)

Patterns are distinct and position-dependent: `P0` before the fork, `P1` after, `F` in the file, `S` a
sentinel. Every case ends with frames, objects, capabilities, mappings and registrations at their baseline.

| # | Case | Forced overlap | Must observe |
|---|---|---|---|
| L1 | the parent writes `P1` after fork, then WRITE and READ | child parked and alive | file = `P1`, window = `F`, status 0 |
| L2 | READ accepted, then fork, then completion | backend held by a delay flag until the child exists | parent = `F`; the child's non-fatal probe (NR 9 on that address) is refused |
| L3 | WRITE accepted, then fork, then the backend reads | the same | file = `P0`; a child cannot change it |
| L4 | the child tries its inherited names: self-send, receive, stale capability | – | every attempt refused; no new mapping |
| L5 | fork while an excluded region is queued on an inherited endpoint | region queued first | fork refused, parent unchanged; after draining, fork succeeds |
| L6 | registration and ring submit loops on CPU 1, fork loop on CPU 0 | counters prove both sides overlapped | no stale byte, no lost completion, child always refused |
| L7 | failed fork (reservation or shootdown refused) with live I/O | injected | excluded windows still exact |
| L8 | child exits; parent exits with a request in flight; the frame is reused | order forced | no byte of the new owner changes; baseline restored |
| L9 | the child touches the hole | – | the child faults; the parent and the backend continue |

**Negative controls, one change each, each of which must fail the named case and no other rule:** map
excluded pages in the child (L2), inherit the capability (L4), write-protect excluded pages (L1), skip the
queue check (L5), decide by the head of a merged run (L1 with two adjacent objects), release on an
unacknowledged shootdown (L8).

### 8.2 The storage test that closes VF1-F2

Two sector patterns, `P` and `Q`, derived from sector number and byte offset. The device is read directly,
bypassing blkcache, as the storage witness already does.

1. Register a two-page buffer. WRITE `P` to sector *n*; the device holds `P`.
2. Fork with the registration live. The child parks.
3. The parent fills the buffer with `Q` and WRITEs sector *n+1*. **The device's sector *n+1* equals `Q` in all
   512 bytes; sectors *n* and *n+2* are unchanged.** With plain memory the result is `P` and status Ok.
4. Fill the buffer with `S`. READ sector *n*. **The buffer equals `P`.** With plain memory it still holds `S`.
5. Send a delayed READ, fork while it is held, let it complete. The parent has the exact sector; the child is
   refused.
6. Send a READ that exceeds the deadline. The client gets `TimedOut` and its buffer keeps `S`. The next READ
   is exact, and the late write reaches only a quarantined slot.
7. Retire everything. Registrations, frames, objects, capabilities and mappings are back at the baseline of
   step 1, and the quarantine count is zero.

## 9. Stages

| Stage | Content | Depends on | Done when |
|---|---|---|---|
| 0 | restrict `Window::forged()` | – | only tests and witnesses can call it |
| **1** (done) | kernel: the flag, the object field, fork steps 2–6, ABI text, the stale limit in `SYSCALL_ABI.md` | approval | hosted tests for every row of §2.6, §5.1 and §5.4; each control fails for its own reason; with the flag unused, behaviour and existing tests are unchanged |
| **2** (done) | live witnesses L1–L9 with a witness-only user | 1 | all three ports pass; every control is caught |
| 3 | runtime: an excluded `RegBuf`, a child-only epoch, child-safe cleanup, fallback to plain memory | 2 | FORKWIN in both modes (§2.1); no safe call faults in a child |
| 4 | storage: client buffers and staging | 3 | §8.2 passes on all three ports; VF1-F2 closed |
| 5 | DMA ownership | a driver that needs it | separate proposal |

Stages 1 and 2 belong together: a kernel guarantee should not be used before it has been seen live. Stage 3
must not be reordered. A child that calls `destroy` on excluded memory with today's runtime would fault.

**Runtime sketch for stage 3.** The child is recognised by fork's return value (0 with no error on all three
ports) and advances a second counter. Excluded buffers are stamped with that counter, so the parent's stay
valid and the child's are refused. A child created by a raw NR 12 does not advance it. It then meets the
backend's owner check or the hole, never a stale success.

## 10. Evidence, and what it does not show

Branch `wip/vm-shared1-evidence`, directory `vm-shared1/`.

- **Hosted probes** run the base's real kernel code with four added tests, on the evidence branch only: the
  child regains the frame through its inherited capability; without that capability it is refused; two objects
  share one run; a failed fork leaves the parent on a private frame.
- **A deterministic model** of frames, objects, mappings, capabilities, translations, forks and transfers
  covers the proposed rules and one-change-at-a-time controls. Its assumptions are written beside it. It
  checks that the *rules* are consistent. It cannot qualify a kernel: it has no page tables, no real
  concurrency and no architecture.
- **Not shown:** any behaviour of the proposed code, any timing, and any live behaviour. §8 is needed for that.

## 11. Open decisions

| # | Question | Recommendation |
|---|---|---|
| D1 | Refuse fork for a queued excluded region, or treat the inherited receive right as consent? | **approved and implemented:** refuse; it is bounded and keeps the guarantee simple |
| D2 | Cache the policy in the run, or split runs at fork only? | **implemented:** cache, and check it against the object |
| D3 | Should the runtime require excluded memory for registration once every port has it? | not yet; keep the fallback for old kernels |
| D4 | Should inherited capabilities follow mappings for plain objects too? | separate question; it would change existing behaviour |
| D5 | A child also inherits receive rights on the parent's reply endpoint and could take a reply. Restrict it? | separate question; the child's runtime must not receive there |

**Limits of the proposal.**

- It protects only memory created with the flag.
- It does not stop a process from sending an excluded region to its child.
  After the fork, a send to an endpoint whose receive right the child inherited counts as such a send.
- A hole inside the child's heap or stack window is filled with zeroes on touch, not a fault. No data leaks,
  but tests must use an address outside those ranges.
- A backend that maps a region can always copy it.
- Descriptors, file grants and unrelated memory behave as today.

## 12. Source anchors (at VM-SHARED2)

| Id | File and line | Text on that line |
|---|---|---|
| A1 | `src/kernel/boot/cow_clone.rs:284` | `fn clone_address_space_cow_locked(` |
| A2 | `src/kernel/boot/cow_clone.rs:348` | `shared_flags.write = false;` |
| A3 | `src/runtime.rs:9144` | `self.copy_cow_frame_contents_split(asid` |
| A4 | `src/kernel/boot/cow_clone.rs:565` | `restore_page_range_flags_in_place(at(first)` |
| A5 | `src/kernel/syscall/fork_txn.rs:588` | `let _ = owners.complete_cow_shootdown(&clone.restoration_shootdown());` |
| A6 | `src/kernel/syscall/fork_txn.rs:655` | `fn fork_should_inherit_capability(` |
| A7 | `src/kernel/syscall/fork_txn.rs:323` | `owners.snapshot_inheritable_caps(parent_tid)` |
| A8 | `src/runtime.rs:4833` | `fn snapshot_inheritable_caps_split(` |
| A9 | `src/runtime.rs:4949` | `fn complete_cow_write_protect_shootdown_split(` |
| A10 | `src/kernel/boot/cow_clone.rs:592` | `fn mark_cow_page_locked(` |
| A11 | `src/kernel/boot/memory_lifecycle_state.rs:251` | `fn reclaim_memory_object_if_unreferenced_locked(` |
| A12 | `src/kernel/syscall/vm_txn.rs:366` | `fn vm_anon_object_mode(` |
| A13 | `src/kernel/syscall/xfer_txn.rs:309` | `fn run_transfer_release_transaction<` |
| A14 | `src/kernel/syscall/reap_txn.rs:319` | `fn reap_process_resources<` |
| A15 | `src/kernel/vm.rs:195` | `pub const MAX_MAPPINGS: usize` |
| A16 | `src/kernel/boot/mod.rs:202` | `const MAX_MEMORY_OBJECTS: usize = 512;` |
| A17 | `src/kernel/boot/mod.rs:10656` | `const MAX_TRANSFER_ENVELOPES: usize = 64;` |
| A18 | `src/kernel/boot/mod.rs:10667` | `const MAX_DELEGATED_CAPABILITY_LINKS: usize = 2048;` |
| A19 | `src/kernel/vm.rs:472` | `fn run_precedes_page(` |
| A20 | `crates/yarm-user-rt/src/lib.rs:668` | `static FORK_EPOCH:` |
| A21 | `crates/yarm-user-rt/src/file_session.rs:611` | `pub unsafe fn map(` |
| A22 | `crates/yarm-user-rt/src/file_session.rs:632` | `pub unsafe fn adopt(` |
| A23 | `crates/yarm-user-rt/src/file_session.rs:671` | `pub fn forged(` |
| A24 | `crates/yarm-user-rt/src/file_session.rs:401` | `fn reg_io(` |
| A25 | `crates/yarm-user-rt/src/file_session.rs:332` | `pub unsafe fn register_via(` |
| A26 | `crates/yarm-user-rt/src/file_ring.rs:156` | `pub fn lease(` |
| A27 | `crates/yarm-user-rt/src/file_ring.rs:397` | `pub fn create_via(` |
| A28 | `crates/yarm-user-rt/src/file_ring.rs:507` | `fn usable(` |
| A29 | `crates/yarm-user-rt/src/file_ring.rs:725` | `pub fn ready(` |
| A30 | `crates/yarm-user-rt/src/file_ring.rs:645` | `pub fn reap(` |
| A31 | `crates/yarm-user-rt/src/file_ring.rs:783` | `pub fn destroy(` |
| A32 | `crates/yarm-fs-servers/src/fs/common/regio.rs:210` | `pub fn commit<` |
| A33 | `crates/yarm-fs-servers/src/fs/common/regio.rs:314` | `pub fn resolve<` |
| A34 | `crates/yarm-driver-servers/src/drivers/blkcache/cache.rs:636` | `fn ensure_staging<` |
| A35 | `crates/yarm-driver-servers/src/drivers/blkcache/cache.rs:775` | `pub fn reg_io<` |
| A36 | `crates/yarm-driver-servers/src/drivers/blkcache/cache.rs:896` | `os.copy(client.addr, slot_addr` |
| A37 | `crates/yarm-driver-servers/src/drivers/virtio_blk/service.rs:178` | `pub fn handle_reg_io<` |
| A38 | `crates/yarm-driver-servers/src/drivers/blkcache/cache.rs:571` | `fn fence<` |
| A39 | `crates/yarm-control-plane-servers/src/control_plane/init/storage_transport_witness.rs:1074` | `fn owner_exit(` |
| A40 | `src/kernel/boot/memory_lifecycle_state.rs:322` | `fn frame_owner_slot_locked(` |
| A41 | `src/kernel/syscall_split.rs:11173` | `fn try_split_fork_into_frame(` |
| A42 | `src/kernel/syscall/recv_shared_region_split.rs:87` | `fn complete_recv_boundary_shared_region(` |

## 13. As implemented (VM-SHARED2, ABI v17)

| Topic | Implementation |
|---|---|
| Flag | NR 13 `args[4]` = `0x3`. Fixed when the object's slot is written. `0x1` is unchanged, and so is every mode with bit 0 clear, `0x2` included. |
| Cached copy (D2) | one field on the mapping run, inside its existing padding. Runs with different policies never merge, so fork splits none and needs no extra entries in the parent. |
| Preflight (§5.2 row 2) | compares every page's cached policy with its object, over whole extents. Any disagreement is `WrongObject`, before anything is written. A frame no object describes (program image, borrowed initramfs slice, stack) is ordinary memory, provided its run is ordinary too. |
| Capabilities (row 5) | filtered in the snapshot and checked again where the child's reference is taken |
| Queue check (row 6) | **moved into the child's publication (row 7)**, see below |
| Failure after publication | the child is removed, then the clone is rolled back; excluded pages were never touched |

### 13.1 Which transfers refuse a fork (D1)

§5.2 put the queue check and the publication in separate steps. A transfer could have slipped between them.
They are now **one critical section** holding the task, IPC and memory locks (ranks 2, 3 and 6). That section is
the ordering point.

- **Published before it: pending.** If the child could receive the transfer and it would give the child an
  excluded object, NR 12 returns `WouldBlock`. No child exists, and the transfer is untouched.
- **Published after it: a new grant**, on an endpoint that now has two processes able to receive from it.

A sender that is already inside the kernel but has not published counts as *after*. That is a limit, not
consent: the sender did not choose the child. A process that receives excluded memory on an endpoint must not
let a child inherit that endpoint and then keep using it.

The check looks at the capability an envelope carries, not at whether it describes a region. So a bare
MemoryObject capability in an inline message counts as well. An envelope that carries an endpoint's receive
right is followed to that endpoint. Transfers bound to a waiting thread, and replies, cannot reach a child and
refuse nothing. The check compares endpoint slots, not generations, because the receive path does the same: it can
refuse once too often after an endpoint slot is reused, never once too seldom.

### 13.2 What the caller sees

AArch64 and RISC-V return an error in the first result register. The runtime's `fork()` used to read a refusal
there as a child's TID. It now returns `None`: error codes are at most 255, and dynamic TIDs start at 10 000.
`fork_raw()` still returns the lanes unchanged. The fork epoch advances on every attempt.

### 13.3 Measured cost

- **Sizes.** `MemoryObject` stays 64 bytes and a mapping run 32. The policy fits existing padding.
- **Fork.** One pass over the object table (512 slots) finds the excluded extents. Each run of the parent is then
  compared with that list, and each excluded page checked individually. The publication reads the 64 envelopes
  once or twice, more only if envelopes carry receive rights; it skips them while no excluded object exists.
- **Sending a capability.** One comparison under the lock already held. No new lock, syscall, copy, shared atomic
  or mapping on any I/O path.
- No timing was measured, and no speedup is claimed.

### 13.4 Limits that remain

- The guarantee covers only objects created with the flag. VF1-F3 is closed for those and stays open for every
  registration in use today. VF1-F2 waits for stage 4.
- *Teardown bound: removed by VM-REAP1.* VM-SHARED2 recorded here that an exiting process returned its references for
  at most 32 distinct memory objects and leaked the rest, excluded objects included. A teardown now returns every one
  (`DetachedCspace`, `src/kernel/boot/cnode_state.rs`; record in `doc/KERNEL_UNLOCKING.md`). What remains is growth in
  a *living* process: each fork followed by writes leaves the parent some extra ordinary objects, one capability each,
  until it exits.
- *NR 18 on two CPUs: repaired by VM-COPYOUT1.* A clock reading by one thread could fail because another had just
  forked, so a client had to repeat it. It now succeeds at once. The other syscalls that write to user memory still
  refuse a copy-on-write page (table in `doc/KERNEL_UNLOCKING.md`).
- *Ordinary receives on two CPUs: repaired by VM-COPYOUT2.* A receive whose buffer another thread's fork had just shared
  lost its message. NR 2 and NR 5 now deliver the first time, and a page that cannot be prepared costs no message. The
  exceptions about capability slots, and what the error can tell the caller, are in `doc/SYSCALL_ABI.md` (VM-COPYOUT2A). A
  receive that *parked* is delivered to by its sender in the same way (VM-COPYOUT3), so a client of the ring may sleep for its replies while a
  sibling forks.
- *Address spaces: 32 retirements.* A process teardown that has other CPUs to tell takes one of 32 records, which only a route that no
  production trap runs any more gives back. From the 33rd such exit on, the address space, its frames and its objects stay. Found
  by VM-COPYOUT3, present since before it, not repaired here. `scripts/qemu-vm-shared2-witness-smoke.sh` is close to that number.
