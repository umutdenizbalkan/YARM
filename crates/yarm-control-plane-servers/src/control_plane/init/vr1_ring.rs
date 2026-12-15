// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan
//! VFS-RING1 — init's driver for the queue-pair witness (`vfs-ring-witness`, with
//! `vfs-perf-witness`): every result is a `VR1_*` line graded by `scripts/grade-vfs-ring.py`;
//! every expectation is also one of init's seal checks. Clients 0 (A) and 1 (B) bind queue pairs
//! to sessions on mount B's backend; client 2 runs the lifetime cases; a fresh client exits with
//! its ring loaded.
//!
//! * Acceptance: A completes `ENTRIES_A` reads and leaves its CQ full and undrained, then queues
//!   `ENTRIES_A` more (the backend cannot accept them); B's byte-checked I/O on its own ring must
//!   complete while A is in that state (A's indices unchanged across it); then A drains and every
//!   one of its `2 x ENTRIES_A` requests completes exactly once.
//! * Wake races (`RACE_REPS` each): the backend pauses where a lost wake would hide — after it
//!   found the SQ empty and before it arms (`RACE_BEFORE_ARM`), after it armed and before its
//!   re-read (`RACE_AFTER_ARM`), after it found the CQ full and before it asks for space
//!   (`RACE_CQ_BEFORE_ARM`) — and the client publishes (or drains) exactly then.
//! * Lifetime: in-flight ranges and windows, backend conflicts, a stale registration, a dropped
//!   queue, a session closed with entries unaccepted, fork, owner exit.
//! * Benchmark (`ring_witness::BENCH_*`): every cell that fits, the ring and the warm registered
//!   direct RPC interleaved (the order alternates by round), raw samples dumped after each run.
//!   Quiet images run `BENCH_ROUNDS` rounds of `BENCH_OPS`; instrumented images one short round.

use super::*;
use yarm_fs_servers::ramfs::ring_witness::{
    BENCH_DEPTHS, BENCH_OPS, BENCH_RING_ENTRIES, BENCH_SIZES, FW_POOL_FORKED, FW_RING_FORKED,
    FW_SESSION_FORKED, LIFE_CLOSE, LIFE_DROPPED, LIFE_FORK, LIFE_FORK_WINDOW, LIFE_OVERLAP,
    LIFE_STALE_REG, PATH_RING, PATH_RPC, R_BENCH, R_DRAIN, R_DUMP, R_EXIT, R_FILL, R_IO, R_LIFE,
    R_RACE, R_SETUP, R_STATUS, R_TEARDOWN, VR1_FILE_LEN, VR1_OP_RING, VR1_OP_RING_COUNTERS,
    bench_cell_fits,
};

const ENTRIES_A: u64 = BENCH_RING_ENTRIES as u64;
const WINDOWS_A: u64 = 8;
const ENTRIES_B: u64 = 8;
const RACE_REPS: u64 = 3;
const BENCH_ROUNDS: u64 = if cfg!(feature = "console-quiet") {
    2
} else {
    1
};
const BENCH_RUN_OPS: u64 = if cfg!(feature = "console-quiet") {
    BENCH_OPS as u64
} else {
    32
};
const RING_BOUND_NS: u64 = 30_000_000_000 * TIME_SCALE;
const BENCH_BOUND_NS: u64 = 180_000_000_000 * TIME_SCALE;
const RW: u64 = 3;

/// Ring counter words (`ring_witness::ring_counters`).
const K_CREATED: usize = 0;
const K_DESTROYED: usize = 1;
const K_TORN: usize = 2;
const K_ACCEPTED: usize = 3;
const K_COMPLETED: usize = 4;
const K_REFUSED: usize = 5;
const K_CONFLICTS: usize = 6;
const K_BATCHES: usize = 7;
const K_PASSES: usize = 8;
const K_CQ_FULL: usize = 9;
const K_ARMS: usize = 10;
const K_ARM_WORK: usize = 11;
const K_WAKES: usize = 12;
const K_BELLS: usize = 13;
const K_RACES: usize = 14;
const K_PACKED: usize = 15;

fn rings_live(k: &[u64; 16]) -> u64 {
    k[K_PACKED] & 0xFFFF
}
fn refused_owner(k: &[u64; 16]) -> u64 {
    (k[K_PACKED] >> 16) & 0xFF_FFFF
}
fn sessions_closed(k: &[u64; 16]) -> u64 {
    k[K_PACKED] >> 40
}

impl Bench {
    fn r(&self, c: (u64, u64), w: [u64; 5]) -> [u64; 16] {
        let bound = if w[0] == R_BENCH || w[0] == R_DUMP {
            BENCH_BOUND_NS
        } else {
            RING_BOUND_NS
        };
        self.call16(c.1, c.0, VR1_OP_RING, &w, bound)
            .unwrap_or([u64::MAX; 16])
    }

    /// Mount B's ring counters.
    fn rk(&self) -> [u64; 16] {
        self.call16(
            self.b_send,
            self.b_tid,
            VR1_OP_RING_COUNTERS,
            &[],
            RING_BOUND_NS,
        )
        .unwrap_or([u64::MAX; 16])
    }

    fn setup_line(&mut self, idx: u64, s: &[u64; 16]) {
        yarm_user_rt::user_log!(
            "VR1_SETUP c={} st={} ring_id={} gen={} epoch={} entries={} windows={} sid={} sgen={}",
            idx,
            s[0],
            s[1],
            s[2],
            s[3],
            s[4],
            s[5],
            s[6],
            s[7]
        );
        self.check("r_setup", s[0] == 0);
    }

    fn status_line(&self, tag: &str, s: &[u64; 16]) {
        yarm_user_rt::user_log!(
            "VR1_STATUS tag={} sq_head={} cq_tail={} unaccepted={} ready={} in_flight={} cq_space_wanted={} bells={} rbells={}",
            tag,
            s[1],
            s[2],
            s[3],
            s[4],
            s[5],
            s[6],
            s[7],
            s[8]
        );
    }

    /// VFS-RING1: the whole queue-pair witness.
    pub(super) fn ring(&mut self, pm_send: u64, pm_recv: u64, b_sessions: bool) {
        let (c0, c1, c2) = (self.clients[0], self.clients[1], self.clients[2]);
        yarm_user_rt::user_log!(
            "VR1_BEGIN entries_a={} windows_a={} entries_b={} race_reps={} bench_rounds={} bench_ops={} file_len={} quiet={} time_scale={} b_tid={} sessions_ready={}",
            ENTRIES_A,
            WINDOWS_A,
            ENTRIES_B,
            RACE_REPS,
            BENCH_ROUNDS,
            BENCH_RUN_OPS,
            VR1_FILE_LEN,
            cfg!(feature = "console-quiet") as u8,
            TIME_SCALE,
            self.b_tid,
            b_sessions as u8
        );
        self.check("r_sessions_ready", b_sessions);
        let s = self.r(c0, [R_SETUP, ENTRIES_A, WINDOWS_A, RW, 0]);
        self.setup_line(0, &s);
        let s = self.r(c1, [R_SETUP, ENTRIES_B, 1, RW, 0]);
        self.setup_line(1, &s);
        self.acceptance(c0, c1);
        self.races(c0);
        self.lifetime(c2, pm_send, pm_recv, c1);
        self.bench(c0);
        for (i, c) in [(0, c0), (1, c1)] {
            let t = self.r(c, [R_TEARDOWN, 0, 0, 0, 0]);
            yarm_user_rt::user_log!(
                "VR1_TEARDOWN c={} st={} ctrl_unreg={} windows_unreg={} returned={} close={} outstanding={}",
                i,
                t[0],
                t[1],
                t[2],
                t[3],
                t[4],
                t[5]
            );
            self.check(
                "r_teardown",
                t[0] == 0 && t[1] == 1 && t[4] == 0 && t[5] == 0,
            );
        }
        let k = self.rk();
        yarm_user_rt::user_log!(
            "VR1_END fails={} created={} destroyed={} torn_down={} accepted={} completed={} refused={} conflicts={} live={}",
            self.fails,
            k[K_CREATED],
            k[K_DESTROYED],
            k[K_TORN],
            k[K_ACCEPTED],
            k[K_COMPLETED],
            k[K_REFUSED],
            k[K_CONFLICTS],
            rings_live(&k)
        );
        yarm_user_rt::user_log!(
            "VR1_END_X batches={} passes={} cq_full_stops={} idle_arms={} arm_found_work={} futex_wakes={} doorbells={} race_pauses={}",
            k[K_BATCHES],
            k[K_PASSES],
            k[K_CQ_FULL],
            k[K_ARMS],
            k[K_ARM_WORK],
            k[K_WAKES],
            k[K_BELLS],
            k[K_RACES]
        );
        self.check(
            "r_end",
            k[K_ACCEPTED] == k[K_COMPLETED] && rings_live(&k) == 0,
        );
    }

    fn acceptance(&mut self, a: (u64, u64), b: (u64, u64)) {
        let k0 = self.rk();
        let f = self.r(a, [R_FILL, ENTRIES_A, ENTRIES_A, 0, 0]);
        yarm_user_rt::user_log!(
            "VR1_FILL st={} sq_head={} cq_tail={} unaccepted={} ready={} in_flight={} cq_space_wanted={} filled={}",
            f[0],
            f[1],
            f[2],
            f[3],
            f[4],
            f[5],
            f[6],
            f[7]
        );
        self.check(
            "r_fill",
            f[0] == 0
                && f[1] == ENTRIES_A
                && f[2] == ENTRIES_A
                && f[3] == ENTRIES_A
                && f[4] == ENTRIES_A
                && f[7] == 2 * ENTRIES_A,
        );
        let sa0 = self.r(a, [R_STATUS, 0, 0, 0, 0]);
        self.status_line("a_before_b", &sa0);
        let km = self.rk();
        let io = self.r(b, [R_IO, 6, 2048, 0, 0]);
        yarm_user_rt::user_log!(
            "VR1_IO st={} n={} ok={} bad={} done={} ns={} bells={} unknown={} write_ok={}",
            io[0],
            io[1],
            io[2],
            io[3],
            io[4],
            io[5],
            io[6],
            io[7],
            io[8]
        );
        let sa1 = self.r(a, [R_STATUS, 0, 0, 0, 0]);
        self.status_line("a_after_b", &sa1);
        let kb = self.rk();
        let a_unchanged = sa0[1..4] == sa1[1..4] && sa1[3] == ENTRIES_A && sa1[4] == ENTRIES_A;
        // B's six reads and its three writes/read-backs: 9 entries accepted and completed while
        // A's indices stood still.
        let b_ok = io[0] == 0 && io[2] == 6 && io[3] == 0 && io[8] == 1;
        yarm_user_rt::user_log!(
            "VR1_ACCEPT_B b_ok={} a_unchanged={} d_accepted={} d_completed={} d_cq_full_stops={}",
            b_ok as u8,
            a_unchanged as u8,
            kb[K_ACCEPTED].wrapping_sub(km[K_ACCEPTED]),
            kb[K_COMPLETED].wrapping_sub(km[K_COMPLETED]),
            kb[K_CQ_FULL].wrapping_sub(km[K_CQ_FULL])
        );
        self.check("r_b_progress", b_ok && a_unchanged);
        let d = self.r(a, [R_DRAIN, 0, 0, 0, 0]);
        let k1 = self.rk();
        yarm_user_rt::user_log!(
            "VR1_DRAIN st={} submitted={} completed={} once={} dup={} missing={} bad={} rbells={} bells={} waits={} outstanding={} d_accepted={} d_completed={}",
            d[0],
            d[1],
            d[2],
            d[3],
            d[4],
            d[5],
            d[6],
            d[7],
            d[8],
            d[9],
            d[10],
            k1[K_ACCEPTED].wrapping_sub(k0[K_ACCEPTED]),
            k1[K_COMPLETED].wrapping_sub(k0[K_COMPLETED])
        );
        self.check(
            "r_drain",
            d[0] == 0
                && d[1] == 2 * ENTRIES_A
                && d[2] == 2 * ENTRIES_A
                && d[3] == 2 * ENTRIES_A
                && d[4] == 0
                && d[5] == 0
                && d[6] == 0
                && d[7] >= 1
                && d[10] == 0,
        );
    }

    fn races(&mut self, a: (u64, u64)) {
        use yarm_ipc_abi::ring_abi::{RACE_AFTER_ARM, RACE_BEFORE_ARM, RACE_CQ_BEFORE_ARM};
        for rep in 0..RACE_REPS {
            for point in [RACE_BEFORE_ARM, RACE_AFTER_ARM, RACE_CQ_BEFORE_ARM] {
                let k0 = self.rk();
                let p = u64::from(point);
                let r = self.r(a, [R_RACE, p, rep * 3 + p, 0, 0]);
                let k1 = self.rk();
                yarm_user_rt::user_log!(
                    "VR1_RACE point={} rep={} st={} stranded={} signal={} ok={} done={} wait_ns={} phase_seen={} bells={} rbells={} d_race_pauses={} d_arm_found_work={}",
                    point,
                    rep,
                    r[0],
                    r[1],
                    r[2],
                    r[3],
                    r[4],
                    r[5],
                    r[6],
                    r[7],
                    r[8],
                    k1[K_RACES].wrapping_sub(k0[K_RACES]),
                    k1[K_ARM_WORK].wrapping_sub(k0[K_ARM_WORK])
                );
                // BEFORE: the producer finds no flag and rings nothing; the backend's re-read
                // finds the entry. AFTER: the producer finds the flag and rings once. CQ: the
                // drain finds no request for space and rings nothing; the re-read finds room.
                let signal_ok = match point {
                    RACE_AFTER_ARM => r[2] == 1,
                    _ => r[2] == 0,
                };
                self.check(
                    "r_race",
                    r[0] == 0 && r[1] == 0 && r[3] == 1 && r[6] == 1 && signal_ok,
                );
            }
        }
    }

    fn lifetime(&mut self, c: (u64, u64), pm_send: u64, pm_recv: u64, driver: (u64, u64)) {
        let s = self.r(c, [R_SETUP, 8, 2, RW, 0]);
        self.setup_line(2, &s);
        let o = self.r(c, [R_LIFE, LIFE_OVERLAP, 0, 0, 0]);
        yarm_user_rt::user_log!(
            "VR1_LIFE case=overlap st={} relet_exclusive_refused={} relet_shared_refused={} unregister_refused={} read_ok={} raw1_status={} raw2_status={} relet_after={}",
            o[0],
            o[1],
            o[2],
            o[3],
            o[4],
            o[5],
            o[6],
            o[7]
        );
        self.check(
            "r_overlap",
            o[0] == 0
                && o[1] == 1
                && o[2] == 1
                && o[3] == 1
                && o[4] == 1
                && o[5] == 0
                && o[6] == u64::from(yarm_ipc_abi::ring_abi::CQE_STATUS_CONFLICT)
                && o[7] == 1,
        );
        let st = self.r(c, [R_LIFE, LIFE_STALE_REG, 0, 0, 0]);
        yarm_user_rt::user_log!(
            "VR1_LIFE case=stale_reg st={} unregistered={} status={} value={}",
            st[0],
            st[1],
            st[2],
            st[3]
        );
        self.check(
            "r_stale_reg",
            st[0] == 0
                && st[1] == 1
                && st[2] == u64::from(yarm_ipc_abi::file_session_abi::DIRECT_STATUS_REG)
                && st[3] == yarm_ipc_abi::regio_abi::RegStatus::Stale as u64,
        );
        let k0 = self.rk();
        let dr = self.r(c, [R_LIFE, LIFE_DROPPED, 0, 0, 0]);
        let k1 = self.rk();
        yarm_user_rt::user_log!(
            "VR1_LIFE case=dropped st={} submitted={} outstanding={} relet_refused={} unregister_refused={} d_destroyed={} live={}",
            dr[0],
            dr[1],
            dr[2],
            dr[3],
            dr[4],
            k1[K_DESTROYED].wrapping_sub(k0[K_DESTROYED]),
            rings_live(&k1)
        );
        self.check(
            "r_dropped",
            dr[0] == 0
                && dr[1] == 1
                && dr[2] == 1
                && dr[3] == 1
                && dr[4] == 1
                && k1[K_DESTROYED] == k0[K_DESTROYED] + 1,
        );
        let cl = self.r(c, [R_LIFE, LIFE_CLOSE, 0, 0, 0]);
        let k2 = self.rk();
        yarm_user_rt::user_log!(
            "VR1_LIFE case=close st={} unaccepted={} close={} accepted={} canceled={} bytes_ok={} missing={} unknown={} state={} reason={} d_torn_down={}",
            cl[0],
            cl[1],
            cl[2],
            cl[3],
            cl[4],
            cl[5],
            cl[6],
            cl[7],
            cl[8],
            cl[9],
            k2[K_TORN].wrapping_sub(k1[K_TORN])
        );
        self.check(
            "r_close",
            cl[0] == 0
                && cl[1] == 4
                && cl[2] == 0
                && cl[3] == 4
                && cl[4] == 4
                && cl[5] == 4
                && cl[6] == 0
                && cl[7] == 0
                && cl[8] == u64::from(yarm_ipc_abi::ring_abi::RING_STATE_DEAD)
                && cl[9] == u64::from(yarm_ipc_abi::ring_abi::RING_REASON_SESSION_ENDED)
                && k2[K_TORN] == k1[K_TORN] + 1,
        );
        let f = self.r(c, [R_LIFE, LIFE_FORK, 0, 0, 0]);
        let k3 = self.rk();
        yarm_user_rt::user_log!(
            "VR1_LIFE case=fork st={} forked={} parent_refused={} destroyed={} head0={} close={} d_accepted={} d_refused_owner={} d_destroyed={}",
            f[0],
            f[1],
            f[2],
            f[3],
            f[4],
            f[6],
            k3[K_ACCEPTED].wrapping_sub(k2[K_ACCEPTED]),
            refused_owner(&k3).wrapping_sub(refused_owner(&k2)),
            k3[K_DESTROYED].wrapping_sub(k2[K_DESTROYED])
        );
        // Neither the child's nor the parent's post-fork entry was ever accepted.
        self.check(
            "r_fork",
            f[0] == 0
                && f[1] == 1
                && f[2] == 1
                && f[3] == 1
                && f[6] == 0
                && k3[K_ACCEPTED] == k2[K_ACCEPTED]
                && k3[K_DESTROYED] == k2[K_DESTROYED] + 1,
        );
        self.fork_window(c, &k3);
        self.owner_exit(pm_send, pm_recv, driver);
    }

    /// VFS-FORK1: registered windows across a fork (`LIFE_FORK_WINDOW`; the words are listed at
    /// `life_fork_window`). Every stale use is refused before it reaches the backend, and windows
    /// registered after the fork work exactly: the backend created one ring (the fresh one),
    /// accepted one entry (the fresh WRITE) and refused no request as not the owner's.
    fn fork_window(&mut self, c: (u64, u64), k0: &[u64; 16]) {
        let w = self.r(c, [R_LIFE, LIFE_FORK_WINDOW, 0, 0, 0]);
        let k = self.rk();
        let d_created = k[K_CREATED].wrapping_sub(k0[K_CREATED]);
        let d_accepted = k[K_ACCEPTED].wrapping_sub(k0[K_ACCEPTED]);
        let d_owner = refused_owner(&k).wrapping_sub(refused_owner(k0));
        yarm_user_rt::user_log!(
            "VR1_LIFE case=forkwin st={} forked={} pre={} w={} file={} r={} dest={} cw={} cursor={}",
            w[0],
            w[1],
            w[2],
            w[3],
            w[4],
            w[5],
            w[6],
            w[7],
            w[8]
        );
        yarm_user_rt::user_log!(
            "VF1_FORKWIN ring={} pool={} lease={} fresh={} fresh_ring={} cleanup={} d_created={} d_accepted={} d_refused_owner={}",
            w[9],
            w[10],
            w[11],
            w[12],
            w[13],
            w[14],
            d_created,
            d_accepted,
            d_owner
        );
        self.check(
            "r_forkwin",
            w[..15]
                == [
                    0,
                    1,
                    1,
                    FW_SESSION_FORKED,
                    0,
                    FW_SESSION_FORKED,
                    1,
                    FW_SESSION_FORKED,
                    1,
                    FW_RING_FORKED,
                    FW_POOL_FORKED,
                    FW_RING_FORKED,
                    1,
                    1,
                    127,
                ]
                && d_created == 1
                && d_accepted == 1
                && d_owner == 0,
        );
    }

    /// A process that exits with its ring loaded (CQ full, entries waiting): VFS's reclaim of
    /// its descriptor ends the session, and the backend tears the ring down with it.
    fn owner_exit(&mut self, pm_send: u64, pm_recv: u64, driver: (u64, u64)) {
        let Some(x) = super::super::spawn_v5_cap(pm_send, pm_recv, 11, [0, 0, 0, 0], 1) else {
            self.check("r_exit_spawn", false);
            return;
        };
        if let Ok(setup) = Message::with_header(
            0,
            VP1_OP_CLIENT_SETUP,
            Message::FLAG_CAP_TRANSFER,
            Some(self.vfs),
            &21u64.to_le_bytes(),
        ) {
            // SAFETY: init's SEND capability to the new client; a transfer of init's copy.
            let ok = unsafe { yarm_user_rt::syscall::ipc_send(x.1, &setup) }.is_ok();
            self.check("r_exit_setup", ok);
        }
        let s = self.r(x, [R_SETUP, 4, 1, RW, 0]);
        self.setup_line(21, &s);
        let f = self.r(x, [R_FILL, 4, 4, 0, 0]);
        let k0 = self.rk();
        let e = self.r(x, [R_EXIT, 0, 0, 0, 0]);
        sleep_ns(100_000_000 * TIME_SCALE);
        // Any request through mount B's lane runs VFS's housekeeping there (dead-session reclaim).
        let st = self.oneshot(1, VP1_TARGET_B);
        let mut sr = [NONE8];
        self.collect_until(&[driver.0], &mut sr, now_ns() + SETTLE_NS);
        let _ = self.settle_vfs();
        let k1 = self.rk();
        yarm_user_rt::user_log!(
            "VR1_EXIT x_tid={} setup={} fill={} unaccepted={} exit={} d_torn_down={} d_closed={} live_before={} live_after={}",
            x.0,
            s[0],
            f[0],
            f[3],
            e[0],
            k1[K_TORN].wrapping_sub(k0[K_TORN]),
            sessions_closed(&k1).wrapping_sub(sessions_closed(&k0)),
            rings_live(&k0),
            rings_live(&k1)
        );
        self.check(
            "r_owner_exit",
            s[0] == 0
                && f[0] == 0
                && f[3] == 4
                && st
                && k1[K_TORN] == k0[K_TORN] + 1
                && sessions_closed(&k1) == sessions_closed(&k0) + 1
                && rings_live(&k1) + 1 == rings_live(&k0),
        );
    }

    fn bench(&mut self, a: (u64, u64)) {
        yarm_user_rt::user_log!(
            "VR1_BENCH_BEGIN rounds={} ops={} sizes={},{},{} depths={},{},{},{} quiet={}",
            BENCH_ROUNDS,
            BENCH_RUN_OPS,
            BENCH_SIZES[0],
            BENCH_SIZES[1],
            BENCH_SIZES[2],
            BENCH_DEPTHS[0],
            BENCH_DEPTHS[1],
            BENCH_DEPTHS[2],
            BENCH_DEPTHS[3],
            cfg!(feature = "console-quiet") as u8
        );
        let mut cell = 0u64;
        for round in 0..BENCH_ROUNDS {
            for size in BENCH_SIZES {
                for depth in BENCH_DEPTHS {
                    if !bench_cell_fits(size, depth) {
                        continue;
                    }
                    let order = if round % 2 == 0 {
                        [PATH_RPC, PATH_RING]
                    } else {
                        [PATH_RING, PATH_RPC]
                    };
                    for path in order {
                        let k0 = self.rk();
                        let r =
                            self.r(a, [R_BENCH, path, size as u64, depth as u64, BENCH_RUN_OPS]);
                        let k1 = self.rk();
                        let dk = |i: usize| k1[i].wrapping_sub(k0[i]);
                        // Two records: one printk record holds at most 192 bytes.
                        yarm_user_rt::user_log!(
                            "VR1_BENCH cell={} round={} path={} z={} d={} st={} ops={} bytes={} ns={} ipc={} bells={} waits={}",
                            cell,
                            round,
                            if path == PATH_RING { "ring" } else { "rpc" },
                            size,
                            depth,
                            r[0],
                            r[1],
                            r[2],
                            r[3],
                            r[4],
                            r[5],
                            r[6]
                        );
                        yarm_user_rt::user_log!(
                            "VR1_BENCH_X cell={} out_max={} out_sum={} samples={} bad={} unknown={} missing={} pubs={} rbells={} stalls={}",
                            cell,
                            r[7],
                            r[8],
                            r[9],
                            r[10],
                            r[11],
                            r[12],
                            r[13],
                            r[14],
                            r[15]
                        );
                        yarm_user_rt::user_log!(
                            "VR1_BENCH_B cell={} d_accepted={} d_completed={} d_batches={} d_passes={} d_bells={} d_wakes={} d_arms={} d_cq_full={}",
                            cell,
                            dk(K_ACCEPTED),
                            dk(K_COMPLETED),
                            dk(K_BATCHES),
                            dk(K_PASSES),
                            dk(K_BELLS),
                            dk(K_WAKES),
                            dk(K_ARMS),
                            dk(K_CQ_FULL)
                        );
                        self.check(
                            "r_bench",
                            r[0] == 0
                                && r[1] == BENCH_RUN_OPS
                                && r[10] == 0
                                && r[11] == 0
                                && r[12] == 0,
                        );
                        let _ = self.r(a, [R_DUMP, cell, 0, 0, 0]);
                        cell += 1;
                    }
                }
            }
        }
        yarm_user_rt::user_log!("VR1_BENCH_END runs={}", cell);
    }
}
