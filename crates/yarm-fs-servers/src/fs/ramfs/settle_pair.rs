// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan
//! VR1-F2 (VFS-RING1 recovery) — the claimed-receiver witness's two callers (`nr6-settle-witness`
//! only; the kernel half is `kernel::nr6_settle_witness`).
//!
//! Init sends [`VR1_OP_SETTLE_PAIR`] to two benchmark clients, each with a role, a call count and
//! a common CLOCK_MONOTONIC start instant:
//!
//! * [`ROLE_FIRST`] — the client declares itself the probe's `first` role (one exact debug-log
//!   line), then makes its STATX calls through VFS from its own service thread. Every benchmark
//!   client is a `SystemServer` task, so it runs on CPU 0.
//! * [`ROLE_SECOND`] — the client declares itself the `second`'s parent, then spawns one thread
//!   (NR 11), which the witness kernel homes on CPU 1 at its first placement. That thread makes the
//!   STATX calls, with the client's VFS SEND capability and the client's own endpoint as its
//!   reply endpoint. Meanwhile the service thread receives nothing and only sleeps until the
//!   thread is done, so every reply on that endpoint belongs to the thread.
//!
//! # The handshake
//! The kernel pairs the first only with a second that is between calls: a second awaiting VFS's
//! reply cannot call while the first holds VFS's receive. Left to timing, the two never meet where
//! VFS serves on the first's CPU (x86_64 and RISC-V in qual-3 and qual-3r): the clients alternate
//! through the one VFS endpoint, and the first re-entered NR 6 while the second's call was in
//! flight at every logged check. A 40 ms runnable pause after each of the second's calls
//! (commit 14) made the meeting possible but did not arrange it.
//!
//! So the two coordinate through one shared page ([`Handshake`]): init allocates it (NR 13
//! object mode) and sends it to both clients (NR 1 large send; the kernel delegates, never moves,
//! the capability), and each maps it on its own endpoint before it calls. One word carries the
//! state:
//! * after each answered call except its last, the second ANNOUNCES `n` (its call number) and
//!   stays runnable on CPU 1, yielding, until the first acknowledges `n` — the announcement stays
//!   valid until then — or a bound ([`ACK_WAIT_NS`]) passes, when it withdraws it;
//! * before each call, while the second is still calling, the first waits, yielding, for an
//!   announcement newer than the last it took, for at most [`OFFER_WAIT_NS`]; it ACKNOWLEDGES the
//!   announcement (a compare-and-swap, so a withdrawn one cannot be taken) and calls at once;
//! * after the acknowledgment the second stays runnable for [`GRACE_NS`] more, so the first
//!   reaches the kernel's direct lane while the second is still between calls, and then calls.
//! Both waits yield, never spin, so the CPU's other tasks, VFS's worker among them, run
//! (pre-qual-3c). The handshake only coordinates the attempt: the kernel still decides whether
//! the two pair, the production path still settles the second's call, and the grader still
//! requires that settlement `found=receiver_not_claimable` for the identified call and both
//! callers' calls completed exactly once. A missing page, a timed-out wait and a withdrawn
//! announcement are counted and logged (`VR1_SETTLE_HANDSHAKE`); none is a pass.
//!
//! Both answer init `[role, requests, ok, bad, errs, thread_tid, spawned, 0]`. A call is `ok`
//! when VFS answered the fixture file's size, so a call answered twice or never shows up in the
//! counts. The kernel proves the probe's own operation; the counts prove the callers' side.
//! Neither role changes production placement or the syscall ABI: the declarations are ordinary
//! NR 15 debug-log lines, only the witness kernel reads them, and the shared page uses the
//! existing NR 13 object mode, NR 1 large send, NR 5 map-intent receive and NR 4 release.

use super::{VP1_FILE_LEN, VP1_FILE_PATHS, statx_size};
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};
use yarm_user_rt::ipc::Message;
use yarm_user_rt::syscall::{ReceivedMessage, Timespec};

pub const VR1_OP_SETTLE_PAIR: u16 = 0x7610;
pub const ROLE_FIRST: u64 = 0;
pub const ROLE_SECOND: u64 = 1;
/// The second's calls. The kernel bounds the probe's pairings at 16 (`MAX_ATTEMPTS`).
pub const SECOND_CALLS: u64 = 64;
/// The first's calls: enough to keep calling while the second's attempts run.
pub const FIRST_CALLS: u64 = 256;
/// How long the service thread waits for its thread before answering without it.
const THREAD_WAIT_NS: u64 = 600_000_000_000;

/// The image's time scale (the same one init's bounds use).
const SCALE: u64 = super::vs1_image_time_scale(cfg!(feature = "console-quiet"), true);
/// The second's bound on an announcement waiting for the first's acknowledgment.
pub const ACK_WAIT_NS: u64 = 100_000_000 * SCALE;
/// The first's bound on waiting for an announcement before a call.
pub const OFFER_WAIT_NS: u64 = 100_000_000 * SCALE;
/// How long the second stays runnable after the acknowledgment before it calls.
pub const GRACE_NS: u64 = 20_000_000;
/// The bound on a client's wait for init's shared page.
const PAGE_WAIT_NS: u64 = 1_000_000_000 * SCALE;
/// A bound on any one wait's yields, in case the clock cannot be read.
const MAX_YIELDS: u64 = 4_000_000;
/// The handshake page: init maps it at [`INIT_HANDSHAKE_VA`], each client at
/// [`CLIENT_HANDSHAKE_VA`] (ranges no other witness of either process uses).
pub const HANDSHAKE_BYTES: usize = 4096;
pub const INIT_HANDSHAKE_VA: usize = 0x3200_0000;
const CLIENT_HANDSHAKE_VA: usize = 0x3900_0000;
/// Word indexes in the page: the state word, and the second's "done calling" word.
const W_STATE: usize = 0;
const W_SECOND_DONE: usize = 1;

const CLOCK_MONOTONIC: usize = 1;
const TIMER_ABSTIME: usize = 1;

fn words(p: &[u8]) -> [u64; 3] {
    let mut out = [0u64; 3];
    for (i, w) in out.iter_mut().enumerate() {
        if let Some(b) = p.get(i * 8..i * 8 + 8) {
            let mut a = [0u8; 8];
            a.copy_from_slice(b);
            *w = u64::from_le_bytes(a);
        }
    }
    out
}

fn reply(reply_cap: u64, w: &[u64; 8]) {
    let mut buf = [0u8; 64];
    for (i, v) in w.iter().enumerate() {
        buf[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
    }
    if let Ok(m) = Message::with_header(0, 0, 0, None, &buf) {
        // SAFETY: the one-shot reply capability of init's request.
        if let Err(err) = unsafe { yarm_user_rt::syscall::ipc_reply_settled(reply_cap, &m) } {
            yarm_user_rt::user_log!("VR1_SETTLE_PAIR_REPLY_REFUSED err={:?}", err);
        }
    }
}

fn now_ns() -> u64 {
    yarm_user_rt::syscall::clock_gettime(CLOCK_MONOTONIC)
        .ok()
        .and_then(|t| t.as_ns())
        .unwrap_or(0)
}

fn sleep_until(at: u64) {
    if at != 0 {
        let t = Timespec::from_ns(at);
        let _ = yarm_user_rt::syscall::clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &t, None);
    }
}

/// Yield (so this CPU's other tasks run) until `done()` holds or `ns` has passed; whether it held.
fn yield_until(ns: u64, mut done: impl FnMut() -> bool) -> bool {
    let until = now_ns().saturating_add(ns);
    let mut yields = 0;
    loop {
        if done() {
            return true;
        }
        if yields >= MAX_YIELDS || now_ns() >= until {
            return false;
        }
        let _ = yarm_user_rt::syscall::yield_now();
        yields += 1;
    }
}

/// The shared page, as this process maps it (see the module documentation).
#[derive(Clone, Copy)]
pub struct Handshake {
    va: usize,
}

/// The state word: 0 idle; `n << 1` the second announced its call `n`; `n << 1 | 1` the first
/// acknowledged it.
const fn announced(n: u64) -> u64 {
    n << 1
}
const fn acked(n: u64) -> u64 {
    n << 1 | 1
}

/// What one role's side of the handshake counted.
#[derive(Default, Clone, Copy)]
struct Tally {
    /// second: announcements made; first: announcements waited for.
    offers: u64,
    /// Announcements acknowledged (second: seen acknowledged; first: acknowledged).
    acks: u64,
    /// Waits that reached their bound.
    timeouts: u64,
    /// second: announcements withdrawn; first: announcements withdrawn before it could take them.
    withdrawn: u64,
}

impl Handshake {
    fn word(&self, i: usize) -> &AtomicU64 {
        // SAFETY: `va` is the start of the mapped, page-sized, 8-aligned shared page, which stays
        // mapped until `release`, after this process's last use; `i` is a word index in it.
        unsafe { &*((self.va + i * 8) as *const AtomicU64) }
    }

    /// Take init's page off `reply_ep` (bounded) and map it writable at this client's address.
    fn receive(reply_ep: u64) -> Option<(Handshake, u64)> {
        use yarm_user_rt::syscall::{ProbedMessage, recv_shared_region_probe};
        let mut got = None;
        let mut strays = 0u64;
        let ok = yield_until(PAGE_WAIT_NS, || {
            // SAFETY: this process's own endpoint; the window is this witness's reserved range.
            match unsafe {
                recv_shared_region_probe(reply_ep, CLIENT_HANDSHAKE_VA, HANDSHAKE_BYTES, true)
            } {
                Ok(Some(ProbedMessage::Region { cap, len })) if len >= HANDSHAKE_BYTES => {
                    got = Some(cap);
                    true
                }
                Ok(Some(_)) => {
                    strays += 1;
                    false
                }
                _ => false,
            }
        });
        yarm_user_rt::user_log!(
            "VR1_SETTLE_HANDSHAKE_MAP result={} va={:#x} strays={}",
            if ok { "ok" } else { "missing" },
            CLIENT_HANDSHAKE_VA,
            strays
        );
        got.map(|cap| {
            (
                Handshake {
                    va: CLIENT_HANDSHAKE_VA,
                },
                cap,
            )
        })
    }

    fn release(cap: u64) {
        // SAFETY: the receiver-local capability `receive` minted; nothing uses the page after.
        if let Err(err) = unsafe { yarm_user_rt::syscall::release_shared_region_mapping(cap) } {
            yarm_user_rt::user_log!("VR1_SETTLE_HANDSHAKE_RELEASE err={:?}", err);
        }
    }

    /// The second, after its answered call `n` (not its last): announce `n`, keep it valid until
    /// the first acknowledges it or the bound passes (then withdraw it), and after an
    /// acknowledgment stay runnable for the grace.
    fn second_offer(&self, n: u64, t: &mut Tally) {
        let state = self.word(W_STATE);
        state.store(announced(n), SeqCst);
        t.offers += 1;
        let mut taken = yield_until(ACK_WAIT_NS, || state.load(SeqCst) == acked(n));
        if !taken {
            // Withdraw, unless the first took it at the last moment.
            match state.compare_exchange(announced(n), 0, SeqCst, SeqCst) {
                Ok(_) => {
                    t.timeouts += 1;
                    t.withdrawn += 1;
                }
                Err(now) => taken = now == acked(n),
            }
        }
        if taken {
            t.acks += 1;
            yield_until(GRACE_NS, || false);
        }
    }

    /// The first, before a call: while the second is calling, wait for an announcement newer
    /// than `last` and acknowledge it.
    fn first_take(&self, last: &mut u64, t: &mut Tally) {
        let state = self.word(W_STATE);
        let done = self.word(W_SECOND_DONE);
        if done.load(SeqCst) != 0 {
            return;
        }
        t.offers += 1;
        let mut seen = 0;
        let found = yield_until(OFFER_WAIT_NS, || {
            let s = state.load(SeqCst);
            if s != 0 && s & 1 == 0 && s >> 1 > *last {
                seen = s;
                return true;
            }
            done.load(SeqCst) != 0
        });
        if !found {
            t.timeouts += 1;
            return;
        }
        if seen == 0 {
            return; // the second finished while this waited
        }
        match state.compare_exchange(seen, seen | 1, SeqCst, SeqCst) {
            Ok(_) => {
                *last = seen >> 1;
                t.acks += 1;
            }
            Err(_) => t.withdrawn += 1,
        }
    }

    fn second_done(&self) {
        self.word(W_SECOND_DONE).store(1, SeqCst);
    }
}

fn log_tally(role: &str, t: &Tally) {
    yarm_user_rt::user_log!(
        "VR1_SETTLE_HANDSHAKE role={} offers={} acks={} timeouts={} withdrawn={}",
        role,
        t.offers,
        t.acks,
        t.timeouts,
        t.withdrawn
    );
}

/// One STATX call of fixture file `file` through VFS, counted into `[requests, ok, bad, errs]`.
fn statx_once(vfs: u64, reply_ep: u64, file: usize, c: &mut [u64; 4]) {
    // SAFETY: the transferred VFS SEND capability and this process's own endpoint.
    let r = unsafe { yarm_user_rt::vfs_client::vfs_statx(vfs, reply_ep, VP1_FILE_PATHS[file]) };
    c[0] += 1;
    match r {
        Ok(v) if statx_size(v) == VP1_FILE_LEN as u64 => c[1] += 1,
        Ok(_) => c[2] += 1,
        Err(_) => c[3] += 1,
    }
}

/// The first's calls: each, while the second is calling, after taking its announcement.
fn first_calls(vfs: u64, reply_ep: u64, calls: u64, hs: Option<Handshake>) -> [u64; 4] {
    let mut c = [0u64; 4];
    let (mut last, mut t) = (0, Tally::default());
    for _ in 0..calls {
        if let Some(h) = hs {
            h.first_take(&mut last, &mut t);
        }
        statx_once(vfs, reply_ep, 0, &mut c);
    }
    log_tally("first", &t);
    c
}

/// The second's calls: an announcement after each but the last.
fn second_calls(vfs: u64, reply_ep: u64, calls: u64, hs: Option<Handshake>) -> [u64; 4] {
    let mut c = [0u64; 4];
    let mut t = Tally::default();
    for n in 1..=calls {
        statx_once(vfs, reply_ep, 1, &mut c);
        if let Some(h) = hs.filter(|_| n < calls) {
            h.second_offer(n, &mut t);
        }
    }
    if let Some(h) = hs {
        h.second_done();
    }
    log_tally("second", &t);
    c
}

// ── the second's thread ───────────────────────────────────────────────────────────────────────

const STACK_BYTES: usize = 16384;
#[repr(C, align(16))]
struct Stack([u8; STACK_BYTES]);
static mut W_STACK: Stack = Stack([0; STACK_BYTES]);
static mut W_TLS: [u8; 256] = [0; 256];
static W_VFS: AtomicU64 = AtomicU64::new(0);
static W_REPLY: AtomicU64 = AtomicU64::new(0);
static W_CALLS: AtomicU64 = AtomicU64::new(0);
static W_START: AtomicU64 = AtomicU64::new(0);
static W_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static W_DONE: AtomicU64 = AtomicU64::new(0);
/// The handshake page's address in this process (0: none).
static W_HANDSHAKE: AtomicU64 = AtomicU64::new(0);

extern "C" fn thread_body() -> ! {
    sleep_until(W_START.load(SeqCst));
    let hs = match W_HANDSHAKE.load(SeqCst) {
        0 => None,
        va => Some(Handshake { va: va as usize }),
    };
    let c = second_calls(
        W_VFS.load(SeqCst),
        W_REPLY.load(SeqCst),
        W_CALLS.load(SeqCst),
        hs,
    );
    for (cell, v) in W_COUNTS.iter().zip(c) {
        cell.store(v, SeqCst);
    }
    yarm_user_rt::user_log!(
        "VR1_SETTLE_THREAD_DONE requests={} ok={} bad={} errs={}",
        c[0],
        c[1],
        c[2],
        c[3]
    );
    W_DONE.store(1, SeqCst);
    // SAFETY: no pointer arguments; ends only this thread.
    let _ = unsafe { yarm_user_rt::syscall::exit_current_task() };
    loop {
        let _ = yarm_user_rt::syscall::yield_now();
    }
}

// The kernel starts a thread with its 16-byte-aligned stack top in `rsp`. A Rust function on
// x86_64 expects to be entered by a `call` (`rsp ≡ 8 mod 16`); this trampoline makes that call
// (as init's fd witness does). AArch64 and RISC-V enter directly.
#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    ".globl vr1_settle_thread_trampoline",
    "vr1_settle_thread_trampoline:",
    "call {body}",
    "ud2",
    body = sym thread_body,
);
#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    fn vr1_settle_thread_trampoline() -> !;
}

fn thread_entry() -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        vr1_settle_thread_trampoline as *const () as usize
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        thread_body as *const () as usize
    }
}

/// The second role: declare, spawn the thread, wait for it without receiving.
fn second(vfs: u64, reply_ep: u64, calls: u64, start_at: u64, hs: Option<Handshake>) -> [u64; 8] {
    yarm_user_rt::user_log!("NR6_SETTLE_ROLE role=second_parent");
    W_VFS.store(vfs, SeqCst);
    W_REPLY.store(reply_ep, SeqCst);
    W_CALLS.store(calls, SeqCst);
    W_START.store(start_at, SeqCst);
    W_HANDSHAKE.store(hs.map_or(0, |h| h.va as u64), SeqCst);
    let stack = core::ptr::addr_of_mut!(W_STACK) as usize;
    let tls = core::ptr::addr_of_mut!(W_TLS) as usize;
    let top = (stack + STACK_BYTES) & !0xF;
    // SAFETY: a valid entry; the static stack and TLS outlive the thread, which exits.
    let Ok(tid) = (unsafe { yarm_user_rt::syscall::spawn_thread(tls, top, thread_entry()) }) else {
        return [ROLE_SECOND, 0, 0, 0, 0, 0, 0, 0];
    };
    let deadline = now_ns().saturating_add(THREAD_WAIT_NS);
    let tick = Timespec::from_ns(10_000_000);
    while W_DONE.load(SeqCst) == 0 && now_ns() < deadline {
        let _ = yarm_user_rt::syscall::nanosleep(&tick, None);
    }
    let c = W_COUNTS.each_ref().map(|a| a.load(SeqCst));
    [ROLE_SECOND, c[0], c[1], c[2], c[3], tid, 1, 0]
}

/// Serve init's [`VR1_OP_SETTLE_PAIR`] `[role, calls, start_at]` (`vfs`: the client's transferred
/// VFS SEND capability; `reply_ep`: its own endpoint). Init sends the handshake page right after
/// both requests; the client maps it before it calls, and releases it before it answers.
pub fn serve(vfs: Option<u64>, reply_ep: u64, received: &ReceivedMessage) {
    let [role, calls, start_at] = words(received.message.as_slice());
    let page = Handshake::receive(reply_ep);
    let hs = page.map(|(h, _)| h);
    let out = match (vfs, role) {
        (Some(vfs), ROLE_FIRST) => {
            yarm_user_rt::user_log!("NR6_SETTLE_ROLE role=first");
            sleep_until(start_at);
            let c = first_calls(vfs, reply_ep, calls, hs);
            [ROLE_FIRST, c[0], c[1], c[2], c[3], 0, 0, 0]
        }
        (Some(vfs), ROLE_SECOND) => second(vfs, reply_ep, calls, start_at, hs),
        _ => [role, 0, 0, 0, 1, 0, 0, 0],
    };
    // The second's thread may still hold the page if its parent stopped waiting for it.
    let thread_clear = role != ROLE_SECOND || out[6] == 0 || W_DONE.load(SeqCst) != 0;
    if let Some((_, cap)) = page.filter(|_| thread_clear) {
        Handshake::release(cap);
    }
    if let Some(r) = received.reply_cap {
        reply(r, &out);
    }
}
