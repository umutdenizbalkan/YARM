// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VFS-RING1 — the client half of a delegated session's queue pair (`ring_abi`, doc/VFS.md §3.8).
//!
//! # Buffer ownership through completion
//!
//! A synchronous transfer borrows `&mut Window` until its reply arrives. An asynchronous one
//! outlives the call that submitted it, so the borrow becomes an owned token: a [`Lease`] of a
//! byte range of a registered window, issued by a [`BufPool`].
//!
//! * A lease is exclusive (the CPU may write it; the backend may write it — a READ lands there) or
//!   shared (read-only for everyone; several shared leases may overlap — a WRITE's source). The
//!   pool refuses a lease that would overlap an exclusive one, or an exclusive one overlapping
//!   anything.
//! * [`RingQueue::submit`] takes the lease BY VALUE; the queue keeps it in its in-flight table
//!   until the entry's completion is reaped, and only then hands it back in a [`Completion`]. So
//!   while an operation is in flight its range cannot be read, written, released, re-leased for a
//!   conflicting use, or have its window unregistered ([`BufPool::take_window`] refuses while any
//!   lease of the window is outstanding).
//! * A lease that is dropped instead of released ([`BufPool::release`]) keeps its range leased for
//!   good: a lost lease can only waste a range, never expose it. A queue that is dropped with
//!   entries in flight first destroys the ring (the backend answers only after it will touch
//!   none of them again); if that cannot be confirmed its leases are simply lost.
//!
//! # Fork
//!
//! Every page of this process is copy-on-write after fork, in the parent too. The child's writes
//! to the ring or a window go to private copies, so it can never submit on, or complete into, the
//! parent's ring; and the parent's own first write after fork (an index, an entry) lands in a
//! private copy the backend never sees. A queue therefore refuses every operation after a fork
//! made through this runtime ([`crate::syscall::fork_epoch`]) with [`RingError::Forked`]; the
//! parent destroys it (an RPC: authenticated, unaffected by copy-on-write) and builds a new one.
//!
//! VFS-FORK1: a new queue must be built on memory mapped after the fork, too. A queue takes its
//! fork stamp from its control window, so [`RingQueue::create`] refuses a pre-fork control window
//! before its RPC; [`BufPool::add`] and [`BufPool::lease`] refuse a pre-fork data window
//! ([`LeaseError::Forked`]); and [`RingQueue::submit`] refuses a lease of one, returning the lease,
//! before anything is written to the SQ. [`BufPool::take_window`] hands a pre-fork window back
//! for unregistering even with leases outstanding (they can never be submitted again; they turn
//! foreign), so no registration is stranded by leases lost in a forked queue.

use crate::file_session::{DirectCall, DirectFile, Kernel, SessionError, Window};
use crate::ipc::Message;
use crate::syscall as sys;
use core::sync::atomic::{AtomicU32, Ordering, fence};
use yarm_ipc_abi::ring_abi::{
    Cqe, RING_CQE_BYTES, RING_MAGIC, RING_MAX_ENTRIES, RING_OP_CREATE, RING_OP_DESTROY,
    RING_OP_DOORBELL, RING_SQ_OFFSET, RING_SQE_BYTES, RING_STATE_DEAD, RING_STATUS_OK,
    RING_VERSION, RingCreateRequest, RingDestroyRequest, RingHeader as H, RingInfo, RingReply,
    SQE_F_EXPLICIT_OFFSET, SQE_OP_READ, SQE_OP_WRITE, Sqe, ring_cq_offset,
};

pub const POOL_MAX_WINDOWS: usize = 8;
pub const POOL_MAX_LEASES: usize = 512;
/// In-flight entries a queue tracks: a full SQ and a full CQ.
pub const RING_MAX_INFLIGHT: usize = 2 * RING_MAX_ENTRIES as usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseError {
    /// The range overlaps an outstanding lease it may not share with.
    Overlap,
    /// Outside the window, empty, or no such window.
    Range,
    /// The lease table is full.
    Full,
    /// The lease is not this pool's.
    Foreign,
    /// VFS-FORK1: the window was mapped before this process's last fork.
    Forked,
}

#[derive(Debug, Clone, Copy, Default)]
struct LeaseRec {
    active: bool,
    win: u8,
    off: u32,
    len: u32,
    exclusive: bool,
    generation: u32,
}

/// A byte range of a registered window, owned by whoever holds this value. Not `Clone`: at most
/// one holder, and a range in flight is held by the queue.
#[derive(Debug, PartialEq, Eq)]
pub struct Lease {
    pool: u32,
    slot: u16,
    generation: u32,
    pub win: u8,
    pub off: u32,
    pub len: u32,
    pub exclusive: bool,
}

/// Registered windows and the leases of their ranges.
pub struct BufPool {
    id: u32,
    windows: [Option<Window>; POOL_MAX_WINDOWS],
    leases: [LeaseRec; POOL_MAX_LEASES],
    outstanding: usize,
}

impl BufPool {
    /// `id` tells this pool's leases from another's (any value unique in the process).
    pub const fn new(id: u32) -> Self {
        Self {
            id,
            windows: [const { None }; POOL_MAX_WINDOWS],
            leases: [LeaseRec {
                active: false,
                win: 0,
                off: 0,
                len: 0,
                exclusive: false,
                generation: 0,
            }; POOL_MAX_LEASES],
            outstanding: 0,
        }
    }

    /// Adopt a registered window; returns its index in the pool. Refused, the window coming
    /// back, when the pool is full (`Full`) or the window predates this process's last fork
    /// (`Forked`).
    pub fn add(&mut self, w: Window) -> Result<u8, (LeaseError, Window)> {
        #[cfg(not(feature = "nc-fork-data-window"))]
        if !w.is_current() {
            return Err((LeaseError::Forked, w));
        }
        match self.windows.iter().position(|x| x.is_none()) {
            Some(i) => {
                self.windows[i] = Some(w);
                Ok(i as u8)
            }
            None => Err((LeaseError::Full, w)),
        }
    }

    pub fn window(&self, win: u8) -> Option<&Window> {
        self.windows.get(win as usize)?.as_ref()
    }

    /// Leases outstanding (held by the caller, or in flight in a queue, or lost).
    pub fn outstanding(&self) -> usize {
        self.outstanding
    }

    pub fn outstanding_on(&self, win: u8) -> usize {
        self.leases
            .iter()
            .filter(|l| l.active && l.win == win)
            .count()
    }

    /// Lease `len` bytes at `off` of window `win`.
    pub fn lease(
        &mut self,
        win: u8,
        off: u32,
        len: u32,
        exclusive: bool,
    ) -> Result<Lease, LeaseError> {
        let w = self.window(win).ok_or(LeaseError::Range)?;
        #[cfg(not(feature = "nc-fork-data-window"))]
        if !w.is_current() {
            return Err(LeaseError::Forked);
        }
        let end = off.checked_add(len).ok_or(LeaseError::Range)?;
        if len == 0 || end as usize > w.len {
            return Err(LeaseError::Range);
        }
        let clash = self.leases.iter().any(|l| {
            l.active
                && l.win == win
                && l.off < end
                && off < l.off + l.len
                && (l.exclusive || exclusive)
        });
        if clash {
            return Err(LeaseError::Overlap);
        }
        let slot = self
            .leases
            .iter()
            .position(|l| !l.active)
            .ok_or(LeaseError::Full)?;
        let r = &mut self.leases[slot];
        r.generation = r.generation.wrapping_add(1);
        *r = LeaseRec {
            active: true,
            win,
            off,
            len,
            exclusive,
            generation: r.generation,
        };
        self.outstanding += 1;
        Ok(Lease {
            pool: self.id,
            slot: slot as u16,
            generation: r.generation,
            win,
            off,
            len,
            exclusive,
        })
    }

    fn owns(&self, l: &Lease) -> bool {
        l.pool == self.id
            && self
                .leases
                .get(l.slot as usize)
                .is_some_and(|r| r.active && r.generation == l.generation)
    }

    /// Give a lease back: its range may be leased again.
    pub fn release(&mut self, l: Lease) -> Result<(), Lease> {
        if !self.owns(&l) {
            return Err(l);
        }
        self.leases[l.slot as usize].active = false;
        self.outstanding -= 1;
        Ok(())
    }

    /// The bytes of a lease the caller holds (so: not in flight).
    pub fn bytes(&self, l: &Lease) -> Option<&[u8]> {
        if !self.owns(l) {
            return None;
        }
        let w = self.window(l.win)?;
        Some(&w.bytes()[l.off as usize..(l.off + l.len) as usize])
    }

    /// Writable bytes of an exclusive lease the caller holds.
    pub fn bytes_mut(&mut self, l: &mut Lease) -> Option<&mut [u8]> {
        if !l.exclusive || !self.owns(l) {
            return None;
        }
        let w = self.windows.get_mut(l.win as usize)?.as_mut()?;
        Some(&mut w.bytes_mut()[l.off as usize..(l.off + l.len) as usize])
    }

    /// Witness only: the window itself, for a synchronous transfer on a range the caller holds
    /// an exclusive lease of (the warm registered direct RPC baseline).
    #[doc(hidden)]
    pub fn window_mut(&mut self, win: u8) -> Option<&mut Window> {
        self.windows.get_mut(win as usize)?.as_mut()
    }

    /// Take window `win` out of the pool (to unregister it): refused while any of its leases is
    /// outstanding — unless the window predates this process's last fork. Such a window can never
    /// be leased or submitted again, and leases of it may be stranded in a queue the fork made
    /// unusable, so its lease records are retired (those leases become foreign: `release` refuses
    /// them) and the window comes back for its authenticated unregister.
    pub fn take_window(&mut self, win: u8) -> Option<Window> {
        let stale = !self.window(win)?.is_current();
        if self.outstanding_on(win) != 0 {
            if !stale {
                return None;
            }
            for r in self.leases.iter_mut().filter(|r| r.active && r.win == win) {
                r.active = false;
                self.outstanding -= 1;
            }
        }
        self.windows.get_mut(win as usize)?.take()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingError {
    /// A session-level failure (create, destroy).
    Session(SessionError),
    /// The ring RPC answered this status (`RING_STATUS_*`, `DIRECT_STATUS_*`); with the
    /// `RegStatus` when the status is `DIRECT_STATUS_REG`.
    Status(u32, u32),
    /// The backend's header is not a ring of this session and instance.
    BadHeader,
    /// The SQ (or the in-flight table) has no room: reap first.
    Full,
    /// A READ needs an exclusive lease; or the lease is not the pool's.
    BadLease,
    /// The ring is dead (destroyed, the session ended, the backend gone).
    Dead,
    /// This process forked since the queue was made.
    Forked,
}

/// One finished operation: the lease comes back with it.
#[derive(Debug)]
pub struct Completion {
    pub tag: u32,
    /// 0, or the backend's refusal; [`Completion::accepted`] false: never accepted (the ring died
    /// first) and never touched.
    pub status: u32,
    pub value: u32,
    pub accepted: bool,
    pub lease: Lease,
}

/// What a queue did, for the witness.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RingStats {
    pub submitted: u64,
    pub publishes: u64,
    /// Doorbells sent (NR 1), whatever the reason.
    pub doorbells: u64,
    /// Publishes that found the backend awake (`backend_idle` 0): no doorbell.
    pub bells_skipped: u64,
    /// Doorbells the kernel refused because the backend's queue was full (it is awake anyway).
    pub bells_queue_full: u64,
    /// Doorbells sent because the backend asked for CQ space (`cq_space_wanted`).
    pub reverse_bells: u64,
    pub reaped: u64,
    /// CQ entries naming no in-flight entry (a duplicate, or a forged tag).
    pub unknown_cqes: u64,
    /// In-flight entries below the final `sq_head` with no completion (missing).
    pub missing: u64,
    pub canceled: u64,
    pub futex_waits: u64,
    pub wait_timeouts: u64,
    /// IPC calls (NR 6) made: create and destroy.
    pub rpc_calls: u64,
}

struct InFlight {
    lease: Lease,
    sq_index: u32,
    tag: u32,
}

/// A queue pair bound to a delegated session.
pub struct RingQueue {
    backend: u64,
    reply_ep: u64,
    ctrl: Option<Window>,
    entries: u32,
    pub ring_id: u32,
    pub ring_generation: u32,
    pub epoch: u64,
    sq_tail: u32,
    cq_head: u32,
    inflight: [Option<InFlight>; RING_MAX_INFLIGHT],
    tag_round: u32,
    fork_epoch: u64,
    dead: bool,
    /// Ring the doorbell on every publish, whatever the flag says (the bell-per-op control).
    pub bell_always: bool,
    /// Hosted tests: no syscall at all — a doorbell is only counted, a ring RPC fails (`Ipc`).
    #[doc(hidden)]
    pub offline: bool,
    /// Witness: the last CQ entries that named no in-flight entry (`stats.unknown_cqes`), oldest
    /// overwritten — how a witness reads the status of an entry it wrote raw.
    #[doc(hidden)]
    pub unknown_log: [Cqe; 8],
    pub stats: RingStats,
}

fn call(send: u64, reply_ep: u64, m: &Message) -> Result<sys::ReceivedMessage, SessionError> {
    // SAFETY: the caller's SEND capability and its own reply endpoint.
    unsafe { sys::ipc_call(send, reply_ep, m) }.map_err(|_| SessionError::Ipc)?;
    // SAFETY: the caller's own reply endpoint.
    match unsafe { sys::ipc_recv_v2(reply_ep) } {
        Ok(Some(r)) => Ok(r),
        _ => Err(SessionError::Ipc),
    }
}

impl RingQueue {
    fn word(&self, off: usize) -> &AtomicU32 {
        let va = self
            .ctrl
            .as_ref()
            .expect("a live queue owns its control area")
            .va;
        // SAFETY: the control window is mapped for the queue's whole life; every header word is a
        // 4-byte-aligned u32 shared with the backend, hence atomic.
        unsafe { &*((va + off) as *const AtomicU32) }
    }

    /// Bind a queue pair of `entries` to `file`'s session, on `ctrl`, a window of this process
    /// registered with the session's backend (direction both, at least `ring_bytes(entries)`).
    /// A control window mapped before this process's last fork is refused (`Forked`) before the
    /// RPC. On failure the window comes back.
    pub fn create(
        file: &DirectFile,
        ctrl: Window,
        entries: u32,
    ) -> Result<Self, (RingError, Window)> {
        Self::create_via(&mut Kernel, file, ctrl, entries)
    }

    /// [`RingQueue::create`] over transport `t`.
    #[doc(hidden)]
    pub fn create_via(
        t: &mut impl DirectCall,
        file: &DirectFile,
        ctrl: Window,
        entries: u32,
    ) -> Result<Self, (RingError, Window)> {
        #[cfg(not(feature = "nc-fork-ctrl-window"))]
        if !ctrl.is_current() {
            return Err((RingError::Forked, ctrl));
        }
        let req = RingCreateRequest {
            session: file.grant.session,
            reg_id: ctrl.reg_id,
            reg_generation: ctrl.generation,
            entries,
            flags: 0,
        };
        let m = match Message::with_header(0, RING_OP_CREATE, 0, None, &req.encode()) {
            Ok(m) => m,
            Err(_) => return Err((RingError::Session(SessionError::TooLarge), ctrl)),
        };
        let r = match t.call(file.backend, file.reply_ep, &m) {
            Ok(r) => r,
            Err(e) => return Err((RingError::Session(e), ctrl)),
        };
        let Some(rep) = RingReply::decode(r.message.as_slice()) else {
            return Err((RingError::Session(SessionError::Malformed), ctrl));
        };
        if rep.status != RING_STATUS_OK {
            return Err((RingError::Status(rep.status, rep.reg_status), ctrl));
        }
        // SAFETY: the window and the reply describe the ring just created on it.
        let mut q = unsafe { Self::adopt(file, ctrl, entries, rep) }?;
        q.stats.rpc_calls = 1;
        Ok(q)
    }

    /// Wrap a ring the backend created on `ctrl` (its `RING_OP_CREATE` reply `rep`), after checking
    /// the header the backend wrote. `create` uses it; hosted tests drive the backend in-process.
    ///
    /// # Safety
    /// `ctrl` is this process's mapped control window and `rep` the backend's reply for it.
    #[doc(hidden)]
    pub unsafe fn adopt(
        file: &DirectFile,
        ctrl: Window,
        entries: u32,
        rep: RingReply,
    ) -> Result<Self, (RingError, Window)> {
        let info = RingInfo::decode(&ctrl.bytes()[..RingInfo::ENCODED_LEN]);
        let ok = info.is_some_and(|i| {
            i.magic == RING_MAGIC
                && i.version == RING_VERSION
                && i.entries == entries
                && i.ring_id == rep.ring_id
                && i.session == file.grant.session
                && i.epoch == file.grant.epoch
                && i.sq_offset as usize == RING_SQ_OFFSET
                && i.cq_offset as usize == ring_cq_offset(entries)
        });
        if !ok {
            return Err((RingError::BadHeader, ctrl));
        }
        // The queue's fork stamp is its control window's: a fork after the window was mapped
        // leaves the queue unusable from the start, never usable on divergent pages.
        #[cfg(not(feature = "nc-fork-ctrl-window"))]
        let fork_epoch = ctrl.fork_epoch();
        #[cfg(feature = "nc-fork-ctrl-window")]
        let fork_epoch = sys::fork_epoch();
        Ok(Self {
            backend: file.backend,
            reply_ep: file.reply_ep,
            ctrl: Some(ctrl),
            entries,
            ring_id: rep.ring_id,
            ring_generation: rep.ring_generation,
            epoch: rep.epoch,
            sq_tail: 0,
            cq_head: 0,
            inflight: [const { None }; RING_MAX_INFLIGHT],
            tag_round: 0,
            fork_epoch,
            dead: false,
            bell_always: false,
            offline: false,
            unknown_log: [Cqe::default(); 8],
            stats: RingStats::default(),
        })
    }

    /// Hosted tests: behave as after a fork of this process.
    #[doc(hidden)]
    pub fn simulate_fork(&mut self) {
        self.fork_epoch = self.fork_epoch.wrapping_sub(1);
    }

    pub fn entries(&self) -> u32 {
        self.entries
    }

    pub fn in_flight(&self) -> usize {
        self.inflight.iter().filter(|x| x.is_some()).count()
    }

    /// Entries submitted but not yet accepted by the backend (still in the SQ).
    pub fn unaccepted(&self) -> u32 {
        self.sq_tail
            .wrapping_sub(self.word(H::SQ_HEAD).load(Ordering::Acquire))
    }

    fn usable(&self) -> Result<(), RingError> {
        if sys::fork_epoch() != self.fork_epoch {
            return Err(RingError::Forked);
        }
        if self.dead || self.word(H::STATE).load(Ordering::Acquire) == RING_STATE_DEAD {
            return Err(RingError::Dead);
        }
        Ok(())
    }

    /// Queue `op` (`SQE_OP_READ`: file → lease; `SQE_OP_WRITE`: lease → file) at `file_offset`.
    /// Written into the SQ but not yet visible to the backend: [`RingQueue::publish`] does that.
    /// Returns the entry's tag; on refusal the lease comes back.
    pub fn submit(
        &mut self,
        pool: &BufPool,
        op: u8,
        lease: Lease,
        file_offset: u64,
    ) -> Result<u32, (RingError, Lease)> {
        if let Err(e) = self.usable() {
            return Err((e, lease));
        }
        if !pool.owns(&lease) || (op == SQE_OP_READ && !lease.exclusive) {
            return Err((RingError::BadLease, lease));
        }
        if op != SQE_OP_READ && op != SQE_OP_WRITE {
            return Err((RingError::BadLease, lease));
        }
        let Some(w) = pool.window(lease.win) else {
            return Err((RingError::BadLease, lease));
        };
        // VFS-FORK1: a lease of a pre-fork data window, even on a queue built after the fork.
        #[cfg(not(feature = "nc-fork-data-window"))]
        if !w.is_current() {
            return Err((RingError::Forked, lease));
        }
        if self.unaccepted() >= self.entries {
            return Err((RingError::Full, lease));
        }
        let Some(slot) = self.inflight.iter().position(|x| x.is_none()) else {
            return Err((RingError::Full, lease));
        };
        self.tag_round = self.tag_round.wrapping_add(1);
        let tag = (self.tag_round << 9) | slot as u32;
        let e = Sqe {
            op,
            flags: SQE_F_EXPLICIT_OFFSET,
            len: lease.len,
            reg_id: w.reg_id,
            reg_generation: w.generation,
            buf_offset: lease.off,
            tag,
            file_offset,
        };
        let idx = self.sq_tail;
        self.write_sqe(idx, &e);
        self.sq_tail = self.sq_tail.wrapping_add(1);
        self.inflight[slot] = Some(InFlight {
            lease,
            sq_index: idx,
            tag,
        });
        self.stats.submitted += 1;
        Ok(tag)
    }

    fn write_sqe(&self, idx: u32, e: &Sqe) {
        let va = self.ctrl.as_ref().expect("live").va;
        let at = va + RING_SQ_OFFSET + (idx & (self.entries - 1)) as usize * RING_SQE_BYTES;
        for (i, b) in e.encode().iter().enumerate() {
            // SAFETY: an SQ slot of the mapped control area that the backend has released (the
            // SQ-space check above); volatile, the backend reads it concurrently later.
            unsafe { core::ptr::write_volatile((at + i) as *mut u8, *b) };
        }
    }

    /// Witness only: write a raw 32-byte entry (any content) at the next SQ slot, untracked.
    #[doc(hidden)]
    pub fn submit_raw(&mut self, raw: Sqe) -> Result<(), RingError> {
        self.usable()?;
        if self.unaccepted() >= self.entries {
            return Err(RingError::Full);
        }
        self.write_sqe(self.sq_tail, &raw);
        self.sq_tail = self.sq_tail.wrapping_add(1);
        Ok(())
    }

    /// Witness only (the fork case): write `raw` at the next SQ slot and publish it, with NO
    /// check at all — not even the fork guard — to show where such a write goes.
    #[doc(hidden)]
    pub fn poke_raw_unchecked(&mut self, raw: Sqe) {
        self.write_sqe(self.sq_tail, &raw);
        self.sq_tail = self.sq_tail.wrapping_add(1);
        self.word(H::SQ_TAIL).store(self.sq_tail, Ordering::Release);
        fence(Ordering::SeqCst);
    }

    /// Make every submitted entry visible (release `sq_tail`), then ring the doorbell only if the
    /// backend armed `backend_idle` (fence first: either it sees the entries or this sees the flag).
    pub fn publish(&mut self) -> Result<(), RingError> {
        self.usable()?;
        self.word(H::SQ_TAIL).store(self.sq_tail, Ordering::Release);
        fence(Ordering::SeqCst);
        self.stats.publishes += 1;
        let armed = self.word(H::BACKEND_IDLE).swap(0, Ordering::AcqRel) != 0;
        if armed || self.bell_always {
            self.doorbell();
        } else {
            self.stats.bells_skipped += 1;
        }
        Ok(())
    }

    /// One NR 1 to the backend's endpoint (never blocks: a full queue means it is awake).
    pub fn doorbell(&mut self) {
        if self.offline {
            self.stats.doorbells += 1;
            return;
        }
        // The ring's name rides along (a hint only: the backend polls every ring on any wake).
        let mut id = [0u8; 8];
        id[..4].copy_from_slice(&self.ring_id.to_le_bytes());
        id[4..].copy_from_slice(&self.ring_generation.to_le_bytes());
        let Ok(m) = Message::with_header(0, RING_OP_DOORBELL, 0, None, &id) else {
            return;
        };
        // SAFETY: the backend SEND capability this process holds for its session.
        match unsafe { sys::ipc_send(self.backend, &m) } {
            Ok(()) => self.stats.doorbells += 1,
            Err(_) => self.stats.bells_queue_full += 1,
        }
    }

    /// Hand every completion posted so far to `sink`, release the CQ space, and ring once if the
    /// backend waits for CQ space. After the ring died, entries it never accepted come back as
    /// canceled completions once every posted completion is reaped. Returns how many were handed.
    pub fn reap(&mut self, mut sink: impl FnMut(Completion)) -> usize {
        if sys::fork_epoch() != self.fork_epoch || self.ctrl.is_none() {
            return 0;
        }
        let va = self.ctrl.as_ref().expect("live").va;
        let tail = self.word(H::CQ_TAIL).load(Ordering::Acquire);
        let mut n = 0;
        let cq = va + ring_cq_offset(self.entries);
        while self.cq_head != tail && tail.wrapping_sub(self.cq_head) <= self.entries {
            let at = cq + (self.cq_head & (self.entries - 1)) as usize * RING_CQE_BYTES;
            let mut raw = [0u8; RING_CQE_BYTES];
            for (i, b) in raw.iter_mut().enumerate() {
                // SAFETY: a posted CQ slot of the mapped control area (below the acquired tail).
                *b = unsafe { core::ptr::read_volatile((at + i) as *const u8) };
            }
            self.cq_head = self.cq_head.wrapping_add(1);
            let c = Cqe::decode(&raw);
            let slot = (c.tag & 0x1FF) as usize;
            match self.inflight.get_mut(slot) {
                Some(x) if x.as_ref().is_some_and(|f| f.tag == c.tag) => {
                    let f = x.take().expect("checked");
                    self.stats.reaped += 1;
                    n += 1;
                    sink(Completion {
                        tag: c.tag,
                        status: c.status,
                        value: c.value,
                        accepted: true,
                        lease: f.lease,
                    });
                }
                _ => {
                    self.unknown_log[(self.stats.unknown_cqes % 8) as usize] = c;
                    self.stats.unknown_cqes += 1;
                }
            }
        }
        self.word(H::CQ_HEAD).store(self.cq_head, Ordering::Release);
        fence(Ordering::SeqCst);
        if self.word(H::CQ_SPACE_WANTED).swap(0, Ordering::AcqRel) != 0 {
            self.stats.reverse_bells += 1;
            self.doorbell();
        }
        if self.word(H::STATE).load(Ordering::Acquire) == RING_STATE_DEAD {
            n += self.settle_dead(&mut sink);
        }
        n
    }

    /// The ring is dead and its posted completions reaped: entries at or above the final
    /// `sq_head` were never accepted (canceled); one below it with no completion is missing.
    fn settle_dead(&mut self, sink: &mut impl FnMut(Completion)) -> usize {
        self.dead = true;
        let final_tail = self.word(H::FINAL_CQ_TAIL).load(Ordering::Acquire);
        if self.cq_head != final_tail {
            return 0;
        }
        let final_head = self.word(H::FINAL_SQ_HEAD).load(Ordering::Acquire);
        let mut n = 0;
        for x in self.inflight.iter_mut() {
            let Some(f) = x.take() else { continue };
            let accepted = (f.sq_index.wrapping_sub(final_head) as i32) < 0;
            if accepted {
                self.stats.missing += 1;
            } else {
                self.stats.canceled += 1;
            }
            n += 1;
            sink(Completion {
                tag: f.tag,
                status: u32::MAX,
                value: 0,
                accepted,
                lease: f.lease,
            });
        }
        n
    }

    /// Completions posted and not yet reaped.
    pub fn ready(&self) -> u32 {
        self.word(H::CQ_TAIL)
            .load(Ordering::Acquire)
            .wrapping_sub(self.cq_head)
    }

    /// Sleep until a completion is posted, the ring dies, or `deadline_ns` (CLOCK_MONOTONIC).
    /// Arms `client_waiting`, fences, re-reads, then waits on `cq_tail` (shared futex: the kernel
    /// compares the word before parking). Returns false on the deadline.
    pub fn wait(&mut self, deadline_ns: Option<u64>) -> bool {
        loop {
            if self.ready() != 0 || self.word(H::STATE).load(Ordering::Acquire) == RING_STATE_DEAD {
                return true;
            }
            let seen = self.word(H::CQ_TAIL).load(Ordering::Acquire);
            self.word(H::CLIENT_WAITING).store(1, Ordering::Release);
            fence(Ordering::SeqCst);
            if self.word(H::CQ_TAIL).load(Ordering::Acquire) != seen
                || self.word(H::STATE).load(Ordering::Acquire) == RING_STATE_DEAD
            {
                return true;
            }
            self.stats.futex_waits += 1;
            let addr = self.word(H::CQ_TAIL) as *const AtomicU32 as *const u32;
            match sys::futex_wait_until(
                addr,
                seen,
                sys::FutexScope::Shared,
                deadline_ns,
                sys::FUTEX_BITSET_MATCH_ANY,
            ) {
                Ok(sys::FutexTimedWait::TimedOut) => {
                    self.word(H::CLIENT_WAITING).store(0, Ordering::Release);
                    self.stats.wait_timeouts += 1;
                    return false;
                }
                Ok(_) => {}
                Err(_) => return self.ready() != 0,
            }
        }
    }

    /// Witness only: a header word (`RingHeader::*`).
    #[doc(hidden)]
    pub fn header(&self, off: usize) -> u32 {
        self.word(off).load(Ordering::Acquire)
    }
    /// Witness only: store a header word.
    #[doc(hidden)]
    pub fn set_header(&self, off: usize, v: u32) {
        self.word(off).store(v, Ordering::Release);
        fence(Ordering::SeqCst);
    }

    /// Tear the ring down (an authenticated RPC), hand every remaining entry to `sink` (posted
    /// completions, then the never-accepted ones as canceled) and return the control window, to
    /// unregister or reuse. Works after a fork too (the RPC is not shared memory).
    /// On an RPC failure while the ring is still live, the queue comes back unchanged.
    pub fn destroy(
        mut self,
        mut sink: impl FnMut(Completion),
    ) -> Result<Window, (RingError, Self)> {
        if !self.dead {
            if let Err(e) = self.destroy_rpc() {
                // Already torn down by the backend (the session ended): settle below.
                if self.word(H::STATE).load(Ordering::Acquire) != RING_STATE_DEAD {
                    return Err((e, self));
                }
            }
        }
        if sys::fork_epoch() == self.fork_epoch {
            // Whatever the backend posted before it stopped, then the never-accepted rest.
            self.reap(&mut sink);
            self.settle_dead(&mut sink);
        }
        self.dead = true;
        Ok(self.ctrl.take().expect("live"))
    }

    fn destroy_rpc(&mut self) -> Result<RingReply, RingError> {
        if self.offline {
            return Err(RingError::Session(SessionError::Ipc));
        }
        let req = RingDestroyRequest {
            ring_id: self.ring_id,
            ring_generation: self.ring_generation,
        };
        let m = Message::with_header(0, RING_OP_DESTROY, 0, None, &req.encode())
            .map_err(|_| RingError::Session(SessionError::TooLarge))?;
        self.stats.rpc_calls += 1;
        let r = call(self.backend, self.reply_ep, &m).map_err(RingError::Session)?;
        let rep = RingReply::decode(r.message.as_slice())
            .ok_or(RingError::Session(SessionError::Malformed))?;
        if rep.status != RING_STATUS_OK {
            return Err(RingError::Status(rep.status, rep.reg_status));
        }
        Ok(rep)
    }
}

impl Drop for RingQueue {
    /// A queue dropped while live destroys its ring first, so the backend touches none of its
    /// in-flight ranges afterwards; the in-flight leases are then dropped, i.e. their ranges stay
    /// leased in their pool (never reusable). If the destroy cannot be confirmed the same holds.
    fn drop(&mut self) {
        if self.ctrl.is_some() && !self.dead {
            let _ = self.destroy_rpc();
        }
    }
}
