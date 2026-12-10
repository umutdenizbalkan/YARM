// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan
//! VFS-PERF1 — the ramfs half of the VFS benchmark (`vfs-perf-witness`, default off).
//!
//! Every `ramfs_srv` built with the feature seeds the benchmark fixture and answers three extra
//! roles, all driven by init (TID 1) directly on the instance's own service endpoint, never
//! through VFS:
//!
//! * **fixture** — [`VP1_FILES`] files of [`VP1_FILE_LEN`] bytes, byte `off` of file `f` being
//!   [`vp1_byte`]`(f, off)`, so a client and the grader can check every byte read.
//! * **hold backend** — a STATX whose path ends in [`VP1_HOLD_SUFFIX`] is acknowledged to init
//!   (the reply to init's earlier [`VP1_OP_HOLD_ARM`] call) and its reply is held until init's
//!   [`VP1_OP_HOLD_RELEASE`]. The release reaches this instance directly, so it runs while VFS is
//!   blocked waiting for the held reply.
//! * **client** — after [`VP1_OP_CLIENT_SETUP`] (init transfers its VFS SEND capability), the
//!   instance is an ordinary VFS client: [`VP1_OP_RUN`] runs one timed phase through the
//!   production `vfs_client` wrappers, using the instance's own endpoint as its reply endpoint, and
//!   answers init with a summary; [`VP1_OP_DUMP`] then logs the raw samples. Nothing is logged
//!   while a phase runs.
//!
//! The instance is a separate process with its own endpoint, so several clients can call VFS at
//! once without sharing a reply endpoint (init's threads and fork children share init's).

use super::service::RamFsService;
use yarm_ipc_abi::vfs_abi::{StatxInlinePath, VFS_OP_STATX, VfsCompletion};
use yarm_user_rt::ipc::Message;
use yarm_user_rt::syscall::{ReceivedMessage, Timespec};

/// Bytes per timed read: a small read, inside the inline completion (104 bytes).
pub const VP1_READ_LEN: usize = 64;
/// Untimed operations before each timed phase, per client.
pub const VP1_WARMUP: usize = 16;
/// Timed operations per phase, per client.
pub const VP1_SAMPLES: usize = 128;
/// Samples per `VP1_S` line: 10 values of up to 10 digits keep a line inside the 192-byte record.
pub const VP1_DUMP_PER_LINE: usize = 10;
/// One file per concurrent client.
pub const VP1_FILES: usize = 3;
/// Exactly what one read phase consumes: warm-up then samples, each [`VP1_READ_LEN`].
pub const VP1_FILE_LEN: usize = (VP1_WARMUP + VP1_SAMPLES) * VP1_READ_LEN;
pub const VP1_FILE_PATHS: [&[u8]; VP1_FILES] = [b"/ram/vp1-f0", b"/ram/vp1-f1", b"/ram/vp1-f2"];
/// The healthy mount's file, served by the instance mounted at `/ram/b/` (file index 0's bytes).
pub const VP1_B_PATH: &[u8] = b"/ram/b/vp1-f0";
pub const VP1_HOLD_SUFFIX: &[u8] = b"/vp1-hold";
/// Routed to the instance mounted at `/ram/`: the held request.
pub const VP1_HOLD_PATH: &[u8] = b"/ram/vp1-hold";
/// The STATX value a released hold answers with ("VP1H").
pub const VP1_HOLD_VALUE: u64 = 0x5650_3148;

pub const VP1_OP_CLIENT_SETUP: u16 = 0x7601;
pub const VP1_OP_RUN: u16 = 0x7602;
pub const VP1_OP_DUMP: u16 = 0x7603;
pub const VP1_OP_ONESHOT: u16 = 0x7604;
pub const VP1_OP_HOLD_ARM: u16 = 0x7605;
pub const VP1_OP_HOLD_RELEASE: u16 = 0x7606;
pub const VP1_OP_PING: u16 = 0x7607;
/// Sent by init to VFS's public endpoint (VFS, not ramfs, answers it): VFS's counters, see
/// `control_plane::vfs::service`.
pub const VP1_OP_VFS_COUNTERS: u16 = 0x7608;

pub const VP1_KIND_STATX: u64 = 1;
pub const VP1_KIND_READ: u64 = 2;
/// VFS-SESSION1: an OPENAT of the client's fixture file then its CLOSE, each timed on its own
/// (two sample arrays, dumped as `k=open` and `k=close`).
pub const VP1_KIND_OPEN: u64 = 3;
/// VFS-SESSION1: the timing bracket alone (two NR 18 reads back to back, no operation between) —
/// what every other sample's bracket costs.
pub const VP1_KIND_CAL: u64 = 4;
/// ONESHOT targets.
pub const VP1_TARGET_HOLD: u64 = 0;
pub const VP1_TARGET_B: u64 = 1;
/// VFS-SESSION1: an OPENAT of mount B's file then its CLOSE (the reply's value is the fd).
pub const VS1_TARGET_B_OPEN: u64 = 2;
/// VFS-SESSION1: a STATX of an ordinary file on mount A (not the held path).
pub const VS1_TARGET_A: u64 = 3;
/// The ordinary mount-A file `VS1_TARGET_A` reads.
pub const VS1_A_PATH: &[u8] = b"/ram/vp1-f1";
/// VFS-SESSION1: a STATX of mount B's hold path (B's instance holds it like A's).
pub const VS1_TARGET_B_HOLD: u64 = 4;
pub const VS1_B_HOLD_PATH: &[u8] = b"/ram/b/vp1-hold";
/// VFS-SESSION1 (`VS1_OP_ABANDON` only): a delegated-session OPEN of mount B's session file.
pub const VS1_TARGET_B_SESSION: u64 = 5;

/// VFS-SESSION1 (`vfs-session-witness`): init asks an instance for its counts: `[openat, statx,
/// stalled_until_ns]`.
pub const VS1_OP_COUNTS: u16 = 0x7609;
/// VFS-SESSION1: a client sends one held request through VFS with NR 6 and exits without
/// receiving its reply (the abandon step).
pub const VS1_OP_ABANDON: u16 = 0x760A;
/// VFS-SESSION1: init's flood of a stalled backend's endpoint (NR 1, ignored by ramfs).
pub const VS1_OP_FLOOD: u16 = 0x760B;
/// HOLD_ARM modes (first payload word).
pub const VS1_HOLD_MODE_RECEIVING: u64 = 0;
/// Stop receiving for `VS1_STALL_NS` after acknowledging the held request, so the endpoint can
/// fill; the held reply still waits for the release.
pub const VS1_HOLD_MODE_STALL: u64 = 1;
pub const VS1_STALL_NS: u64 = VS1_STALL_BASE_NS
    * vs1_image_time_scale(
        cfg!(feature = "console-quiet"),
        cfg!(feature = "nr6-settle-witness"),
    );
/// A's stall on a quiet console; [`vs1_time_scale`] stretches it in an instrumented image.
pub const VS1_STALL_BASE_NS: u64 = 3_000_000_000;
/// VFS-SESSION1: the progress, abandon and direct witnesses' time bounds are calibrated on the
/// quiet benchmark console. An instrumented (verbose) image prints every kernel line through the
/// serial console, which on RISC-V TCG makes one VFS operation take 0.7-2 s of guest time
/// (dev boot k2dev3-riscv64-nc-f16-leak: B's OPEN 2.1 s against a 1 s window). Such an image
/// stretches every bound by [`VS1_VERBOSE_TIME_SCALE`]; a quiet image (`console-quiet`), which
/// carries the acceptance claims, keeps them as they are. Each package computes the scale from its
/// own `console-quiet` feature (the artifact build passes one feature list to every package), so
/// ramfs's stall and init's bounds always agree within one image.
pub const VS1_VERBOSE_TIME_SCALE: u64 = 8;
/// VR1-F2: the NR 6 settlement witness image (`nr6-settle-witness`) places every participant by
/// strict rotation over both CPUs, which made each benchmark request about four times slower than
/// the load-chosen placement of the same verbose image (dev boots dev3 and dev6 on x86_64). Its
/// time bounds stretch by this much more, so the progress and abandon witnesses keep the margins
/// they were calibrated with.
pub const VS1_SETTLE_WITNESS_TIME_SCALE: u64 = 4;

/// The image's whole stretch: the console's ([`vs1_time_scale`]) times the settlement witness's.
/// Each package computes it from its own features, as [`vs1_time_scale`] is.
pub const fn vs1_image_time_scale(console_quiet: bool, settle_witness: bool) -> u64 {
    vs1_time_scale(console_quiet)
        * if settle_witness {
            VS1_SETTLE_WITNESS_TIME_SCALE
        } else {
            1
        }
}
pub const fn vs1_time_scale(console_quiet: bool) -> u64 {
    if console_quiet {
        1
    } else {
        VS1_VERBOSE_TIME_SCALE
    }
}

const INIT_TID: u64 = 1;
const CLOCK_MONOTONIC: usize = 1;
const TIMER_ABSTIME: usize = 1;

/// Byte `off` of fixture file `file`.
pub const fn vp1_byte(file: usize, off: usize) -> u8 {
    (file
        .wrapping_mul(131)
        .wrapping_add(off.wrapping_mul(7))
        .wrapping_add((off >> 8).wrapping_mul(3))
        .wrapping_add(0x5A)
        & 0xFF) as u8
}

/// FNV-1a, 64-bit.
pub fn fnv1a(mut h: u64, bytes: &[u8]) -> u64 {
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}
pub const FNV_OFFSET: u64 = 0xCBF2_9CE4_8422_2325;

/// The STATX value ramfs answers for a fixture file: the size in bits 16..48 (as the fd witness
/// reads it).
pub const fn statx_size(v: u64) -> u64 {
    (v >> 16) & 0xFFFF_FFFF
}

fn now_ns() -> u64 {
    yarm_user_rt::syscall::clock_gettime(CLOCK_MONOTONIC)
        .ok()
        .and_then(|t| t.as_ns())
        .unwrap_or(0)
}

fn words<const N: usize>(p: &[u8]) -> [u64; N] {
    let mut out = [0u64; N];
    for (i, w) in out.iter_mut().enumerate() {
        if let Some(b) = p.get(i * 8..i * 8 + 8) {
            let mut a = [0u8; 8];
            a.copy_from_slice(b);
            *w = u64::from_le_bytes(a);
        }
    }
    out
}

fn reply_words(reply_cap: u64, w: &[u64]) {
    let mut buf = [0u8; 128];
    for (i, v) in w.iter().enumerate().take(16) {
        buf[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
    }
    if let Ok(m) = Message::with_header(0, 0, 0, None, &buf[..w.len().min(16) * 8]) {
        // SAFETY: the one-shot reply capability of init's request.
        if let Err(err) = unsafe { yarm_user_rt::syscall::ipc_reply_settled(reply_cap, &m) } {
            yarm_user_rt::user_log!("RAMFS_WITNESS_REPLY_REFUSED err={:?}", err);
        }
    }
}

/// Create `/ram/b` and the fixture files through the backend's own file operations.
pub fn seed_perf_files(svc: &mut RamFsService) -> Result<(), super::tree::RamFsError> {
    let backend = svc.backend_mut();
    let _ = backend.mkdir_path(b"/ram/b");
    let mut chunk = [0u8; 512];
    let all: [(&[u8], usize); VP1_FILES + 1] = [
        (VP1_FILE_PATHS[0], 0),
        (VP1_FILE_PATHS[1], 1),
        (VP1_FILE_PATHS[2], 2),
        (VP1_B_PATH, 0),
    ];
    for (path, file) in all {
        backend.create_file(path)?;
        let fd = backend.open_path(path)?;
        let mut off = 0;
        while off < VP1_FILE_LEN {
            let n = chunk.len().min(VP1_FILE_LEN - off);
            for (i, b) in chunk[..n].iter_mut().enumerate() {
                *b = vp1_byte(file, off + i);
            }
            backend.write_bytes(fd, &chunk[..n])?;
            off += n;
        }
        backend.close_fd(fd)?;
    }
    super::session_witness::seed_direct_file(backend)?;
    #[cfg(feature = "vfs-ring-witness")]
    super::ring_witness::seed_ring_file(backend)?;
    Ok(())
}

/// One timed phase's result, as init receives it: `[ok, bad, errs, bytes, digest, t_first,
/// t_last, requests]`.
#[derive(Clone, Copy, Default)]
struct Summary {
    ok: u64,
    bad: u64,
    errs: u64,
    bytes: u64,
    digest: u64,
    t_first: u64,
    t_last: u64,
    requests: u64,
}

/// VFS-SESSION1: the instance's delegated-session client (its file shadow is 12 KiB: static,
/// not on the server's stack). The instance is single-threaded; only its service loop uses it.
struct DirectCell(core::cell::UnsafeCell<super::session_witness::DirectClient>);
// SAFETY: one thread (the instance's service loop) ever touches it.
unsafe impl Sync for DirectCell {}
static DIRECT_CLIENT: DirectCell = DirectCell(core::cell::UnsafeCell::new(
    super::session_witness::DirectClient::new(),
));

/// VFS-RING1: the instance's queue-pair client (its in-flight table and samples are large).
#[cfg(feature = "vfs-ring-witness")]
struct RingCell(core::cell::UnsafeCell<super::ring_witness::RingClient>);
// SAFETY: one thread (the instance's service loop) ever touches it.
#[cfg(feature = "vfs-ring-witness")]
unsafe impl Sync for RingCell {}
#[cfg(feature = "vfs-ring-witness")]
static RING_CLIENT: RingCell = RingCell(core::cell::UnsafeCell::new(
    super::ring_witness::RingClient::new(),
));

pub struct PerfState {
    /// VFS-SESSION1: this instance's session server counters, as of its last session message.
    direct_counters: [u64; 15],
    /// VFS-RING1: this instance's ring counters (`ring_witness::ring_counters`), as of the last
    /// turn of its service loop.
    ring_counters: [u64; 16],
    recv: u64,
    vfs: Option<u64>,
    idx: u64,
    armed: Option<u64>,
    held: Option<(u64, Message)>,
    samples: [u32; VP1_SAMPLES],
    /// The second array of an OPEN phase: each CLOSE's latency.
    samples2: [u32; VP1_SAMPLES],
    last: [u64; 4],
    nc_reads: u32,
    /// VFS-SESSION1: OPENATs and STATXs this instance received (through VFS), the armed hold's
    /// mode, and when its last stall ended.
    openats: u64,
    statxs: u64,
    hold_mode: u64,
    stalled_until: u64,
}

impl PerfState {
    pub const fn new(recv: u64) -> Self {
        Self {
            direct_counters: [0; 15],
            ring_counters: [0; 16],
            recv,
            vfs: None,
            idx: 0,
            armed: None,
            held: None,
            samples: [0; VP1_SAMPLES],
            samples2: [0; VP1_SAMPLES],
            last: [0; 4],
            nc_reads: 0,
            openats: 0,
            statxs: 0,
            hold_mode: 0,
            stalled_until: 0,
        }
    }

    /// `true` when the message was this benchmark's and has been dealt with.
    pub fn on_message(&mut self, received: &ReceivedMessage) -> bool {
        let msg = &received.message;
        // VR1-F2: the claimed-receiver witness's paired callers (`settle_pair`).
        #[cfg(feature = "nr6-settle-witness")]
        if received.sender_tid == INIT_TID && msg.opcode == settle_pair::VR1_OP_SETTLE_PAIR {
            settle_pair::serve(self.vfs, self.recv, received);
            return true;
        }
        if received.sender_tid == INIT_TID
            && ((0x7601..=0x7607).contains(&msg.opcode) || (0x7609..=0x760F).contains(&msg.opcode))
        {
            self.from_init(received);
            return true;
        }
        if msg.opcode == yarm_ipc_abi::vfs_abi::VFS_OP_OPENAT {
            self.openats += 1;
        }
        if msg.opcode == VFS_OP_STATX {
            self.statxs += 1;
        }
        if msg.opcode == VFS_OP_STATX
            && let Some(reply_cap) = received.reply_cap
            && StatxInlinePath::decode(msg.as_slice())
                .is_some_and(|a| a.path.ends_with(VP1_HOLD_SUFFIX))
        {
            let t = now_ns();
            let Some((bytes, len)) = VfsCompletion::ok(VFS_OP_STATX, VP1_HOLD_VALUE, 0).encode(&[])
            else {
                return false;
            };
            let Ok(response) = Message::with_header(0, 0, 0, None, &bytes[..len]) else {
                return false;
            };
            self.held = Some((reply_cap, response));
            let acked = match self.armed.take() {
                Some(arm) => {
                    reply_words(arm, &[t]);
                    1
                }
                None => 0,
            };
            yarm_user_rt::user_log!(
                "VP1_HOLD_RECEIVED t={} sender_tid={} acked={} mode={}",
                t,
                received.sender_tid,
                acked,
                self.hold_mode
            );
            if self.hold_mode == VS1_HOLD_MODE_STALL {
                // Stop receiving: the endpoint fills behind this instance. Slept in 10 ms slices on
                // CLOCK_MONOTONIC, never waiting for a message.
                let until = t + VS1_STALL_NS;
                while now_ns() < until {
                    let _ = yarm_user_rt::syscall::nanosleep(&Timespec::from_ns(10_000_000), None);
                }
                self.stalled_until = now_ns();
                self.hold_mode = VS1_HOLD_MODE_RECEIVING;
            }
            return true;
        }
        false
    }

    /// `vfs-perf-nc-wrong-bytes`: the negative control corrupts every 37th READ completion's
    /// first data byte. Everywhere else the completion goes out unchanged.
    pub fn outgoing(&mut self, request_op: u16, response: Message) -> Message {
        #[cfg(feature = "vfs-perf-nc-wrong-bytes")]
        if request_op == yarm_ipc_abi::vfs_abi::VFS_OP_READ {
            self.nc_reads += 1;
            if self.nc_reads % 37 == 0
                && let Ok((c, data)) = VfsCompletion::decode(response.as_slice())
                && !data.is_empty()
            {
                let mut d = [0u8; 104];
                let n = data.len().min(d.len());
                d[..n].copy_from_slice(&data[..n]);
                d[0] ^= 0xFF;
                if let Some((bytes, len)) = c.encode(&d[..n])
                    && let Ok(m) = Message::with_header(0, 0, 0, None, &bytes[..len])
                {
                    return m;
                }
            }
        }
        let _ = (request_op, &mut self.nc_reads);
        response
    }

    /// VFS-SESSION1: record the session server's counters after one of its messages.
    pub fn note_direct(&mut self, d: &super::session::DirectServer) {
        let c = &d.counters;
        self.direct_counters = [
            c.opened,
            c.closed,
            c.swept,
            c.inline_reads,
            c.inline_writes,
            c.reg_reads,
            c.reg_writes,
            c.inline_bytes_out,
            c.inline_bytes_in,
            c.window_bytes,
            c.refused_stale,
            c.refused_owner,
            c.refused_right,
            c.refused_reg,
            (d.live_sessions() as u64) | (c.released_windows << 32),
        ];
    }

    /// VFS-RING1: record the ring counters (every turn of the service loop: rings are served
    /// outside any request).
    pub fn note_rings(&mut self, d: &super::session::DirectServer) {
        self.ring_counters = super::ring_witness::ring_counters(d);
    }

    fn from_init(&mut self, received: &ReceivedMessage) {
        let msg = &received.message;
        match msg.opcode {
            super::ring_witness::VR1_OP_RING_COUNTERS => {
                if let Some(r) = received.reply_cap {
                    reply_words(r, &self.ring_counters);
                }
            }
            #[cfg(feature = "vfs-ring-witness")]
            super::ring_witness::VR1_OP_RING => {
                let w = words::<5>(msg.as_slice());
                // SAFETY: the single-threaded service loop is the only user (`RingCell`).
                let client = unsafe { &mut *RING_CLIENT.0.get() };
                let out = client.command(self.vfs, self.recv, w);
                if let Some(r) = received.reply_cap {
                    reply_words(r, &out);
                }
                if w[0] == super::ring_witness::R_EXIT {
                    // SAFETY: no pointer arguments; ends this process with its session, ring and
                    // pending entries left to VFS's reclaim and the backend's teardown.
                    let _ = unsafe { yarm_user_rt::syscall::exit_current_task() };
                }
            }
            super::session_witness::VS1_OP_DIRECT_COUNTERS => {
                if let Some(r) = received.reply_cap {
                    let mut w = [0u64; 16];
                    w[..15].copy_from_slice(&self.direct_counters);
                    w[15] = yarm_user_rt::syscall::map_ops();
                    reply_words(r, &w);
                }
            }
            super::session_witness::VS1_OP_DIRECT => {
                let w = words::<5>(msg.as_slice());
                // SAFETY: the single-threaded service loop is the only user (`DirectCell`).
                let client = unsafe { &mut *DIRECT_CLIENT.0.get() };
                let out = client.command(self.vfs, self.recv, self.idx, w);
                if let Some(r) = received.reply_cap {
                    reply_words(r, &out);
                }
                if w[0] == super::session_witness::D_EXIT {
                    // SAFETY: no pointer arguments; ends this single-threaded process, its
                    // sessions and registered windows left to their owners' reclamation.
                    let _ = unsafe { yarm_user_rt::syscall::exit_current_task() };
                }
            }
            VP1_OP_CLIENT_SETUP => {
                self.vfs = received.transferred_cap;
                self.idx = words::<1>(msg.as_slice())[0];
                yarm_user_rt::user_log!(
                    "VP1_CLIENT_READY idx={} vfs_cap={} reply_ep={}",
                    self.idx,
                    self.vfs.unwrap_or(0),
                    self.recv
                );
            }
            VP1_OP_PING => {
                if let Some(r) = received.reply_cap {
                    reply_words(r, &[self.vfs.is_some() as u64, self.idx]);
                }
            }
            VP1_OP_HOLD_ARM => {
                self.armed = received.reply_cap;
                self.hold_mode = words::<1>(msg.as_slice())[0];
            }
            // Flood frames only fill the endpoint; once received they are dropped.
            VS1_OP_FLOOD => {}
            VS1_OP_COUNTS => {
                if let Some(r) = received.reply_cap {
                    reply_words(r, &[self.openats, self.statxs, self.stalled_until]);
                }
            }
            VS1_OP_ABANDON => {
                // `[target, count, timeout_ns, exit_after]`: `count` requests through VFS, each
                // abandoned when its reply has not arrived within `timeout_ns` (the receive's
                // deadline is also the kernel's deadline for that reply: it settles the record),
                // then reply `[timed_out, busy, other, sent]` to init and, with `exit_after`,
                // exit with the last request still outstanding (`timeout_ns` 0: no wait at all).
                let [target, count, timeout_ns, exit_after, ..] = words::<4>(msg.as_slice());
                let path = if target == VP1_TARGET_HOLD {
                    VP1_HOLD_PATH
                } else {
                    VS1_A_PATH
                };
                let (mut timed_out, mut busy, mut other, mut sent) = (0u64, 0u64, 0u64, 0u64);
                let request = if target == VS1_TARGET_B_SESSION {
                    // A delegated-session OPEN (read/write, asking for the reach) whose reply is
                    // abandoned: VFS must roll the backend's session back (VFS.md §3.7).
                    yarm_ipc_abi::vfs_abi::OpenAtInlinePath {
                        dirfd: 0,
                        flags: yarm_ipc_abi::file_session_abi::SESSION_RIGHT_READ
                            | yarm_ipc_abi::file_session_abi::SESSION_RIGHT_WRITE
                            | yarm_ipc_abi::file_session_abi::OPEN_F_WANT_REACH,
                        mode: 0,
                        path: super::session_witness::VS1_DIRECT_PATH,
                    }
                    .encode()
                    .and_then(|(b, n)| {
                        Message::with_header(
                            0,
                            yarm_ipc_abi::file_session_abi::VFS_OP_OPEN_SESSION,
                            0,
                            None,
                            &b[..n],
                        )
                        .ok()
                    })
                } else {
                    yarm_ipc_abi::vfs_abi::StatxInlinePath {
                        dirfd: 0,
                        flags: 0,
                        mask_or_buf: 0,
                        path,
                    }
                    .encode()
                    .and_then(|(b, n)| Message::with_header(0, VFS_OP_STATX, 0, None, &b[..n]).ok())
                };
                if let (Some(vfs), Some(m)) = (self.vfs, request) {
                    for _ in 0..count.min(16) {
                        // SAFETY: the transferred VFS SEND capability and this instance's endpoint.
                        if unsafe { yarm_user_rt::syscall::ipc_call(vfs, self.recv, &m) }.is_err() {
                            other += 1;
                            continue;
                        }
                        sent += 1;
                        if timeout_ns == 0 {
                            continue;
                        }
                        let ticks = yarm_user_rt::syscall::ticks_covering_ns(timeout_ns);
                        // SAFETY: this instance's own endpoint (its reply endpoint for VFS calls).
                        match unsafe {
                            yarm_user_rt::syscall::ipc_recv_v2_timeout_quiet(self.recv, ticks)
                        } {
                            Ok(None) => timed_out += 1,
                            Ok(Some(r)) => match VfsCompletion::decode(r.message.as_slice()) {
                                Ok((c, _))
                                    if c.status == yarm_ipc_abi::vfs_abi::VFS_STATUS_ERR_BUSY =>
                                {
                                    busy += 1
                                }
                                _ => other += 1,
                            },
                            Err(_) => other += 1,
                        }
                    }
                }
                yarm_user_rt::user_log!(
                    "VS1_ABANDON_DONE idx={} target={} sent={} timed_out={} busy={} other={} exit={}",
                    self.idx,
                    target,
                    sent,
                    timed_out,
                    busy,
                    other,
                    exit_after
                );
                if let Some(r) = received.reply_cap {
                    reply_words(r, &[timed_out, busy, other, sent]);
                }
                if exit_after != 0 {
                    // SAFETY: no pointer arguments; ends this single-threaded process with its
                    // last request still outstanding at VFS.
                    let _ = unsafe { yarm_user_rt::syscall::exit_current_task() };
                }
            }
            VP1_OP_HOLD_RELEASE => {
                let t = now_ns();
                let released = match self.held.take() {
                    Some((cap, response)) => {
                        // SAFETY: VFS's one-shot reply capability of the held request.
                        unsafe { yarm_user_rt::syscall::ipc_reply_settled(cap, &response) }.is_ok()
                    }
                    None => false,
                };
                if let Some(r) = received.reply_cap {
                    reply_words(r, &[t, released as u64]);
                }
            }
            VP1_OP_RUN => {
                let [kind, file, start_at, ..] = words::<4>(msg.as_slice());
                let s = self.run(kind, file as usize, start_at);
                self.last = [kind, file, s.ok, s.t_first];
                if let Some(r) = received.reply_cap {
                    reply_words(
                        r,
                        &[
                            s.ok, s.bad, s.errs, s.bytes, s.digest, s.t_first, s.t_last, s.requests,
                        ],
                    );
                }
            }
            VP1_OP_DUMP => {
                let [round, phase, ..] = words::<2>(msg.as_slice());
                self.dump(round, phase);
                if let Some(r) = received.reply_cap {
                    let arrays = 1 + u64::from(self.last[0] == VP1_KIND_OPEN);
                    reply_words(r, &[VP1_SAMPLES as u64 * arrays]);
                }
            }
            VP1_OP_ONESHOT => {
                let target = words::<1>(msg.as_slice())[0];
                let path = match target {
                    VP1_TARGET_HOLD => VP1_HOLD_PATH,
                    VS1_TARGET_A => VS1_A_PATH,
                    VS1_TARGET_B_HOLD => VS1_B_HOLD_PATH,
                    _ => VP1_B_PATH,
                };
                let (Some(vfs), Some(r)) = (self.vfs, received.reply_cap) else {
                    return;
                };
                let t0 = now_ns();
                // SAFETY: the VFS SEND capability init transferred; this instance's own endpoint.
                let res = if target == VS1_TARGET_B_OPEN {
                    match unsafe { yarm_user_rt::vfs_client::vfs_openat(vfs, self.recv, path, 0) } {
                        Ok(fd) => {
                            // SAFETY: as above; the fd this session just opened.
                            let _ =
                                unsafe { yarm_user_rt::vfs_client::vfs_close(vfs, self.recv, fd) };
                            Ok(fd)
                        }
                        Err(e) => Err(e),
                    }
                } else {
                    unsafe { yarm_user_rt::vfs_client::vfs_statx(vfs, self.recv, path) }
                };
                let t1 = now_ns();
                let (status, value) = match res {
                    Ok(v) => (0, v),
                    Err(yarm_user_rt::vfs_client::VfsClientError::Status(s)) => (u64::from(s), 0),
                    Err(_) => (u64::MAX, 0),
                };
                reply_words(r, &[t0, t1, status, value]);
            }
            _ => {}
        }
    }

    fn run(&mut self, kind: u64, file: usize, start_at: u64) -> Summary {
        let mut s = Summary {
            digest: FNV_OFFSET,
            ..Summary::default()
        };
        self.samples = [0; VP1_SAMPLES];
        self.samples2 = [0; VP1_SAMPLES];
        if kind == VP1_KIND_CAL {
            return self.calibrate(start_at);
        }
        let (Some(vfs), true) = (self.vfs, file < VP1_FILES) else {
            s.errs = 1;
            return s;
        };
        let reply = self.recv;
        if start_at != 0 {
            let at = Timespec::from_ns(start_at);
            let _ =
                yarm_user_rt::syscall::clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &at, None);
        }
        let path = VP1_FILE_PATHS[file];
        let blind = cfg!(feature = "vfs-perf-nc-wrong-bytes");
        if kind == VP1_KIND_STATX {
            for i in 0..VP1_WARMUP + VP1_SAMPLES {
                let t0 = now_ns();
                // SAFETY: the transferred VFS SEND capability; this instance's own endpoint.
                let r = unsafe { yarm_user_rt::vfs_client::vfs_statx(vfs, reply, path) };
                let t1 = now_ns();
                s.requests += 1;
                if i < VP1_WARMUP {
                    continue;
                }
                let k = i - VP1_WARMUP;
                if k == 0 {
                    s.t_first = t0;
                }
                s.t_last = t1;
                self.samples[k] = (t1 - t0).min(u64::from(u32::MAX)) as u32;
                match r {
                    Ok(v) => {
                        let size = statx_size(v);
                        s.digest = fnv1a(s.digest, &size.to_le_bytes());
                        if size == VP1_FILE_LEN as u64 {
                            s.ok += 1;
                        } else {
                            s.bad += 1;
                        }
                    }
                    Err(_) => s.errs += 1,
                }
            }
        } else if kind == VP1_KIND_READ {
            // SAFETY: as above.
            let fd = match unsafe { yarm_user_rt::vfs_client::vfs_openat(vfs, reply, path, 0) } {
                Ok(fd) => fd,
                Err(_) => {
                    s.errs = 1;
                    return s;
                }
            };
            s.requests += 1;
            for i in 0..VP1_WARMUP + VP1_SAMPLES {
                let mut buf = [0u8; VP1_READ_LEN];
                let t0 = now_ns();
                // SAFETY: as above; `buf` is this frame's.
                let r = unsafe { yarm_user_rt::vfs_client::vfs_read(vfs, reply, fd, &mut buf) };
                let t1 = now_ns();
                s.requests += 1;
                let off = i * VP1_READ_LEN;
                let good = matches!(r, Ok(n) if n == VP1_READ_LEN)
                    && (blind || (0..VP1_READ_LEN).all(|j| buf[j] == vp1_byte(file, off + j)));
                if i < VP1_WARMUP {
                    if !good {
                        s.bad += 1;
                    }
                    continue;
                }
                let k = i - VP1_WARMUP;
                if k == 0 {
                    s.t_first = t0;
                }
                s.t_last = t1;
                self.samples[k] = (t1 - t0).min(u64::from(u32::MAX)) as u32;
                match r {
                    Ok(n) => {
                        s.bytes += n as u64;
                        s.digest = fnv1a(s.digest, &buf[..n.min(VP1_READ_LEN)]);
                        if good {
                            s.ok += 1;
                        } else {
                            s.bad += 1;
                        }
                    }
                    Err(_) => s.errs += 1,
                }
            }
            // SAFETY: as above.
            if unsafe { yarm_user_rt::vfs_client::vfs_close(vfs, reply, fd) }.is_err() {
                s.errs += 1;
            }
            s.requests += 1;
        } else if kind == VP1_KIND_OPEN {
            for i in 0..VP1_WARMUP + VP1_SAMPLES {
                let t0 = now_ns();
                // SAFETY: as above.
                let fd = unsafe { yarm_user_rt::vfs_client::vfs_openat(vfs, reply, path, 0) };
                let t1 = now_ns();
                // SAFETY: as above.
                let closed = match fd {
                    Ok(fd) => {
                        unsafe { yarm_user_rt::vfs_client::vfs_close(vfs, reply, fd) }.is_ok()
                    }
                    Err(_) => false,
                };
                let t2 = now_ns();
                s.requests += 1 + u64::from(fd.is_ok());
                let good = fd.is_ok() && closed;
                if i < VP1_WARMUP {
                    if !good {
                        s.bad += 1;
                    }
                    continue;
                }
                let k = i - VP1_WARMUP;
                if k == 0 {
                    s.t_first = t0;
                }
                s.t_last = t2;
                self.samples[k] = (t1 - t0).min(u64::from(u32::MAX)) as u32;
                self.samples2[k] = (t2 - t1).min(u64::from(u32::MAX)) as u32;
                if good {
                    s.ok += 1;
                    s.digest = fnv1a(s.digest, &[1]);
                } else if fd.is_err() {
                    s.errs += 1;
                } else {
                    s.bad += 1;
                }
            }
        } else {
            s.errs = 1;
        }
        s
    }

    /// The bracket alone: `VP1_WARMUP + VP1_SAMPLES` pairs of back-to-back NR 18 reads.
    fn calibrate(&mut self, start_at: u64) -> Summary {
        let mut s = Summary {
            digest: FNV_OFFSET,
            ..Summary::default()
        };
        if start_at != 0 {
            let at = Timespec::from_ns(start_at);
            let _ =
                yarm_user_rt::syscall::clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &at, None);
        }
        for i in 0..VP1_WARMUP + VP1_SAMPLES {
            let t0 = now_ns();
            let t1 = now_ns();
            if i < VP1_WARMUP {
                continue;
            }
            let k = i - VP1_WARMUP;
            if k == 0 {
                s.t_first = t0;
            }
            s.t_last = t1;
            self.samples[k] = (t1 - t0).min(u64::from(u32::MAX)) as u32;
            s.ok += 1;
            s.digest = fnv1a(s.digest, &[1]);
        }
        s
    }

    fn dump(&self, round: u64, phase: u64) {
        let kind = match self.last[0] {
            VP1_KIND_STATX => "statx",
            VP1_KIND_READ => "read",
            VP1_KIND_OPEN => "open",
            _ => "cal",
        };
        Self::dump_array(&self.samples, round, phase, kind, self.idx);
        if self.last[0] == VP1_KIND_OPEN {
            Self::dump_array(&self.samples2, round, phase, "close", self.idx);
        }
    }

    fn dump_array(samples: &[u32], round: u64, phase: u64, kind: &str, idx: u64) {
        for (line, chunk) in samples.chunks(VP1_DUMP_PER_LINE).enumerate() {
            let mut text = alloc::string::String::new();
            for (i, v) in chunk.iter().enumerate() {
                if i != 0 {
                    text.push(',');
                }
                let _ = core::fmt::Write::write_fmt(&mut text, format_args!("{}", v));
            }
            yarm_user_rt::user_log!(
                "VP1_S r={} ph={} k={} c={} i={} ns={}",
                round,
                phase,
                kind,
                idx,
                line * VP1_DUMP_PER_LINE,
                text
            );
        }
    }
}

/// VR1-F2: the claimed-receiver witness's two callers (`nr6-settle-witness` only).
#[cfg(feature = "nr6-settle-witness")]
#[path = "settle_pair.rs"]
pub mod settle_pair;

#[cfg(test)]
mod tests {
    use super::*;

    /// The digest a client reports for a timed phase over fixture file `file`.
    fn read_digest(file: usize) -> u64 {
        let mut h = FNV_OFFSET;
        for i in VP1_WARMUP..VP1_WARMUP + VP1_SAMPLES {
            let mut chunk = [0u8; VP1_READ_LEN];
            for (j, b) in chunk.iter_mut().enumerate() {
                *b = vp1_byte(file, i * VP1_READ_LEN + j);
            }
            h = fnv1a(h, &chunk);
        }
        h
    }

    #[test]
    fn fnv1a_is_the_standard_64_bit_function() {
        assert_eq!(fnv1a(FNV_OFFSET, b""), 0xCBF2_9CE4_8422_2325);
        assert_eq!(fnv1a(FNV_OFFSET, b"a"), 0xAF63_DC4C_8601_EC8C);
    }

    #[test]
    fn the_fixture_digests_are_the_ones_the_grader_and_the_first_live_boot_computed() {
        // scripts/grade-vfs-perf.py computes these from its own copy of the byte function; the
        // first x86_64 dev boot's clients reported exactly them.
        assert_eq!(read_digest(0), 0x3dc5_7e15_d3d6_d725);
        assert_eq!(read_digest(1), 0xfeec_ba92_d5c6_4d25);
        assert_eq!(read_digest(2), 0xe913_624e_719d_4125);
        let mut h = FNV_OFFSET;
        for _ in 0..VP1_SAMPLES {
            h = fnv1a(h, &(VP1_FILE_LEN as u64).to_le_bytes());
        }
        assert_eq!(h, 0x7adf_cd2d_36cd_c325);
    }

    #[test]
    fn the_fixture_is_what_one_read_phase_consumes_and_its_bytes_vary() {
        assert_eq!(VP1_FILE_LEN, 9216);
        assert_eq!(vp1_byte(0, 0), 0x5A);
        assert_eq!(vp1_byte(1, 256), 224);
        // No two clients' files agree on a whole read.
        for i in 0..VP1_WARMUP + VP1_SAMPLES {
            let off = i * VP1_READ_LEN;
            let a: [u8; VP1_READ_LEN] = core::array::from_fn(|j| vp1_byte(0, off + j));
            let b: [u8; VP1_READ_LEN] = core::array::from_fn(|j| vp1_byte(1, off + j));
            assert_ne!(a, b);
        }
    }

    #[test]
    fn one_dump_line_fits_a_printk_record() {
        // `VP1_S r=R ph=P k=statx c=C i=III ns=` + 10 values of 10 digits and their commas, inside
        // the 192-byte record with the kernel's `USER_LOG tid=NNNNN msg=` prefix.
        let line = 36 + VP1_DUMP_PER_LINE * 11;
        assert!(line + 24 <= 192, "{line}");
    }

    #[test]
    fn vs1_witness_bounds_stretch_only_in_an_instrumented_image() {
        assert_eq!(vs1_time_scale(true), 1);
        assert_eq!(vs1_time_scale(false), VS1_VERBOSE_TIME_SCALE);
        assert_eq!(vs1_image_time_scale(true, false), 1);
        assert_eq!(vs1_image_time_scale(false, false), 8);
        assert_eq!(vs1_image_time_scale(false, true), 32);
        let quiet = cfg!(feature = "console-quiet");
        let settle = cfg!(feature = "nr6-settle-witness");
        assert_eq!(
            VS1_STALL_NS,
            VS1_STALL_BASE_NS * if quiet { 1 } else { 8 } * if settle { 4 } else { 1 }
        );
        // init's bounds are scaled the same way from its own package's feature (vfs_perf_witness.rs).
        let src = include_str!(
            "../../../../yarm-control-plane-servers/src/control_plane/init/vfs_perf_witness.rs"
        );
        for c in [
            "const WATCHDOG_NS: u64 =",
            "const STALL_MARGIN_NS: u64 =",
            "const SETTLE_NS: u64 =",
            "const ABANDON_TIMEOUT_NS: u64 =",
            "const STALL_NS: u64 =",
        ] {
            let def = src.lines().find(|l| l.contains(c)).expect(c);
            assert!(def.contains("TIME_SCALE"), "{def}");
        }
        assert!(src.contains("vs1_image_time_scale("));
        assert!(src.contains("cfg!(feature = \"nr6-settle-witness\")"));
    }
}
