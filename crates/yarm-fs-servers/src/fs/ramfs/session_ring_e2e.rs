// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

// VFS-RING1 — the production client (`yarm_user_rt::file_ring`: `BufPool`, `Lease`, `RingQueue`)
// against the production server (`DirectServer` + `session_ring.rs`) in one process: the server's
// window range is real heap memory and the client's windows ARE those bytes (in a live system two
// mappings of one object). Real atomics, no syscall: the client runs `offline` (a doorbell is
// counted, a ring RPC is the server's `handle` called directly).

use crate::common::regio::{Probe, REG_WINDOW_STRIDE};
use core::sync::atomic::{AtomicU32, Ordering};
use yarm_ipc_abi::ring_abi::*;
use yarm_user_rt::file_ring::{BufPool, Completion, LeaseError, RingError, RingQueue};
use yarm_user_rt::file_session::{DirectFile, Window};

const WINDOWS: usize = MAX_WINDOWS;

struct Shm {
    _mem: Vec<u64>,
    base: usize,
    callers: BTreeMap<u64, Owner>,
    queue: Vec<(u64, u64)>,
    live_caps: Vec<u64>,
    dead: Vec<Owner>,
    wakes: usize,
}

impl Shm {
    fn new() -> Self {
        let bytes = WINDOWS * REG_WINDOW_STRIDE + 4096;
        let mem = std::vec![0u64; bytes / 8];
        let base = (mem.as_ptr() as usize + 4095) & !4095;
        let mut callers = BTreeMap::new();
        callers.insert(
            1,
            Owner {
                tgid: 1,
                incarnation: 1,
            },
        );
        callers.insert(2, VFS);
        callers.insert(3, C);
        callers.insert(4, D);
        Self {
            _mem: mem,
            base,
            callers,
            queue: Vec::new(),
            live_caps: Vec::new(),
            dead: Vec::new(),
            wakes: 0,
        }
    }
    fn win(&self, index: usize) -> usize {
        self.base + index * REG_WINDOW_STRIDE
    }
    fn at(addr: usize) -> &'static AtomicU32 {
        // SAFETY: test memory owned by `Shm`, alive for the test; 4-byte aligned header words.
        unsafe { &*(addr as *const AtomicU32) }
    }
}

impl RegOs for Shm {
    fn probe_region(&mut self, _w: usize, _l: usize, _wr: bool) -> Result<Option<Probe>, ()> {
        Ok(self.queue.pop().map(|(cap, len)| {
            self.live_caps.push(cap);
            Probe::Region { cap, len }
        }))
    }
    fn read_ticket(&mut self, window: usize) -> u64 {
        // SAFETY: inside the test memory.
        unsafe { core::ptr::read_volatile(window as *const u64) }
    }
    fn release_region(&mut self, cap: u64) {
        self.live_caps.retain(|c| *c != cap);
    }
    fn cap_live(&mut self, cap: u64) -> bool {
        self.live_caps.contains(&cap)
    }
    fn alive(&mut self, owner: Owner) -> bool {
        !self.dead.contains(&owner)
    }
}

impl RingOs for Shm {
    fn ring_load(&mut self, addr: usize) -> u32 {
        Self::at(addr).load(Ordering::Acquire)
    }
    fn ring_store(&mut self, addr: usize, v: u32) {
        Self::at(addr).store(v, Ordering::Release)
    }
    fn ring_swap(&mut self, addr: usize, v: u32) -> u32 {
        Self::at(addr).swap(v, Ordering::AcqRel)
    }
    fn ring_fence(&mut self) {
        core::sync::atomic::fence(Ordering::SeqCst);
    }
    fn ring_read(&mut self, addr: usize, out: &mut [u8]) {
        let n = out.len();
        out.copy_from_slice(self.window(addr, n));
    }
    fn ring_write(&mut self, addr: usize, data: &[u8]) {
        self.window(addr, data.len()).copy_from_slice(data);
    }
    fn ring_wake(&mut self, _addr: usize) {
        self.wakes += 1;
    }
    fn ring_race_wait(&mut self, _addr: usize, _value: u32) -> bool {
        false
    }
}

impl DirectOs for Shm {
    fn caller(&mut self, reply_cap: u64) -> Option<Owner> {
        self.callers.get(&reply_cap).copied()
    }
    fn window(&mut self, addr: usize, len: usize) -> &mut [u8] {
        // SAFETY: a range inside the test memory the registration table resolved.
        unsafe { core::slice::from_raw_parts_mut(addr as *mut u8, len) }
    }
}

struct World {
    srv: DirectServer,
    os: Shm,
    fs: RamFsBackend,
    file: DirectFile,
    next_index: usize,
    /// VFS-FORK1 helpers: server slots bound through `reg` (the server binds the first free one).
    used: [bool; WINDOWS],
}

fn world(rights: u32) -> World {
    let mut fs = RamFsBackend::new();
    fs.create_file(b"/ram/f").expect("file");
    let h = fs.open_path(b"/ram/f").expect("open");
    let content: Vec<u8> = (0..300u32).map(|i| (i * 7 + 1) as u8).collect();
    fs.write_bytes(h, &content).expect("seed");
    fs.close_fd(h).expect("close");
    let mut os = Shm::new();
    let mut srv = DirectServer::new_at(0xE7, os.base);
    let trust =
        Message::with_header(0, VFS_BACKEND_OP_TRUST_VFS, 0, None, &VFS.tgid.to_le_bytes())
            .unwrap();
    srv.handle(&mut os, &mut fs, &trust, 1).unwrap();
    let (b, n) = SessionOpenRequest {
        owner_tgid: C.tgid,
        owner_incarnation: C.incarnation,
        rights,
        path: b"/ram/f",
    }
    .encode()
    .unwrap();
    let m = Message::with_header(0, VFS_BACKEND_OP_SESSION_OPEN, 0, None, &b[..n]).unwrap();
    let r = srv.handle(&mut os, &mut fs, &m, 2).unwrap();
    let (c, data) = VfsCompletion::decode(r.as_slice()).unwrap();
    assert_eq!(c.status, 0);
    let grant = SessionGrant::decode(data).unwrap();
    let file = DirectFile {
        vfs_send: 0,
        reply_ep: 0,
        vfs_fd: 9,
        grant: SessionGrant {
            epoch: srv.epoch(),
            ..grant
        },
        backend: 0,
        len_at_open: 300,
    };
    World {
        srv,
        os,
        fs,
        file,
        next_index: 0,
        used: [false; WINDOWS],
    }
}

impl World {
    /// Register `len` bytes as C (the ticket goes into the shared bytes, as the client does).
    fn register(&mut self, len: u64) -> Window {
        let begin = RegBeginRequest {
            request_id: 1,
            direction: REG_DIR_READ_INTO | REG_DIR_WRITE_FROM,
            len,
        };
        let m = Message::with_header(0, DIRECT_OP_REG_BEGIN, 0, None, &begin.encode()).unwrap();
        let b = RegBeginReply::decode(
            self.srv
                .handle(&mut self.os, &mut self.fs, &m, 3)
                .unwrap()
                .as_slice(),
        )
        .unwrap();
        let va = self.os.win(self.next_index);
        self.next_index += 1;
        // SAFETY: test memory.
        unsafe { core::ptr::write_volatile(va as *mut u64, b.ticket) };
        let cap = 200 + self.next_index as u64;
        self.os.queue.push((cap, len));
        let commit = RegCommitRequest {
            request_id: 2,
            _reserved0: 0,
            ticket: b.ticket,
        };
        let m = Message::with_header(0, DIRECT_OP_REG_COMMIT, 0, None, &commit.encode()).unwrap();
        let r = RegReply::decode(
            self.srv
                .handle(&mut self.os, &mut self.fs, &m, 3)
                .unwrap()
                .as_slice(),
        )
        .unwrap();
        assert_eq!(r.status, RegStatus::Ok as u32);
        Window::forged(va, len as usize, cap, r.reg_id, r.generation)
    }

    fn ring(&mut self, entries: u32) -> RingQueue {
        let ctrl = self.register(16384);
        let req = RingCreateRequest {
            session: self.file.grant.session,
            reg_id: ctrl.reg_id,
            reg_generation: ctrl.generation,
            entries,
            flags: 0,
        };
        let m = Message::with_header(0, RING_OP_CREATE, 0, None, &req.encode()).unwrap();
        let rep = RingReply::decode(
            self.srv
                .handle(&mut self.os, &mut self.fs, &m, 3)
                .unwrap()
                .as_slice(),
        )
        .unwrap();
        assert_eq!(rep.status, RING_STATUS_OK);
        // SAFETY: the control window the server just bound.
        let mut q = unsafe { RingQueue::adopt(&self.file, ctrl, entries, rep) }
            .map_err(|(e, _)| e)
            .unwrap();
        q.offline = true;
        q
    }

    fn pass(&mut self) -> bool {
        self.srv.poll_rings(&mut self.os, &mut self.fs)
    }
}

fn fb(i: usize) -> u8 {
    (i as u32 * 7 + 1) as u8
}

#[test]
fn e2e_a_batch_moves_bytes_and_every_lease_comes_back_once() {
    let mut w = world(3);
    let mut q = w.ring(32);
    let mut pool = BufPool::new(1);
    let win = pool.add(w.register(16384)).unwrap();
    // Eight 32-byte reads into disjoint exclusive ranges, file offsets 0, 32, ...; and one write
    // from a ninth range.
    for k in 0..8u32 {
        let l = pool.lease(win, k * 32, 32, true).unwrap();
        q.submit(&pool, SQE_OP_READ, l, (k * 32) as u64).unwrap();
    }
    let mut src = pool.lease(win, 4096, 4, true).unwrap();
    pool.bytes_mut(&mut src).unwrap().copy_from_slice(&[1, 2, 3, 4]);
    let wtag = q.submit(&pool, SQE_OP_WRITE, src, 290).unwrap();
    assert_eq!(q.in_flight(), 9);
    assert_eq!(q.unaccepted(), 9, "written, not yet published: the backend sees none");
    assert!(!w.pass());
    q.publish().unwrap();
    assert_eq!(q.stats.bells_skipped, 1, "the backend was not armed: no doorbell");
    assert!(w.pass());
    let mut got = Vec::new();
    q.reap(|c: Completion| got.push(c));
    assert_eq!(got.len(), 9);
    for c in got {
        assert_eq!((c.status, c.accepted), (0, true));
        if c.tag == wtag {
            assert_eq!(c.value, 4);
        } else {
            assert_eq!(c.value, 32);
            let off = c.lease.off as usize;
            assert_eq!(
                pool.bytes(&c.lease).unwrap().to_vec(),
                (off..off + 32).map(fb).collect::<Vec<_>>()
            );
        }
        pool.release(c.lease).unwrap();
    }
    assert_eq!(pool.outstanding(), 0);
    assert_eq!(q.stats.doorbells, 0);
    // The write landed: read it back through the ring.
    let l = pool.lease(win, 8000, 10, true).unwrap();
    q.submit(&pool, SQE_OP_READ, l, 290).unwrap();
    q.publish().unwrap();
    w.pass();
    let mut back = None;
    q.reap(|c| back = Some(c));
    let c = back.unwrap();
    assert_eq!(
        pool.bytes(&c.lease).unwrap().to_vec(),
        [1, 2, 3, 4, fb(294), fb(295), fb(296), fb(297), fb(298), fb(299)]
    );
}

#[test]
fn e2e_in_flight_ranges_cannot_be_reused_released_or_unregistered() {
    let mut w = world(3);
    let mut q = w.ring(8);
    let mut pool = BufPool::new(1);
    let win = pool.add(w.register(8192)).unwrap();
    let l = pool.lease(win, 100, 200, true).unwrap();
    let tag = q.submit(&pool, SQE_OP_READ, l, 0).unwrap();
    // Overlapping exclusive and shared leases are refused while the read is in flight.
    assert_eq!(pool.lease(win, 250, 10, true), Err(LeaseError::Overlap));
    assert_eq!(pool.lease(win, 299, 1, false), Err(LeaseError::Overlap));
    assert!(pool.lease(win, 300, 10, true).is_ok(), "adjacent is fine");
    assert!(pool.take_window(win).is_none(), "cannot unregister under I/O");
    // A READ into a shared (read-only) lease is refused at submission.
    let shared = pool.lease(win, 1000, 10, false).unwrap();
    let (e, shared) = q.submit(&pool, SQE_OP_READ, shared, 0).unwrap_err();
    assert_eq!(e, RingError::BadLease);
    // Shared leases may overlap each other (two writes from one source).
    let shared2 = pool.lease(win, 1005, 10, false).unwrap();
    q.publish().unwrap();
    w.pass();
    let mut back = None;
    q.reap(|c| back = Some(c));
    let c = back.unwrap();
    assert_eq!((c.tag, c.value), (tag, 200));
    // A lease of another pool is refused.
    let mut other = BufPool::new(2);
    let ow = other.add(w.register(4096)).unwrap();
    let foreign = other.lease(ow, 0, 8, true).unwrap();
    assert_eq!(
        q.submit(&pool, SQE_OP_READ, foreign, 0).unwrap_err().0,
        RingError::BadLease
    );
    for l in [c.lease, shared, shared2] {
        pool.release(l).unwrap();
    }
    // One lease (300..310) still out: the window still cannot go.
    assert!(pool.take_window(win).is_none());
}

#[test]
fn e2e_backpressure_reverse_bell_and_exact_accounting() {
    let mut w = world(3);
    let mut q = w.ring(4);
    let mut pool = BufPool::new(1);
    let win = pool.add(w.register(16384)).unwrap();
    let mut submit = |q: &mut RingQueue, pool: &mut BufPool, k: u32| {
        let l = pool.lease(win, k * 64, 64, true).unwrap();
        q.submit(pool, SQE_OP_READ, l, k as u64).map(|_| ())
    };
    for k in 0..4 {
        submit(&mut q, &mut pool, k).unwrap();
    }
    q.publish().unwrap();
    w.pass();
    // CQ full, undrained. Four more fit in the SQ; a ninth does not.
    for k in 4..8 {
        submit(&mut q, &mut pool, k).unwrap();
    }
    let l = pool.lease(win, 8 * 64, 64, true).unwrap();
    let (e, l) = q.submit(&pool, SQE_OP_READ, l, 0).unwrap_err();
    assert_eq!(e, RingError::Full);
    pool.release(l).unwrap();
    q.publish().unwrap();
    assert!(!w.pass(), "CQ full: nothing accepted");
    assert!(!w.srv.arm_rings(&mut w.os));
    // The client drains; the backend asked for space: exactly one reverse doorbell.
    let mut n = 0;
    let mut seen = std::collections::BTreeSet::new();
    let mut sink = |c: Completion| {
        assert!(seen.insert(c.tag));
        n += 1;
        pool.release(c.lease).unwrap();
    };
    q.reap(&mut sink);
    assert_eq!(q.stats.reverse_bells, 1);
    w.srv.rings_awake(&mut w.os);
    assert!(w.pass());
    q.reap(&mut sink);
    assert_eq!(n, 8);
    let k = w.srv.rings.counters;
    assert_eq!((k.accepted, k.completed), (8, 8));
    assert_eq!(q.stats.unknown_cqes + q.stats.missing, 0);
}

#[test]
fn e2e_the_idle_flag_decides_the_doorbell_and_bell_per_op_ignores_it() {
    let mut w = world(3);
    let mut q = w.ring(8);
    let mut pool = BufPool::new(1);
    let win = pool.add(w.register(4096)).unwrap();
    // The backend armed (about to block): the next publish rings once and clears the flag.
    assert!(!w.srv.arm_rings(&mut w.os));
    let l = pool.lease(win, 0, 8, true).unwrap();
    q.submit(&pool, SQE_OP_READ, l, 0).unwrap();
    q.publish().unwrap();
    assert_eq!(q.stats.doorbells, 1);
    assert_eq!(q.header(RingHeader::BACKEND_IDLE), 0);
    let l = pool.lease(win, 8, 8, true).unwrap();
    q.submit(&pool, SQE_OP_READ, l, 0).unwrap();
    q.publish().unwrap();
    assert_eq!((q.stats.doorbells, q.stats.bells_skipped), (1, 1));
    // The control's behaviour: a doorbell per publish, flag or not.
    q.bell_always = true;
    let l = pool.lease(win, 16, 8, true).unwrap();
    q.submit(&pool, SQE_OP_READ, l, 0).unwrap();
    q.publish().unwrap();
    assert_eq!(q.stats.doorbells, 2);
    w.pass();
    let mut n = 0;
    q.reap(|_| n += 1);
    assert_eq!(n, 3);
}

#[test]
fn e2e_close_with_entries_outstanding_returns_every_lease_once() {
    let mut w = world(3);
    let mut q = w.ring(8);
    let mut pool = BufPool::new(1);
    let win = pool.add(w.register(4096)).unwrap();
    for k in 0..3u32 {
        let l = pool.lease(win, k * 16, 16, true).unwrap();
        q.submit(&pool, SQE_OP_READ, l, 0).unwrap();
        q.publish().unwrap();
        if k == 0 {
            w.pass();
        }
    }
    // VFS closes the session with two entries unaccepted.
    let close = yarm_ipc_abi::vfs_abi::ReadWriteArgs {
        fd: session_handle(w.file.grant.session),
        buf_ptr: 0,
        len: 0,
    };
    let m = Message::with_header(0, VFS_OP_CLOSE, 0, None, &close.encode()).unwrap();
    w.srv.handle(&mut w.os, &mut w.fs, &m, 2).unwrap();
    let mut out = Vec::new();
    q.reap(|c| out.push((c.accepted, c.status)));
    assert_eq!(out, [(true, 0), (false, u32::MAX), (false, u32::MAX)]);
    assert_eq!((q.stats.canceled, q.stats.missing), (2, 0));
    let l = pool.lease(win, 512, 8, true).unwrap();
    assert_eq!(
        q.submit(&pool, SQE_OP_READ, l, 0).unwrap_err().0,
        RingError::Dead
    );
}

#[test]
fn e2e_a_dropped_queue_quarantines_its_in_flight_ranges() {
    let mut w = world(3);
    let mut q = w.ring(8);
    let mut pool = BufPool::new(1);
    let win = pool.add(w.register(4096)).unwrap();
    let l = pool.lease(win, 0, 64, true).unwrap();
    q.submit(&pool, SQE_OP_READ, l, 0).unwrap();
    q.publish().unwrap();
    drop(q); // offline: the destroy cannot be confirmed
    assert_eq!(pool.outstanding(), 1, "the in-flight range stays leased");
    assert_eq!(pool.lease(win, 32, 8, true), Err(LeaseError::Overlap));
    assert!(pool.take_window(win).is_none());
    // The backend still holds the ring until the session ends (VFS close / owner reclaim).
    assert_eq!(w.srv.rings.live(), 1);
}

#[test]
fn e2e_destroy_settles_posted_and_unaccepted_entries() {
    let mut w = world(3);
    let mut q = w.ring(8);
    let mut pool = BufPool::new(1);
    let win = pool.add(w.register(4096)).unwrap();
    for k in 0..2u32 {
        let l = pool.lease(win, k * 16, 16, true).unwrap();
        q.submit(&pool, SQE_OP_READ, l, 0).unwrap();
    }
    q.publish().unwrap();
    w.pass();
    let l = pool.lease(win, 64, 16, true).unwrap();
    q.submit(&pool, SQE_OP_READ, l, 0).unwrap();
    q.publish().unwrap();
    // The owner's destroy RPC, served directly; then the client settles.
    let d = RingDestroyRequest {
        ring_id: q.ring_id,
        ring_generation: q.ring_generation,
    };
    let m = Message::with_header(0, RING_OP_DESTROY, 0, None, &d.encode()).unwrap();
    let rep =
        RingReply::decode(w.srv.handle(&mut w.os, &mut w.fs, &m, 3).unwrap().as_slice()).unwrap();
    assert_eq!((rep.status, rep.sq_head), (RING_STATUS_OK, 2));
    let mut out = Vec::new();
    let ctrl = q
        .destroy(|c| out.push(c.accepted))
        .map_err(|(e, _)| e)
        .unwrap();
    assert_eq!(out, [true, true, false]);
    assert_eq!(ctrl.reg_id, 1);
}

#[test]
fn e2e_after_fork_the_queue_refuses_everything() {
    let mut w = world(3);
    let mut q = w.ring(8);
    let mut pool = BufPool::new(1);
    let win = pool.add(w.register(4096)).unwrap();
    // A lease held across the fork (the witness's LIFE_FORK does the same).
    let l = pool.lease(win, 0, 8, true).unwrap();
    q.simulate_fork();
    pool.window_mut(win).unwrap().simulate_fork();
    // VFS-FORK1: a new lease of the pre-fork window is refused too.
    assert_eq!(pool.lease(win, 64, 8, true), Err(LeaseError::Forked));
    let (e, l) = q.submit(&pool, SQE_OP_READ, l, 0).unwrap_err();
    assert_eq!(e, RingError::Forked);
    assert_eq!(q.publish(), Err(RingError::Forked));
    assert_eq!(q.reap(|_| ()), 0);
    pool.release(l).unwrap();
    assert_eq!(w.srv.rings.counters.accepted, 0);
}

#[test]
fn e2e_a_duplicate_or_forged_completion_is_detected_not_delivered() {
    let mut w = world(3);
    let mut q = w.ring(8);
    let mut pool = BufPool::new(1);
    let win = pool.add(w.register(4096)).unwrap();
    let l = pool.lease(win, 0, 8, true).unwrap();
    let tag = q.submit(&pool, SQE_OP_READ, l, 0).unwrap();
    q.publish().unwrap();
    w.pass();
    // Post a second CQE with the same tag, as a buggy backend would.
    let ctrl_va = w.os.win(0);
    let cq = ctrl_va + ring_cq_offset(8);
    let dup = Cqe {
        tag,
        status: 0,
        value: 8,
        sq_index: 0,
    };
    w.os.window(cq + RING_CQE_BYTES, RING_CQE_BYTES)
        .copy_from_slice(&dup.encode());
    Shm::at(ctrl_va + RingHeader::CQ_TAIL).store(2, Ordering::Release);
    let mut n = 0;
    q.reap(|c| {
        n += 1;
        pool.release(c.lease).unwrap();
    });
    assert_eq!((n, q.stats.unknown_cqes), (1, 1));
}

#[test]
fn e2e_a_completion_missing_below_the_final_head_is_counted() {
    let mut w = world(3);
    let mut q = w.ring(8);
    let mut pool = BufPool::new(1);
    let win = pool.add(w.register(4096)).unwrap();
    let l = pool.lease(win, 0, 8, true).unwrap();
    q.submit(&pool, SQE_OP_READ, l, 0).unwrap();
    q.publish().unwrap();
    // A backend that accepted the entry and died without posting: final sq_head 1, cq_tail 0.
    let ctrl_va = w.os.win(0);
    for (o, v) in [
        (RingHeader::FINAL_SQ_HEAD, 1),
        (RingHeader::FINAL_CQ_TAIL, 0),
        (RingHeader::STATE, RING_STATE_DEAD),
    ] {
        Shm::at(ctrl_va + o).store(v, Ordering::Release);
    }
    let mut out = Vec::new();
    q.reap(|c| out.push(c.accepted));
    assert_eq!(out, [true]);
    assert_eq!(q.stats.missing, 1);
}

// ── VFS-FORK1: registered windows across fork ──────────────────────────────────────────────────
// The production client calls (`DirectFile::register_via`, `read_window_via`, `write_window_via`,
// `unregister_via`, `RingQueue::create_via`) against this server through `Wire`. A fork is
// simulated per object (`simulate_fork`: its stamp no longer matches the runtime's epoch), so
// these tests never move the process-wide epoch (yarm-user-rt's `tests/fork_epoch.rs` does, in
// its own process). In a live system the stale side's bytes have diverged from the backend's
// mapping; here the memory is shared, so each test checks that nothing reached the backend at
// all: no call, no counter, no file byte, no cursor move.

use yarm_user_rt::file_session::{DirectCall, RegBuf, SessionError, TransferCost};
use yarm_user_rt::syscall::{ReceivedMessage, fork_epoch};

struct Wire<'a> {
    srv: &'a mut DirectServer,
    os: &'a mut Shm,
    fs: &'a mut RamFsBackend,
    reply_cap: u64,
    calls: u32,
    regions: u32,
}

impl DirectCall for Wire<'_> {
    fn call(&mut self, _send: u64, _reply: u64, m: &Message) -> Result<ReceivedMessage, SessionError> {
        self.calls += 1;
        let r = self
            .srv
            .handle(self.os, self.fs, m, self.reply_cap)
            .ok_or(SessionError::Ipc)?;
        Ok(ReceivedMessage {
            message: r,
            reply_cap: None,
            transferred_cap: None,
            sender_tid: 0,
        })
    }
    fn send_region(&mut self, _admin: u64, cap: u64, len: usize) -> Result<(), SessionError> {
        self.regions += 1;
        self.os.queue.push((cap, len as u64));
        Ok(())
    }
}

const FK_OFF: u64 = 100;

fn pat(seed: u8, n: usize) -> Vec<u8> {
    (0..n).map(|i| seed.wrapping_add((i as u8).wrapping_mul(3))).collect()
}

impl World {
    fn wire(&mut self) -> Wire<'_> {
        Wire {
            srv: &mut self.srv,
            os: &mut self.os,
            fs: &mut self.fs,
            reply_cap: 3,
            calls: 0,
            regions: 0,
        }
    }

    /// Fresh object memory (mapped "now"), at the server slot the next registration binds.
    fn buf(&mut self, len: usize) -> RegBuf {
        let index = (0..WINDOWS).find(|i| !self.used[*i]).expect("a free slot");
        self.next_index += 1;
        let cap = 500 + self.next_index as u64;
        // SAFETY: test memory, stamped with the epoch as it is now.
        unsafe { RegBuf::adopt(self.os.win(index), len, cap, fork_epoch()) }
    }

    fn try_reg(&mut self, buf: RegBuf) -> (Result<Window, (SessionError, RegBuf)>, u32, u32) {
        let f = self.file;
        let mut t = self.wire();
        // SAFETY: test memory.
        let r = unsafe { f.register_via(&mut t, 0, buf, REG_DIR_READ_INTO | REG_DIR_WRITE_FROM) };
        let (calls, regions) = (t.calls, t.regions);
        if let Ok(w) = &r {
            self.used[w.reg_id as usize - 1] = true;
        }
        (r, calls, regions)
    }

    fn reg(&mut self, len: usize) -> Window {
        let b = self.buf(len);
        self.try_reg(b).0.map_err(|(e, _)| e).unwrap()
    }

    fn unreg(&mut self, win: Window) -> RegBuf {
        let f = self.file;
        let id = win.reg_id as usize;
        let b = f.unregister_via(&mut self.wire(), win).map_err(|(e, _)| e).unwrap();
        self.used[id - 1] = false;
        b
    }

    /// (result, calls that reached the backend).
    fn wio(&mut self, write: bool, win: &mut Window, at: Option<u64>, reply_cap: u64) -> (Result<usize, SessionError>, u32) {
        let f = self.file;
        let mut t = self.wire();
        t.reply_cap = reply_cap;
        let mut cost = TransferCost::default();
        let r = if write {
            f.write_window_via(&mut t, win, 0, 64, at, &mut cost)
        } else {
            f.read_window_via(&mut t, win, 0, 64, at, &mut cost)
        };
        (r, t.calls)
    }

    /// An inline READ served directly (`None`: at the cursor, which advances).
    fn inline_read(&mut self, at: Option<u64>, n: u32) -> Vec<u8> {
        let io = DirectIo {
            session: self.file.grant.session,
            flags: if at.is_some() { DIRECT_F_EXPLICIT_OFFSET } else { 0 },
            len: n,
            offset: at.unwrap_or(0),
        };
        let m = Message::with_header(0, DIRECT_OP_READ, 0, None, &io.encode()).unwrap();
        let r = self.srv.handle(&mut self.os, &mut self.fs, &m, 3).unwrap();
        let (c, data) = VfsCompletion::decode(r.as_slice()).unwrap();
        assert_eq!(c.status, 0);
        data.to_vec()
    }

    fn file_at(&mut self, at: u64, n: u32) -> Vec<u8> {
        self.inline_read(Some(at), n)
    }

    /// Where the session cursor is, as 0 or 64 (or `None`); moves it by 8.
    fn cursor_at(&mut self) -> Option<u64> {
        let (at0, at64) = (self.file_at(0, 8), self.file_at(64, 8));
        let c = self.inline_read(None, 8);
        match (c == at0, c == at64) {
            (true, false) => Some(0),
            (false, true) => Some(64),
            _ => None,
        }
    }

    fn fresh_ring(&mut self, entries: u32) -> RingQueue {
        let ctrl = self.reg(16384);
        let f = self.file;
        let mut q = RingQueue::create_via(&mut self.wire(), &f, ctrl, entries)
            .map_err(|(e, _)| e)
            .unwrap();
        q.offline = true;
        q
    }

    /// The owner's ring destroy RPC served directly; then the client's settle.
    fn destroy(&mut self, q: RingQueue) -> Window {
        let d = RingDestroyRequest {
            ring_id: q.ring_id,
            ring_generation: q.ring_generation,
        };
        let m = Message::with_header(0, RING_OP_DESTROY, 0, None, &d.encode()).unwrap();
        self.srv.handle(&mut self.os, &mut self.fs, &m, 3).unwrap();
        q.destroy(|_| ()).map_err(|(e, _)| e).unwrap()
    }
}

#[test]
fn fork_a_before_the_fork_registered_read_and_write_are_exact() {
    let mut w = world(3);
    let mut win = w.reg(4096);
    win.bytes_mut()[..64].copy_from_slice(&pat(0xA1, 64));
    assert_eq!(w.wio(true, &mut win, Some(FK_OFF), 3), (Ok(64), 1));
    assert_eq!(w.file_at(FK_OFF, 64), pat(0xA1, 64));
    win.bytes_mut()[..64].fill(0);
    assert_eq!(w.wio(false, &mut win, Some(FK_OFF), 3), (Ok(64), 1));
    assert_eq!(&win.bytes()[..64], &pat(0xA1, 64)[..]);
    assert_eq!((w.srv.counters.reg_writes, w.srv.counters.reg_reads), (1, 1));
    assert_eq!(w.srv.counters.window_bytes, 128);
    assert!(win.is_current());
}

#[test]
fn fork_b_parent_write_after_fork_is_refused_before_the_backend() {
    let mut w = world(3);
    let mut win = w.reg(4096);
    let before = w.file_at(FK_OFF, 64);
    win.bytes_mut()[..64].copy_from_slice(&pat(0x37, 64));
    win.simulate_fork();
    assert!(!win.is_current());
    // The parent's new bytes; a registered WRITE, explicit and at the cursor.
    win.bytes_mut()[..64].copy_from_slice(&pat(0xC5, 64));
    let k0 = w.srv.counters;
    assert_eq!(w.wio(true, &mut win, Some(FK_OFF), 3), (Err(SessionError::Forked), 0));
    assert_eq!(w.wio(true, &mut win, None, 3), (Err(SessionError::Forked), 0));
    assert_eq!(w.srv.counters, k0, "nothing reached the backend");
    assert_eq!(w.file_at(FK_OFF, 64), before, "the file is unchanged");
    assert_eq!(w.file_at(0, 64), pat_file(0, 64), "the cursor WRITE wrote nothing");
    assert_eq!(w.cursor_at(), Some(0), "the cursor did not move");
    assert_eq!(&win.bytes()[..64], &pat(0xC5, 64)[..], "the window is the caller's still");
    // The caller still owns the registration and can drop it.
    let b = w.unreg(win);
    assert!(!b.is_current());
    assert_eq!(w.srv.windows.bound_count(), 0);
}

fn pat_file(at: usize, n: usize) -> Vec<u8> {
    (at..at + n).map(fb).collect()
}

#[test]
fn fork_c_parent_read_after_fork_is_refused_and_keeps_the_sentinel() {
    let mut w = world(3);
    let mut win = w.reg(4096);
    win.simulate_fork();
    win.bytes_mut()[..64].copy_from_slice(&pat(0x5A, 64));
    let k0 = w.srv.counters;
    assert_eq!(w.wio(false, &mut win, Some(FK_OFF), 3), (Err(SessionError::Forked), 0));
    assert_eq!(w.wio(false, &mut win, None, 3), (Err(SessionError::Forked), 0));
    assert_eq!(&win.bytes()[..64], &pat(0x5A, 64)[..], "the sentinel is intact");
    assert_eq!(w.srv.counters, k0);
    assert_eq!(w.cursor_at(), Some(0));
}

#[test]
fn fork_d_a_child_using_inherited_registrations_never_reaches_the_backend() {
    let mut w = world(3);
    let mut win = w.reg(4096);
    // The child: another process (another owner) holding a copy of the window value.
    win.simulate_fork();
    let k0 = w.srv.counters;
    assert_eq!(w.wio(true, &mut win, Some(FK_OFF), 4), (Err(SessionError::Forked), 0));
    assert_eq!(w.wio(false, &mut win, Some(FK_OFF), 4), (Err(SessionError::Forked), 0));
    assert_eq!(w.srv.counters.refused_owner, k0.refused_owner, "refused locally, not NOT_OWNER");
    assert_eq!(w.srv.counters, k0);
    assert_eq!(w.file_at(FK_OFF, 64), pat_file(FK_OFF as usize, 64));
}

#[test]
fn fork_e_fresh_registration_after_fork_moves_exact_bytes_both_ways() {
    let mut w = world(3);
    // A buffer mapped before the fork cannot be registered: refused before any call, returned.
    let mut old = w.buf(4096);
    old.simulate_fork();
    let (va, len, cap) = (old.va, old.len, old.cap);
    let (r, calls, regions) = w.try_reg(old);
    let (e, back) = r.unwrap_err();
    assert_eq!((e, calls, regions), (SessionError::Forked, 0, 0));
    assert_eq!((back.va, back.len, back.cap), (va, len, cap));
    assert!(!back.is_current(), "a refusal never refreshes the stamp");
    assert!(w.os.queue.is_empty() && w.srv.windows.bound_count() == 0);
    // Fresh memory registers and carries the new bytes exactly, synchronously ...
    let mut win = w.reg(4096);
    win.bytes_mut()[..64].copy_from_slice(&pat(0xC5, 64));
    assert_eq!(w.wio(true, &mut win, Some(FK_OFF), 3), (Ok(64), 1));
    assert_eq!(w.file_at(FK_OFF, 64), pat(0xC5, 64));
    win.bytes_mut()[..64].copy_from_slice(&pat(0x5A, 64));
    assert_eq!(w.wio(false, &mut win, Some(FK_OFF), 3), (Ok(64), 1));
    assert_eq!(&win.bytes()[..64], &pat(0xC5, 64)[..]);
    // ... and through a fresh ring.
    let mut q = w.fresh_ring(8);
    let mut pool = BufPool::new(7);
    let i = pool.add(win).unwrap();
    let mut l = pool.lease(i, 0, 64, true).unwrap();
    pool.bytes_mut(&mut l).unwrap().copy_from_slice(&pat(0x7E, 64));
    q.submit(&pool, SQE_OP_WRITE, l, FK_OFF).unwrap();
    q.publish().unwrap();
    w.pass();
    let mut back = None;
    q.reap(|c| back = Some(c));
    let c = back.unwrap();
    assert_eq!((c.status, c.value, c.accepted), (0, 64, true));
    assert_eq!(w.file_at(FK_OFF, 64), pat(0x7E, 64));
    pool.release(c.lease).unwrap();
    let l = pool.lease(i, 64, 64, true).unwrap();
    q.submit(&pool, SQE_OP_READ, l, FK_OFF).unwrap();
    q.publish().unwrap();
    w.pass();
    let mut back = None;
    q.reap(|c| back = Some(c));
    let c = back.unwrap();
    assert_eq!(pool.bytes(&c.lease).unwrap(), &pat(0x7E, 64)[..]);
    pool.release(c.lease).unwrap();
    let ctrl = w.destroy(q);
    w.unreg(ctrl);
    let win = pool.take_window(i).unwrap();
    w.unreg(win);
    assert_eq!(w.srv.windows.bound_count(), 0);
    assert!(w.os.live_caps.is_empty());
}

#[test]
fn fork_f_an_existing_ring_refuses_and_its_registrations_still_clean_up() {
    let mut w = world(3);
    let mut q = w.fresh_ring(8);
    let mut pool = BufPool::new(1);
    let i = pool.add(w.reg(4096)).unwrap();
    // One lease in flight (published, not yet accepted) and one held, then the fork.
    let l = pool.lease(i, 0, 64, true).unwrap();
    q.submit(&pool, SQE_OP_READ, l, 0).unwrap();
    q.publish().unwrap();
    let held = pool.lease(i, 64, 64, true).unwrap();
    q.simulate_fork();
    pool.window_mut(i).unwrap().simulate_fork();
    let (e, held) = q.submit(&pool, SQE_OP_READ, held, 0).unwrap_err();
    assert_eq!(e, RingError::Forked);
    assert_eq!(q.publish(), Err(RingError::Forked));
    assert_eq!(q.reap(|_| ()), 0);
    assert_eq!(pool.lease(i, 128, 8, true), Err(LeaseError::Forked));
    // Cleanup: destroy (authenticated RPC), then the stale window comes out although the
    // forked queue's in-flight lease can never be settled; both leases turn foreign.
    let ctrl = w.destroy(q);
    assert_eq!(w.srv.rings.live(), 0);
    assert_eq!(pool.outstanding(), 2);
    let win = pool.take_window(i).expect("a stale window comes back for unregistering");
    assert_eq!(pool.outstanding(), 0);
    assert!(pool.release(held).is_err(), "its leases are retired");
    w.unreg(win);
    w.unreg(ctrl);
    assert_eq!(w.srv.windows.bound_count(), 0);
    assert!(w.os.live_caps.is_empty());
}

#[test]
fn fork_g_a_new_ring_on_a_pre_fork_control_window_is_refused() {
    let mut w = world(3);
    let mut ctrl = w.reg(16384);
    ctrl.simulate_fork();
    let f = w.file;
    let created = w.srv.rings.counters.created;
    let mut t = w.wire();
    let r = RingQueue::create_via(&mut t, &f, ctrl, 8);
    let calls = t.calls;
    let (e, ctrl) = r.map(|_| ()).unwrap_err();
    assert_eq!((e, calls), (RingError::Forked, 0));
    assert_eq!(w.srv.rings.counters.created, created);
    assert_eq!(w.srv.rings.live(), 0);
    w.unreg(ctrl);
    assert_eq!(w.srv.windows.bound_count(), 0);
}

#[test]
fn fork_h_pre_fork_data_windows_and_leases_are_refused_on_a_fresh_ring() {
    let mut w = world(3);
    let mut pool = BufPool::new(1);
    let i = pool.add(w.reg(4096)).unwrap();
    let mut l = pool.lease(i, 0, 64, true).unwrap();
    pool.bytes_mut(&mut l).unwrap().copy_from_slice(&pat(0x5A, 64));
    let mut loose = w.reg(4096);
    // The fork; then a ring on fresh memory.
    pool.window_mut(i).unwrap().simulate_fork();
    loose.simulate_fork();
    let mut q = w.fresh_ring(8);
    let (e, l) = q.submit(&pool, SQE_OP_READ, l, FK_OFF).unwrap_err();
    assert_eq!(e, RingError::Forked);
    assert_eq!((q.stats.submitted, q.unaccepted(), q.in_flight()), (0, 0, 0));
    q.publish().unwrap();
    w.pass();
    assert_eq!(w.srv.rings.counters.accepted, 0);
    assert_eq!(pool.bytes(&l).unwrap(), &pat(0x5A, 64)[..], "nothing landed in it");
    pool.release(l).unwrap();
    assert_eq!(pool.lease(i, 0, 64, true), Err(LeaseError::Forked));
    let mut pool2 = BufPool::new(2);
    let (e, loose) = pool2.add(loose).unwrap_err();
    assert_eq!(e, LeaseError::Forked);
    // A fresh window on the same ring works.
    let j = pool2.add(w.reg(4096)).unwrap();
    let l = pool2.lease(j, 0, 64, true).unwrap();
    q.submit(&pool2, SQE_OP_READ, l, FK_OFF).unwrap();
    q.publish().unwrap();
    w.pass();
    let mut back = None;
    q.reap(|c| back = Some(c));
    let c = back.unwrap();
    assert_eq!(pool2.bytes(&c.lease).unwrap(), &pat_file(FK_OFF as usize, 64)[..]);
    assert_eq!(w.srv.rings.counters.accepted, 1);
    pool2.release(c.lease).unwrap();
    // Everything unregisters.
    w.unreg(loose);
    let ctrl = w.destroy(q);
    w.unreg(ctrl);
    for (p, k) in [(&mut pool, i), (&mut pool2, j)] {
        let win = p.take_window(k).unwrap();
        w.unreg(win);
    }
    assert_eq!(w.srv.windows.bound_count(), 0);
    assert!(w.os.live_caps.is_empty());
}

#[test]
fn fork_i_cleanup_after_fork_unregister_close_and_owner_exit() {
    // Unregister: allowed, and the buffer it returns stays stale (no re-registration).
    let mut w = world(3);
    let mut a = w.reg(4096);
    a.simulate_fork();
    let b = w.unreg(a);
    let (r, calls, _) = w.try_reg(b);
    assert_eq!((r.map(|_| ()).unwrap_err().0, calls), (SessionError::Forked, 0));
    // Close: the session's end releases stale windows and the forked ring.
    let mut q = w.fresh_ring(8);
    let mut s = w.reg(4096);
    q.simulate_fork();
    s.simulate_fork();
    assert_eq!(w.srv.windows.bound_count(), 2);
    let close = yarm_ipc_abi::vfs_abi::ReadWriteArgs {
        fd: session_handle(w.file.grant.session),
        buf_ptr: 0,
        len: 0,
    };
    let m = Message::with_header(0, VFS_OP_CLOSE, 0, None, &close.encode()).unwrap();
    w.srv.handle(&mut w.os, &mut w.fs, &m, 2).unwrap();
    assert_eq!(w.srv.windows.bound_count(), 0);
    assert_eq!(w.srv.rings.live(), 0);
    assert!(w.os.live_caps.is_empty());
    drop((q, s));
    // Owner exit: the sweep releases them too.
    let mut w = world(3);
    let mut q = w.fresh_ring(8);
    let mut s = w.reg(4096);
    q.simulate_fork();
    s.simulate_fork();
    w.os.dead.push(C);
    w.srv.sweep_dead(&mut w.os, &mut w.fs);
    assert_eq!(w.srv.windows.bound_count(), 0);
    assert_eq!(w.srv.rings.live(), 0);
    assert!(w.os.live_caps.is_empty());
    drop((q, s));
}
