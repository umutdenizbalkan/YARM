// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! STORAGE-TRANSPORT1 — blkcache's core: the correlated backend transport (F11), the staging
//! buffer it registers with the block service, client buffer registrations (F15) and the
//! write-through sector cache. Pure over [`CacheOs`]; `service.rs` binds it to the syscalls.
//!
//! # Correlation (F11)
//!
//! Every backend exchange is `send`, then — only if the send succeeded — a receive loop on the
//! reply endpoint bounded by a monotonic deadline (`BACKEND_DEADLINE_NS`; each receive asks the
//! kernel for the whole remaining budget, rounded up to whole ticks). A reply is accepted only if it decodes as the
//! expected record AND carries this request's id (and, for registered I/O, the backend instance's
//! epoch). Anything else is classified: the late completion of a timed-out request (its staging
//! slot leaves quarantine), or a stray (discarded). A send the backend refuses (`QueueFull`) is
//! answered at once, without receiving. At bae150be every helper sent and then polled once with
//! deadline 0: a backend that had not replied yet was an error, and its reply stayed queued to be
//! taken as the answer to the NEXT request.
//!
//! Request ids are blkcache's own, from `BACKEND_REQUEST_ID_BASE` up, never reused while a
//! reply can be outstanding (16-bit window, wrapping only after 65,536 requests); the base keeps
//! them out of the range of every status and length field of the other reply layouts.
//!
//! # Staging, and what a late completion can touch
//!
//! The block service never maps a client buffer. blkcache owns one staging object
//! (`STAGING_SLOTS` × 4 KiB, NR 13 object mode) registered with the block service, and copies:
//! a registered read is device → staging slot (the block service) → client buffer (blkcache, one
//! copy); a write is client buffer → staging slot (one copy) → device. This is a cross-process
//! transport over memory-backed sectors, not zero-copy.
//!
//! A request that times out leaves its slot QUARANTINED under `(request_id, backend epoch)`: the
//! block service may still write it. The slot is reused only once the block service is known to
//! be done with it: its late completion arrives (and is discarded — never copied to a client);
//! or a LATER exchange with the same instance completes (the fence: that service is
//! single-threaded and serves its endpoint in order, so it finished the earlier request first —
//! on this kernel the late reply itself never arrives, because the caller's expired deadline
//! settles the reply record and the service's NR 7 is refused); or the backend is replaced, which
//! releases the whole staging object (NR 4 explicit: the block service's mapping is revoked with
//! it) and starts a new one. A client buffer is only ever written by blkcache, inside the handling
//! of that client's own request.

use yarm_ipc_abi::block_abi::{
    BLK_OP_GET_INFO, BLK_OP_READ, BLK_OP_READ_REG, BLK_OP_REG_BEGIN, BLK_OP_REG_COMMIT,
    BLK_OP_WRITE, BLK_OP_WRITE_REG, BLK_SECTOR_SIZE, BlkAssembledSector, BlkGetInfoReply,
    BlkGetInfoRequest, BlkReadReply, BlkReadRequest, BlkSectorWriteAssembler, BlkStatus,
    BlkWriteReply, BlkWriteRequest,
};
use yarm_ipc_abi::block_backend_abi::{
    BLK_BACKEND_OP_QUERY_STATE, BlkBackendQueryRequest, BlkBackendResponse,
};
use yarm_ipc_abi::regio_abi::{
    REG_DIR_BOTH, REG_DIR_READ_INTO, REG_DIR_WRITE_FROM, REG_IO_F_WITNESS_MASK,
    REG_IO_F_WITNESS_STAMP_FORWARDED, RegBeginReply, RegBeginRequest, RegCommitRequest,
    RegIoRequest, RegReply, RegStatus,
};

use crate::drivers::regio::{Owner, RegOs, RegTable};

pub const BACKEND_REQUEST_ID_BASE: u32 = 0x5354_0000;
pub const STAGING_SLOTS: usize = 2;
pub const STAGING_SLOT_BYTES: u64 = 4096;
pub const STAGING_LEN: u64 = STAGING_SLOTS as u64 * STAGING_SLOT_BYTES;
/// Where blkcache maps its own staging object.
pub const STAGING_VA: usize = 0x3300_0000;
/// Client registrations (`REG_WINDOW_STRIDE` apart from here).
pub const CLIENT_WINDOW_BASE: usize = 0x3200_0000;
pub const CLIENT_REGISTRATIONS: usize = 4;
/// How long blkcache waits for one backend reply (at least; see the ABI constant).
pub const BACKEND_DEADLINE_NS: u64 = yarm_ipc_abi::blkcache_abi::BLKCACHE_BACKEND_DEADLINE_NS;
/// Replies one exchange will classify before it gives up (more than an endpoint queue holds).
const STRAY_LIMIT: usize = 80;
pub const MAX_BACKENDS: usize = 8;
const CACHE_SLOTS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendError {
    QueueFull,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallError {
    /// The backend endpoint refused the send; nothing was received.
    QueueFull,
    SendFailed,
    TimedOut,
    Recv,
}

/// One reply off the reply endpoint.
#[derive(Clone, Copy)]
pub struct Reply {
    pub bytes: [u8; 128],
    pub len: usize,
}

impl Reply {
    pub fn from_slice(b: &[u8]) -> Self {
        let mut bytes = [0u8; 128];
        let len = b.len().min(128);
        bytes[..len].copy_from_slice(&b[..len]);
        Self { bytes, len }
    }
    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// The kernel operations blkcache needs, beyond a registration table's ([`RegOs`], over the
/// client admin endpoint). Production: `service::Sys`.
pub trait CacheOs: RegOs {
    /// NR 6 to `send_cap`; the reply comes back on blkcache's reply endpoint.
    fn send(&mut self, send_cap: u64, opcode: u16, payload: &[u8]) -> Result<(), SendError>;
    /// The next message on the reply endpoint, or `None` once `deadline_ns` (monotonic) has
    /// passed — not before it; the kernel's deadline is tick-granular, so possibly up to one tick
    /// after — or immediately (`None`, a poll).
    fn recv_until(&mut self, deadline_ns: Option<u64>) -> Result<Option<Reply>, ()>;
    fn now_ns(&mut self) -> u64;
    /// NR 13 object mode at `va`; the capability.
    fn alloc_staging(&mut self, va: usize, len: u64) -> Result<u64, ()>;
    /// NR 4 explicit `(cap, va, len)`: unmap, revoke every copy, return the frames.
    fn release_staging(&mut self, cap: u64, va: usize, len: u64);
    /// NR 1 large send of the whole object to the block service's admin endpoint.
    fn send_region(&mut self, admin_send: u64, cap: u64, len: u64) -> Result<(), ()>;
    /// Copy within this task's address space.
    fn copy(&mut self, dst: usize, src: usize, len: usize);
    fn write_bytes(&mut self, dst: usize, data: &[u8]);
    fn read_bytes(&mut self, src: usize, out: &mut [u8]);
    /// Witness/diagnostic line (production: `user_log!`).
    fn note(&mut self, _event: Event) {}
}

/// Events the witness reads from blkcache's log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    LateDiscarded {
        request_id: u32,
    },
    StrayDiscarded {
        len: usize,
    },
    TimedOut {
        request_id: u32,
        slot: usize,
    },
    QueueFull {
        request_id: u32,
    },
    StagingReady {
        epoch: u64,
        reg_id: u32,
        generation: u32,
    },
    StagingReleased {
        reason: &'static str,
    },
    OwnersSwept {
        count: u32,
    },
    QuarantineLifted {
        request_id: u32,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct BackendRecord {
    pub backend_id: u64,
    pub backend_send_cap: u64,
    pub admin_send_cap: Option<u64>,
    pub block_size: u32,
    pub block_count: u64,
    pub registered: bool,
    /// Advances on every replacement.
    pub incarnation: u32,
}

impl BackendRecord {
    pub const fn empty() -> Self {
        Self {
            backend_id: 0,
            backend_send_cap: 0,
            admin_send_cap: None,
            block_size: 0,
            block_count: 0,
            registered: false,
            incarnation: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StagingSlot {
    Free,
    /// A timed-out request's slot: the block service may still write it. `send_cap` and `seq`
    /// name the exchange, so a LATER completed exchange with the same instance fences it.
    Quarantined {
        request_id: u32,
        epoch: u64,
        send_cap: u64,
        seq: u64,
    },
}

#[derive(Debug, Clone, Copy)]
struct Staging {
    cap: u64,
    reg_id: u32,
    generation: u32,
    /// The block service instance it is registered with.
    epoch: u64,
    backend_id: u64,
    incarnation: u32,
    slots: [StagingSlot; STAGING_SLOTS],
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheCounters {
    pub late_discarded: u32,
    pub stray_discarded: u32,
    pub timeouts: u32,
    pub queue_full: u32,
    pub staging_setups: u32,
    pub staging_releases: u32,
    pub backend_replacements: u32,
    /// Quarantined slots returned by a later completed exchange with the same instance.
    pub fenced: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CachedSector {
    valid: bool,
    backend_id: u64,
    lba: u64,
    data: [u8; 512],
}

impl CachedSector {
    const fn empty() -> Self {
        Self {
            valid: false,
            backend_id: 0,
            lba: 0,
            data: [0; 512],
        }
    }
}

/// The write-through sector cache of the inline write path.
#[derive(Debug)]
pub struct WriteThroughCache {
    assembler: BlkSectorWriteAssembler,
    sectors: [CachedSector; CACHE_SLOTS],
    next_slot: usize,
}

impl Default for WriteThroughCache {
    fn default() -> Self {
        Self::new()
    }
}

impl WriteThroughCache {
    pub const fn new() -> Self {
        Self {
            assembler: BlkSectorWriteAssembler::new(),
            sectors: [CachedSector::empty(); CACHE_SLOTS],
            next_slot: 0,
        }
    }

    pub fn write<F>(
        &mut self,
        backend: BackendRecord,
        request: &BlkWriteRequest,
        mut forward: F,
    ) -> BlkWriteReply
    where
        F: FnMut(&BlkWriteRequest) -> BlkWriteReply,
    {
        if backend.block_size != 512 || request.lba >= backend.block_count {
            self.assembler.reset();
            return block_reply(request, BlkStatus::InvalidRequest, 0, false);
        }
        let completed = match self.assembler.accept(request) {
            Ok(completed) => completed,
            Err(status) => return block_reply(request, status, 0, false),
        };
        let reply = forward(request);
        if reply.status != BlkStatus::Success
            || reply.request_id != request.request_id
            || reply.lba != request.lba
            || reply.bytes_accepted != request.data_len
        {
            self.assembler.reset();
            return block_reply(request, BlkStatus::IOError, 0, false);
        }
        if let Some(sector) = completed {
            if reply.sector_committed != 1 {
                self.assembler.reset();
                return block_reply(request, BlkStatus::IOError, 0, false);
            }
            self.store_sector(sector);
        }
        reply
    }

    fn store_sector(&mut self, sector: BlkAssembledSector) {
        let index = self
            .sectors
            .iter()
            .position(|entry| {
                entry.valid && entry.backend_id == sector.device_id && entry.lba == sector.lba
            })
            .unwrap_or_else(|| {
                let index = self.next_slot;
                self.next_slot = (self.next_slot + 1) % CACHE_SLOTS;
                index
            });
        self.sectors[index] = CachedSector {
            valid: true,
            backend_id: sector.device_id,
            lba: sector.lba,
            data: sector.data,
        };
    }

    /// Drop every cached sector of `backend_id` in `lba..lba+count` (a registered write changed
    /// them on the device).
    pub fn invalidate(&mut self, backend_id: u64, lba: u64, count: u64) {
        for entry in self.sectors.iter_mut() {
            if entry.valid
                && entry.backend_id == backend_id
                && entry.lba >= lba
                && entry.lba < lba.saturating_add(count)
            {
                *entry = CachedSector::empty();
            }
        }
    }

    pub fn read_sector(&self, backend_id: u64, lba: u64) -> Option<[u8; 512]> {
        self.sectors
            .iter()
            .find(|entry| entry.valid && entry.backend_id == backend_id && entry.lba == lba)
            .map(|entry| entry.data)
    }

    #[cfg(feature = "storage-transport-nc-cache-echo")]
    fn absorb(&mut self, backend_id: u64, lba: u64, data: &[u8; 512]) {
        self.store_sector(BlkAssembledSector {
            request_id: 0,
            device_id: backend_id,
            lba,
            data: *data,
        });
    }
}

pub fn block_reply(
    request: &BlkWriteRequest,
    status: BlkStatus,
    bytes_accepted: u32,
    committed: bool,
) -> BlkWriteReply {
    BlkWriteReply {
        request_id: request.request_id,
        status,
        bytes_accepted,
        sector_committed: u32::from(committed),
        lba: request.lba,
        epoch: 0,
    }
}

pub fn register_backend(
    table: &mut [BackendRecord; MAX_BACKENDS],
    backend_id: u64,
    send_cap: u64,
    block_size: u32,
    block_count: u64,
) -> Result<(), RegStatus> {
    if backend_id == 0 || send_cap == 0 || block_size == 0 {
        return Err(RegStatus::BadRequest);
    }
    if table
        .iter()
        .any(|r| r.registered && r.backend_id == backend_id)
    {
        return Err(RegStatus::Busy);
    }
    let rec = table
        .iter_mut()
        .find(|r| !r.registered)
        .ok_or(RegStatus::NoMemory)?;
    *rec = BackendRecord {
        backend_id,
        backend_send_cap: send_cap,
        admin_send_cap: None,
        block_size,
        block_count,
        registered: true,
        incarnation: 1,
    };
    Ok(())
}

pub struct Cache {
    pub backends: [BackendRecord; MAX_BACKENDS],
    pub clients: RegTable<CLIENT_REGISTRATIONS>,
    staging: Option<Staging>,
    next_request_id: u32,
    epoch: u64,
    deadline_ns: u64,
    pub write_cache: WriteThroughCache,
    /// The inline write transaction in progress: `(client request id, lba, backend request id)`.
    inline_write: Option<(u32, u64, u32)>,
    /// Every backend send gets the next sequence number; `last_seq` is the most recent one.
    next_seq: u64,
    last_seq: u64,
    counters: CacheCounters,
    /// `REG_IO_F_WITNESS_STAMP_FORWARDED` (witness builds only): `(client address, request id)`
    /// to write once the next backend send has succeeded. Taken by every `call`.
    forwarded_stamp: Option<(usize, u64)>,
}

impl Cache {
    pub fn new(epoch: u64) -> Self {
        Self {
            backends: [BackendRecord::empty(); MAX_BACKENDS],
            clients: RegTable::new(CLIENT_WINDOW_BASE, epoch),
            staging: None,
            next_request_id: BACKEND_REQUEST_ID_BASE,
            epoch,
            deadline_ns: BACKEND_DEADLINE_NS,
            write_cache: WriteThroughCache::new(),
            inline_write: None,
            next_seq: 1,
            last_seq: 0,
            counters: CacheCounters::default(),
            forwarded_stamp: None,
        }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn counters(&self) -> CacheCounters {
        self.counters
    }

    pub fn set_deadline_ns(&mut self, ns: u64) {
        self.deadline_ns = ns;
    }

    pub fn staging_ready(&self) -> bool {
        self.staging.is_some()
    }

    pub fn quarantined_slots(&self) -> usize {
        self.staging.map_or(0, |s| {
            s.slots
                .iter()
                .filter(|x| matches!(x, StagingSlot::Quarantined { .. }))
                .count()
        })
    }

    pub fn find_backend(&self, backend_id: u64) -> Option<BackendRecord> {
        self.backends
            .iter()
            .copied()
            .find(|r| r.registered && r.backend_id == backend_id)
    }

    fn backend_mut(&mut self, backend_id: u64) -> Option<&mut BackendRecord> {
        self.backends
            .iter_mut()
            .find(|r| r.registered && r.backend_id == backend_id)
    }

    fn alloc_request_id(&mut self) -> u32 {
        let id = self.next_request_id;
        self.next_request_id = BACKEND_REQUEST_ID_BASE | (id.wrapping_add(1) & 0xFFFF);
        id
    }

    // ── the correlated exchange ───────────────────────────────────────────────────────────

    /// Send, then receive until a reply `is_mine` accepts, classifying everything else.
    #[cfg(not(feature = "storage-transport-nc-poll-once"))]
    fn call<O: CacheOs>(
        &mut self,
        os: &mut O,
        send_cap: u64,
        opcode: u16,
        payload: &[u8],
        is_mine: impl Fn(&[u8]) -> bool,
    ) -> Result<Reply, CallError> {
        let stamp = self.forwarded_stamp.take();
        match os.send(send_cap, opcode, payload) {
            Ok(()) => {}
            Err(SendError::QueueFull) => return Err(CallError::QueueFull),
            Err(SendError::Failed) => return Err(CallError::SendFailed),
        }
        Self::write_forwarded_stamp(os, stamp);
        let seq = self.note_sent();
        let deadline = os.now_ns().saturating_add(self.deadline_ns);
        for _ in 0..STRAY_LIMIT {
            match os.recv_until(Some(deadline)) {
                Err(()) => return Err(CallError::Recv),
                Ok(None) => return Err(CallError::TimedOut),
                Ok(Some(reply)) if is_mine(reply.as_slice()) => {
                    self.fence(os, send_cap, seq);
                    return Ok(reply);
                }
                Ok(Some(other)) => self.classify_other(os, &other),
            }
        }
        Err(CallError::TimedOut)
    }

    /// NEGATIVE CONTROL `nc-poll-once`: the bae150be exchange — one immediate poll, whatever it
    /// returns is the answer.
    #[cfg(feature = "storage-transport-nc-poll-once")]
    fn call<O: CacheOs>(
        &mut self,
        os: &mut O,
        send_cap: u64,
        opcode: u16,
        payload: &[u8],
        _is_mine: impl Fn(&[u8]) -> bool,
    ) -> Result<Reply, CallError> {
        let stamp = self.forwarded_stamp.take();
        match os.send(send_cap, opcode, payload) {
            Ok(()) => {}
            Err(SendError::QueueFull) => return Err(CallError::QueueFull),
            Err(SendError::Failed) => return Err(CallError::SendFailed),
        }
        Self::write_forwarded_stamp(os, stamp);
        let _ = self.note_sent();
        match os.recv_until(None) {
            Ok(Some(reply)) => Ok(reply),
            Ok(None) => Err(CallError::TimedOut),
            Err(()) => Err(CallError::Recv),
        }
    }

    /// The witness's ordering signal: the request is now in the block service's hands. Written
    /// into the client's own (read-into) buffer, which the completion would overwrite anyway.
    fn write_forwarded_stamp<O: CacheOs>(os: &mut O, stamp: Option<(usize, u64)>) {
        if let Some((addr, request_id)) = stamp {
            os.write_bytes(addr, &request_id.to_le_bytes());
        }
    }

    fn note_sent(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.last_seq = seq;
        seq
    }

    /// The exchange `seq` with the instance behind `send_cap` completed. That service is
    /// single-threaded and serves its endpoint in order, so every exchange sent to it EARLIER has
    /// been processed to the end — including a timed-out request's access to its staging slot.
    /// Those slots leave quarantine. (On this kernel a timed-out request's late reply never
    /// arrives at all: the caller's receive deadline settles the reply record and the service's
    /// NR 7 is refused, so this fence is what returns the slot.)
    fn fence<O: CacheOs>(&mut self, os: &mut O, send_cap: u64, seq: u64) {
        let Some(staging) = self.staging.as_mut() else {
            return;
        };
        for slot in staging.slots.iter_mut() {
            if let StagingSlot::Quarantined {
                request_id,
                send_cap: q_cap,
                seq: q_seq,
                ..
            } = *slot
                && q_cap == send_cap
                && q_seq < seq
            {
                *slot = StagingSlot::Free;
                self.counters.fenced += 1;
                os.note(Event::QuarantineLifted { request_id });
            }
        }
    }

    /// A reply that is not the one being waited for: the late completion of a quarantined
    /// staging slot (the slot is free again; nothing is copied anywhere), or a stray.
    fn classify_other<O: CacheOs>(&mut self, os: &mut O, reply: &Reply) {
        if let (Some(r), Some(staging)) =
            (RegReply::decode(reply.as_slice()), self.staging.as_mut())
        {
            for slot in staging.slots.iter_mut() {
                if matches!(*slot, StagingSlot::Quarantined { request_id, epoch, .. }
                    if request_id == r.request_id && epoch == r.epoch)
                {
                    *slot = StagingSlot::Free;
                    self.counters.late_discarded += 1;
                    os.note(Event::LateDiscarded {
                        request_id: r.request_id,
                    });
                    return;
                }
            }
        }
        self.counters.stray_discarded += 1;
        os.note(Event::StrayDiscarded { len: reply.len });
    }

    /// Take every reply already queued (an intentional drain: late completions free their
    /// quarantined slots).
    pub fn drain<O: CacheOs>(&mut self, os: &mut O) {
        for _ in 0..STRAY_LIMIT {
            match os.recv_until(None) {
                Ok(Some(reply)) => self.classify_other(os, &reply),
                _ => break,
            }
        }
    }

    // ── staging ───────────────────────────────────────────────────────────────────────────

    fn release_staging<O: CacheOs>(&mut self, os: &mut O, reason: &'static str) {
        if let Some(staging) = self.staging.take() {
            os.release_staging(staging.cap, STAGING_VA, STAGING_LEN);
            self.counters.staging_releases += 1;
            os.note(Event::StagingReleased { reason });
        }
    }

    fn ensure_staging<O: CacheOs>(
        &mut self,
        os: &mut O,
        backend: BackendRecord,
    ) -> Result<Staging, RegStatus> {
        if let Some(staging) = self.staging {
            if staging.backend_id == backend.backend_id
                && staging.incarnation == backend.incarnation
            {
                return Ok(staging);
            }
            self.release_staging(os, "backend_changed");
        }
        let admin = backend.admin_send_cap.ok_or(RegStatus::Unavailable)?;
        let cap = os
            .alloc_staging(STAGING_VA, STAGING_LEN)
            .map_err(|_| RegStatus::NoMemory)?;
        match self.register_staging(os, backend, admin, cap) {
            Ok(staging) => {
                self.staging = Some(staging);
                self.counters.staging_setups += 1;
                os.note(Event::StagingReady {
                    epoch: staging.epoch,
                    reg_id: staging.reg_id,
                    generation: staging.generation,
                });
                Ok(staging)
            }
            Err(status) => {
                // All or nothing: the object goes back with every copy of it.
                os.release_staging(cap, STAGING_VA, STAGING_LEN);
                Err(status)
            }
        }
    }

    fn register_staging<O: CacheOs>(
        &mut self,
        os: &mut O,
        backend: BackendRecord,
        admin: u64,
        cap: u64,
    ) -> Result<Staging, RegStatus> {
        let id = self.alloc_request_id();
        let begin = RegBeginRequest {
            request_id: id,
            direction: REG_DIR_BOTH,
            len: STAGING_LEN,
        };
        let reply = self
            .call(
                os,
                backend.backend_send_cap,
                BLK_OP_REG_BEGIN,
                &begin.encode(),
                |b| RegBeginReply::decode(b).is_some_and(|r| r.request_id == id),
            )
            .map_err(call_status)?;
        let begun = RegBeginReply::decode(reply.as_slice()).ok_or(RegStatus::Io)?;
        if begun.status != RegStatus::Ok as u32 {
            return Err(RegStatus::from_u32(begun.status).unwrap_or(RegStatus::Io));
        }
        os.write_bytes(STAGING_VA, &begun.ticket.to_le_bytes());
        os.send_region(admin, cap, STAGING_LEN)
            .map_err(|_| RegStatus::Io)?;
        let id = self.alloc_request_id();
        let commit = RegCommitRequest {
            request_id: id,
            _reserved0: 0,
            ticket: begun.ticket,
        };
        let reply = self
            .call(
                os,
                backend.backend_send_cap,
                BLK_OP_REG_COMMIT,
                &commit.encode(),
                |b| RegReply::decode(b).is_some_and(|r| r.request_id == id),
            )
            .map_err(call_status)?;
        let committed = RegReply::decode(reply.as_slice()).ok_or(RegStatus::Io)?;
        if committed.status != RegStatus::Ok as u32 {
            return Err(RegStatus::from_u32(committed.status).unwrap_or(RegStatus::Io));
        }
        Ok(Staging {
            cap,
            reg_id: committed.reg_id,
            generation: committed.generation,
            epoch: committed.epoch,
            backend_id: backend.backend_id,
            incarnation: backend.incarnation,
            slots: [StagingSlot::Free; STAGING_SLOTS],
        })
    }

    // ── backends ──────────────────────────────────────────────────────────────────────────

    pub fn set_backend_admin(&mut self, backend_id: u64, admin_send: u64) -> Result<(), RegStatus> {
        let rec = self.backend_mut(backend_id).ok_or(RegStatus::Unavailable)?;
        rec.admin_send_cap = Some(admin_send);
        Ok(())
    }

    /// Replace backend `backend_id`: a new incarnation; the old staging object is released
    /// (revoking the old block service's mapping of it); requests still outstanding at the old
    /// instance are abandoned, and their replies — if any arrive — are strays.
    pub fn replace_backend<O: CacheOs>(
        &mut self,
        os: &mut O,
        backend_id: u64,
        send_cap: u64,
        block_count: u64,
    ) -> Result<(), RegStatus> {
        if send_cap == 0 {
            return Err(RegStatus::BadRequest);
        }
        let rec = self.backend_mut(backend_id).ok_or(RegStatus::Unavailable)?;
        rec.backend_send_cap = send_cap;
        rec.admin_send_cap = None;
        rec.block_count = block_count;
        rec.incarnation = rec.incarnation.wrapping_add(1).max(1);
        if self.staging.is_some_and(|s| s.backend_id == backend_id) {
            self.release_staging(os, "backend_replaced");
        }
        self.inline_write = None;
        self.write_cache.invalidate(backend_id, 0, u64::MAX);
        self.counters.backend_replacements += 1;
        Ok(())
    }

    // ── registered client I/O ─────────────────────────────────────────────────────────────

    pub fn sweep<O: CacheOs>(&mut self, os: &mut O) {
        let n = self.clients.sweep_dead(os);
        if n != 0 {
            os.note(Event::OwnersSwept { count: n });
        }
    }

    pub fn reg_io<O: CacheOs>(
        &mut self,
        os: &mut O,
        owner: Owner,
        read: bool,
        request: &RegIoRequest,
    ) -> RegReply {
        let epoch = self.epoch;
        let reply = |status: RegStatus, bytes: u64| RegReply {
            request_id: request.request_id,
            status: status as u32,
            reg_id: request.reg_id,
            generation: request.generation,
            bytes,
            epoch,
        };
        self.sweep(os);
        if request.flags & !REG_IO_F_WITNESS_MASK != 0
            || (request.flags != 0 && !crate::drivers::virtio_blk::service::witness_flags_allowed())
        {
            return reply(RegStatus::BadRequest, 0);
        }
        // The stamp is a write into the client's buffer: reads only, and at least 8 bytes long.
        let stamp = request.flags & REG_IO_F_WITNESS_STAMP_FORWARDED != 0;
        if stamp && !read {
            return reply(RegStatus::BadRequest, 0);
        }
        let Some(len) = request.byte_len() else {
            return reply(RegStatus::OutOfRange, 0);
        };
        let Some(backend) = self.find_backend(request.device_id) else {
            return reply(RegStatus::Unavailable, 0);
        };
        let sectors = u64::from(request.sectors);
        if request
            .lba
            .checked_add(sectors)
            .is_none_or(|end| end > backend.block_count)
        {
            return reply(RegStatus::OutOfRange, 0);
        }
        let need = if read {
            REG_DIR_READ_INTO
        } else {
            REG_DIR_WRITE_FROM
        };
        let client = match self.clients.resolve(
            os,
            Some(owner),
            request.reg_id,
            request.generation,
            need,
            request.buf_offset,
            len,
        ) {
            Ok(resolved) => resolved,
            Err(status) => return reply(status, 0),
        };

        #[cfg(feature = "storage-transport-nc-cache-echo")]
        if let Some(status) = self.nc_cache_echo(os, backend, read, request, client.addr, len) {
            return reply(status, if status == RegStatus::Ok { len } else { 0 });
        }

        let staging = match self.ensure_staging(os, backend) {
            Ok(staging) => staging,
            Err(status) => return reply(status, 0),
        };
        let Some(slot) = self.free_slot(os) else {
            return reply(RegStatus::Busy, 0);
        };
        let slot_addr = STAGING_VA + slot * STAGING_SLOT_BYTES as usize;
        if !read {
            os.copy(slot_addr, client.addr, len as usize);
        }
        let id = self.alloc_request_id();
        let forward = RegIoRequest {
            request_id: id,
            reg_id: staging.reg_id,
            generation: staging.generation,
            sectors: request.sectors,
            lba: request.lba,
            buf_offset: slot as u64 * STAGING_SLOT_BYTES,
            device_id: backend.backend_id,
            flags: request.flags & !REG_IO_F_WITNESS_STAMP_FORWARDED,
            delay_ms: request.delay_ms,
        };
        let opcode = if read {
            BLK_OP_READ_REG
        } else {
            BLK_OP_WRITE_REG
        };
        let backend_epoch = staging.epoch;
        self.forwarded_stamp = stamp.then_some((client.addr, u64::from(request.request_id)));
        match self.call(
            os,
            backend.backend_send_cap,
            opcode,
            &forward.encode(),
            |b| RegReply::decode(b).is_some_and(|r| r.request_id == id && r.epoch == backend_epoch),
        ) {
            Ok(raw) => {
                self.set_slot(slot, StagingSlot::Free);
                let Some(done) = RegReply::decode(raw.as_slice()) else {
                    return reply(RegStatus::Io, 0);
                };
                if done.status != RegStatus::Ok as u32 || done.bytes != len {
                    // The block service refused the STAGING transfer: never the client's fault.
                    if done.status == RegStatus::Stale as u32 {
                        self.release_staging(os, "backend_refused_staging");
                    }
                    return reply(RegStatus::Io, 0);
                }
                if read {
                    // Re-check the client's copy right before writing it.
                    if !self
                        .clients
                        .still_live(os, request.reg_id, request.generation)
                    {
                        return reply(RegStatus::Stale, 0);
                    }
                    os.copy(client.addr, slot_addr, len as usize);
                } else {
                    self.write_cache
                        .invalidate(backend.backend_id, request.lba, sectors);
                }
                reply(RegStatus::Ok, len)
            }
            Err(CallError::TimedOut) => {
                self.set_slot(
                    slot,
                    StagingSlot::Quarantined {
                        request_id: id,
                        epoch: backend_epoch,
                        send_cap: backend.backend_send_cap,
                        seq: self.last_seq,
                    },
                );
                self.counters.timeouts += 1;
                os.note(Event::TimedOut {
                    request_id: id,
                    slot,
                });
                reply(RegStatus::TimedOut, 0)
            }
            Err(CallError::QueueFull) => {
                self.set_slot(slot, StagingSlot::Free);
                self.counters.queue_full += 1;
                os.note(Event::QueueFull { request_id: id });
                reply(RegStatus::QueueFull, 0)
            }
            Err(CallError::SendFailed | CallError::Recv) => {
                self.set_slot(slot, StagingSlot::Free);
                reply(RegStatus::Io, 0)
            }
        }
    }

    /// NEGATIVE CONTROL `nc-cache-echo`: registered writes are absorbed by the cache and never
    /// reach the device; registered reads of cached sectors are answered from the cache. A
    /// witness that checked writes only through blkcache would pass this.
    #[cfg(feature = "storage-transport-nc-cache-echo")]
    fn nc_cache_echo<O: CacheOs>(
        &mut self,
        os: &mut O,
        backend: BackendRecord,
        read: bool,
        request: &RegIoRequest,
        client: usize,
        _len: u64,
    ) -> Option<RegStatus> {
        let sectors = u64::from(request.sectors);
        if read {
            if (0..sectors).any(|i| {
                self.write_cache
                    .read_sector(backend.backend_id, request.lba + i)
                    .is_none()
            }) {
                return None;
            }
            for i in 0..sectors {
                let data = self
                    .write_cache
                    .read_sector(backend.backend_id, request.lba + i)?;
                os.write_bytes(client + i as usize * 512, &data);
            }
            return Some(RegStatus::Ok);
        }
        let mut buf = [0u8; 512];
        for i in 0..sectors {
            os.read_bytes(client + i as usize * 512, &mut buf);
            self.write_cache
                .absorb(backend.backend_id, request.lba + i, &buf);
        }
        Some(RegStatus::Ok)
    }

    fn set_slot(&mut self, slot: usize, state: StagingSlot) {
        if let Some(staging) = self.staging.as_mut() {
            staging.slots[slot] = state;
        }
    }

    fn free_slot<O: CacheOs>(&mut self, os: &mut O) -> Option<usize> {
        let find = |s: &Option<Staging>| {
            s.and_then(|s| s.slots.iter().position(|x| *x == StagingSlot::Free))
        };
        if let Some(slot) = find(&self.staging) {
            return Some(slot);
        }
        self.drain(os);
        find(&self.staging)
    }

    // ── inline paths (forwarded, correlated) ──────────────────────────────────────────────

    pub fn get_info<O: CacheOs>(&mut self, os: &mut O, client_request_id: u32) -> BlkGetInfoReply {
        let not_ready = BlkGetInfoReply {
            status: BlkStatus::NotReady,
            request_id: client_request_id,
            logical_block_size: 512,
            epoch_lo: self.epoch as u32,
            total_blocks: 0,
            feature_flags: 0,
        };
        let Some(backend) = self
            .find_backend(1)
            .or_else(|| self.backends.iter().copied().find(|r| r.registered))
        else {
            return not_ready;
        };
        let id = self.alloc_request_id();
        let req = BlkGetInfoRequest {
            device_id: 0,
            request_id: id,
            _reserved0: 0,
        };
        match self.call(
            os,
            backend.backend_send_cap,
            BLK_OP_GET_INFO,
            &req.encode(),
            |b| BlkGetInfoReply::decode(b).is_some_and(|r| r.request_id == id),
        ) {
            Ok(raw) => match BlkGetInfoReply::decode(raw.as_slice()) {
                Some(mut r) => {
                    r.request_id = client_request_id;
                    r.epoch_lo = self.epoch as u32;
                    r
                }
                None => not_ready,
            },
            Err(_) => BlkGetInfoReply {
                status: BlkStatus::DeviceUnavailable,
                ..not_ready
            },
        }
    }

    pub fn inline_read<O: CacheOs>(
        &mut self,
        os: &mut O,
        request: &BlkReadRequest,
    ) -> BlkReadReply {
        let Some(backend) = self.find_backend(request.device_id) else {
            return BlkReadReply::status_only(request, BlkStatus::DeviceUnavailable);
        };
        if request.lba >= backend.block_count {
            return BlkReadReply::status_only(request, BlkStatus::InvalidRequest);
        }
        let id = self.alloc_request_id();
        let forward = BlkReadRequest {
            request_id: id,
            ..*request
        };
        let Ok(payload) = forward.encode() else {
            return BlkReadReply::status_only(request, BlkStatus::InvalidRequest);
        };
        match self.call(os, backend.backend_send_cap, BLK_OP_READ, &payload, |b| {
            BlkReadReply::decode(b).is_some_and(|r| r.request_id == id)
        }) {
            Ok(raw) => match BlkReadReply::decode(raw.as_slice()) {
                Some(mut r) if r.lba == request.lba && r.sector_offset == request.sector_offset => {
                    r.request_id = request.request_id;
                    r
                }
                _ => BlkReadReply::status_only(request, BlkStatus::IOError),
            },
            Err(_) => BlkReadReply::status_only(request, BlkStatus::IOError),
        }
    }

    pub fn inline_write<O: CacheOs>(
        &mut self,
        os: &mut O,
        request: &BlkWriteRequest,
    ) -> BlkWriteReply {
        let Some(backend) = self.find_backend(request.device_id) else {
            return block_reply(request, BlkStatus::DeviceUnavailable, 0, false);
        };
        let mut cache = core::mem::take(&mut self.write_cache);
        let mut reply = cache.write(backend, request, |chunk| {
            self.forward_write_chunk(os, backend, chunk)
        });
        self.write_cache = cache;
        reply.epoch = self.epoch;
        reply
    }

    fn forward_write_chunk<O: CacheOs>(
        &mut self,
        os: &mut O,
        backend: BackendRecord,
        chunk: &BlkWriteRequest,
    ) -> BlkWriteReply {
        use yarm_ipc_abi::block_abi::BLK_WRITE_F_FIRST;
        // One backend id for all chunks of one sector transaction (the block service assembles
        // by id), a fresh one for every transaction.
        let id = match self.inline_write {
            Some((client, lba, id))
                if chunk.flags & BLK_WRITE_F_FIRST == 0
                    && client == chunk.request_id
                    && lba == chunk.lba =>
            {
                id
            }
            _ => {
                let id = self.alloc_request_id();
                self.inline_write = Some((chunk.request_id, chunk.lba, id));
                id
            }
        };
        let forward = BlkWriteRequest {
            request_id: id,
            ..*chunk
        };
        let failed = block_reply(chunk, BlkStatus::IOError, 0, false);
        let Ok(payload) = forward.encode() else {
            return failed;
        };
        let lba = chunk.lba;
        match self.call(os, backend.backend_send_cap, BLK_OP_WRITE, &payload, |b| {
            BlkWriteReply::decode(b).is_some_and(|r| r.request_id == id && r.lba == lba)
        }) {
            Ok(raw) => match BlkWriteReply::decode(raw.as_slice()) {
                Some(mut r) => {
                    r.request_id = chunk.request_id;
                    r
                }
                None => failed,
            },
            Err(_) => {
                self.inline_write = None;
                failed
            }
        }
    }

    /// Learn a backend's geometry from its own GET_INFO (the registration's `block_count` is the
    /// registrar's claim; the range checks use the device's).
    pub fn refresh_geometry<O: CacheOs>(&mut self, os: &mut O, backend_id: u64) -> Option<u64> {
        let backend = self.find_backend(backend_id)?;
        let id = self.alloc_request_id();
        let req = BlkGetInfoRequest {
            device_id: 0,
            request_id: id,
            _reserved0: 0,
        };
        let raw = self
            .call(
                os,
                backend.backend_send_cap,
                BLK_OP_GET_INFO,
                &req.encode(),
                |b| BlkGetInfoReply::decode(b).is_some_and(|r| r.request_id == id),
            )
            .ok()?;
        let info = BlkGetInfoReply::decode(raw.as_slice())?;
        if info.status != BlkStatus::Success || info.logical_block_size != 512 {
            return None;
        }
        let rec = self.backend_mut(backend_id)?;
        rec.block_count = info.total_blocks;
        Some(info.total_blocks)
    }

    /// The post-registration probe of a backend (QUERY_STATE), correlated like the rest.
    pub fn probe_query_state<O: CacheOs>(
        &mut self,
        os: &mut O,
        backend_id: u64,
    ) -> Option<BlkBackendResponse> {
        let backend = self.find_backend(backend_id)?;
        let id = self.alloc_request_id();
        let req = BlkBackendQueryRequest {
            req_id: id,
            flags: 0,
            device_id: backend_id,
        };
        let raw = self
            .call(
                os,
                backend.backend_send_cap,
                BLK_BACKEND_OP_QUERY_STATE,
                &req.encode(),
                |b| BlkBackendResponse::decode(b).is_some_and(|r| r.req_id == id),
            )
            .ok()?;
        BlkBackendResponse::decode(raw.as_slice())
    }
}

fn call_status(e: CallError) -> RegStatus {
    match e {
        CallError::QueueFull => RegStatus::QueueFull,
        CallError::TimedOut => RegStatus::TimedOut,
        CallError::SendFailed | CallError::Recv => RegStatus::Io,
    }
}

const _: () = assert!(BLK_SECTOR_SIZE as u64 * 8 == STAGING_SLOT_BYTES);
