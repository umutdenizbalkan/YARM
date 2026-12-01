# STORAGE-TRANSPORT1 design notes (scratch)

Base: dev `bae150be`. User approved ABI v16 (NR 13 object mode). Memory-backed device only.

## Audit facts (bae150be)

- F09: `BLK_IPC_MAX_DATA_BYTES = (128-4-4)&!7 = 120`; `BlkReadRequest::validate` needs a nonzero
  multiple of 512 ≤ 120 → no valid size. FAT `IpcBlockDevice::read_exact_at` chunks to 120 →
  `validate` refuses before any IPC (FatError::Unsupported). virtio_blk `run_with_backend` has no
  `BLK_OP_READ` arm: falls to `opcode =>` → backend response EINVAL (status only, no data).
- F10: `BlkWriteRequest::ENCODED_LEN = 128` (32 header + 96 data). `ipc_call_prepare` prepends
  the 2-byte opcode → frame 130 > NR 6 limit 128. FAT `ipc_sector_write_emits_valid_fs12_chunks`
  checks encoding through a closure, never through `ipc_call`.
- F11: blkcache `call_backend_get_info`, `call_backend_write`, `probe_backend_query_state`:
  NR 6 `ipc_call` (send only; reply arrives later on `reply_recv_cap`) then
  `ipc_recv_with_deadline(reply_recv_cap, 0)` = immediate probe. A backend that has not yet
  replied → `Ok(None)` → error; its reply stays queued and the next exchange consumes it.
  No request id on GET_INFO; write correlates only `request_id`/`lba`; query not at all.
- F15: VFS shared-I/O helpers are models only. Kernel mapping primitive = shared-region transfer:
  NR 1 large send (MemoryObject cap, offset, len > 128) → receiver's NR 2/5/30 maps it at the
  receive payload pointer, mints receiver-local cap, registers an active-transfer entry; NR 4
  `(cap,0,0)` releases it (unmap + recursive revoke). NR 3 VmMap does NOT map an object (its cap
  names an address space). NR 6 carries no transfer cap. NR 13 mints one cap per page, returns none.
- Reap: removes CNode + links naming the process; drains AS (frame described by an object is never
  freed by the AS teardown; object reclaimed when cap+map+pin = 0). VL1 release of the dead CNode's
  object refs is Borrowed-only → AllocatorOwned objects held by a reaped CNode leak a cap ref.
- NR 13 does not zero frames (pre-existing). `phys_to_direct_map_ptr` gives a kernel pointer for
  any user frame (x86 bootstrap base + phys; AArch64/RISC-V identity).

## Kernel (ABI v16)

- NR 13 `args[4]` bit 0 `VM_ANON_F_OBJECT`. Clear: unchanged (args[4] otherwise ignored, ret2=0).
  Set: other args[4] bits must be 0; prot READ required, EXEC refused; pages ≤ 16; every page in
  range must be unmapped (refused otherwise, pre-mutation); alloc contiguous frames + ONE
  Anonymous AllocatorOwned object (len = pages*4096); zero through the direct map; pin; mint one
  cap (READ|WRITE|MAP); install all pages in one VM acquisition (fresh-only); unpin; return
  ret0=addr ret1=len ret2=cap (full width). All-or-nothing: any failure undoes install (+shootdown),
  releases the provisional cap, unpins/releases the object (frames back to the allocator).
- Owner release = existing NR 4 explicit shape `(cap, addr, len)`: unmaps the owner's range,
  revokes the cap recursively (delegated copies + their transfer mappings), object reclaimed when
  the last reference goes.
- Reap: release AllocatorOwned *Anonymous* objects' cap refs too (VL1 extension).
- Witness ledger (feature `storage-transport-witness`): free frames, live anonymous objects and
  pages, active transfer mappings, per-CNode occupancy; printed at init checkpoints (NR 22 cap 0).

## Services

- PM: admin endpoint for images 8 (blkcache) and 9 (virtio_blk) via NR 29 `arg5` (as VFS image 6
  via NR 23). Admin SEND → init in the spawn reply. Admin RECV → child slot 17.
- Registration (both hops): owner sends the region (NR 1 large, offset 0) to the server's admin
  endpoint, then NR 6 REGISTER{request_id, len, direction}. Server probes its admin endpoint
  (NR 5 deadline 0 — the region was enqueued before the call in the owner's program order) with a
  mapping window, gets sender_tid, resolves the caller session with NR 21 op0 on the reply cap,
  requires sender_tid == caller tid and len match. Unmatched regions are kept pending per sender
  (bounded) and released (NR 4) on eviction. Registration = {owner (tgid, incarnation), id,
  generation, direction, len, window}. Unregister: NR 4 `(cap,0,0)` on the server's mapping,
  generation++ on the slot.
- blkcache: client buffers (direction READ_INTO maps RW, WRITE_FROM maps RO); one staging object
  (2 slots × 4096) registered with virtio_blk; registered READ/WRITE copy through staging (one
  memcpy per direction — recorded, not zero-copy). Staging slot state Free / InFlight(req) /
  Quarantined(req). Backend calls: send first; on send failure no receive; then a correlated
  receive loop on the reply endpoint with a bounded deadline: match (request_id, backend_gen) else
  late (quarantined → discard, free slot) else stray (discard). Backend replacement: backend_gen++,
  old staging released (NR 4 explicit: revokes the old backend's mapping), new staging allocated.
  Registered writes invalidate cached sectors in range; registered reads always go to the backend.
- virtio_blk: inline `BLK_OP_READ` chunk arm; staging registration; READ_STAGED / WRITE_STAGED;
  witness-only delay knob; SERVICE_SECTORS 8 → 32.
- Inline ABI: NR 6 payload = 126 bytes (2-byte opcode). Write chunk 94 (32 + 94 = 126). Inline read
  request 32 bytes; reply 24-byte header + ≤104 data bytes. GET_INFO carries a request id (16-byte
  request, echoed in the reply's former `_reserved0`), 8-byte request still accepted.
- FAT IPC reader: per-sector chunked inline reads; write test through the real wrapper limit.
- PM `PROC_OP_REAP_EXITED_CHILD` (init only, terminal target) → NR 31; lets the witness reap an
  exited owner.

## Witness (init, feature `storage-transport-witness`)

Steps, each followed by a ledger checkpoint:
warm; alloc/register/use/unregister/release ×3 (single, multi, max sectors; nonzero LBA, nonzero
buffer offset, guard bytes both sides; zeroed-allocation check; writes verified by a direct inline
read of virtio_blk, not through blkcache; reads of bytes written directly to the device); inline
F09/F10 at max size through the real wrapper; wrong direction; out of range (lba and buffer);
stale registration (old generation); delayed backend reply → timeout, late reply discarded and next
request correct; failed send (backend queue filled with 64 NR 1 sends); backend replacement
(second virtio_blk instance; late reply from the old instance rejected; old staging revoked);
cache-service replacement (second blkcache instance: old registration unknown);
partial allocation failure (object over a mapped page; over-limit pages) → no change;
owner exit with I/O outstanding (fork child) → blkcache releases on owner death → PM reap →
baseline.

Controls: nc-poll-once (F11 regression), nc-cache-echo (writes absorbed by the cache),
nc-no-generation (stale registration accepted).

## Revision R1 (found while writing the user-rt probe): the queued region receive has no sender

The queued `OPCODE_SHARED_MEM` receive (NR 2 / NR 5, broad arm `ipc.rs` ~1715 and split
`recv_shared_region_split.rs`) answers `set_ok(0, mapped_len, cap)`, `arg3 = mapped_va`,
`arg4 = region_len`: no sender TID. The recv-v2 metadata cannot be requested on that path: the
map-intent word is `args[4]`, which is NR 2's metadata LENGTH (any length ≥ 40 has unknown intent
bits → InvalidArgs after the message is consumed) and NR 5's metadata POINTER. So "server checks
sender_tid == NR 21 caller tid" is impossible without an ABI change. Not changing it (out of the
approved ABI scope).

Binding instead (both hops):
1. owner NR 6 `REG_BEGIN{request_id, len, direction}` → server resolves the caller with NR 21 op0
   (tgid, incarnation, tid), opens a registration slot in state Opening and replies a fresh 64-bit
   single-use ticket (server-local splitmix64 over a counter seeded from the monotonic clock).
2. owner writes the ticket into the first 8 bytes of its buffer, NR 1 large-sends the region to the
   server's admin endpoint (only holders of the admin SEND cap can enqueue there).
3. owner NR 6 `REG_COMMIT{request_id, ticket}` → server drains its admin endpoint with NR 5
   deadline 0 (no metadata; intent RW for READ_INTO / RO for WRITE_FROM) into the slot's window,
   reads the ticket from the mapped region, and binds only if ticket, caller (tgid, incarnation),
   len and direction match the Opening slot. Unmatched regions are released (NR 4 (cap,0,0)).
   The commit replies the registration id + generation.
The ticket travels only in the reply to the authenticated caller; a third party would need both
the admin SEND cap and the ticket. Recorded as a known limit: the ticket is not cryptographic.

## Revision R2 (dev1–dev3, x86_64)
- Quarantine fence: a later completion on the same backend send_cap lifts the quarantine (FIFO single-threaded backend). Late replies are refused by the kernel (settled record), never delivered.
- F17 (kernel, repaired): x86_64 IpcSend blocked completion not committed to registers on switched resume; timed-out send read Ok. Fix in encode_x86_blocked_completion; t42.
- F16 (kernel, recorded only): dead reply cap stays in server CNode after a refused reply.
- recv_until: ONE receive covering the whole remaining budget (ticks_covering_ns), never 1-tick slices: the NR 5 deadline is the reply deadline; a slice expiring at a tick boundary killed an in-budget reply (dev2 write lba13 TimedOut).
- user-rt SCHED_TICK_PERIOD_NS per arch (x86 800ms, a64 50ms, rv 10ms), contract gate checks against kernel platform_layout.
- Witness delays derived: WINDOW_MS = tick_window_max(500ms); DELAY = WINDOW+1000; QUEUE_DELAY = WINDOW+TICK+2000; flood 1-tick timeout.
- F17 sentence verified: AArch64 dev1 and RISC-V dev2 floods ended flood_err=TimedOut.
- x86_64 smoke has no terminal-marker stop: wrapper kills QEMU 30 s after ST1_WITNESS_DONE (stop.txt).
