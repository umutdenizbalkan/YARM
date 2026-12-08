// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VFS-SESSION1 — ramfs's delegated file sessions (`yarm_ipc_abi::file_session_abi`).
//!
//! VFS opens a session for an owner it authenticated (`SESSION_OPEN`, accepted only from the
//! thread group the administrator named with `TRUST_VFS`); the owner then reads and writes the
//! open file directly on ramfs's service endpoint. Every direct request is authenticated on its
//! own: the kernel names its sender (NR 21 op 0 on the request's reply capability) and the
//! request is served only if that is the session's owner, the session id names a live slot of the
//! same generation, and the session holds the right.
//!
//! # Lifetime
//!
//! * A session is a ramfs open-file handle (the OFD: one cursor, shared by every thread of the
//!   owner) plus `(owner, rights, generation)`. VFS keeps a descriptor for it whose backend handle
//!   is [`session_handle`]; VFS's CLOSE of that descriptor — the client's close, the rollback of
//!   an OPEN whose reply could not be delivered, or VFS's reclaim of a dead owner's descriptors —
//!   reaches ramfs as an ordinary `VFS_OP_CLOSE` of that handle and ends the session.
//! * Ending a session advances its slot's generation, so every later request naming the old
//!   `(id, generation)` is `STALE`, including one from the same owner, and a reused slot never
//!   honours an old name.
//! * An owner that exits is a new incarnation if its thread group is ever reused: its requests
//!   stop matching at once. Its slots are reclaimed by VFS's descriptor reclaim and, independently,
//!   by [`DirectServer::sweep_dead`] (NR 21 op 1) when the table is full — so a session whose
//!   traffic never passes VFS is still reclaimed.
//! * Registered windows are `common::regio` registrations of the session's owner; a request
//!   must name both a live session and a live registration of the same owner. ramfs is
//!   single-threaded and serves a request to completion, so a window is never in use while a
//!   close, an unregister or another request of the same owner runs (exclusive access), and its
//!   own mapping of the window keeps the pages valid even if the owner unmaps or releases its
//!   side mid-flight (the kernel's capability check then retires the registration).

#[path = "session_ring.rs"]
mod ring;
pub use ring::{MAX_RINGS, Pass, RING_BATCH, RingCounters, RingOs, RingTable};

use super::tree::{RamFsBackend, RamFsError};
use crate::common::regio::{Owner, RegOs, RegTable};
use yarm_ipc_abi::file_session_abi::{
    DIRECT_F_EXPLICIT_OFFSET, DIRECT_INLINE_READ_MAX, DIRECT_INLINE_WRITE_MAX,
    DIRECT_IO_HEADER_BYTES, DIRECT_OP_READ, DIRECT_OP_READ_REG, DIRECT_OP_REG_BEGIN,
    DIRECT_OP_REG_COMMIT, DIRECT_OP_REG_UNREGISTER, DIRECT_OP_WRITE, DIRECT_OP_WRITE_REG,
    DIRECT_STATUS_NO_RIGHT, DIRECT_STATUS_NOT_OWNER, DIRECT_STATUS_REG, DIRECT_STATUS_STALE,
    DirectIo, DirectRegIo, SESSION_RIGHT_READ, SESSION_RIGHT_WRITE, SessionGrant,
    SessionOpenRequest, SessionRef, VFS_BACKEND_OP_SESSION_OPEN, VFS_BACKEND_OP_TRUST_VFS,
    session_of_handle,
};
use yarm_ipc_abi::regio_abi::{
    REG_DIR_READ_INTO, REG_DIR_WRITE_FROM, RegBeginReply, RegBeginRequest, RegCommitRequest,
    RegReply, RegStatus, RegUnregisterRequest,
};
use yarm_ipc_abi::vfs_abi::{
    VFS_OP_CLOSE, VFS_STATUS_ERR_BAD_FD, VFS_STATUS_ERR_CODEC, VFS_STATUS_ERR_INVALID_PATH,
    VFS_STATUS_ERR_NO_FD, VFS_STATUS_ERR_PERMISSION, VfsCompletion,
};
use yarm_user_rt::ipc::Message;

pub const MAX_SESSIONS: usize = 16;
/// VFS-RING1: 16 (was 4) — a client with a queue pair registers its control area and enough
/// windows to keep a useful depth of byte ranges in flight.
pub const MAX_WINDOWS: usize = 16;
/// Where ramfs maps registered windows (`MAX_WINDOWS` strides of `regio::REG_WINDOW_STRIDE`).
pub const SESSION_WINDOW_BASE: usize = 0x3600_0000;
/// The kernel and memory operations the session server needs. Production: [`SyscallDirectOs`].
pub trait DirectOs: RegOs + RingOs {
    /// The authenticated sender of the request `reply_cap` came with (NR 21 op 0).
    fn caller(&mut self, reply_cap: u64) -> Option<Owner>;
    /// The bytes of a resolved window range.
    fn window(&mut self, addr: usize, len: usize) -> &mut [u8];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Live {
    owner: Owner,
    handle: u64,
    rights: u32,
}

#[derive(Debug, Clone, Copy)]
struct Slot {
    generation: u32,
    live: Option<Live>,
}

/// What the server did, for the witness (`DirectCounters` in its reports).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DirectCounters {
    pub opened: u64,
    pub closed: u64,
    pub swept: u64,
    pub inline_reads: u64,
    pub inline_writes: u64,
    pub reg_reads: u64,
    pub reg_writes: u64,
    /// Bytes ramfs copied from the file into a reply frame (inline READ).
    pub inline_bytes_out: u64,
    /// Bytes ramfs copied from a request frame into the file (inline WRITE).
    pub inline_bytes_in: u64,
    /// Bytes ramfs copied between the file and a registered window (one copy each way).
    pub window_bytes: u64,
    pub refused_stale: u64,
    pub refused_owner: u64,
    pub refused_right: u64,
    pub refused_reg: u64,
    pub refused_vfs: u64,
    /// Registered windows released because their owner's last session ended.
    pub released_windows: u64,
}

pub struct DirectServer {
    /// A read-only mount's backend grants no WRITE right.
    pub readonly: bool,
    slots: [Slot; MAX_SESSIONS],
    vfs_tgid: Option<u64>,
    epoch: u64,
    pub windows: RegTable<MAX_WINDOWS>,
    pub counters: DirectCounters,
    /// VFS-RING1: queue pairs bound to sessions (`session_ring.rs`).
    pub rings: RingTable,
}

fn reply(payload: &[u8]) -> Option<Message> {
    Message::with_header(0, 0, 0, None, payload).ok()
}

fn completion(op: u16, status: u32, value: u64, fd: u64, data: &[u8]) -> Option<Message> {
    let c = if status == 0 {
        VfsCompletion::ok(op, value, fd)
    } else {
        VfsCompletion::err(op, status, fd)
    };
    let (b, n) = c.encode(data)?;
    reply(&b[..n])
}

fn status_of(e: RamFsError) -> u32 {
    match e {
        RamFsError::NotFound | RamFsError::InvalidPath => VFS_STATUS_ERR_INVALID_PATH,
        RamFsError::BadFd => VFS_STATUS_ERR_BAD_FD,
        _ => VFS_STATUS_ERR_PERMISSION,
    }
}

/// The first generation of every slot of an instance started at `epoch`: derived from the epoch
/// (never 0, below the handle's tag bit), so a replacement instance does not start where its
/// predecessor's names began. Names cannot cross instances anyway (each instance has its own
/// endpoint); this keeps them distinct in VFS's descriptor table and in the witness's evidence.
pub const fn first_generation(epoch: u64) -> u32 {
    let g = ((epoch ^ (epoch >> 31)) as u32) & 0x7FFF_FFFF;
    if g == 0 { 1 } else { g }
}

impl DirectServer {
    pub const fn new(epoch: u64) -> Self {
        Self {
            readonly: false,
            slots: [Slot {
                generation: first_generation(epoch),
                live: None,
            }; MAX_SESSIONS],
            vfs_tgid: None,
            epoch,
            windows: RegTable::new(SESSION_WINDOW_BASE, epoch),
            rings: RingTable::new(),
            counters: DirectCounters {
                opened: 0,
                closed: 0,
                swept: 0,
                inline_reads: 0,
                inline_writes: 0,
                reg_reads: 0,
                reg_writes: 0,
                inline_bytes_out: 0,
                inline_bytes_in: 0,
                window_bytes: 0,
                refused_stale: 0,
                refused_owner: 0,
                refused_right: 0,
                refused_reg: 0,
                refused_vfs: 0,
                released_windows: 0,
            },
        }
    }

    /// Hosted tests: windows mapped from `window_base` (real memory) instead of the fixed range.
    #[cfg(test)]
    pub(crate) fn new_at(epoch: u64, window_base: usize) -> Self {
        let mut s = Self::new(epoch);
        s.windows = RegTable::new(window_base, epoch);
        s
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn live_sessions(&self) -> usize {
        self.slots.iter().filter(|s| s.live.is_some()).count()
    }

    /// End slot `i`'s session; when it was its owner's last, the owner's registered windows go
    /// too (`released_windows` counts them).
    fn end_with<O: DirectOs>(&mut self, os: &mut O, backend: &mut RamFsBackend, i: usize) {
        let owner = self.slots[i].live.map(|l| l.owner);
        // VFS-RING1: the session's ring goes first (its control area is one of the owner's
        // registrations, released below with the rest).
        self.rings_end_session(
            os,
            SessionRef {
                id: i as u32 + 1,
                generation: self.slots[i].generation,
            },
        );
        self.end(backend, i);
        if let Some(owner) = owner
            && !self
                .slots
                .iter()
                .any(|s| s.live.is_some_and(|l| l.owner == owner))
        {
            self.counters.released_windows += self.windows.release_owner(os, owner) as u64;
        }
    }

    fn end(&mut self, backend: &mut RamFsBackend, i: usize) {
        if let Some(l) = self.slots[i].live.take() {
            let _ = backend.close_fd(l.handle);
        }
        // Generations stay below 2^31 (the handle's tag bit) and never 0.
        let g = self.slots[i].generation.wrapping_add(1) & 0x7FFF_FFFF;
        self.slots[i].generation = g.max(1);
    }

    /// Open a session for `owner` (VFS authenticated it).
    pub fn open<O: DirectOs>(
        &mut self,
        os: &mut O,
        backend: &mut RamFsBackend,
        owner: Owner,
        rights: u32,
        path: &[u8],
    ) -> Result<(SessionRef, u64), u32> {
        if rights == 0
            || rights as u64 & !(SESSION_RIGHT_READ | SESSION_RIGHT_WRITE) != 0
            || (self.readonly && rights as u64 & SESSION_RIGHT_WRITE != 0)
        {
            return Err(VFS_STATUS_ERR_PERMISSION);
        }
        if !self.slots.iter().any(|s| s.live.is_none()) {
            self.sweep_dead(os, backend);
        }
        let i = self
            .slots
            .iter()
            .position(|s| s.live.is_none())
            .ok_or(VFS_STATUS_ERR_NO_FD)?;
        let handle = backend.open_path(path).map_err(status_of)?;
        let len = backend.handle_position(handle).map(|(_, l)| l).unwrap_or(0);
        self.slots[i].live = Some(Live {
            owner,
            handle,
            rights,
        });
        self.counters.opened += 1;
        Ok((
            SessionRef {
                id: i as u32 + 1,
                generation: self.slots[i].generation,
            },
            len as u64,
        ))
    }

    fn index(&self, s: SessionRef) -> Result<usize, u32> {
        let i = (s.id as usize)
            .checked_sub(1)
            .filter(|&i| i < MAX_SESSIONS)
            .ok_or(DIRECT_STATUS_STALE)?;
        if self.slots[i].generation != s.generation || self.slots[i].live.is_none() {
            return Err(DIRECT_STATUS_STALE);
        }
        Ok(i)
    }

    /// End session `s` (VFS's close). A stale name ends nothing.
    pub fn close<O: DirectOs>(
        &mut self,
        os: &mut O,
        backend: &mut RamFsBackend,
        s: SessionRef,
    ) -> Result<(), u32> {
        let i = self.index(s)?;
        self.end_with(os, backend, i);
        self.counters.closed += 1;
        Ok(())
    }

    /// May `caller` use session `s` for `right`? Returns the session's handle.
    pub fn authorize(
        &mut self,
        s: SessionRef,
        caller: Option<Owner>,
        right: u32,
    ) -> Result<u64, u32> {
        let i = match self.index(s) {
            Ok(i) => i,
            Err(e) => {
                self.counters.refused_stale += 1;
                return Err(e);
            }
        };
        let live = self.slots[i].live.expect("index() checked it");
        if caller != Some(live.owner) {
            self.counters.refused_owner += 1;
            return Err(DIRECT_STATUS_NOT_OWNER);
        }
        if live.rights & right != right {
            self.counters.refused_right += 1;
            return Err(DIRECT_STATUS_NO_RIGHT);
        }
        Ok(live.handle)
    }

    /// End every session whose owner has no live thread left.
    pub fn sweep_dead<O: DirectOs>(&mut self, os: &mut O, backend: &mut RamFsBackend) -> u32 {
        let mut n = 0;
        for i in 0..MAX_SESSIONS {
            if let Some(l) = self.slots[i].live
                && !os.alive(l.owner)
            {
                self.end_with(os, backend, i);
                n += 1;
            }
        }
        self.counters.swept += n as u64;
        n
    }

    fn is_vfs(&self, caller: Option<Owner>) -> bool {
        matches!((self.vfs_tgid, caller), (Some(v), Some(c)) if v == c.tgid)
    }

    /// Serve one message if it is a session message; `None` otherwise (the caller serves it).
    pub fn handle<O: DirectOs>(
        &mut self,
        os: &mut O,
        backend: &mut RamFsBackend,
        msg: &Message,
        reply_cap: u64,
    ) -> Option<Message> {
        let p = msg.as_slice();
        match msg.opcode {
            VFS_BACKEND_OP_TRUST_VFS => {
                // Only the administrator (init, thread group 1) names VFS, and only once.
                let caller = os.caller(reply_cap);
                let ok =
                    caller.is_some_and(|c| c.tgid == 1) && self.vfs_tgid.is_none() && p.len() >= 8;
                if ok {
                    let mut w = [0u8; 8];
                    w.copy_from_slice(&p[..8]);
                    self.vfs_tgid = Some(u64::from_le_bytes(w));
                }
                completion(
                    msg.opcode,
                    if ok { 0 } else { VFS_STATUS_ERR_PERMISSION },
                    0,
                    0,
                    &[],
                )
            }
            VFS_BACKEND_OP_SESSION_OPEN => {
                let caller = os.caller(reply_cap);
                if !self.is_vfs(caller) {
                    self.counters.refused_vfs += 1;
                    return completion(msg.opcode, VFS_STATUS_ERR_PERMISSION, 0, 0, &[]);
                }
                let Some(r) = SessionOpenRequest::decode(p) else {
                    return completion(msg.opcode, VFS_STATUS_ERR_CODEC, 0, 0, &[]);
                };
                let owner = Owner {
                    tgid: r.owner_tgid,
                    incarnation: r.owner_incarnation,
                };
                match self.open(os, backend, owner, r.rights, r.path) {
                    Ok((s, len)) => {
                        let g = SessionGrant {
                            session: s,
                            epoch: self.epoch,
                            instance: 0,
                        };
                        completion(msg.opcode, 0, len, 0, &g.encode())
                    }
                    Err(st) => completion(msg.opcode, st, 0, 0, &[]),
                }
            }
            // VFS's close of a session descriptor (its handle carries the tag).
            VFS_OP_CLOSE => {
                let args = yarm_ipc_abi::vfs_abi::ReadWriteArgs::decode(p).ok()?;
                let s = session_of_handle(args.fd)?;
                let caller = os.caller(reply_cap);
                if !self.is_vfs(caller) {
                    self.counters.refused_vfs += 1;
                    return completion(VFS_OP_CLOSE, VFS_STATUS_ERR_PERMISSION, 0, args.fd, &[]);
                }
                let st = match self.close(os, backend, s) {
                    Ok(()) => 0,
                    Err(_) => VFS_STATUS_ERR_BAD_FD,
                };
                completion(VFS_OP_CLOSE, st, 0, args.fd, &[])
            }
            DIRECT_OP_READ | DIRECT_OP_WRITE => Some(self.inline_io(os, backend, msg, reply_cap)),
            DIRECT_OP_READ_REG | DIRECT_OP_WRITE_REG => {
                Some(self.reg_io(os, backend, msg, reply_cap))
            }
            DIRECT_OP_REG_BEGIN | DIRECT_OP_REG_COMMIT | DIRECT_OP_REG_UNREGISTER => {
                Some(self.registration(os, msg, reply_cap))
            }
            yarm_ipc_abi::ring_abi::RING_OP_CREATE => Some(self.ring_create(os, msg, reply_cap)),
            yarm_ipc_abi::ring_abi::RING_OP_DESTROY => Some(self.ring_destroy(os, msg, reply_cap)),
            _ => None,
        }
    }

    fn inline_io<O: DirectOs>(
        &mut self,
        os: &mut O,
        backend: &mut RamFsBackend,
        msg: &Message,
        reply_cap: u64,
    ) -> Message {
        let op = msg.opcode;
        let p = msg.as_slice();
        let fail = |st: u32, fd: u64| completion(op, st, 0, fd, &[]).expect("a completion fits");
        let Some(io) = DirectIo::decode(p) else {
            return fail(VFS_STATUS_ERR_CODEC, 0);
        };
        let fd = io.session.id as u64;
        let write = op == DIRECT_OP_WRITE;
        let data = &p[DIRECT_IO_HEADER_BYTES..];
        let len = io.len as usize;
        if (!write && len > DIRECT_INLINE_READ_MAX)
            || (write && (len > DIRECT_INLINE_WRITE_MAX || data.len() != len))
        {
            return fail(VFS_STATUS_ERR_CODEC, fd);
        }
        let caller = os.caller(reply_cap);
        let right = if write {
            SESSION_RIGHT_WRITE
        } else {
            SESSION_RIGHT_READ
        } as u32;
        let handle = match self.authorize(io.session, caller, right) {
            Ok(h) => h,
            Err(st) => return fail(st, fd),
        };
        let explicit = io.flags & DIRECT_F_EXPLICIT_OFFSET != 0;
        let at = if explicit {
            io.offset as usize
        } else {
            backend.handle_position(handle).map(|(c, _)| c).unwrap_or(0)
        };
        let mut buf = [0u8; DIRECT_INLINE_READ_MAX];
        let r = if write {
            backend.write_at(handle, at, data)
        } else {
            backend.read_at(handle, at, &mut buf[..len])
        };
        let n = match r {
            Ok(n) => n,
            Err(e) => return fail(status_of(e), fd),
        };
        if !explicit {
            let _ = backend.set_handle_position(handle, at + n);
        }
        // The `vfs-session-nc-wrong-bytes` control: every inline READ's first byte is corrupted.
        if cfg!(feature = "vfs-session-nc-wrong-bytes") && !write && n > 0 {
            buf[0] ^= 0xFF;
        }
        if write {
            self.counters.inline_writes += 1;
            self.counters.inline_bytes_in += n as u64;
            completion(op, 0, n as u64, fd, &[]).expect("a completion fits")
        } else {
            self.counters.inline_reads += 1;
            self.counters.inline_bytes_out += n as u64;
            completion(op, 0, n as u64, fd, &buf[..n]).expect("a completion fits")
        }
    }

    fn reg_io<O: DirectOs>(
        &mut self,
        os: &mut O,
        backend: &mut RamFsBackend,
        msg: &Message,
        reply_cap: u64,
    ) -> Message {
        let op = msg.opcode;
        let Some(io) = DirectRegIo::decode(msg.as_slice()) else {
            return completion(op, VFS_STATUS_ERR_CODEC, 0, 0, &[]).expect("fits");
        };
        let fail = |st: u32, v: u64| {
            if st == DIRECT_STATUS_REG {
                // A registration refusal: the `RegStatus` is the value.
                let (b, n) = VfsCompletion {
                    op,
                    status: st,
                    value: v,
                    fd: io.request_id,
                }
                .encode(&[])
                .expect("fits");
                reply(&b[..n]).expect("fits")
            } else {
                completion(op, st, 0, io.request_id, &[]).expect("fits")
            }
        };
        let write = op == DIRECT_OP_WRITE_REG;
        let (need, right) = if write {
            (REG_DIR_WRITE_FROM, SESSION_RIGHT_WRITE as u32)
        } else {
            (REG_DIR_READ_INTO, SESSION_RIGHT_READ as u32)
        };
        if io.direction != need {
            self.counters.refused_reg += 1;
            return fail(DIRECT_STATUS_REG, RegStatus::WrongDirection as u64);
        }
        let caller = os.caller(reply_cap);
        let handle = match self.authorize(io.session, caller, right) {
            Ok(h) => h,
            Err(st) => return fail(st, 0),
        };
        // VFS-RING1: a ring's control area is not a data window.
        if self.rings.is_control(io.reg_id, io.reg_generation) {
            self.counters.refused_reg += 1;
            return fail(DIRECT_STATUS_REG, RegStatus::Busy as u64);
        }
        let resolved = match self.windows.resolve(
            os,
            caller,
            io.reg_id,
            io.reg_generation,
            need,
            io.buf_offset as u64,
            io.len as u64,
        ) {
            Ok(r) => r,
            Err(st) => {
                self.counters.refused_reg += 1;
                return fail(DIRECT_STATUS_REG, st as u64);
            }
        };
        let explicit = io.flags & DIRECT_F_EXPLICIT_OFFSET != 0;
        let at = if explicit {
            io.file_offset as usize
        } else {
            backend.handle_position(handle).map(|(c, _)| c).unwrap_or(0)
        };
        let window = os.window(resolved.addr, resolved.len);
        let r = if write {
            backend.write_at(handle, at, window)
        } else {
            backend.read_at(handle, at, window)
        };
        let n = match r {
            Ok(n) => n,
            Err(e) => return fail(status_of(e), 0),
        };
        if !explicit {
            let _ = backend.set_handle_position(handle, at + n);
        }
        self.counters.window_bytes += n as u64;
        if write {
            self.counters.reg_writes += 1;
        } else {
            self.counters.reg_reads += 1;
        }
        completion(op, 0, n as u64, io.request_id, &[]).expect("fits")
    }

    fn registration<O: DirectOs>(&mut self, os: &mut O, msg: &Message, reply_cap: u64) -> Message {
        let p = msg.as_slice();
        let epoch = self.epoch;
        // Only a process that owns a live session may register a window here.
        let caller = os.caller(reply_cap).filter(|c| {
            self.slots
                .iter()
                .any(|s| s.live.is_some_and(|l| l.owner == *c))
        });
        let rr = |request_id: u32, st: RegStatus, reg_id: u32, generation: u32, bytes: u64| {
            reply(
                &RegReply {
                    request_id,
                    status: st as u32,
                    reg_id,
                    generation,
                    bytes,
                    epoch,
                }
                .encode(),
            )
            .expect("fits")
        };
        match msg.opcode {
            DIRECT_OP_REG_BEGIN => {
                let Some(r) = RegBeginRequest::decode(p) else {
                    return rr(0, RegStatus::BadRequest, 0, 0, 0);
                };
                let (status, ticket) = match caller {
                    None => (RegStatus::Auth, 0),
                    Some(owner) => match self.windows.begin(owner, r.direction, r.len) {
                        Ok(t) => (RegStatus::Ok, t),
                        Err(st) => (st, 0),
                    },
                };
                reply(
                    &RegBeginReply {
                        request_id: r.request_id,
                        status: status as u32,
                        ticket,
                    }
                    .encode(),
                )
                .expect("fits")
            }
            DIRECT_OP_REG_COMMIT => {
                let Some(r) = RegCommitRequest::decode(p) else {
                    return rr(0, RegStatus::BadRequest, 0, 0, 0);
                };
                let Some(owner) = caller else {
                    return rr(r.request_id, RegStatus::Auth, 0, 0, 0);
                };
                match self.windows.commit(os, owner, r.ticket) {
                    Ok((id, g, len)) => rr(r.request_id, RegStatus::Ok, id, g, len),
                    Err(st) => rr(r.request_id, st, 0, 0, 0),
                }
            }
            _ => {
                let Some(r) = RegUnregisterRequest::decode(p) else {
                    return rr(0, RegStatus::BadRequest, 0, 0, 0);
                };
                let st = match os.caller(reply_cap) {
                    None => RegStatus::Auth,
                    // VFS-RING1: a live ring's control area stays registered until the ring ends.
                    Some(_) if self.rings.is_control(r.reg_id, r.generation) => RegStatus::Busy,
                    Some(owner) => match self.windows.unregister(os, owner, r.reg_id, r.generation)
                    {
                        Ok(()) => RegStatus::Ok,
                        Err(st) => st,
                    },
                };
                rr(r.request_id, st, r.reg_id, 0, 0)
            }
        }
    }
}

/// The production [`DirectOs`]: NR 21 and the admin endpoint's region receive.
pub struct SyscallDirectOs {
    pub reg: crate::common::regio::SyscallRegOs,
}

impl RegOs for SyscallDirectOs {
    fn probe_region(
        &mut self,
        window: usize,
        window_len: usize,
        write: bool,
    ) -> Result<Option<crate::common::regio::Probe>, ()> {
        self.reg.probe_region(window, window_len, write)
    }
    fn read_ticket(&mut self, window: usize) -> u64 {
        self.reg.read_ticket(window)
    }
    fn release_region(&mut self, cap: u64) {
        self.reg.release_region(cap)
    }
    fn cap_live(&mut self, cap: u64) -> bool {
        self.reg.cap_live(cap)
    }
    fn alive(&mut self, owner: Owner) -> bool {
        self.reg.alive(owner)
    }
}

impl RingOs for SyscallDirectOs {
    fn ring_load(&mut self, addr: usize) -> u32 {
        // SAFETY: `addr` is a 4-byte-aligned word of a ring control area this server mapped for a
        // bound, live registration (checked before every pass); the client writes it concurrently,
        // which is why every access is atomic.
        unsafe { &*(addr as *const core::sync::atomic::AtomicU32) }
            .load(core::sync::atomic::Ordering::Acquire)
    }
    fn ring_store(&mut self, addr: usize, v: u32) {
        // SAFETY: as `ring_load`.
        unsafe { &*(addr as *const core::sync::atomic::AtomicU32) }
            .store(v, core::sync::atomic::Ordering::Release)
    }
    fn ring_swap(&mut self, addr: usize, v: u32) -> u32 {
        // SAFETY: as `ring_load`.
        unsafe { &*(addr as *const core::sync::atomic::AtomicU32) }
            .swap(v, core::sync::atomic::Ordering::AcqRel)
    }
    fn ring_fence(&mut self) {
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    }
    fn ring_read(&mut self, addr: usize, out: &mut [u8]) {
        for (i, b) in out.iter_mut().enumerate() {
            // SAFETY: inside the mapped control area; volatile because the client may write it.
            *b = unsafe { core::ptr::read_volatile((addr + i) as *const u8) };
        }
    }
    fn ring_write(&mut self, addr: usize, data: &[u8]) {
        for (i, b) in data.iter().enumerate() {
            // SAFETY: as `ring_read`.
            unsafe { core::ptr::write_volatile((addr + i) as *mut u8, *b) };
        }
    }
    fn ring_wake(&mut self, addr: usize) {
        let _ = yarm_user_rt::syscall::futex_wake(
            addr as *const u32,
            u32::MAX,
            yarm_user_rt::syscall::FutexScope::Shared,
        );
    }
    fn ring_race_wait(&mut self, addr: usize, value: u32) -> bool {
        // Witness only: the client answers within milliseconds; give up after 2 s (x8 verbose).
        let scale = if cfg!(feature = "console-quiet") {
            1
        } else {
            8
        };
        let start = now_ns();
        while self.ring_load(addr) != value {
            if now_ns().saturating_sub(start) > 2_000_000_000 * scale {
                return false;
            }
            let _ = yarm_user_rt::syscall::yield_now();
        }
        self.ring_store(addr, 0);
        true
    }
}

fn now_ns() -> u64 {
    yarm_user_rt::syscall::clock_gettime(yarm_user_rt::syscall::CLOCK_MONOTONIC)
        .ok()
        .and_then(|t| t.as_ns())
        .unwrap_or(0)
}

impl DirectOs for SyscallDirectOs {
    fn caller(&mut self, reply_cap: u64) -> Option<Owner> {
        yarm_user_rt::syscall::ipc_caller_session(reply_cap)
            .ok()
            .map(|(tgid, incarnation, _)| Owner { tgid, incarnation })
    }
    fn window(&mut self, addr: usize, len: usize) -> &mut [u8] {
        // SAFETY: `addr..addr + len` was resolved by the registration table inside a window this
        // server mapped for a bound, live registration, and nothing else aliases it while the
        // single-threaded server handles this request.
        unsafe { core::slice::from_raw_parts_mut(addr as *mut u8, len) }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::common::regio::Probe;
    use std::collections::BTreeMap;
    use std::vec::Vec;
    use yarm_ipc_abi::file_session_abi::session_handle;

    const VFS: Owner = Owner {
        tgid: 10002,
        incarnation: 1,
    };
    const C: Owner = Owner {
        tgid: 10012,
        incarnation: 1,
    };
    const D: Owner = Owner {
        tgid: 10013,
        incarnation: 1,
    };

    /// Reply capabilities stand for their sender: the fake maps each to an owner.
    /// VFS-RING1: what the client does while the server pauses at a race point.
    type RaceAction = std::boxed::Box<dyn FnMut(&mut BTreeMap<usize, Vec<u8>>, u32)>;

    #[derive(Default)]
    struct Fake {
        callers: BTreeMap<u64, Owner>,
        dead: Vec<Owner>,
        windows: BTreeMap<usize, Vec<u8>>,
        queue: Vec<(u64, u64, u64)>,
        live_caps: Vec<u64>,
        /// VFS-RING1: futex wakes issued (word addresses).
        wakes: Vec<usize>,
        /// VFS-RING1: capability liveness checks made (NR 21 in production).
        cap_checks: usize,
        /// VFS-RING1: the client's action at a race pause (gets the windows and the point).
        race: Option<RaceAction>,
    }
    fn word_at(windows: &mut BTreeMap<usize, Vec<u8>>, addr: usize) -> &mut [u8] {
        let (base, v) = windows.range_mut(..=addr).next_back().expect("mapped");
        let off = addr - *base;
        &mut v[off..off + 4]
    }
    pub(super) fn peek(windows: &mut BTreeMap<usize, Vec<u8>>, addr: usize) -> u32 {
        let mut a = [0u8; 4];
        a.copy_from_slice(word_at(windows, addr));
        u32::from_le_bytes(a)
    }
    pub(super) fn poke(windows: &mut BTreeMap<usize, Vec<u8>>, addr: usize, v: u32) {
        word_at(windows, addr).copy_from_slice(&v.to_le_bytes());
    }
    impl RingOs for Fake {
        fn ring_load(&mut self, addr: usize) -> u32 {
            peek(&mut self.windows, addr)
        }
        fn ring_store(&mut self, addr: usize, v: u32) {
            poke(&mut self.windows, addr, v)
        }
        fn ring_swap(&mut self, addr: usize, v: u32) -> u32 {
            let old = peek(&mut self.windows, addr);
            poke(&mut self.windows, addr, v);
            old
        }
        fn ring_fence(&mut self) {}
        fn ring_read(&mut self, addr: usize, out: &mut [u8]) {
            let n = out.len();
            out.copy_from_slice(self.window(addr, n));
        }
        fn ring_write(&mut self, addr: usize, data: &[u8]) {
            self.window(addr, data.len()).copy_from_slice(data);
        }
        fn ring_wake(&mut self, addr: usize) {
            self.wakes.push(addr);
        }
        fn ring_race_wait(&mut self, addr: usize, value: u32) -> bool {
            let phase = peek(&mut self.windows, addr - 4);
            if let Some(mut f) = self.race.take() {
                f(&mut self.windows, phase);
                self.race = Some(f);
            }
            let go = peek(&mut self.windows, addr) == value;
            poke(&mut self.windows, addr, 0);
            go
        }
    }
    impl RegOs for Fake {
        fn probe_region(
            &mut self,
            window: usize,
            _l: usize,
            _w: bool,
        ) -> Result<Option<Probe>, ()> {
            let Some((cap, len, ticket)) = self.queue.pop() else {
                return Ok(None);
            };
            let mut v = std::vec![0u8; len as usize];
            v[..8].copy_from_slice(&ticket.to_le_bytes());
            self.windows.insert(window, v);
            self.live_caps.push(cap);
            Ok(Some(Probe::Region { cap, len }))
        }
        fn read_ticket(&mut self, window: usize) -> u64 {
            let mut w = [0u8; 8];
            w.copy_from_slice(&self.windows[&window][..8]);
            u64::from_le_bytes(w)
        }
        fn release_region(&mut self, cap: u64) {
            self.live_caps.retain(|c| *c != cap);
        }
        fn cap_live(&mut self, cap: u64) -> bool {
            self.cap_checks += 1;
            self.live_caps.contains(&cap)
        }
        fn alive(&mut self, owner: Owner) -> bool {
            !self.dead.contains(&owner)
        }
    }
    impl DirectOs for Fake {
        fn caller(&mut self, reply_cap: u64) -> Option<Owner> {
            self.callers.get(&reply_cap).copied()
        }
        fn window(&mut self, addr: usize, len: usize) -> &mut [u8] {
            let (base, v) = self
                .windows
                .range_mut(..=addr)
                .next_back()
                .expect("a mapped window");
            let off = addr - *base;
            &mut v[off..off + len]
        }
    }

    fn setup() -> (DirectServer, Fake, RamFsBackend) {
        let mut fs = RamFsBackend::new();
        fs.create_file(b"/ram/f").expect("file");
        let h = fs.open_path(b"/ram/f").expect("open");
        let content: Vec<u8> = (0..300u32).map(|i| (i * 7 + 1) as u8).collect();
        fs.write_bytes(h, &content).expect("seed");
        fs.close_fd(h).expect("close");
        let mut os = Fake::default();
        os.callers.insert(
            1,
            Owner {
                tgid: 1,
                incarnation: 1,
            },
        );
        os.callers.insert(2, VFS);
        os.callers.insert(3, C);
        os.callers.insert(4, D);
        let mut srv = DirectServer::new(0xE0);
        let trust = Message::with_header(
            0,
            VFS_BACKEND_OP_TRUST_VFS,
            0,
            None,
            &VFS.tgid.to_le_bytes(),
        )
        .unwrap();
        let r = srv.handle(&mut os, &mut fs, &trust, 1).expect("handled");
        assert_eq!(VfsCompletion::decode(r.as_slice()).unwrap().0.status, 0);
        (srv, os, fs)
    }

    fn open(
        srv: &mut DirectServer,
        os: &mut Fake,
        fs: &mut RamFsBackend,
        by: u64,
        owner: Owner,
        rights: u32,
    ) -> Result<SessionRef, u32> {
        let (b, n) = SessionOpenRequest {
            owner_tgid: owner.tgid,
            owner_incarnation: owner.incarnation,
            rights,
            path: b"/ram/f",
        }
        .encode()
        .unwrap();
        let m = Message::with_header(0, VFS_BACKEND_OP_SESSION_OPEN, 0, None, &b[..n]).unwrap();
        let r = srv.handle(os, fs, &m, by).expect("handled");
        let (c, data) = VfsCompletion::decode(r.as_slice()).unwrap();
        if c.status != 0 {
            return Err(c.status);
        }
        assert_eq!(c.value, 300, "the file's length");
        Ok(SessionGrant::decode(data).unwrap().session)
    }

    fn io(
        srv: &mut DirectServer,
        os: &mut Fake,
        fs: &mut RamFsBackend,
        by: u64,
        op: u16,
        io: DirectIo,
        data: &[u8],
    ) -> (u32, u64, Vec<u8>) {
        let mut p = io.encode().to_vec();
        p.extend_from_slice(data);
        let m = Message::with_header(0, op, 0, None, &p).unwrap();
        let r = srv.handle(os, fs, &m, by).expect("handled");
        let (c, d) = VfsCompletion::decode(r.as_slice()).unwrap();
        (c.status, c.value, d.to_vec())
    }

    #[test]
    fn only_vfs_opens_and_only_init_names_vfs() {
        let (mut srv, mut os, mut fs) = setup();
        assert_eq!(
            open(&mut srv, &mut os, &mut fs, 3, C, 1),
            Err(VFS_STATUS_ERR_PERMISSION)
        );
        assert!(open(&mut srv, &mut os, &mut fs, 2, C, 1).is_ok());
        let again =
            Message::with_header(0, VFS_BACKEND_OP_TRUST_VFS, 0, None, &C.tgid.to_le_bytes())
                .unwrap();
        let r = srv.handle(&mut os, &mut fs, &again, 1).unwrap();
        assert_ne!(
            VfsCompletion::decode(r.as_slice()).unwrap().0.status,
            0,
            "named once"
        );
    }

    #[test]
    fn inline_reads_honour_offsets_cursor_eof_and_short_reads() {
        let (mut srv, mut os, mut fs) = setup();
        let s = open(&mut srv, &mut os, &mut fs, 2, C, 1).unwrap();
        let want = |a: usize, n: usize| {
            (a..a + n)
                .map(|i| (i as u32 * 7 + 1) as u8)
                .collect::<Vec<_>>()
        };
        // Explicit offset: the cursor does not move.
        let (st, n, d) = io(
            &mut srv,
            &mut os,
            &mut fs,
            3,
            DIRECT_OP_READ,
            DirectIo {
                session: s,
                flags: DIRECT_F_EXPLICIT_OFFSET,
                len: 104,
                offset: 50,
            },
            &[],
        );
        assert_eq!((st, n, d.clone()), (0, 104, want(50, 104)));
        // Sequential: from 0, then from 104.
        let (_, _, d0) = io(
            &mut srv,
            &mut os,
            &mut fs,
            3,
            DIRECT_OP_READ,
            DirectIo {
                session: s,
                flags: 0,
                len: 104,
                offset: 999,
            },
            &[],
        );
        let (_, _, d1) = io(
            &mut srv,
            &mut os,
            &mut fs,
            3,
            DIRECT_OP_READ,
            DirectIo {
                session: s,
                flags: 0,
                len: 104,
                offset: 0,
            },
            &[],
        );
        assert_eq!((d0, d1), (want(0, 104), want(104, 104)));
        // Short at EOF (300 - 208 = 92), then 0.
        let (_, n, d) = io(
            &mut srv,
            &mut os,
            &mut fs,
            3,
            DIRECT_OP_READ,
            DirectIo {
                session: s,
                flags: 0,
                len: 104,
                offset: 0,
            },
            &[],
        );
        assert_eq!((n, d), (92, want(208, 92)));
        let (st, n, _) = io(
            &mut srv,
            &mut os,
            &mut fs,
            3,
            DIRECT_OP_READ,
            DirectIo {
                session: s,
                flags: 0,
                len: 104,
                offset: 0,
            },
            &[],
        );
        assert_eq!((st, n), (0, 0));
        // Above the inline limit: refused, nothing read.
        let (st, _, _) = io(
            &mut srv,
            &mut os,
            &mut fs,
            3,
            DIRECT_OP_READ,
            DirectIo {
                session: s,
                flags: 0,
                len: 105,
                offset: 0,
            },
            &[],
        );
        assert_eq!(st, VFS_STATUS_ERR_CODEC);
        assert_eq!(srv.counters.inline_bytes_out, 104 * 3 + 92);
    }

    #[test]
    fn writes_need_the_right_and_leave_untouched_tails() {
        let (mut srv, mut os, mut fs) = setup();
        let ro = open(&mut srv, &mut os, &mut fs, 2, C, 1).unwrap();
        let (st, _, _) = io(
            &mut srv,
            &mut os,
            &mut fs,
            3,
            DIRECT_OP_WRITE,
            DirectIo {
                session: ro,
                flags: DIRECT_F_EXPLICIT_OFFSET,
                len: 3,
                offset: 10,
            },
            b"abc",
        );
        assert_eq!(st, DIRECT_STATUS_NO_RIGHT);
        let rw = open(&mut srv, &mut os, &mut fs, 2, C, 3).unwrap();
        let (st, n, _) = io(
            &mut srv,
            &mut os,
            &mut fs,
            3,
            DIRECT_OP_WRITE,
            DirectIo {
                session: rw,
                flags: DIRECT_F_EXPLICIT_OFFSET,
                len: 3,
                offset: 10,
            },
            b"abc",
        );
        assert_eq!((st, n), (0, 3));
        let (_, _, d) = io(
            &mut srv,
            &mut os,
            &mut fs,
            3,
            DIRECT_OP_READ,
            DirectIo {
                session: ro,
                flags: DIRECT_F_EXPLICIT_OFFSET,
                len: 16,
                offset: 6,
            },
            &[],
        );
        let mut want: Vec<u8> = (6..22u32).map(|i| (i * 7 + 1) as u8).collect();
        want[4..7].copy_from_slice(b"abc");
        assert_eq!(d, want, "bytes 6..10 and 13..22 untouched");
        // A length that disagrees with the data is refused.
        let (st, _, _) = io(
            &mut srv,
            &mut os,
            &mut fs,
            3,
            DIRECT_OP_WRITE,
            DirectIo {
                session: rw,
                flags: 0,
                len: 4,
                offset: 0,
            },
            b"abc",
        );
        assert_eq!(st, VFS_STATUS_ERR_CODEC);
    }

    #[test]
    fn another_process_and_stale_names_are_refused() {
        let (mut srv, mut os, mut fs) = setup();
        let s = open(&mut srv, &mut os, &mut fs, 2, C, 1).unwrap();
        let r = DirectIo {
            session: s,
            flags: 0,
            len: 8,
            offset: 0,
        };
        assert_eq!(
            io(&mut srv, &mut os, &mut fs, 4, DIRECT_OP_READ, r, &[]).0,
            DIRECT_STATUS_NOT_OWNER
        );
        // A new incarnation of the same thread group (exit and reuse) is not the owner.
        os.callers.insert(
            5,
            Owner {
                tgid: C.tgid,
                incarnation: 2,
            },
        );
        assert_eq!(
            io(&mut srv, &mut os, &mut fs, 5, DIRECT_OP_READ, r, &[]).0,
            DIRECT_STATUS_NOT_OWNER
        );
        // Close, then reuse the slot: the old name is stale, the new one works for its owner.
        srv.close(&mut os, &mut fs, s).unwrap();
        assert_eq!(
            io(&mut srv, &mut os, &mut fs, 3, DIRECT_OP_READ, r, &[]).0,
            DIRECT_STATUS_STALE
        );
        let s2 = open(&mut srv, &mut os, &mut fs, 2, D, 1).unwrap();
        assert_eq!(s2.id, s.id, "the slot is reused");
        assert_ne!(s2.generation, s.generation);
        assert_eq!(
            io(&mut srv, &mut os, &mut fs, 3, DIRECT_OP_READ, r, &[]).0,
            DIRECT_STATUS_STALE
        );
        assert_eq!(
            io(
                &mut srv,
                &mut os,
                &mut fs,
                4,
                DIRECT_OP_READ,
                DirectIo { session: s2, ..r },
                &[]
            )
            .0,
            0
        );
        assert_eq!(
            srv.close(&mut os, &mut fs, s),
            Err(DIRECT_STATUS_STALE),
            "a stale close ends nothing"
        );
        assert_eq!(srv.live_sessions(), 1);
    }

    #[test]
    fn vfs_close_of_the_tagged_handle_ends_the_session_and_only_vfs_may() {
        let (mut srv, mut os, mut fs) = setup();
        let s = open(&mut srv, &mut os, &mut fs, 2, C, 1).unwrap();
        let h = session_handle(s);
        assert_eq!(session_of_handle(h), Some(s));
        assert_eq!(
            session_of_handle(100),
            None,
            "an ordinary handle is not a session"
        );
        let close = |fd| {
            let a = yarm_ipc_abi::vfs_abi::ReadWriteArgs {
                fd,
                buf_ptr: 0,
                len: 0,
            };
            Message::with_header(0, VFS_OP_CLOSE, 0, None, &a.encode()).unwrap()
        };
        let r = srv.handle(&mut os, &mut fs, &close(h), 3).unwrap();
        assert_eq!(
            VfsCompletion::decode(r.as_slice()).unwrap().0.status,
            VFS_STATUS_ERR_PERMISSION
        );
        let r = srv.handle(&mut os, &mut fs, &close(h), 2).unwrap();
        assert_eq!(VfsCompletion::decode(r.as_slice()).unwrap().0.status, 0);
        assert_eq!(srv.live_sessions(), 0);
        assert!(
            srv.handle(&mut os, &mut fs, &close(100), 2).is_none(),
            "ordinary closes pass through"
        );
    }

    #[test]
    fn a_dead_owners_sessions_are_swept_when_the_table_is_full() {
        let (mut srv, mut os, mut fs) = setup();
        for _ in 0..MAX_SESSIONS {
            open(&mut srv, &mut os, &mut fs, 2, C, 1).unwrap();
        }
        assert_eq!(
            open(&mut srv, &mut os, &mut fs, 2, D, 1),
            Err(VFS_STATUS_ERR_NO_FD)
        );
        os.dead.push(C);
        assert!(open(&mut srv, &mut os, &mut fs, 2, D, 1).is_ok());
        assert_eq!(srv.counters.swept, MAX_SESSIONS as u64);
        assert_eq!(srv.live_sessions(), 1);
        assert_eq!(
            fs.handle_stats().1,
            1,
            "the swept sessions' handles were closed"
        );
    }

    #[test]
    fn registered_windows_carry_no_payload_and_check_owner_range_and_direction() {
        let (mut srv, mut os, mut fs) = setup();
        let s = open(&mut srv, &mut os, &mut fs, 2, C, 3).unwrap();
        // Register a 4 KiB window for reads into it (owner C).
        let begin = RegBeginRequest {
            request_id: 1,
            direction: REG_DIR_READ_INTO | REG_DIR_WRITE_FROM,
            len: 4096,
        };
        let m = Message::with_header(0, DIRECT_OP_REG_BEGIN, 0, None, &begin.encode()).unwrap();
        let r = srv.handle(&mut os, &mut fs, &m, 3).unwrap();
        let b = RegBeginReply::decode(r.as_slice()).unwrap();
        assert_eq!(b.status, RegStatus::Ok as u32);
        os.queue.push((77, 4096, b.ticket));
        let commit = RegCommitRequest {
            request_id: 2,
            _reserved0: 0,
            ticket: b.ticket,
        };
        let m = Message::with_header(0, DIRECT_OP_REG_COMMIT, 0, None, &commit.encode()).unwrap();
        let reg =
            RegReply::decode(srv.handle(&mut os, &mut fs, &m, 3).unwrap().as_slice()).unwrap();
        assert_eq!(reg.status, RegStatus::Ok as u32);
        let rio = |dir, buf_offset, len, file_offset| DirectRegIo {
            session: s,
            reg_id: reg.reg_id,
            reg_generation: reg.generation,
            request_id: 0xAB,
            direction: dir,
            flags: DIRECT_F_EXPLICIT_OFFSET,
            buf_offset,
            len,
            file_offset,
        };
        let call = |srv: &mut DirectServer,
                    os: &mut Fake,
                    fs: &mut RamFsBackend,
                    by,
                    op,
                    x: DirectRegIo| {
            let m = Message::with_header(0, op, 0, None, &x.encode()).unwrap();
            let r = srv.handle(os, fs, &m, by).unwrap();
            let (c, d) = VfsCompletion::decode(r.as_slice()).unwrap();
            assert!(d.is_empty(), "no file byte in the reply");
            (c.status, c.value, c.fd)
        };
        assert_eq!(
            call(
                &mut srv,
                &mut os,
                &mut fs,
                3,
                DIRECT_OP_READ_REG,
                rio(REG_DIR_READ_INTO, 512, 200, 10)
            ),
            (0, 200, 0xAB)
        );
        let base = *os.windows.keys().next().unwrap();
        let got = os.windows[&base][512..712].to_vec();
        assert_eq!(
            got,
            (10..210u32).map(|i| (i * 7 + 1) as u8).collect::<Vec<_>>()
        );
        assert_eq!(os.windows[&base][712], 0, "the window's tail is untouched");
        // Out of range, wrong direction, another process, a stale registration.
        assert_eq!(
            call(
                &mut srv,
                &mut os,
                &mut fs,
                3,
                DIRECT_OP_READ_REG,
                rio(REG_DIR_READ_INTO, 4000, 200, 0)
            ),
            (DIRECT_STATUS_REG, RegStatus::OutOfRange as u64, 0xAB)
        );
        assert_eq!(
            call(
                &mut srv,
                &mut os,
                &mut fs,
                3,
                DIRECT_OP_READ_REG,
                rio(REG_DIR_WRITE_FROM, 0, 8, 0)
            )
            .0,
            DIRECT_STATUS_REG
        );
        assert_eq!(
            call(
                &mut srv,
                &mut os,
                &mut fs,
                4,
                DIRECT_OP_READ_REG,
                rio(REG_DIR_READ_INTO, 0, 8, 0)
            )
            .0,
            DIRECT_STATUS_NOT_OWNER
        );
        // Window → file.
        os.windows.get_mut(&base).unwrap()[100..104].copy_from_slice(b"WXYZ");
        assert_eq!(
            call(
                &mut srv,
                &mut os,
                &mut fs,
                3,
                DIRECT_OP_WRITE_REG,
                rio(REG_DIR_WRITE_FROM, 100, 4, 290)
            ),
            (0, 4, 0xAB)
        );
        let (st, n, d) = io(
            &mut srv,
            &mut os,
            &mut fs,
            3,
            DIRECT_OP_READ,
            DirectIo {
                session: s,
                flags: DIRECT_F_EXPLICIT_OFFSET,
                len: 20,
                offset: 288,
            },
            &[],
        );
        assert_eq!(
            (st, n),
            (0, 12),
            "a short read at the end of the 300-byte file"
        );
        assert_eq!(&d[2..6], b"WXYZ");
        // The owner released its side: the registration is retired, not used.
        os.live_caps.clear();
        assert_eq!(
            call(
                &mut srv,
                &mut os,
                &mut fs,
                3,
                DIRECT_OP_READ_REG,
                rio(REG_DIR_READ_INTO, 0, 8, 0)
            ),
            (DIRECT_STATUS_REG, RegStatus::Stale as u64, 0xAB)
        );
        assert_eq!(srv.counters.window_bytes, 204);
    }

    #[test]
    fn threads_of_the_owner_share_the_session_and_its_cursor_a_fork_child_does_not() {
        let (mut srv, mut os, mut fs) = setup();
        // Reply capability 5: another thread of C (same thread group and incarnation).
        os.callers.insert(5, C);
        // Reply capability 6: C's fork child — a new thread group.
        os.callers.insert(
            6,
            Owner {
                tgid: 10099,
                incarnation: 1,
            },
        );
        let s = open(&mut srv, &mut os, &mut fs, 2, C, 1).unwrap();
        let cur = |len| DirectIo {
            session: s,
            flags: 0,
            len,
            offset: 0,
        };
        let (st, n, d1) = io(&mut srv, &mut os, &mut fs, 3, DIRECT_OP_READ, cur(10), &[]);
        assert_eq!((st, n), (0, 10));
        let (st, n, d2) = io(&mut srv, &mut os, &mut fs, 5, DIRECT_OP_READ, cur(10), &[]);
        assert_eq!((st, n), (0, 10), "another thread of the owner is the owner");
        let want: Vec<u8> = (0..20u32).map(|i| (i * 7 + 1) as u8).collect();
        assert_eq!(
            [d1, d2].concat(),
            want,
            "one cursor, shared by the owner's threads"
        );
        let (st, _, _) = io(&mut srv, &mut os, &mut fs, 6, DIRECT_OP_READ, cur(10), &[]);
        assert_eq!(
            st, DIRECT_STATUS_NOT_OWNER,
            "a fork child must open its own session"
        );
    }

    #[test]
    fn a_replacement_instance_refuses_every_name_its_predecessor_issued() {
        let (mut srv, mut os, mut fs) = setup();
        let s = open(&mut srv, &mut os, &mut fs, 2, C, 1).unwrap();
        // The backend is replaced: a new instance (its own epoch) over the same files.
        let mut next = DirectServer::new(0xE0 + 0x1_0000_0000);
        let trust = Message::with_header(
            0,
            VFS_BACKEND_OP_TRUST_VFS,
            0,
            None,
            &VFS.tgid.to_le_bytes(),
        )
        .unwrap();
        next.handle(&mut os, &mut fs, &trust, 1).unwrap();
        assert_ne!(
            first_generation(0xE0),
            first_generation(0xE0 + 0x1_0000_0000)
        );
        let (st, _, _) = io(
            &mut next,
            &mut os,
            &mut fs,
            3,
            DIRECT_OP_READ,
            DirectIo {
                session: s,
                flags: DIRECT_F_EXPLICIT_OFFSET,
                len: 4,
                offset: 0,
            },
            &[],
        );
        assert_eq!(
            st, DIRECT_STATUS_STALE,
            "the old name means nothing to the new instance"
        );
        // Even after the new instance opens a session in the same slot for the same owner.
        let s2 = open(&mut next, &mut os, &mut fs, 2, C, 1).unwrap();
        assert_eq!(s2.id, s.id);
        assert_ne!(s2.generation, s.generation);
        let (st, _, _) = io(
            &mut next,
            &mut os,
            &mut fs,
            3,
            DIRECT_OP_READ,
            DirectIo {
                session: s,
                flags: DIRECT_F_EXPLICIT_OFFSET,
                len: 4,
                offset: 0,
            },
            &[],
        );
        assert_eq!(st, DIRECT_STATUS_STALE);
    }

    #[test]
    fn an_owners_windows_go_with_its_last_session_and_not_before() {
        let (mut srv, mut os, mut fs) = setup();
        let s1 = open(&mut srv, &mut os, &mut fs, 2, C, 1).unwrap();
        let s2 = open(&mut srv, &mut os, &mut fs, 2, C, 1).unwrap();
        let begin = RegBeginRequest {
            request_id: 1,
            direction: REG_DIR_READ_INTO,
            len: 4096,
        };
        let m = Message::with_header(0, DIRECT_OP_REG_BEGIN, 0, None, &begin.encode()).unwrap();
        let b =
            RegBeginReply::decode(srv.handle(&mut os, &mut fs, &m, 3).unwrap().as_slice()).unwrap();
        os.queue.push((78, 4096, b.ticket));
        let commit = RegCommitRequest {
            request_id: 2,
            _reserved0: 0,
            ticket: b.ticket,
        };
        let m = Message::with_header(0, DIRECT_OP_REG_COMMIT, 0, None, &commit.encode()).unwrap();
        let reg =
            RegReply::decode(srv.handle(&mut os, &mut fs, &m, 3).unwrap().as_slice()).unwrap();
        assert_eq!(reg.status, RegStatus::Ok as u32);
        assert_eq!(srv.windows.bound_count(), 1);
        // VFS closes one of C's two sessions: the window stays (C still holds a session).
        let close =
            |srv: &mut DirectServer, os: &mut Fake, fs: &mut RamFsBackend, s: SessionRef| {
                let a = yarm_ipc_abi::vfs_abi::ReadWriteArgs {
                    fd: session_handle(s),
                    buf_ptr: 0,
                    len: 0,
                };
                let m = Message::with_header(0, VFS_OP_CLOSE, 0, None, &a.encode()).unwrap();
                VfsCompletion::decode(srv.handle(os, fs, &m, 2).unwrap().as_slice())
                    .unwrap()
                    .0
                    .status
            };
        assert_eq!(close(&mut srv, &mut os, &mut fs, s1), 0);
        assert_eq!(
            srv.windows.bound_count(),
            1,
            "still C's: another session of C is live"
        );
        assert!(os.live_caps.contains(&78), "C's region is still held");
        // The last one: C's window is released with it (an exited owner's reclaim by VFS too).
        assert_eq!(close(&mut srv, &mut os, &mut fs, s2), 0);
        assert_eq!(srv.windows.bound_count(), 0);
        assert!(!os.live_caps.contains(&78), "C's region was released");
        assert_eq!(srv.counters.released_windows, 1);
        // And registering needs a live session again.
        let m = Message::with_header(0, DIRECT_OP_REG_BEGIN, 0, None, &begin.encode()).unwrap();
        let b =
            RegBeginReply::decode(srv.handle(&mut os, &mut fs, &m, 3).unwrap().as_slice()).unwrap();
        assert_ne!(b.status, RegStatus::Ok as u32);
    }

    // VFS-RING1: the queue pair's server half (`session_ring_tests.rs`, included so it shares
    // this module's fake kernel and helpers).
    mod ring_tests {
        use super::*;
        include!("session_ring_tests.rs");
    }
    // VFS-RING1: the real client (`yarm_user_rt::file_ring`) against this server, sharing memory.
    mod ring_e2e {
        use super::*;
        include!("session_ring_e2e.rs");
    }
}
