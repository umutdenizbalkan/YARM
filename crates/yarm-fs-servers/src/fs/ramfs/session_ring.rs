// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VFS-RING1 — ramfs's side of a delegated session's queue pair (`yarm_ipc_abi::ring_abi`,
//! doc/VFS.md §3.8). A child module of `session`: a ring is bound to one of its sessions and
//! uses its registration table.
//!
//! * `RING_OP_CREATE` (NR 6) is authenticated like every direct request (NR 21 op 0 on its reply
//!   capability): the caller must own the live session and the control registration. The ring is
//!   then pinned to `(owner, session id + generation, control registration, this instance)`.
//! * A pass over a ring ([`DirectServer::poll_rings`]) reads `sq_tail` (acquire) and `cq_head`,
//!   reserves CQ room, snapshots up to [`RING_BATCH`] entries into its own memory, publishes its
//!   `sq_head` (the acceptance point), validates and executes each snapshot, writes one CQ entry
//!   per accepted entry and publishes `cq_tail` (release); then wakes the client if it asked.
//! * The server keeps its own `sq_head` / `cq_tail` and never reads them back; every client word
//!   it reads is bounded before use (a ring whose words are impossible is poisoned: torn down).
//! * Single-threaded: a pass runs to completion, so no close, unregister or other request of the
//!   owner interleaves with an accepted entry; an entry is in flight at the server only inside the
//!   pass that accepted it. Inside one pass, a later entry whose range overlaps an earlier
//!   accepted one, where either writes the window, is refused (`CQE_STATUS_CONFLICT`).
//! * Teardown (destroy, the session's end, poison, a lost control area) publishes `DEAD` with the
//!   final indices and wakes a waiting client; the server never touches the ring again.

use super::{DirectOs, DirectServer, status_of};
use crate::common::regio::Owner;
use yarm_ipc_abi::file_session_abi::{
    DIRECT_STATUS_NOT_OWNER, DIRECT_STATUS_REG, SESSION_RIGHT_READ, SESSION_RIGHT_WRITE, SessionRef,
};
use yarm_ipc_abi::regio_abi::{REG_DIR_BOTH, REG_DIR_READ_INTO, REG_DIR_WRITE_FROM, RegStatus};
use yarm_ipc_abi::ring_abi::{
    CQE_STATUS_BAD_ENTRY, CQE_STATUS_CONFLICT, CQE_STATUS_CONTROL_AREA, Cqe, RACE_AFTER_ARM,
    RACE_BEFORE_ARM, RACE_CQ_BEFORE_ARM, RING_CQE_BYTES, RING_MAGIC, RING_REASON_CONTROL_LOST,
    RING_REASON_DESTROYED, RING_REASON_POISON, RING_REASON_SESSION_ENDED, RING_SQ_OFFSET,
    RING_SQE_BYTES, RING_STATE_DEAD, RING_STATE_LIVE, RING_STATUS_BAD_CONTROL,
    RING_STATUS_BAD_REQUEST, RING_STATUS_BUSY, RING_STATUS_OK, RING_STATUS_STALE_RING,
    RING_VERSION, RingCreateRequest, RingDestroyRequest, RingHeader as H, RingInfo, RingReply,
    SQE_F_EXPLICIT_OFFSET, SQE_OP_NOP, SQE_OP_READ, SQE_OP_WRITE, Sqe, ring_bytes, ring_cq_offset,
    ring_entries_ok,
};
use yarm_user_rt::ipc::Message;

pub const MAX_RINGS: usize = 4;
/// Entries one pass accepts from one ring (the snapshot buffer).
pub const RING_BATCH: usize = 32;
/// Distinct registrations one pass checks once each (a further one is checked per entry).
const LIVE_CACHE: usize = 8;

/// The shared-memory operations a ring needs. Production: atomics on the server's mapping of the
/// control area and NR 10; hosted tests: a model.
pub trait RingOs {
    /// Acquire load of the `u32` at `addr`.
    fn ring_load(&mut self, addr: usize) -> u32;
    /// Release store.
    fn ring_store(&mut self, addr: usize, v: u32);
    /// Acquire-release swap; returns the old value.
    fn ring_swap(&mut self, addr: usize, v: u32) -> u32;
    /// A sequentially consistent fence.
    fn ring_fence(&mut self);
    /// Copy `out.len()` bytes from `addr` (an entry snapshot).
    fn ring_read(&mut self, addr: usize, out: &mut [u8]);
    /// Copy `data` to `addr` (an entry, the header).
    fn ring_write(&mut self, addr: usize, data: &[u8]);
    /// NR 10 on the shared futex word at `addr`.
    fn ring_wake(&mut self, addr: usize);
    /// `vfs-ring-witness` only: wait (yielding, bounded) until `go(addr)` reads `value`.
    fn ring_race_wait(&mut self, addr: usize, value: u32) -> bool;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Ring {
    owner: Owner,
    session: SessionRef,
    ctrl: (u32, u32),
    base: usize,
    entries: u32,
    sq_head: u32,
    cq_tail: u32,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct RingSlot {
    generation: u32,
    live: Option<Ring>,
}

/// What the ring server did, for the witness.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RingCounters {
    pub created: u64,
    pub destroyed: u64,
    pub torn_down: u64,
    pub poisoned: u64,
    pub refused_create: u64,
    /// Entries accepted (sq_head advanced past them).
    pub accepted: u64,
    /// CQ entries written (one per accepted entry; the duplicate/drop controls change this).
    pub completed: u64,
    /// Accepted entries answered with a refusal status.
    pub refused_entries: u64,
    pub conflicts: u64,
    /// Passes that accepted at least one entry.
    pub batches: u64,
    /// Passes over a ring (any outcome).
    pub passes: u64,
    /// Passes that found pending entries and a full CQ.
    pub cq_full_stops: u64,
    /// Rings armed before the server blocked.
    pub idle_arms: u64,
    /// Arms whose re-read found work (the server did not block).
    pub arm_found_work: u64,
    pub futex_wakes: u64,
    /// File bytes copied between a file and a window by ring entries.
    pub window_bytes: u64,
    /// `vfs-ring-witness`: race pauses honoured.
    pub race_pauses: u64,
    /// Doorbell messages the service loop received (`RING_OP_DOORBELL`).
    pub doorbells: u64,
}

pub struct RingTable {
    pub(super) slots: [RingSlot; MAX_RINGS],
    pub counters: RingCounters,
}

impl RingTable {
    pub const fn new() -> Self {
        Self {
            slots: [RingSlot {
                generation: 1,
                live: None,
            }; MAX_RINGS],
            counters: RingCounters {
                created: 0,
                destroyed: 0,
                torn_down: 0,
                poisoned: 0,
                refused_create: 0,
                accepted: 0,
                completed: 0,
                refused_entries: 0,
                conflicts: 0,
                batches: 0,
                passes: 0,
                cq_full_stops: 0,
                idle_arms: 0,
                arm_found_work: 0,
                futex_wakes: 0,
                window_bytes: 0,
                race_pauses: 0,
                doorbells: 0,
            },
        }
    }

    pub fn live(&self) -> usize {
        self.slots.iter().filter(|s| s.live.is_some()).count()
    }

    /// Is `(reg_id, generation)` a live ring's control area?
    pub fn is_control(&self, reg_id: u32, generation: u32) -> bool {
        self.slots
            .iter()
            .any(|s| s.live.is_some_and(|r| r.ctrl == (reg_id, generation)))
    }
}

impl Default for RingTable {
    fn default() -> Self {
        Self::new()
    }
}

/// What one pass over a ring found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pass {
    Idle,
    Progress(u32),
    CqFull,
    Dead,
}

fn ring_reply(r: RingReply) -> Message {
    Message::with_header(0, 0, 0, None, &r.encode()).expect("a ring reply fits")
}

/// The entry's window range, for the in-pass conflict check.
#[derive(Clone, Copy)]
struct Claim {
    reg: (u32, u32),
    start: u64,
    end: u64,
    writes_window: bool,
}

impl DirectServer {
    /// `RING_OP_CREATE`.
    pub(super) fn ring_create<O: DirectOs>(
        &mut self,
        os: &mut O,
        msg: &Message,
        reply_cap: u64,
    ) -> Message {
        let mut rep = RingReply {
            epoch: self.epoch,
            ..RingReply::default()
        };
        let Some(req) = RingCreateRequest::decode(msg.as_slice()) else {
            self.rings.counters.refused_create += 1;
            rep.status = RING_STATUS_BAD_REQUEST;
            return ring_reply(rep);
        };
        let caller = os.caller(reply_cap);
        // Any right: the ring's entries are checked for their own right one by one.
        if let Err(st) = self.authorize(req.session, caller, 0) {
            self.rings.counters.refused_create += 1;
            rep.status = st;
            return ring_reply(rep);
        }
        let owner = caller.expect("authorize() checked the caller");
        if !ring_entries_ok(req.entries) || req.flags != 0 {
            self.rings.counters.refused_create += 1;
            rep.status = RING_STATUS_BAD_REQUEST;
            return ring_reply(rep);
        }
        let taken = self
            .rings
            .slots
            .iter()
            .any(|s| s.live.is_some_and(|r| r.session == req.session));
        let free = self.rings.slots.iter().position(|s| s.live.is_none());
        let Some(i) = free.filter(|_| !taken) else {
            self.rings.counters.refused_create += 1;
            rep.status = RING_STATUS_BUSY;
            return ring_reply(rep);
        };
        if self.rings.is_control(req.reg_id, req.reg_generation) {
            self.rings.counters.refused_create += 1;
            rep.status = RING_STATUS_BAD_CONTROL;
            return ring_reply(rep);
        }
        let base = match self.windows.resolve(
            os,
            Some(owner),
            req.reg_id,
            req.reg_generation,
            REG_DIR_BOTH,
            0,
            ring_bytes(req.entries) as u64,
        ) {
            Ok(r) => r.addr,
            Err(st) => {
                self.rings.counters.refused_create += 1;
                rep.status = if matches!(st, RegStatus::WrongDirection | RegStatus::OutOfRange) {
                    RING_STATUS_BAD_CONTROL
                } else {
                    DIRECT_STATUS_REG
                };
                rep.reg_status = st as u32;
                return ring_reply(rep);
            }
        };
        let generation = self.rings.slots[i].generation;
        let info = RingInfo {
            magic: RING_MAGIC,
            version: RING_VERSION,
            entries: req.entries,
            sq_offset: RING_SQ_OFFSET as u32,
            cq_offset: ring_cq_offset(req.entries) as u32,
            ring_id: i as u32 + 1,
            ring_generation: generation,
            session: req.session,
            epoch: self.epoch,
        };
        // The header page: the info record, every word zero, then LIVE last.
        os.ring_write(base, &[0u8; RING_SQ_OFFSET]);
        os.ring_write(base + H::INFO, &info.encode());
        os.ring_store(base + H::STATE, RING_STATE_LIVE);
        self.rings.slots[i].live = Some(Ring {
            owner,
            session: req.session,
            ctrl: (req.reg_id, req.reg_generation),
            base,
            entries: req.entries,
            sq_head: 0,
            cq_tail: 0,
        });
        self.rings.counters.created += 1;
        rep.status = RING_STATUS_OK;
        rep.ring_id = i as u32 + 1;
        rep.ring_generation = generation;
        rep.entries = req.entries;
        ring_reply(rep)
    }

    fn ring_index(&self, ring_id: u32, generation: u32) -> Option<usize> {
        let i = (ring_id as usize)
            .checked_sub(1)
            .filter(|&i| i < MAX_RINGS)?;
        let s = &self.rings.slots[i];
        (s.generation == generation && s.live.is_some()).then_some(i)
    }

    /// `RING_OP_DESTROY`: the owner tears its ring down; the reply carries the final indices.
    pub(super) fn ring_destroy<O: DirectOs>(
        &mut self,
        os: &mut O,
        msg: &Message,
        reply_cap: u64,
    ) -> Message {
        let mut rep = RingReply {
            epoch: self.epoch,
            ..RingReply::default()
        };
        let Some(req) = RingDestroyRequest::decode(msg.as_slice()) else {
            rep.status = RING_STATUS_BAD_REQUEST;
            return ring_reply(rep);
        };
        let Some(i) = self.ring_index(req.ring_id, req.ring_generation) else {
            rep.status = RING_STATUS_STALE_RING;
            return ring_reply(rep);
        };
        let r = self.rings.slots[i].live.expect("ring_index() checked it");
        if os.caller(reply_cap) != Some(r.owner) {
            rep.status = DIRECT_STATUS_NOT_OWNER;
            return ring_reply(rep);
        }
        self.ring_teardown(os, i, RING_REASON_DESTROYED);
        self.rings.counters.destroyed += 1;
        rep.status = RING_STATUS_OK;
        rep.ring_id = req.ring_id;
        rep.ring_generation = req.ring_generation;
        rep.entries = r.entries;
        rep.sq_head = r.sq_head;
        rep.cq_tail = r.cq_tail;
        ring_reply(rep)
    }

    /// Publish `DEAD` with the final indices (if the control area is still mapped), wake a waiting
    /// client, forget the ring.
    pub(super) fn ring_teardown<O: DirectOs>(&mut self, os: &mut O, i: usize, reason: u32) {
        let Some(r) = self.rings.slots[i].live.take() else {
            return;
        };
        self.rings.slots[i].generation = self.rings.slots[i].generation.wrapping_add(1).max(1);
        self.rings.counters.torn_down += 1;
        if reason == RING_REASON_POISON {
            self.rings.counters.poisoned += 1;
        }
        if reason != RING_REASON_CONTROL_LOST && self.windows.still_live(os, r.ctrl.0, r.ctrl.1) {
            os.ring_store(r.base + H::FINAL_SQ_HEAD, r.sq_head);
            os.ring_store(r.base + H::FINAL_CQ_TAIL, r.cq_tail);
            os.ring_store(r.base + H::REASON, reason);
            os.ring_store(r.base + H::STATE, RING_STATE_DEAD);
            os.ring_fence();
            if os.ring_swap(r.base + H::CLIENT_WAITING, 0) != 0 {
                os.ring_wake(r.base + H::CQ_TAIL);
                self.rings.counters.futex_wakes += 1;
            }
        }
    }

    /// Tear down every ring bound to session `s` (its close, reclaim or sweep).
    pub(super) fn rings_end_session<O: DirectOs>(&mut self, os: &mut O, s: SessionRef) {
        for i in 0..MAX_RINGS {
            if self.rings.slots[i].live.is_some_and(|r| r.session == s) {
                self.ring_teardown(os, i, RING_REASON_SESSION_ENDED);
            }
        }
    }

    /// Hosted tests: move ring `i`'s server indices (and the shared words) to `v`, to exercise
    /// 32-bit wraparound without 2^32 operations.
    #[cfg(test)]
    pub(super) fn ring_test_set_indices<O: DirectOs>(&mut self, os: &mut O, i: usize, v: u32) {
        if let Some(r) = self.rings.slots[i].live.as_mut() {
            r.sq_head = v;
            r.cq_tail = v;
            for w in [H::SQ_TAIL, H::SQ_HEAD, H::CQ_TAIL, H::CQ_HEAD] {
                os.ring_store(r.base + w, v);
            }
        }
    }

    /// The control registration of live ring `ring_id`.
    pub fn ring_control(&self, ring_id: u32) -> Option<(u32, u32)> {
        let i = (ring_id as usize)
            .checked_sub(1)
            .filter(|&i| i < MAX_RINGS)?;
        self.rings.slots[i].live.map(|r| r.ctrl)
    }

    pub fn has_rings(&self) -> bool {
        self.rings.live() != 0
    }

    /// One pass over every live ring. Returns whether any ring accepted an entry.
    pub fn poll_rings<O: DirectOs>(
        &mut self,
        os: &mut O,
        backend: &mut super::RamFsBackend,
    ) -> bool {
        let mut progressed = false;
        for i in 0..MAX_RINGS {
            if self.rings.slots[i].live.is_some()
                && matches!(self.ring_pass(os, backend, i), Pass::Progress(_))
            {
                progressed = true;
            }
        }
        progressed
    }

    /// Clear every ring's `backend_idle` (the server is awake: producers need not ring).
    pub fn rings_awake<O: DirectOs>(&mut self, os: &mut O) {
        for s in self.rings.slots {
            if let Some(r) = s.live {
                os.ring_store(r.base + H::BACKEND_IDLE, 0);
            }
        }
    }

    /// Before blocking: arm every ring (`backend_idle`, and `cq_space_wanted` for a ring stopped on
    /// a full CQ), fence, re-read. Returns true if the re-read found work: do not block.
    pub fn arm_rings<O: DirectOs>(&mut self, os: &mut O) -> bool {
        let mut work = false;
        for i in 0..MAX_RINGS {
            let Some(r) = self.rings.slots[i].live else {
                continue;
            };
            if !self.windows.still_live(os, r.ctrl.0, r.ctrl.1) {
                self.ring_teardown(os, i, RING_REASON_CONTROL_LOST);
                continue;
            }
            let pending = os.ring_load(r.base + H::SQ_TAIL).wrapping_sub(r.sq_head);
            let cq_full = pending != 0
                && r.cq_tail.wrapping_sub(os.ring_load(r.base + H::CQ_HEAD)) >= r.entries;
            if pending != 0 && !cq_full {
                // Work arrived since the pass: no need to arm at all.
                work = true;
                continue;
            }
            self.rings.counters.idle_arms += 1;
            if cq_full {
                self.race_point(os, r.base, RACE_CQ_BEFORE_ARM);
                os.ring_store(r.base + H::CQ_SPACE_WANTED, 1);
            } else {
                self.race_point(os, r.base, RACE_BEFORE_ARM);
            }
            os.ring_store(r.base + H::BACKEND_IDLE, 1);
            if !cq_full {
                self.race_point(os, r.base, RACE_AFTER_ARM);
            }
            os.ring_fence();
            // The `vfs-ring-nc-lost-wake` control: no re-read after arming.
            if cfg!(feature = "vfs-ring-nc-lost-wake") {
                continue;
            }
            let pending = os.ring_load(r.base + H::SQ_TAIL).wrapping_sub(r.sq_head);
            let room = r.cq_tail.wrapping_sub(os.ring_load(r.base + H::CQ_HEAD)) < r.entries;
            if pending != 0 && room {
                self.rings.counters.arm_found_work += 1;
                work = true;
            }
        }
        work
    }

    /// `vfs-ring-witness`: if the client asked for a pause at `point`, publish it and wait (bounded)
    /// for the client's go. Compiled to nothing otherwise.
    fn race_point<O: DirectOs>(&mut self, os: &mut O, base: usize, point: u32) {
        if !cfg!(any(test, feature = "vfs-ring-witness")) {
            return;
        }
        if os.ring_load(base + H::RACE_REQUEST) != point {
            return;
        }
        os.ring_store(base + H::RACE_REQUEST, 0);
        os.ring_store(base + H::RACE_PHASE, point);
        os.ring_fence();
        if os.ring_race_wait(base + H::RACE_GO, point) {
            self.rings.counters.race_pauses += 1;
        }
        os.ring_store(base + H::RACE_PHASE, 0);
    }

    /// One pass over ring `i`.
    pub(super) fn ring_pass<O: DirectOs>(
        &mut self,
        os: &mut O,
        backend: &mut super::RamFsBackend,
        i: usize,
    ) -> Pass {
        let Some(mut r) = self.rings.slots[i].live else {
            return Pass::Dead;
        };
        self.rings.counters.passes += 1;
        if !self.windows.still_live(os, r.ctrl.0, r.ctrl.1) {
            self.ring_teardown(os, i, RING_REASON_CONTROL_LOST);
            return Pass::Dead;
        }
        let sq_tail = os.ring_load(r.base + H::SQ_TAIL);
        let pending = sq_tail.wrapping_sub(r.sq_head);
        if pending > r.entries {
            self.ring_teardown(os, i, RING_REASON_POISON);
            return Pass::Dead;
        }
        if pending == 0 {
            return Pass::Idle;
        }
        let cq_head = os.ring_load(r.base + H::CQ_HEAD);
        let used = r.cq_tail.wrapping_sub(cq_head);
        if used > r.entries {
            self.ring_teardown(os, i, RING_REASON_POISON);
            return Pass::Dead;
        }
        let room = r.entries - used;
        if room == 0 {
            self.rings.counters.cq_full_stops += 1;
            return Pass::CqFull;
        }
        // Reserve, snapshot, accept.
        let n = pending.min(room).min(RING_BATCH as u32);
        let mask = r.entries - 1;
        let mut snap = [(Sqe::default(), false); RING_BATCH];
        for (k, s) in snap.iter_mut().take(n as usize).enumerate() {
            let idx = r.sq_head.wrapping_add(k as u32) & mask;
            let mut raw = [0u8; RING_SQE_BYTES];
            os.ring_read(
                r.base + RING_SQ_OFFSET + idx as usize * RING_SQE_BYTES,
                &mut raw,
            );
            *s = Sqe::decode(&raw);
        }
        let first = r.sq_head;
        let accepted_before = self.rings.counters.accepted;
        let completed_before = self.rings.counters.completed;
        r.sq_head = r.sq_head.wrapping_add(n);
        os.ring_store(r.base + H::SQ_HEAD, r.sq_head);
        self.rings.counters.accepted += n as u64;
        // Validate and execute each snapshot; one CQ entry each.
        let cq_base = r.base + ring_cq_offset(r.entries);
        let mut claims = [None::<Claim>; RING_BATCH];
        let mut checked = [(0u32, 0u32); LIVE_CACHE];
        let mut n_checked = 0usize;
        let mut posted = 0u32;
        for k in 0..n as usize {
            let (e, reserved_zero) = snap[k];
            let (status, value, claim) = self.ring_entry(
                os,
                backend,
                &r,
                e,
                reserved_zero,
                &claims[..k],
                &mut checked,
                &mut n_checked,
            );
            claims[k] = claim;
            let cqe = Cqe {
                tag: e.tag,
                status,
                value,
                sq_index: first.wrapping_add(k as u32),
            };
            if status != 0 {
                self.rings.counters.refused_entries += 1;
            }
            // The `vfs-ring-nc-drop-cqe` control: every 31st accepted entry gets no CQ entry.
            if cfg!(feature = "vfs-ring-nc-drop-cqe") && (accepted_before + k as u64 + 1) % 31 == 0
            {
                continue;
            }
            let slot = r.cq_tail.wrapping_add(posted) & mask;
            os.ring_write(cq_base + slot as usize * RING_CQE_BYTES, &cqe.encode());
            posted += 1;
            // The `vfs-ring-nc-dup-cqe` control: every 29th completion is posted twice, when the
            // CQ has room for the copy beside the slots this pass still owes.
            let remaining = n - k as u32 - 1;
            if cfg!(feature = "vfs-ring-nc-dup-cqe")
                && (completed_before + posted as u64) % 29 == 0
                && used + posted + remaining < r.entries
            {
                let slot = r.cq_tail.wrapping_add(posted) & mask;
                os.ring_write(cq_base + slot as usize * RING_CQE_BYTES, &cqe.encode());
                posted += 1;
            }
        }
        r.cq_tail = r.cq_tail.wrapping_add(posted);
        os.ring_store(r.base + H::CQ_TAIL, r.cq_tail);
        self.rings.counters.completed += posted as u64;
        self.rings.counters.batches += 1;
        self.rings.slots[i].live = Some(r);
        os.ring_fence();
        if os.ring_swap(r.base + H::CLIENT_WAITING, 0) != 0 {
            os.ring_wake(r.base + H::CQ_TAIL);
            self.rings.counters.futex_wakes += 1;
        }
        Pass::Progress(n)
    }

    /// Validate and execute one snapshot. Returns `(status, value, claim)`.
    #[allow(clippy::too_many_arguments)]
    fn ring_entry<O: DirectOs>(
        &mut self,
        os: &mut O,
        backend: &mut super::RamFsBackend,
        r: &Ring,
        e: Sqe,
        reserved_zero: bool,
        earlier: &[Option<Claim>],
        checked: &mut [(u32, u32); LIVE_CACHE],
        n_checked: &mut usize,
    ) -> (u32, u32, Option<Claim>) {
        if !reserved_zero || e.flags != SQE_F_EXPLICIT_OFFSET {
            return (CQE_STATUS_BAD_ENTRY, 0, None);
        }
        let (need, right) = match e.op {
            SQE_OP_NOP => return (0, 0, None),
            SQE_OP_READ => (REG_DIR_READ_INTO, SESSION_RIGHT_READ as u32),
            SQE_OP_WRITE => (REG_DIR_WRITE_FROM, SESSION_RIGHT_WRITE as u32),
            _ => return (CQE_STATUS_BAD_ENTRY, 0, None),
        };
        if e.len == 0 {
            return (CQE_STATUS_BAD_ENTRY, 0, None);
        }
        // The binding, on every entry: the same live session, its owner, the right.
        let handle = match self.authorize(r.session, Some(r.owner), right) {
            Ok(h) => h,
            Err(st) => return (st, 0, None),
        };
        let reg = (e.reg_id, e.reg_generation);
        if self.rings.is_control(reg.0, reg.1) {
            return (CQE_STATUS_CONTROL_AREA, 0, None);
        }
        let known = checked[..*n_checked].contains(&reg);
        let resolved = match self.windows.resolve_with(
            os,
            Some(r.owner),
            reg.0,
            reg.1,
            need,
            e.buf_offset as u64,
            e.len as u64,
            !known,
        ) {
            Ok(x) => x,
            Err(st) => return (DIRECT_STATUS_REG, st as u32, None),
        };
        if !known && *n_checked < LIVE_CACHE {
            checked[*n_checked] = reg;
            *n_checked += 1;
        }
        let claim = Claim {
            reg,
            start: e.buf_offset as u64,
            end: e.buf_offset as u64 + e.len as u64,
            writes_window: e.op == SQE_OP_READ,
        };
        let conflict = earlier.iter().flatten().any(|c| {
            c.reg == claim.reg
                && c.start < claim.end
                && claim.start < c.end
                && (c.writes_window || claim.writes_window)
        });
        if conflict {
            self.rings.counters.conflicts += 1;
            return (CQE_STATUS_CONFLICT, 0, None);
        }
        let window = os.window(resolved.addr, resolved.len);
        let at = e.file_offset as usize;
        let res = if e.op == SQE_OP_WRITE {
            backend.write_at(handle, at, window)
        } else {
            backend.read_at(handle, at, window)
        };
        match res {
            Ok(n) => {
                self.rings.counters.window_bytes += n as u64;
                (0, n as u32, Some(claim))
            }
            Err(err) => (status_of(err), 0, Some(claim)),
        }
    }
}
