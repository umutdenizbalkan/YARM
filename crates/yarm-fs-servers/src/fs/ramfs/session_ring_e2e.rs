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
    q.simulate_fork();
    let l = pool.lease(win, 0, 8, true).unwrap();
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
