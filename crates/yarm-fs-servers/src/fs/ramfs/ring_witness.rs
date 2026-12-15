// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan
//! VFS-RING1 — the queue-pair half of the VFS benchmark (`vfs-ring-witness`, with
//! `vfs-perf-witness`; default off). A client instance (ramfs_srv in its client role, see
//! `perf_witness`) opens `/ram/b/vr1-file` as a delegated session through VFS, registers a
//! control area and data windows with mount B's backend, binds a queue pair
//! (`yarm_user_rt::file_ring`) and runs init's [`VR1_OP_RING`] commands: the acceptance
//! (fill / io / drain), the forced wake races, the lifetime cases, and the benchmark cells
//! interleaved with the warm registered direct RPC (`DirectFile::read_window`) on the same
//! windows, byte ranges, file offsets and bytes.
//!
//! Every byte a read returns is checked against [`vr1_byte`]. Nothing is logged while a timed
//! cell runs; [`R_DUMP`] logs its raw latency samples afterwards (`VR1_S`).

use yarm_ipc_abi::file_session_abi::{SESSION_RIGHT_READ, SESSION_RIGHT_WRITE};
use yarm_ipc_abi::regio_abi::{REG_DIR_BOTH, REG_PAGE_BYTES};
use yarm_ipc_abi::ring_abi::{
    RACE_CQ_BEFORE_ARM, RingHeader as H, SQE_F_EXPLICIT_OFFSET, SQE_OP_READ, SQE_OP_WRITE, Sqe,
};
use yarm_user_rt::file_ring::{BufPool, Completion, LeaseError, RingError, RingQueue};
use yarm_user_rt::file_session::{DirectFile, RegBuf, SessionError, TransferCost, Window};
use yarm_user_rt::syscall as sys;

/// init → client: `[cmd, a, b, c, d]` (one of the `R_*` commands); the reply is up to 16 words.
pub const VR1_OP_RING: u16 = 0x760E;
/// init → mount B's instance: its ring counters (`RingCounters`, 16 words, see `ring_counters`).
pub const VR1_OP_RING_COUNTERS: u16 = 0x760F;

pub const VR1_PATH: &[u8] = b"/ram/b/vr1-file";
pub const VR1_FILE_LEN: usize = 65536;
/// Pages per registered region (the `regio` maximum): control areas and data windows alike.
pub const VR1_REGION_PAGES: usize = 4;
pub const VR1_REGION_BYTES: usize = VR1_REGION_PAGES * REG_PAGE_BYTES as usize;
/// Where a client maps its regions: one per 64 KiB stride, bump-allocated.
const REGION_VA: usize = 0x3800_0000;
const REGION_STRIDE: usize = 0x1_0000;
const REGION_MAX: usize = 48;

pub const R_SETUP: u64 = 1;
pub const R_FILL: u64 = 2;
pub const R_STATUS: u64 = 3;
pub const R_IO: u64 = 4;
pub const R_DRAIN: u64 = 5;
pub const R_RACE: u64 = 6;
pub const R_BENCH: u64 = 7;
pub const R_DUMP: u64 = 8;
pub const R_LIFE: u64 = 9;
pub const R_TEARDOWN: u64 = 10;
pub const R_EXIT: u64 = 11;

pub const PATH_RING: u64 = 1;
pub const PATH_RPC: u64 = 2;

pub const LIFE_OVERLAP: u64 = 1;
pub const LIFE_STALE_REG: u64 = 2;
pub const LIFE_DROPPED: u64 = 3;
pub const LIFE_CLOSE: u64 = 4;
pub const LIFE_FORK: u64 = 5;
/// VFS-FORK1: registered windows (synchronous transfers, a new pool, a new ring's control area
/// and a pre-fork lease) across a fork; then fresh windows registered after it.
pub const LIFE_FORK_WINDOW: u64 = 6;

/// VFS-FORK1: the file offset the fork-window case writes (restored to the fixture at its end).
pub const FW_OFF: u64 = 40960;
/// VFS-FORK1: the 64-byte patterns of the fork-window case, distinct from each other and from
/// the fixture: `P0` written before the fork, `Q` left in the window before the fork (never
/// written to the file by a correct runtime), `P1` the parent's bytes after the fork, `S` a read
/// destination's sentinel, `P2` the fresh ring's WRITE.
pub const FW_P0: u8 = 0xA1;
pub const FW_Q: u8 = 0x37;
pub const FW_P1: u8 = 0xC5;
pub const FW_S: u8 = 0x5A;
pub const FW_P2: u8 = 0x7E;
/// Byte `i` of the pattern seeded `seed`.
pub const fn fw_byte(seed: u8, i: usize) -> u8 {
    seed.wrapping_add((i as u8).wrapping_mul(3))
}
/// VFS-FORK1 result words for a refusal because the process forked: a synchronous transfer or
/// registration (`SessionError::Forked`) and a pool's adoption or lease (`LeaseError::Forked`).
/// `RingError::Forked` keeps its word (`0x5_0004`).
pub const FW_SESSION_FORKED: u64 = 0x6_0000;
pub const FW_POOL_FORKED: u64 = 0x6_0001;
/// A pool's refusal for any other reason.
pub const FW_POOL_OTHER: u64 = 0x6_0002;
/// `RingError::Forked`'s word (`err_word`).
pub const FW_RING_FORKED: u64 = 0x5_0004;

/// The benchmark's pre-declared cells: transfer sizes, depths, operations per run; a cell runs
/// only where `depth * size` fits the client's data windows (exclusive ranges for reads).
pub const BENCH_SIZES: [usize; 3] = [64, 4096, 16384];
pub const BENCH_DEPTHS: [usize; 4] = [1, 8, 32, 128];
pub const BENCH_OPS: usize = 256;
pub const BENCH_DATA_WINDOWS: usize = 8;
pub const BENCH_RING_ENTRIES: u32 = 128;
pub const fn bench_cell_fits(size: usize, depth: usize) -> bool {
    size * depth <= BENCH_DATA_WINDOWS * VR1_REGION_BYTES
}
/// Samples per `VR1_S` line (10 values of up to 10 digits fit a printk record).
pub const VR1_DUMP_PER_LINE: usize = 10;

/// Byte `off` of the fixture.
pub const fn vr1_byte(off: usize) -> u8 {
    ((off * 13) ^ (off >> 7) ^ 0x3C) as u8
}

/// Seed the fixture on mount B's instance.
pub fn seed_ring_file(
    backend: &mut super::tree::RamFsBackend,
) -> Result<(), super::tree::RamFsError> {
    backend.create_file(VR1_PATH)?;
    let fd = backend.open_path(VR1_PATH)?;
    let mut chunk = [0u8; 512];
    let mut off = 0;
    while off < VR1_FILE_LEN {
        for (i, b) in chunk.iter_mut().enumerate() {
            *b = vr1_byte(off + i);
        }
        backend.write_bytes(fd, &chunk)?;
        off += chunk.len();
    }
    backend.close_fd(fd)?;
    Ok(())
}

/// The ring counters as init reads them.
pub fn ring_counters(d: &super::session::DirectServer) -> [u64; 16] {
    let c = &d.rings.counters;
    [
        c.created,
        c.destroyed,
        c.torn_down,
        c.accepted,
        c.completed,
        c.refused_entries,
        c.conflicts,
        c.batches,
        c.passes,
        c.cq_full_stops,
        c.idle_arms,
        c.arm_found_work,
        c.futex_wakes,
        c.doorbells,
        c.race_pauses,
        (d.rings.live() as u64) | (d.counters.refused_owner << 16) | (d.counters.closed << 40),
    ]
}

fn now_ns() -> u64 {
    sys::clock_gettime(sys::CLOCK_MONOTONIC)
        .ok()
        .and_then(|t| t.as_ns())
        .unwrap_or(0)
}

/// Witness bounds: generous in a quiet image, x8 in an instrumented one (every kernel line goes
/// through the serial console there).
const fn scale() -> u64 {
    if cfg!(feature = "console-quiet") {
        1
    } else {
        8
    }
}
const WAIT_NS: u64 = 1_000_000_000;

fn err_word(e: RingError) -> u64 {
    match e {
        RingError::Session(SessionError::Status(s)) => u64::from(s),
        RingError::Session(SessionError::Reg(r)) => 0x1_0000 | u64::from(r),
        RingError::Session(_) => 0x3_0000,
        RingError::Status(s, r) => 0x4_0000 | (u64::from(r) << 8) | u64::from(s),
        RingError::BadHeader => 0x5_0000,
        RingError::Full => 0x5_0001,
        RingError::BadLease => 0x5_0002,
        RingError::Dead => 0x5_0003,
        RingError::Forked => 0x5_0004,
    }
}

fn sess_word(e: SessionError) -> u64 {
    match e {
        SessionError::Status(s) => u64::from(s),
        SessionError::Reg(r) => 0x1_0000 | u64::from(r),
        SessionError::TooLarge => 0x2_0000,
        SessionError::Malformed => 0x3_0000,
        SessionError::Ipc => u64::MAX,
        SessionError::Forked => FW_SESSION_FORKED,
    }
}

/// One client's queue-pair state (static: the ring's in-flight table and the samples are large).
pub struct RingClient {
    file: Option<DirectFile>,
    reach: Option<(u64, u64)>,
    admin: Option<u64>,
    ring: Option<RingQueue>,
    pool: BufPool,
    pool_gen: u32,
    next_region: usize,
    /// The acceptance fill: per 64-byte slot, how many completions arrived.
    seen: [u8; 256],
    filled: u32,
    samples: [u32; BENCH_OPS],
    n_samples: usize,
    last_cell: [u64; 5],
}

impl Default for RingClient {
    fn default() -> Self {
        Self::new()
    }
}

/// What a batch of reaped completions looks like to the bench (leases come back here).
struct Got {
    c: [Option<Completion>; 256],
    n: usize,
}

impl RingClient {
    pub const fn new() -> Self {
        Self {
            file: None,
            reach: None,
            admin: None,
            ring: None,
            pool: BufPool::new(1),
            pool_gen: 1,
            next_region: 0,
            seen: [0; 256],
            filled: 0,
            samples: [0; BENCH_OPS],
            n_samples: 0,
            last_cell: [0; 5],
        }
    }

    fn region(&mut self) -> Result<Window, SessionError> {
        let f = self.file.as_ref().ok_or(SessionError::Ipc)?;
        let admin = match self.admin {
            Some(a) => a,
            None => {
                let a = f.admin_reach()?;
                self.admin = Some(a);
                a
            }
        };
        if self.next_region >= REGION_MAX {
            return Err(SessionError::TooLarge);
        }
        let va = REGION_VA + self.next_region * REGION_STRIDE;
        self.next_region += 1;
        // SAFETY: a range this client reserves for its regions, used once each.
        let buf = unsafe { RegBuf::map(va, VR1_REGION_BYTES) }?;
        // SAFETY: just mapped writable, backed by its object, which this process owns.
        match unsafe { f.register(admin, buf, REG_DIR_BOTH) } {
            Ok(w) => Ok(w),
            Err((e, b)) => {
                // SAFETY: this process's own buffer; not registered.
                let _ = unsafe { sys::release_shared_region_range(b.cap, b.va, b.len) };
                Err(e)
            }
        }
    }

    fn open(&mut self, vfs: Option<u64>, recv: u64, rights: u64) -> Result<(), SessionError> {
        let vfs = vfs.ok_or(SessionError::Ipc)?;
        // SAFETY: init's VFS SEND capability, this instance's endpoint, and a reach VFS gave
        // this process for the backend (when it has one).
        let f = unsafe { DirectFile::open(vfs, recv, VR1_PATH, rights, self.reach) }?;
        self.reach = Some((f.grant.instance, f.backend));
        self.file = Some(f);
        Ok(())
    }

    /// A fresh pool (after the session that registered the old one's windows ended).
    fn new_pool(&mut self) {
        self.pool_gen += 1;
        self.pool = BufPool::new(self.pool_gen);
    }

    fn make_ring(&mut self, entries: u32, data_windows: usize) -> Result<(), u64> {
        for _ in 0..data_windows {
            let w = self.region().map_err(sess_word)?;
            self.pool.add(w).map_err(|_| 0x6_0000u64)?;
        }
        let ctrl = self.region().map_err(sess_word)?;
        let f = self.file.as_ref().ok_or(u64::MAX)?;
        let mut q = RingQueue::create(f, ctrl, entries).map_err(|(e, _)| err_word(e))?;
        q.bell_always = cfg!(feature = "vfs-ring-nc-bell-per-op");
        self.ring = Some(q);
        Ok(())
    }

    fn check_read(&self, c: &Completion, file_off: usize) -> bool {
        let want = (c.lease.len as usize).min(VR1_FILE_LEN.saturating_sub(file_off));
        c.status == 0
            && c.value as usize == want
            && self.pool.bytes(&c.lease).is_some_and(|b| {
                b[..want]
                    .iter()
                    .enumerate()
                    .all(|(i, x)| *x == vr1_byte(file_off + i))
            })
    }

    fn reap_into(&mut self, got: &mut Got) {
        let Some(q) = self.ring.as_mut() else { return };
        q.reap(|c| {
            if got.n < got.c.len() {
                got.c[got.n] = Some(c);
                got.n += 1;
            }
        });
    }

    /// Wait (bounded) until a completion is posted or the ring died. Returns false on timeout.
    fn wait(&mut self, ns: u64) -> bool {
        let Some(q) = self.ring.as_mut() else {
            return false;
        };
        q.wait(Some(now_ns() + ns * scale()))
    }

    /// One `VR1_OP_RING` command; returns the reply words.
    pub fn command(&mut self, vfs: Option<u64>, recv: u64, w: [u64; 5]) -> [u64; 16] {
        let mut out = [0u64; 16];
        let [cmd, a, b, c, d] = w;
        match cmd {
            R_SETUP => {
                // [entries, data windows, rights]
                let rights = if c == 0 {
                    SESSION_RIGHT_READ | SESSION_RIGHT_WRITE
                } else {
                    c
                };
                if let Err(e) = self.open(vfs, recv, rights) {
                    out[0] = sess_word(e);
                    return out;
                }
                self.new_pool();
                match self.make_ring(a as u32, b as usize) {
                    Ok(()) => {
                        let q = self.ring.as_ref().expect("made");
                        let f = self.file.as_ref().expect("open");
                        out[..8].copy_from_slice(&[
                            0,
                            u64::from(q.ring_id),
                            u64::from(q.ring_generation),
                            q.epoch,
                            u64::from(q.entries()),
                            b,
                            u64::from(f.grant.session.id),
                            u64::from(f.grant.session.generation),
                        ]);
                    }
                    Err(e) => out[0] = e,
                }
            }
            R_FILL => out = self.fill(a as u32, b as u32),
            R_STATUS => out = self.status(),
            R_IO => out = self.io(a as usize, b as usize),
            R_DRAIN => out = self.drain(),
            R_RACE => out = self.race(a as u32, b),
            R_BENCH => out = self.bench(a, b as usize, c as usize, d as usize),
            R_DUMP => out[1] = self.dump(a) as u64,
            R_LIFE => out = self.life(vfs, recv, a),
            R_TEARDOWN => out = self.teardown(),
            R_EXIT => {}
            _ => out[0] = u64::MAX,
        }
        out
    }

    fn header_words(&self) -> [u64; 6] {
        let Some(q) = self.ring.as_ref() else {
            return [u64::MAX; 6];
        };
        [
            u64::from(q.header(H::SQ_HEAD)),
            u64::from(q.header(H::CQ_TAIL)),
            u64::from(q.unaccepted()),
            u64::from(q.ready()),
            q.in_flight() as u64,
            u64::from(q.header(H::CQ_SPACE_WANTED)),
        ]
    }

    /// Acceptance A: `n1` 64-byte reads completed and left undrained (the CQ full when `n1` is
    /// the ring's size), then `n2` more submitted and published (they wait in the SQ).
    fn fill(&mut self, n1: u32, n2: u32) -> [u64; 16] {
        let mut out = [0u64; 16];
        self.seen = [0; 256];
        self.filled = 0;
        let mut st = 0;
        for k in 0..(n1 + n2).min(256) {
            if k == n1 {
                // The first batch must be completed (posted, unreaped) before the second goes.
                let deadline = now_ns() + 4 * WAIT_NS * scale();
                while self.ring.as_ref().is_some_and(|q| q.ready() < n1) && now_ns() < deadline {
                    if !self.wait(WAIT_NS) {
                        break;
                    }
                }
            }
            let Ok(l) = self.pool.lease(0, k * 64, 64, true) else {
                st = 2;
                break;
            };
            let Some(q) = self.ring.as_mut() else {
                st = 3;
                break;
            };
            if let Err((e, l)) = q.submit(&self.pool, SQE_OP_READ, l, u64::from(k) * 64) {
                let _ = self.pool.release(l);
                st = err_word(e);
                break;
            }
            self.filled += 1;
            if k + 1 == n1 || k + 1 == n1 + n2 {
                let _ = q.publish();
            }
        }
        // Let the backend reach its stop on the full CQ (it arms and sleeps).
        sys::nanosleep(&sys::Timespec::from_ns(20_000_000 * scale()), None).ok();
        out[0] = st;
        out[1..7].copy_from_slice(&self.header_words());
        out[7] = u64::from(self.filled);
        out
    }

    fn status(&self) -> [u64; 16] {
        let mut out = [0u64; 16];
        out[1..7].copy_from_slice(&self.header_words());
        if let Some(q) = self.ring.as_ref() {
            out[7] = q.stats.doorbells;
            out[8] = q.stats.reverse_bells;
        }
        out
    }

    /// Acceptance B: `n` byte-checked reads of `size` bytes, then a 512-byte write, its read-back
    /// and the fixture's restoration, all on this client's own ring, completed before returning.
    fn io(&mut self, n: usize, size: usize) -> [u64; 16] {
        let mut out = [0u64; 16];
        let t0 = now_ns();
        let (mut ok, mut bad, mut done) = (0u64, 0u64, 0u64);
        let wr_at = 61440usize;
        let step = |me: &mut Self,
                    op: u8,
                    off: u32,
                    len: u32,
                    file_off: usize,
                    fill: Option<u8>|
         -> Option<Completion> {
            let mut l = me.pool.lease(0, off, len, true).ok()?;
            if let Some(seed) = fill {
                for (i, x) in me.pool.bytes_mut(&mut l)?.iter_mut().enumerate() {
                    *x = seed.wrapping_add(i as u8);
                }
            }
            let q = me.ring.as_mut()?;
            if q.submit(&me.pool, op, l, file_off as u64).is_err() {
                return None;
            }
            q.publish().ok()?;
            let deadline = now_ns() + 4 * WAIT_NS * scale();
            let mut got = Got {
                c: [const { None }; 256],
                n: 0,
            };
            while got.n == 0 && now_ns() < deadline {
                me.wait(WAIT_NS);
                me.reap_into(&mut got);
            }
            got.c[0].take()
        };
        for k in 0..n {
            let file_off = k * size;
            match step(self, SQE_OP_READ, 0, size as u32, file_off, None) {
                Some(c) => {
                    done += 1;
                    if self.check_read(&c, file_off) {
                        ok += 1;
                    } else {
                        bad += 1;
                    }
                    let _ = self.pool.release(c.lease);
                }
                None => bad += 1,
            }
        }
        // Write a pattern, read it back, restore the fixture's bytes.
        let mut write_ok = false;
        if let Some(c) = step(self, SQE_OP_WRITE, 0, 512, wr_at, Some(0x5A)) {
            let wrote = c.status == 0 && c.value == 512;
            let _ = self.pool.release(c.lease);
            if let Some(c) = step(self, SQE_OP_READ, 1024, 512, wr_at, None) {
                let back = self.pool.bytes(&c.lease).is_some_and(|b| {
                    b.iter()
                        .enumerate()
                        .all(|(i, x)| *x == 0x5Au8.wrapping_add(i as u8))
                });
                let _ = self.pool.release(c.lease);
                if let Ok(mut l) = self.pool.lease(0, 2048, 512, true) {
                    if let Some(b) = self.pool.bytes_mut(&mut l) {
                        for (i, x) in b.iter_mut().enumerate() {
                            *x = vr1_byte(wr_at + i);
                        }
                    }
                    let _ = self.pool.release(l);
                }
                if let Some(c) = step(self, SQE_OP_WRITE, 2048, 512, wr_at, None) {
                    write_ok = wrote && back && c.status == 0 && c.value == 512;
                    let _ = self.pool.release(c.lease);
                }
            }
        }
        let t1 = now_ns();
        let q = self.ring.as_ref();
        out[..9].copy_from_slice(&[
            0,
            n as u64,
            ok,
            bad,
            done,
            t1 - t0,
            q.map(|q| q.stats.doorbells).unwrap_or(0),
            q.map(|q| q.stats.unknown_cqes).unwrap_or(0),
            write_ok as u64,
        ]);
        out
    }

    /// Acceptance A, second half: reap everything (the reverse wake brings the rest), checking
    /// every byte and that each slot completed exactly once.
    fn drain(&mut self) -> [u64; 16] {
        let mut out = [0u64; 16];
        let (mut completed, mut bad) = (0u64, 0u64);
        let deadline = now_ns() + 8 * WAIT_NS * scale();
        while completed < u64::from(self.filled) && now_ns() < deadline {
            let mut got = Got {
                c: [const { None }; 256],
                n: 0,
            };
            self.reap_into(&mut got);
            for c in got.c.iter_mut().take(got.n) {
                let c = c.take().expect("filled");
                let slot = (c.lease.off / 64) as usize;
                if slot < 256 {
                    self.seen[slot] = self.seen[slot].saturating_add(1);
                }
                if !self.check_read(&c, slot * 64) {
                    bad += 1;
                }
                completed += 1;
                let _ = self.pool.release(c.lease);
            }
            if got.n == 0 {
                self.wait(WAIT_NS);
            }
        }
        let n = self.filled as usize;
        let once = self.seen[..n].iter().filter(|&&x| x == 1).count() as u64;
        let dup = self.seen[..n].iter().filter(|&&x| x > 1).count() as u64;
        let missing = self.seen[..n].iter().filter(|&&x| x == 0).count() as u64;
        let q = self.ring.as_ref();
        out[..11].copy_from_slice(&[
            0,
            u64::from(self.filled),
            completed,
            once,
            dup + q.map(|q| q.stats.unknown_cqes).unwrap_or(0),
            missing,
            bad,
            q.map(|q| q.stats.reverse_bells).unwrap_or(0),
            q.map(|q| q.stats.doorbells).unwrap_or(0),
            q.map(|q| q.stats.futex_waits).unwrap_or(0),
            self.pool.outstanding() as u64,
        ]);
        out
    }

    /// A forced race at `point` (`RACE_*`): ask the backend to pause there, act while it waits,
    /// let it go, and see whether the entry completes without help. `k` picks the byte range.
    fn race(&mut self, point: u32, k: u64) -> [u64; 16] {
        let mut out = [0u64; 16];
        let off = (k as u32 % 64) * 64;
        let Some(entries) = self.ring.as_ref().map(|q| q.entries()) else {
            out[0] = u64::MAX;
            return out;
        };
        let bells0 = self.ring.as_ref().map(|q| q.stats.doorbells).unwrap_or(0);
        let rbells0 = self
            .ring
            .as_ref()
            .map(|q| q.stats.reverse_bells)
            .unwrap_or(0);
        if point == RACE_CQ_BEFORE_ARM {
            // Fill the CQ (completed, unreaped) and leave one more entry in the SQ.
            for j in 0..entries {
                let Ok(l) = self.pool.lease(2, j * 64, 64, true) else {
                    out[0] = 2;
                    return out;
                };
                let q = self.ring.as_mut().expect("ring");
                if let Err((e, l)) = q.submit(&self.pool, SQE_OP_READ, l, u64::from(j) * 64) {
                    let _ = self.pool.release(l);
                    out[0] = err_word(e);
                    return out;
                }
            }
            let _ = self.ring.as_mut().expect("ring").publish();
            let deadline = now_ns() + 4 * WAIT_NS * scale();
            while self.ring.as_ref().is_some_and(|q| q.ready() < entries) && now_ns() < deadline {
                self.wait(WAIT_NS);
            }
        }
        let q = self.ring.as_mut().expect("ring");
        q.set_header(H::RACE_GO, 0);
        q.set_header(H::RACE_REQUEST, point);
        let Ok(l) = self.pool.lease(1, off, 64, true) else {
            out[0] = 2;
            return out;
        };
        let q = self.ring.as_mut().expect("ring");
        let pre_published = point == RACE_CQ_BEFORE_ARM;
        if pre_published {
            // The extra entry: published now, so the backend's pass finds the CQ full and arms.
            if let Err((e, l)) = q.submit(&self.pool, SQE_OP_READ, l, u64::from(off)) {
                let _ = self.pool.release(l);
                out[0] = err_word(e);
                return out;
            }
            let _ = q.publish();
        } else {
            // Wake the backend so its next idle transition takes the pause.
            q.doorbell();
            // (the lease goes in below, while the backend waits)
            let deadline = now_ns() + 2 * WAIT_NS * scale();
            while q.header(H::RACE_PHASE) != point && now_ns() < deadline {
                let _ = sys::yield_now();
            }
            out[6] = (q.header(H::RACE_PHASE) == point) as u64;
            let bells_before = q.stats.doorbells;
            if let Err((e, l)) = q.submit(&self.pool, SQE_OP_READ, l, u64::from(off)) {
                let _ = self.pool.release(l);
                out[0] = err_word(e);
                return out;
            }
            let _ = q.publish();
            out[2] = q.stats.doorbells - bells_before;
            q.set_header(H::RACE_GO, point);
        }
        if pre_published {
            let deadline = now_ns() + 2 * WAIT_NS * scale();
            while q.header(H::RACE_PHASE) != point && now_ns() < deadline {
                let _ = sys::yield_now();
            }
            out[6] = (q.header(H::RACE_PHASE) == point) as u64;
            // Drain while the backend is paused before arming: it has not asked for space yet,
            // so this drain rings nothing.
            let mut got = Got {
                c: [const { None }; 256],
                n: 0,
            };
            let rb = q.stats.reverse_bells;
            self.reap_into(&mut got);
            for c in got.c.iter_mut().take(got.n) {
                let c = c.take().expect("filled");
                let _ = self.pool.release(c.lease);
            }
            let q = self.ring.as_mut().expect("ring");
            out[2] = q.stats.reverse_bells - rb;
            q.set_header(H::RACE_GO, point);
        }
        // Now the entry must complete without further help.
        let t0 = now_ns();
        let mut got = Got {
            c: [const { None }; 256],
            n: 0,
        };
        let deadline = t0 + WAIT_NS * scale();
        while got.n == 0 && now_ns() < deadline {
            if !self.wait(WAIT_NS) {
                break;
            }
            self.reap_into(&mut got);
        }
        let stranded = got.n == 0;
        out[5] = now_ns() - t0;
        if stranded {
            // Rescue: one doorbell, so the boot goes on; the run still records the strand.
            if let Some(q) = self.ring.as_mut() {
                q.doorbell();
            }
            let deadline = now_ns() + 4 * WAIT_NS * scale();
            while got.n == 0 && now_ns() < deadline {
                self.wait(WAIT_NS);
                self.reap_into(&mut got);
            }
        }
        let mut ok = 0;
        for c in got.c.iter_mut().take(got.n) {
            let c = c.take().expect("filled");
            if self.check_read(&c, c.lease.off as usize) {
                ok += 1;
            }
            let _ = self.pool.release(c.lease);
        }
        let q = self.ring.as_ref().expect("ring");
        out[0] = 0;
        out[1] = stranded as u64;
        out[3] = ok;
        out[4] = got.n as u64;
        out[7] = q.stats.doorbells - bells0;
        out[8] = q.stats.reverse_bells - rbells0;
        out
    }

    /// The lease for op slot `slot` of a cell of `size` bytes: window `slot*size / region`.
    fn slot_lease(&mut self, size: usize, slot: usize) -> Option<yarm_user_rt::file_ring::Lease> {
        let at = slot * size;
        self.pool
            .lease(
                (at / VR1_REGION_BYTES) as u8,
                (at % VR1_REGION_BYTES) as u32,
                size as u32,
                true,
            )
            .ok()
    }

    /// One benchmark run: `ops` reads of `size` bytes, op `i` into slot `i % depth` at file offset
    /// `(i % (FILE_LEN / size)) * size`; `path` the ring (up to `depth` in flight) or the warm
    /// registered direct RPC (one at a time, the same slots and offsets).
    fn bench(&mut self, path: u64, size: usize, depth: usize, ops: usize) -> [u64; 16] {
        let mut out = [0u64; 16];
        let ops = ops.min(BENCH_OPS);
        self.last_cell = [path, size as u64, depth as u64, ops as u64, 0];
        self.n_samples = 0;
        if !bench_cell_fits(size, depth) || self.ring.is_none() {
            out[0] = 1;
            return out;
        }
        let offs = VR1_FILE_LEN / size;
        let file_off = |i: usize| (i % offs) * size;
        let mut leases: [Option<yarm_user_rt::file_ring::Lease>; 128] = [const { None }; 128];
        for (s, l) in leases.iter_mut().enumerate().take(depth) {
            *l = self.slot_lease(size, s);
            if l.is_none() {
                out[0] = 2;
                return out;
            }
        }
        let (mut bytes, mut bad, mut done) = (0u64, 0u64, 0usize);
        let (mut out_max, mut out_sum) = (0u64, 0u64);
        let mut stalls = 0u64;
        let mut stall_total = 0u64;
        let s0 = self.ring.as_ref().map(|q| q.stats).unwrap_or_default();
        let t0 = now_ns();
        if path == PATH_RPC {
            let file = self.file.expect("open");
            for i in 0..ops {
                let slot = i % depth;
                let l = leases[slot].as_ref().expect("leased");
                let (win, off, len) = (l.win, l.off as usize, l.len as usize);
                let Some(w) = self.pool.window_mut(win) else {
                    bad += 1;
                    continue;
                };
                let mut cost = TransferCost::default();
                let a = now_ns();
                let r = file.read_window(w, off, len, Some(file_off(i) as u64), &mut cost);
                let b = now_ns();
                self.samples[i] = (b - a).min(u32::MAX as u64) as u32;
                let fo = file_off(i);
                let good = r.is_ok_and(|n| n == len)
                    && w.bytes()[off..off + len]
                        .iter()
                        .enumerate()
                        .all(|(j, x)| *x == vr1_byte(fo + j));
                if good {
                    bytes += len as u64;
                } else {
                    bad += 1;
                }
                out_max = 1;
                out_sum += 1;
                done += 1;
            }
            self.n_samples = ops;
        } else {
            let mut t_sub = [0u64; 128];
            let mut op_of = [0usize; 128];
            let mut next = 0usize;
            let per_op = cfg!(feature = "vfs-ring-nc-bell-per-op");
            // Fill the pipeline.
            while next < ops.min(depth) {
                let slot = next;
                let l = leases[slot].take().expect("leased");
                let q = self.ring.as_mut().expect("ring");
                let infl = q.in_flight() as u64 + 1;
                out_max = out_max.max(infl);
                out_sum += infl;
                t_sub[slot] = now_ns();
                op_of[slot] = next;
                if let Err((_, l)) = q.submit(&self.pool, SQE_OP_READ, l, file_off(next) as u64) {
                    leases[slot] = Some(l);
                    bad += 1;
                    break;
                }
                next += 1;
                if per_op {
                    let _ = q.publish();
                }
            }
            if !per_op {
                let _ = self.ring.as_mut().expect("ring").publish();
            }
            let deadline = t0 + 60 * WAIT_NS * scale();
            while done < ops && now_ns() < deadline {
                let mut got = Got {
                    c: [const { None }; 256],
                    n: 0,
                };
                self.reap_into(&mut got);
                if got.n == 0 {
                    if !self.wait(WAIT_NS) {
                        // A completion that never comes (a control's dropped entry, a lost wake):
                        // ring once more, and give the run up after three empty waits in a row.
                        stalls += 1;
                        stall_total += 1;
                        if stalls >= 3 {
                            break;
                        }
                        if let Some(q) = self.ring.as_mut() {
                            q.doorbell();
                        }
                    }
                    continue;
                }
                stalls = 0;
                let t = now_ns();
                let mut resubmitted = false;
                for c in got.c.iter_mut().take(got.n) {
                    let c = c.take().expect("filled");
                    let slot =
                        ((c.lease.win as usize * VR1_REGION_BYTES) + c.lease.off as usize) / size;
                    if slot >= depth {
                        bad += 1;
                        let _ = self.pool.release(c.lease);
                        continue;
                    }
                    let i = op_of[slot];
                    if done < BENCH_OPS {
                        self.samples[done] = (t - t_sub[slot]).min(u32::MAX as u64) as u32;
                    }
                    if self.check_read(&c, file_off(i)) {
                        bytes += c.value as u64;
                    } else {
                        bad += 1;
                    }
                    done += 1;
                    if next < ops {
                        // Buffer reuse: the same range, the next op.
                        let q = self.ring.as_mut().expect("ring");
                        let infl = q.in_flight() as u64 + 1;
                        out_max = out_max.max(infl);
                        out_sum += infl;
                        t_sub[slot] = t;
                        op_of[slot] = next;
                        match q.submit(&self.pool, SQE_OP_READ, c.lease, file_off(next) as u64) {
                            Ok(_) => {
                                next += 1;
                                resubmitted = true;
                                if per_op {
                                    let _ = q.publish();
                                }
                            }
                            Err((_, l)) => {
                                bad += 1;
                                leases[slot] = Some(l);
                            }
                        }
                    } else {
                        leases[slot] = Some(c.lease);
                    }
                }
                if resubmitted && !per_op {
                    let _ = self.ring.as_mut().expect("ring").publish();
                }
            }
            self.n_samples = done.min(BENCH_OPS);
        }
        let t1 = now_ns();
        for l in leases.iter_mut() {
            if let Some(l) = l.take() {
                let _ = self.pool.release(l);
            }
        }
        let s1 = self.ring.as_ref().map(|q| q.stats).unwrap_or_default();
        let ipc = if path == PATH_RPC {
            done as u64
        } else {
            (s1.doorbells - s0.doorbells) + (s1.rpc_calls - s0.rpc_calls)
        };
        self.last_cell[4] = done as u64;
        out[..16].copy_from_slice(&[
            0,
            done as u64,
            bytes,
            t1 - t0,
            ipc,
            s1.doorbells - s0.doorbells,
            s1.futex_waits - s0.futex_waits,
            out_max,
            out_sum,
            self.n_samples as u64,
            bad,
            s1.unknown_cqes - s0.unknown_cqes,
            s1.missing - s0.missing,
            s1.publishes - s0.publishes,
            s1.reverse_bells - s0.reverse_bells,
            stall_total,
        ]);
        out
    }

    /// Log the last run's raw samples (ns), `VR1_DUMP_PER_LINE` per line.
    fn dump(&self, cell: u64) -> usize {
        let [path, size, depth, _, _] = self.last_cell;
        let mut i = 0;
        while i < self.n_samples {
            let n = VR1_DUMP_PER_LINE.min(self.n_samples - i);
            let s = &self.samples[i..i + n];
            let mut v = [0u32; VR1_DUMP_PER_LINE];
            v[..n].copy_from_slice(s);
            yarm_user_rt::user_log!(
                "VR1_S cell={} p={} z={} d={} i={} n={} v={},{},{},{},{},{},{},{},{},{}",
                cell,
                path,
                size,
                depth,
                i,
                n,
                v[0],
                v[1],
                v[2],
                v[3],
                v[4],
                v[5],
                v[6],
                v[7],
                v[8],
                v[9]
            );
            i += n;
        }
        self.n_samples
    }

    fn close_session(&mut self) -> u64 {
        match self.file.take() {
            Some(f) => match f.close() {
                Ok(()) => 0,
                Err(e) => sess_word(e),
            },
            None => u64::MAX,
        }
    }

    fn life(&mut self, vfs: Option<u64>, recv: u64, case: u64) -> [u64; 16] {
        let mut out = [0u64; 16];
        match case {
            LIFE_OVERLAP => {
                // Client side: an in-flight range cannot be leased again (exclusive or shared)
                // or have its window taken for unregistering, until its completion returns it.
                let Some(l) = self.pool.lease(0, 1000, 500, true).ok() else {
                    out[0] = 2;
                    return out;
                };
                let q = self.ring.as_mut().expect("ring");
                if q.submit(&self.pool, SQE_OP_READ, l, 3000).is_err() {
                    out[0] = 3;
                    return out;
                }
                out[1] = self.pool.lease(0, 1400, 10, true).is_err() as u64;
                out[2] = self.pool.lease(0, 1499, 1, false).is_err() as u64;
                out[3] = self.pool.take_window(0).is_none() as u64;
                // Backend side: two raw entries in one pass, overlapping, the second a READ: the
                // backend refuses it (`CQE_STATUS_CONFLICT`); a raw entry is untracked here.
                let (id, generation) = {
                    let w = self.pool.window(1).expect("window 1");
                    (w.reg_id, w.generation)
                };
                let raw = |tag: u32, off: u32| Sqe {
                    op: SQE_OP_READ,
                    flags: SQE_F_EXPLICIT_OFFSET,
                    len: 256,
                    reg_id: id,
                    reg_generation: generation,
                    buf_offset: off,
                    tag,
                    file_offset: 0,
                };
                let q = self.ring.as_mut().expect("ring");
                let _ = q.submit_raw(raw(0xC0F1, 0));
                let _ = q.submit_raw(raw(0xC0F2, 128));
                let _ = q.publish();
                let deadline = now_ns() + 4 * WAIT_NS * scale();
                let mut got = Got {
                    c: [const { None }; 256],
                    n: 0,
                };
                while (got.n == 0 || self.ring.as_ref().is_some_and(|q| q.stats.unknown_cqes < 2))
                    && now_ns() < deadline
                {
                    self.wait(WAIT_NS);
                    self.reap_into(&mut got);
                }
                let q = self.ring.as_ref().expect("ring");
                let log = q.unknown_log;
                let st = |tag| {
                    log.iter()
                        .find(|c| c.tag == tag)
                        .map(|c| u64::from(c.status))
                        .unwrap_or(u64::MAX)
                };
                out[5] = st(0xC0F1);
                out[6] = st(0xC0F2);
                if let Some(c) = got.c[0].take() {
                    out[4] = self.check_read(&c, 3000) as u64;
                    let _ = self.pool.release(c.lease);
                    out[7] = self
                        .pool
                        .lease(0, 1400, 10, true)
                        .map(|l| {
                            let _ = self.pool.release(l);
                        })
                        .is_ok() as u64;
                }
            }
            LIFE_STALE_REG => {
                // A window registered, then unregistered: an entry naming it is refused stale.
                let Ok(w) = self.region() else {
                    out[0] = 2;
                    return out;
                };
                let (id, generation) = (w.reg_id, w.generation);
                let f = self.file.expect("open");
                out[1] = f.unregister(w).is_ok() as u64;
                let q = self.ring.as_mut().expect("ring");
                let _ = q.submit_raw(Sqe {
                    op: SQE_OP_READ,
                    flags: SQE_F_EXPLICIT_OFFSET,
                    len: 64,
                    reg_id: id,
                    reg_generation: generation,
                    buf_offset: 0,
                    tag: 0x57A1,
                    file_offset: 0,
                });
                let _ = q.publish();
                let n0 = q.stats.unknown_cqes;
                let deadline = now_ns() + 4 * WAIT_NS * scale();
                while self
                    .ring
                    .as_ref()
                    .is_some_and(|q| q.stats.unknown_cqes == n0)
                    && now_ns() < deadline
                {
                    self.wait(WAIT_NS);
                    let mut got = Got {
                        c: [const { None }; 256],
                        n: 0,
                    };
                    self.reap_into(&mut got);
                }
                let q = self.ring.as_ref().expect("ring");
                let c = q.unknown_log.iter().find(|c| c.tag == 0x57A1).copied();
                out[2] = c.map(|c| u64::from(c.status)).unwrap_or(u64::MAX);
                out[3] = c.map(|c| u64::from(c.value)).unwrap_or(u64::MAX);
            }
            LIFE_DROPPED => {
                // The queue is dropped with an entry in flight: its Drop destroys the ring (the
                // backend answers only when it will touch nothing more); the lease is lost with
                // the queue, so its range stays leased and the window stays registered.
                let Ok(l) = self.pool.lease(0, 0, 4096, true) else {
                    out[0] = 2;
                    return out;
                };
                let q = self.ring.as_mut().expect("ring");
                let ok = q.submit(&self.pool, SQE_OP_READ, l, 0).is_ok();
                let _ = q.publish();
                out[1] = ok as u64;
                drop(self.ring.take());
                out[2] = self.pool.outstanding() as u64;
                out[3] = self.pool.lease(0, 100, 8, true).is_err() as u64;
                out[4] = self.pool.take_window(0).is_none() as u64;
            }
            LIFE_CLOSE => {
                // A new ring on the session (the dropped one is gone); fill its CQ, queue more,
                // then close the session through VFS with them unaccepted.
                let entries = 4u32;
                let ctrl = match self.region() {
                    Ok(w) => w,
                    Err(e) => {
                        out[0] = sess_word(e);
                        return out;
                    }
                };
                let f = self.file.expect("open");
                match RingQueue::create(&f, ctrl, entries) {
                    Ok(q) => self.ring = Some(q),
                    Err((e, _)) => {
                        out[0] = err_word(e);
                        return out;
                    }
                }
                for k in 0..2 * entries {
                    let Ok(l) = self.pool.lease(1, k * 64, 64, true) else {
                        out[0] = 2;
                        return out;
                    };
                    let q = self.ring.as_mut().expect("ring");
                    let _ = q.submit(&self.pool, SQE_OP_READ, l, u64::from(k) * 64);
                    if k + 1 == entries {
                        let _ = q.publish();
                        let deadline = now_ns() + 4 * WAIT_NS * scale();
                        while self.ring.as_ref().is_some_and(|q| q.ready() < entries)
                            && now_ns() < deadline
                        {
                            self.wait(WAIT_NS);
                        }
                    }
                }
                let _ = self.ring.as_mut().expect("ring").publish();
                sys::nanosleep(&sys::Timespec::from_ns(20_000_000 * scale()), None).ok();
                out[1] = u64::from(self.ring.as_ref().expect("ring").unaccepted());
                out[2] = self.close_session();
                let (mut acc, mut canceled, mut good) = (0u64, 0u64, 0u64);
                let deadline = now_ns() + 4 * WAIT_NS * scale();
                while acc + canceled < u64::from(2 * entries) && now_ns() < deadline {
                    let mut got = Got {
                        c: [const { None }; 256],
                        n: 0,
                    };
                    self.reap_into(&mut got);
                    for c in got.c.iter_mut().take(got.n) {
                        let c = c.take().expect("filled");
                        if c.accepted {
                            acc += 1;
                            if self.check_read(&c, (c.lease.off as usize / 64) * 64) {
                                good += 1;
                            }
                        } else {
                            canceled += 1;
                        }
                        let _ = self.pool.release(c.lease);
                    }
                    if got.n == 0 {
                        self.wait(WAIT_NS);
                    }
                }
                let q = self.ring.as_ref().expect("ring");
                out[3] = acc;
                out[4] = canceled;
                out[5] = good;
                out[6] = q.stats.missing;
                out[7] = q.stats.unknown_cqes;
                out[8] = u64::from(q.header(H::STATE));
                out[9] = u64::from(q.header(H::REASON));
                self.ring = None;
                self.new_pool();
            }
            LIFE_FORK => {
                // A fresh session and ring; then fork. Neither the child's nor the parent's
                // post-fork writes to the ring reach the backend (copy-on-write).
                if let Err(e) = self.open(vfs, recv, SESSION_RIGHT_READ | SESSION_RIGHT_WRITE) {
                    out[0] = sess_word(e);
                    return out;
                }
                if let Err(e) = self.make_ring(8, 1) {
                    out[0] = e;
                    return out;
                }
                let (id, generation) = {
                    let w = self.pool.window(0).expect("window");
                    (w.reg_id, w.generation)
                };
                let raw = |tag| Sqe {
                    op: SQE_OP_READ,
                    flags: SQE_F_EXPLICIT_OFFSET,
                    len: 64,
                    reg_id: id,
                    reg_generation: generation,
                    buf_offset: 0,
                    tag,
                    file_offset: 0,
                };
                let head0 = self.ring.as_ref().expect("ring").header(H::SQ_HEAD);
                // A lease the parent holds across the fork (VFS-FORK1: a new lease of the
                // pre-fork window after the fork would itself be refused, LeaseError::Forked).
                let Ok(l) = self.pool.lease(0, 512, 64, true) else {
                    out[0] = 2;
                    return out;
                };
                // SAFETY: the existing NR 12 wrapper; the child exits below and never returns.
                let fr = unsafe { sys::fork_raw() };
                if fr.ret0 == 0 && fr.err == 0 {
                    // CHILD: a raw entry into the inherited ring, then exit.
                    let q = self.ring.as_mut().expect("ring");
                    q.poke_raw_unchecked(raw(0xF0C1));
                    yarm_user_rt::user_log!(
                        "VR1_FORK_CHILD wrote=1 tail={} forked_refused={}",
                        q.header(H::SQ_TAIL),
                        matches!(q.publish(), Err(RingError::Forked)) as u8
                    );
                    // SAFETY: no pointer arguments; ends the child.
                    let _ = unsafe { sys::exit_current_task() };
                    loop {
                        let _ = sys::yield_now();
                    }
                }
                let forked = fr.ret0 != 0 && fr.err == 0;
                yarm_user_rt::user_log!(
                    "VR1_FORK_PARENT child={} err={} head0={}",
                    fr.ret0,
                    fr.err,
                    head0
                );
                sys::nanosleep(&sys::Timespec::from_ns(300_000_000 * scale()), None).ok();
                let q = self.ring.as_mut().expect("ring");
                let refused = match q.submit(&self.pool, SQE_OP_READ, l, 0) {
                    Err((RingError::Forked, l)) => {
                        let _ = self.pool.release(l);
                        true
                    }
                    Err((_, l)) => {
                        let _ = self.pool.release(l);
                        false
                    }
                    Ok(_) => false,
                };
                // The parent's own raw write after fork, and a doorbell: the backend polls the
                // ring and finds nothing new.
                let q = self.ring.as_mut().expect("ring");
                q.poke_raw_unchecked(raw(0xF0C2));
                q.doorbell();
                sys::nanosleep(&sys::Timespec::from_ns(100_000_000 * scale()), None).ok();
                let q = self.ring.take().expect("ring");
                let (destroyed, final_head) = match q.destroy(|_| {}) {
                    Ok(_) => (1, u64::MAX),
                    Err((e, q)) => {
                        let w = err_word(e);
                        drop(q);
                        (0, w)
                    }
                };
                out[1] = forked as u64;
                out[2] = refused as u64;
                out[3] = destroyed;
                out[4] = u64::from(head0);
                out[5] = final_head;
                out[6] = self.close_session();
                self.new_pool();
            }
            LIFE_FORK_WINDOW => out = self.life_fork_window(vfs, recv),
            _ => out[0] = u64::MAX,
        }
        out
    }

    /// VFS-FORK1 — registered windows across a fork, with patterns nothing else writes.
    ///
    /// Before the fork: W1 (synchronous transfers; `P0` written and read back exactly, then `Q`
    /// left in it), Wc (registered, never used: offered after the fork as a new ring's control
    /// area) and W3 (in a pool, with an exclusive lease held across the fork). After the fork the
    /// child tries a WRITE and a READ on W1; the parent puts `P1` in W1 and tries a WRITE (the
    /// file is then read inline: a stale WRITE would have stored `Q`), puts the sentinel `S` in
    /// W1 and tries a READ, tries a cursor WRITE (then reads the cursor inline), offers Wc as a
    /// new ring's control area and W1 to a new pool, and submits W3's pre-fork lease on a ring
    /// built on a fresh control area. Then a window registered after the fork carries `P1` both
    /// ways exactly, and the fresh ring writes `P2`. Everything is unregistered, the fixture
    /// restored, the session closed.
    ///
    /// Words: 0 st, 1 forked, 2 pre-fork exact, 3 stale WRITE, 4 file after it (0 unchanged `P0`,
    /// 1 `Q`, 2 `P1`, 3 other, 4 unread), 5 stale READ, 6 W1 after it (1 still `S`), 7 stale
    /// cursor WRITE, 8 cursor (1 unmoved at 0, 2 at 64, 3 other), 9 new ring on Wc, 10 new pool
    /// adopting W1, 11 pre-fork lease on the fresh ring, 12 fresh synchronous exact, 13 fresh
    /// ring exact, 14 cleanup bits (1 W1, 2 Wc, 4 W3, 8 fresh window, 16 fresh ring and its
    /// control area, 32 fixture restored, 64 session closed). A result word is 0 for an accepted
    /// operation, else its refusal (`sess_word`, `err_word`, `FW_*`).
    fn life_fork_window(&mut self, vfs: Option<u64>, recv: u64) -> [u64; 16] {
        let mut out = [0u64; 16];
        let fill = |b: &mut [u8], seed: u8| {
            for (i, x) in b.iter_mut().enumerate() {
                *x = fw_byte(seed, i);
            }
        };
        let is = |b: &[u8], seed: u8| b.iter().enumerate().all(|(i, x)| *x == fw_byte(seed, i));
        let sw = |r: Result<usize, SessionError>| match r {
            Ok(_) => 0,
            Err(e) => sess_word(e),
        };
        if let Err(e) = self.open(vfs, recv, SESSION_RIGHT_READ | SESSION_RIGHT_WRITE) {
            out[0] = sess_word(e);
            return out;
        }
        let (mut w1, wc, w3) = match (self.region(), self.region(), self.region()) {
            (Ok(a), Ok(b), Ok(c)) => (a, b, c),
            _ => {
                out[0] = 2;
                return out;
            }
        };
        let f = self.file.expect("open");
        let mut cost = TransferCost::default();
        // Before the fork: P0 there and back exactly; then Q left in the window.
        fill(&mut w1.bytes_mut()[..64], FW_P0);
        let a1 = f.write_window(&mut w1, 0, 64, Some(FW_OFF), &mut cost);
        w1.bytes_mut()[..64].fill(0);
        let a2 = f.read_window(&mut w1, 0, 64, Some(FW_OFF), &mut cost);
        out[2] = (a1 == Ok(64) && a2 == Ok(64) && is(&w1.bytes()[..64], FW_P0)) as u64;
        fill(&mut w1.bytes_mut()[..64], FW_Q);
        let mut pool = BufPool::new(0xF0F0_0000 | self.pool_gen);
        let Ok(i3) = pool.add(w3) else {
            out[0] = 3;
            return out;
        };
        let Ok(mut l3) = pool.lease(i3, 0, 64, true) else {
            out[0] = 4;
            return out;
        };
        if let Some(b) = pool.bytes_mut(&mut l3) {
            fill(b, FW_S);
        }
        // SAFETY: the existing NR 12 wrapper; the child exits below and never returns.
        let fr = unsafe { sys::fork_raw() };
        if fr.ret0 == 0 && fr.err == 0 {
            // CHILD: the parent's window and session, inherited.
            let w = sw(f.write_window(&mut w1, 0, 64, Some(FW_OFF), &mut cost));
            let r = sw(f.read_window(&mut w1, 0, 64, Some(FW_OFF), &mut cost));
            yarm_user_rt::user_log!("VF1_FORKWIN_CHILD write={} read={}", w, r);
            // SAFETY: no pointer arguments; ends the child.
            let _ = unsafe { sys::exit_current_task() };
            loop {
                let _ = sys::yield_now();
            }
        }
        out[1] = (fr.ret0 != 0 && fr.err == 0) as u64;
        yarm_user_rt::user_log!("VF1_FORKWIN_PARENT child={} err={}", fr.ret0, fr.err);
        sys::nanosleep(&sys::Timespec::from_ns(300_000_000 * scale()), None).ok();
        // B: the parent's new bytes, and a registered WRITE; then the file's truth, inline.
        fill(&mut w1.bytes_mut()[..64], FW_P1);
        out[3] = sw(f.write_window(&mut w1, 0, 64, Some(FW_OFF), &mut cost));
        let mut truth = [0u8; 64];
        out[4] = match f.read_inline(Some(FW_OFF), &mut truth, &mut cost) {
            Ok(64) if is(&truth, FW_P0) => 0,
            Ok(64) if is(&truth, FW_Q) => 1,
            Ok(64) if is(&truth, FW_P1) => 2,
            Ok(_) => 3,
            Err(_) => 4,
        };
        // C: a sentinel, and a registered READ.
        fill(&mut w1.bytes_mut()[..64], FW_S);
        out[5] = sw(f.read_window(&mut w1, 0, 64, Some(FW_OFF), &mut cost));
        out[6] = is(&w1.bytes()[..64], FW_S) as u64;
        // The cursor: every earlier transfer of this session named its offset, so it is at 0.
        fill(&mut w1.bytes_mut()[..64], FW_P1);
        out[7] = sw(f.write_window(&mut w1, 0, 64, None, &mut cost));
        let (mut c8, mut at0, mut at64) = ([0u8; 8], [0u8; 8], [0u8; 8]);
        let cr = f.read_inline(None, &mut c8, &mut cost);
        let r0 = f.read_inline(Some(0), &mut at0, &mut cost);
        let r64 = f.read_inline(Some(64), &mut at64, &mut cost);
        out[8] = match (cr, r0, r64) {
            (Ok(8), Ok(8), Ok(8)) if c8 == at0 && c8 != at64 => 1,
            (Ok(8), Ok(8), Ok(8)) if c8 == at64 && c8 != at0 => 2,
            _ => 3,
        };
        // G: a new ring on the pre-fork control area.
        let wc = match RingQueue::create(&f, wc, 8) {
            Ok(q) => match q.destroy(|_| {}) {
                Ok(w) => w,
                Err((e, q)) => {
                    out[0] = 0x10_0000 | err_word(e);
                    drop(q);
                    return out;
                }
            },
            Err((e, w)) => {
                out[9] = err_word(e);
                w
            }
        };
        // H1: a new pool adopting the pre-fork window.
        let mut pool2 = BufPool::new(0xF0F1_0000 | self.pool_gen);
        let w1 = match pool2.add(w1) {
            Ok(i) => pool2.take_window(i).expect("no lease"),
            Err((LeaseError::Forked, w)) => {
                out[10] = FW_POOL_FORKED;
                w
            }
            Err((_, w)) => {
                out[10] = FW_POOL_OTHER;
                w
            }
        };
        let mut bits = 0u64;
        bits |= f.unregister(w1).is_ok() as u64;
        bits |= (f.unregister(wc).is_ok() as u64) << 1;
        // H2: the pre-fork lease, on a ring built after the fork on a fresh control area.
        let mut q2 = match self.region() {
            Ok(ctrl) => match RingQueue::create(&f, ctrl, 8) {
                Ok(q) => q,
                Err((e, w)) => {
                    out[0] = 0x20_0000 | err_word(e);
                    let _ = f.unregister(w);
                    return out;
                }
            },
            Err(e) => {
                out[0] = 0x30_0000 | sess_word(e);
                return out;
            }
        };
        let deadline = now_ns() + 4 * WAIT_NS * scale();
        out[11] = match q2.submit(&pool, SQE_OP_READ, l3, FW_OFF) {
            Ok(_) => {
                let _ = q2.publish();
                let mut back = None;
                while back.is_none() && now_ns() < deadline {
                    q2.wait(Some(now_ns() + WAIT_NS * scale()));
                    q2.reap(|c| back = Some(c.lease));
                }
                if let Some(l) = back {
                    let _ = pool.release(l);
                }
                0
            }
            Err((e, l)) => {
                let _ = pool.release(l);
                err_word(e)
            }
        };
        if let Some(w3) = pool.take_window(i3) {
            bits |= (f.unregister(w3).is_ok() as u64) << 2;
        }
        // E: a window registered after the fork carries P1 both ways exactly.
        let Ok(mut w4) = self.region() else {
            out[0] = 5;
            return out;
        };
        fill(&mut w4.bytes_mut()[..64], FW_P1);
        let e1 = f.write_window(&mut w4, 0, 64, Some(FW_OFF), &mut cost);
        let mut seen = [0u8; 64];
        let e2 = f.read_inline(Some(FW_OFF), &mut seen, &mut cost);
        fill(&mut w4.bytes_mut()[..64], FW_S);
        let e3 = f.read_window(&mut w4, 0, 64, Some(FW_OFF), &mut cost);
        out[12] = (e1 == Ok(64)
            && e2 == Ok(64)
            && is(&seen, FW_P1)
            && e3 == Ok(64)
            && is(&w4.bytes()[..64], FW_P1)) as u64;
        // The fresh ring writes P2 from the fresh window.
        let mut pool3 = BufPool::new(0xF0F2_0000 | self.pool_gen);
        let Ok(i4) = pool3.add(w4) else {
            out[0] = 6;
            return out;
        };
        let mut ring_ok = false;
        if let Ok(mut l4) = pool3.lease(i4, 0, 64, true) {
            if let Some(b) = pool3.bytes_mut(&mut l4) {
                fill(b, FW_P2);
            }
            match q2.submit(&pool3, SQE_OP_WRITE, l4, FW_OFF) {
                Ok(_) => {
                    let _ = q2.publish();
                    let mut done = None;
                    let deadline = now_ns() + 4 * WAIT_NS * scale();
                    while done.is_none() && now_ns() < deadline {
                        q2.wait(Some(now_ns() + WAIT_NS * scale()));
                        q2.reap(|c| done = Some((c.status, c.value, c.lease)));
                    }
                    if let Some((status, value, l)) = done {
                        let mut seen = [0u8; 64];
                        let rd = f.read_inline(Some(FW_OFF), &mut seen, &mut cost);
                        ring_ok = status == 0 && value == 64 && rd == Ok(64) && is(&seen, FW_P2);
                        let _ = pool3.release(l);
                    }
                }
                Err((_, l)) => {
                    let _ = pool3.release(l);
                }
            }
        }
        out[13] = ring_ok as u64;
        if let Some(w4) = pool3.take_window(i4) {
            bits |= (f.unregister(w4).is_ok() as u64) << 3;
        }
        if let Ok(ctrl) = q2.destroy(|_| {}) {
            bits |= (f.unregister(ctrl).is_ok() as u64) << 4;
        }
        // The fixture back where this case wrote it (and at 0, had a cursor WRITE been taken).
        let mut fx = [0u8; 64];
        let mut restored = true;
        for base in [FW_OFF as usize, 0] {
            if base == 0 && out[7] != 0 {
                continue;
            }
            for (i, b) in fx.iter_mut().enumerate() {
                *b = vr1_byte(base + i);
            }
            restored &= f.write_inline(Some(base as u64), &fx, &mut cost) == Ok(64);
        }
        bits |= (restored as u64) << 5;
        bits |= ((self.close_session() == 0) as u64) << 6;
        out[14] = bits;
        self.new_pool();
        out
    }

    fn teardown(&mut self) -> [u64; 16] {
        let mut out = [0u64; 16];
        let mut returned = 0u64;
        if let Some(q) = self.ring.take() {
            match q.destroy(|c| {
                returned += 1;
                let _ = c;
            }) {
                Ok(ctrl) => {
                    let f = self.file.expect("open");
                    out[1] = f.unregister(ctrl).is_ok() as u64;
                }
                Err((e, q)) => {
                    out[0] = err_word(e);
                    drop(q);
                }
            }
        }
        let mut unreg = 0;
        for i in 0..yarm_user_rt::file_ring::POOL_MAX_WINDOWS as u8 {
            if let Some(w) = self.pool.take_window(i)
                && let Some(f) = self.file.as_ref()
                && f.unregister(w).is_ok()
            {
                unreg += 1;
            }
        }
        out[2] = unreg;
        out[3] = returned;
        out[4] = self.close_session();
        out[5] = self.pool.outstanding() as u64;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bench_cells_fit_the_declared_capacity() {
        let mut cells = 0;
        for z in BENCH_SIZES {
            for d in BENCH_DEPTHS {
                cells += bench_cell_fits(z, d) as usize;
            }
        }
        // 64 B: 1, 8, 32, 128; 4 KiB: 1, 8, 32; 16 KiB: 1, 8.
        assert_eq!(cells, 9);
        assert!(BENCH_DEPTHS.iter().all(|&d| d as u32 <= BENCH_RING_ENTRIES));
        assert_eq!(VR1_FILE_LEN % 16384, 0);
    }

    #[test]
    fn the_fixture_varies() {
        assert_ne!(vr1_byte(0), vr1_byte(1));
        assert_ne!(vr1_byte(128), vr1_byte(256));
    }
}
