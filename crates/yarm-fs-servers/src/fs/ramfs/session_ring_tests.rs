// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

// VFS-RING1 — hosted tests of ramfs's queue-pair server (`session_ring.rs`), on the session
// tests' fake kernel. The client side is modelled here word by word (`Cl`), so each test controls
// exactly what the client has published when the server runs.

use crate::common::regio::REG_WINDOW_STRIDE;
use yarm_ipc_abi::ring_abi::*;

/// File byte `i` of the fixture `setup()` seeds.
fn fb(i: usize) -> u8 {
    (i as u32 * 7 + 1) as u8
}

/// Register a `len`-byte window (direction both) for the caller behind reply capability `by`;
/// `cap` names its fake capability. Returns `(reg_id, generation, server address)`.
fn reg(
    srv: &mut DirectServer,
    os: &mut Fake,
    fs: &mut RamFsBackend,
    by: u64,
    cap: u64,
    len: u64,
) -> (u32, u32, usize) {
    let begin = RegBeginRequest {
        request_id: 1,
        direction: REG_DIR_READ_INTO | REG_DIR_WRITE_FROM,
        len,
    };
    let m = Message::with_header(0, DIRECT_OP_REG_BEGIN, 0, None, &begin.encode()).unwrap();
    let b = RegBeginReply::decode(srv.handle(os, fs, &m, by).unwrap().as_slice()).unwrap();
    assert_eq!(b.status, RegStatus::Ok as u32);
    os.queue.push((cap, len, b.ticket));
    let commit = RegCommitRequest {
        request_id: 2,
        _reserved0: 0,
        ticket: b.ticket,
    };
    let m = Message::with_header(0, DIRECT_OP_REG_COMMIT, 0, None, &commit.encode()).unwrap();
    let r = RegReply::decode(srv.handle(os, fs, &m, by).unwrap().as_slice()).unwrap();
    assert_eq!(r.status, RegStatus::Ok as u32);
    let base = SESSION_WINDOW_BASE + (r.reg_id as usize - 1) * REG_WINDOW_STRIDE;
    (r.reg_id, r.generation, base)
}

fn create(
    srv: &mut DirectServer,
    os: &mut Fake,
    fs: &mut RamFsBackend,
    by: u64,
    s: SessionRef,
    ctrl: (u32, u32),
    entries: u32,
) -> RingReply {
    let req = RingCreateRequest {
        session: s,
        reg_id: ctrl.0,
        reg_generation: ctrl.1,
        entries,
        flags: 0,
    };
    let m = Message::with_header(0, RING_OP_CREATE, 0, None, &req.encode()).unwrap();
    RingReply::decode(srv.handle(os, fs, &m, by).unwrap().as_slice()).unwrap()
}

fn destroy(
    srv: &mut DirectServer,
    os: &mut Fake,
    fs: &mut RamFsBackend,
    by: u64,
    id: u32,
    generation: u32,
) -> RingReply {
    let req = RingDestroyRequest {
        ring_id: id,
        ring_generation: generation,
    };
    let m = Message::with_header(0, RING_OP_DESTROY, 0, None, &req.encode()).unwrap();
    RingReply::decode(srv.handle(os, fs, &m, by).unwrap().as_slice()).unwrap()
}

/// The client's side of one ring, word by word.
struct Cl {
    base: usize,
    entries: u32,
    sq_tail: u32,
    cq_head: u32,
}

impl Cl {
    fn new(base: usize, entries: u32) -> Self {
        Self {
            base,
            entries,
            sq_tail: 0,
            cq_head: 0,
        }
    }
    /// Write an entry at the next SQ slot (not yet published).
    fn put(&mut self, os: &mut Fake, e: Sqe) {
        let slot = (self.sq_tail & (self.entries - 1)) as usize;
        os.window(self.base + RING_SQ_OFFSET + slot * RING_SQE_BYTES, RING_SQE_BYTES)
            .copy_from_slice(&e.encode());
        self.sq_tail = self.sq_tail.wrapping_add(1);
    }
    fn publish(&self, os: &mut Fake) {
        poke(&mut os.windows, self.base + RingHeader::SQ_TAIL, self.sq_tail);
    }
    fn submit(&mut self, os: &mut Fake, e: Sqe) {
        self.put(os, e);
        self.publish(os);
    }
    fn word(&self, os: &mut Fake, w: usize) -> u32 {
        peek(&mut os.windows, self.base + w)
    }
    /// Read every posted CQ entry; `drain` also publishes the new `cq_head`.
    fn reap(&mut self, os: &mut Fake, drain: bool) -> Vec<Cqe> {
        let tail = self.word(os, RingHeader::CQ_TAIL);
        let mut out = Vec::new();
        let mut h = self.cq_head;
        while h != tail {
            let slot = (h & (self.entries - 1)) as usize;
            let mut raw = [0u8; RING_CQE_BYTES];
            raw.copy_from_slice(os.window(
                self.base + ring_cq_offset(self.entries) + slot * RING_CQE_BYTES,
                RING_CQE_BYTES,
            ));
            out.push(Cqe::decode(&raw));
            h = h.wrapping_add(1);
        }
        if drain {
            self.cq_head = h;
            poke(&mut os.windows, self.base + RingHeader::CQ_HEAD, h);
        }
        out
    }
}

fn read(reg: (u32, u32), buf_offset: u32, len: u32, file_offset: u64, tag: u32) -> Sqe {
    Sqe {
        op: SQE_OP_READ,
        flags: SQE_F_EXPLICIT_OFFSET,
        len,
        reg_id: reg.0,
        reg_generation: reg.1,
        buf_offset,
        tag,
        file_offset,
    }
}

fn write(reg: (u32, u32), buf_offset: u32, len: u32, file_offset: u64, tag: u32) -> Sqe {
    Sqe {
        op: SQE_OP_WRITE,
        ..read(reg, buf_offset, len, file_offset, tag)
    }
}

/// A session of C (rights `rights`), a ring of `entries` on an 16 KiB control area and one
/// 16 KiB data window. Returns `(srv, os, fs, session, ring reply, client, data reg, data base)`.
#[allow(clippy::type_complexity)]
fn ring_setup(
    rights: u32,
    entries: u32,
) -> (
    DirectServer,
    Fake,
    RamFsBackend,
    SessionRef,
    RingReply,
    Cl,
    (u32, u32),
    usize,
) {
    let (mut srv, mut os, mut fs) = setup();
    let s = open(&mut srv, &mut os, &mut fs, 2, C, rights).unwrap();
    let (cid, cgen, cbase) = reg(&mut srv, &mut os, &mut fs, 3, 100, 16384);
    let (did, dgen, dbase) = reg(&mut srv, &mut os, &mut fs, 3, 101, 16384);
    let rep = create(&mut srv, &mut os, &mut fs, 3, s, (cid, cgen), entries);
    assert_eq!(rep.status, RING_STATUS_OK, "{rep:?}");
    (
        srv,
        os,
        fs,
        s,
        rep,
        Cl::new(cbase, entries),
        (did, dgen),
        dbase,
    )
}

#[test]
fn ring_entries_move_file_bytes_and_complete_once_in_order() {
    let (mut srv, mut os, mut fs, _s, rep, mut cl, d, dbase) = ring_setup(3, 8);
    // The header the server wrote.
    let info = RingInfo::decode(os.window(cl.base, RingInfo::ENCODED_LEN)).unwrap();
    assert_eq!(
        (info.magic, info.entries, info.ring_id, info.epoch),
        (RING_MAGIC, 8, rep.ring_id, srv.epoch())
    );
    assert_eq!(cl.word(&mut os, RingHeader::STATE), RING_STATE_LIVE);
    // Three reads into disjoint ranges and a write from a fourth, published once.
    os.window(dbase + 3000, 4).copy_from_slice(&[9, 8, 7, 6]);
    cl.put(&mut os, read(d, 0, 100, 0, 1));
    cl.put(&mut os, read(d, 100, 50, 290, 2)); // short: the file is 300 bytes
    cl.put(&mut os, read(d, 200, 10, 400, 3)); // past EOF: 0 bytes
    cl.put(&mut os, write(d, 3000, 4, 20, 4));
    cl.publish(&mut os);
    assert!(srv.poll_rings(&mut os, &mut fs));
    let c = cl.reap(&mut os, true);
    assert_eq!(
        c.iter().map(|c| (c.tag, c.status, c.value, c.sq_index)).collect::<Vec<_>>(),
        [(1, 0, 100, 0), (2, 0, 10, 1), (3, 0, 0, 2), (4, 0, 4, 3)]
    );
    assert_eq!(
        os.window(dbase, 100).to_vec(),
        (0..100).map(fb).collect::<Vec<_>>()
    );
    assert_eq!(
        os.window(dbase + 100, 10).to_vec(),
        (290..300).map(fb).collect::<Vec<_>>()
    );
    // The write landed in the file: read it back through the ring.
    cl.submit(&mut os, read(d, 500, 4, 20, 5));
    srv.poll_rings(&mut os, &mut fs);
    assert_eq!(cl.reap(&mut os, true)[0].value, 4);
    assert_eq!(os.window(dbase + 500, 4).to_vec(), [9, 8, 7, 6]);
    assert_eq!(cl.word(&mut os, RingHeader::SQ_HEAD), 5);
    assert_eq!(cl.word(&mut os, RingHeader::CQ_TAIL), 5);
    let k = srv.rings.counters;
    assert_eq!((k.accepted, k.completed, k.refused_entries), (5, 5, 0));
    assert_eq!(k.window_bytes, 100 + 10 + 4 + 4);
    // An idle pass changes nothing.
    assert!(!srv.poll_rings(&mut os, &mut fs));
    assert_eq!(srv.rings.counters.accepted, 5);
}

#[test]
fn ring_create_is_authenticated_and_bound() {
    let (mut srv, mut os, mut fs) = setup();
    let s = open(&mut srv, &mut os, &mut fs, 2, C, 3).unwrap();
    let (cid, cgen, _) = reg(&mut srv, &mut os, &mut fs, 3, 100, 16384);
    let (did, dgen, _) = reg(&mut srv, &mut os, &mut fs, 3, 101, 4096);
    // D does not own C's session.
    let r = create(&mut srv, &mut os, &mut fs, 4, s, (cid, cgen), 8);
    assert_eq!(r.status, DIRECT_STATUS_NOT_OWNER);
    // A session name of another generation.
    let stale = SessionRef {
        id: s.id,
        generation: s.generation ^ 1,
    };
    assert_eq!(
        create(&mut srv, &mut os, &mut fs, 3, stale, (cid, cgen), 8).status,
        DIRECT_STATUS_STALE
    );
    // Entries not a power of two, or too many.
    for bad in [0, 96, 512] {
        assert_eq!(
            create(&mut srv, &mut os, &mut fs, 3, s, (cid, cgen), bad).status,
            RING_STATUS_BAD_REQUEST
        );
    }
    // A control area too small for 256 entries (4 KiB).
    assert_eq!(
        create(&mut srv, &mut os, &mut fs, 3, s, (did, dgen), 256).status,
        RING_STATUS_BAD_CONTROL
    );
    // A control registration of someone else: D's window.
    let sd = open(&mut srv, &mut os, &mut fs, 2, D, 3).unwrap();
    let (xid, xgen, _) = reg(&mut srv, &mut os, &mut fs, 4, 102, 16384);
    let r = create(&mut srv, &mut os, &mut fs, 3, s, (xid, xgen), 8);
    assert_eq!(
        (r.status, r.reg_status),
        (DIRECT_STATUS_REG, RegStatus::Auth as u32)
    );
    // The good one; then a second ring on the same session is refused, and the same control
    // area cannot back a second ring.
    let r = create(&mut srv, &mut os, &mut fs, 3, s, (cid, cgen), 8);
    assert_eq!(r.status, RING_STATUS_OK);
    assert_eq!(
        create(&mut srv, &mut os, &mut fs, 3, s, (did, dgen), 1).status,
        RING_STATUS_BUSY
    );
    assert_eq!(
        create(&mut srv, &mut os, &mut fs, 4, sd, (cid, cgen), 8).status,
        RING_STATUS_BAD_CONTROL
    );
    assert_eq!(srv.rings.live(), 1);
}

#[test]
fn every_entry_is_checked_against_the_binding_and_still_completes_once() {
    // A read-only session: writes are refused per entry.
    let (mut srv, mut os, mut fs, _s, rep, mut cl, d, _dbase) = ring_setup(1, 16);
    // D's window, for a foreign-registration entry.
    let _sd = open(&mut srv, &mut os, &mut fs, 2, D, 3).unwrap();
    let (xid, xgen, _) = reg(&mut srv, &mut os, &mut fs, 4, 103, 4096);
    let ctrl = ring_ctrl(&srv, rep.ring_id);
    let mut raw_bad = read(d, 0, 8, 0, 7);
    raw_bad.flags = 0; // cursor I/O
    let mut bad_op = read(d, 0, 8, 0, 8);
    bad_op.op = 9;
    let mut zero = read(d, 0, 8, 0, 9);
    zero.len = 0;
    cl.put(&mut os, write(d, 0, 8, 0, 1)); // no WRITE right
    cl.put(&mut os, read((xid, xgen), 0, 8, 0, 2)); // D's window
    cl.put(&mut os, read(ctrl, 0, 8, 0, 3)); // the ring's own control area
    cl.put(&mut os, read((d.0, d.1 + 1), 0, 8, 0, 4)); // a generation that never was
    cl.put(&mut os, read(d, 16380, 8, 0, 5)); // past the window's end
    cl.put(&mut os, raw_bad);
    cl.put(&mut os, bad_op);
    cl.put(&mut os, zero);
    cl.put(&mut os, read(d, 0, 8, 0, 10)); // fine
    // Reserved bytes nonzero.
    cl.put(&mut os, read(d, 8, 8, 0, 11));
    let slot = ((cl.sq_tail - 1) & 15) as usize;
    os.window(cl.base + RING_SQ_OFFSET + slot * RING_SQE_BYTES + 2, 1)[0] = 1;
    cl.publish(&mut os);
    srv.poll_rings(&mut os, &mut fs);
    let c = cl.reap(&mut os, true);
    let got: Vec<_> = c.iter().map(|c| (c.tag, c.status, c.value)).collect();
    assert_eq!(
        got,
        [
            (1, DIRECT_STATUS_NO_RIGHT, 0),
            (2, DIRECT_STATUS_REG, RegStatus::Auth as u32),
            (3, CQE_STATUS_CONTROL_AREA, 0),
            (4, DIRECT_STATUS_REG, RegStatus::Stale as u32),
            (5, DIRECT_STATUS_REG, RegStatus::OutOfRange as u32),
            (7, CQE_STATUS_BAD_ENTRY, 0),
            (8, CQE_STATUS_BAD_ENTRY, 0),
            (9, CQE_STATUS_BAD_ENTRY, 0),
            (10, 0, 8),
            (11, CQE_STATUS_BAD_ENTRY, 0),
        ]
    );
    let k = srv.rings.counters;
    assert_eq!((k.accepted, k.completed, k.refused_entries), (10, 10, 9));
    // The shared cursor was never read or moved by the ring.
    let h = srv.slots[0].live.unwrap().handle;
    assert_eq!(fs.handle_position(h).unwrap().0, 0);
}

/// The control registration of ring `id`.
fn ring_ctrl(srv: &DirectServer, id: u32) -> (u32, u32) {
    srv.ring_control(id).expect("a live ring")
}

#[test]
fn a_full_cq_stops_acceptance_and_the_reverse_wake_restarts_it() {
    let (mut srv, mut os, mut fs, _s, _rep, mut cl, d, _) = ring_setup(3, 4);
    for t in 0..4 {
        cl.submit(&mut os, read(d, t * 64, 64, 0, t));
    }
    assert!(srv.poll_rings(&mut os, &mut fs));
    // The CQ is full and undrained; four more entries wait in the SQ.
    for t in 4..8 {
        cl.submit(&mut os, read(d, t * 64, 64, 0, t));
    }
    assert!(!srv.poll_rings(&mut os, &mut fs), "no room: nothing accepted");
    assert_eq!(cl.word(&mut os, RingHeader::SQ_HEAD), 4, "nothing more accepted");
    assert_eq!(srv.rings.counters.cq_full_stops, 1);
    // The server arms the reverse wake and would block.
    assert!(!srv.arm_rings(&mut os));
    assert_eq!(cl.word(&mut os, RingHeader::CQ_SPACE_WANTED), 1);
    assert_eq!(cl.word(&mut os, RingHeader::BACKEND_IDLE), 1);
    // The client drains, sees the flag and would ring (it swaps the flag to 0).
    assert_eq!(cl.reap(&mut os, true).len(), 4);
    assert_eq!(cl.word(&mut os, RingHeader::CQ_SPACE_WANTED), 1);
    poke(&mut os.windows, cl.base + RingHeader::CQ_SPACE_WANTED, 0);
    srv.rings_awake(&mut os);
    assert!(srv.poll_rings(&mut os, &mut fs));
    let c = cl.reap(&mut os, true);
    assert_eq!(c.iter().map(|c| c.tag).collect::<Vec<_>>(), [4, 5, 6, 7]);
    let k = srv.rings.counters;
    assert_eq!((k.accepted, k.completed), (8, 8));
}

#[test]
fn an_independent_ring_progresses_while_another_ring_is_full() {
    let (mut srv, mut os, mut fs, _s, _rep, mut a, d, dbase) = ring_setup(3, 2);
    // A second process with its own session, ring and window.
    let sd = open(&mut srv, &mut os, &mut fs, 2, D, 3).unwrap();
    let (bc, bg, bbase) = reg(&mut srv, &mut os, &mut fs, 4, 110, 8192);
    let (bd, bdg, bdbase) = reg(&mut srv, &mut os, &mut fs, 4, 111, 8192);
    assert_eq!(
        create(&mut srv, &mut os, &mut fs, 4, sd, (bc, bg), 4).status,
        RING_STATUS_OK
    );
    let mut b = Cl::new(bbase, 4);
    // A fills its CQ, leaves it undrained, and queues more.
    a.submit(&mut os, read(d, 0, 10, 0, 1));
    a.submit(&mut os, read(d, 10, 10, 10, 2));
    srv.poll_rings(&mut os, &mut fs);
    a.submit(&mut os, read(d, 20, 10, 20, 3));
    a.submit(&mut os, read(d, 30, 10, 30, 4));
    // B's byte-checked read completes in the same passes.
    b.submit(&mut os, read((bd, bdg), 0, 200, 50, 77));
    assert!(srv.poll_rings(&mut os, &mut fs));
    let bc = b.reap(&mut os, true);
    assert_eq!((bc[0].tag, bc[0].status, bc[0].value), (77, 0, 200));
    assert_eq!(
        os.window(bdbase, 200).to_vec(),
        (50..250).map(fb).collect::<Vec<_>>()
    );
    assert_eq!(a.word(&mut os, RingHeader::SQ_HEAD), 2, "A still stopped");
    // A drains: every accepted entry exactly once.
    let mut tags = a.reap(&mut os, true).iter().map(|c| c.tag).collect::<Vec<_>>();
    srv.poll_rings(&mut os, &mut fs);
    tags.extend(a.reap(&mut os, true).iter().map(|c| c.tag));
    assert_eq!(tags, [1, 2, 3, 4]);
    assert_eq!(
        os.window(dbase, 40).to_vec(),
        (0..40).map(fb).collect::<Vec<_>>()
    );
}

#[test]
fn indices_wrap_at_u32_and_slots_at_entries() {
    let (mut srv, mut os, mut fs, _s, rep, mut cl, d, dbase) = ring_setup(3, 4);
    let start = u32::MAX - 5;
    srv.ring_test_set_indices(&mut os, rep.ring_id as usize - 1, start);
    cl.sq_tail = start;
    cl.cq_head = start;
    let mut seen = Vec::new();
    for round in 0..5u32 {
        for k in 0..3u32 {
            let t = round * 3 + k;
            cl.put(&mut os, read(d, k * 16, 16, (t * 16) as u64, t));
        }
        cl.publish(&mut os);
        srv.poll_rings(&mut os, &mut fs);
        for c in cl.reap(&mut os, true) {
            assert_eq!(c.status, 0);
            assert_eq!(c.sq_index, start.wrapping_add(c.tag));
            seen.push(c.tag);
        }
        assert_eq!(
            os.window(dbase + 32, 16).to_vec(),
            ((round * 48 + 32)..(round * 48 + 48))
                .map(|i| fb(i as usize))
                .collect::<Vec<_>>()
        );
    }
    assert_eq!(seen, (0..15).collect::<Vec<_>>());
    assert!(cl.sq_tail < start, "the index wrapped");
}

#[test]
fn impossible_indices_poison_the_ring() {
    let (mut srv, mut os, mut fs, _s, _rep, cl, _d, _) = ring_setup(3, 4);
    poke(&mut os.windows, cl.base + RingHeader::SQ_TAIL, 5);
    assert!(!srv.poll_rings(&mut os, &mut fs));
    assert_eq!(cl.word(&mut os, RingHeader::STATE), RING_STATE_DEAD);
    assert_eq!(cl.word(&mut os, RingHeader::REASON), RING_REASON_POISON);
    assert_eq!(cl.word(&mut os, RingHeader::FINAL_SQ_HEAD), 0);
    assert_eq!(srv.rings.counters.poisoned, 1);
    assert_eq!(srv.rings.live(), 0);
    // And a CQ head that ran past the tail.
    let (mut srv, mut os, mut fs, _s, _rep, mut cl, d, _) = ring_setup(3, 4);
    cl.submit(&mut os, read(d, 0, 8, 0, 1));
    poke(&mut os.windows, cl.base + RingHeader::CQ_HEAD, 7);
    srv.poll_rings(&mut os, &mut fs);
    assert_eq!(cl.word(&mut os, RingHeader::REASON), RING_REASON_POISON);
}

#[test]
fn overlapping_in_pass_ranges_conflict_only_when_one_writes_the_window() {
    let (mut srv, mut os, mut fs, _s, _rep, mut cl, d, _) = ring_setup(3, 8);
    cl.put(&mut os, read(d, 0, 100, 0, 1));
    cl.put(&mut os, read(d, 50, 100, 0, 2)); // overlaps a READ: conflict
    cl.put(&mut os, write(d, 99, 1, 0, 3)); // overlaps the READ: conflict
    cl.put(&mut os, write(d, 1000, 100, 0, 4));
    cl.put(&mut os, write(d, 1050, 100, 200, 5)); // two writes may share
    cl.put(&mut os, read(d, 100, 10, 0, 6)); // adjacent, no overlap
    cl.publish(&mut os);
    srv.poll_rings(&mut os, &mut fs);
    let st: Vec<_> = cl
        .reap(&mut os, true)
        .iter()
        .map(|c| (c.tag, c.status))
        .collect();
    assert_eq!(
        st,
        [
            (1, 0),
            (2, CQE_STATUS_CONFLICT),
            (3, CQE_STATUS_CONFLICT),
            (4, 0),
            (5, 0),
            (6, 0)
        ]
    );
    assert_eq!(srv.rings.counters.conflicts, 2);
}

#[test]
fn the_server_wakes_a_waiting_client_once_and_only_when_asked() {
    let (mut srv, mut os, mut fs, _s, _rep, mut cl, d, _) = ring_setup(3, 8);
    cl.submit(&mut os, read(d, 0, 8, 0, 1));
    srv.poll_rings(&mut os, &mut fs);
    assert!(os.wakes.is_empty(), "nobody was waiting");
    poke(&mut os.windows, cl.base + RingHeader::CLIENT_WAITING, 1);
    cl.submit(&mut os, read(d, 8, 8, 0, 2));
    srv.poll_rings(&mut os, &mut fs);
    assert_eq!(os.wakes, [cl.base + RingHeader::CQ_TAIL]);
    assert_eq!(cl.word(&mut os, RingHeader::CLIENT_WAITING), 0);
}

#[test]
fn arming_rereads_so_a_publish_before_or_after_the_arm_is_never_lost() {
    for point in [RACE_BEFORE_ARM, RACE_AFTER_ARM] {
        let (mut srv, mut os, mut fs, _s, _rep, mut cl, d, _) = ring_setup(3, 8);
        let base = cl.base;
        // The client publishes while the server is paused at `point`, then checks the idle flag
        // as a producer does: before the arm it reads 0 (no doorbell), after it reads 1.
        let entry = read(d, 0, 8, 0, 42);
        cl.put(&mut os, entry);
        let tail = cl.sq_tail;
        let saw_flag = std::rc::Rc::new(core::cell::Cell::new(u32::MAX));
        let saw = saw_flag.clone();
        os.race = Some(std::boxed::Box::new(move |w, phase| {
            poke(w, base + RingHeader::SQ_TAIL, tail);
            saw.set(peek(w, base + RingHeader::BACKEND_IDLE));
            poke(w, base + RingHeader::RACE_GO, phase);
        }));
        poke(&mut os.windows, base + RingHeader::RACE_REQUEST, point);
        assert!(!srv.poll_rings(&mut os, &mut fs));
        assert!(srv.arm_rings(&mut os), "the re-read found the entry: do not block");
        assert_eq!(saw_flag.get(), (point == RACE_AFTER_ARM) as u32);
        assert_eq!(srv.rings.counters.race_pauses, 1);
        assert_eq!(srv.rings.counters.arm_found_work, 1);
        srv.rings_awake(&mut os);
        assert!(srv.poll_rings(&mut os, &mut fs));
        assert_eq!(cl.reap(&mut os, true)[0].tag, 42);
    }
}

#[test]
fn arming_on_a_full_cq_rereads_the_head() {
    let (mut srv, mut os, mut fs, _s, _rep, mut cl, d, _) = ring_setup(3, 2);
    cl.submit(&mut os, read(d, 0, 8, 0, 1));
    cl.submit(&mut os, read(d, 8, 8, 0, 2));
    srv.poll_rings(&mut os, &mut fs);
    cl.submit(&mut os, read(d, 16, 8, 0, 3));
    let base = cl.base;
    let flag = std::rc::Rc::new(core::cell::Cell::new(u32::MAX));
    let f = flag.clone();
    // During the pause the client drains (cq_head = 2) and checks cq_space_wanted: still 0.
    os.race = Some(std::boxed::Box::new(move |w, phase| {
        poke(w, base + RingHeader::CQ_HEAD, 2);
        f.set(peek(w, base + RingHeader::CQ_SPACE_WANTED));
        poke(w, base + RingHeader::RACE_GO, phase);
    }));
    poke(&mut os.windows, base + RingHeader::RACE_REQUEST, RACE_CQ_BEFORE_ARM);
    assert!(!srv.poll_rings(&mut os, &mut fs));
    assert!(srv.arm_rings(&mut os), "room appeared before the re-read");
    assert_eq!(flag.get(), 0, "the client saw no flag and rang nothing");
    assert!(srv.poll_rings(&mut os, &mut fs));
    cl.cq_head = 2;
    assert_eq!(cl.reap(&mut os, true)[0].tag, 3);
}

/// The wake protocol, as a model: every interleaving of a producer (publish; fence; read flag →
/// ring if set) and a consumer (arm flag; fence; re-read; block if empty), both sequentially
/// consistent after their fences. With the re-read no interleaving strands the entry; without it
/// one does (the `vfs-ring-nc-lost-wake` control's defect).
#[test]
fn the_dekker_wake_protocol_has_no_lost_wake_and_its_control_does() {
    fn run(order: &[u8], reread: bool) -> bool {
        // shared: tail (0/1), flag (0/1); producer pc, consumer pc.
        let (mut tail, mut flag) = (0, 0);
        let (mut p, mut c) = (0, 0);
        let (mut rang, mut saw) = (false, false);
        for &who in order {
            if who == 0 {
                match p {
                    0 => tail = 1,
                    1 => {
                        if flag == 1 {
                            flag = 0;
                            rang = true;
                        }
                    }
                    _ => {}
                }
                p += 1;
            } else {
                match c {
                    0 => flag = 1,
                    1 => {
                        if reread && tail == 1 {
                            saw = true;
                        }
                    }
                    _ => {}
                }
                c += 1;
            }
        }
        // Lost: the consumer blocked (did not see it) and nobody rang.
        saw || rang
    }
    let mut orders = Vec::new();
    for mask in 0u8..16 {
        if mask.count_ones() == 2 {
            orders.push((0..4).map(|i| (mask >> i) & 1).collect::<Vec<_>>());
        }
    }
    assert_eq!(orders.len(), 6);
    assert!(orders.iter().all(|o| run(o, true)));
    assert!(orders.iter().any(|o| !run(o, false)));
}

#[test]
fn closing_the_session_with_entries_outstanding_ends_the_ring_without_accepting_them() {
    let (mut srv, mut os, mut fs, s, rep, mut cl, d, _) = ring_setup(3, 8);
    cl.submit(&mut os, read(d, 0, 8, 0, 1));
    srv.poll_rings(&mut os, &mut fs);
    // Two more published, then VFS closes the session before a pass; the client is waiting.
    cl.submit(&mut os, read(d, 8, 8, 0, 2));
    cl.submit(&mut os, read(d, 16, 8, 0, 3));
    poke(&mut os.windows, cl.base + RingHeader::CLIENT_WAITING, 1);
    let close = yarm_ipc_abi::vfs_abi::ReadWriteArgs {
        fd: session_handle(s),
        buf_ptr: 0,
        len: 0,
    };
    let m = Message::with_header(0, VFS_OP_CLOSE, 0, None, &close.encode()).unwrap();
    srv.handle(&mut os, &mut fs, &m, 2).unwrap();
    // The header was published before the owner's registrations went: DEAD, final head 1.
    // (`release_owner` then dropped the control area, so the fake's copy is the last view.)
    assert_eq!(cl.word(&mut os, RingHeader::STATE), RING_STATE_DEAD);
    assert_eq!(cl.word(&mut os, RingHeader::FINAL_SQ_HEAD), 1);
    assert_eq!(cl.word(&mut os, RingHeader::FINAL_CQ_TAIL), 1);
    assert_eq!(
        cl.word(&mut os, RingHeader::REASON),
        RING_REASON_SESSION_ENDED
    );
    assert_eq!(os.wakes, [cl.base + RingHeader::CQ_TAIL], "the waiter was woken");
    // Exactly one completion (tag 1); entries 2 and 3 never accepted.
    assert_eq!(cl.reap(&mut os, true).len(), 1);
    assert!(!srv.poll_rings(&mut os, &mut fs));
    assert_eq!(srv.rings.counters.accepted, 1);
    assert_eq!(srv.windows.bound_count(), 0, "control and data windows released");
    // The ring's name is stale.
    assert_eq!(
        destroy(&mut srv, &mut os, &mut fs, 3, rep.ring_id, rep.ring_generation).status,
        RING_STATUS_STALE_RING
    );
}

#[test]
fn an_exited_owner_is_swept_with_its_ring() {
    let (mut srv, mut os, mut fs, _s, _rep, mut cl, d, _) = ring_setup(3, 8);
    cl.submit(&mut os, read(d, 0, 8, 0, 1));
    os.dead.push(C);
    srv.sweep_dead(&mut os, &mut fs);
    assert_eq!(srv.rings.live(), 0);
    assert_eq!(cl.word(&mut os, RingHeader::STATE), RING_STATE_DEAD);
    assert_eq!(cl.word(&mut os, RingHeader::FINAL_SQ_HEAD), 0);
    assert_eq!(srv.windows.bound_count(), 0);
}

#[test]
fn destroy_is_the_owners_and_reports_final_indices() {
    let (mut srv, mut os, mut fs, _s, rep, mut cl, d, _) = ring_setup(3, 8);
    for t in 0..3 {
        cl.submit(&mut os, read(d, t * 8, 8, 0, t));
    }
    srv.poll_rings(&mut os, &mut fs);
    cl.submit(&mut os, read(d, 64, 8, 0, 9));
    assert_eq!(
        destroy(&mut srv, &mut os, &mut fs, 4, rep.ring_id, rep.ring_generation).status,
        DIRECT_STATUS_NOT_OWNER
    );
    let r = destroy(&mut srv, &mut os, &mut fs, 3, rep.ring_id, rep.ring_generation);
    assert_eq!((r.status, r.sq_head, r.cq_tail), (RING_STATUS_OK, 3, 3));
    assert_eq!(cl.word(&mut os, RingHeader::REASON), RING_REASON_DESTROYED);
    assert!(!srv.poll_rings(&mut os, &mut fs), "entry 9 is never accepted");
    assert_eq!(srv.rings.counters.accepted, 3);
    assert_eq!(
        destroy(&mut srv, &mut os, &mut fs, 3, rep.ring_id, rep.ring_generation).status,
        RING_STATUS_STALE_RING
    );
}

#[test]
fn the_control_area_stays_registered_and_is_never_a_data_window() {
    let (mut srv, mut os, mut fs, s, rep, _cl, _d, _) = ring_setup(3, 8);
    let ctrl = ring_ctrl(&srv, rep.ring_id);
    let unreg = RegUnregisterRequest {
        request_id: 3,
        reg_id: ctrl.0,
        generation: ctrl.1,
        _reserved0: 0,
    };
    let m = Message::with_header(0, DIRECT_OP_REG_UNREGISTER, 0, None, &unreg.encode()).unwrap();
    let r = RegReply::decode(srv.handle(&mut os, &mut fs, &m, 3).unwrap().as_slice()).unwrap();
    assert_eq!(r.status, RegStatus::Busy as u32);
    let io = DirectRegIo {
        session: s,
        reg_id: ctrl.0,
        reg_generation: ctrl.1,
        request_id: 5,
        direction: REG_DIR_READ_INTO,
        flags: DIRECT_F_EXPLICIT_OFFSET,
        buf_offset: 0,
        len: 8,
        file_offset: 0,
    };
    let m = Message::with_header(0, DIRECT_OP_READ_REG, 0, None, &io.encode()).unwrap();
    let (c, _) = VfsCompletion::decode(srv.handle(&mut os, &mut fs, &m, 3).unwrap().as_slice())
        .map(|(c, d)| (c, d.len()))
        .unwrap();
    assert_eq!(
        (c.status, c.value),
        (DIRECT_STATUS_REG, RegStatus::Busy as u64)
    );
    // After the ring ends, the registration is an ordinary one again.
    destroy(&mut srv, &mut os, &mut fs, 3, rep.ring_id, rep.ring_generation);
    let r = RegReply::decode(srv.handle(&mut os, &mut fs, &m_unreg(&unreg), 3).unwrap().as_slice())
        .unwrap();
    assert_eq!(r.status, RegStatus::Ok as u32);
}

fn m_unreg(u: &RegUnregisterRequest) -> Message {
    Message::with_header(0, DIRECT_OP_REG_UNREGISTER, 0, None, &u.encode()).unwrap()
}

#[test]
fn a_revoked_control_area_ends_the_ring_without_a_write() {
    let (mut srv, mut os, mut fs, _s, _rep, mut cl, d, _) = ring_setup(3, 8);
    cl.submit(&mut os, read(d, 0, 8, 0, 1));
    os.live_caps.retain(|c| *c != 100); // the owner released its object
    assert!(!srv.poll_rings(&mut os, &mut fs));
    assert_eq!(srv.rings.live(), 0);
    assert_eq!(srv.rings.counters.accepted, 0);
    assert_eq!(
        cl.word(&mut os, RingHeader::STATE),
        RING_STATE_LIVE,
        "the server wrote nothing into a revoked area"
    );
}

#[test]
fn an_unregistered_data_window_is_stale_for_later_entries() {
    let (mut srv, mut os, mut fs, _s, _rep, mut cl, d, _) = ring_setup(3, 8);
    cl.submit(&mut os, read(d, 0, 8, 0, 1));
    srv.poll_rings(&mut os, &mut fs);
    let u = RegUnregisterRequest {
        request_id: 3,
        reg_id: d.0,
        generation: d.1,
        _reserved0: 0,
    };
    let r = RegReply::decode(srv.handle(&mut os, &mut fs, &m_unreg(&u), 3).unwrap().as_slice())
        .unwrap();
    assert_eq!(r.status, RegStatus::Ok as u32);
    cl.submit(&mut os, read(d, 0, 8, 0, 2));
    srv.poll_rings(&mut os, &mut fs);
    let c = cl.reap(&mut os, true);
    assert_eq!(
        (c[1].tag, c[1].status, c[1].value),
        (2, DIRECT_STATUS_REG, RegStatus::Stale as u32)
    );
}

#[test]
fn a_replacement_instance_knows_no_ring_of_its_predecessor() {
    let (mut srv, mut os, mut fs, _s, rep, mut cl, d, _) = ring_setup(3, 8);
    cl.submit(&mut os, read(d, 0, 8, 0, 1));
    // The new instance: a fresh server (new epoch), same fake kernel and memory.
    let mut next = DirectServer::new(0xE1);
    assert!(!next.has_rings());
    assert!(!next.poll_rings(&mut os, &mut fs));
    assert_eq!(
        destroy(&mut next, &mut os, &mut fs, 3, rep.ring_id, rep.ring_generation).status,
        RING_STATUS_STALE_RING
    );
    assert_eq!(cl.word(&mut os, RingHeader::SQ_HEAD), 0, "nobody accepted it");
    let _ = &mut srv;
}

#[test]
fn a_pass_checks_each_registration_once_not_per_entry() {
    let (mut srv, mut os, mut fs, _s, _rep, mut cl, d, _) = ring_setup(3, 32);
    for t in 0..32 {
        cl.put(&mut os, read(d, t * 64, 64, 0, t));
    }
    cl.publish(&mut os);
    let checks_before = os.cap_checks;
    srv.poll_rings(&mut os, &mut fs);
    assert_eq!(srv.rings.counters.accepted, 32);
    assert_eq!(srv.rings.counters.batches, 1, "one pass, one batch of 32");
    // One check of the control area, one of the data window: not one per entry.
    assert_eq!(os.cap_checks - checks_before, 2);
}

/// Every accepted entry completes exactly once over many passes (what the drop / duplicate
/// controls break: this test fails under `vfs-ring-nc-drop-cqe` and `vfs-ring-nc-dup-cqe`).
#[test]
fn every_accepted_entry_completes_exactly_once_over_many_passes() {
    let (mut srv, mut os, mut fs, _s, _rep, mut cl, d, _) = ring_setup(3, 8);
    let mut seen = std::vec![0u32; 200];
    let mut next = 0u32;
    while next < 200 {
        for _ in 0..5 {
            if next < 200 {
                cl.put(&mut os, read(d, (next % 8) * 32, 32, 0, next));
                next += 1;
            }
        }
        cl.publish(&mut os);
        while srv.poll_rings(&mut os, &mut fs) {}
        for c in cl.reap(&mut os, true) {
            seen[c.tag as usize] += 1;
        }
    }
    let k = srv.rings.counters;
    assert_eq!(k.accepted, 200);
    assert!(seen.iter().all(|&n| n == 1), "missing or duplicate completions");
    assert_eq!(k.completed, 200);
}
