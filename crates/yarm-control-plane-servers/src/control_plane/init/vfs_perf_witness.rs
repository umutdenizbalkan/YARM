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
//! The verdict is scripts/grade-vfs-perf.py; init's own `VP1_SEAL` covers only what init can see.

use yarm_fs_servers::ramfs::perf_witness::{
    VP1_FILE_LEN, VP1_HOLD_VALUE, VP1_KIND_CAL, VP1_KIND_OPEN, VP1_KIND_READ, VP1_KIND_STATX,
    VP1_OP_CLIENT_SETUP, VP1_OP_DUMP, VP1_OP_HOLD_ARM, VP1_OP_HOLD_RELEASE, VP1_OP_ONESHOT,
    VP1_OP_PING, VP1_OP_RUN, VP1_OP_VFS_COUNTERS, VP1_READ_LEN, VP1_SAMPLES, VP1_TARGET_B,
    VP1_TARGET_HOLD, VP1_WARMUP,
};
use yarm_user_rt::ipc::Message;

pub const CLIENTS: usize = 3;
pub const ROUNDS: u64 = 3;
pub const BLOCK_REPS: u64 = 3;
/// How long backend A holds the request after client 1's mount-B request was issued.
pub const HOLD_NS: u64 = 300_000_000;
/// Concurrent phases start this far after init sends the last RUN.
pub const START_DELAY_NS: u64 = 20_000_000;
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

struct Bench {
    vfs: u64,
    reply: u64,
    clients: [(u64, u64); CLIENTS],
    a_tid: u64,
    a_send: u64,
    fails: u32,
}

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

    fn vfs_counters(&self) -> [u64; 8] {
        if !self.call(self.vfs, VP1_OP_VFS_COUNTERS, &[]) {
            return [u64::MAX; 8];
        }
        // VFS's TID is not known here: its reply is the only one outstanding.
        // SAFETY: init's own reply endpoint.
        match unsafe { yarm_user_rt::syscall::ipc_recv_v2(self.reply) } {
            Ok(Some(r)) => words(r.message.as_slice()),
            _ => [u64::MAX; 8],
        }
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
        let armed = self.call(self.a_send, VP1_OP_HOLD_ARM, &[]);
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
        reply: pm_recv,
        clients,
        a_tid,
        a_send,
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
        "VP1_SEAL result={} fails={} b_tid={} a_tid={}",
        if b.fails == 0 { "ok" } else { "fail" },
        b.fails,
        b_tid,
        a_tid
    );
    b.fails == 0
}
