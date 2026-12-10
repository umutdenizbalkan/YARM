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
//!   reply endpoint. After each answered call the thread stays runnable on CPU 1 for a bounded
//!   pause ([`SECOND_PAUSE_NS`]) before its next call, yielding throughout, so it is between
//!   calls (not awaiting a reply) for most of its run. The kernel pairs the first only with a
//!   second that is between calls: a second awaiting VFS's reply cannot call while the first
//!   holds VFS's receive, and in pre-qual-3d the second was awaiting a reply at all 31 logged
//!   `second_busy` checks. Yielding, never spinning, keeps CPU 1 free for VFS's own CPU-1 worker
//!   (pre-qual-3c). Meanwhile the service thread receives nothing and only sleeps until the
//!   thread is done, so every reply on that endpoint belongs to the thread.
//!
//! Both answer init `[role, requests, ok, bad, errs, thread_tid, spawned, 0]`. A call is `ok`
//! when VFS answered the fixture file's size, so a call answered twice or never shows up in the
//! counts. The kernel proves the probe's own operation; the counts prove the callers' side.
//! Neither role changes production placement or the syscall ABI: the declarations are ordinary
//! NR 15 debug-log lines, and only the witness kernel reads them.

use super::{VP1_FILE_LEN, VP1_FILE_PATHS, statx_size};
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};
use yarm_user_rt::ipc::Message;
use yarm_user_rt::syscall::{ReceivedMessage, Timespec};

pub const VR1_OP_SETTLE_PAIR: u16 = 0x7610;
pub const ROLE_FIRST: u64 = 0;
pub const ROLE_SECOND: u64 = 1;
/// The second's calls. The kernel bounds the probe's pairings at 16 (`MAX_ATTEMPTS`).
pub const SECOND_CALLS: u64 = 64;
/// How long the second's thread stays runnable after each answered call, before its next one.
pub const SECOND_PAUSE_NS: u64 = 40_000_000;
/// A bound on the pause's yields, in case the clock cannot be read.
const PAUSE_MAX_YIELDS: u64 = 1_000_000;
/// The first's calls: enough to keep calling while the second's attempts run.
pub const FIRST_CALLS: u64 = 256;
/// How long the service thread waits for its thread before answering without it.
const THREAD_WAIT_NS: u64 = 600_000_000_000;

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

/// Stay runnable for `ns`: yield (so this CPU's other tasks run) until the time has passed.
fn pause_runnable(ns: u64) {
    let until = now_ns().saturating_add(ns);
    let mut yields = 0;
    while ns != 0 && yields < PAUSE_MAX_YIELDS && now_ns() < until {
        let _ = yarm_user_rt::syscall::yield_now();
        yields += 1;
    }
}

/// `[requests, ok, bad, errs]` of `calls` STATX calls of fixture file `file` through VFS, with a
/// runnable pause of `pause_ns` after each.
fn statx_calls(vfs: u64, reply_ep: u64, file: usize, calls: u64, pause_ns: u64) -> [u64; 4] {
    let mut c = [0u64; 4];
    for _ in 0..calls {
        // SAFETY: the transferred VFS SEND capability and this process's own endpoint.
        let r = unsafe { yarm_user_rt::vfs_client::vfs_statx(vfs, reply_ep, VP1_FILE_PATHS[file]) };
        c[0] += 1;
        match r {
            Ok(v) if statx_size(v) == VP1_FILE_LEN as u64 => c[1] += 1,
            Ok(_) => c[2] += 1,
            Err(_) => c[3] += 1,
        }
        pause_runnable(pause_ns);
    }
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

extern "C" fn thread_body() -> ! {
    sleep_until(W_START.load(SeqCst));
    let c = statx_calls(
        W_VFS.load(SeqCst),
        W_REPLY.load(SeqCst),
        1,
        W_CALLS.load(SeqCst),
        SECOND_PAUSE_NS,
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
fn second(vfs: u64, reply_ep: u64, calls: u64, start_at: u64) -> [u64; 8] {
    yarm_user_rt::user_log!("NR6_SETTLE_ROLE role=second_parent");
    W_VFS.store(vfs, SeqCst);
    W_REPLY.store(reply_ep, SeqCst);
    W_CALLS.store(calls, SeqCst);
    W_START.store(start_at, SeqCst);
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
/// VFS SEND capability; `reply_ep`: its own endpoint).
pub fn serve(vfs: Option<u64>, reply_ep: u64, received: &ReceivedMessage) {
    let [role, calls, start_at] = words(received.message.as_slice());
    let out = match (vfs, role) {
        (Some(vfs), ROLE_FIRST) => {
            yarm_user_rt::user_log!("NR6_SETTLE_ROLE role=first");
            sleep_until(start_at);
            let c = statx_calls(vfs, reply_ep, 0, calls, 0);
            [ROLE_FIRST, c[0], c[1], c[2], c[3], 0, 0, 0]
        }
        (Some(vfs), ROLE_SECOND) => second(vfs, reply_ep, calls, start_at),
        _ => [role, 0, 0, 0, 1, 0, 0, 0],
    };
    if let Some(r) = received.reply_cap {
        reply(r, &out);
    }
}
