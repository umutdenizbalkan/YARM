# VFS-FORK1 audit: memory semantics of registered I/O windows across NR 12 fork

Baseline: dev `65c0d18` (VFS-RING1 record; tested candidate `48b8a57`).
Finding under audit: VR1-F1 (doc/VFS.md §3.8, "re-register after fork").

## Kernel facts (read from source at the baseline)

* `src/kernel/syscall/fork_txn.rs`: fork is one transaction (snapshot, child TID, reserve,
  COW clone, parent TLB shootdown, capability inheritance, publish, enqueue); each step has an
  exact inverse. A failed fork rolls the COW clone back (`CowCloneRollback::Restored`): the
  parent's PTE flags are restored exactly and no frame changes hands.
* `src/kernel/boot/cow_clone.rs`: every *writable* parent run is write-protected and COW-marked in
  the parent and mapped read-only/COW in the child, on the same physical frames. There is no
  exception for MemoryObject-backed (NR 13 object-mode) pages or for pages another task maps.
* COW fault (`memory_state.rs`): always `path=private_copy` — a new frame, a new MemoryObject
  capability in the faulting task's cnode, installed writable. There is no sole-owner reuse
  path, so the first write by either side to a shared page *always* moves that side off the
  original frame.
* `fork_should_inherit_capability`: Endpoint, Notification, Reply, MemoryObject are inherited;
  Kernel, Irq, IovaSpace, DmaRegion, AddressSpace are not.
* `handle_fork` (`src/kernel/syscall/process.rs`): no refusal for multithreaded callers. Only the
  calling thread is cloned; sibling threads keep running in the parent throughout.

## Runtime facts

* `yarm-user-rt`: `static FORK_EPOCH: AtomicU64`; `fork()` and `fork_raw()` call
  `note_fork_returned()` after the syscall returns, whatever its result (AArch64 and RISC-V have
  no error lane to tell a failed fork apart). A raw NR 12 issued without these wrappers does not
  move the epoch: any epoch-based protection is runtime-only.
* `RingQueue` stamps `fork_epoch` at adoption and refuses every operation (`RingError::Forked`)
  once it differs. `Window`, `BufPool`, `DirectFile::{read_window,write_window}`,
  `RingQueue::create`'s control window and `submit`'s lease window carry no such check.
* Backend registration (`yarm-fs-servers/src/fs/common/regio.rs`, used by ramfs, blkcache and the
  block service): REG_BEGIN returns a ticket; the client writes it at the window's first byte,
  sends the region and REG_COMMIT; the backend reads the ticket *through its own mapping* and
  refuses (Auth) if it differs. Registrations are bound to the owner (tgid, incarnation); at most
  16 per backend; released with the owner's last session.

## A–F: what each kind of memory does across fork

| | memory | VA → frame after fork | who keeps the backend-visible frame |
|---|---|---|---|
| A | private anonymous | both sides share the frame read-only/COW; first write by a side gives that side a private copy | nobody else maps it; ordinary COW semantics, correct |
| B | NR 13 object-mode memory (no peer mapping) | same as A: object pages are COW like any writable run; first write copies into a *new* object | the original object cap is inherited by the child (MemoryObject is inheritable) but neither VA refers to it after its owner writes |
| C | registered VFS data window | as B, but the backend still maps the *original* object | after the first post-fork write by the parent, the parent's VA no longer aliases the backend's mapping: a registered WRITE sends stale bytes (the last pre-fork contents, or whatever the original frame holds), a registered READ lands in the original frame and the parent sees its private copy unchanged; both report success. Before the parent writes, a backend READ is visible to *both* parent and child (isolation leak toward the child) |
| D | ring control window (SQ/CQ, header, futex word) | as C | after either side writes the header/SQ page, producer and consumer disagree; the futex key (the frame's MemoryObject) differs, so wakes are lost. `RingQueue` already refuses after fork; a *new* ring created on the old control VA would silently be built on a divergent page |
| E | storage-transport registrations (blkcache, block service via regio) | as C | same mechanism; any regio client that forks with live windows is exposed. No production server forks; the STORAGE-TRANSPORT1 witness retires every window before its fork and registers fresh ones afterwards, so it is not affected today (finding VF1-F2 below) |
| F | shared futex backing | futex key = frame's MemoryObject | after a COW break the parent's key differs from the peer's; covered by D's refusal |

Child side: the child inherits the window's VA (COW) and the MemoryObject capability, but the
backend binds registrations to the owner's (tgid, incarnation), so the child's registered
requests are refused at the backend as NOT_OWNER — after a full IPC round trip.

Re-registering an old VA after fork already fails: the ticket write COW-breaks page 0, the
backend reads the original frame and refuses with Auth. This is defence in depth, not a fix: the
*existing* registration keeps working with stale data.

## Options

1. **Explicit shared inheritance** (mark registered objects shared, exempt from COW): kernel VM
   change, changes NR 12 semantics for those pages (child writes become visible to the parent and
   the backend), needs a sharing attribute on objects and a policy for which objects; it is the
   general VM redesign the task places out of scope. Not done here.
2. **Non-inheritance** (do not map registered windows into the child): also a kernel VM change;
   it fixes the child side only — the parent's own COW break still diverges, because the parent
   page is write-protected for the fork regardless. Not sufficient alone.
3. **Runtime invalidation** (chosen): every window, pool, lease and ring control window carries
   the runtime fork epoch at which its memory was mapped; any use after a fork is refused with an
   explicit error before any request id is consumed, any IPC is sent, any SQ entry is published or
   any file state can change. Cleanup (unregister, destroy, close) stays allowed. Fresh memory
   mapped after the fork works normally. Runtime-only: a raw NR 12 issued outside the wrappers
   bypasses it.

The task forbids silently making every NR 13 object shared across fork; option 3 does not touch
kernel fork semantics.

## Additional findings

* **VF1-F2 (storage transport, latent).** The regio protocol used by blkcache and the block
  service has the same exposure as C for any client that forks with live registrations. No
  current server does; the STORAGE-TRANSPORT1 witness forks only with every registration retired
  and registers fresh buffers after the fork. Its client helper is witness-local, not the
  `yarm-user-rt` `Window` type, so the VFS-FORK1 runtime check does not cover it. Recorded; no
  change in this pass.
* **VF1-F3 (child visibility, informational).** Until a side writes a window page, a backend
  READ into the original object is visible to the child's mapping too. With option 3 the parent
  can no longer *submit* such a READ after the fork, but a READ already in flight at the moment
  of the fork completes into the shared frame. Only a kernel-level non-inheritance or shared
  attribute could close this; noted for the VM pass.
