// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan
//! VFS-SESSION1 (3/3) — init's driver for the delegated-session witness: acceptance on mount B
//! while mount A is held, semantics, failure cases and the size sweep. Every result is a
//! `VS1_D_*` line graded by `scripts/grade-vfs-perf.py` (DIRECT, D_SEMANTICS, D_FAILURES, SWEEP);
//! every expectation is also one of init's seal checks.

use super::*;
use yarm_fs_servers::ramfs::perf_witness::{VS1_TARGET_B_HOLD, VS1_TARGET_B_SESSION};
use yarm_fs_servers::ramfs::session_witness::{
    AT_CURSOR, D_CLOSE, D_DUMP, D_EXIT, D_OPEN, D_PROBE, D_READ, D_REG, D_SWEEP, D_UNREG, D_WREAD,
    D_WRITE, D_WWRITE, M_INLINE, M_REG_AMORTIZED, M_REG_UNAMORTIZED, M_RELAY, PROBE_FOREIGN,
    PROBE_NO_RIGHT, PROBE_STALE, PROBE_STALE_REG, SWEEP_ITERS, SWEEP_SIZES, VS1_DFILE_LEN,
    VS1_DIRECT_PATH, VS1_OP_DIRECT, VS1_OP_DIRECT_COUNTERS,
};

const SWEEP_BOUND_NS: u64 = 600_000_000_000;
const RIGHTS_READ: u64 = 1;
const RIGHTS_RW: u64 = 3;
/// The backend counter words (`VS1_OP_DIRECT_COUNTERS`).
const C_OPENED: usize = 0;
const C_CLOSED: usize = 1;
const C_INLINE_R: usize = 3;
const C_INLINE_W: usize = 4;
const C_REG_R: usize = 5;
const C_REG_W: usize = 6;
const C_WINDOW_BYTES: usize = 9;
const C_LIVE: usize = 14;
const C_MAPS: usize = 15;
/// `status_word` of a registration refused as stale (`0x1_0000 | RegStatus::Stale`).
const ST_REG_STALE: u64 = 0x1_0000 | yarm_ipc_abi::regio_abi::RegStatus::Stale as u64;

fn live(c: &[u64; 16]) -> u64 {
    c[C_LIVE] & 0xFFFF_FFFF
}
fn released_windows(c: &[u64; 16]) -> u64 {
    c[C_LIVE] >> 32
}

impl Bench {
    /// One NR 6 to `cap` and its reply from `tid` (up to 16 words), within the settle bound.
    pub(super) fn call16(
        &self,
        cap: u64,
        tid: u64,
        op: u16,
        w: &[u64],
        bound_ns: u64,
    ) -> Option<[u64; 16]> {
        if !self.call(cap, op, w) {
            return None;
        }
        let deadline = now_ns() + bound_ns;
        loop {
            let now = now_ns();
            if now >= deadline {
                return None;
            }
            let ticks = yarm_user_rt::syscall::ticks_covering_ns(deadline - now);
            // SAFETY: init's own reply endpoint.
            match unsafe { yarm_user_rt::syscall::ipc_recv_v2_timeout_quiet(self.reply, ticks) } {
                Ok(Some(r)) if r.sender_tid == tid => {
                    let mut out = [0u64; 16];
                    for (i, o) in out.iter_mut().enumerate() {
                        if let Some(b) = r.message.as_slice().get(i * 8..i * 8 + 8) {
                            let mut a = [0u8; 8];
                            a.copy_from_slice(b);
                            *o = u64::from_le_bytes(a);
                        }
                    }
                    return Some(out);
                }
                Ok(Some(r)) => yarm_user_rt::user_log!(
                    "VP1_STRAY_REPLY sender_tid={} len={}",
                    r.sender_tid,
                    r.message.len
                ),
                Ok(None) => {}
                Err(_) => return None,
            }
        }
    }

    /// A direct-session command to client `c` (`(tid, send)`).
    fn d(&self, c: (u64, u64), w: [u64; 5]) -> [u64; 16] {
        // A sweep cell is up to 32 x 79 relayed VFS reads (seconds on x86 TCG, about a minute on
        // RISC-V): it gets its own bound; every other command the settle bound.
        let bound = if w[0] == D_SWEEP || w[0] == D_DUMP {
            SWEEP_BOUND_NS
        } else {
            SETTLE_NS
        };
        self.call16(c.1, c.0, VS1_OP_DIRECT, &w, bound)
            .unwrap_or([u64::MAX; 16])
    }

    /// Mount B's session counters.
    fn bc(&self) -> [u64; 16] {
        self.call16(
            self.b_send,
            self.b_tid,
            VS1_OP_DIRECT_COUNTERS,
            &[],
            SETTLE_NS,
        )
        .unwrap_or([u64::MAX; 16])
    }

    /// Log one I/O command's result and check its status and byte verdict.
    fn d_io(&mut self, tag: &str, c: (u64, u64), w: [u64; 5], want_n: u64) -> [u64; 16] {
        let r = self.d(c, w);
        yarm_user_rt::user_log!(
            "VS1_D_OP tag={} st={} n={} ok={} req={} pay={} copy={} maps={} lat={} at={}",
            tag,
            r[0],
            r[1],
            r[2],
            r[3],
            r[4],
            r[5],
            r[6],
            r[7],
            r[8]
        );
        self.check(tag, r[0] == 0 && r[1] == want_n && r[2] == 1);
        r
    }

    /// VFS-SESSION1 (3/3): the whole delegated-session witness.
    pub(super) fn direct(&mut self, pm_send: u64, pm_recv: u64, b_sessions: bool) {
        let (c0, c1, c2) = (self.clients[0], self.clients[1], self.clients[2]);
        yarm_user_rt::user_log!(
            "VS1_D_BEGIN len={} iters={} sessions_ready={} b_tid={} path={}",
            VS1_DFILE_LEN,
            SWEEP_ITERS,
            b_sessions as u8,
            self.b_tid,
            alloc::string::String::from_utf8_lossy(VS1_DIRECT_PATH)
        );
        self.check("d_sessions_ready", b_sessions);
        // ── acceptance: mount A held; client 1 opens and does direct I/O on mount B ─────────
        let o = self.d(c1, [D_OPEN, 0, RIGHTS_RW, 0, 0]);
        yarm_user_rt::user_log!(
            "VS1_D_OPEN c=1 slot=0 st={} fd={} id={} gen={} epoch={} instance={} reach={} lat={}",
            o[0],
            o[1],
            o[2],
            o[3],
            o[4],
            o[5],
            o[6],
            o[7]
        );
        self.check("d_open", o[0] == 0 && o[6] == 1);
        let (own_id, own_gen) = (o[2], o[3]);
        // Setup, before the measured window: the window's registration (the admin reach through
        // VFS, the client's map, the backend's map of the region).
        let bc_pre = self.bc();
        let reg = self.d(c1, [D_REG, 0, 2, 0, 0]);
        yarm_user_rt::user_log!(
            "VS1_D_REG c=1 st={} reg_id={} gen={} maps={} len={}",
            reg[0],
            reg[1],
            reg[2],
            reg[3],
            reg[4]
        );
        self.check("d_reg", reg[0] == 0);
        let bc_mid = self.bc();
        let armed = self.call(self.a_send, VP1_OP_HOLD_ARM, &[VS1_HOLD_MODE_RECEIVING]);
        let a_sent = self.oneshot(0, VP1_TARGET_HOLD);
        let mut ack = [NONE8];
        self.collect_until(&[self.a_tid], &mut ack, now_ns() + SETTLE_NS);
        let held = armed && a_sent && ack[0].is_some();
        let vq0 = self.vfs_counters();
        let bc0 = self.bc();
        self.d_io("rd_inline", c1, [D_READ, 0, 0, 64, 0], 64);
        self.d_io("wr_inline", c1, [D_WRITE, 0, 1000, 50, 7], 50);
        self.d_io("rd_tail", c1, [D_READ, 0, 990, 70, 0], 70);
        self.d_io("rd_reg", c1, [D_WREAD, 0, 100, 4000, 2000], 4000);
        self.d_io("wr_reg", c1, [D_WWRITE, 0, 0, 3000, 5000], 3000);
        // Over the write, its untouched neighbours, three pages and the end of the file.
        let tail = (VS1_DFILE_LEN - 4500) as u64;
        self.d_io("rd_reg_eof", c1, [D_WREAD, 0, 0, 8192, 4500], tail);
        let bc1 = self.bc();
        let vq1 = self.vfs_counters();
        // The coordinator releases A only now; A's request then completes (recovery).
        let released = self.call(self.a_send, VP1_OP_HOLD_RELEASE, &[]);
        let mut rest = [NONE8, NONE8];
        self.collect_until(&[self.a_tid, c0.0], &mut rest, now_ns() + SETTLE_NS);
        let a_ok = rest[1].is_some_and(|w| w[2] == 0);
        let dv = |i: usize| vq1[i].wrapping_sub(vq0[i]);
        let db = |i: usize, a: &[u64; 16], b: &[u64; 16]| b[i].wrapping_sub(a[i]);
        yarm_user_rt::user_log!(
            "VS1_D_ACCEPT held={} a_released={} a_ok={} vfs_d_req={} vfs_d_nr6={} vfs_d_nr7={}",
            held as u8,
            (released && rest[0].is_some()) as u8,
            a_ok as u8,
            dv(0),
            dv(2),
            dv(4)
        );
        yarm_user_rt::user_log!(
            "VS1_D_BACKEND d_inline_r={} d_inline_w={} d_reg_r={} d_reg_w={} d_window={} d_maps_steady={} d_maps_reg={}",
            db(C_INLINE_R, &bc0, &bc1),
            db(C_INLINE_W, &bc0, &bc1),
            db(C_REG_R, &bc0, &bc1),
            db(C_REG_W, &bc0, &bc1),
            db(C_WINDOW_BYTES, &bc0, &bc1),
            db(C_MAPS, &bc0, &bc1),
            db(C_MAPS, &bc_pre, &bc_mid)
        );
        self.check("d_held", held && released && a_ok);
        self.check("d_no_vfs", dv(0) == 0 && dv(2) == 0 && dv(4) == 0);
        self.check(
            "d_backend",
            db(C_INLINE_R, &bc0, &bc1) == 2
                && db(C_INLINE_W, &bc0, &bc1) == 1
                && db(C_REG_R, &bc0, &bc1) == 2
                && db(C_REG_W, &bc0, &bc1) == 1
                && db(C_WINDOW_BYTES, &bc0, &bc1) == 4000 + 3000 + tail
                && db(C_MAPS, &bc0, &bc1) == 0,
        );
        // ── semantics: a second, read-only session of client 1 (its own cursor) ────────────
        let o2 = self.d(c1, [D_OPEN, 1, RIGHTS_READ, 0, 0]);
        self.check("d_open_ro", o2[0] == 0 && o2[6] == 0);
        let sem: [(&str, [u64; 5], u64); 7] = [
            ("cur_0", [D_READ, 1, AT_CURSOR, 100, 0], 100),
            ("cur_100", [D_READ, 1, AT_CURSOR, 100, 0], 100),
            ("pread_6000", [D_READ, 1, 6000, 30, 0], 30),
            ("cur_200", [D_READ, 1, AT_CURSOR, 50, 0], 50),
            (
                "eof_short",
                [D_READ, 1, VS1_DFILE_LEN as u64 - 30, 100, 0],
                30,
            ),
            ("eof_zero", [D_READ, 1, VS1_DFILE_LEN as u64, 10, 0], 0),
            ("other_ofd", [D_READ, 0, AT_CURSOR, 10, 0], 10),
        ];
        for (tag, w, n) in sem {
            let r = self.d_io(tag, c1, w, n);
            let want_at = match tag {
                "cur_0" | "other_ofd" => 0,
                "cur_100" => 100,
                "cur_200" => 200,
                _ => w[2],
            };
            self.check("d_cursor", r[8] == want_at);
        }
        let p = self.d(c1, [D_PROBE, PROBE_NO_RIGHT, 1, 0, 0]);
        self.d_fail("no_right", p);
        // ── failure cases ─────────────────────────────────────────────────────────────────
        let cl = self.d(c1, [D_CLOSE, 1, 0, 0, 0]);
        self.check("d_close", cl[0] == 0);
        let p = self.d(c1, [D_PROBE, PROBE_STALE, 0, 0, 0]);
        self.d_fail("stale", p);
        let o3 = self.d(c2, [D_OPEN, 0, RIGHTS_READ, 0, 0]);
        self.check("d_open_c2", o3[0] == 0 && o3[6] == 1);
        let p = self.d(c2, [D_PROBE, PROBE_FOREIGN, own_id, own_gen, 0]);
        self.d_fail("foreign", p);
        let _ = self.d(c2, [D_CLOSE, 0, 0, 0, 0]);
        let u = self.d(c1, [D_UNREG, 0, 0, 0, 0]);
        let r2 = self.d(c1, [D_REG, 0, 1, 0, 0]);
        self.check("d_rereg", u[0] == 0 && r2[0] == 0);
        let p = self.d(c1, [D_PROBE, PROBE_STALE_REG, 0, 0, 0]);
        self.d_fail("stale_reg", p);
        self.d_handoff(c0, c2);
        self.d_owner_exit(pm_send, pm_recv, c1);
        // ── the size sweep (client 1, slot 0: read/write session, a 4-page window) ─────────
        let u = self.d(c1, [D_UNREG, 0, 0, 0, 0]);
        let r4 = self.d(c1, [D_REG, 0, 4, 0, 0]);
        self.check("d_sweep_reg", u[0] == 0 && r4[0] == 0);
        let methods = [M_RELAY, M_INLINE, M_REG_AMORTIZED, M_REG_UNAMORTIZED];
        for (k, size) in SWEEP_SIZES.iter().enumerate() {
            // The method order rotates with the size (pre-declared), so no method always runs
            // first after a size change.
            for j in 0..methods.len() {
                let m = methods[(j + k) % methods.len()];
                let s = self.d(c1, [D_SWEEP, m, *size as u64, 0, 0]);
                if s[10] != SWEEP_ITERS as u64 {
                    yarm_user_rt::user_log!("VS1_D_SWEEP_FAIL m={} z={} st={}", m, size, s[0]);
                    self.check("d_sweep", false);
                    continue;
                }
                yarm_user_rt::user_log!(
                    "VS1_D_SWEEP m={} z={} ok={} bad={} errs={} bytes={} t0={} t1={} req={} pay={} copy={} maps={}",
                    m,
                    size,
                    s[0],
                    s[1],
                    s[2],
                    s[3],
                    s[4],
                    s[5],
                    s[6],
                    s[7],
                    s[8],
                    s[9]
                );
                self.check("d_sweep", s[0] == SWEEP_ITERS as u64);
                let _ = self.d(c1, [D_DUMP, m, *size as u64, 0, 0]);
            }
        }
        let u = self.d(c1, [D_UNREG, 0, 0, 0, 0]);
        let cl = self.d(c1, [D_CLOSE, 0, 0, 0, 0]);
        self.check("d_end", u[0] == 0 && cl[0] == 0);
        let bce = self.bc();
        yarm_user_rt::user_log!(
            "VS1_D_END fails={} live={} opened={} closed={} released_windows={}",
            self.fails,
            live(&bce),
            bce[C_OPENED],
            bce[C_CLOSED],
            released_windows(&bce)
        );
    }

    fn d_fail(&mut self, tag: &str, p: [u64; 16]) {
        yarm_user_rt::user_log!("VS1_D_FAIL tag={} st={} as_expected={}", tag, p[0], p[1]);
        self.check(tag, p[1] == 1);
        let _ = ST_REG_STALE;
    }

    /// A session OPEN whose reply cannot be delivered: queued on mount B's lane behind a held
    /// request, abandoned by its deadline; VFS must roll the backend's session back.
    fn d_handoff(&mut self, c0: (u64, u64), c2: (u64, u64)) {
        let bc0 = self.bc();
        let armed = self.call(self.b_send, VP1_OP_HOLD_ARM, &[VS1_HOLD_MODE_RECEIVING]);
        let held = self.oneshot(0, VS1_TARGET_B_HOLD);
        let mut ack = [NONE8];
        self.collect_until(&[self.b_tid], &mut ack, now_ns() + SETTLE_NS);
        let s = self.call(
            c2.1,
            VS1_OP_ABANDON,
            &[VS1_TARGET_B_SESSION, 1, 30_000_000 * TIME_SCALE, 0],
        );
        let mut ab = [NONE8];
        self.collect_until(&[c2.0], &mut ab, now_ns() + SETTLE_NS);
        let released = self.call(self.b_send, VP1_OP_HOLD_RELEASE, &[]);
        let mut rest = [NONE8, NONE8];
        self.collect_until(&[self.b_tid, c0.0], &mut rest, now_ns() + SETTLE_NS);
        let _ = self.settle_vfs();
        let bc1 = self.bc();
        let timed_out = ab[0].map(|w| w[0]).unwrap_or(u64::MAX);
        yarm_user_rt::user_log!(
            "VS1_D_HANDOFF held={} timed_out={} d_opened={} d_closed={} live_before={} live_after={}",
            (armed && held && ack[0].is_some() && s && released) as u8,
            timed_out,
            bc1[C_OPENED].wrapping_sub(bc0[C_OPENED]),
            bc1[C_CLOSED].wrapping_sub(bc0[C_CLOSED]),
            live(&bc0),
            live(&bc1)
        );
        self.check(
            "d_handoff",
            timed_out == 1
                && bc1[C_OPENED] == bc0[C_OPENED] + 1
                && bc1[C_CLOSED] == bc0[C_CLOSED] + 1
                && live(&bc1) == live(&bc0),
        );
    }

    /// An owner that exits with a live session and a registered window: VFS's reclaim of its
    /// descriptors ends the session at the backend, and the window goes with it.
    fn d_owner_exit(&mut self, pm_send: u64, pm_recv: u64, driver: (u64, u64)) {
        let Some(x) = super::super::spawn_v5_cap(pm_send, pm_recv, 11, [0, 0, 0, 0], 1) else {
            self.check("d_exit_spawn", false);
            return;
        };
        if let Ok(setup) = Message::with_header(
            0,
            VP1_OP_CLIENT_SETUP,
            Message::FLAG_CAP_TRANSFER,
            Some(self.vfs),
            &20u64.to_le_bytes(),
        ) {
            // SAFETY: init's SEND capability to the new client; a transfer of init's copy.
            let ok = unsafe { yarm_user_rt::syscall::ipc_send(x.1, &setup) }.is_ok();
            self.check("d_exit_setup", ok);
        }
        let o = self.d(x, [D_OPEN, 0, RIGHTS_RW, 0, 0]);
        let r = self.d(x, [D_REG, 0, 1, 0, 0]);
        let bc0 = self.bc();
        let e = self.d(x, [D_EXIT, 0, 0, 0, 0]);
        sleep_ns(100_000_000 * TIME_SCALE);
        // Any request through mount B's lane runs VFS's housekeeping there (dead-session reclaim).
        let s = self.oneshot(1, VP1_TARGET_B);
        let mut sr = [NONE8];
        self.collect_until(&[driver.0], &mut sr, now_ns() + SETTLE_NS);
        let _ = self.settle_vfs();
        let bc1 = self.bc();
        yarm_user_rt::user_log!(
            "VS1_D_EXIT x_tid={} open={} reg={} exit={} d_closed={} d_released_windows={} live_before={} live_after={}",
            x.0,
            o[0],
            r[0],
            e[0],
            bc1[C_CLOSED].wrapping_sub(bc0[C_CLOSED]),
            released_windows(&bc1).wrapping_sub(released_windows(&bc0)),
            live(&bc0),
            live(&bc1)
        );
        self.check(
            "d_owner_exit",
            o[0] == 0
                && r[0] == 0
                && s
                && bc1[C_CLOSED] == bc0[C_CLOSED] + 1
                && released_windows(&bc1) == released_windows(&bc0) + 1
                && live(&bc1) + 1 == live(&bc0),
        );
    }
}
