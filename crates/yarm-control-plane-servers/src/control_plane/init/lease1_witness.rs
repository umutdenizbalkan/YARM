// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! IPC-LEASE1 — init's live acknowledgement-ownership cell (slot-5 selector 19).
//!
//! Compiled only with `ipc-lease1-witness`; the kernel half is `kernel::ipc_lease1_witness`.
//! Over the direct-IpcCall oracle's two endpoints (request E in slot 13, reply R in slot 14), three
//! of init's threads play the IPC-SF01 interleaving with real syscalls only:
//!
//! ```text
//! S  server  recv-v2 into buffer A on E          (blocks: A's acknowledgement is published)
//! C  caller  NR 6 request X (opcode 0x4C31) to E (the kernel holds its drain: the window)
//! T  sender  NR 1 PLAIN to E                     (wins receive A)
//! S          checks A, then recv-v2 into buffer B (blocks: B's acknowledgement is published)
//! C          the held drain resumes with A's descriptor: it must not reach B; X is queued,
//!            S's receive B ends without a delivery, S receives again into B and gets X
//! S          checks B and that A still holds PLAIN, answers X; C checks the reply
//! ```
//!
//! for `ROUNDS` rounds on the same endpoints, then one ordinary direct request (opcode 0x4C3F)
//! whose drain makes the kernel print its seal. Every buffer S owns lives in ONE page filled with a
//! sentinel, and after every receive the WHOLE page is compared with the image it must have: the
//! delivered bytes where that receive said, and the sentinel everywhere else.
//!
//! The kernel homes the threads (S and T on CPU 1, C on CPU 0); hand-offs are futex waits and
//! bounded yields, never sleeps. Every child parks on a futex at the end.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};
use yarm_user_rt::syscall::{FutexScope, SyscallError};

pub(super) const SELECTOR: u64 = 19;
pub(super) const ROUNDS: u32 = 4;
const STALE_OPCODE: u16 = 0x4C31;
const DONE_OPCODE: u16 = 0x4C3F;
const SENTINEL: u8 = 0xA5;
const PAGE: usize = 4096;
/// Receive A's and B's destinations inside the server's page: (payload offset, bound, meta offset).
const A: (usize, usize, usize) = (0x100, 64, 0x400);
const B: (usize, usize, usize) = (0x800, 64, 0xC00);
const PLAIN: &[u8] = b"LEASE1-PLAIN-NR1-WINS-RECEIVE-A";
const X_APP: &[u8] = b"LEASE1-X-STALE-ACK-OF-A";
const DONE_APP: &[u8] = b"LEASE1-DONE";
/// A bound on every yield-based hand-off.
const WAIT_YIELDS: u32 = 200_000;
/// Spins between "the server announced its receive" and the call, and between "the caller
/// announced its call" and the competing send: the receive and the call must be in the kernel
/// first. The kernel window waits for the competitor, so erring long costs only time.
const LEAD_SPINS: u32 = 2_000_000;

pub(super) fn armed(slot5: Option<u64>) -> bool {
    matches!(slot5, Some(s) if s == SELECTOR)
}

#[repr(C, align(4096))]
struct Page([u8; PAGE]);
static mut SRV_PAGE: Page = Page([SENTINEL; PAGE]);
static mut CLR_PAGE: Page = Page([SENTINEL; PAGE]);

#[repr(C, align(16))]
pub(super) struct Stacks(pub(super) [[u8; 8192]; 3]);
#[allow(unused)]
pub(super) static mut STACKS: Stacks = Stacks([[0; 8192]; 3]);
#[allow(unused)]
pub(super) static mut TLS: [[u8; 256]; 3] = [[0; 256]; 3];

static REQ: AtomicU64 = AtomicU64::new(0);
static REP: AtomicU64 = AtomicU64::new(0);
static S_TID: AtomicU64 = AtomicU64::new(0);
static C_TID: AtomicU64 = AtomicU64::new(0);
static T_TID: AtomicU64 = AtomicU64::new(0);
/// The round init released (ROUNDS + 1: the final direct request; ROUNDS + 2: park).
static ROUND: AtomicU32 = AtomicU32::new(0);
static S_ARMED: AtomicU32 = AtomicU32::new(0);
static CALLING: AtomicU32 = AtomicU32::new(0);
static S_DONE: AtomicU32 = AtomicU32::new(0);
static C_DONE: AtomicU32 = AtomicU32::new(0);
static T_DONE: AtomicU32 = AtomicU32::new(0);
static FAILS: AtomicU32 = AtomicU32::new(0);
static B_RETRIES: AtomicU32 = AtomicU32::new(0);
static PARK: AtomicU32 = AtomicU32::new(0);

fn fail(who: &str, round: u32, what: &str) {
    FAILS.fetch_add(1, SeqCst);
    yarm_user_rt::user_log!(
        "IPCL1_WITNESS_FAIL who={} round={} what={}",
        who,
        round,
        what
    );
}

fn park() -> ! {
    loop {
        let _ = yarm_user_rt::syscall::futex_wait(PARK.as_ptr(), 0, FutexScope::Private);
    }
}

fn wait_change(cell: &AtomicU32, from: u32) -> u32 {
    loop {
        let v = cell.load(SeqCst);
        if v != from {
            return v;
        }
        let _ = yarm_user_rt::syscall::futex_wait(cell.as_ptr(), from, FutexScope::Private);
    }
}

fn wait_for(cell: &AtomicU32, value: u32) -> bool {
    for _ in 0..WAIT_YIELDS {
        if cell.load(SeqCst) >= value {
            return true;
        }
        let _ = yarm_user_rt::syscall::yield_now();
    }
    cell.load(SeqCst) >= value
}

fn spin(n: u32) {
    for _ in 0..n {
        core::hint::spin_loop();
    }
}

fn round_tag(round: u32) -> [u8; 4] {
    round.to_be_bytes()
}

/// `body` behind `ipc_send`'s / `ipc_call`'s own 2-byte opcode frame, or bare.
fn is_body(got: &[u8], body: &[u8]) -> bool {
    got == body || (got.len() == body.len() + 2 && &got[2..] == body)
}

/// One receive into `dest` of the page at `page`, issued once.
fn recv_into(
    ep: u64,
    page: *mut Page,
    dest: (usize, usize, usize),
) -> Result<yarm_user_rt::syscall::RecvInto, SyscallError> {
    // SAFETY: the page is this cell's own static and only this thread touches it during the
    // receive; the slices do not overlap (payload and meta ranges are disjoint by construction).
    unsafe {
        let base = (*page).0.as_mut_ptr();
        let payload = core::slice::from_raw_parts_mut(base.add(dest.0), dest.1);
        let meta = &mut *(base.add(dest.2) as *mut [u8; 40]);
        yarm_user_rt::syscall::ipc_recv_v2_once_into(ep, payload, meta)
    }
}

/// The whole page equals the sentinel except the ranges listed, each of which must hold exactly
/// the given bytes (meta ranges are given as `None`: written, content not compared here).
fn page_is(page: *const Page, owned: &[(usize, Option<&[u8]>, usize)]) -> bool {
    // SAFETY: read-only view of this cell's own static page.
    let bytes = unsafe { &(*page).0 };
    for (i, &b) in bytes.iter().enumerate() {
        let mut inside = false;
        for &(start, want, len) in owned {
            if i >= start && i < start + len {
                inside = true;
                if let Some(want) = want
                    && want.get(i - start) != Some(&b)
                {
                    return false;
                }
            }
        }
        if !inside && b != SENTINEL {
            return false;
        }
    }
    true
}

fn reset(page: *mut Page) {
    // SAFETY: this cell's own static, written only by its owning thread between receives.
    unsafe { (*page).0.fill(SENTINEL) };
}

fn srv() -> *mut Page {
    core::ptr::addr_of_mut!(SRV_PAGE)
}

fn clr() -> *mut Page {
    core::ptr::addr_of_mut!(CLR_PAGE)
}

/// The bytes a delivered receive left at `dest`'s payload.
fn delivered(page: *const Page, dest: (usize, usize, usize), len: usize) -> &'static [u8] {
    // SAFETY: a read-only view of this cell's own static page, within its bounds.
    unsafe { &(&(*page).0)[dest.0..dest.0 + len.min(dest.1)] }
}

/// S: the server. Never returns.
pub(super) extern "C" fn server_body() -> ! {
    let ep = REQ.load(SeqCst);
    let mut seen = 0u32;
    loop {
        let round = wait_change(&ROUND, seen);
        seen = round;
        if round > ROUNDS + 1 {
            park();
        }
        let last = round == ROUNDS + 1;
        reset(srv());
        S_ARMED.store(round, SeqCst);
        if !last {
            // Receive A: won by T's plain message.
            match recv_into(ep, srv(), A) {
                Ok(r) => {
                    let got = delivered(srv(), A, r.payload_len);
                    let ok = is_body(got, PLAIN)
                        && r.sender_tid == T_TID.load(SeqCst)
                        && page_is(srv(), &[(A.0, Some(got), r.payload_len), (A.2, None, 40)]);
                    yarm_user_rt::user_log!(
                        "IPCL1_WITNESS_S_A round={} len={} sender={} ok={}",
                        round,
                        r.payload_len,
                        r.sender_tid,
                        ok as u32
                    );
                    if !ok {
                        fail("server", round, "receive_a");
                    }
                }
                Err(e) => {
                    yarm_user_rt::user_log!("IPCL1_WITNESS_S_A round={} err={}", round, e as u32);
                    fail("server", round, "receive_a_err");
                }
            }
        }
        // Receive B (the final round: the only receive). A receive the kernel ends without a
        // delivery is answered WouldBlock and issued again into the SAME buffer.
        let a_image: [u8; 64] = {
            let mut img = [0u8; 64];
            // SAFETY: read of this thread's own static page.
            img.copy_from_slice(unsafe { &(&(*srv()).0)[A.0..A.0 + 64] });
            img
        };
        let a_meta: [u8; 40] = {
            let mut img = [0u8; 40];
            // SAFETY: as above.
            img.copy_from_slice(unsafe { &(&(*srv()).0)[A.2..A.2 + 40] });
            img
        };
        S_ARMED.store(round | 0x8000_0000, SeqCst);
        let mut retries = 0u32;
        let got = loop {
            match recv_into(ep, srv(), B) {
                Err(SyscallError::WouldBlock) if retries < 64 => {
                    retries += 1;
                    B_RETRIES.fetch_add(1, SeqCst);
                }
                other => break other,
            }
        };
        let (want_op, want_app) = if last {
            (DONE_OPCODE, DONE_APP)
        } else {
            (STALE_OPCODE, X_APP)
        };
        match got {
            Ok(r) => {
                let bytes = delivered(srv(), B, r.payload_len);
                let mut owned = [
                    (B.0, Some(bytes), r.payload_len),
                    (B.2, None, 40),
                    (0, None, 0),
                    (0, None, 0),
                ];
                if !last {
                    // A keeps exactly what A received; nothing of X landed there.
                    owned[2] = (A.0, Some(&a_image[..]), 64);
                    owned[3] = (A.2, Some(&a_meta[..]), 40);
                }
                let ok = bytes == want_app
                    && r.opcode == want_op
                    && r.sender_tid == C_TID.load(SeqCst)
                    && r.reply_cap.is_some()
                    && page_is(srv(), &owned);
                yarm_user_rt::user_log!(
                    "IPCL1_WITNESS_S_B round={} len={} opcode={:#x} sender={} retries={} page_ok={} ok={}",
                    round,
                    r.payload_len,
                    r.opcode,
                    r.sender_tid,
                    retries,
                    page_is(srv(), &owned) as u32,
                    ok as u32
                );
                if !ok {
                    fail("server", round, "receive_b");
                }
                let mut body = [0u8; 16];
                body[..12].copy_from_slice(b"LEASE1-REPLY");
                body[12..].copy_from_slice(&round_tag(round));
                let replied = r.reply_cap.is_some_and(|cap| {
                    yarm_user_rt::ipc::Message::new(0, &body).is_ok_and(|m| {
                        // SAFETY: `cap` is the reply capability this receive delivered.
                        unsafe { yarm_user_rt::syscall::ipc_reply_settled(cap, &m) }.is_ok()
                    })
                });
                if !replied {
                    fail("server", round, "reply");
                }
            }
            Err(e) => {
                yarm_user_rt::user_log!(
                    "IPCL1_WITNESS_S_B round={} err={} retries={}",
                    round,
                    e as u32,
                    retries
                );
                fail("server", round, "receive_b_err");
            }
        }
        S_DONE.store(round, SeqCst);
    }
}

/// C: the caller. Never returns.
pub(super) extern "C" fn caller_body() -> ! {
    let (req, rep) = (REQ.load(SeqCst), REP.load(SeqCst));
    let mut seen = 0u32;
    loop {
        let round = wait_change(&ROUND, seen);
        seen = round;
        if round > ROUNDS + 1 {
            park();
        }
        let last = round == ROUNDS + 1;
        // The server must be blocked in the receive this request is aimed at.
        let armed = if last { round | 0x8000_0000 } else { round };
        let mut ok = false;
        for _ in 0..WAIT_YIELDS {
            if S_ARMED.load(SeqCst) == armed {
                ok = true;
                break;
            }
            let _ = yarm_user_rt::syscall::yield_now();
        }
        if !ok {
            fail("caller", round, "server_not_armed");
        }
        spin(LEAD_SPINS);
        let (op, app) = if last {
            (DONE_OPCODE, DONE_APP)
        } else {
            (STALE_OPCODE, X_APP)
        };
        CALLING.store(round, SeqCst);
        let sent = yarm_user_rt::ipc::Message::with_header(0, op, 0, None, app).is_ok_and(|m| {
            // SAFETY: `req` carries SEND, `rep` RECEIVE.
            unsafe { yarm_user_rt::syscall::ipc_call(req, rep, &m) }.is_ok()
        });
        if !sent {
            fail("caller", round, "call");
        }
        reset(clr());
        let mut retries = 0u32;
        let got = loop {
            match recv_into(rep, clr(), A) {
                Err(SyscallError::WouldBlock) if retries < 64 => retries += 1,
                other => break other,
            }
        };
        let mut want = [0u8; 16];
        want[..12].copy_from_slice(b"LEASE1-REPLY");
        want[12..].copy_from_slice(&round_tag(round));
        let ok = match got {
            Ok(r) => {
                let bytes = delivered(clr(), A, r.payload_len);
                is_body(bytes, &want)
                    && r.sender_tid == S_TID.load(SeqCst)
                    && page_is(clr(), &[(A.0, Some(bytes), r.payload_len), (A.2, None, 40)])
            }
            Err(_) => false,
        };
        yarm_user_rt::user_log!("IPCL1_WITNESS_C_REPLY round={} ok={}", round, ok as u32);
        if !ok {
            fail("caller", round, "reply");
        }
        C_DONE.store(round, SeqCst);
    }
}

/// T: the competing NR 1 sender. Never returns.
pub(super) extern "C" fn sender_body() -> ! {
    let ep = REQ.load(SeqCst);
    let mut seen = 0u32;
    loop {
        let round = wait_change(&ROUND, seen);
        seen = round;
        if round > ROUNDS {
            park();
        }
        if !wait_for(&CALLING, round) {
            fail("sender", round, "caller_not_calling");
        }
        spin(LEAD_SPINS);
        let sent = yarm_user_rt::ipc::Message::new(0, PLAIN).is_ok_and(|m| {
            // SAFETY: `ep` carries SEND.
            unsafe { yarm_user_rt::syscall::ipc_send(ep, &m) }.is_ok()
        });
        yarm_user_rt::user_log!("IPCL1_WITNESS_T_SEND round={} ok={}", round, sent as u32);
        if !sent {
            fail("sender", round, "send");
        }
        T_DONE.store(round, SeqCst);
    }
}

pub(super) struct Child {
    pub(super) entry: usize,
    pub(super) stack_top: usize,
    pub(super) tls_base: usize,
}

fn spawn(c: &Child) -> Option<u64> {
    // SAFETY: `entry` is a valid `extern "C" fn() -> !` for this architecture; the static stack
    // and TLS outlive the thread, which never returns.
    unsafe { yarm_user_rt::syscall::spawn_thread(c.tls_base, c.stack_top, c.entry) }.ok()
}

fn publish_round(round: u32) {
    ROUND.store(round, SeqCst);
    let _ = yarm_user_rt::syscall::futex_wake(ROUND.as_ptr(), 3, FutexScope::Private);
}

/// Init: provision, spawn (S, C, T — the order the kernel homes), drive the rounds, report.
pub(super) fn run_once(children: [Child; 3]) {
    let req = yarm_user_rt::runtime::startup_arg_slot(
        yarm_user_rt::runtime::STARTUP_SLOT_SERVICE_EXTRA_CAP_0,
    )
    .unwrap_or(0);
    let rep = yarm_user_rt::runtime::startup_arg_slot(
        yarm_user_rt::runtime::STARTUP_SLOT_SERVICE_EXTRA_CAP_1,
    )
    .unwrap_or(0);
    if req == 0 || rep == 0 {
        yarm_user_rt::user_log!("IPCL1_WITNESS step=caps result=missing");
        return;
    }
    REQ.store(req, SeqCst);
    REP.store(rep, SeqCst);
    let mut tids = [0u64; 3];
    for (i, c) in children.iter().enumerate() {
        let Some(tid) = spawn(c) else {
            yarm_user_rt::user_log!("IPCL1_WITNESS step=spawn n={} result=fail", i);
            return;
        };
        tids[i] = tid;
    }
    S_TID.store(tids[0], SeqCst);
    C_TID.store(tids[1], SeqCst);
    T_TID.store(tids[2], SeqCst);
    yarm_user_rt::user_log!(
        "IPCL1_WITNESS_BEGIN req_cap={} rep_cap={} s_tid={} c_tid={} t_tid={} rounds={}",
        req,
        rep,
        tids[0],
        tids[1],
        tids[2],
        ROUNDS
    );
    let mut rounds_ok = 0u32;
    for round in 1..=ROUNDS + 1 {
        let fails = FAILS.load(SeqCst);
        publish_round(round);
        let done = wait_for(&S_DONE, round)
            && wait_for(&C_DONE, round)
            && (round > ROUNDS || wait_for(&T_DONE, round));
        let ok = done && FAILS.load(SeqCst) == fails;
        yarm_user_rt::user_log!(
            "IPCL1_WITNESS_ROUND round={} kind={} done={} ok={}",
            round,
            if round > ROUNDS { "direct" } else { "stale" },
            done as u32,
            ok as u32
        );
        if !done {
            yarm_user_rt::user_log!(
                "IPCL1_WITNESS_FAIL who=init round={} what=timeout s_armed={:#x} s_done={} c_done={} t_done={} calling={}",
                round,
                S_ARMED.load(SeqCst),
                S_DONE.load(SeqCst),
                C_DONE.load(SeqCst),
                T_DONE.load(SeqCst),
                CALLING.load(SeqCst)
            );
            break;
        }
        rounds_ok += ok as u32;
    }
    // Nothing may be left queued on either endpoint.
    let stray = |ep: u64| {
        // SAFETY: `ep` carries RECEIVE; deadline 0 is the non-blocking probe.
        matches!(
            unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(ep, 0) },
            Ok(Some(_))
        )
    };
    let (stray_req, stray_rep) = (stray(req), stray(rep));
    publish_round(ROUNDS + 2);
    let all = rounds_ok == ROUNDS + 1 && FAILS.load(SeqCst) == 0 && !stray_req && !stray_rep;
    yarm_user_rt::user_log!(
        "IPCL1_WITNESS_DONE rounds_ok={} fails={} b_retries={} stray_req={} stray_rep={} result={}",
        rounds_ok,
        FAILS.load(SeqCst),
        B_RETRIES.load(SeqCst),
        stray_req as u32,
        stray_rep as u32,
        if all { "ok" } else { "fail" }
    );
}
