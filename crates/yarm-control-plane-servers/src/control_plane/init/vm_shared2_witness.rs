// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VM-SHARED2 — init's live fork-exclusion witness (`vm-shared2-witness`, default off), cases
//! L1–L9 of `doc/VM_SHARED_DESIGN.md` §8.1, VM-REAP1's process teardown, VM-COPYOUT1's clock,
//! VM-COW-ORDER1's stores and overlapping forks, VM-COPYOUT2's receives, and VM-COPYOUT3's
//! deliveries into a thread that sleeps in its receive.
//!
//! The processes and threads, all real, over real syscalls only:
//!
//! ```text
//! P  init's main thread, CPU 0   the client, and the process that forks
//! S  a second thread, CPU 1      registers, submits, checks and unregisters in a loop (L6)
//! T  a third thread, CPU 2      only with three CPUs: it stores through an old translation
//! B  a fork child, CPU 1         the backend: made before any excluded memory exists, so it can
//!                                only reach that memory through the regions sent to it
//! C  fork children, CPU 0        one per case
//! Q  a fork child                a client that exits with a request in flight (L8), and its child G
//! V  a fork child                a process that dies owning more objects than one release batch
//! ```
//!
//! P and B share a ring in excluded memory: request slots with an id, a state and the clock at
//! submission, acceptance and completion. A request can be HELD: B accepts it, says so, and touches
//! the buffer only once P opens its gate. Every ordering in a case is one of those states, a
//! message or an exited task; no case depends on how long anything takes, and every wait has a
//! bound that only turns a missing event into a failure. B's file is private to B, so what a WRITE
//! delivered is judged twice: by B, against the bytes the request says it must find, and by P,
//! reading the file back into another buffer.
//!
//! This is a witness of the kernel mechanism. It is not registered I/O through RAMFS, VFS or the
//! storage services, which keep using ordinary objects.
//!
//! The kernel half (`kernel::vm_shared2_witness`) is asked for through refused `CapRelinquish`
//! calls: a ledger, a process's view of excluded memory by identity, where the next child runs, and
//! the held and the failed forks of L6 and L7.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};
use yarm_user_rt::ipc::Message;
use yarm_user_rt::syscall::{self as sys, FutexScope, FutexTimedWait, ProbedMessage, SyscallError};

pub(super) const SELECTOR: u64 = 32;
const PAGE: usize = 4096;
const RW: usize = 0x3;

// Addresses nothing else in init uses.
const RING: usize = 0x3A00_0000;
/// Ordinary page, two excluded objects of two pages, ordinary page: four objects, no gap.
const O1: usize = 0x3A10_0000;
const X1: usize = O1 + PAGE;
const X2: usize = X1 + 2 * PAGE;
const O2: usize = X2 + 2 * PAGE;
const X4: usize = 0x3A20_0000;
const DRAIN: usize = 0x3A28_0000;
const SIB: usize = 0x3A30_0000;
const NEW: usize = 0x3A40_0000;
const Q_RING: usize = 0x3A50_0000;
const Q_BUF: usize = 0x3A58_0000;
const B_WIN: usize = 0x3B00_0000;
const B_FILE: usize = 0x3B80_0000;
const FILE_PAGES: usize = 16;
/// V's own objects, four pages apart, its second mapping of two of them, and P's window on the one
/// V shares with it.
const V_OWN: usize = 0x3A60_0000;
const V_TWICE: usize = 0x3A70_0000;
const KEPT: usize = 0x3A78_0000;
/// Two ordinary pages, an object each, for answers of NR 18, and the one address of three that has
/// half its answer in each.
const CLK: usize = 0x3A68_0000;
/// Objects that only take capability slots.
const FILL: usize = 0x3A90_0000;
const CLK_ONE: usize = CLK + 64;
const CLK_CHILD: usize = CLK + 128;
const CLK_EDGE: usize = CLK + PAGE - 8;
/// The store cases use the same two pages, mapped anew: P's, S's, T's and a child's own words.
const BY_P: usize = CLK + 64;
const BY_S: usize = CLK + 512;
const BY_T: usize = CLK + 1024;
const BY_C: usize = CLK + 2048;
const V_ORDINARY: usize = 24;
const V_EXCLUDED: usize = 12;
const V_OBJECTS: usize = V_ORDINARY + V_EXCLUDED;

/// `sys::PageFault` and the other codes, as the probes print them.
const GONE: u32 = 0xF;

// ── patterns ────────────────────────────────────────────────────────────────────────────────

/// Byte `i` under `seed`: every position of every pattern depends on both, across pages.
fn byte(seed: u32, i: usize) -> u8 {
    let x = (seed.wrapping_mul(0x9E37_79B1)) ^ (i as u32).wrapping_mul(0x85EB_CA77);
    (x ^ (x >> 15) ^ (x >> 7)) as u8
}

fn fill(va: usize, len: usize, seed: u32) {
    for i in 0..len {
        // SAFETY: `va..va+len` is mapped writable in this process.
        unsafe { core::ptr::write_volatile((va + i) as *mut u8, byte(seed, i)) };
    }
}

/// The first byte of `va..va+len` that is not `seed`'s, or -1 when all are exact.
fn differs(va: usize, len: usize, seed: u32) -> i64 {
    for i in 0..len {
        // SAFETY: `va..va+len` is mapped in this process.
        if unsafe { core::ptr::read_volatile((va + i) as *const u8) } != byte(seed, i) {
            return i as i64;
        }
    }
    -1
}

/// The clock, asked once. A refusal is a failure of the run (VM-COPYOUT1): a fork on the other CPU
/// may just have made this stack page copy-on-write, and that is the kernel's to resolve.
fn now() -> u64 {
    match sys::clock_gettime(sys::CLOCK_MONOTONIC) {
        Ok(t) => t.as_ns().unwrap_or(0),
        Err(e) => {
            yarm_user_rt::user_log!("VS2_CLOCK_FAIL err={:?}", e);
            0
        }
    }
}

const BOUND_NS: u64 = 60_000_000_000;

fn until(mut done: impl FnMut() -> bool) -> bool {
    let deadline = now().saturating_add(BOUND_NS);
    loop {
        for _ in 0..20_000 {
            if done() {
                return true;
            }
            core::hint::spin_loop();
        }
        if now() > deadline {
            return false;
        }
        let _ = sys::yield_now();
    }
}

// ── the ring ────────────────────────────────────────────────────────────────────────────────

const FREE: u32 = 0;
const SUBMITTED: u32 = 1;
const ACCEPTED: u32 = 2;
const DONE: u32 = 3;

const OP_WRITE: u32 = 1; // buffer -> file; result = first byte that is not `seed`'s
const OP_READ: u32 = 2; // file -> buffer
const OP_FILL: u32 = 3; // file := seed
const OP_CHECK: u32 = 4; // result = first file byte that is not `seed`'s
const OP_UNREG: u32 = 5; // give the buffer back
const OP_GATE_Q: u32 = 6; // open the gate of Q's ring (Q is gone)
const OP_DROP_Q: u32 = 7; // give back everything Q registered
const OP_EXIT: u32 = 8;

const HELD: u32 = 1;
const EXACT: u32 = u32::MAX;

#[repr(C)]
struct Slot {
    state: AtomicU32,
    op: AtomicU32,
    reg: AtomicU32,
    off: AtomicU32,
    len: AtomicU32,
    file: AtomicU32,
    seed: AtomicU32,
    flags: AtomicU32,
    id: AtomicU32,
    result: AtomicU32,
    submitted: AtomicU64,
    accepted: AtomicU64,
    completed: AtomicU64,
}

/// A page (and a bit) of excluded memory. The first four words are the header every registered
/// region starts with when it is sent: magic, 1 = ring / 2 = buffer, ring number, registration.
#[repr(C)]
struct Ring {
    head: [AtomicU32; 4],
    /// Regions sent to B so far, Q's included (P counts those before Q exists): B looks at its
    /// endpoint only while it is owed one.
    sent: AtomicU32,
    gate: AtomicU32,
    /// B leaves its endpoint alone while this is set.
    paused: AtomicU32,
    _pad: AtomicU32,
    known: [AtomicU32; REGS],
    slots: [Slot; 24],
}
const MAGIC: u32 = 0x5653_3242;
const REGS: usize = 64;
const _: () = assert!(core::mem::size_of::<Ring>() <= PAGE);

/// SAFETY of every use: `va` is a mapped ring page of this process.
fn ring(va: usize) -> &'static Ring {
    // SAFETY: as above; every field is an atomic and any bit pattern is valid.
    unsafe { &*(va as *const Ring) }
}

#[derive(Clone, Copy)]
struct Req {
    op: u32,
    reg: u32,
    len: usize,
    file: usize,
    seed: u32,
    flags: u32,
}

/// A client's side of one ring: it owns the slots from `base`.
#[derive(Clone, Copy)]
struct Client {
    ring: usize,
    base: usize,
    send: u64,
}

static IDS: AtomicU32 = AtomicU32::new(1);

struct Outcome {
    id: u32,
    result: u32,
    submitted: u64,
    accepted: u64,
    completed: u64,
}

impl Client {
    fn slot(&self, n: usize) -> &'static Slot {
        &ring(self.ring).slots[self.base + n]
    }
    fn submit(&self, n: usize, r: Req) -> u32 {
        let s = self.slot(n);
        let id = IDS.fetch_add(1, SeqCst);
        s.op.store(r.op, SeqCst);
        s.reg.store(r.reg, SeqCst);
        s.off.store(0, SeqCst);
        s.len.store(r.len as u32, SeqCst);
        s.file.store(r.file as u32, SeqCst);
        s.seed.store(r.seed, SeqCst);
        s.flags.store(r.flags, SeqCst);
        s.id.store(id, SeqCst);
        s.result.store(0, SeqCst);
        s.submitted.store(now(), SeqCst);
        s.accepted.store(0, SeqCst);
        s.completed.store(0, SeqCst);
        s.state.store(SUBMITTED, SeqCst);
        id
    }
    fn accepted(&self, n: usize) -> bool {
        until(|| self.slot(n).state.load(SeqCst) == ACCEPTED)
    }
    fn still_held(&self, n: usize) -> bool {
        self.slot(n).state.load(SeqCst) == ACCEPTED
    }
    fn finish(&self, n: usize) -> Option<Outcome> {
        let s = self.slot(n);
        if !until(|| s.state.load(SeqCst) == DONE) {
            return None;
        }
        let o = Outcome {
            id: s.id.load(SeqCst),
            result: s.result.load(SeqCst),
            submitted: s.submitted.load(SeqCst),
            accepted: s.accepted.load(SeqCst),
            completed: s.completed.load(SeqCst),
        };
        s.state.store(FREE, SeqCst);
        Some(o)
    }
    fn run(&self, n: usize, r: Req) -> Option<Outcome> {
        self.submit(n, r);
        self.finish(n)
    }
    /// The request's result as a mismatch position: -1 exact, -2 no completion.
    fn at(&self, n: usize, r: Req) -> i64 {
        self.run(n, r).map_or(-2, |o| position(o.result))
    }
    /// Announce a region to B and send it. The object's first bytes carry its name until B says
    /// it has mapped it.
    fn send_region(&self, va: usize, cap: u64, len: usize, kind: u32, ring_no: u32, reg: u32) {
        let head = ring(va);
        for (word, v) in head.head.iter().zip([MAGIC, kind, ring_no, reg]) {
            word.store(v, SeqCst);
        }
        // SAFETY: this process's SEND capability and object.
        let sent = unsafe { sys::send_shared_region_large(self.send, cap, 0, len) };
        if let Err(e) = sent {
            yarm_user_rt::user_log!("VS2_SEND_FAIL va={:#x} err={:?}", va, e);
        }
    }
    fn register(&self, va: usize, cap: u64, len: usize, reg: u32) -> bool {
        let r = ring(self.ring);
        r.known[reg as usize].store(0, SeqCst);
        self.send_region(va, cap, len, 2, ring(self.ring).head[2].load(SeqCst), reg);
        ring(RING).sent.fetch_add(1, SeqCst);
        until(|| r.known[reg as usize].load(SeqCst) == 1)
    }
    fn unregister(&self, n: usize, reg: u32) -> bool {
        self.run(n, req(OP_UNREG, reg, 0, 0, 0))
            .is_some_and(|o| o.result == 1)
    }
}

fn position(result: u32) -> i64 {
    if result == EXACT {
        -1
    } else {
        i64::from(result)
    }
}

fn req(op: u32, reg: u32, len: usize, file: usize, seed: u32) -> Req {
    Req {
        op,
        reg,
        len,
        file,
        seed,
        flags: 0,
    }
}

fn object(va: usize, pages: usize, excluded: bool) -> u64 {
    let len = pages * PAGE;
    // SAFETY: `va` is an address range reserved to this witness and unmapped.
    let r = unsafe {
        if excluded {
            sys::vm_anon_map_fork_excluded(va, len, RW)
        } else {
            sys::vm_anon_map_object(va, len, RW)
        }
    };
    match r {
        Ok((_, _, cap)) => cap,
        Err(e) => {
            yarm_user_rt::user_log!("VS2_OBJECT_FAIL va={:#x} err={:?}", va, e);
            0
        }
    }
}

fn release(cap: u64, va: usize, pages: usize) -> bool {
    // SAFETY: this process's own object, range and capability.
    unsafe { sys::release_shared_region_range(cap, va, pages * PAGE) }.is_ok()
}

// ── the kernel half ─────────────────────────────────────────────────────────────────────────

fn ask(op: u64, arg: u64) -> bool {
    sys::cap_relinquish(0x5653 << 48 | op << 40 | arg).is_ok()
}
fn command(op: u64, sub: u64, arg: u64) {
    let _ = sys::cap_relinquish(0x5653 << 48 | op << 40 | sub << 32 | arg);
}
/// The rest of the system is still starting when this cell runs. Its objects, capabilities and
/// frames have stopped changing: twenty looks in a row, 25 ms apart, all alike.
fn settle() -> bool {
    let mut alike = 0;
    until(|| {
        let _ = sys::nanosleep(&sys::Timespec::from_ns(25_000_000), None);
        alike = if ask(8, 0) { alike + 1 } else { 0 };
        alike == 20
    })
}
fn ledger(tag: u64) {
    command(1, tag, 0);
}
fn view(tag: u64, tid: u64) {
    command(2, tag, tid);
}
/// List this process's teardown, which follows, object by object.
fn trace_my_teardown() {
    command(9, 0, 0);
}
fn next_child_on(cpu: u64) {
    command(3, 0, cpu);
}

/// Report every NR 18 into the two pages at `va` (0: none).
fn watch_clock(va: usize) {
    command(10, 0, va as u64);
}
/// Is a fork held at this moment?
fn fork_is_held() -> bool {
    ask(11, 0)
}

// ── NR 18 into memory a fork shares ─────────────────────────────────────────────────────────

/// One NR 18 at `at`, which nothing in this process has touched since the last fork, between two
/// readings into memory of its own. Returns the 16 bytes it finds there.
fn clock_call(label: &str, at: usize) -> [u64; 2] {
    let t0 = now();
    // SAFETY: `at` is in the CLK pages.
    let (ret0, err) = unsafe { sys::clock_gettime_raw(sys::CLOCK_MONOTONIC, at) };
    let t1 = now();
    let got = words_at(at);
    yarm_user_rt::user_log!(
        "VS2_CLOCK_CALL label={} at={:#x} t0={} t1={} ret0={} err={} sec={} nsec={}",
        label,
        at,
        t0,
        t1,
        ret0,
        err,
        got[0],
        got[1]
    );
    got
}

fn words_at(at: usize) -> [u64; 2] {
    // SAFETY: mapped, and 8-byte aligned.
    core::array::from_fn(|i| unsafe { core::ptr::read_volatile((at + 8 * i) as *const u64) })
}

/// What `fill(CLK, TWO, seed)` left at `at`.
fn filled_at(at: usize, seed: u32) -> [u64; 2] {
    core::array::from_fn(|i| {
        u64::from_le_bytes(core::array::from_fn(|b| byte(seed, at - CLK + 8 * i + b)))
    })
}

/// The first byte of the CLK pages that is not `seed`'s, answers at `answers` left out.
fn clk_differs(seed: u32, answers: &[usize]) -> i64 {
    differs_outside(seed, |at| {
        answers.iter().any(|a| (*a..*a + 16).contains(&at))
    })
}

fn differs_outside(seed: u32, left_out: impl Fn(usize) -> bool) -> i64 {
    (0..TWO)
        .filter(|i| !left_out(CLK + i))
        // SAFETY: both pages are mapped.
        .find(|i| unsafe { core::ptr::read_volatile((CLK + i) as *const u8) } != byte(seed, *i))
        .map_or(-1, |i| i as i64)
}

// ── NR 2 and NR 5 into memory a fork shares ─────────────────────────────────────────────────

/// The metadata in the first page, and the payload across the boundary to the second.
const RCV_META: usize = CLK + 256;
const RCV_PAY: usize = CLK + PAGE - 16;
const META_LEN: usize = 40;
/// A message of the case: its opcode, which an ordinary receive puts before the bytes, and them.
const BODY: usize = 64;
const PAY_LEN: usize = 2 + BODY;
const RCV_OP: u16 = 0x5630;

/// How a receive is made: number, ticks (NR 5), with metadata.
type Shape = (usize, usize, bool);
struct RecvRow {
    label: &'static str,
    why: &'static str,
    shape: Shape,
    /// The fork is held here while S receives. 0: init receives, after it.
    phase: u64,
    /// The first message carries a capability.
    grant: bool,
}
const RECV_ROWS: [RecvRow; 8] = {
    const fn row(
        label: &'static str,
        why: &'static str,
        shape: Shape,
        phase: u64,
        grant: bool,
    ) -> RecvRow {
        RecvRow {
            label,
            why,
            shape,
            phase,
            grant,
        }
    }
    [
        row("plain", "RECV_plain", (2, 0, false), 0, false),
        row("v2", "RECV_v2", (2, 0, true), 0, true),
        row("poll", "RECV_poll", (5, 0, false), 0, false),
        row("poll_v2", "RECV_poll_v2", (5, 0, true), 0, false),
        row("timed", "RECV_timed", (5, 200, false), 0, false),
        row("timed_v2", "RECV_timed_v2", (5, 200, true), 0, true),
        row("first", "RECV_first", (2, 0, true), 1, false),
        row("during", "RECV_during", (5, 200, true), 4, true),
    ]
};

fn body_byte(seed: u32, which: u32, i: usize) -> u8 {
    byte(seed ^ which << 12, i)
}

/// Byte `i` of the payload once message `which` (1 or 2) of the round `seed` is in it. NR 1 puts
/// the opcode before the bytes of an ordinary message, and there it stays. A message with a
/// capability is its bytes alone, and leaves the last two bytes of the buffer as they were.
fn payload_byte(seed: u32, which: u32, carries: bool, i: usize) -> u8 {
    match i {
        _ if carries && i < BODY => body_byte(seed, which, i),
        _ if carries => byte(seed, RCV_PAY - CLK + i),
        0 | 1 => RCV_OP.to_le_bytes()[i],
        _ => body_byte(seed, which, i - 2),
    }
}

fn send_numbered(to: u64, seed: u32, which: u32, cap: Option<u64>) -> bool {
    let body: [u8; BODY] = core::array::from_fn(|i| body_byte(seed, which, i));
    let flags = if cap.is_some() {
        Message::FLAG_CAP_TRANSFER
    } else {
        0
    };
    Message::with_header(0, RCV_OP, flags, cap, &body)
        // SAFETY: this process's own endpoint and capability.
        .is_ok_and(|m| unsafe { sys::ipc_send(to, &m) }.is_ok())
}

/// Which message the payload holds: 0, what `fill` left there; -1, neither, or a part of one.
fn payload_is(seed: u32, row: &RecvRow) -> i64 {
    // SAFETY: both pages are mapped.
    let at = |i: usize| unsafe { core::ptr::read_volatile((RCV_PAY + i) as *const u8) };
    let all = |want: &dyn Fn(usize) -> u8| (0..PAY_LEN).all(|i| at(i) == want(i));
    if all(&|i| byte(seed, RCV_PAY - CLK + i)) {
        return 0;
    }
    [1, 2]
        .into_iter()
        .find(|w| all(&|i| payload_byte(seed, *w, row.grant && *w == 1, i)))
        .map_or(-1, i64::from)
}

/// The five metadata words, or nothing if they are what `fill` left there.
fn metadata(seed: u32) -> Option<[u64; 5]> {
    // SAFETY: mapped, and 8-byte aligned.
    let words = core::array::from_fn(|i| unsafe {
        core::ptr::read_volatile((RCV_META + 8 * i) as *const u64)
    });
    let was: [u64; 5] = core::array::from_fn(|i| {
        u64::from_le_bytes(core::array::from_fn(|b| {
            byte(seed, RCV_META - CLK + 8 * i + b)
        }))
    });
    (words != was).then_some(words)
}

/// The first byte outside the two outputs that is not the fill's.
fn around_differs(seed: u32) -> i64 {
    differs_outside(seed, |at| {
        (RCV_META..RCV_META + META_LEN).contains(&at) || (RCV_PAY..RCV_PAY + PAY_LEN).contains(&at)
    })
}

/// One receive into the CLK pages, which nothing in this process has touched since the last fork,
/// and what is there afterwards. `true`: this message, all of it, and nothing else.
fn receive_call(who: &str, own: u64, row: &RecvRow, seed: u32, which: i64) -> bool {
    let (nr, ticks, v2) = row.shape;
    let (meta, meta_len) = if v2 { (RCV_META, META_LEN) } else { (0, 0) };
    let own = own as usize;
    let args = if nr == 2 {
        [own, RCV_PAY, PAY_LEN, meta, meta_len, 0]
    } else {
        [own, RCV_PAY, PAY_LEN, ticks, meta, meta_len]
    };
    let t0 = now();
    // SAFETY: both ranges are in the CLK pages.
    let r = unsafe { sys::ipc_recv_raw(nr, args) };
    let t1 = now();
    let (payload, around) = (payload_is(seed, row), around_differs(seed));
    let m = metadata(seed);
    let w = m.unwrap_or([0; 5]);
    // Status, opcode and flags, length, sender. A capability is there exactly if the message had
    // one, and only then is the opcode here: it is in the payload otherwise.
    let carries = row.grant && which == 1;
    let exact = if v2 {
        w[0] == 1
            && w[1] as u32
                == if carries {
                    u32::from(RCV_OP) | u32::from(Message::FLAG_CAP_TRANSFER) << 16
                } else {
                    0
                }
            && (w[1] >> 32) as usize == if carries { BODY } else { PAY_LEN }
            && w[3] == if carries { 2 } else { 0 }
            && w[4] == 1
            && (w[2] != sys::SYSCALL_NO_TRANSFER_CAP) == carries
    } else {
        m.is_none()
    };
    yarm_user_rt::user_log!(
        "VS2_RECV_CALL label={} who={} t0={} t1={} ret={}/{}/{} err={} payload={} meta={} around={}",
        row.label,
        who,
        t0,
        t1,
        r.ret0,
        r.ret1,
        r.ret2,
        r.err,
        payload,
        if m.is_none() { "before" } else { "written" },
        around
    );
    yarm_user_rt::user_log!(
        "VS2_RECV_META label={} who={} words={:x}/{:x}/{:x}/{:x}/{:x} exact={}",
        row.label,
        who,
        w[0],
        w[1],
        w[2],
        w[3],
        w[4],
        exact as u8
    );
    payload == which && exact && around == -1
}

// ── a delivery into a thread that sleeps in its receive ─────────────────────────────────────

/// Who sends, and what.
#[derive(Clone, Copy, PartialEq)]
enum By {
    /// NR 1 of init's, or of the forked child's.
    Init,
    Child,
    /// NR 6 of init's: the sleeper gets the request and a reply capability.
    Call,
    /// NR 7 of S's: the sleeper is init, which has made the call.
    Reply,
}
struct ParkRow {
    label: &'static str,
    /// The fork while the receiver sleeps, if there is one.
    why: Option<&'static str>,
    shape: Shape,
    by: By,
    grant: bool,
    /// This form is told to receive again: its message waits on the queue.
    again: bool,
    /// The receiver's process has no free capability slot when the message is sent.
    full: bool,
}
/// Long enough that no row meets it.
const FAR: usize = 60_000;
const PARK_ROWS: [ParkRow; 9] = {
    const fn row(
        label: &'static str,
        why: Option<&'static str>,
        shape: Shape,
        by: By,
        grant: bool,
        again: bool,
    ) -> ParkRow {
        ParkRow {
            label,
            why,
            shape,
            by,
            grant,
            again,
            full: false,
        }
    }
    [
        row("writable", None, (2, 0, true), By::Init, false, false),
        row(
            "plain",
            Some("PARK_plain"),
            (2, 0, true),
            By::Init,
            false,
            false,
        ),
        row(
            "grant",
            Some("PARK_grant"),
            (2, 0, true),
            By::Init,
            true,
            false,
        ),
        row(
            "timed",
            Some("PARK_timed"),
            (5, FAR, true),
            By::Child,
            false,
            false,
        ),
        row(
            "legacy",
            Some("PARK_legacy"),
            (5, FAR, false),
            By::Init,
            false,
            false,
        ),
        row(
            "again",
            Some("PARK_again"),
            (2, 0, false),
            By::Init,
            false,
            true,
        ),
        row(
            "call",
            Some("PARK_call"),
            (2, 0, true),
            By::Call,
            false,
            false,
        ),
        row(
            "reply",
            Some("PARK_reply"),
            (2, 0, true),
            By::Reply,
            false,
            false,
        ),
        ParkRow {
            full: true,
            ..row("full", None, (2, 0, true), By::Init, true, true)
        },
    ]
};
const ANSWER_NO: u32 = 3;

/// The thread that calls is the one whose sleeping receives into the CLK pages are reported.
fn watch_my_sleep() {
    command(19, 0, CLK as u64);
}
/// That thread is asleep in one, and on no CPU. The kernel half says so, with `tag`.
fn is_asleep(tag: u64) -> bool {
    ask(20, tag << 32)
}

/// The capability slots of a process here, as the kernel gives them out.
const SLOTS: usize = 512;
/// This process's capability space gets `slots` slots, if every capability it has fits.
fn resize(slots: usize) -> bool {
    // Not every port tells an error from an answer; no error is as large as a size asked for here.
    slots > 32 && sys::control_plane_set_cnode_slots(1, slots).is_ok_and(|given| given == slots)
}
/// Leave this process, which is S's too, without a free capability slot: as few slots as its
/// capabilities allow, and an object in each that is free. How many slots, and the objects.
fn fill_the_space(filler: &mut [u64; 96]) -> (usize, usize) {
    let (mut no, mut yes) = (32, SLOTS);
    while no + 1 < yes {
        let mid = (no + yes) / 2;
        if resize(mid) {
            yes = mid;
        } else {
            no = mid;
        }
    }
    let mut n = 0;
    while n < filler.len() {
        // SAFETY: a range of this case's own, unmapped.
        let Ok((_, _, cap)) = (unsafe { sys::vm_anon_map_object(FILL + n * PAGE, PAGE, RW) })
        else {
            break;
        };
        filler[n] = cap;
        n += 1;
    }
    (yes, n)
}
/// Give everything back that [`fill_the_space`] took.
fn free_the_space(filler: &[u64]) -> bool {
    let mut ok = true;
    for (n, cap) in filler.iter().enumerate() {
        ok &= release(*cap, FILL + n * PAGE, 1);
    }
    resize(SLOTS) && ok
}

fn body(seed: u32, which: u32) -> [u8; BODY] {
    core::array::from_fn(|i| body_byte(seed, which, i))
}

/// One receive into the CLK pages that is to sleep, what the registers hold after it, and what is
/// in memory then: 1, message 1 with nothing beside it; 0, nothing new at all; -1, anything else.
fn sleep_in(who: &str, own: u64, row: &ParkRow, seed: u32, turn: u32) -> i64 {
    let (nr, ticks, v2) = row.shape;
    let (meta, meta_len) = if v2 { (RCV_META, META_LEN) } else { (0, 0) };
    let own = own as usize;
    let args = if nr == 2 {
        [own, RCV_PAY, PAY_LEN, meta, meta_len, 0]
    } else {
        [own, RCV_PAY, PAY_LEN, ticks, meta, meta_len]
    };
    let t0 = now();
    // SAFETY: both ranges are in the CLK pages.
    let r = unsafe { sys::ipc_recv_raw(nr, args) };
    let t1 = now();
    // A message with a capability, a request and a reply are their bytes alone.
    let bare = row.grant || matches!(row.by, By::Call | By::Reply);
    // SAFETY: both pages are mapped.
    let at = |i: usize| unsafe { core::ptr::read_volatile((RCV_PAY + i) as *const u8) };
    let there = (0..PAY_LEN).all(|i| at(i) == payload_byte(seed, 1, bare, i));
    let m = metadata(seed);
    let w = m.unwrap_or([0; 5]);
    let around = around_differs(seed);
    let memory = if clk_differs(seed, &[]) == -1 {
        0
    } else if there && around == -1 && m.is_some() == v2 {
        1
    } else {
        -1
    };
    yarm_user_rt::user_log!(
        "VS2_PARK_CALL label={} who={} turn={} t0={} t1={} ret={}/{}/{} err={} memory={} around={}",
        row.label,
        who,
        turn,
        t0,
        t1,
        r.ret0,
        r.ret1,
        r.ret2,
        r.err,
        memory,
        around
    );
    yarm_user_rt::user_log!(
        "VS2_PARK_META label={} who={} turn={} words={:x}/{:x}/{:x}/{:x}/{:x}",
        row.label,
        who,
        turn,
        w[0],
        w[1],
        w[2],
        w[3],
        w[4]
    );
    memory
}

fn call_numbered(own: u64, seed: u32) -> bool {
    Message::with_header(0, RCV_OP, 0, None, &body(seed, 1))
        // SAFETY: this process's own endpoint, which is the reply endpoint too.
        .is_ok_and(|m| unsafe { sys::ipc_call(own, own, &m) }.is_ok())
}
fn reply_numbered(cap: u64, seed: u32, which: u32) -> bool {
    Message::new(0, &body(seed, which))
        // SAFETY: a capability of this process; the kernel judges it.
        .is_ok_and(|m| unsafe { sys::ipc_reply_settled(cap, &m) }.is_ok())
}
/// The next message on `own`, without sleeping for it.
fn poll(own: u64) -> Option<sys::ReceivedMessage> {
    let mut got = None;
    until(|| {
        // SAFETY: P's own endpoint.
        got = unsafe { sys::ipc_recv_v2_timeout_quiet(own, 0) }.unwrap_or(None);
        got.is_some()
    });
    got
}

/// S's part.
fn sleeper_job() {
    let [own, seed, n] = [0, 1, 2].map(|i| S_RECEIVE[i].load(SeqCst));
    let (row, seed) = (&PARK_ROWS[n as usize % PARK_ROWS.len()], seed as u32);
    let ok = if row.by == By::Reply {
        // Init's request, taken from the queue; then init sleeps, this thread forks, and answers.
        let cap = poll(own).and_then(|m| m.reply_cap).unwrap_or(0);
        S_WARM.store(1, SeqCst);
        let mut ok = cap != 0 && until(|| is_asleep(1));
        let tid = if ok {
            fork_by_sibling("VS2_PARK_FORK")
        } else {
            0
        };
        S_CHILD.store(tid, SeqCst);
        ok &= tid != 0 && is_asleep(2);
        ok & reply_numbered(cap, seed, 1)
    } else {
        // CPU 1 has writable translations of both pages before it sleeps.
        warm_pages();
        watch_my_sleep();
        S_WARM.store(1, SeqCst);
        let mut ok = sleep_in("sibling", own, row, seed, 1) == i64::from(!row.again);
        S_TOLD.store(1, SeqCst);
        if row.again {
            ok &= until(|| S_ROOM.load(SeqCst) == 1);
            ok &= sleep_in("sibling", own, row, seed, 2) == 1;
        }
        if row.by == By::Call {
            let cap = metadata(seed).map_or(0, |m| m[2]);
            ok &= cap != 0 && reply_numbered(cap, seed, ANSWER_NO);
        }
        ok
    };
    JOB_OK[S].store(ok as u32, SeqCst);
    JOB[S].store(JOB_NONE, SeqCst);
}

/// Both pages, written by this thread; the bytes are the ones that are there.
fn warm_pages() {
    for at in [CLK, CLK + PAGE] {
        // SAFETY: P's pages.
        unsafe {
            let p = at as *mut u8;
            core::ptr::write_volatile(p, core::ptr::read_volatile(p));
        }
    }
}

// ── the backend ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Default)]
struct Mapped {
    va: usize,
    cap: u64,
}

fn copy(from: usize, to: usize, len: usize) {
    for i in 0..len {
        // SAFETY: both ranges are mapped in B, and `to` writable.
        unsafe {
            core::ptr::write_volatile(
                (to + i) as *mut u8,
                core::ptr::read_volatile((from + i) as *const u8),
            )
        };
    }
}

fn give_back(m: &mut Mapped) -> bool {
    let cap = core::mem::take(m).cap;
    // SAFETY: a region this process received.
    cap != 0 && unsafe { sys::release_shared_region_mapping(cap) }.is_ok()
}

/// B. Never returns.
fn backend(recv: u64) -> ! {
    // SAFETY: an unused range of B's own.
    let file = unsafe { sys::vm_anon_map(B_FILE, FILE_PAGES * PAGE, RW) }.is_ok();
    yarm_user_rt::user_log!("VS2_BACKEND file={} recv={}", file as u8, recv);
    let mut rings = [Mapped::default(); 2];
    let mut regs = [[Mapped::default(); REGS]; 2];
    let mut windows = [false; 32];
    let window_of = |va: usize, windows: &mut [bool; 32], used: bool| {
        windows[(va - B_WIN) / (2 * PAGE)] = used;
    };
    let mut taken = 0u32;
    let mut gate_q = false;
    loop {
        let owed = rings[0].va == 0
            || (ring(rings[0].va).sent.load(SeqCst) != taken
                && ring(rings[0].va).paused.load(SeqCst) == 0);
        if owed && let Some(w) = windows.iter().position(|used| !used) {
            let va = B_WIN + w * 2 * PAGE;
            // SAFETY: a free window of B's.
            match unsafe { sys::recv_shared_region_probe(recv, va, 2 * PAGE, true) } {
                Ok(Some(ProbedMessage::Region { cap, .. })) => {
                    window_of(va, &mut windows, true);
                    let [magic, kind, no, reg] =
                        core::array::from_fn(|i| ring(va).head[i].load(SeqCst));
                    let (no, reg) = ((no & 1) as usize, reg as usize % REGS);
                    if rings[0].va != 0 {
                        taken += 1;
                    }
                    if magic != MAGIC {
                        yarm_user_rt::user_log!("VS2_BACKEND_BAD magic={:#x}", magic);
                    } else if kind == 1 {
                        rings[no] = Mapped { va, cap };
                        ring(va).known[0].store(1, SeqCst);
                    } else {
                        regs[no][reg] = Mapped { va, cap };
                        ring(rings[no].va).known[reg].store(1, SeqCst);
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    yarm_user_rt::user_log!("VS2_BACKEND_RECV_FAIL err={:?}", e);
                    exit_now();
                }
            }
        }
        for no in 0..2 {
            if rings[no].va == 0 {
                continue;
            }
            for n in 0..24 {
                let r = ring(rings[no].va);
                let s = &r.slots[n];
                let state = s.state.load(SeqCst);
                if state == SUBMITTED {
                    s.accepted.store(now(), SeqCst);
                    s.state.store(ACCEPTED, SeqCst);
                } else if state != ACCEPTED {
                    continue;
                }
                let open = r.gate.load(SeqCst) == 1 || (no == 1 && gate_q);
                if s.flags.load(SeqCst) & HELD != 0 && !open {
                    continue;
                }
                let reg = s.reg.load(SeqCst) as usize % REGS;
                let buf = regs[no][reg].va;
                let len = (s.len.load(SeqCst) as usize).min(2 * PAGE);
                let at = B_FILE + (s.file.load(SeqCst) as usize).min((FILE_PAGES - 2) * PAGE);
                let seed = s.seed.load(SeqCst);
                let op = s.op.load(SeqCst);
                let result = match op {
                    OP_WRITE if buf != 0 => {
                        let first = differs(buf, len, seed);
                        copy(buf, at, len);
                        first as i32 as u32
                    }
                    OP_READ if buf != 0 => {
                        copy(at, buf, len);
                        EXACT
                    }
                    OP_FILL => {
                        fill(at, len, seed);
                        EXACT
                    }
                    OP_CHECK => differs(at, len, seed) as i32 as u32,
                    OP_UNREG if buf != 0 => {
                        window_of(buf, &mut windows, false);
                        give_back(&mut regs[no][reg]) as u32
                    }
                    OP_GATE_Q => {
                        gate_q = true;
                        1
                    }
                    OP_DROP_Q => {
                        // Nothing of Q's may still be pending when its memory goes.
                        let held = (0..24)
                            .filter(|&i| ring(rings[1].va).slots[i].state.load(SeqCst) == ACCEPTED)
                            .count();
                        let mut given = 0;
                        for m in regs[1].iter_mut().filter(|m| m.va != 0) {
                            window_of(m.va, &mut windows, false);
                            given += give_back(m) as u32;
                        }
                        window_of(rings[1].va, &mut windows, false);
                        given += give_back(&mut rings[1]) as u32;
                        given | (held as u32) << 8
                    }
                    OP_EXIT => 1,
                    _ => 0,
                };
                s.result.store(result, SeqCst);
                s.completed.store(now(), SeqCst);
                s.state.store(DONE, SeqCst);
                if op == OP_EXIT {
                    let mut given = give_back(&mut rings[0]) as u32;
                    for m in regs.iter_mut().flatten().filter(|m| m.va != 0) {
                        given += give_back(m) as u32;
                    }
                    yarm_user_rt::user_log!("VS2_BACKEND_EXIT given_back={}", given);
                    exit_now();
                }
            }
        }
        for _ in 0..20_000 {
            core::hint::spin_loop();
        }
        let _ = sys::yield_now();
    }
}

fn exit_now() -> ! {
    // SAFETY: no pointer arguments; this does not return on success.
    let _ = unsafe { sys::exit_current_task() };
    loop {
        let _ = sys::yield_now();
    }
}

// ── a child's capabilities, by rank (`vfs_lifetime_witness.rs`) ─────────────────────────────

const GEN_WINDOW: u64 = 64;

fn occupied(cap: u64) -> bool {
    matches!(
        sys::ipc_caller_session(cap),
        Ok(_) | Err(SyscallError::WrongObject)
    )
}

fn parent_rank(cap: u64, g0: u64) -> usize {
    (0..cap & 0xFFFF)
        .filter(|&i| (g0..g0 + GEN_WINDOW).any(|g| occupied((g << 16) | i)))
        .count()
}

fn child_cap(rank: usize, g0: u64) -> u64 {
    (0..1024u64)
        .map(|i| (g0 << 16) | i)
        .filter(|&cap| occupied(cap))
        .nth(rank)
        .unwrap_or(0)
}

/// B's endpoint: the kernel half knows which slot it used.
fn backend_endpoint(g0: u64) -> u64 {
    (0..1024u64)
        .map(|i| (g0 << 16) | i)
        .find(|&cap| ask(7, cap))
        .unwrap_or(0)
}

// ── children ────────────────────────────────────────────────────────────────────────────────

/// What this process finds at `va`, without touching it: NR 9 with a deadline that has passed.
/// An unmapped address is `PageFault`; a mapped word is `ValueChanged` or, if it happens to hold
/// `expected`, `TimedOut`. None of them parks.
fn probe(va: usize) -> u32 {
    match sys::futex_wait_until(
        va as *const u32,
        0x5EED_0001,
        FutexScope::Private,
        Some(1),
        sys::FUTEX_BITSET_MATCH_ANY,
    ) {
        Err(SyscallError::PageFault) => GONE,
        Ok(FutexTimedWait::ValueChanged) => 1,
        Ok(FutexTimedWait::TimedOut) => 2,
        Ok(FutexTimedWait::Woken) => 3,
        Err(_) => 4,
    }
}

/// One nibble per address: `F` is unmapped.
fn probes(vas: &[usize]) -> u64 {
    vas.iter()
        .fold(0, |acc, &va| acc << 4 | u64::from(probe(va)))
}

const EXCLUDED_PAGES: [usize; 5] = [RING, X1, X1 + PAGE, X2, X2 + PAGE];
const ALL_GONE: u64 = 0xF_FFFF;

const WORDS: usize = 8;
type Words = [i64; WORDS];

fn tell(to: u64, op: u16, words: &Words) -> bool {
    let mut b = [0u8; WORDS * 8];
    for (c, w) in b.chunks_exact_mut(8).zip(words) {
        c.copy_from_slice(&w.to_le_bytes());
    }
    Message::with_header(0, op, 0, None, &b)
        // SAFETY: this process's SEND capability.
        .is_ok_and(|m| unsafe { sys::ipc_send(to, &m) }.is_ok())
}

/// A message as `tell` sends it. NR 1 delivers the opcode as the first two bytes of the payload.
fn heard(m: &Message) -> Option<(u16, Words)> {
    let (op, body) = m.as_slice().split_first_chunk::<2>()?;
    let body: &[u8; WORDS * 8] = body.try_into().ok()?;
    let words = core::array::from_fn(|i| {
        i64::from_le_bytes(body[i * 8..i * 8 + 8].try_into().unwrap_or([0; 8]))
    });
    Some((u16::from_le_bytes(*op), words))
}

/// The next message, which must be an `op`.
fn hear(from: u64, op: u16) -> Option<Words> {
    let mut words = None;
    until(|| {
        // SAFETY: this process's RECEIVE capability.
        match unsafe { sys::ipc_recv_v2_timeout_quiet(from, 20) } {
            Ok(None) => return false,
            Ok(Some(r)) => match heard(&r.message) {
                Some((got, w)) if got == op => words = Some(w),
                other => yarm_user_rt::user_log!(
                    "VS2_UNEXPECTED op={:?} want={}",
                    other.map(|(op, _)| op),
                    op
                ),
            },
            Err(e) => yarm_user_rt::user_log!("VS2_HEAR_FAIL err={:?}", e),
        }
        true
    });
    words
}

/// Child to parent: `BORN` first, then one answer per command.
const BORN: u16 = 0x5601;
const ANSWER: u16 = 0x5602;
const Q_BORN: u16 = 0x5603;
const V_BORN: u16 = 0x5604;
/// Parent to child, in word 0 of `ORDER`.
const ORDER: u16 = 0x5610;
const LOOK: i64 = 1;
const OVERLAY: i64 = 2;
const NAMES: i64 = 3;
const TOUCH: i64 = 4;
const EXIT: i64 = 5;
const CLOCK: i64 = 6;
const PAGES: i64 = 7;
const RECEIVE: i64 = 8;
const SEND: i64 = 9;
const UNCHANGED: i64 = 10;

/// Everything a child needs, computed by its parent before the fork.
#[derive(Clone, Copy)]
struct Family {
    g0: u64,
    b_send: usize,
    own: usize,
    up: usize,
    down: usize,
}

/// C: report what is reachable, then do as told. `names` are the parent's capability values for
/// excluded objects.
fn child(f: &Family, names: [u64; 2]) -> ! {
    let up = child_cap(f.up, f.g0);
    let down = child_cap(f.down, f.g0);
    let own = child_cap(f.own, f.g0);
    let born = [
        probes(&EXCLUDED_PAGES) as i64,
        i64::from(probe(O1)),
        differs(O1, PAGE, ORD),
        differs(O2, PAGE, ORD + 1),
        sys::fork_epoch() as i64,
        0,
        0,
        0,
    ];
    if !tell(up, BORN, &born) {
        yarm_user_rt::user_log!("VS2_CHILD_MUTE up={} down={}", up, down);
        exit_now();
    }
    while let Some(order) = hear(down, ORDER) {
        let mut a: Words = [0; WORDS];
        match order[0] {
            LOOK => {
                a[0] = probes(&EXCLUDED_PAGES) as i64;
                a[1] = differs(O1, PAGE, ORD);
                a[2] = differs(O2, PAGE, ORD + 1);
            }
            OVERLAY => {
                // The hole is the child's to use: its own memory there is its own.
                for (i, va) in [X1, X2].into_iter().enumerate() {
                    a[i] = (object(va, 2, false) != 0) as i64;
                    if a[i] == 1 {
                        fill(va, 2 * PAGE, 0xC0 + i as u32);
                        a[2 + i] = differs(va, 2 * PAGE, 0xC0 + i as u32);
                    }
                }
            }
            CLOCK => {
                // What it was given; then its own answer, in a page it has only read.
                let seed = order[1] as u32;
                a[0] = clk_differs(seed, &[CLK_EDGE]);
                a[1..3].copy_from_slice(&words_at(CLK_EDGE).map(|w| w as i64));
                clock_call("child", CLK_CHILD);
                a[3] = clk_differs(seed, &[CLK_EDGE, CLK_CHILD]);
                a[4..6].copy_from_slice(&words_at(CLK_EDGE).map(|w| w as i64));
            }
            PAGES => {
                // What it was given, all of it; then a word of its own in each page.
                let seed = order[1] as u32;
                a[0] = clk_differs(seed, &[]);
                a[1] = (store_word(BY_C, 0xC1) & store_word(BY_C + PAGE, 0xC2)) as i64;
                a[2] = clk_differs(seed, &[BY_C, BY_C + PAGE]);
                command(13, 2, 0);
            }
            RECEIVE => {
                // What it was given; then the next message, into pages it has only read.
                let (seed, row) = (order[1] as u32, &RECV_ROWS[order[2] as usize & 7]);
                a[0] = payload_is(seed, row);
                a[1] = metadata(seed).is_some() as i64;
                a[2] = metadata(seed).map_or(-1, |w| w[2] as i64);
                a[3] = around_differs(seed);
                a[4] = receive_call("child", own, row, seed, 2) as i64;
            }
            SEND => a[0] = send_numbered(own, order[1] as u32, 1, None) as i64,
            // The two pages as they were at the fork, all of them.
            UNCHANGED => a[0] = clk_differs(order[1] as u32, &[]),
            NAMES => a = try_names(own, f.g0, names, [order[1] as u32, order[2] as u32]),
            TOUCH => {
                yarm_user_rt::user_log!("VS2_TOUCH va={:#x}", X1);
                // SAFETY: deliberately not: X1 is not mapped here, and this process ends on it.
                let v = unsafe { core::ptr::read_volatile(X1 as *const u8) };
                // Only a control gets here. It says so and ends, so that the rest of the run shows.
                yarm_user_rt::user_log!("VS2_TOUCH_SURVIVED value={}", v);
                exit_now();
            }
            _ => exit_now(),
        }
        tell(up, ANSWER, &a);
    }
    exit_now();
}

/// What a capability of this process is, by content: send it to itself as a region, take that
/// back, and compare the first page with the memory it might be. `excluded` is what X1 and X2 hold
/// at that moment.
#[derive(Clone, Copy, PartialEq)]
enum Is {
    NotMemory,
    Excluded,
    Ordinary,
    Other,
    Lost,
}

fn identify(own: u64, cap: u64, excluded: [u32; 2], given_back: &mut i64) -> Is {
    // SAFETY: the kernel checks whatever `cap` names here.
    if unsafe { sys::send_shared_region_large(own, cap, 0, PAGE) }.is_err() {
        return Is::NotMemory;
    }
    // SAFETY: DRAIN is unmapped in this process between uses.
    let got = unsafe { sys::recv_shared_region_probe(own, DRAIN, PAGE, false) };
    let Ok(Some(ProbedMessage::Region { cap: got, .. })) = got else {
        return Is::Lost;
    };
    let holds = |seeds: [u32; 2]| seeds.iter().any(|&s| differs(DRAIN, PAGE, s) < 0);
    let is = if holds(excluded) {
        Is::Excluded
    } else if holds([ORD, ORD + 1]) {
        Is::Ordinary
    } else {
        Is::Other
    };
    // SAFETY: a region this process received.
    *given_back += unsafe { sys::release_shared_region_mapping(got) }.is_ok() as i64;
    is
}

/// L4: what the parent's names for excluded memory name here (a number may well name something of
/// the child's own), then every capability the child holds. Words: excluded and lost among the
/// names; then sendable, excluded, ordinary, other, lost, and regions given back.
fn try_names(own: u64, g0: u64, names: [u64; 2], excluded: [u32; 2]) -> Words {
    let mut a: Words = [0; WORDS];
    let mut back = 0;
    for name in names {
        let is = identify(own, name, excluded, &mut back);
        a[0] += (is == Is::Excluded) as i64;
        a[1] += (is == Is::Lost) as i64;
        a[7] -= (is != Is::NotMemory) as i64;
    }
    for cap in (0..1024u64).map(|i| (g0 << 16) | i) {
        if !occupied(cap) {
            continue;
        }
        let is = identify(own, cap, excluded, &mut back);
        a[2] += (is != Is::NotMemory) as i64;
        match is {
            Is::NotMemory => {}
            Is::Excluded => a[3] += 1,
            Is::Ordinary => a[4] += 1,
            Is::Other => a[5] += 1,
            Is::Lost => a[6] += 1,
        }
    }
    a[7] += back;
    a
}

/// The ordinary objects' contents at every fork.
const ORD: u32 = 0x0A;

// ── S, the sibling thread ───────────────────────────────────────────────────────────────────

/// 1 while S should loop; it stops at the end of a cycle and says so.
static S_RUN: AtomicU32 = AtomicU32::new(0);
static S_IDLE: AtomicU32 = AtomicU32::new(1);
static S_CYCLES: AtomicU32 = AtomicU32::new(0);
static S_BAD: AtomicU32 = AtomicU32::new(0);
static S_SEND: AtomicU64 = AtomicU64::new(0);
/// The clock case's use of S: asked for, ready for the fork, done; and the answer S saw.
static S_CLOCK: AtomicU32 = AtomicU32::new(0);
const CLOCK_ASKED: u32 = 1;
const CLOCK_READY: u32 = 2;
const CLOCK_DONE: u32 = 3;
static S_CLOCK_GOT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
const S_SLOTS: usize = 4;
const S_REG: u32 = 40;
const S_FILE: usize = 8 * PAGE;

#[repr(C, align(16))]
struct Stack([u8; STACK]);
const STACK: usize = 32768;
static mut S_STACK: Stack = Stack([0; STACK]);
static mut S_TLS: [u8; 256] = [0; 256];
/// The store cases' use of S and T: the job each has, whether it is done, and what came of it.
static JOB: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static JOB_OK: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
const JOB_NONE: u32 = 0;
const JOB_STORE: u32 = 1;
const JOB_FORK: u32 = 2;
const JOB_RACE: u32 = 3;
const JOB_RECEIVE: u32 = 4;
const JOB_SLEEP: u32 = 5;
/// What a receive of S's needs: the endpoint, the seed and the row; and S has its translations.
static S_RECEIVE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static S_WARM: AtomicU32 = AtomicU32::new(0);
/// S's first receive of the row has returned; it may receive again.
static S_TOLD: AtomicU32 = AtomicU32::new(0);
static S_ROOM: AtomicU32 = AtomicU32::new(0);
const S: usize = 0;
const T: usize = 1;
/// T has its writable translation.
static T_WARM: AtomicU32 = AtomicU32::new(0);
static mut T_STACK: Stack = Stack([0; STACK]);
static mut T_TLS: [u8; 256] = [0; 256];
/// What a child of S needs to know, and its TID.
static S_FAMILY: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
static S_CHILD: AtomicU64 = AtomicU64::new(0);

/// One cycle: a new excluded object at one of four addresses, registered, written out, read back
/// from another part of the file, checked, unregistered and released.
fn sibling_cycle(c: &Client, n: u32) {
    let k = n as usize % S_SLOTS;
    let va = SIB + k * 2 * PAGE;
    let t0 = now();
    let cap = object(va, 1, true);
    let reg = S_REG + k as u32;
    let known = cap != 0 && c.register(va, cap, PAGE, reg);
    let (w, f) = (0x1000 + n, 0x2_0000 + n);
    fill(va, PAGE, w);
    let filled = c.run(0, req(OP_FILL, 0, PAGE, S_FILE + 2 * PAGE, f));
    let wrote = c.run(1, req(OP_WRITE, reg, PAGE, S_FILE, w));
    let file = c.at(2, req(OP_CHECK, 0, PAGE, S_FILE, w));
    let read = c.run(3, req(OP_READ, reg, PAGE, S_FILE + 2 * PAGE, 0));
    let seen = differs(va, PAGE, f);
    let unregistered = c.unregister(4, reg);
    let released = release(cap, va, 1);
    let t1 = now();
    let written = wrote.as_ref().map_or(-2, |o| position(o.result));
    let ok = known
        && filled.is_some()
        && written == -1
        && file == -1
        && read.is_some()
        && seen == -1
        && unregistered
        && released;
    S_BAD.fetch_add(!ok as u32, SeqCst);
    let zero = Outcome {
        id: 0,
        result: 0,
        submitted: 0,
        accepted: 0,
        completed: 0,
    };
    let (w, r) = (
        wrote.unwrap_or(zero),
        read.map_or((0, 0, 0, 0), |o| {
            (o.id, o.submitted, o.accepted, o.completed)
        }),
    );
    yarm_user_rt::user_log!(
        "VS2_S n={} cap={} t0={} t1={} w={}/{}/{}/{} r={}/{}/{}/{} wrote={} file={} read={} ok={}",
        n,
        cap,
        t0,
        t1,
        w.id,
        w.submitted,
        w.accepted,
        w.completed,
        r.0,
        r.1,
        r.2,
        r.3,
        written,
        file,
        seen,
        ok as u8
    );
}

/// S's part of the clock case. It writes to both pages, so that CPU 1 has writable translations of
/// them, waits until P's fork is held, and asks for the time across the boundary, once.
fn sibling_clock() {
    for at in [CLK_ONE, CLK_ONE + PAGE] {
        // SAFETY: P's pages; the byte is the one that is there.
        unsafe {
            let p = at as *mut u8;
            core::ptr::write_volatile(p, core::ptr::read_volatile(p));
        }
    }
    S_CLOCK.store(CLOCK_READY, SeqCst);
    if until(fork_is_held) {
        let got = clock_call("sibling", CLK_EDGE);
        S_CLOCK_GOT[0].store(got[0], SeqCst);
        S_CLOCK_GOT[1].store(got[1], SeqCst);
    }
    S_RUN.store(0, SeqCst);
    S_CLOCK.store(CLOCK_DONE, SeqCst);
}

/// A word of its own at `at`, which this thread has not touched since it was mapped. A store
/// instruction is all there is: whatever fault it takes, it completes.
fn store_word(at: usize, value: u64) -> bool {
    // SAFETY: `at` is in the CLK pages, and each writer has its own word.
    unsafe {
        core::ptr::write_volatile(at as *mut u64, value);
        core::ptr::read_volatile(at as *const u64) == value
    }
}

/// A whole fork by S. Returns the child, or 0.
fn fork_by_sibling(line: &str) -> u64 {
    let w: [u64; 7] = core::array::from_fn(|i| S_FAMILY[i].load(SeqCst));
    let f = Family {
        g0: w[0],
        b_send: w[1] as usize,
        own: w[2] as usize,
        up: w[3] as usize,
        down: w[4] as usize,
    };
    let t0 = now();
    // SAFETY: the child runs `child`, which uses no other thread and none of P's locks.
    let r = unsafe { sys::fork() };
    if r == Some(0) {
        child(&f, [w[5], w[6]]);
    }
    yarm_user_rt::user_log!(
        "{} child={} t0={} t1={}",
        line,
        r.map_or(-1, |tid| tid as i64),
        t0,
        now()
    );
    r.unwrap_or(0)
}

/// S's part of a store case, all of it while P's fork is held on CPU 0.
fn sibling_job() {
    let job = JOB[S].load(SeqCst);
    if job == JOB_SLEEP {
        return sleeper_job();
    }
    if job == JOB_RECEIVE {
        // CPU 1 has writable translations of both pages before the fork.
        warm_pages();
        S_WARM.store(1, SeqCst);
    }
    let mut ok = until(fork_is_held);
    match job {
        JOB_RECEIVE => {
            let [own, seed, row] = [0, 1, 2].map(|i| S_RECEIVE[i].load(SeqCst));
            ok &= receive_call("sibling", own, &RECV_ROWS[row as usize & 7], seed as u32, 1);
        }
        JOB_STORE => {
            ok &= store_word(BY_S + PAGE, 0x5A5A);
            command(13, 1, 0);
        }
        JOB_RACE => {
            // The kernel keeps this store's copy in hand until T has stored to the same page.
            command(14, 0, 0);
            ok &= store_word(BY_S, 0x5A5A);
            ok &= until(|| JOB[T].load(SeqCst) == JOB_NONE);
            command(13, 1, 0);
        }
        _ => {
            let tid = fork_by_sibling("VS2_ORDER_FORK");
            S_CHILD.store(tid, SeqCst);
            ok &= tid != 0;
        }
    }
    // The hold ends here, on another CPU than the one it stops.
    command(12, 0, 0);
    JOB_OK[S].store(ok as u32, SeqCst);
    JOB[S].store(JOB_NONE, SeqCst);
}

/// T: warm its translation, wait until S's copy is in hand, and store through whatever it has.
extern "C" fn third() -> ! {
    loop {
        while JOB[T].load(SeqCst) == JOB_NONE {
            let _ = sys::futex_wait(JOB[T].as_ptr(), JOB_NONE, FutexScope::Private);
        }
        // SAFETY: T's word; the bytes are the ones that are there.
        unsafe {
            let p = BY_T as *mut u64;
            core::ptr::write_volatile(p, core::ptr::read_volatile(p));
        }
        T_WARM.store(1, SeqCst);
        let ok = until(|| ask(15, 0));
        let stored = store_word(BY_T, 0x7E7E);
        command(16, 0, 0);
        JOB_OK[T].store((ok && stored) as u32, SeqCst);
        JOB[T].store(JOB_NONE, SeqCst);
    }
}

extern "C" fn sibling() -> ! {
    let c = Client {
        ring: RING,
        base: 12,
        send: S_SEND.load(SeqCst),
    };
    loop {
        while S_RUN.load(SeqCst) == 0 {
            S_IDLE.store(1, SeqCst);
            let _ = sys::futex_wait(S_RUN.as_ptr(), 0, FutexScope::Private);
        }
        S_IDLE.store(0, SeqCst);
        if JOB[S].load(SeqCst) != JOB_NONE {
            S_RUN.store(0, SeqCst);
            sibling_job();
            continue;
        }
        if S_CLOCK.load(SeqCst) == CLOCK_ASKED {
            sibling_clock();
            continue;
        }
        sibling_cycle(&c, S_CYCLES.fetch_add(1, SeqCst));
    }
}

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
extern "C" fn sibling_entry() -> ! {
    core::arch::naked_asm!("call {body}", "ud2", body = sym sibling)
}
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
extern "C" fn third_entry() -> ! {
    core::arch::naked_asm!("call {body}", "ud2", body = sym third)
}
#[cfg(not(target_arch = "x86_64"))]
use {sibling as sibling_entry, third as third_entry};

fn start_third() -> u64 {
    let entry = third_entry as *const () as usize;
    let top = (core::ptr::addr_of_mut!(T_STACK) as usize + STACK) & !0xF;
    let tls = core::ptr::addr_of_mut!(T_TLS) as usize;
    // SAFETY: as for S.
    unsafe { sys::spawn_thread(tls, top, entry) }.unwrap_or(0)
}

fn start_sibling() -> u64 {
    let entry = sibling_entry as *const () as usize;
    let top = (core::ptr::addr_of_mut!(S_STACK) as usize + STACK) & !0xF;
    let tls = core::ptr::addr_of_mut!(S_TLS) as usize;
    // SAFETY: the entry never returns; its stack and TLS are statics of this module.
    unsafe { sys::spawn_thread(tls, top, entry) }.unwrap_or(0)
}

// ── P, the cases ────────────────────────────────────────────────────────────────────────────

struct W {
    c: Client,
    f: Family,
    /// P's own capability values, for its own use.
    own: u64,
    up: u64,
    down: u64,
    pm_send: u64,
    pm_recv: u64,
    x1: u64,
    x2: u64,
    seed: u32,
    /// What X1 and X2 hold after the last `round`.
    holds: [u32; 2],
    failed: u32,
}

const R1: u32 = 1;
const R2: u32 = 2;
/// File offsets.
const F1: usize = 0;
const F2: usize = 2 * PAGE;
const F3: usize = 4 * PAGE;
const TWO: usize = 2 * PAGE;

impl W {
    fn case(&mut self, name: &str, ok: bool) {
        self.failed += !ok as u32;
        yarm_user_rt::user_log!("VS2_CASE case={} ok={}", name, ok as u8);
    }
    fn seeds(&mut self) -> u32 {
        self.seed += 1;
        self.seed
    }

    /// The typed fork, in the parent. In the child it never returns.
    fn fork_child(&mut self, why: &str) -> Option<u64> {
        let before = sys::fork_epoch();
        let names = [self.x1, self.x2];
        // SAFETY: the child runs `child`, which uses no other thread and none of P's locks.
        let r = unsafe { sys::fork() };
        if r == Some(0) {
            child(&self.f, names);
        }
        yarm_user_rt::user_log!(
            "VS2_FORK why={} child={} epoch={}",
            why,
            r.map_or(-1, |tid| tid as i64),
            sys::fork_epoch() - before
        );
        r
    }

    fn order(&self, what: i64) -> Option<Words> {
        self.order_with(what, [0, 0])
    }
    fn order_with(&self, what: i64, seeds: [u32; 2]) -> Option<Words> {
        let mut w: Words = [0; WORDS];
        w[..3].copy_from_slice(&[what, i64::from(seeds[0]), i64::from(seeds[1])]);
        if !tell(self.down, ORDER, &w) {
            return None;
        }
        hear(self.up, ANSWER)
    }

    /// Tell the child to exit and wait until PM has reaped it.
    fn dismiss(&self) {
        let mut w: Words = [0; WORDS];
        w[0] = EXIT;
        tell(self.down, ORDER, &w);
    }
    fn reaped(&self, tid: u64) -> bool {
        until(|| {
            let done = reap(self.pm_send, self.pm_recv, tid) == 0;
            if !done {
                let _ = sys::nanosleep(&sys::Timespec::from_ns(2_000_000), None);
            }
            done
        })
    }

    /// Fork, and read the child's first report: nothing excluded is there, the ordinary memory is.
    fn born(&mut self, why: &str) -> Option<u64> {
        let tid = self.fork_child(why)?;
        self.first_report(why, tid);
        Some(tid)
    }

    fn first_report(&mut self, why: &str, tid: u64) {
        let b = hear(self.up, BORN);
        let ok = b.is_some_and(|b| {
            b[0] == ALL_GONE as i64 && b[1] != i64::from(GONE) && b[2] == -1 && b[3] == -1
        });
        let b = b.unwrap_or([-9; WORDS]);
        yarm_user_rt::user_log!(
            "VS2_BORN why={} tid={} holes={:x} o1={:x} o1_differs={} o2_differs={} ok={}",
            why,
            tid,
            b[0],
            b[1],
            b[2],
            b[3],
            ok as u8
        );
        self.failed += !ok as u32;
    }

    fn gate(&self, open: bool) {
        ring(RING).gate.store(open as u32, SeqCst);
    }

    /// New bytes out of both buffers and new bytes into both, exactly. Returns the four
    /// positions: B's view of each WRITE, the file behind it, and each READ as P sees it.
    fn round(&mut self, label: &str) -> bool {
        let mut ok = true;
        for (reg, va, file) in [(R1, X1, F1), (R2, X2, F2)] {
            let (w, f) = (self.seeds(), self.seeds());
            fill(va, TWO, w);
            let wrote = self.c.at(0, req(OP_WRITE, reg, TWO, file, w));
            let kept = self.c.at(0, req(OP_CHECK, 0, TWO, file, w));
            let filled = self.c.at(0, req(OP_FILL, 0, TWO, file, f));
            let read = self.c.at(0, req(OP_READ, reg, TWO, file, 0));
            let seen = differs(va, TWO, f);
            let good = [wrote, kept, filled, read, seen] == [-1; 5];
            self.holds[reg as usize - 1] = f;
            ok &= good;
            yarm_user_rt::user_log!(
                "VS2_ROUND label={} reg={} wrote={} file={} read={} seen={} ok={}",
                label,
                reg,
                wrote,
                kept,
                read,
                seen,
                good as u8
            );
        }
        ok
    }

    /// Fork refused, and nothing of a child left: used by L5, L7 and the overlapping forks.
    fn refused(&mut self, why: &str) -> bool {
        let r = self.fork_child(why);
        self.none_was_made(r)
    }
    fn none_was_made(&self, r: Option<u64>) -> bool {
        if let Some(tid) = r {
            // A child that must not exist: let it finish so that later cases still mean something.
            let _ = hear(self.up, BORN);
            self.dismiss();
            self.reaped(tid);
        }
        r.is_none()
    }

    fn succeeds(&mut self, why: &str) -> bool {
        let Some(tid) = self.born(why) else {
            return false;
        };
        self.dismiss();
        self.reaped(tid)
    }
}

/// `storage_transport_witness.rs`: PM reaps an exited child of init's (NR 31).
fn reap(pm_send: u64, pm_recv: u64, tid: u64) -> u64 {
    use crate::control_plane::process_manager::service::ST1_WITNESS_OP_REAP_EXITED_CHILD as OP;
    let Ok(msg) = Message::with_header(0, OP, 0, None, &tid.to_le_bytes()) else {
        return u64::MAX;
    };
    // SAFETY: init's PM SEND capability and reply endpoint.
    if unsafe { sys::ipc_call(pm_send, pm_recv, &msg) }.is_err() {
        return u64::MAX;
    }
    // SAFETY: as above.
    match unsafe { sys::ipc_recv_v2(pm_recv) } {
        Ok(Some(r)) if r.message.as_slice().len() == 8 => {
            u64::from_le_bytes(r.message.as_slice().try_into().unwrap_or([0xff; 8]))
        }
        _ => u64::MAX,
    }
}

/// L1, L4: both directions, exactly, with the child alive; the child's names lead nowhere; the
/// ordinary pages on either side are still copy-on-write.
fn l1_l4(w: &mut W) {
    fill(X1, TWO, 0x11);
    fill(X2, TWO, 0x12);
    let Some(tid) = w.born("L1") else {
        w.case("L1", false);
        w.case("L4", false);
        return;
    };
    // What was there before the fork is still there, on the frames B sees.
    let before = [
        w.c.at(0, req(OP_WRITE, R1, TWO, F1, 0x11)),
        w.c.at(0, req(OP_WRITE, R2, TWO, F2, 0x12)),
    ];
    let rounds = w.round("child_alive");
    // Ordinary memory: P's writes stay P's, and the child keeps what it was given.
    fill(O1, PAGE, 0x0B);
    fill(O2, PAGE, 0x0C);
    let look = w.order(LOOK).unwrap_or([-9; WORDS]);
    let ordinary = [differs(O1, PAGE, 0x0B), differs(O2, PAGE, 0x0C)];
    let holes = look[0] == ALL_GONE as i64;
    yarm_user_rt::user_log!(
        "VS2_L1 child={} before={}/{} rounds={} holes={:x} child_o1={} child_o2={} parent_o1={} parent_o2={}",
        tid,
        before[0],
        before[1],
        rounds as u8,
        look[0],
        look[1],
        look[2],
        ordinary[0],
        ordinary[1]
    );
    view(1, 1);
    view(1, tid);
    w.case(
        "L1",
        before == [-1; 2]
            && rounds
            && holes
            && look[1] == -1
            && look[2] == -1
            && ordinary == [-1; 2],
    );

    let n = w.order_with(NAMES, w.holds).unwrap_or([-9; WORDS]);
    yarm_user_rt::user_log!(
        "VS2_L4 child={} names_excluded={} names_lost={} sendable={} excluded={} ordinary={} other={} lost={} given_back={}",
        tid,
        n[0],
        n[1],
        n[2],
        n[3],
        n[4],
        n[5],
        n[6],
        n[7]
    );
    view(4, tid);
    // Both ordinary objects come back, which is what shows the search would have found others.
    w.case(
        "L4",
        n[..2] == [0, 0] && n[2] == n[4] + n[5] && [n[3], n[4], n[6]] == [0, 2, 0] && n[7] == n[2],
    );
    fill(O1, PAGE, ORD);
    fill(O2, PAGE, ORD + 1);
    w.dismiss();
    w.reaped(tid);
}

/// L2, L3: a READ and a WRITE accepted before the fork and carried out after it. The child
/// meanwhile puts its own memory at the same addresses and writes to it.
fn l2_l3(w: &mut W) {
    w.gate(false);
    fill(X2, TWO, 0x31);
    fill(X1, TWO, 0x21);
    let seeded = w.c.at(0, req(OP_FILL, 0, TWO, F1, 0x22));
    let held = |op, reg, file, seed| Req {
        flags: HELD,
        ..req(op, reg, TWO, file, seed)
    };
    let r_id = w.c.submit(1, held(OP_READ, R1, F1, 0));
    let w_id = w.c.submit(2, held(OP_WRITE, R2, F3, 0x31));
    let accepted = w.c.accepted(1) && w.c.accepted(2);
    let Some(tid) = w.born("L2") else {
        w.gate(true);
        w.case("L2", false);
        w.case("L3", false);
        return;
    };
    let early = differs(X1, TWO, 0x21);
    let over = w.order(OVERLAY).unwrap_or([-9; WORDS]);
    let held_still = w.c.still_held(1) && w.c.still_held(2);
    view(2, tid);
    let opened = now();
    w.gate(true);
    let (r, x) = (w.c.finish(1), w.c.finish(2));
    let seen = differs(X1, TWO, 0x22);
    let file = w.c.at(0, req(OP_CHECK, 0, TWO, F3, 0x31));
    let kept = differs(X2, TWO, 0x31);
    let wrote = x.as_ref().map_or(-2, |o| position(o.result));
    let after = |o: &Option<Outcome>| {
        o.as_ref()
            .is_some_and(|o| o.accepted < opened && opened <= o.completed)
    };
    let order = accepted && held_still && after(&r) && after(&x);
    // The child's own memory at those addresses is unchanged by either completion.
    let look = w.order(LOOK).unwrap_or([-9; WORDS]);
    yarm_user_rt::user_log!(
        "VS2_L2 child={} id={} held_across={} before_gate={} seen={} seeded={}",
        tid,
        r_id,
        order as u8,
        early,
        seen,
        seeded
    );
    yarm_user_rt::user_log!(
        "VS2_L3 child={} id={} held_across={} overlay={}/{}/{}/{} wrote={} file={} buffer={} look={:x}",
        tid,
        w_id,
        order as u8,
        over[0],
        over[1],
        over[2],
        over[3],
        wrote,
        file,
        kept,
        look[0]
    );
    let overlay = over[..4] == [1, 1, -1, -1];
    w.case("L2", order && early == -1 && seen == -1);
    w.case(
        "L3",
        order && overlay && wrote == -1 && file == -1 && kept == -1,
    );
    w.dismiss();
    w.reaped(tid);
}

fn queue_region(w: &W, cap: u64) -> bool {
    // SAFETY: P's own endpoint and object.
    unsafe { sys::send_shared_region_large(w.own, cap, 0, PAGE) }.is_ok()
}

/// Take one region off P's own endpoint: the position at which it is not `seed`'s, and whether
/// the endpoint is then empty.
fn drain(w: &W, seed: u32) -> (i64, bool) {
    // SAFETY: DRAIN is unmapped in P between uses.
    let got = unsafe { sys::recv_shared_region_probe(w.own, DRAIN, PAGE, false) };
    let seen = match got {
        Ok(Some(ProbedMessage::Region { cap, .. })) => {
            let at = differs(DRAIN, PAGE, seed);
            // SAFETY: a region P received.
            if unsafe { sys::release_shared_region_mapping(cap) }.is_ok() {
                at
            } else {
                -3
            }
        }
        _ => -2,
    };
    // SAFETY: as above.
    let next = unsafe { sys::recv_shared_region_probe(w.own, DRAIN, PAGE, false) };
    (seen, matches!(next, Ok(None)))
}

/// L5: a transfer the child could take stops the fork, and only such a transfer.
fn l5(w: &mut W) {
    let x4 = object(X4, 1, true);
    fill(X4, PAGE, 0x51);
    ledger(50);

    // A region queued on an endpoint P receives from.
    let queued = queue_region(w, x4);
    let before = sys::fork_epoch();
    // SAFETY: refused, or the child exits below.
    let raw = unsafe { sys::fork_raw() };
    if sys::decode_fork_return(raw.ret0, raw.err) == Some(0) {
        exit_now();
    }
    yarm_user_rt::user_log!(
        "VS2_FORK_RAW ret0={} ret1={} ret2={} err={} epoch={}",
        raw.ret0,
        raw.ret1,
        raw.ret2,
        raw.err,
        sys::fork_epoch() - before
    );
    let code = if raw.err != 0 { raw.err } else { raw.ret0 };
    let region_refused = w.refused("L5_region") && code == 7;
    ledger(51);
    view(5, 1);
    let still = w.round("fork_refused") && differs(X4, PAGE, 0x51) == -1;
    let (seen, empty) = drain(w, 0x51);
    let retried = w.succeeds("L5_region_drained");
    yarm_user_rt::user_log!(
        "VS2_L5_REGION queued={} code={} refused={} parent_exact={} drained={} then_empty={} retried={}",
        queued as u8,
        code,
        region_refused as u8,
        still as u8,
        seen,
        empty as u8,
        retried as u8
    );
    let region = queued && region_refused && still && seen == -1 && empty && retried;

    // The same authority, as a capability on an ordinary message: no region, no descriptor.
    let sent = Message::with_header(0, 0x5620, Message::FLAG_CAP_TRANSFER, Some(x4), b"vs2")
        // SAFETY: P's own endpoint and capability.
        .is_ok_and(|m| unsafe { sys::ipc_send(w.own, &m) }.is_ok());
    ledger(52);
    let cap_refused = w.refused("L5_capability");
    // SAFETY: P's own endpoint.
    let got = unsafe { sys::ipc_recv_v2_timeout_quiet(w.own, 200) };
    let copy = match got {
        Ok(Some(r)) => r.transferred_cap.unwrap_or(0),
        _ => 0,
    };
    // SAFETY: as above.
    let empty = matches!(
        unsafe { sys::ipc_recv_v2_timeout_quiet(w.own, 0) },
        Ok(None)
    );
    // The capability that arrived is the object: send it as a region and read it.
    let usable = copy != 0 && queue_region(w, copy);
    let (seen, _) = drain(w, 0x51);
    let dropped = sys::cap_relinquish(copy).is_ok();
    let retried = w.succeeds("L5_capability_drained");
    yarm_user_rt::user_log!(
        "VS2_L5_CAPABILITY sent={} refused={} arrived={} then_empty={} usable={} seen={} dropped={} retried={}",
        sent as u8,
        cap_refused as u8,
        (copy != 0) as u8,
        empty as u8,
        usable as u8,
        seen,
        dropped as u8,
        retried as u8
    );
    let capability =
        sent && cap_refused && copy != 0 && empty && usable && seen == -1 && dropped && retried;

    // Transfers that give the child nothing excluded: an ordinary region on the same endpoint, and
    // the excluded one on an endpoint P can only send to.
    let o1 = O1_CAP.load(SeqCst);
    let ordinary_queued = queue_region(w, o1);
    let ordinary = w.succeeds("L5_ordinary_pending");
    let (ordinary_seen, ordinary_empty) = drain(w, ORD);
    let r = ring(RING);
    r.paused.store(1, SeqCst);
    r.known[4].store(0, SeqCst);
    w.c.send_region(X4, x4, PAGE, 2, 0, 4);
    r.sent.fetch_add(1, SeqCst);
    ledger(53);
    let elsewhere = w.succeeds("L5_send_only_pending");
    let untaken = r.known[4].load(SeqCst) == 0;
    r.paused.store(0, SeqCst);
    let taken = until(|| r.known[4].load(SeqCst) == 1) && w.c.unregister(0, 4);
    yarm_user_rt::user_log!(
        "VS2_L5_UNRELATED ordinary_queued={} forked={} seen={} then_empty={} send_only_forked={} pending_throughout={} delivered={}",
        ordinary_queued as u8,
        ordinary as u8,
        ordinary_seen,
        ordinary_empty as u8,
        elsewhere as u8,
        untaken as u8,
        taken as u8
    );
    let unrelated = ordinary_queued
        && ordinary
        && ordinary_seen == -1
        && ordinary_empty
        && elsewhere
        && untaken
        && taken;
    let released = release(x4, X4, 1);
    ledger(54);
    w.case("L5", region && capability && unrelated && released);
}

/// L6: S registers, submits and releases on CPU 1 while P forks on CPU 0, each fork held at one
/// of three points until S has done a whole cycle inside it.
fn l6(w: &mut W) {
    const FORKS: u64 = 6;
    S_RUN.store(1, SeqCst);
    let _ = sys::futex_wake(S_RUN.as_ptr(), 1, FutexScope::Private);
    let running = until(|| S_CYCLES.load(SeqCst) >= 2);
    let mut good = 0;
    for n in 0..FORKS {
        let before = S_CYCLES.load(SeqCst);
        command(4, 0, 1 + n % 3);
        // SAFETY: the child reports and exits without using S or any lock.
        let r = unsafe { sys::fork() };
        if r == Some(0) {
            let up = child_cap(w.f.up, w.f.g0);
            let sib: [usize; S_SLOTS] = core::array::from_fn(|k| SIB + k * 2 * PAGE);
            tell(
                up,
                BORN,
                &[
                    probes(&EXCLUDED_PAGES) as i64,
                    probes(&sib) as i64,
                    differs(O1, PAGE, ORD),
                    0,
                    0,
                    0,
                    0,
                    0,
                ],
            );
            exit_now();
        }
        let after = S_CYCLES.load(SeqCst);
        let b = hear(w.up, BORN).unwrap_or([-9; WORDS]);
        let tid = r.unwrap_or(0);
        view(6, 1);
        let gone = tid != 0 && w.reaped(tid);
        let ok = gone && b[..3] == [ALL_GONE as i64, 0xFFFF, -1] && after > before;
        good += ok as u64;
        yarm_user_rt::user_log!(
            "VS2_L6_FORK n={} child={} cycles={}..{} holes={:x} sibling_holes={:x} ordinary={} ok={}",
            n,
            tid,
            before,
            after,
            b[0],
            b[1],
            b[2],
            ok as u8
        );
    }
    S_RUN.store(0, SeqCst);
    let idle = until(|| S_IDLE.load(SeqCst) == 1);
    let bad = S_BAD.load(SeqCst);
    let rounds = w.round("after_overlap");
    yarm_user_rt::user_log!(
        "VS2_L6 running={} forks={} good={} cycles={} bad={} idle={} rounds={}",
        running as u8,
        FORKS,
        good,
        S_CYCLES.load(SeqCst),
        bad,
        idle as u8,
        rounds as u8
    );
    w.case("L6", running && good == FORKS && bad == 0 && idle && rounds);
}

/// VM-COPYOUT1: NR 18 answers on its first call into pages a fork has made copy-on-write. Alone, by
/// P, into one shared page and then across a private and a shared one; and by S on CPU 1 across two
/// pages while P's fork is held on CPU 0: before the clone, which then takes the whole answer
/// along, and after it but before any CPU was told, when the child keeps what was there. Each child
/// then writes an answer of its own into a page it has only read.
fn clock(w: &mut W) {
    let objects = [object(CLK, 1, false), object(CLK + PAGE, 1, false)];
    watch_clock(CLK);
    let mut good = 0;
    for (n, (label, phase)) in [("alone", 0u64), ("first", 1), ("during", 4)]
        .into_iter()
        .enumerate()
    {
        let seed = 0xC0 + n as u32;
        fill(CLK, TWO, seed);
        let mut ready = true;
        if phase != 0 {
            S_CLOCK.store(CLOCK_ASKED, SeqCst);
            S_RUN.store(1, SeqCst);
            let _ = sys::futex_wake(S_RUN.as_ptr(), 1, FutexScope::Private);
            ready = until(|| S_CLOCK.load(SeqCst) == CLOCK_READY);
            // Held there until a clock call on another CPU has ended.
            command(4, 0, 0x10 | phase);
        }
        let Some(tid) = w.born(["CLOCK_alone", "CLOCK_first", "CLOCK_during"][n]) else {
            continue;
        };
        let was = filled_at(CLK_EDGE, seed);
        let mut own = [0; 2];
        let mine = if phase == 0 {
            own = clock_call("one", CLK_ONE);
            clock_call("mixed", CLK_EDGE)
        } else {
            ready &=
                until(|| S_CLOCK.load(SeqCst) == CLOCK_DONE) && until(|| S_IDLE.load(SeqCst) == 1);
            [0, 1].map(|i| S_CLOCK_GOT[i].load(SeqCst))
        };
        let answers = if phase == 0 {
            &[CLK_ONE, CLK_EDGE][..]
        } else {
            &[CLK_EDGE][..]
        };
        let a = w
            .order_with(CLOCK, [seed, 0])
            .unwrap_or([-9; WORDS])
            .map(|w| w as u64);
        // The child has written by now, and none of it is here.
        let kept = clk_differs(seed, answers);
        let still = words_at(CLK_EDGE) == mine && (phase != 0 || words_at(CLK_ONE) == own);
        // The whole of it or the whole of the other, never a part.
        let view = match [a[1], a[2]] {
            v if v == was => "before",
            v if v == mine => "answer",
            _ => "torn",
        };
        let child_ok = a[0] as i64 == -1 && a[3] as i64 == -1 && a[1..3] == a[4..6];
        w.dismiss();
        let gone = w.reaped(tid);
        let ok = ready
            && kept == -1
            && still
            && child_ok
            && gone
            && mine != was
            && view == if phase == 1 { "answer" } else { "before" };
        good += ok as u32;
        yarm_user_rt::user_log!(
            "VS2_CLOCK_CASE label={} child={} ready={} kept={} still={} view={} child_kept={}/{} reaped={} ok={}",
            label,
            tid,
            ready as u8,
            kept,
            still as u8,
            view,
            a[0] as i64,
            a[3] as i64,
            gone as u8,
            ok as u8
        );
    }
    watch_clock(0);
    let released = release(objects[0], CLK, 1) & release(objects[1], CLK + PAGE, 1);
    yarm_user_rt::user_log!("VS2_CLOCK_END good={} released={}", good, released as u8);
    w.case("CLOCK", good == 3 && released);
}

/// VM-COW-ORDER1: stores through the fault route, and forks of one process that overlap.
///
/// * `store` — S stores to a shared page while P's fork is held after it protected the pages and
///   before it told any CPU. The store takes a private copy; the child keeps the old page.
/// * `early`, `late` — while P's fork is held at that point, or after every CPU was told, S forks
///   too, and its child lives. P's fork then fails: as if a CPU had not answered, or at the child's
///   enqueue. P stores to both pages, and S's child must not see it.
/// * `race` — with three CPUs: P's fork is held as in `store`; S's store faults and its copy is
///   kept in hand; T, which has written the page before, stores to it. Neither store may be lost.
fn order(w: &mut W, third: bool) {
    let objects = [object(CLK, 1, false), object(CLK + PAGE, 1, false)];
    command(18, 0, CLK as u64);
    let cases = [
        ("store", JOB_STORE, 4, 0),
        ("early", JOB_FORK, 4, 1),
        ("late", JOB_FORK, 2, 3),
        ("race", JOB_RACE, 4, 0),
    ];
    let cases = &cases[..if third { 4 } else { 3 }];
    let mut good = 0;
    for (n, &(label, job, phase, fault)) in cases.iter().enumerate() {
        let seed = 0xD0 + n as u32;
        fill(CLK, TWO, seed);
        let mut ready = true;
        if job == JOB_RACE {
            T_WARM.store(0, SeqCst);
            JOB[T].store(job, SeqCst);
            let _ = sys::futex_wake(JOB[T].as_ptr(), 1, FutexScope::Private);
            ready = until(|| T_WARM.load(SeqCst) == 1);
        }
        JOB_OK[S].store(0, SeqCst);
        JOB[S].store(job, SeqCst);
        S_RUN.store(1, SeqCst);
        let _ = sys::futex_wake(S_RUN.as_ptr(), 1, FutexScope::Private);
        command(4, 0, 0x20 | phase);
        if fault != 0 {
            command(5, 0, fault);
        }
        let done = || {
            until(|| JOB[S].load(SeqCst) == JOB_NONE)
                && until(|| S_IDLE.load(SeqCst) == 1)
                && JOB_OK[S].load(SeqCst) == 1
        };
        let mut mine: [(usize, u64); 4] = [(BY_P, 0x1111), (BY_P + PAGE, 0x2222), (0, 0), (0, 0)];
        let (refused, tid) = if job == JOB_FORK {
            let refused = w.refused(["", "ORDER_early", "ORDER_late"][n]);
            ready &= done();
            let tid = S_CHILD.load(SeqCst);
            let why = ["", "ORDER_early_kept", "ORDER_late_kept"][n];
            if tid != 0 {
                w.first_report(why, tid);
            }
            (refused, tid)
        } else {
            let tid = w.born(if job == JOB_RACE {
                "ORDER_race"
            } else {
                "ORDER_store"
            });
            ready &= done();
            if job == JOB_RACE {
                ready &= JOB_OK[T].load(SeqCst) == 1;
                mine[2] = (BY_S, 0x5A5A);
                mine[3] = (BY_T, 0x7E7E);
            } else {
                mine[2] = (BY_S + PAGE, 0x5A5A);
            }
            (true, tid.unwrap_or(0))
        };
        command(13, 3, 0);
        let stored = store_word(mine[0].0, mine[0].1) & store_word(mine[1].0, mine[1].1);
        command(13, 4, 0);
        let a = if tid == 0 {
            [-9; WORDS]
        } else {
            w.order_with(PAGES, [seed, 0]).unwrap_or([-9; WORDS])
        };
        // Every word this process stored, and nothing else, whoever stored it.
        let lost = mine
            .iter()
            .filter(|(at, _)| *at != 0)
            // SAFETY: both pages are mapped.
            .find(|(at, v)| unsafe { core::ptr::read_volatile(*at as *const u64) } != *v)
            .map_or(-1, |(at, _)| (at - CLK) as i64);
        let kept = clk_differs(seed, &mine.map(|(at, _)| at));
        let gone = tid != 0 && {
            w.dismiss();
            w.reaped(tid)
        };
        let ok =
            ready && refused && stored && lost == -1 && kept == -1 && a[..3] == [-1, 1, -1] && gone;
        good += ok as usize;
        yarm_user_rt::user_log!(
            "VS2_ORDER_CASE label={} child={} ready={} refused={} lost={} kept={} child_saw={} child_kept={} reaped={} ok={}",
            label,
            tid,
            ready as u8,
            refused as u8,
            lost,
            kept,
            a[0],
            a[2],
            gone as u8,
            ok as u8
        );
    }
    command(18, 0, 0);
    let released = release(objects[0], CLK, 1) & release(objects[1], CLK + PAGE, 1);
    yarm_user_rt::user_log!(
        "VS2_ORDER_END cases={} good={} released={}",
        cases.len(),
        good,
        released as u8
    );
    w.case("ORDER", good == cases.len() && released);
}

/// VM-COPYOUT2: NR 2 and NR 5 deliver on their first call into pages a fork has made copy-on-write,
/// here with the metadata in one page and the payload across both. Two messages wait. The first is
/// for init, which receives it after the fork, or for S, which receives it on CPU 1 while the fork
/// is held on CPU 0: before the clone, which then takes all of the output along, or after it but
/// before any CPU was told, when the child has none. The child receives the second, into pages it
/// has only read. Then none is left.
fn receive(w: &mut W) {
    let objects = [object(CLK, 1, false), object(CLK + PAGE, 1, false)];
    watch_clock(CLK);
    let mut good = 0;
    for (n, row) in RECV_ROWS.iter().enumerate() {
        let seed = 0xE0 + n as u32;
        fill(CLK, TWO, seed);
        let grant = row.grant.then(|| O1_CAP.load(SeqCst));
        let mut ready = send_numbered(w.own, seed, 1, grant) & send_numbered(w.own, seed, 2, None);
        if row.phase != 0 {
            for (slot, v) in S_RECEIVE.iter().zip([w.own, u64::from(seed), n as u64]) {
                slot.store(v, SeqCst);
            }
            S_WARM.store(0, SeqCst);
            JOB_OK[S].store(0, SeqCst);
            JOB[S].store(JOB_RECEIVE, SeqCst);
            S_RUN.store(1, SeqCst);
            let _ = sys::futex_wake(S_RUN.as_ptr(), 1, FutexScope::Private);
            ready &= until(|| S_WARM.load(SeqCst) == 1);
            command(4, 0, 0x40 | row.phase);
        }
        let Some(tid) = w.born(row.why) else {
            continue;
        };
        let mine = if row.phase == 0 {
            receive_call("init", w.own, row, seed, 1)
        } else {
            until(|| JOB[S].load(SeqCst) == JOB_NONE)
                && until(|| S_IDLE.load(SeqCst) == 1)
                && JOB_OK[S].load(SeqCst) == 1
        };
        // The capability that came is this process's, and names the object.
        let cap = metadata(seed).map_or(0, |m| m[2]);
        let granted = !row.grant || cap != 0 && sys::cap_relinquish(cap).is_ok();
        let a = w
            .order_with(RECEIVE, [seed, n as u32])
            .unwrap_or([-9; WORDS]);
        let view = match (a[0], a[1], a[2] as u64) {
            (0, 0, _) => "before",
            (1, 1, c) if c == cap => "message",
            _ => "torn",
        };
        // The child has received by now, and none of that is here.
        let still = payload_is(seed, row) == 1
            && metadata(seed).is_some() == row.shape.2
            && metadata(seed).map_or(0, |m| m[2]) == cap
            && around_differs(seed) == -1;
        // SAFETY: P's own endpoint.
        let left = unsafe { sys::ipc_recv_v2_timeout_quiet(w.own, 0) };
        let empty = matches!(left, Ok(None));
        w.dismiss();
        let gone = w.reaped(tid);
        let ok = ready
            && mine
            && granted
            && view == if row.phase == 1 { "message" } else { "before" }
            && a[3] == -1
            && a[4] == 1
            && still
            && empty
            && gone;
        good += ok as usize;
        yarm_user_rt::user_log!(
            "VS2_RECV_CASE label={} child={} ready={} mine={} granted={} view={} child_around={} child_ok={} still={} empty={} reaped={} ok={}",
            row.label,
            tid,
            ready as u8,
            mine as u8,
            granted as u8,
            view,
            a[3],
            a[4],
            still as u8,
            empty as u8,
            gone as u8,
            ok as u8
        );
    }
    watch_clock(0);
    let released = release(objects[0], CLK, 1) & release(objects[1], CLK + PAGE, 1);
    yarm_user_rt::user_log!("VS2_RECV_END good={} released={}", good, released as u8);
    w.case("RECV", good == RECV_ROWS.len() && released);
}

/// VM-COPYOUT3: a message for a thread that sleeps in NR 2 or NR 5, into two pages that a fork has
/// made copy-on-write while it slept: metadata in one, the payload across both. S sleeps on CPU 1
/// and init forks and sends on CPU 0, or its child sends, from another process; in the last row
/// init sleeps, for the answer to its call, and S forks and replies. The first row has no fork.
/// The kernel half says that the receiver slept, before the fork and after it, and who delivered.
/// Each receive is made once and returns once; the form that cannot be delivered to is told to
/// receive again. So is the receiver of the last row: its process has no slot for the capability
/// that comes with the message, until init makes room. The child has both pages as they were at the fork.
fn park(w: &mut W) {
    let objects = [object(CLK, 1, false), object(CLK + PAGE, 1, false)];
    yarm_user_rt::user_log!("VS2_PARK_BEGIN rows={}", PARK_ROWS.len());
    let mut good = 0;
    for (n, row) in PARK_ROWS.iter().enumerate() {
        let seed = 0xF0 + n as u32;
        fill(CLK, TWO, seed);
        for (slot, v) in S_RECEIVE.iter().zip([w.own, u64::from(seed), n as u64]) {
            slot.store(v, SeqCst);
        }
        S_WARM.store(0, SeqCst);
        S_TOLD.store(0, SeqCst);
        S_ROOM.store(!row.full as u32, SeqCst);
        JOB_OK[S].store(0, SeqCst);
        JOB[S].store(JOB_SLEEP, SeqCst);
        S_RUN.store(1, SeqCst);
        let _ = sys::futex_wake(S_RUN.as_ptr(), 1, FutexScope::Private);
        let done = || {
            until(|| JOB[S].load(SeqCst) == JOB_NONE)
                && until(|| S_IDLE.load(SeqCst) == 1)
                && JOB_OK[S].load(SeqCst) == 1
        };
        let (ready, sent, child);
        let mut mine = true;
        if row.by == By::Reply {
            warm_pages();
            watch_my_sleep();
            // S has taken the request before this thread receives at the same endpoint.
            sent = call_numbered(w.own, seed) && until(|| S_WARM.load(SeqCst) == 1);
            mine = sleep_in("init", w.own, row, seed, 1) == 1;
            // Its later receives are the witness's own talk.
            command(19, 0, 0);
            ready = done();
            child = S_CHILD.load(SeqCst);
            if child != 0 {
                w.first_report("PARK_reply", child);
            }
        } else {
            let slept = until(|| S_WARM.load(SeqCst) == 1) && until(|| is_asleep(1));
            child = row.why.and_then(|why| w.born(why)).unwrap_or(0);
            let mut filler = [0; 96];
            let (slots, fillers) = if row.full {
                fill_the_space(&mut filler)
            } else {
                (0, 0)
            };
            let still = is_asleep(2);
            sent = match row.by {
                By::Child => w.order_with(SEND, [seed, 0]).is_some_and(|a| a[0] == 1),
                By::Call => call_numbered(w.own, seed),
                _ => {
                    let grant = row.grant.then(|| O1_CAP.load(SeqCst));
                    send_numbered(w.own, seed, 1, grant)
                }
            };
            if row.by == By::Call {
                // S's answer to it.
                mine = poll(w.own).is_some_and(|m| {
                    m.message.as_slice() == body(seed, ANSWER_NO) && m.reply_cap.is_none()
                });
            }
            let mut room = true;
            if row.full {
                // S is told while there is no slot, and receives again once there is.
                let told = until(|| S_TOLD.load(SeqCst) == 1);
                room = free_the_space(&filler[..fillers]);
                yarm_user_rt::user_log!(
                    "VS2_PARK_FULL label={} slots={} fillers={} told={} room={}",
                    row.label,
                    slots,
                    fillers,
                    told as u8,
                    room as u8
                );
                room &= told && fillers < filler.len();
                S_ROOM.store(1, SeqCst);
            }
            ready = slept && still && done() && room;
        }
        // The capability that came is this process's, and names the object.
        let granted = !row.grant
            || metadata(seed).is_some_and(|m| m[2] != 0 && sys::cap_relinquish(m[2]).is_ok());
        let there = around_differs(seed);
        let kept = if child == 0 {
            -1
        } else {
            w.order_with(UNCHANGED, [seed, 0]).map_or(-9, |a| a[0])
        };
        // SAFETY: P's own endpoint.
        let left = unsafe { sys::ipc_recv_v2_timeout_quiet(w.own, 0) };
        let empty = matches!(left, Ok(None));
        let gone = child == 0 || {
            w.dismiss();
            w.reaped(child)
        };
        let ok = ready
            && sent
            && mine
            && granted
            && there == -1
            && kept == -1
            && empty
            && gone
            && (child != 0) == row.why.is_some();
        good += ok as usize;
        yarm_user_rt::user_log!(
            "VS2_PARK_CASE label={} child={} ready={} sent={} mine={} granted={} around={} child_kept={} empty={} reaped={} ok={}",
            row.label,
            child,
            ready as u8,
            sent as u8,
            mine as u8,
            granted as u8,
            there,
            kept,
            empty as u8,
            gone as u8,
            ok as u8
        );
    }
    command(19, 0, 0);
    let released = release(objects[0], CLK, 1) & release(objects[1], CLK + PAGE, 1);
    yarm_user_rt::user_log!("VS2_PARK_END good={} released={}", good, released as u8);
    w.case("PARK", good == PARK_ROWS.len() && released);
}

/// L7: three forks that fail at three steps, with a READ accepted before the first and carried out
/// after the last.
fn l7(w: &mut W) {
    w.gate(false);
    fill(X2, TWO, 0x71);
    let seeded = w.c.at(0, req(OP_FILL, 0, TWO, F3, 0x72));
    let id = w.c.submit(
        1,
        Req {
            flags: HELD,
            ..req(OP_READ, R2, TWO, F3, 0)
        },
    );
    let accepted = w.c.accepted(1);
    ledger(70);
    let mut ok = seeded == -1 && accepted;
    for (n, step) in ["shootdown", "reservation", "enqueue"]
        .into_iter()
        .enumerate()
    {
        command(5, 0, 1 + n as u64);
        let refused = w.refused(step);
        // The ordinary page is written after the failure: it is still P's, whatever the clone did.
        let s = w.seeds();
        fill(O1, PAGE, s);
        let ordinary = differs(O1, PAGE, s);
        fill(X1, TWO, s);
        let wrote = w.c.at(0, req(OP_WRITE, R1, TWO, F1, s));
        let file = w.c.at(0, req(OP_CHECK, 0, TWO, F1, s));
        let quiet = differs(X2, TWO, 0x71);
        let held = w.c.still_held(1);
        view(7, 1);
        ledger(71 + n as u64);
        let good = refused && [ordinary, wrote, file, quiet] == [-1; 4] && held;
        ok &= good;
        yarm_user_rt::user_log!(
            "VS2_L7_FAIL step={} refused={} ordinary={} wrote={} file={} quiet={} held={} ok={}",
            step,
            refused as u8,
            ordinary,
            wrote,
            file,
            quiet,
            held as u8,
            good as u8
        );
    }
    fill(O1, PAGE, ORD);
    w.gate(true);
    let done = w.c.finish(1).is_some();
    let seen = differs(X2, TWO, 0x72);
    let after = w.succeeds("L7_after");
    yarm_user_rt::user_log!(
        "VS2_L7 id={} completed={} seen={} then_forks={}",
        id,
        done as u8,
        seen,
        after as u8
    );
    w.case("L7", ok && done && seen == -1 && after);
}

/// Q: a client process of its own, which forks G and exits while B holds its READ.
fn q(f: &Family, seed: u32) -> ! {
    let up = child_cap(f.up, f.g0);
    let down = child_cap(f.down, f.g0);
    let c = Client {
        ring: Q_RING,
        base: 0,
        send: child_cap(f.b_send, f.g0),
    };
    let (qr, qb) = (object(Q_RING, 1, true), object(Q_BUF, 2, true));
    c.send_region(Q_RING, qr, PAGE, 1, 1, 0);
    let known = until(|| ring(Q_RING).known[0].load(SeqCst) == 1);
    c.send_region(Q_BUF, qb, TWO, 2, 1, 1);
    let known = known && until(|| ring(Q_RING).known[1].load(SeqCst) == 1);
    fill(Q_BUF, TWO, seed);
    c.submit(
        0,
        Req {
            flags: HELD,
            ..req(OP_READ, 1, TWO, F3, 0)
        },
    );
    let accepted = c.accepted(0);
    // SAFETY: G runs only the code below.
    let g = unsafe { sys::fork() };
    if g == Some(0) {
        let holes = probes(&[Q_RING, Q_BUF, Q_BUF + PAGE]);
        tell(up, BORN, &[holes as i64, 0, 0, 0, 0, 0, 0, 0]);
        let _ = hear(down, ORDER);
        exit_now();
    }
    tell(
        up,
        Q_BORN,
        &[
            known as i64,
            accepted as i64,
            g.map_or(-1, |g| g as i64),
            differs(Q_BUF, TWO, seed),
            c.still_held(0) as i64,
            0,
            0,
            0,
        ],
    );
    trace_my_teardown();
    exit_now();
}

/// `hear`, for two messages that may arrive in either order.
fn hear_both(from: u64) -> (Option<Words>, Option<Words>) {
    let (mut born, mut q_born) = (None, None);
    until(|| {
        // SAFETY: P's RECEIVE capability.
        if let Ok(Some(r)) = unsafe { sys::ipc_recv_v2_timeout_quiet(from, 20) } {
            match heard(&r.message) {
                Some((BORN, w)) => born = Some(w),
                Some((Q_BORN, w)) => q_born = Some(w),
                _ => yarm_user_rt::user_log!("VS2_UNEXPECTED want=born"),
            }
        }
        born.is_some() && q_born.is_some()
    });
    (born, q_born)
}

/// L8, second half: a child exits with a request of P's in flight.
fn l8_child(w: &mut W) -> bool {
    w.gate(false);
    fill(X2, TWO, 0x81);
    w.c.at(0, req(OP_FILL, 0, TWO, F3, 0x82));
    w.c.submit(
        1,
        Req {
            flags: HELD,
            ..req(OP_READ, R2, TWO, F3, 0)
        },
    );
    let accepted = w.c.accepted(1);
    let exited = w.succeeds("L8_child");
    let quiet = differs(X2, TWO, 0x81);
    let held = w.c.still_held(1);
    w.gate(true);
    let done = w.c.finish(1).is_some();
    let seen = differs(X2, TWO, 0x82);
    yarm_user_rt::user_log!(
        "VS2_L8_CHILD accepted={} exited={} held={} quiet={} completed={} seen={}",
        accepted as u8,
        exited as u8,
        held as u8,
        quiet,
        done as u8,
        seen
    );
    accepted && exited && held && quiet == -1 && done && seen == -1
}

/// L8, first half: a client exits with its own request in flight. Its memory is nobody else's
/// until B gives it back, and then it is.
///
/// VM-REAP1: this runs late, when P's own copy-on-write has left it, and so Q, many objects. Q's own
/// two come after all of those in its slots, and a teardown that loses any reference loses theirs.
fn l8_parent(w: &mut W) -> bool {
    ledger(80);
    w.c.at(0, req(OP_FILL, 0, TWO, F3, 0x83));
    ring(RING).sent.fetch_add(2, SeqCst);
    // SAFETY: the child runs `q`.
    let r = unsafe { sys::fork() };
    if r == Some(0) {
        q(&w.f, 0x84);
    }
    let qt = r.unwrap_or(0);
    let (born, q_born) = hear_both(w.up);
    let (g, qb) = (born.unwrap_or([-9; WORDS]), q_born.unwrap_or([-9; WORDS]));
    let gone = qt != 0 && w.reaped(qt);
    ledger(81);
    // A new owner takes memory while B still holds the dead client's request.
    let n1 = object(NEW, 2, true);
    fill(NEW, TWO, 0x85);
    ledger(82);
    let late = w.c.at(0, req(OP_GATE_Q, 0, 0, 0, 0)) == 1;
    // B has carried the request out by the time it can take back what Q registered.
    let dropped =
        w.c.run(0, req(OP_DROP_Q, 0, 0, 0, 0))
            .map_or(0, |o| o.result);
    let n1_kept = differs(NEW, TWO, 0x85);
    ledger(83);
    // And now the frames may be reused; the new owner's bytes are its own, both ways.
    let n2 = object(NEW + 4 * PAGE, 2, true);
    let n3 = object(NEW + 8 * PAGE, 1, true);
    let mut reuse = true;
    for (va, cap, pages, reg) in [
        (NEW + 4 * PAGE, n2, 2usize, 5u32),
        (NEW + 8 * PAGE, n3, 1, 6),
    ] {
        let zero = (0..pages * PAGE)
            // SAFETY: P's new object.
            .all(|i| unsafe { core::ptr::read_volatile((va + i) as *const u8) } == 0);
        reuse &= zero && w.c.register(va, cap, pages * PAGE, reg);
        let s = w.seeds();
        fill(va, pages * PAGE, s);
        reuse &= w.c.at(0, req(OP_WRITE, reg, pages * PAGE, F3, s)) == -1;
        reuse &= w.c.at(0, req(OP_CHECK, 0, pages * PAGE, F3, s)) == -1;
        reuse &= w.c.unregister(0, reg) && differs(va, pages * PAGE, s) == -1;
    }
    ledger(84);
    let g_tid = qb[2].max(0) as u64;
    view(8, g_tid);
    w.dismiss();
    let g_gone = g_tid != 0 && w.reaped(g_tid);
    let released =
        release(n1, NEW, 2) & release(n2, NEW + 4 * PAGE, 2) & release(n3, NEW + 8 * PAGE, 1);
    ledger(85);
    yarm_user_rt::user_log!(
        "VS2_L8_PARENT q={} g={} known={} accepted={} q_buffer={} held_at_exit={} g_holes={:x} reaped={} gate={} dropped={:x} bystander={} reuse={} g_reaped={} released={}",
        qt,
        g_tid,
        qb[0],
        qb[1],
        qb[3],
        qb[4],
        g[0],
        gone as u8,
        late as u8,
        dropped,
        n1_kept,
        reuse as u8,
        g_gone as u8,
        released as u8
    );
    qb[0] == 1
        && qb[1] == 1
        && qb[3] == -1
        && qb[4] == 1
        && g[0] == 0xFFF
        && gone
        && late
        && dropped == 2
        && n1_kept == -1
        && reuse
        && g_gone
        && released
}

/// VM-REAP1. V makes 24 ordinary and 12 excluded objects of its own, on top of what it inherits
/// from P, takes a second capability to the first and the last of them, shares the last but one with
/// P, and exits. PM reaps it: its last thread takes the space down. P keeps using what it was given,
/// then gives it back, and what V had is free again.
fn teardown(w: &mut W, round: u64) {
    let seed = 0x300 + 0x40 * round as u32;
    let tags = 90 + 5 * round;
    ledger(tags);
    // SAFETY: the child runs `v`.
    let r = unsafe { sys::fork() };
    if r == Some(0) {
        v(&w.f, seed);
    }
    let tid = r.unwrap_or(0);
    let mut kept = 0;
    let arrived = tid != 0
        && until(|| {
            // SAFETY: KEPT is unmapped in P between rounds.
            match unsafe { sys::recv_shared_region_probe(w.up, KEPT, TWO, true) } {
                Ok(Some(ProbedMessage::Region { cap, .. })) => kept = cap,
                Ok(None) => return false,
                _ => yarm_user_rt::user_log!("VS2_UNEXPECTED want=region"),
            }
            true
        });
    let b = hear(w.up, V_BORN).unwrap_or([-9; WORDS]);
    let shared = V_OBJECTS as u32 - 2;
    let alive = differs(KEPT, TWO, seed + shared);
    ledger(tags + 1);
    w.dismiss();
    let gone = tid != 0 && w.reaped(tid);
    ledger(tags + 2);
    // P is the only holder now: V's bytes are still there, and P can replace them.
    let after = differs(KEPT, TWO, seed + shared);
    fill(KEPT, TWO, seed + 0x3F);
    let written = differs(KEPT, TWO, seed + 0x3F);
    // SAFETY: a region P received.
    let released = kept != 0 && unsafe { sys::release_shared_region_mapping(kept) }.is_ok();
    ledger(tags + 3);
    let ok = arrived
        && b[..4] == [V_ORDINARY as i64, V_EXCLUDED as i64, 2, -1]
        && alive == -1
        && gone
        && after == -1
        && written == -1
        && released;
    w.failed += !ok as u32;
    yarm_user_rt::user_log!(
        "VS2_TEARDOWN_ROUND round={} v={} ordinary={} excluded={} twice={} differs={} shared={} reaped={} after={} written={} released={} ok={}",
        round,
        tid,
        b[0],
        b[1],
        b[2],
        b[3],
        alive,
        gone as u8,
        after,
        written,
        released as u8,
        ok as u8
    );
}

/// V. Its report: ordinary and excluded objects made, second capabilities taken, and the first
/// position at which any of its memory, read through every mapping of it, is wrong.
fn v(f: &Family, seed: u32) -> ! {
    let up = child_cap(f.up, f.g0);
    let down = child_cap(f.down, f.g0);
    let own = child_cap(f.own, f.g0);
    let mut a: Words = [0, 0, 0, -1, 0, 0, 0, 0];
    let mut caps = [0u64; V_OBJECTS];
    let place = |i: usize| (V_OWN + i * 4 * PAGE, 1 + (i >= V_ORDINARY) as usize);
    for (i, cap) in caps.iter_mut().enumerate() {
        let (va, pages) = place(i);
        *cap = object(va, pages, i >= V_ORDINARY);
        a[(i >= V_ORDINARY) as usize] += (*cap != 0) as i64;
        if *cap != 0 {
            fill(va, pages * PAGE, seed + i as u32);
        }
    }
    let send = |to: u64, i: usize| {
        // SAFETY: this process's own object.
        unsafe { sys::send_shared_region_large(to, caps[i], 0, place(i).1 * PAGE) }.is_ok()
    };
    for (n, i) in [0, V_OBJECTS - 1].into_iter().enumerate() {
        let (va, len) = (V_TWICE + n * 4 * PAGE, place(i).1 * PAGE);
        let got = send(own, i)
            // SAFETY: an unused window of V's.
            .then(|| unsafe { sys::recv_shared_region_probe(own, va, len, false) });
        if let Some(Ok(Some(ProbedMessage::Region { cap, .. }))) = got {
            a[2] += (cap != caps[i]) as i64;
            a[3] = a[3].max(differs(va, len, seed + i as u32));
        }
    }
    for i in 0..V_OBJECTS {
        let (va, pages) = place(i);
        a[3] = a[3].max(differs(va, pages * PAGE, seed + i as u32));
    }
    if !send(up, V_OBJECTS - 2) || !tell(up, V_BORN, &a) {
        yarm_user_rt::user_log!("VS2_CHILD_MUTE up={} down={}", up, down);
    }
    let _ = hear(down, ORDER);
    trace_my_teardown();
    exit_now();
}

/// L9: the child touches the hole and dies of it; nothing else notices.
fn l9(w: &mut W) {
    w.gate(false);
    fill(X2, TWO, 0x91);
    w.c.at(0, req(OP_FILL, 0, TWO, F3, 0x92));
    w.c.submit(
        1,
        Req {
            flags: HELD,
            ..req(OP_READ, R2, TWO, F3, 0)
        },
    );
    let accepted = w.c.accepted(1);
    let Some(tid) = w.born("L9") else {
        w.gate(true);
        w.case("L9", false);
        return;
    };
    let mut o: Words = [0; WORDS];
    o[0] = TOUCH;
    let told = tell(w.down, ORDER, &o);
    let died = w.reaped(tid);
    // SAFETY: P's own endpoint: a survivor would have answered.
    let silent = matches!(unsafe { sys::ipc_recv_v2_timeout_quiet(w.up, 0) }, Ok(None));
    let quiet = differs(X2, TWO, 0x91);
    w.gate(true);
    let done = w.c.finish(1).is_some();
    let seen = differs(X2, TWO, 0x92);
    let rounds = w.round("after_fault");
    yarm_user_rt::user_log!(
        "VS2_L9 child={} va={:#x} accepted={} told={} died={} silent={} quiet={} completed={} seen={} rounds={}",
        tid,
        X1,
        accepted as u8,
        told as u8,
        died as u8,
        silent as u8,
        quiet,
        done as u8,
        seen,
        rounds as u8
    );
    w.case(
        "L9",
        accepted && told && died && silent && quiet == -1 && done && seen == -1 && rounds,
    );
}

static O1_CAP: AtomicU64 = AtomicU64::new(0);

pub(super) fn run(slots: [u64; 3], pm_send: u64, pm_recv: u64) {
    if slots[0] as u32 as u64 != SELECTOR {
        yarm_user_rt::user_log!("VS2_DONE ok=0 reason=not_provisioned");
        return;
    }
    let b_send = slots[1];
    let (own, up, down) = (slots[2] as u32 as u64, slots[2] >> 32, slots[0] >> 32);
    let g0 = pm_recv >> 16;
    yarm_user_rt::user_log!(
        "VS2_BEGIN b_send={} own={} up={} down={}",
        b_send,
        own,
        up,
        down
    );

    // B first, while no excluded memory exists. The kernel half gives it the RECEIVE right to its
    // endpoint; P never has that right.
    next_child_on(1);
    command(6, 0, 0);
    // SAFETY: the child runs `backend`.
    let b = unsafe { sys::fork() };
    if b == Some(0) {
        backend(backend_endpoint(g0));
    }
    let Some(b_tid) = b else {
        yarm_user_rt::user_log!("VS2_DONE ok=0 reason=no_backend");
        return;
    };
    S_SEND.store(b_send, SeqCst);
    let s_tid = start_sibling();
    let parked = until(|| S_IDLE.load(SeqCst) == 1);
    let third = ask(17, 0);
    if third {
        next_child_on(2);
        let t_tid = start_third();
        yarm_user_rt::user_log!("VS2_THIRD t={}", t_tid);
    }
    next_child_on(0);
    let settled = settle();
    ledger(0);

    let (r, o1) = (object(RING, 1, true), object(O1, 1, false));
    let (x1, x2, o2) = (
        object(X1, 2, true),
        object(X2, 2, true),
        object(O2, 1, false),
    );
    O1_CAP.store(o1, SeqCst);
    fill(O1, PAGE, ORD);
    fill(O2, PAGE, ORD + 1);
    let c = Client {
        ring: RING,
        base: 0,
        send: b_send,
    };
    c.send_region(RING, r, PAGE, 1, 0, 0);
    let ready = until(|| ring(RING).known[0].load(SeqCst) == 1)
        && c.register(X1, x1, TWO, R1)
        && c.register(X2, x2, TWO, R2);
    let f = Family {
        g0,
        b_send: parent_rank(b_send, g0),
        own: parent_rank(own, g0),
        up: parent_rank(up, g0),
        down: parent_rank(down, g0),
    };
    let setup =
        settled && s_tid != 0 && parked && ready && [r, o1, x1, x2, o2].iter().all(|&c| c != 0);
    ledger(1);
    yarm_user_rt::user_log!(
        "VS2_SETUP b={} s={} x1={} x2={} ranks={}/{}/{}/{} ok={}",
        b_tid,
        s_tid,
        x1,
        x2,
        f.b_send,
        f.own,
        f.up,
        f.down,
        setup as u8
    );
    if !setup {
        yarm_user_rt::user_log!("VS2_DONE ok=0 reason=setup");
        return;
    }
    let mut w = W {
        c,
        f,
        own,
        up,
        down,
        pm_send,
        pm_recv,
        x1,
        x2,
        seed: 0x100,
        holds: [0, 0],
        failed: 0,
    };
    family_of(&w);
    if cfg!(feature = "vm-copyout3-witness") {
        park(&mut w);
    } else {
        every_case(&mut w, third);
    }
    ledger(9);

    // Everything back, B last.
    let both = w.c.unregister(0, R1) & w.c.unregister(0, R2);
    let exiting = w.c.at(0, req(OP_EXIT, 0, 0, 0, 0)) == 1;
    let gone = w.reaped(b_tid);
    let released = release(x1, X1, 2)
        & release(x2, X2, 2)
        & release(o1, O1, 1)
        & release(o2, O2, 1)
        & release(r, RING, 1);
    ledger(10);
    let clean = both && exiting && gone && released;
    yarm_user_rt::user_log!(
        "VS2_CLEAN unregistered={} backend_exited={} backend_reaped={} released={}",
        both as u8,
        exiting as u8,
        gone as u8,
        released as u8
    );
    yarm_user_rt::user_log!(
        "VS2_DONE ok={} failed={}",
        (w.failed == 0 && clean) as u8,
        w.failed
    );
}

/// What the sibling's own forks need to know.
fn family_of(w: &W) {
    let f = w.f;
    for (i, v) in [
        f.g0,
        f.b_send as u64,
        f.own as u64,
        f.up as u64,
        f.down as u64,
        w.x1,
        w.x2,
    ]
    .into_iter()
    .enumerate()
    {
        S_FAMILY[i].store(v, SeqCst);
    }
}

/// VM-SHARED2's cases, and those of VM-REAP1, VM-COPYOUT1, VM-COW-ORDER1 and VM-COPYOUT2.
fn every_case(w: &mut W, third: bool) {
    l1_l4(w);
    ledger(2);
    l2_l3(w);
    ledger(3);
    l5(w);
    l6(w);
    ledger(6);
    clock(w);
    order(w, third);
    receive(w);
    l7(w);
    for round in 0..2 {
        teardown(w, round);
    }
    let parent = l8_parent(w);
    let child = l8_child(w);
    let rounds = w.round("after_exits");
    w.case("L8", parent && child && rounds);
    l9(w);
}
