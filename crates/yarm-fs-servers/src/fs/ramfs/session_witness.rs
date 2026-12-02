// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan
//! VFS-SESSION1 — the delegated-session half of the VFS benchmark (`vfs-perf-witness`, default
//! off): a client instance opens `/ram/b/vs1-direct` as a delegated session through VFS
//! (`yarm_user_rt::file_session`) and reads and writes it straight on mount B's backend, as init
//! commands ([`VS1_OP_DIRECT`]); mount B's instance reports its session counters
//! ([`VS1_OP_DIRECT_COUNTERS`]).
//!
//! The client keeps a shadow of the file (the fixture [`vs1_dbyte`] plus every write it made), so
//! every byte a read returns — inline, or landed in a registered window — is checked, and so is
//! every byte a read must NOT touch (the window outside the transfer is filled with
//! [`WINDOW_SENTINEL`] first). It also reports what each operation cost: requests, file bytes in
//! IPC payloads, bytes the wrapper copied, and this process's mapping syscalls
//! (`yarm_user_rt::syscall::map_ops`).

use yarm_ipc_abi::file_session_abi::{SESSION_RIGHT_READ, SESSION_RIGHT_WRITE, SessionRef};
use yarm_ipc_abi::regio_abi::{REG_DIR_BOTH, REG_PAGE_BYTES};
use yarm_user_rt::file_session::{DirectFile, SessionError, TransferCost, Window};
use yarm_user_rt::syscall as sys;

/// init → client: `[cmd, a, b, c, d]` (one of the `D_*` commands); the reply is up to 16 words.
pub const VS1_OP_DIRECT: u16 = 0x760C;
/// init → a mount's instance: its session counters (`[opened, closed, swept, inline_reads,
/// inline_writes, reg_reads, reg_writes, inline_bytes_out, inline_bytes_in, window_bytes,
/// refused_stale, refused_owner, refused_right, refused_reg, live_sessions, map_ops]`).
pub const VS1_OP_DIRECT_COUNTERS: u16 = 0x760D;

pub const VS1_DIRECT_PATH: &[u8] = b"/ram/b/vs1-direct";
/// Three pages and a tail: reads at its end are short, and a 4 KiB window spans pages.
pub const VS1_DFILE_LEN: usize = 12_340;
pub const WINDOW_SENTINEL: u8 = 0xEE;
/// Where a client maps its registered windows (amortized: one; unamortized: a fresh one per op).
const WIN_VA: usize = 0x3700_0000;
const WIN2_VA: usize = 0x3710_0000;
pub const WIN_MAX_PAGES: usize = 4;

pub const D_OPEN: u64 = 1;
pub const D_READ: u64 = 2;
pub const D_WRITE: u64 = 3;
pub const D_REG: u64 = 4;
pub const D_WREAD: u64 = 5;
pub const D_WWRITE: u64 = 6;
pub const D_UNREG: u64 = 7;
pub const D_CLOSE: u64 = 8;
pub const D_PROBE: u64 = 9;
pub const D_SWEEP: u64 = 10;
pub const D_EXIT: u64 = 11;
pub const D_DUMP: u64 = 12;

/// `D_READ` / `D_WRITE` offset meaning "at the session cursor".
pub const AT_CURSOR: u64 = u64::MAX;

pub const PROBE_STALE: u64 = 1;
pub const PROBE_FOREIGN: u64 = 2;
pub const PROBE_STALE_REG: u64 = 3;
pub const PROBE_NO_RIGHT: u64 = 4;

pub const M_RELAY: u64 = 1;
pub const M_INLINE: u64 = 2;
pub const M_REG_AMORTIZED: u64 = 3;
pub const M_REG_UNAMORTIZED: u64 = 4;
pub const SWEEP_SIZES: [usize; 6] = [103, 104, 105, 512, 4096, 8192];
pub const SWEEP_ITERS: usize = 32;

/// Byte `off` of the session fixture.
pub const fn vs1_dbyte(off: usize) -> u8 {
    ((off * 7) ^ (off >> 8) ^ 0x5A) as u8
}

/// Byte `i` of a write made with `seed`.
pub const fn write_byte(seed: u64, i: usize) -> u8 {
    (seed as usize).wrapping_add(i * 13) as u8
}

/// The relay control's read: open through VFS, one VFS READ, close (three VFS requests).
fn relay_read(
    vfs: Option<u64>,
    recv: u64,
    buf: &mut [u8],
    cost: &mut TransferCost,
) -> Result<usize, SessionError> {
    let v = vfs.ok_or(SessionError::Ipc)?;
    // SAFETY: the VFS SEND capability init transferred; this instance's own endpoint.
    let fd = unsafe { yarm_user_rt::vfs_client::vfs_openat(v, recv, VS1_DIRECT_PATH, 0) }
        .map_err(|_| SessionError::Ipc)?;
    // SAFETY: as above; the descriptor just opened.
    let n = unsafe { yarm_user_rt::vfs_client::vfs_read(v, recv, fd, buf) };
    // SAFETY: as above.
    let _ = unsafe { yarm_user_rt::vfs_client::vfs_close(v, recv, fd) };
    let n = n.map_err(|_| SessionError::Ipc)?;
    cost.requests += 3;
    cost.payload_bytes += 2 * n as u32;
    cost.wrapper_copy_bytes += n as u32;
    Ok(n)
}

/// Seed the session fixture on mount B's instance.
pub fn seed_direct_file(
    backend: &mut super::tree::RamFsBackend,
) -> Result<(), super::tree::RamFsError> {
    backend.create_file(VS1_DIRECT_PATH)?;
    let fd = backend.open_path(VS1_DIRECT_PATH)?;
    let mut chunk = [0u8; 512];
    let mut off = 0;
    while off < VS1_DFILE_LEN {
        let n = chunk.len().min(VS1_DFILE_LEN - off);
        for (i, b) in chunk[..n].iter_mut().enumerate() {
            *b = vs1_dbyte(off + i);
        }
        backend.write_bytes(fd, &chunk[..n])?;
        off += n;
    }
    backend.close_fd(fd)?;
    Ok(())
}

fn now_ns() -> u64 {
    sys::clock_gettime(sys::CLOCK_MONOTONIC)
        .ok()
        .and_then(|t| t.as_ns())
        .unwrap_or(0)
}

/// A session error as one status word: VFS/backend status as is, a registration refusal as
/// `0x1_0000 | RegStatus`, a transport failure as `u64::MAX`.
pub fn status_word(e: SessionError) -> u64 {
    match e {
        SessionError::Status(s) => u64::from(s),
        SessionError::Reg(r) => 0x1_0000 | u64::from(r),
        SessionError::TooLarge => 0x2_0000,
        SessionError::Malformed => 0x3_0000,
        SessionError::Ipc => u64::MAX,
    }
}

struct Slot {
    file: DirectFile,
    /// Where the next cursor read or write starts (the backend's cursor, as modelled here).
    cursor: usize,
}

pub struct DirectClient {
    slots: [Option<Slot>; 2],
    /// `(instance, SEND)` of the backend's endpoint, once VFS handed it over.
    reach: Option<(u64, u64)>,
    admin: Option<u64>,
    win: Option<Window>,
    /// The last registration unregistered (for the stale-registration probe).
    old_reg: Option<(u32, u32)>,
    /// The last session closed (for the stale probe).
    closed: Option<SessionRef>,
    shadow: [u8; VS1_DFILE_LEN],
    samples: [u32; SWEEP_ITERS],
}

impl Default for DirectClient {
    fn default() -> Self {
        Self::new()
    }
}

impl DirectClient {
    pub const fn new() -> Self {
        let mut shadow = [0u8; VS1_DFILE_LEN];
        let mut i = 0;
        while i < VS1_DFILE_LEN {
            shadow[i] = vs1_dbyte(i);
            i += 1;
        }
        Self {
            slots: [None, None],
            reach: None,
            admin: None,
            win: None,
            old_reg: None,
            closed: None,
            shadow,
            samples: [0; SWEEP_ITERS],
        }
    }

    /// One `VS1_OP_DIRECT` command; returns the reply words.
    pub fn command(&mut self, vfs: Option<u64>, recv: u64, idx: u64, w: [u64; 5]) -> [u64; 16] {
        let mut out = [0u64; 16];
        let [cmd, a, b, c, d] = w;
        let slot = (a as usize).min(1);
        match cmd {
            D_OPEN => {
                let Some(vfs) = vfs else {
                    out[0] = u64::MAX;
                    return out;
                };
                let rights = if b == 0 {
                    SESSION_RIGHT_READ | SESSION_RIGHT_WRITE
                } else {
                    b
                };
                let t0 = now_ns();
                // SAFETY: the VFS SEND capability init transferred, this instance's endpoint, and
                // a reach VFS gave this process for the backend (when it has one).
                let r = unsafe { DirectFile::open(vfs, recv, VS1_DIRECT_PATH, rights, self.reach) };
                let t1 = now_ns();
                match r {
                    Ok(f) => {
                        let got_reach = self.reach.is_none_or(|(_, cap)| cap != f.backend);
                        self.reach = Some((f.grant.instance, f.backend));
                        out[..9].copy_from_slice(&[
                            0,
                            f.vfs_fd,
                            u64::from(f.grant.session.id),
                            u64::from(f.grant.session.generation),
                            f.grant.epoch,
                            f.grant.instance,
                            got_reach as u64,
                            t1 - t0,
                            f.backend,
                        ]);
                        self.slots[slot] = Some(Slot { file: f, cursor: 0 });
                    }
                    Err(e) => out[0] = status_word(e),
                }
            }
            D_READ | D_WRITE => {
                let Some(s) = self.slots[slot].as_mut() else {
                    out[0] = u64::MAX;
                    return out;
                };
                let len = (c as usize).min(104);
                let explicit = (b != AT_CURSOR).then_some(b);
                let at = explicit.map(|o| o as usize).unwrap_or(s.cursor);
                let mut cost = TransferCost::default();
                let maps0 = sys::map_ops();
                let mut buf = [0u8; 104];
                let t0 = now_ns();
                let r = if cmd == D_READ && cfg!(feature = "vfs-session-nc-relay") {
                    // The `vfs-session-nc-relay` control: the read goes through VFS (a VFS
                    // descriptor read from the start), as before VFS-SESSION1.
                    relay_read(vfs, recv, &mut buf[..len], &mut cost)
                } else if cmd == D_READ {
                    s.file.read_inline(explicit, &mut buf[..len], &mut cost)
                } else {
                    for (i, x) in buf[..len].iter_mut().enumerate() {
                        *x = write_byte(d, i);
                    }
                    s.file.write_inline(explicit, &buf[..len], &mut cost)
                };
                let t1 = now_ns();
                match r {
                    Ok(n) => {
                        let ok = if cmd == D_READ {
                            let want = len.min(VS1_DFILE_LEN.saturating_sub(at));
                            n == want && buf[..n] == self.shadow[at..at + n]
                        } else {
                            let fits = n == len && at + n <= VS1_DFILE_LEN;
                            if fits {
                                self.shadow[at..at + n].copy_from_slice(&buf[..n]);
                            }
                            fits
                        };
                        if explicit.is_none() {
                            s.cursor = at + n;
                        }
                        out[..9].copy_from_slice(&[
                            0,
                            n as u64,
                            ok as u64,
                            u64::from(cost.requests),
                            u64::from(cost.payload_bytes),
                            u64::from(cost.wrapper_copy_bytes),
                            sys::map_ops() - maps0,
                            t1 - t0,
                            at as u64,
                        ]);
                    }
                    Err(e) => out[0] = status_word(e),
                }
            }
            D_REG => {
                if self.slots[slot].is_none() {
                    out[0] = u64::MAX;
                    return out;
                }
                let maps0 = sys::map_ops();
                let pages = (b as usize).clamp(1, WIN_MAX_PAGES);
                match self.register(slot, WIN_VA, pages) {
                    Ok(w) => {
                        out[..5].copy_from_slice(&[
                            0,
                            u64::from(w.reg_id),
                            u64::from(w.generation),
                            sys::map_ops() - maps0,
                            w.len as u64,
                        ]);
                        self.win = Some(w);
                    }
                    Err(e) => out[0] = status_word(e),
                }
            }
            D_WREAD | D_WWRITE => {
                let (Some(s), Some(win)) = (self.slots[slot].as_mut(), self.win.as_mut()) else {
                    out[0] = u64::MAX;
                    return out;
                };
                let (buf_off, len) = (b as usize, c as usize);
                let explicit = (d != AT_CURSOR).then_some(d);
                let at = explicit.map(|o| o as usize).unwrap_or(s.cursor);
                if buf_off.checked_add(len).is_none_or(|e| e > win.len) {
                    out[0] = 0x2_0000;
                    return out;
                }
                let seed = at as u64 ^ 0xA5;
                // Reads: the whole window is the sentinel first, so a byte the transfer must not
                // touch is checkable afterwards. Writes: the transferred range holds the pattern.
                if cmd == D_WREAD {
                    win.bytes_mut().fill(WINDOW_SENTINEL);
                } else {
                    for (i, x) in win.bytes_mut()[buf_off..buf_off + len]
                        .iter_mut()
                        .enumerate()
                    {
                        *x = write_byte(seed, i);
                    }
                }
                let mut cost = TransferCost::default();
                let maps0 = sys::map_ops();
                let t0 = now_ns();
                let r = if cmd == D_WREAD {
                    s.file.read_window(win, buf_off, len, explicit, &mut cost)
                } else {
                    s.file.write_window(win, buf_off, len, explicit, &mut cost)
                };
                let t1 = now_ns();
                let maps = sys::map_ops() - maps0;
                match r {
                    Ok(n) => {
                        let bytes = win.bytes();
                        let ok = if cmd == D_WREAD {
                            let want = len.min(VS1_DFILE_LEN.saturating_sub(at));
                            n == want
                                && bytes[buf_off..buf_off + n] == self.shadow[at..at + n]
                                && bytes[..buf_off].iter().all(|x| *x == WINDOW_SENTINEL)
                                && bytes[buf_off + n..].iter().all(|x| *x == WINDOW_SENTINEL)
                        } else {
                            let fits = n == len && at + n <= VS1_DFILE_LEN;
                            if fits {
                                self.shadow[at..at + n]
                                    .copy_from_slice(&bytes[buf_off..buf_off + n]);
                            }
                            fits
                        };
                        if explicit.is_none() {
                            s.cursor = at + n;
                        }
                        out[..9].copy_from_slice(&[
                            0,
                            n as u64,
                            ok as u64,
                            u64::from(cost.requests),
                            u64::from(cost.payload_bytes),
                            u64::from(cost.wrapper_copy_bytes),
                            maps,
                            t1 - t0,
                            at as u64,
                        ]);
                    }
                    Err(e) => out[0] = status_word(e),
                }
            }
            D_UNREG => {
                let (Some(s), Some(win)) = (self.slots[slot].as_ref(), self.win.take()) else {
                    out[0] = u64::MAX;
                    return out;
                };
                let maps0 = sys::map_ops();
                let reg = (win.reg_id, win.generation);
                match s.file.unregister(win) {
                    Ok((va, len, cap)) => {
                        self.old_reg = Some(reg);
                        // SAFETY: this process's own object-mode buffer, no longer registered.
                        let _ = unsafe { sys::release_shared_region_range(cap, va, len) };
                        out[..2].copy_from_slice(&[0, sys::map_ops() - maps0]);
                    }
                    Err(e) => out[0] = status_word(e),
                }
            }
            D_CLOSE => match self.slots[slot].take() {
                Some(s) => {
                    let name = s.file.grant.session;
                    match s.file.close() {
                        Ok(()) => {
                            self.closed = Some(name);
                            out[0] = 0;
                        }
                        Err(e) => out[0] = status_word(e),
                    }
                }
                None => out[0] = u64::MAX,
            },
            D_PROBE => out[..2].copy_from_slice(&self.probe(recv, a, b, c)),
            D_SWEEP => {
                let r = self.sweep(vfs, recv, a, b as usize);
                out[..r.len()].copy_from_slice(&r);
            }
            D_DUMP => {
                // `[method, size]`: the last sweep's samples, 10 per line.
                for (k, chunk) in self.samples.chunks(10).enumerate() {
                    let mut line = [0u32; 10];
                    line[..chunk.len()].copy_from_slice(chunk);
                    yarm_user_rt::user_log!(
                        "VS1_SWEEP_S c={} m={} z={} i={} n={} v={},{},{},{},{},{},{},{},{},{}",
                        idx,
                        a,
                        b,
                        k * 10,
                        chunk.len(),
                        line[0],
                        line[1],
                        line[2],
                        line[3],
                        line[4],
                        line[5],
                        line[6],
                        line[7],
                        line[8],
                        line[9]
                    );
                }
                out[0] = SWEEP_ITERS as u64;
            }
            // The caller exits after this reply (perf_witness).
            D_EXIT => out[0] = 0,
            _ => out[0] = u64::MAX,
        }
        out
    }

    /// Map `pages` object-mode pages at `va` and register them with the session's backend.
    fn register(&mut self, slot: usize, va: usize, pages: usize) -> Result<Window, SessionError> {
        let s = self.slots[slot].as_ref().ok_or(SessionError::Ipc)?;
        let admin = match self.admin {
            Some(a) => a,
            None => {
                let a = s.file.admin_reach()?;
                self.admin = Some(a);
                a
            }
        };
        let bytes = pages * REG_PAGE_BYTES as usize;
        // SAFETY: a range this client reserves for its windows and keeps unmapped between uses.
        let (va, len, cap) =
            unsafe { sys::vm_anon_map_object(va, bytes, 0x3) }.map_err(|_| SessionError::Ipc)?;
        // SAFETY: just mapped writable, backed by `cap`, which this process owns.
        match unsafe { s.file.register(admin, va, len, cap, REG_DIR_BOTH) } {
            Ok(w) => Ok(w),
            Err(e) => {
                // SAFETY: this process's own buffer; not registered.
                let _ = unsafe { sys::release_shared_region_range(cap, va, len) };
                Err(e)
            }
        }
    }

    /// `[status, as_expected]`.
    fn probe(&mut self, recv: u64, kind: u64, id: u64, generation: u64) -> [u64; 2] {
        let Some((_, reach)) = self.reach else {
            return [u64::MAX, 0];
        };
        let mut cost = TransferCost::default();
        let mut buf = [0u8; 8];
        // A file named by someone else's (or a closed) session, on this process's own reach.
        let forged = |s: SessionRef| DirectFile {
            vfs_send: 0,
            reply_ep: recv,
            vfs_fd: 0,
            grant: yarm_ipc_abi::file_session_abi::SessionGrant {
                session: s,
                epoch: 0,
                instance: 0,
            },
            backend: reach,
            len_at_open: 0,
        };
        let (r, want) = match kind {
            PROBE_STALE => match self.closed {
                Some(s) => (
                    forged(s)
                        .read_inline(Some(0), &mut buf, &mut cost)
                        .map(|_| ()),
                    SessionError::Status(yarm_ipc_abi::file_session_abi::DIRECT_STATUS_STALE),
                ),
                None => return [u64::MAX, 0],
            },
            PROBE_FOREIGN => (
                forged(SessionRef {
                    id: id as u32,
                    generation: generation as u32,
                })
                .read_inline(Some(0), &mut buf, &mut cost)
                .map(|_| ()),
                SessionError::Status(yarm_ipc_abi::file_session_abi::DIRECT_STATUS_NOT_OWNER),
            ),
            PROBE_NO_RIGHT => match self.slots[(id as usize).min(1)].as_ref() {
                Some(s) => (
                    s.file.write_inline(Some(0), &buf, &mut cost).map(|_| ()),
                    SessionError::Status(yarm_ipc_abi::file_session_abi::DIRECT_STATUS_NO_RIGHT),
                ),
                None => return [u64::MAX, 0],
            },
            PROBE_STALE_REG => {
                let (Some(s), Some((reg_id, reg_gen))) = (self.slots[0].as_ref(), self.old_reg)
                else {
                    return [u64::MAX, 0];
                };
                // The retired registration's name on a window this process no longer has
                // registered: the backend must refuse it, never touch the old pages.
                let mut ghost = Window::forged(WIN2_VA, 4096, 0, reg_id, reg_gen);
                (
                    s.file
                        .read_window(&mut ghost, 0, 8, Some(0), &mut cost)
                        .map(|_| ()),
                    SessionError::Reg(yarm_ipc_abi::regio_abi::RegStatus::Stale as u32),
                )
            }
            _ => return [u64::MAX, 0],
        };
        match r {
            Ok(()) => [0, 0],
            Err(e) => [status_word(e), (e == want) as u64],
        }
    }

    /// `SWEEP_ITERS` reads of `size` bytes with `method`; returns `[ok, bad, errs, bytes,
    /// t_first, t_last, requests, payload_bytes, wrapper_copy_bytes, map_ops, iters]`.
    fn sweep(&mut self, vfs: Option<u64>, recv: u64, method: u64, size: usize) -> [u64; 11] {
        let (mut ok, mut bad, mut errs, mut bytes) = (0u64, 0u64, 0u64, 0u64);
        let mut cost = TransferCost::default();
        let mut buf = [0u8; 104];
        let size = size
            .min(WIN_MAX_PAGES * REG_PAGE_BYTES as usize)
            .min(VS1_DFILE_LEN);
        let maps0 = sys::map_ops();
        let (mut t_first, mut t_last) = (0u64, 0u64);
        let mut vfs_requests = 0u32;
        let mut relay_payload = 0u32;
        for i in 0..SWEEP_ITERS {
            let at = (i * 97) % (VS1_DFILE_LEN - size + 1);
            // Relay: VFS's descriptor, read from its start (opened and closed outside the timing).
            let relay_fd = if method == M_RELAY {
                vfs.and_then(|v| {
                    // SAFETY: the VFS SEND capability init transferred; this instance's endpoint.
                    unsafe { yarm_user_rt::vfs_client::vfs_openat(v, recv, VS1_DIRECT_PATH, 0) }
                        .ok()
                })
            } else {
                None
            };
            let t0 = now_ns();
            let mut good = true;
            let mut done = 0usize;
            match method {
                M_RELAY | M_INLINE => {
                    let start = if method == M_RELAY { 0 } else { at };
                    while done < size {
                        let n = (size - done).min(104);
                        let r = if method == M_RELAY {
                            match (vfs, relay_fd) {
                                (Some(v), Some(fd)) => {
                                    vfs_requests += 1;
                                    // SAFETY: as above; the descriptor this loop just opened.
                                    unsafe {
                                        yarm_user_rt::vfs_client::vfs_read(
                                            v,
                                            recv,
                                            fd,
                                            &mut buf[..n],
                                        )
                                    }
                                    .map_err(|_| ())
                                }
                                _ => Err(()),
                            }
                        } else {
                            match self.slots[0].as_ref() {
                                Some(s) => s
                                    .file
                                    .read_inline(
                                        Some((start + done) as u64),
                                        &mut buf[..n],
                                        &mut cost,
                                    )
                                    .map_err(|_| ()),
                                None => Err(()),
                            }
                        };
                        match r {
                            Ok(got) if got == n => {
                                good &= buf[..n] == self.shadow[start + done..start + done + n];
                                if method == M_RELAY {
                                    // The bytes crossed IPC twice: backend → VFS, VFS → client.
                                    relay_payload += 2 * n as u32;
                                }
                                done += n;
                            }
                            _ => {
                                good = false;
                                break;
                            }
                        }
                    }
                }
                M_REG_AMORTIZED | M_REG_UNAMORTIZED => {
                    let r = if method == M_REG_AMORTIZED {
                        match (self.slots[0].as_ref(), self.win.as_mut()) {
                            (Some(s), Some(w)) => s
                                .file
                                .read_window(w, 0, size, Some(at as u64), &mut cost)
                                .map(|n| (n, w.bytes()[..n] == self.shadow[at..at + n])),
                            _ => Err(SessionError::Ipc),
                        }
                    } else {
                        let pages = size.div_ceil(REG_PAGE_BYTES as usize).max(1);
                        match self.register(0, WIN2_VA, pages) {
                            Ok(mut w) => {
                                let s = self.slots[0].as_ref().expect("register checked it");
                                let r = s
                                    .file
                                    .read_window(&mut w, 0, size, Some(at as u64), &mut cost)
                                    .map(|n| (n, w.bytes()[..n] == self.shadow[at..at + n]));
                                match s.file.unregister(w) {
                                    Ok((va, len, cap)) => {
                                        // SAFETY: this process's own buffer, unregistered.
                                        let _ = unsafe {
                                            sys::release_shared_region_range(cap, va, len)
                                        };
                                    }
                                    Err(_) => good = false,
                                }
                                r
                            }
                            Err(e) => Err(e),
                        }
                    };
                    match r {
                        Ok((n, same)) if n == size => {
                            good &= same;
                            done = n;
                        }
                        _ => good = false,
                    }
                }
                _ => good = false,
            }
            let t1 = now_ns();
            if let (Some(v), Some(fd)) = (vfs, relay_fd) {
                // SAFETY: as above.
                let _ = unsafe { yarm_user_rt::vfs_client::vfs_close(v, recv, fd) };
            }
            if i == 0 {
                t_first = t0;
            }
            t_last = t1;
            self.samples[i] = (t1 - t0).min(u64::from(u32::MAX)) as u32;
            if done == size && good {
                ok += 1;
                bytes += size as u64;
            } else if done == size {
                bad += 1;
            } else {
                errs += 1;
            }
        }
        [
            ok,
            bad,
            errs,
            bytes,
            t_first,
            t_last,
            u64::from(cost.requests + vfs_requests),
            u64::from(cost.payload_bytes + relay_payload),
            u64::from(cost.wrapper_copy_bytes),
            sys::map_ops() - maps0,
            SWEEP_ITERS as u64,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fixture_varies_and_the_window_sentinel_is_not_a_fixture_run() {
        let distinct = (0..512)
            .map(vs1_dbyte)
            .collect::<alloc::collections::BTreeSet<u8>>();
        assert!(distinct.len() > 200);
        // Any 8 consecutive fixture bytes are never all the sentinel.
        assert!(
            (0..VS1_DFILE_LEN - 8).all(|o| (o..o + 8).any(|i| vs1_dbyte(i) != WINDOW_SENTINEL))
        );
        assert_ne!(write_byte(1, 0), write_byte(2, 0));
    }

    #[test]
    fn sweep_sizes_straddle_the_inline_limit_and_fit_the_window() {
        assert!(
            SWEEP_SIZES.contains(&(yarm_ipc_abi::file_session_abi::DIRECT_INLINE_READ_MAX - 1))
        );
        assert!(SWEEP_SIZES.contains(&yarm_ipc_abi::file_session_abi::DIRECT_INLINE_READ_MAX));
        assert!(
            SWEEP_SIZES.contains(&(yarm_ipc_abi::file_session_abi::DIRECT_INLINE_READ_MAX + 1))
        );
        assert!(
            SWEEP_SIZES
                .iter()
                .all(|z| *z <= WIN_MAX_PAGES * REG_PAGE_BYTES as usize && *z < VS1_DFILE_LEN)
        );
        assert!(
            VS1_DFILE_LEN > 3 * REG_PAGE_BYTES as usize,
            "a 4 KiB read spans pages"
        );
    }
}
