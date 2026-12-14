// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan
//! VFS-PERF1 — the VFS benchmark driver (init, `vfs-perf-witness`, default off).
//!
//! What an ordinary client pays to use the resident synchronous VFS, measured on the production
//! path: client process → VFS (NR 6) → ramfs (NR 6) → back (NR 7, NR 7), through the production
//! `vfs_client` wrappers. Runs after the whole boot chain, so nothing else is starting.
//!
//! Setup: a second `ramfs_srv` mounted at `/ram/b/` (the healthy mount B; the ordinary instance at
//! `/ram/` is backend A), and [`CLIENTS`] more `ramfs_srv` processes turned into clients
//! (`VP1_OP_CLIENT_SETUP`: init transfers its VFS SEND capability). Each client is its own
//! process with its own endpoint, so clients call VFS concurrently without sharing a reply
//! endpoint. See `yarm_fs_servers::ramfs::perf_witness` for the client and hold roles.
//!
//! The workload is fixed before qualification (the constants below and the fixture there):
//!
//! * [`ROUNDS`] rounds; in each, for each kind (STATX of a fixture file — the metadata operation —
//!   then byte-checked [`VP1_READ_LEN`]-byte READs of a fixture file):
//!   * single: client 0 alone;
//!   * concurrent: all [`CLIENTS`] clients, released together at an absolute CLOCK_MONOTONIC
//!     instant [`START_DELAY_NS`] ahead, each on its own file.
//!
//!   Every client does [`VP1_WARMUP`] untimed operations, then [`VP1_SAMPLES`] timed ones. Init
//!   brackets each phase with `VP1_PHASE_BEGIN` / `VP1_PHASE_END` (VFS's counters before and
//!   after, every client's summary), then asks each client to log its raw samples (`VP1_S`).
//!   Nothing is logged by any process of the benchmark while a phase runs.
//! * [`BLOCK_REPS`] cross-mount blocking repetitions: client 1 alone on mount B (unloaded), then
//!   client 0's STATX of the hold path parks at backend A (acknowledged to init), client 1's
//!   STATX of mount B is issued while A holds, init releases A directly [`HOLD_NS`] later, and
//!   every timestamp is reported (`VP1_BLOCK`).
//!
//! VFS-SESSION1 adds the cross-mount progress witness, after PERF1's blocking repetitions:
//!
//! * [`PROGRESS_REPS`] held repetitions (`VS1_PROGRESS`): client 0's STATX of the hold path parks
//!   at backend A (A acknowledges to init); client 1's STATX of mount B and client 2's fresh
//!   OPEN+CLOSE of mount B's file are then issued. Init, the coordinator, releases A only after it
//!   has observed both B completions, or after [`WATCHDOG_NS`] (recorded as a failure). Mount B's
//!   own OPENAT/STATX counts, read directly from B before and after, show the OPEN reached B.
//! * [`PROGRESS_REPS`] full-queue repetitions (`VS1_FULL`): A acknowledges a STATX init sends it
//!   directly, then stops receiving for `VS1_STALL_NS`; init fills A's endpoint with timed NR 1
//!   frames until one times out (the queue is provably full); client 0's STATX of an ordinary A
//!   file then parks VFS's sender to A on that full queue (VFS's counters: a backend send with no
//!   return); B's STATX and OPEN must complete before A's stall ends. A then drains by itself.
//! * After each, a fresh STATX of an ordinary mount-A file (`VS1_RECOVERY`).
//! * [`ABANDON_ROUNDS`] abandon rounds (`VS1_ABANDON`, F16): A holds client 0's request, which
//!   client 0 abandons after [`ABANDON_TIMEOUT_NS`] (its receive deadline settles the reply
//!   record); clients 1 and 2 each send [`ABANDON_PER_CLIENT`] more mount-A requests and abandon
//!   each the same way; init then releases A, so VFS delivers every late completion to a settled
//!   record. Then one exit round: two fresh clients send a request each and exit with it
//!   outstanding. The kernel ledger at init's NR 22 probe (`VS1_LEDGER_CNODE`, before and after
//!   each round) gives VFS's occupied CNode slots: refused replies must not grow them.
//!
//! Every bound of the progress, abandon and direct witnesses is stretched by [`TIME_SCALE`] in an
//! instrumented (verbose) image, where each kernel line goes through the serial console; a quiet
//! image (`console-quiet`) uses them as written (`VS1_PROGRESS_BEGIN time_scale=`).
//!
//! The verdict is scripts/grade-vfs-perf.py; init's own `VP1_SEAL` covers only what init can see.

use yarm_fs_servers::ramfs::perf_witness::{
    VP1_FILE_LEN, VP1_HOLD_VALUE, VP1_KIND_CAL, VP1_KIND_OPEN, VP1_KIND_READ, VP1_KIND_STATX,
    VP1_OP_CLIENT_SETUP, VP1_OP_DUMP, VP1_OP_HOLD_ARM, VP1_OP_HOLD_RELEASE, VP1_OP_ONESHOT,
    VP1_OP_PING, VP1_OP_RUN, VP1_OP_VFS_COUNTERS, VP1_READ_LEN, VP1_SAMPLES, VP1_TARGET_B,
    VP1_TARGET_HOLD, VP1_WARMUP, VS1_HOLD_MODE_RECEIVING, VS1_HOLD_MODE_STALL, VS1_OP_COUNTS,
    VS1_OP_FLOOD, VS1_STALL_BASE_NS, VS1_TARGET_A, VS1_TARGET_B_OPEN, vs1_image_time_scale,
};
use yarm_user_rt::ipc::Message;

pub const CLIENTS: usize = 3;
/// Benchmark rounds. The NR 6 settlement witness (`nr6-settle-witness`) runs one: its directed
/// placement spreads every participant over both CPUs, which makes each request several times
/// slower, and it is a correctness witness — its numbers are not measurements. The grader reads
/// the same choice from the image's features (`workload_for`).
pub const ROUNDS: u64 = if cfg!(feature = "nr6-settle-witness") {
    1
} else {
    3
};
pub const BLOCK_REPS: u64 = 3;
/// How long backend A holds the request after client 1's mount-B request was issued.
pub const HOLD_NS: u64 = 300_000_000;
/// Concurrent phases start this far after init sends the last RUN.
pub const START_DELAY_NS: u64 = 20_000_000;
/// VFS-SESSION1: repetitions of each progress variant.
pub const PROGRESS_REPS: u64 = 3;
/// 1 on the quiet benchmark console, `VS1_VERBOSE_TIME_SCALE` in an instrumented image: every
/// progress, abandon and direct-witness bound below is stretched by it (see `vs1_time_scale`).
pub const TIME_SCALE: u64 = vs1_image_time_scale(
    cfg!(feature = "console-quiet"),
    cfg!(feature = "nr6-settle-witness"),
);
/// A's stall as ramfs computes it in the same image (same feature list, same scale).
pub const STALL_NS: u64 = VS1_STALL_BASE_NS * TIME_SCALE;
/// The coordinator's bound on mount B's two operations while A is held or stalled: from A's
/// acknowledgement (held) or from the moment A's queue is proven full (full-queue). In the
/// full-queue variant it is also cut short [`STALL_MARGIN_NS`] before A's stall ends, so B must
/// finish while A is still not receiving whatever the fill took.
pub const WATCHDOG_NS: u64 = 1_000_000_000 * TIME_SCALE;
/// How long before the end of A's stall the full-queue bound closes at the latest.
pub const STALL_MARGIN_NS: u64 = 200_000_000 * TIME_SCALE;
/// At most this many flood frames (A's endpoint holds fewer).
pub const FLOOD_MAX: u32 = 256;
/// Bound on every other wait of the progress witness.
const SETTLE_NS: u64 = 5_000_000_000 * TIME_SCALE;
/// VFS-SESSION1 (F16): abandon rounds, each client's requests per round, and how long a client
/// waits for a reply before abandoning it.
pub const ABANDON_ROUNDS: u64 = 3;
pub const ABANDON_PER_CLIENT: u64 = 3;
pub const ABANDON_TIMEOUT_NS: u64 = 50_000_000 * TIME_SCALE;
/// The exit round's held client X: its receive deadline, after which it exits. It must outlast
/// VFS's dispatch of X's request to the held mount (a verbose RISC-V image takes longer than 20 ms
/// to get there, and X's request then never reaches A).
pub const EXIT_DEADLINE_NS: u64 = 20_000_000 * TIME_SCALE;
/// The exit round's wait for Y's request to queue behind X's before A is released.
pub const EXIT_QUEUE_WAIT_NS: u64 = 100_000_000 * TIME_SCALE;
/// `Bench::settle_vfs`'s poll period: VFS is idle when its counters do not move across one period.
pub const SETTLE_POLL_NS: u64 = 50_000_000 * TIME_SCALE;
use yarm_fs_servers::ramfs::perf_witness::VS1_OP_ABANDON;

/// The kernel ledger at init's refused `CapRelinquish(0)` (VS1_LEDGER lines), then the tag.
/// One F16 ledger checkpoint: `counters` is the settled VFS counter snapshot taken just before,
/// whose eighth word is VFS's parked grant releases (slots it holds until its next request).
fn checkpoint(tag: &str, round: u64, counters: &[u64; 8]) {
    let r = yarm_user_rt::syscall::cap_relinquish(0);
    yarm_user_rt::user_log!(
        "VS1_CHECKPOINT tag={} round={} probe={} vfs_parked={}",
        tag,
        round,
        if r.is_err() { "refused" } else { "ok" },
        counters[7]
    );
}
const CLOCK_MONOTONIC: usize = 1;

fn now_ns() -> u64 {
    yarm_user_rt::syscall::clock_gettime(CLOCK_MONOTONIC)
        .ok()
        .and_then(|t| t.as_ns())
        .unwrap_or(0)
}

fn sleep_ns(ns: u64) {
    let _ = yarm_user_rt::syscall::nanosleep(&yarm_user_rt::syscall::Timespec::from_ns(ns), None);
}

fn msg(op: u16, w: &[u64]) -> Option<Message> {
    let mut buf = [0u8; 64];
    for (i, v) in w.iter().enumerate().take(8) {
        buf[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
    }
    Message::with_header(0, op, 0, None, &buf[..w.len().min(8) * 8]).ok()
}

fn words(p: &[u8]) -> [u64; 8] {
    let mut out = [0u64; 8];
    for (i, w) in out.iter_mut().enumerate() {
        if let Some(b) = p.get(i * 8..i * 8 + 8) {
            let mut a = [0u8; 8];
            a.copy_from_slice(b);
            *w = u64::from_le_bytes(a);
        }
    }
    out
}

#[path = "vs1_direct.rs"]
mod direct;
// VFS-RING1: the queue-pair witness (`vfs-ring-witness`).
#[cfg(feature = "vfs-ring-witness")]
#[path = "vr1_ring.rs"]
mod ring;

struct Bench {
    vfs: u64,
    vfs_tid: u64,
    reply: u64,
    clients: [(u64, u64); CLIENTS],
    a_tid: u64,
    a_send: u64,
    b_tid: u64,
    b_send: u64,
    fails: u32,
}

const NONE8: Option<[u64; 8]> = None;

impl Bench {
    fn check(&mut self, name: &str, ok: bool) {
        if !ok {
            yarm_user_rt::user_log!("VP1_CHECK name={} ok=0", name);
            self.fails += 1;
        }
    }

    /// NR 6 to `cap` with init's reply endpoint; the reply is collected by [`Self::collect`].
    fn call(&self, cap: u64, op: u16, w: &[u64]) -> bool {
        let Some(m) = msg(op, w) else {
            return false;
        };
        // SAFETY: init's own SEND capability and its own reply endpoint.
        unsafe { yarm_user_rt::syscall::ipc_call(cap, self.reply, &m) }.is_ok()
    }

    /// Receive one reply per entry of `from` (sender TIDs, any order); `None` for a sender that
    /// did not answer within the bound.
    fn collect<const N: usize>(&self, from: [u64; N]) -> [Option<[u64; 8]>; N] {
        let mut out = [None; N];
        let mut got = 0;
        let mut strays = 0;
        while got < N && strays < 16 {
            // SAFETY: init's own reply endpoint.
            match unsafe { yarm_user_rt::syscall::ipc_recv_v2(self.reply) } {
                Ok(Some(r)) => {
                    match from
                        .iter()
                        .enumerate()
                        .position(|(i, t)| *t == r.sender_tid && out[i].is_none())
                    {
                        Some(i) => {
                            out[i] = Some(words(r.message.as_slice()));
                            got += 1;
                        }
                        None => {
                            strays += 1;
                            yarm_user_rt::user_log!(
                                "VP1_STRAY_REPLY sender_tid={} len={}",
                                r.sender_tid,
                                r.message.len
                            );
                        }
                    }
                }
                _ => strays += 1,
            }
        }
        out
    }

    /// Like [`Self::collect`], but never past `deadline` (CLOCK_MONOTONIC): fills the entries of
    /// `out` that are still `None`, matching `from` by sender TID; strays are logged and skipped.
    fn collect_until(&self, from: &[u64], out: &mut [Option<[u64; 8]>], deadline: u64) {
        loop {
            let pending = out.iter().filter(|o| o.is_none()).count();
            let now = now_ns();
            if pending == 0 || now >= deadline {
                return;
            }
            let ticks = yarm_user_rt::syscall::ticks_covering_ns(deadline - now);
            // SAFETY: init's own reply endpoint.
            match unsafe { yarm_user_rt::syscall::ipc_recv_v2_timeout_quiet(self.reply, ticks) } {
                Ok(Some(r)) => match from
                    .iter()
                    .enumerate()
                    .position(|(i, t)| *t == r.sender_tid && out[i].is_none())
                {
                    Some(i) => out[i] = Some(words(r.message.as_slice())),
                    None => yarm_user_rt::user_log!(
                        "VP1_STRAY_REPLY sender_tid={} len={}",
                        r.sender_tid,
                        r.message.len
                    ),
                },
                Ok(None) => {}
                Err(_) => return,
            }
        }
    }

    fn vfs_counters(&mut self) -> [u64; 8] {
        if !self.call(self.vfs, VP1_OP_VFS_COUNTERS, &[]) {
            return [u64::MAX; 8];
        }
        // The first query learns VFS's TID (its reply is the only one outstanding then); later
        // ones match it, so a late answer cannot be taken for another's.
        if self.vfs_tid == 0 {
            // SAFETY: init's own reply endpoint.
            return match unsafe { yarm_user_rt::syscall::ipc_recv_v2(self.reply) } {
                Ok(Some(r)) => {
                    self.vfs_tid = r.sender_tid;
                    words(r.message.as_slice())
                }
                _ => [u64::MAX; 8],
            };
        }
        let mut out = [NONE8];
        self.collect_until(&[self.vfs_tid], &mut out, now_ns() + SETTLE_NS);
        out[0].unwrap_or([u64::MAX; 8])
    }

    /// An instance's `[openat, statx, stalled_until]` (`VS1_OP_COUNTS`), asked directly.
    fn counts(&self, send: u64, tid: u64) -> Option<[u64; 8]> {
        if !self.call(send, VS1_OP_COUNTS, &[]) {
            return None;
        }
        let mut out = [NONE8];
        self.collect_until(&[tid], &mut out, now_ns() + SETTLE_NS);
        out[0]
    }

    /// A fresh STATX of an ordinary mount-A file through VFS, after A has drained.
    fn recovery(&mut self, rep: u64, mode: &str) {
        let c0 = self.clients[0].0;
        let sent = self.oneshot(0, VS1_TARGET_A);
        let mut out = [NONE8];
        self.collect_until(&[c0], &mut out, now_ns() + SETTLE_NS);
        let r = out[0].unwrap_or([u64::MAX; 8]);
        yarm_user_rt::user_log!(
            "VS1_RECOVERY rep={} mode={} sent={} issue={} done={} lat={} status={}",
            rep,
            mode,
            sent as u8,
            r[0],
            r[1],
            r[1].wrapping_sub(r[0]),
            r[2]
        );
        self.check("recovery_a_ok", sent && r[2] == 0);
    }

    /// Wait until VFS's counters stop moving (every late completion delivered or refused).
    fn settle_vfs(&mut self) -> [u64; 8] {
        let mut prev = self.vfs_counters();
        for _ in 0..40 {
            sleep_ns(SETTLE_POLL_NS);
            let now = self.vfs_counters();
            // The query itself is neither counted nor logged by VFS, so equal counters mean idle.
            if now == prev {
                return now;
            }
            prev = now;
        }
        prev
    }

    /// One timeout-abandon round (F16): late completions to settled records.
    fn abandon_round(&mut self, round: u64) {
        let (c0, c1, c2) = (self.clients[0].0, self.clients[1].0, self.clients[2].0);
        let before = self.vfs_counters();
        let armed = self.call(self.a_send, VP1_OP_HOLD_ARM, &[VS1_HOLD_MODE_RECEIVING]);
        let s0 = self.call(
            self.clients[0].1,
            VS1_OP_ABANDON,
            &[VP1_TARGET_HOLD, 1, ABANDON_TIMEOUT_NS, 0],
        );
        // [A's acknowledgement, client 0]
        let mut r0 = [NONE8; 2];
        self.collect_until(&[self.a_tid, c0], &mut r0, now_ns() + SETTLE_NS);
        let s1 = self.call(
            self.clients[1].1,
            VS1_OP_ABANDON,
            &[VS1_TARGET_A, ABANDON_PER_CLIENT, ABANDON_TIMEOUT_NS, 0],
        );
        let s2 = self.call(
            self.clients[2].1,
            VS1_OP_ABANDON,
            &[VS1_TARGET_A, ABANDON_PER_CLIENT, ABANDON_TIMEOUT_NS, 0],
        );
        let mut r12 = [NONE8; 2];
        self.collect_until(&[c1, c2], &mut r12, now_ns() + SETTLE_NS);
        let released = self.call(self.a_send, VP1_OP_HOLD_RELEASE, &[]);
        let mut rel = [NONE8];
        self.collect_until(&[self.a_tid], &mut rel, now_ns() + SETTLE_NS);
        let after = self.settle_vfs();
        checkpoint("abandon", round, &after);
        let sum = |i: usize| {
            [r0[1], r12[0], r12[1]]
                .iter()
                .map(|r| r.map(|w| w[i]).unwrap_or(0))
                .sum::<u64>()
        };
        yarm_user_rt::user_log!(
            "VS1_ABANDON round={} mode=timeout sent={} timed_out={} busy={} other={} acked={} released={} vfs_nr7={} vfs_backend_calls={}",
            round,
            sum(3),
            sum(0),
            sum(1),
            sum(2),
            r0[0].is_some() as u8,
            rel[0].map(|w| w[1]).unwrap_or(0),
            after[4].wrapping_sub(before[4]),
            after[2].wrapping_sub(before[2])
        );
        self.check(
            "abandon_protocol",
            armed
                && s0
                && s1
                && s2
                && released
                && r0.iter().all(|x| x.is_some())
                && r12.iter().all(|x| x.is_some())
                && rel[0].is_some_and(|w| w[1] == 1),
        );
        self.check("abandon_outcomes", sum(0) >= 1 && sum(2) == 0);
    }

    /// The exit round (F16): two fresh clients each leave a request outstanding and exit.
    fn abandon_exit(&mut self, pm_send: u64, pm_recv: u64) {
        let mut fresh = [(0u64, 0u64); 2];
        for (i, f) in fresh.iter_mut().enumerate() {
            let Some(s) = super::spawn_v5_cap(pm_send, pm_recv, 11, [0, 0, 0, 0], 1) else {
                self.check("abandon_exit_spawn", false);
                return;
            };
            *f = s;
            let Ok(setup) = Message::with_header(
                0,
                VP1_OP_CLIENT_SETUP,
                Message::FLAG_CAP_TRANSFER,
                Some(self.vfs),
                &(10 + i as u64).to_le_bytes(),
            ) else {
                return;
            };
            // SAFETY: init's SEND capability to the new client; a real transfer of init's copy.
            let ok = unsafe { yarm_user_rt::syscall::ipc_send(s.1, &setup) }.is_ok();
            self.check("abandon_exit_setup", ok);
        }
        let settled = self.settle_vfs();
        checkpoint("abandon_exit_before", 0, &settled);
        let armed = self.call(self.a_send, VP1_OP_HOLD_ARM, &[VS1_HOLD_MODE_RECEIVING]);
        // X: the held request, abandoned by its deadline, then X exits.
        let sx = self.call(
            fresh[0].1,
            VS1_OP_ABANDON,
            &[VP1_TARGET_HOLD, 1, EXIT_DEADLINE_NS, 1],
        );
        let mut rx = [NONE8; 2];
        self.collect_until(&[self.a_tid, fresh[0].0], &mut rx, now_ns() + SETTLE_NS);
        // Y: a mount-A request queued behind X's, and Y exits at once (no deadline: the exit
        // settles the record).
        let sy = self.call(fresh[1].1, VS1_OP_ABANDON, &[VS1_TARGET_A, 1, 0, 1]);
        let mut ry = [NONE8];
        self.collect_until(&[fresh[1].0], &mut ry, now_ns() + SETTLE_NS);
        sleep_ns(EXIT_QUEUE_WAIT_NS);
        let released = self.call(self.a_send, VP1_OP_HOLD_RELEASE, &[]);
        let mut rel = [NONE8];
        self.collect_until(&[self.a_tid], &mut rel, now_ns() + SETTLE_NS);
        let settled = self.settle_vfs();
        checkpoint("abandon_exit", 0, &settled);
        yarm_user_rt::user_log!(
            "VS1_ABANDON round=exit mode=exit x_tid={} y_tid={} x_sent={} y_sent={} acked={} released={}",
            fresh[0].0,
            fresh[1].0,
            rx[1].map(|w| w[3]).unwrap_or(0),
            ry[0].map(|w| w[3]).unwrap_or(0),
            rx[0].is_some() as u8,
            rel[0].map(|w| w[1]).unwrap_or(0)
        );
        self.check(
            "abandon_exit_protocol",
            armed && sx && sy && released && rx.iter().all(|x| x.is_some()) && ry[0].is_some(),
        );
    }

    /// The held variant: A holds client 0's request; B's STATX and fresh OPEN must complete before
    /// the coordinator releases A.
    fn progress_held(&mut self, rep: u64) {
        let (c0, c1, c2) = (self.clients[0].0, self.clients[1].0, self.clients[2].0);
        let before = self.counts(self.b_send, self.b_tid);
        let armed = self.call(self.a_send, VP1_OP_HOLD_ARM, &[VS1_HOLD_MODE_RECEIVING]);
        let a_sent = self.oneshot(0, VP1_TARGET_HOLD);
        let mut ack = [NONE8];
        self.collect_until(&[self.a_tid], &mut ack, now_ns() + SETTLE_NS);
        let t_ack = now_ns();
        let s1 = self.oneshot(1, VP1_TARGET_B);
        let s2 = self.oneshot(2, VS1_TARGET_B_OPEN);
        let mut r = [NONE8; 4];
        self.collect_until(&[c1, c2], &mut r[..2], t_ack + WATCHDOG_NS);
        let t_observed = now_ns();
        let b_done = r[0].is_some() && r[1].is_some();
        let after = self.counts(self.b_send, self.b_tid);
        if !b_done {
            yarm_user_rt::user_log!(
                "VS1_WATCHDOG rep={} mode=held statx_done={} open_done={} waited_ns={}",
                rep,
                r[0].is_some() as u8,
                r[1].is_some() as u8,
                t_observed - t_ack
            );
        }
        // The coordinator's release: only now, after B's completions (or the watchdog).
        let t_release = now_ns();
        let released = self.call(self.a_send, VP1_OP_HOLD_RELEASE, &[]);
        // [c1, c2, A's release answer, c0]
        let mut rest = [r[0], r[1], NONE8, NONE8];
        self.collect_until(&[c1, c2, self.a_tid, c0], &mut rest, now_ns() + SETTLE_NS);
        let [b1, b2, rel, a] = rest.map(|x| x.unwrap_or([u64::MAX; 8]));
        let d = |i: usize| match (before, after) {
            (Some(x), Some(y)) => y[i].wrapping_sub(x[i]),
            _ => u64::MAX,
        };
        let b_before_release = b_done && b1[1] < t_release && b2[1] < t_release;
        yarm_user_rt::user_log!(
            "VS1_PROGRESS_T rep={} part=1 mode=held a_issue={} a_at_backend={} b_statx_issue={} b_statx_done={}",
            rep,
            a[0],
            ack[0].map(|w| w[0]).unwrap_or(0),
            b1[0],
            b1[1]
        );
        yarm_user_rt::user_log!(
            "VS1_PROGRESS_T rep={} part=2 b_open_issue={} b_open_done={} release={} a_done={}",
            rep,
            b2[0],
            b2[1],
            t_release,
            a[1]
        );
        yarm_user_rt::user_log!(
            "VS1_PROGRESS_D rep={} part=1 mode=held statx_status={} open_status={} open_fd={} b_openat_delta={} b_statx_delta={}",
            rep,
            b1[2],
            b2[2],
            b2[3],
            d(0),
            d(1)
        );
        yarm_user_rt::user_log!(
            "VS1_PROGRESS_D rep={} part=2 b_before_release={} watchdog={} a_status={} a_value={}",
            rep,
            b_before_release as u8,
            (!b_done) as u8,
            a[2],
            a[3]
        );
        self.check(
            "progress_protocol",
            armed && a_sent && ack[0].is_some() && s1 && s2 && released && rel[1] == 1,
        );
        self.check(
            "progress_b",
            b_before_release && b1[2] == 0 && b2[2] == 0 && d(0) == 1 && d(1) == 1,
        );
        self.check("progress_a", a[2] == 0 && a[3] == VP1_HOLD_VALUE);
        self.recovery(rep, "held");
    }

    /// The full-queue variant: A stalls without receiving, its endpoint is filled, and VFS's
    /// sender to A parks on it; B must still complete before A's stall ends.
    fn progress_full(&mut self, rep: u64) {
        let (c0, c1, c2) = (self.clients[0].0, self.clients[1].0, self.clients[2].0);
        let before = self.counts(self.b_send, self.b_tid);
        let armed = self.call(self.a_send, VP1_OP_HOLD_ARM, &[VS1_HOLD_MODE_STALL]);
        // Init's own STATX of the hold path, straight to A: A acknowledges, then stops receiving.
        let direct = yarm_ipc_abi::vfs_abi::StatxInlinePath {
            dirfd: 0,
            flags: 0,
            mask_or_buf: 0,
            path: yarm_fs_servers::ramfs::perf_witness::VP1_HOLD_PATH,
        }
        .encode()
        .and_then(|(b, n)| {
            Message::with_header(0, yarm_ipc_abi::vfs_abi::VFS_OP_STATX, 0, None, &b[..n]).ok()
        })
        // SAFETY: init's SEND capability to A and init's own reply endpoint.
        .is_some_and(|m| {
            unsafe { yarm_user_rt::syscall::ipc_call(self.a_send, self.reply, &m) }.is_ok()
        });
        let mut ack = [NONE8];
        self.collect_until(&[self.a_tid], &mut ack, now_ns() + SETTLE_NS);
        let t_ack = now_ns();
        // Fill A's endpoint: timed NR 1 until one times out.
        let mut accepted = 0u32;
        let mut full = false;
        let mut other_err = 0u32;
        if let Some(f) = msg(VS1_OP_FLOOD, &[]) {
            while accepted < FLOOD_MAX {
                // SAFETY: init's SEND capability to A.
                match unsafe { yarm_user_rt::syscall::ipc_send_timeout_ticks(self.a_send, &f, 1) } {
                    Ok(()) => accepted += 1,
                    Err(
                        yarm_user_rt::syscall::SyscallError::TimedOut
                        | yarm_user_rt::syscall::SyscallError::WouldBlock,
                    ) => {
                        full = true;
                        break;
                    }
                    Err(_) => {
                        other_err += 1;
                        break;
                    }
                }
            }
        }
        let t_full = now_ns();
        // Client 0 → VFS → A: VFS's sender to A parks on the full endpoint.
        let s0 = self.oneshot(0, VS1_TARGET_A);
        let t_s0 = now_ns();
        // VFS's sender to A must be seen parked in NR 6 before B is asked: read VFS's counters until
        // it shows (backend sends begun minus returned), at most until half of B's window has gone.
        // On a quiet console the first read sees it; through a slow serial console client 0's
        // request can still be on its way to the lane (VFS-SESSION1 dev k2dev5-riscv64, verbose).
        let mut vc = [NONE8];
        let mut vq = false;
        let (mut t_vq0, mut t_vq1, mut reads) = (0, 0, 0u32);
        let reads_until = t_full + WATCHDOG_NS / 2;
        loop {
            sleep_ns(20_000_000);
            vc = [NONE8];
            t_vq0 = now_ns();
            vq = self.call(self.vfs, VP1_OP_VFS_COUNTERS, &[]);
            t_vq1 = now_ns();
            self.collect_until(
                &[self.vfs_tid],
                &mut vc,
                now_ns() + 200_000_000 * TIME_SCALE,
            );
            reads += 1;
            let parked = vc[0].is_some_and(|w| w[2].wrapping_sub(w[3]) != 0);
            // Stop on the first unanswered read too: at most one reply stays outstanding (below).
            if parked || !vq || vc[0].is_none() || now_ns() >= reads_until {
                break;
            }
        }
        let t_vq2 = now_ns();
        yarm_user_rt::user_log!(
            "VS1_FULL_STEPS rep={} s0_ms={} vq_send_ms={} vq_reply_ms={} vq_answered={} reads={}",
            rep,
            t_s0.saturating_sub(t_full) / 1_000_000,
            t_vq1.saturating_sub(t_vq0) / 1_000_000,
            t_vq2.saturating_sub(t_vq1) / 1_000_000,
            vc[0].is_some() as u8,
            reads
        );
        // Backend sends begun minus backend sends returned: senders parked in NR 6 now.
        let in_send = vc[0].map(|w| w[2].wrapping_sub(w[3])).unwrap_or(u64::MAX);
        let s1 = self.oneshot(1, VP1_TARGET_B);
        let s2 = self.oneshot(2, VS1_TARGET_B_OPEN);
        let mut r = [NONE8; 2];
        let bound = (t_full + WATCHDOG_NS).min((t_ack + STALL_NS).saturating_sub(STALL_MARGIN_NS));
        self.collect_until(&[c1, c2], &mut r, bound);
        let t_observed = now_ns();
        let b_done = r[0].is_some() && r[1].is_some();
        let after = self.counts(self.b_send, self.b_tid);
        if !b_done {
            yarm_user_rt::user_log!(
                "VS1_WATCHDOG rep={} mode=full statx_done={} open_done={} waited_ns={}",
                rep,
                r[0].is_some() as u8,
                r[1].is_some() as u8,
                t_observed - t_ack
            );
        }
        // A drains by itself after its stall: client 0 completes; then the coordinator answers
        // init's own held STATX. [c1, c2, c0, VFS's counters if still owed]
        let mut rest = [r[0], r[1], NONE8, if vq { vc[0] } else { Some([0; 8]) }];
        let vt = self.vfs_tid;
        self.collect_until(&[c1, c2, c0, vt], &mut rest, now_ns() + SETTLE_NS);
        let released = self.call(self.a_send, VP1_OP_HOLD_RELEASE, &[]);
        // A's answer to init's held STATX and its release answer: both from A.
        let mut rel = [NONE8; 2];
        self.collect_until(&[self.a_tid, self.a_tid], &mut rel, now_ns() + SETTLE_NS);
        let stalled_until = self
            .counts(self.a_send, self.a_tid)
            .map(|w| w[2])
            .unwrap_or(u64::MAX);
        let [b1, b2, a, _] = rest.map(|x| x.unwrap_or([u64::MAX; 8]));
        let d = |i: usize| match (before, after) {
            (Some(x), Some(y)) => y[i].wrapping_sub(x[i]),
            _ => u64::MAX,
        };
        let b_before_stall_end = b_done && b1[1] < stalled_until && b2[1] < stalled_until;
        yarm_user_rt::user_log!(
            "VS1_FULL_T rep={} part=1 at_backend={} full_at={} a_issue={} b_statx_issue={} b_statx_done={}",
            rep,
            ack[0].map(|w| w[0]).unwrap_or(0),
            t_full,
            a[0],
            b1[0],
            b1[1]
        );
        yarm_user_rt::user_log!(
            "VS1_FULL_T rep={} part=2 b_open_issue={} b_open_done={} stalled_until={} a_done={}",
            rep,
            b2[0],
            b2[1],
            stalled_until,
            a[1]
        );
        yarm_user_rt::user_log!(
            "VS1_FULL_D rep={} part=1 flood_accepted={} full={} flood_err={} vfs_in_send={} statx_status={} open_status={} open_fd={}",
            rep,
            accepted,
            full as u8,
            other_err,
            in_send,
            b1[2],
            b2[2],
            b2[3]
        );
        yarm_user_rt::user_log!(
            "VS1_FULL_D rep={} part=2 b_openat_delta={} b_statx_delta={} b_before_stall_end={} a_after_stall_end={} watchdog={} a_status={}",
            rep,
            d(0),
            d(1),
            b_before_stall_end as u8,
            (a[1] > stalled_until && a[1] != u64::MAX) as u8,
            (!b_done) as u8,
            a[2]
        );
        self.check(
            "full_protocol",
            armed && direct && ack[0].is_some() && full && s0 && s1 && s2 && released,
        );
        self.check(
            "full_b",
            b_before_stall_end && b1[2] == 0 && b2[2] == 0 && d(0) == 1 && d(1) == 1,
        );
        self.check("full_a", a[2] == 0 && rel.iter().all(|x| x.is_some()));
        self.recovery(rep, "full");
    }

    fn phase(&mut self, round: u64, kind: u64, n: usize) {
        let k = match kind {
            VP1_KIND_STATX => "statx",
            VP1_KIND_READ => "read",
            VP1_KIND_OPEN => "open",
            _ => "cal",
        };
        let start_at = if n > 1 { now_ns() + START_DELAY_NS } else { 0 };
        yarm_user_rt::user_log!(
            "VP1_PHASE_BEGIN r={} k={} n={} start_at={}",
            round,
            k,
            n,
            start_at
        );
        // VFS's counters, read after the BEGIN line (the query itself is neither counted nor
        // logged by VFS), and again after every client has answered.
        let before = self.vfs_counters();
        let t_sent = now_ns();
        for (i, (_, cap)) in self.clients.iter().take(n).enumerate() {
            let _ = self.call(*cap, VP1_OP_RUN, &[kind, i as u64, start_at]);
        }
        let mut tids = [0u64; CLIENTS];
        for (i, (t, _)) in self.clients.iter().enumerate() {
            tids[i] = *t;
        }
        let results = match n {
            1 => {
                let r = self.collect([tids[0]]);
                [r[0], None, None]
            }
            _ => self.collect(tids),
        };
        let t_done = now_ns();
        let after = self.vfs_counters();
        yarm_user_rt::user_log!(
            "VP1_PHASE_END r={} k={} n={} sent={} done={} vfs_req={} vfs_nr15={} vfs_nr6={} vfs_recv={} vfs_nr7={} vfs_sess={} vfs_live={}",
            round,
            k,
            n,
            t_sent,
            t_done,
            after[0].wrapping_sub(before[0]),
            after[1].wrapping_sub(before[1]),
            after[2].wrapping_sub(before[2]),
            after[3].wrapping_sub(before[3]),
            after[4].wrapping_sub(before[4]),
            after[5].wrapping_sub(before[5]),
            after[6].wrapping_sub(before[6])
        );
        for (i, r) in results.iter().take(n).enumerate() {
            match r {
                Some(w) => yarm_user_rt::user_log!(
                    "VP1_RESULT r={} k={} n={} c={} tid={} ok={} bad={} errs={} bytes={} digest={:016x} t_first={} t_last={} requests={}",
                    round,
                    k,
                    n,
                    i,
                    tids[i],
                    w[0],
                    w[1],
                    w[2],
                    w[3],
                    w[4],
                    w[5],
                    w[6],
                    w[7]
                ),
                None => {
                    yarm_user_rt::user_log!(
                        "VP1_RESULT r={} k={} n={} c={} tid={} missing=1",
                        round,
                        k,
                        n,
                        i,
                        tids[i]
                    );
                }
            }
            let ok = r.is_some_and(|w| w[0] == VP1_SAMPLES as u64 && w[1] == 0 && w[2] == 0);
            self.check("phase_client_ok", ok);
        }
        // Raw samples, one client at a time, after every client has finished.
        for i in 0..n {
            if self.call(self.clients[i].1, VP1_OP_DUMP, &[round, n as u64]) {
                let _ = self.collect([tids[i]]);
            }
        }
    }

    fn oneshot(&self, client: usize, target: u64) -> bool {
        self.call(self.clients[client].1, VP1_OP_ONESHOT, &[target])
    }

    fn blocking(&mut self, rep: u64) {
        let (c0, c1) = (self.clients[0].0, self.clients[1].0);
        // Unloaded: mount B alone.
        let _ = self.oneshot(1, VP1_TARGET_B);
        let u = self.collect([c1])[0].unwrap_or([u64::MAX; 8]);
        yarm_user_rt::user_log!(
            "VP1_UNLOADED rep={} issue={} done={} lat={} status={}",
            rep,
            u[0],
            u[1],
            u[1].wrapping_sub(u[0]),
            u[2]
        );
        self.check("unloaded_b_ok", u[2] == 0);

        // Held: arm A, park client 0's request at A, then client 1 on B while A holds.
        let armed = self.call(self.a_send, VP1_OP_HOLD_ARM, &[VS1_HOLD_MODE_RECEIVING]);
        let a_sent = self.oneshot(0, VP1_TARGET_HOLD);
        let ack = self.collect([self.a_tid])[0];
        let t_ack_seen = now_ns();
        let b_sent = self.oneshot(1, VP1_TARGET_B);
        let t_b_sent = now_ns();
        sleep_ns(HOLD_NS);
        let t_release = now_ns();
        let released = self.call(self.a_send, VP1_OP_HOLD_RELEASE, &[]);
        let r = self.collect([self.a_tid, c0, c1]);
        let rel = r[0].unwrap_or([u64::MAX; 8]);
        let a = r[1].unwrap_or([u64::MAX; 8]);
        let b = r[2].unwrap_or([u64::MAX; 8]);
        // Two lines: one record holds 192 bytes. All times are CLOCK_MONOTONIC nanoseconds.
        yarm_user_rt::user_log!(
            "VP1_BLOCK_T rep={} a_issue={} a_at_backend={} ack_seen={} b_issue={} b_sent={} release={}",
            rep,
            a[0],
            ack.map(|w| w[0]).unwrap_or(0),
            t_ack_seen,
            b[0],
            t_b_sent,
            t_release
        );
        yarm_user_rt::user_log!(
            "VP1_BLOCK_D rep={} released_at_a={} a_done={} b_done={} a_status={} a_value={} b_status={} b_after_release={}",
            rep,
            rel[0],
            a[1],
            b[1],
            a[2],
            a[3],
            b[2],
            (b[1] > rel[0]) as u8
        );
        self.check(
            "block_protocol",
            armed && a_sent && ack.is_some() && b_sent && released && rel[1] == 1,
        );
        self.check(
            "block_statuses",
            a[2] == 0 && a[3] == VP1_HOLD_VALUE && b[2] == 0,
        );
    }
}

/// `vfs` is init's VFS SEND capability, `a_tid` / `a_send` the ordinary `/ram` ramfs.
// VFS-RING1: a ring-witness image returns after the queue-pair witness; the rest is unreachable.
#[cfg_attr(feature = "vfs-ring-witness", allow(unreachable_code))]
pub(super) fn run(
    vfs: u64,
    vfs_admin_send: Option<u64>,
    pm_send: u64,
    pm_recv: u64,
    a_tid: u64,
    a_send: u64,
) -> bool {
    yarm_user_rt::user_log!(
        "VP1_BEGIN a_tid={} kinds=statx,read,open,cal clients={} rounds={} warmup={} samples={} read_len={} file_len={} block_reps={} hold_ns={} start_delay_ns={}",
        a_tid,
        CLIENTS,
        ROUNDS,
        VP1_WARMUP,
        VP1_SAMPLES,
        VP1_READ_LEN,
        VP1_FILE_LEN,
        BLOCK_REPS,
        HOLD_NS,
        START_DELAY_NS
    );
    let Some((b_tid, b_send)) = super::spawn_v5_cap(pm_send, pm_recv, 11, [0, 0, 0, 0], 1) else {
        yarm_user_rt::user_log!("VP1_SEAL result=fail reason=second_ramfs_spawn");
        return false;
    };
    // VFS-SESSION1: mount B gets its own VFS lane, like every ramfs mount init registers.
    if let Some(ep) = super::request_lane_endpoint(b_send, pm_recv) {
        let _ = super::stage_lane_with_vfs(vfs_admin_send, b"/ram/b", ep);
    }
    let b_sessions = super::prepare_ramfs_sessions(vfs_admin_send, b"/ram/b", b_send, pm_recv);
    let reg = super::register_mount_with_vfs(vfs, vfs_admin_send, pm_recv, b_send, 0, b"/ram/b");
    yarm_user_rt::user_log!(
        "VP1_MOUNT_B tid={} status={} reason={}",
        b_tid,
        reg.status.map(i64::from).unwrap_or(-1),
        reg.reason
    );
    if reg.status != Some(yarm_ipc_abi::vfs_abi::VFS_MOUNT_STATUS_OK) {
        yarm_user_rt::user_log!("VP1_SEAL result=fail reason=mount_b");
        return false;
    }
    let mut clients = [(0u64, 0u64); CLIENTS];
    for (i, c) in clients.iter_mut().enumerate() {
        let Some(s) = super::spawn_v5_cap(pm_send, pm_recv, 11, [0, 0, 0, 0], 1) else {
            yarm_user_rt::user_log!("VP1_SEAL result=fail reason=client_spawn idx={}", i);
            return false;
        };
        *c = s;
        let Ok(setup) = Message::with_header(
            0,
            VP1_OP_CLIENT_SETUP,
            Message::FLAG_CAP_TRANSFER,
            Some(vfs),
            &(i as u64).to_le_bytes(),
        ) else {
            return false;
        };
        // SAFETY: init's SEND capability to the client's endpoint; the transfer is a real NR 1
        // capability transfer of init's own VFS SEND capability (init keeps its copy).
        let sent = unsafe { yarm_user_rt::syscall::ipc_send(s.1, &setup) }.is_ok();
        yarm_user_rt::user_log!(
            "VP1_CLIENT idx={} tid={} send_cap={} setup_sent={}",
            i,
            s.0,
            s.1,
            sent as u8
        );
    }
    let mut b = Bench {
        vfs,
        vfs_tid: 0,
        reply: pm_recv,
        clients,
        a_tid,
        a_send,
        b_tid,
        b_send,
        fails: 0,
    };
    for i in 0..CLIENTS {
        let ok = b.call(b.clients[i].1, VP1_OP_PING, &[]) && {
            let r = b.collect([b.clients[i].0])[0];
            r.is_some_and(|w| w[0] == 1 && w[1] == i as u64)
        };
        b.check("client_ready", ok);
    }
    if b.fails != 0 {
        yarm_user_rt::user_log!("VP1_SEAL result=fail reason=clients fails={}", b.fails);
        return false;
    }
    // VFS-RING1: a ring-witness image runs the queue-pair witness on this setup (mount B, its
    // sessions, three clients) instead of PERF1's and SESSION1's phases, then seals.
    #[cfg(feature = "vfs-ring-witness")]
    {
        b.ring(pm_send, pm_recv, b_sessions);
        yarm_user_rt::user_log!(
            "VP1_SEAL result={} fails={} b_tid={} a_tid={}",
            if b.fails == 0 { "ok" } else { "fail" },
            b.fails,
            b_tid,
            a_tid
        );
        return b.fails == 0;
    }
    // VR1-F2: the claimed-receiver witness's paired callers, before any phase.
    #[cfg(feature = "nr6-settle-witness")]
    b.settle_pair();
    // PERF1's phases first and unchanged (STATX, READ; one client, then all), then VFS-SESSION1's
    // OPEN/CLOSE (one, then all) and the bracket calibration (one client).
    for round in 0..ROUNDS {
        for kind in [VP1_KIND_STATX, VP1_KIND_READ, VP1_KIND_OPEN] {
            b.phase(round, kind, 1);
            b.phase(round, kind, CLIENTS);
        }
        b.phase(round, VP1_KIND_CAL, 1);
    }
    for rep in 0..BLOCK_REPS {
        b.blocking(rep);
    }
    yarm_user_rt::user_log!(
        "VS1_PROGRESS_BEGIN reps={} watchdog_ns={} stall_ns={} flood_max={} time_scale={} b_tid={}",
        PROGRESS_REPS,
        WATCHDOG_NS,
        STALL_NS,
        FLOOD_MAX,
        TIME_SCALE,
        b_tid
    );
    for rep in 0..PROGRESS_REPS {
        b.progress_held(rep);
    }
    for rep in 0..PROGRESS_REPS {
        b.progress_full(rep);
    }
    yarm_user_rt::user_log!(
        "VS1_ABANDON_BEGIN rounds={} per_client={} timeout_ns={} vfs_tid={}",
        ABANDON_ROUNDS,
        ABANDON_PER_CLIENT,
        ABANDON_TIMEOUT_NS,
        b.vfs_tid
    );
    let settled = b.settle_vfs();
    checkpoint("abandon_before", 0, &settled);
    for round in 0..ABANDON_ROUNDS {
        b.abandon_round(round);
    }
    b.abandon_exit(pm_send, pm_recv);
    // VFS-SESSION1 (3/3): delegated file sessions on mount B (`vs1_direct.rs`).
    b.direct(pm_send, pm_recv, b_sessions);
    yarm_user_rt::user_log!(
        "VP1_SEAL result={} fails={} b_tid={} a_tid={}",
        if b.fails == 0 { "ok" } else { "fail" },
        b.fails,
        b_tid,
        a_tid
    );
    b.fails == 0
}

/// VR1-F2 (`nr6-settle-witness`): the claimed-receiver probe's two callers. Client 0 is the
/// `first` role, on CPU 0 like every benchmark client. Client 1 declares itself the `second`'s
/// parent and calls through one thread, which the witness kernel homes on CPU 1. Both start
/// calling VFS at one instant (`yarm_fs_servers::ramfs::perf_witness::settle_pair`). Init
/// records what each caller counted; the kernel's `NR6_SETTLE_*` lines carry the probe's own
/// operation, and the grader ties the two together.
#[cfg(feature = "nr6-settle-witness")]
impl Bench {
    fn settle_pair(&mut self) {
        use yarm_fs_servers::ramfs::perf_witness::settle_pair::{
            FIRST_CALLS, ROLE_FIRST, ROLE_SECOND, SECOND_CALLS, VR1_OP_SETTLE_PAIR,
        };
        let ((t0, s0), (t1, s1)) = (self.clients[0], self.clients[1]);
        let start_at = now_ns() + START_DELAY_NS * TIME_SCALE;
        yarm_user_rt::user_log!(
            "VR1_SETTLE_PAIR_BEGIN first_tid={} second_parent_tid={} first_calls={} second_calls={} start_at={}",
            t0,
            t1,
            FIRST_CALLS,
            SECOND_CALLS,
            start_at
        );
        let sent1 = self.call(
            s1,
            VR1_OP_SETTLE_PAIR,
            &[ROLE_SECOND, SECOND_CALLS, start_at],
        );
        let sent0 = self.call(s0, VR1_OP_SETTLE_PAIR, &[ROLE_FIRST, FIRST_CALLS, start_at]);
        let page = share_handshake_page(s0, s1);
        let mut out = [NONE8; 2];
        self.collect_until(&[t0, t1], &mut out, now_ns() + SETTLE_PAIR_NS);
        if let Some((va, len, cap)) = page {
            // SAFETY: init's own object buffer; both clients answered (or stopped being waited
            // for), and the release revokes the copies delegated to them.
            if let Err(err) =
                unsafe { yarm_user_rt::syscall::release_shared_region_range(cap, va, len) }
            {
                yarm_user_rt::user_log!("VR1_SETTLE_HANDSHAKE_SHARE_RELEASE err={:?}", err);
            }
        }
        let f = out[0].unwrap_or([u64::MAX; 8]);
        let s = out[1].unwrap_or([u64::MAX; 8]);
        yarm_user_rt::user_log!(
            "VR1_SETTLE_PAIR_FIRST tid={} role={} requests={} ok={} bad={} errs={} answered={}",
            t0,
            f[0],
            f[1],
            f[2],
            f[3],
            f[4],
            out[0].is_some() as u8
        );
        yarm_user_rt::user_log!(
            "VR1_SETTLE_PAIR_SECOND parent={} thread={} spawned={} role={} requests={} ok={} bad={} errs={} answered={}",
            t1,
            s[5],
            s[6],
            s[0],
            s[1],
            s[2],
            s[3],
            s[4],
            out[1].is_some() as u8
        );
        let all = |w: &[u64; 8], role: u64, n: u64| w[..5] == [role, n, n, 0, 0];
        self.check(
            "settle_pair",
            sent0
                && sent1
                && all(&f, ROLE_FIRST, FIRST_CALLS)
                && all(&s, ROLE_SECOND, SECOND_CALLS)
                && s[6] == 1,
        );
    }
}

/// VR1-F2: the bound on the paired callers' whole run (both call loops, the second's pairing
/// attempts and the probe's holds).
#[cfg(feature = "nr6-settle-witness")]
const SETTLE_PAIR_NS: u64 = 20_000_000_000 * TIME_SCALE;

/// VR1-F2: the paired callers' handshake page (`settle_pair`'s module documentation): one zeroed
/// object-mode page, sent to the second's parent and then to the first, after their requests, so
/// each takes it off its endpoint before it calls. Init keeps the owner's capability and releases
/// the page (revoking both delegated copies) once both have answered.
#[cfg(feature = "nr6-settle-witness")]
fn share_handshake_page(s0: u64, s1: u64) -> Option<(usize, usize, u64)> {
    use yarm_fs_servers::ramfs::perf_witness::settle_pair::{HANDSHAKE_BYTES, INIT_HANDSHAKE_VA};
    use yarm_user_rt::syscall as sys;
    // SAFETY: a range init reserves for this page alone.
    let page = unsafe { sys::vm_anon_map_object(INIT_HANDSHAKE_VA, HANDSHAKE_BYTES, 0x3) };
    let (va, len, cap) = match page {
        Ok(p) => p,
        Err(err) => {
            yarm_user_rt::user_log!(
                "VR1_SETTLE_HANDSHAKE_SHARE result=alloc_failed err={:?}",
                err
            );
            return None;
        }
    };
    // SAFETY: init's SEND capabilities to the two clients and its own object; the kernel delegates
    // the capability (init keeps it).
    let to1 = unsafe { sys::send_shared_region_large(s1, cap, 0, len) };
    // SAFETY: as above.
    let to0 = unsafe { sys::send_shared_region_large(s0, cap, 0, len) };
    yarm_user_rt::user_log!(
        "VR1_SETTLE_HANDSHAKE_SHARE result={} va={:#x} len={} second_parent={} first={}",
        if to0.is_ok() && to1.is_ok() {
            "ok"
        } else {
            "send_failed"
        },
        va,
        len,
        to1.is_ok() as u8,
        to0.is_ok() as u8
    );
    Some((va, len, cap))
}
