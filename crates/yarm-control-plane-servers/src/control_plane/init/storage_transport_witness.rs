// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan
//! STORAGE-TRANSPORT1 — the live registered sector transport witness (init,
//! `storage-transport-witness`).
//!
//! Every transfer goes through the production path: init (the client) → blkcache → the block
//! service (`virtio_blk_srv`, memory-backed), over NR 6 / NR 7, with buffers init allocates with NR
//! 13 object mode and registers through the admin-endpoint + ticket protocol (`regio_abi`).
//! Writes are verified by reading the DEVICE directly (inline reads to the block service, not
//! through blkcache), so a cache echo cannot pass; reads are of bytes written to the device
//! directly. After each step init takes a ledger CHECKPOINT (a refused `CapRelinquish(0)`; the
//! witness kernel prints `ST1_LEDGER`).
//!
//! Steps: warm; read and write cycles of 1, 3 and 8 sectors at nonzero LBAs into nonzero buffer
//! offsets with guards on both sides; the inline F09/F10 path at its largest sizes; refusals
//! (wrong direction, out of range, stale); a delayed reply (timeout, then the late completion is
//! discarded while the next request completes); a full backend queue; NR 13 object-mode
//! refusals; replacement of the block service; replacement of blkcache; an owner that exits
//! with a request outstanding, swept by blkcache and reaped by PM.

use yarm_ipc_abi::blkcache_abi::{
    BLKCACHE_OP_READ_REG, BLKCACHE_OP_REG_BEGIN, BLKCACHE_OP_REG_COMMIT,
    BLKCACHE_OP_REG_UNREGISTER, BLKCACHE_OP_REGISTER_BACKEND, BLKCACHE_OP_REPLACE_BACKEND,
    BLKCACHE_OP_SET_BACKEND_ADMIN, BLKCACHE_OP_WRITE_BLOCK, BLKCACHE_OP_WRITE_REG,
    RegisterBackendArgs, SetBackendAdminArgs,
};
use yarm_ipc_abi::block_abi::{
    BLK_OP_READ, BLK_OP_WRITE, BLK_WRITE_F_FIRST, BLK_WRITE_F_LAST, BLK_WRITE_MAX_CHUNK_BYTES,
    BlkReadReply, BlkReadRequest, BlkStatus, BlkWriteReply, BlkWriteRequest, blk_read_chunks,
};
use yarm_ipc_abi::regio_abi::{
    REG_DIR_READ_INTO, REG_DIR_WRITE_FROM, REG_IO_F_WITNESS_DELAY_AFTER,
    REG_IO_F_WITNESS_DELAY_BEFORE, REG_IO_F_WITNESS_STAMP_FORWARDED, RegBeginReply,
    RegBeginRequest, RegCommitRequest, RegIoRequest, RegReply, RegStatus, RegUnregisterRequest,
};
use yarm_user_rt::ipc::Message;
use yarm_user_rt::syscall as sys;

const DEVICE: u64 = 1;
const PAGE: usize = 4096;
const GUARD: u8 = 0xA5;
/// Client buffers (all at least two pages, so the ledger's object-mode count is exact).
const VA_A: usize = 0x3100_0000;
const VA_B: usize = 0x3108_0000;
const VA_C: usize = 0x3110_0000;
const VA_CHILD: usize = 0x3118_0000;
/// The longest blkcache can wait for one backend reply on this port: its budget rounded up to
/// whole ticks of the kernel's receive deadline (1.6 s on x86_64, 550 ms on AArch64, 510 ms on
/// RISC-V).
const WINDOW_MS: u32 =
    (sys::tick_window_max_ns(yarm_ipc_abi::blkcache_abi::BLKCACHE_BACKEND_DEADLINE_NS) / 1_000_000)
        as u32;
const TICK_MS: u32 = (sys::SCHED_TICK_PERIOD_NS / 1_000_000) as u32;
/// A delayed request outlasts blkcache's whole window by a second, so its reply is late.
const DELAY_MS: u32 = WINDOW_MS + 1000;
/// The queue step's delayed request must outlast blkcache's window (C), the flood's last
/// one-tick send that finds the endpoint full, and D, with two seconds to spare.
const QUEUE_DELAY_MS: u32 = WINDOW_MS + TICK_MS + 2000;
const GEN_WINDOW: u64 = 64;
/// The owner-exit step: the block service holds the child's request this long before touching
/// staging. The child exits as soon as blkcache stamps its buffer (the request has been sent to
/// the block service), which is inside both that delay and blkcache's own budget.
const OWNER_DELAY_MS: u32 = 2000;
/// A bound, not a schedule: if no stamp arrives in this long the child exits anyway and says so
/// (`forwarded=0`), and the grader refuses the run.
const OWNER_STAMP_WAIT_MS: u64 = 10_000;

struct Buf {
    va: usize,
    len: usize,
    cap: u64,
    reg_id: u32,
    generation: u32,
}

struct Reply {
    bytes: [u8; 128],
    len: usize,
}

impl Reply {
    fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

struct W {
    /// blkcache's SEND and ADMIN SEND capabilities (the instance in use).
    bc: u64,
    bc_admin: u64,
    /// The block service's SEND capability (direct device access, bypassing blkcache).
    vb: u64,
    /// The block service's ADMIN SEND capability (init's copy).
    vb_admin: Option<u64>,
    reply: u64,
    next_id: u32,
    ok: bool,
}

fn status_name(s: u32) -> &'static str {
    match RegStatus::from_u32(s) {
        Some(RegStatus::Ok) => "Ok",
        Some(RegStatus::BadRequest) => "BadRequest",
        Some(RegStatus::Auth) => "Auth",
        Some(RegStatus::UnknownRegistration) => "UnknownRegistration",
        Some(RegStatus::Stale) => "Stale",
        Some(RegStatus::WrongDirection) => "WrongDirection",
        Some(RegStatus::OutOfRange) => "OutOfRange",
        Some(RegStatus::Busy) => "Busy",
        Some(RegStatus::TimedOut) => "TimedOut",
        Some(RegStatus::QueueFull) => "QueueFull",
        Some(RegStatus::Io) => "Io",
        Some(RegStatus::NoMemory) => "NoMemory",
        Some(RegStatus::Unavailable) => "Unavailable",
        None => "Unknown",
    }
}

fn checkpoint(tag: &str) {
    let r = sys::cap_relinquish(0);
    yarm_user_rt::user_log!(
        "ST1_CHECKPOINT tag={} probe={}",
        tag,
        match r {
            Err(sys::SyscallError::InvalidCapability) => "refused_invalid",
            Err(_) => "refused_other",
            Ok(_) => "unexpected_ok",
        }
    );
}

fn sleep_ms(ms: u64) {
    let _ = sys::nanosleep(&sys::Timespec::from_ns(ms * 1_000_000), None);
}

/// Wait `ms` by the monotonic clock, yielding: unlike `nanosleep`, not rounded to a tick.
/// Wait (yielding) until the 8 bytes at `va` read `want`, at most `bound_ms`.
fn wait_for_stamp(va: usize, want: u64, bound_ms: u64) -> bool {
    let t0 = now_ms();
    loop {
        let mut b = [0u8; 8];
        for (i, x) in b.iter_mut().enumerate() {
            // SAFETY: `va` is the start of this process's own registered buffer.
            *x = unsafe { core::ptr::read_volatile((va + i) as *const u8) };
        }
        if u64::from_le_bytes(b) == want {
            return true;
        }
        if now_ms().saturating_sub(t0) >= bound_ms {
            return false;
        }
        let _ = sys::yield_now();
    }
}

fn now_ms() -> u64 {
    sys::clock_gettime(sys::CLOCK_MONOTONIC)
        .map(|ts| (ts.sec as u64) * 1000 + (ts.nsec as u64) / 1_000_000)
        .unwrap_or(0)
}

fn pattern(lba: u64, salt: u8) -> [u8; 512] {
    core::array::from_fn(|i| (lba as u8).wrapping_mul(37) ^ (i as u8).wrapping_mul(3) ^ salt)
}

fn read_bytes(va: usize, out: &mut [u8]) {
    for (i, b) in out.iter_mut().enumerate() {
        // SAFETY: `va..va+out.len()` is inside one of this task's own buffers.
        *b = unsafe { core::ptr::read_volatile((va + i) as *const u8) };
    }
}

fn write_bytes(va: usize, data: &[u8]) {
    for (i, b) in data.iter().enumerate() {
        // SAFETY: as above.
        unsafe { core::ptr::write_volatile((va + i) as *mut u8, *b) };
    }
}

fn fill(va: usize, len: usize, v: u8) {
    for i in 0..len {
        // SAFETY: as above.
        unsafe { core::ptr::write_volatile((va + i) as *mut u8, v) };
    }
}

fn all_eq(va: usize, len: usize, v: u8) -> bool {
    // SAFETY: as above.
    (0..len).all(|i| unsafe { core::ptr::read_volatile((va + i) as *const u8) } == v)
}

impl W {
    fn id(&mut self) -> u32 {
        self.next_id = self.next_id.wrapping_add(1);
        self.next_id
    }

    /// NR 6, then receive until the reply `mine` accepts (a fork child's orphaned replies share
    /// init's reply endpoint; they are counted and skipped).
    fn call(
        &mut self,
        send: u64,
        opcode: u16,
        payload: &[u8],
        mine: impl Fn(&[u8]) -> bool,
    ) -> Option<Reply> {
        let msg = Message::with_header(0, opcode, 0, None, payload).ok()?;
        // SAFETY: init's own SEND capability and reply endpoint.
        if let Err(e) = unsafe { sys::ipc_call(send, self.reply, &msg) } {
            yarm_user_rt::user_log!("ST1_CALL_SEND_FAIL opcode={} err={:?}", opcode, e);
            return None;
        }
        for _ in 0..16 {
            // SAFETY: init's own reply endpoint.
            match unsafe { sys::ipc_recv_v2(self.reply) } {
                Ok(Some(r)) => {
                    let b = r.message.as_slice();
                    if mine(b) {
                        let mut bytes = [0u8; 128];
                        bytes[..b.len()].copy_from_slice(b);
                        return Some(Reply {
                            bytes,
                            len: b.len(),
                        });
                    }
                    yarm_user_rt::user_log!("ST1_INIT_STRAY len={}", b.len());
                }
                _ => return None,
            }
        }
        None
    }

    fn reg_call(&mut self, send: u64, opcode: u16, payload: &[u8], id: u32) -> RegReply {
        self.call(send, opcode, payload, |b| {
            RegReply::decode(b).is_some_and(|r| r.request_id == id)
        })
        .and_then(|r| RegReply::decode(r.as_slice()))
        .unwrap_or(RegReply {
            request_id: id,
            status: u32::MAX,
            reg_id: 0,
            generation: 0,
            bytes: 0,
            epoch: 0,
        })
    }

    /// Allocate (NR 13 object mode), check it is zeroed, register it with blkcache `(bc, admin)`.
    fn register_with(
        &mut self,
        bc: u64,
        admin: u64,
        va: usize,
        pages: usize,
        dir: u32,
    ) -> Option<Buf> {
        // SAFETY: `va` is a range this witness reserves and keeps unmapped between uses.
        let (va, len, cap) = match unsafe { sys::vm_anon_map_object(va, pages * PAGE, 0x3) } {
            Ok(v) => v,
            Err(e) => {
                yarm_user_rt::user_log!("ST1_ALLOC_FAIL va={:#x} err={:?}", va, e);
                return None;
            }
        };
        let zeroed = all_eq(va, len, 0);
        let id = self.id();
        let begin = RegBeginRequest {
            request_id: id,
            direction: dir,
            len: len as u64,
        };
        let ticket = self
            .call(bc, BLKCACHE_OP_REG_BEGIN, &begin.encode(), |b| {
                RegBeginReply::decode(b).is_some_and(|r| r.request_id == id)
            })
            .and_then(|r| RegBeginReply::decode(r.as_slice()))
            .filter(|r| r.status == RegStatus::Ok as u32)
            .map(|r| r.ticket);
        let mut out = None;
        if let Some(ticket) = ticket {
            write_bytes(va, &ticket.to_le_bytes());
            // SAFETY: blkcache's admin SEND capability; the whole object.
            let sent = unsafe { sys::send_shared_region_large(admin, cap, 0, len) }.is_ok();
            let id = self.id();
            let commit = RegCommitRequest {
                request_id: id,
                _reserved0: 0,
                ticket,
            };
            let r = self.reg_call(bc, BLKCACHE_OP_REG_COMMIT, &commit.encode(), id);
            if sent && r.status == RegStatus::Ok as u32 {
                out = Some(Buf {
                    va,
                    len,
                    cap,
                    reg_id: r.reg_id,
                    generation: r.generation,
                });
            }
        }
        yarm_user_rt::user_log!(
            "ST1_REGISTER va={:#x} len={} dir={} zeroed={} ok={}",
            va,
            len,
            dir,
            zeroed as u8,
            out.is_some() as u8
        );
        if !zeroed {
            self.ok = false;
        }
        if out.is_none() {
            // SAFETY: the owner's own object.
            let _ = unsafe { sys::release_shared_region_range(cap, va, len) };
        }
        out
    }

    fn register(&mut self, va: usize, pages: usize, dir: u32) -> Option<Buf> {
        let (bc, admin) = (self.bc, self.bc_admin);
        self.register_with(bc, admin, va, pages, dir)
    }

    fn unregister_at(&mut self, bc: u64, b: &Buf) -> u32 {
        let id = self.id();
        let req = RegUnregisterRequest {
            request_id: id,
            reg_id: b.reg_id,
            generation: b.generation,
            _reserved0: 0,
        };
        self.reg_call(bc, BLKCACHE_OP_REG_UNREGISTER, &req.encode(), id)
            .status
    }

    /// Unregister and release; `false` (and the witness fails) if either is refused.
    fn retire_at(&mut self, bc: u64, b: Buf) -> bool {
        let u = self.unregister_at(bc, &b);
        // SAFETY: the owner's own object, range and capability (NR 4 explicit form).
        let r = unsafe { sys::release_shared_region_range(b.cap, b.va, b.len) };
        let ok = u == RegStatus::Ok as u32 && r.is_ok();
        yarm_user_rt::user_log!(
            "ST1_RETIRE va={:#x} unregister={} release_ok={}",
            b.va,
            status_name(u),
            r.is_ok() as u8
        );
        self.ok &= ok;
        ok
    }

    fn retire(&mut self, b: Buf) -> bool {
        let bc = self.bc;
        self.retire_at(bc, b)
    }

    #[allow(clippy::too_many_arguments)]
    fn rio_at(
        &mut self,
        bc: u64,
        read: bool,
        reg: (u32, u32),
        sectors: u32,
        lba: u64,
        off: u64,
        flags: u32,
        delay_ms: u32,
    ) -> RegReply {
        let id = self.id();
        let req = RegIoRequest {
            request_id: id,
            reg_id: reg.0,
            generation: reg.1,
            sectors,
            lba,
            buf_offset: off,
            device_id: DEVICE,
            flags,
            delay_ms,
        };
        let op = if read {
            BLKCACHE_OP_READ_REG
        } else {
            BLKCACHE_OP_WRITE_REG
        };
        self.reg_call(bc, op, &req.encode(), id)
    }

    fn rio(&mut self, read: bool, b: &Buf, sectors: u32, lba: u64, off: u64) -> RegReply {
        let bc = self.bc;
        self.rio_at(bc, read, (b.reg_id, b.generation), sectors, lba, off, 0, 0)
    }

    // ── the device, directly (bypassing blkcache) ─────────────────────────────────────────

    fn dev_read_at(&mut self, vb: u64, lba: u64) -> Option<[u8; 512]> {
        let mut sector = [0u8; 512];
        for (off, len) in blk_read_chunks() {
            let id = self.id();
            let req = BlkReadRequest {
                request_id: id,
                sector_offset: off,
                device_id: DEVICE,
                lba,
                byte_len: len,
                _reserved0: 0,
            };
            let r = self.call(vb, BLK_OP_READ, &req.encode().ok()?, |b| {
                BlkReadReply::decode(b).is_some_and(|r| r.request_id == id)
            })?;
            let r = BlkReadReply::decode(r.as_slice())?;
            if r.status != BlkStatus::Success || r.bytes_read != len {
                return None;
            }
            sector[off as usize..(off + len) as usize].copy_from_slice(r.bytes());
        }
        Some(sector)
    }

    fn dev_read(&mut self, lba: u64) -> Option<[u8; 512]> {
        let vb = self.vb;
        self.dev_read_at(vb, lba)
    }

    /// Write one sector inline at the maximum chunk size, to `send` with `opcode` (the block
    /// service directly, or blkcache's inline write path).
    fn inline_write(&mut self, send: u64, opcode: u16, lba: u64, data: &[u8; 512]) -> bool {
        let id = self.id();
        let mut off = 0usize;
        while off < 512 {
            let len = (512 - off).min(BLK_WRITE_MAX_CHUNK_BYTES);
            let mut chunk = [0u8; BLK_WRITE_MAX_CHUNK_BYTES];
            chunk[..len].copy_from_slice(&data[off..off + len]);
            let req = BlkWriteRequest {
                request_id: id,
                flags: if off == 0 { BLK_WRITE_F_FIRST } else { 0 }
                    | if off + len == 512 {
                        BLK_WRITE_F_LAST
                    } else {
                        0
                    },
                device_id: DEVICE,
                lba,
                sector_offset: off as u32,
                data_len: len as u32,
                data: chunk,
            };
            let Ok(payload) = req.encode() else {
                return false;
            };
            let Some(r) = self.call(send, opcode, &payload, |b| {
                BlkWriteReply::decode(b).is_some_and(|r| r.request_id == id && r.lba == lba)
            }) else {
                return false;
            };
            match BlkWriteReply::decode(r.as_slice()) {
                Some(r)
                    if r.status == BlkStatus::Success
                        && r.bytes_accepted == len as u32
                        && r.sector_committed == u32::from(off + len == 512) => {}
                _ => return false,
            }
            off += len;
        }
        true
    }

    fn dev_write_at(&mut self, vb: u64, lba: u64, data: &[u8; 512]) -> bool {
        self.inline_write(vb, BLK_OP_WRITE, lba, data)
    }

    fn dev_write(&mut self, lba: u64, data: &[u8; 512]) -> bool {
        let vb = self.vb;
        self.dev_write_at(vb, lba, data)
    }

    /// Record a step's outcome.
    fn expect(&mut self, step: &str, what: &str, got: bool) {
        if !got {
            yarm_user_rt::user_log!("ST1_EXPECT_FAIL step={} what={}", step, what);
            self.ok = false;
        }
    }
}

// ── steps ───────────────────────────────────────────────────────────────────────────────────

fn cycles(w: &mut W) {
    for (n, (sectors, lba, off)) in [(1u32, 5u64, 512u64), (3, 11, 1024), (8, 17, 1536)]
        .into_iter()
        .enumerate()
    {
        // READ: bytes written to the device directly, read through the whole path.
        let salt = 0x40 + n as u8;
        let mut seeded = true;
        for i in 0..u64::from(sectors) {
            seeded &= w.dev_write(lba + i, &pattern(lba + i, salt));
        }
        let Some(b) = w.register(VA_A, 3, REG_DIR_READ_INTO) else {
            w.expect("read", "register", false);
            continue;
        };
        fill(b.va, b.len, GUARD);
        let r = w.rio(true, &b, sectors, lba, off);
        let n_bytes = sectors as usize * 512;
        let mut data_ok = true;
        for i in 0..sectors as usize {
            let mut got = [0u8; 512];
            read_bytes(b.va + off as usize + i * 512, &mut got);
            data_ok &= got == pattern(lba + i as u64, salt);
        }
        let guard_ok = all_eq(b.va, off as usize, GUARD)
            && all_eq(
                b.va + off as usize + n_bytes,
                b.len - off as usize - n_bytes,
                GUARD,
            );
        let ok = seeded && r.status == RegStatus::Ok as u32 && r.bytes == n_bytes as u64;
        yarm_user_rt::user_log!(
            "ST1_CYCLE kind=read sectors={} lba={} off={} status={} bytes={} data_ok={} guard_ok={}",
            sectors,
            lba,
            off,
            status_name(r.status),
            r.bytes,
            data_ok as u8,
            guard_ok as u8
        );
        w.expect("read", "transfer", ok && data_ok && guard_ok);
        w.retire(b);
        checkpoint(match sectors {
            1 => "read_1",
            3 => "read_3",
            _ => "read_8",
        });

        // WRITE: through the whole path, verified on the device directly.
        let wlba = lba + 2;
        let before_lo = w.dev_read(wlba - 1);
        let before_hi = w.dev_read(wlba + u64::from(sectors));
        let Some(b) = w.register(VA_B, 3, REG_DIR_WRITE_FROM) else {
            w.expect("write", "register", false);
            continue;
        };
        fill(b.va, b.len, GUARD);
        for i in 0..sectors as usize {
            write_bytes(
                b.va + off as usize + i * 512,
                &pattern(wlba + i as u64, salt ^ 0x55),
            );
        }
        let r = w.rio(false, &b, sectors, wlba, off);
        let mut device_ok = true;
        for i in 0..u64::from(sectors) {
            device_ok &= w.dev_read(wlba + i) == Some(pattern(wlba + i, salt ^ 0x55));
        }
        let neighbours_ok = before_lo.is_some()
            && w.dev_read(wlba - 1) == before_lo
            && w.dev_read(wlba + u64::from(sectors)) == before_hi;
        yarm_user_rt::user_log!(
            "ST1_CYCLE kind=write sectors={} lba={} off={} status={} bytes={} device_ok={} neighbours_ok={}",
            sectors,
            wlba,
            off,
            status_name(r.status),
            r.bytes,
            device_ok as u8,
            neighbours_ok as u8
        );
        w.expect(
            "write",
            "transfer",
            r.status == RegStatus::Ok as u32 && device_ok && neighbours_ok,
        );
        w.retire(b);
        checkpoint(match sectors {
            1 => "write_1",
            3 => "write_3",
            _ => "write_8",
        });
    }
}

/// F09 / F10 through the real wrappers at their largest sizes, via blkcache's inline paths.
fn inline(w: &mut W) {
    let data = pattern(28, 0x77);
    let bc = w.bc;
    let write_ok = w.inline_write(bc, BLKCACHE_OP_WRITE_BLOCK, 28, &data);
    let device_ok = w.dev_read(28) == Some(data);
    // The inline read through blkcache, chunk by chunk.
    let mut sector = [0u8; 512];
    let mut read_ok = true;
    for (off, len) in blk_read_chunks() {
        let id = w.id();
        let req = BlkReadRequest {
            request_id: id,
            sector_offset: off,
            device_id: DEVICE,
            lba: 28,
            byte_len: len,
            _reserved0: 0,
        };
        let Ok(payload) = req.encode() else {
            read_ok = false;
            break;
        };
        match w
            .call(bc, BLK_OP_READ, &payload, |b| {
                BlkReadReply::decode(b).is_some_and(|r| r.request_id == id)
            })
            .and_then(|r| BlkReadReply::decode(r.as_slice()))
        {
            Some(r) if r.status == BlkStatus::Success && r.bytes_read == len => {
                sector[off as usize..(off + len) as usize].copy_from_slice(r.bytes());
            }
            _ => read_ok = false,
        }
    }
    read_ok &= sector == data;
    yarm_user_rt::user_log!(
        "ST1_INLINE write_ok={} device_ok={} read_ok={} write_chunk={} request_frame={} read_chunk={}",
        write_ok as u8,
        device_ok as u8,
        read_ok as u8,
        BLK_WRITE_MAX_CHUNK_BYTES,
        2 + BlkWriteRequest::ENCODED_LEN,
        yarm_ipc_abi::block_abi::BLK_IPC_MAX_DATA_BYTES
    );
    w.expect("inline", "f09_f10", write_ok && device_ok && read_ok);
    checkpoint("inline");
}

fn refusals(w: &mut W) {
    let Some(b) = w.register(VA_A, 2, REG_DIR_READ_INTO) else {
        w.expect("refusals", "register", false);
        return;
    };
    let before = w.dev_read(2);
    let wd = w.rio(false, &b, 1, 2, 0);
    let unchanged = w.dev_read(2) == before;
    let oor_lba = w.rio(true, &b, 2, 31, 0);
    let oor_count = w.rio(true, &b, 9, 0, 0);
    let oor_buf = w.rio(true, &b, 2, 0, b.len as u64 - 512);
    let (old_id, old_gen) = (b.reg_id, b.generation);
    let un = w.unregister_at(w.bc, &b);
    let bc = w.bc;
    let stale1 = w.rio_at(bc, true, (old_id, old_gen), 1, 0, 0, 0, 0);
    // SAFETY: the owner's own object.
    let _ = unsafe { sys::release_shared_region_range(b.cap, b.va, b.len) };
    // Re-register (the slot is reused with a new generation): the old pair is still stale.
    let Some(b2) = w.register(VA_A, 2, REG_DIR_READ_INTO) else {
        w.expect("refusals", "re-register", false);
        return;
    };
    let stale2 = w.rio_at(bc, true, (old_id, old_gen), 1, 0, 0, 0, 0);
    let fresh = w.rio(true, &b2, 1, 0, 0);
    // Two lines: one log line is bounded in length.
    yarm_user_rt::user_log!(
        "ST1_REFUSE wrong_direction={} device_unchanged={} out_of_range_lba={} out_of_range_count={} out_of_range_buffer={}",
        status_name(wd.status),
        unchanged as u8,
        status_name(oor_lba.status),
        status_name(oor_count.status),
        status_name(oor_buf.status)
    );
    yarm_user_rt::user_log!(
        "ST1_REFUSE_STALE unregister={} stale_after_unregister={} slot_reused={} stale_after_reuse={} fresh={}",
        status_name(un),
        status_name(stale1.status),
        (b2.reg_id == old_id) as u8,
        status_name(stale2.status),
        status_name(fresh.status)
    );
    w.expect(
        "refusals",
        "statuses",
        wd.status == RegStatus::WrongDirection as u32
            && unchanged
            && oor_lba.status == RegStatus::OutOfRange as u32
            && oor_count.status == RegStatus::OutOfRange as u32
            && oor_buf.status == RegStatus::OutOfRange as u32
            && stale1.status == RegStatus::Stale as u32
            && stale2.status == RegStatus::Stale as u32
            && fresh.status == RegStatus::Ok as u32,
    );
    w.retire(b2);
    checkpoint("refusals");
}

/// F11: a delayed reply is a timeout for its own request; the next request is answered by its
/// own reply while the late one is discarded, and the late data reaches no client buffer.
fn late(w: &mut W) {
    let Some(b) = w.register(VA_A, 3, REG_DIR_READ_INTO) else {
        w.expect("late", "register", false);
        return;
    };
    fill(b.va, b.len, GUARD);
    let expect_b = w.dev_read(21);
    yarm_user_rt::user_log!("ST1_LATE_BEGIN delay_ms={}", DELAY_MS);
    let bc = w.bc;
    let a = w.rio_at(
        bc,
        true,
        (b.reg_id, b.generation),
        8,
        4,
        0,
        REG_IO_F_WITNESS_DELAY_BEFORE,
        DELAY_MS,
    );
    let a_wrote_nothing = all_eq(b.va, b.len, GUARD);
    // Long enough for the block service to finish the delayed request (its reply then waits in
    // blkcache's reply queue).
    sleep_ms(u64::from(DELAY_MS) + 600);
    let r = w.rio(true, &b, 1, 21, 8192);
    let mut got = [0u8; 512];
    read_bytes(b.va + 8192, &mut got);
    let b_ok = Some(got) == expect_b;
    let a_data_absent =
        all_eq(b.va, 8192, GUARD) && all_eq(b.va + 8192 + 512, b.len - 8192 - 512, GUARD);
    yarm_user_rt::user_log!(
        "ST1_LATE a_status={} a_wrote_nothing={} b_status={} b_data_ok={} a_data_absent={}",
        status_name(a.status),
        a_wrote_nothing as u8,
        status_name(r.status),
        b_ok as u8,
        a_data_absent as u8
    );
    w.expect(
        "late",
        "f11",
        a.status == RegStatus::TimedOut as u32
            && a_wrote_nothing
            && r.status == RegStatus::Ok as u32
            && b_ok
            && a_data_absent,
    );
    w.retire(b);
    checkpoint("late");
}

/// A full backend queue. A bounded sender (init's flood, NR 1 with a one-tick timeout) is
/// answered `TimedOut` once the block service's endpoint is full. blkcache's NR 6 to that endpoint
/// has no send timeout in the ABI (F18): it parks until the block service drains, and its request
/// is then served with its own reply and data, the timed-out request before it fenced free.
fn queue(w: &mut W) {
    let Some(b) = w.register(VA_A, 2, REG_DIR_READ_INTO) else {
        w.expect("queue", "register", false);
        return;
    };
    // Expected bytes read now, directly from the block service: while it sleeps below, a direct
    // read would park behind the backlog too.
    let expect_d = w.dev_read(4);
    let expect_e = w.dev_read(5);
    yarm_user_rt::user_log!("ST1_QUEUE_BEGIN delay_ms={}", QUEUE_DELAY_MS);
    let bc = w.bc;
    let c = w.rio_at(
        bc,
        true,
        (b.reg_id, b.generation),
        1,
        3,
        0,
        REG_IO_F_WITNESS_DELAY_BEFORE,
        QUEUE_DELAY_MS,
    );
    // The block service is asleep inside the delayed request: fill its endpoint. A plain NR 1 to
    // a full endpoint parks the sender until the receiver drains (a blocking send), so the flood
    // sends with a 1-tick bound: the first send that cannot be queued times out, and the
    // endpoint is then known to be full. (On x86_64 that `TimedOut` reached ring 3 only once
    // F17 was repaired: before it, the switched resume returned the parked snapshot's `Ok`.)
    let mut sent = 0u32;
    let mut err = "none";
    if let Ok(junk) = Message::with_header(0, 0x7F01, 0, None, &[0u8; 8]) {
        for _ in 0..256 {
            // SAFETY: init's own SEND capability to the block service; no reply capability, so
            // the service drops each one when it gets to it.
            match unsafe { sys::ipc_send_timeout_ticks(w.vb, &junk, 1) } {
                Ok(()) => sent += 1,
                Err(sys::SyscallError::TimedOut) => {
                    err = "TimedOut";
                    break;
                }
                Err(sys::SyscallError::QueueFull) => {
                    err = "QueueFull";
                    break;
                }
                Err(sys::SyscallError::WouldBlock) => {
                    err = "WouldBlock";
                    break;
                }
                Err(_) => {
                    err = "Other";
                    break;
                }
            }
        }
    }
    fill(b.va, b.len, GUARD);
    let t0 = now_ms();
    let d = w.rio(true, &b, 1, 4, 0);
    let d_ms = now_ms().saturating_sub(t0);
    let mut got = [0u8; 512];
    read_bytes(b.va, &mut got);
    let d_ok = Some(got) == expect_d && all_eq(b.va + 512, b.len - 512, GUARD);
    yarm_user_rt::user_log!(
        "ST1_QUEUE c_status={} flood_sent={} flood_err={} d_status={} d_data_ok={} d_ms={}",
        status_name(c.status),
        sent,
        err,
        status_name(d.status),
        d_ok as u8,
        d_ms
    );
    let e = w.rio(true, &b, 1, 5, 0);
    read_bytes(b.va, &mut got);
    let e_ok = Some(got) == expect_e;
    yarm_user_rt::user_log!(
        "ST1_QUEUE_AFTER e_status={} e_data_ok={}",
        status_name(e.status),
        e_ok as u8
    );
    w.expect(
        "queue",
        "queue_full",
        c.status == RegStatus::TimedOut as u32
            && matches!(err, "TimedOut" | "QueueFull" | "WouldBlock")
            && d.status == RegStatus::Ok as u32
            && d_ok
            && e.status == RegStatus::Ok as u32
            && e_ok,
    );
    w.retire(b);
    checkpoint("queue");
}

/// NR 13 object mode refuses, all or nothing.
fn partial(w: &mut W) {
    // SAFETY: a fresh range; mapped, then the refusals below must leave it as it is.
    let held = unsafe { sys::vm_anon_map_object(VA_C, 2 * PAGE, 0x3) };
    let overlap = held
        .as_ref()
        .map(|_| unsafe { sys::vm_anon_map_object(VA_C + PAGE, 2 * PAGE, 0x3) }.is_err())
        .unwrap_or(false);
    // SAFETY: refused (17 pages > the limit) before anything changes.
    let over_limit = unsafe { sys::vm_anon_map_object(VA_C + 0x8_0000, 17 * PAGE, 0x3) }.is_err();
    // SAFETY: refused (no READ).
    let write_only = unsafe { sys::vm_anon_map_object(VA_C + 0x8_0000, PAGE, 0x2) }.is_err();
    // SAFETY: refused (EXEC).
    let exec = unsafe { sys::vm_anon_map_object(VA_C + 0x8_0000, PAGE, 0x5) }.is_err();
    let held_intact = held.is_ok() && all_eq(VA_C, 2 * PAGE, 0);
    if let Ok((va, len, cap)) = held {
        // SAFETY: the owner's own object.
        let _ = unsafe { sys::release_shared_region_range(cap, va, len) };
    }
    yarm_user_rt::user_log!(
        "ST1_PARTIAL overlap_refused={} over_limit_refused={} write_only_refused={} exec_refused={} held_intact={}",
        overlap as u8,
        over_limit as u8,
        write_only as u8,
        exec as u8,
        held_intact as u8
    );
    w.expect(
        "partial",
        "refused",
        overlap && over_limit && write_only && exec && held_intact,
    );
    checkpoint("partial");
}

fn send_with_cap(to: u64, opcode: u16, cap: u64, payload: &[u8]) -> bool {
    let Ok(msg) = Message::with_header(0, opcode, Message::FLAG_CAP_TRANSFER, Some(cap), payload)
    else {
        return false;
    };
    // SAFETY: init's own SEND capability; `cap` is delegated (a copy).
    unsafe { sys::ipc_send(to, &msg) }.is_ok()
}

/// Replace the block service: the old staging is revoked, the old instance's late reply is a
/// stray, and I/O continues on the new instance's device.
fn backend_replace(w: &mut W, pm_send: u64, pm_recv: u64) {
    let Some(b) = w.register(VA_A, 2, REG_DIR_READ_INTO) else {
        w.expect("backend_replace", "register", false);
        return;
    };
    yarm_user_rt::user_log!("ST1_BACKEND_REPLACE_BEGIN");
    let bc = w.bc;
    let f = w.rio_at(
        bc,
        true,
        (b.reg_id, b.generation),
        1,
        6,
        0,
        REG_IO_F_WITNESS_DELAY_AFTER,
        DELAY_MS,
    );
    let Some((tid2, vb2, vb2_admin)) =
        super::spawn_v5_cap_with_grant(pm_send, pm_recv, 9, [0, 0, 0, 0], 1)
    else {
        w.expect("backend_replace", "spawn", false);
        return;
    };
    let args = RegisterBackendArgs {
        backend_id: DEVICE,
        backend_send_cap: vb2,
        block_size: 512,
        flags: 0,
        block_count: 32,
    };
    let replaced = send_with_cap(bc, BLKCACHE_OP_REPLACE_BACKEND, vb2, &args.encode());
    let admin = vb2_admin.is_some_and(|a| {
        send_with_cap(
            bc,
            BLKCACHE_OP_SET_BACKEND_ADMIN,
            a,
            &SetBackendAdminArgs { backend_id: DEVICE }.encode(),
        )
    });
    let fresh = pattern(7, 0x99);
    let seeded = w.dev_write_at(vb2, 7, &fresh);
    let old_sector = w.dev_read(7);
    w.vb = vb2;
    w.vb_admin = vb2_admin;
    fill(b.va, b.len, GUARD);
    let g = w.rio(true, &b, 1, 7, 0);
    let mut got = [0u8; 512];
    read_bytes(b.va, &mut got);
    let g_new = got == fresh && old_sector != Some(fresh);
    sleep_ms(u64::from(DELAY_MS) + 600);
    let h = w.rio(true, &b, 1, 7, 512);
    read_bytes(b.va + 512, &mut got);
    let h_new = got == fresh;
    yarm_user_rt::user_log!(
        "ST1_BACKEND_REPLACE new_tid={} f_status={} replaced={} admin={} seeded={} g_status={} g_from_new_device={} h_status={} h_from_new_device={}",
        tid2,
        status_name(f.status),
        replaced as u8,
        admin as u8,
        seeded as u8,
        status_name(g.status),
        g_new as u8,
        status_name(h.status),
        h_new as u8
    );
    w.expect(
        "backend_replace",
        "restart",
        f.status == RegStatus::TimedOut as u32
            && replaced
            && admin
            && seeded
            && g.status == RegStatus::Ok as u32
            && g_new
            && h.status == RegStatus::Ok as u32
            && h_new,
    );
    w.retire(b);
    checkpoint("backend_replaced");
}

/// Replace blkcache: the old instance's registration means nothing to the new one.
fn cache_replace(w: &mut W, pm_send: u64, pm_recv: u64) {
    yarm_user_rt::user_log!("ST1_CACHE_REPLACE_BEGIN");
    let Some((tid3, bc2, bc2_admin)) =
        super::spawn_v5_cap_with_grant(pm_send, pm_recv, 8, [0, 0, 0, 0], 1)
    else {
        w.expect("cache_replace", "spawn", false);
        return;
    };
    let Some(bc2_admin) = bc2_admin else {
        w.expect("cache_replace", "admin", false);
        return;
    };
    let args = RegisterBackendArgs {
        backend_id: DEVICE,
        backend_send_cap: w.vb,
        block_size: 512,
        flags: 0,
        block_count: 32,
    };
    let reg = send_with_cap(bc2, BLKCACHE_OP_REGISTER_BACKEND, w.vb, &args.encode());
    // The block service's admin capability, again (init still holds its copy from the spawn).
    let admin = w.vb_admin.is_some_and(|a| {
        send_with_cap(
            bc2,
            BLKCACHE_OP_SET_BACKEND_ADMIN,
            a,
            &SetBackendAdminArgs { backend_id: DEVICE }.encode(),
        )
    });
    let Some(old) = w.register(VA_A, 2, REG_DIR_READ_INTO) else {
        w.expect("cache_replace", "register_old", false);
        return;
    };
    let at_new = w.rio_at(bc2, true, (old.reg_id, old.generation), 1, 7, 0, 0, 0);
    let old_epoch = w.rio(true, &old, 1, 7, 0).epoch;
    let Some(new) = w.register_with(bc2, bc2_admin, VA_B, 2, REG_DIR_READ_INTO) else {
        w.expect("cache_replace", "register_new", false);
        return;
    };
    let io = w.rio_at(bc2, true, (new.reg_id, new.generation), 1, 7, 0, 0, 0);
    let mut got = [0u8; 512];
    read_bytes(new.va, &mut got);
    let data_ok = Some(got) == w.dev_read(7);
    yarm_user_rt::user_log!(
        "ST1_CACHE_REPLACE new_tid={} registered={} admin={} old_at_new={} epochs_differ={} new_status={} new_data_ok={}",
        tid3,
        reg as u8,
        admin as u8,
        status_name(at_new.status),
        (at_new.epoch != old_epoch && at_new.epoch != 0) as u8,
        status_name(io.status),
        data_ok as u8
    );
    w.expect(
        "cache_replace",
        "restart",
        reg && admin
            && (at_new.status == RegStatus::Stale as u32
                || at_new.status == RegStatus::UnknownRegistration as u32)
            && at_new.epoch != old_epoch
            && io.status == RegStatus::Ok as u32
            && data_ok,
    );
    w.retire_at(bc2, new);
    w.retire(old);
    checkpoint("cache_replaced");
}

// ── the fork child's capabilities (the fd witness's rank mapping) ───────────────────────────

fn occupied(cap: u64) -> bool {
    matches!(
        sys::ipc_caller_session(cap),
        Ok(_) | Err(sys::SyscallError::WrongObject)
    )
}

fn parent_rank(cap: u64, g0: u64) -> usize {
    let idx = cap & 0xFFFF;
    (0..idx)
        .filter(|&i| (g0..g0 + GEN_WINDOW).any(|g| occupied((g << 16) | i)))
        .count()
}

fn child_cap_at_rank(rank: usize, g0: u64) -> Option<u64> {
    let mut n = 0;
    for i in 0..1024u64 {
        let cap = (g0 << 16) | i;
        if occupied(cap) {
            if n == rank {
                return Some(cap);
            }
            n += 1;
        }
    }
    None
}

fn exit_now() -> ! {
    // SAFETY: no pointer arguments; this does not return on success.
    let _ = unsafe { sys::exit_current_task() };
    loop {
        let _ = sys::yield_now();
    }
}

/// An owner exits with a request outstanding: blkcache sweeps its registration, PM reaps it,
/// and its buffer returns to the allocator.
fn owner_exit(w: &mut W, pm_send: u64, pm_recv: u64) {
    let g0 = w.reply >> 16;
    let ranks = (
        parent_rank(w.bc, g0),
        parent_rank(w.bc_admin, g0),
        parent_rank(w.reply, g0),
    );
    yarm_user_rt::user_log!("ST1_OWNER_EXIT_BEGIN");
    // SAFETY: the existing NR 12 wrapper; the child exits below and never returns into init.
    let fr = unsafe { sys::fork_raw() };
    if fr.ret0 == 0 && fr.err != 0 && fr.err < 0x100 {
        w.expect("owner_exit", "fork", false);
        return;
    }
    if fr.ret0 == 0 {
        // ── CHILD ──
        let (Some(bc), Some(admin), Some(reply)) = (
            child_cap_at_rank(ranks.0, g0),
            child_cap_at_rank(ranks.1, g0),
            child_cap_at_rank(ranks.2, g0),
        ) else {
            yarm_user_rt::user_log!("ST1_CHILD_EXIT registered=0 sent=0 reason=no_caps");
            exit_now();
        };
        let mut c = W {
            bc,
            bc_admin: admin,
            vb: 0,
            vb_admin: None,
            reply,
            next_id: 0x4A00_0000,
            ok: true,
        };
        let Some(b) = c.register(VA_CHILD, 2, REG_DIR_READ_INTO) else {
            yarm_user_rt::user_log!("ST1_CHILD_EXIT registered=0 sent=0 reason=register");
            exit_now();
        };
        let id = c.id();
        let req = RegIoRequest {
            request_id: id,
            reg_id: b.reg_id,
            generation: b.generation,
            sectors: 2,
            lba: 9,
            buf_offset: 0,
            device_id: DEVICE,
            flags: REG_IO_F_WITNESS_DELAY_BEFORE | REG_IO_F_WITNESS_STAMP_FORWARDED,
            delay_ms: OWNER_DELAY_MS,
        };
        let sent = Message::with_header(0, BLKCACHE_OP_READ_REG, 0, None, &req.encode())
            .ok()
            // SAFETY: the child's copies of init's blkcache SEND capability and reply endpoint.
            .is_some_and(|m| unsafe { sys::ipc_call(bc, reply, &m) }.is_ok());
        // Exit only once blkcache has SENT the request to the block service, which it signals by
        // writing the request id into this buffer (`REG_IO_F_WITNESS_STAMP_FORWARDED`). From
        // then on the block service holds it for OWNER_DELAY_MS and blkcache waits on its budget,
        // so the request is in flight in both servers when this owner exits, and blkcache's
        // answer is refused (`BLKCACHE_REPLY_REFUSED`), which the grader requires.
        // A fixed wait cannot promise this order: qual-3's RISC-V boot spent a 200 ms wait while
        // blkcache, preempted, had not yet taken the request; blkcache then found the owner dead
        // and never forwarded it. A sleep is no better (dev5-x86_64-strict).
        let forwarded = sent && wait_for_stamp(b.va, u64::from(id), OWNER_STAMP_WAIT_MS);
        yarm_user_rt::user_log!(
            "ST1_CHILD_EXIT registered=1 sent={} forwarded={} request_outstanding=1",
            sent as u8,
            forwarded as u8
        );
        exit_now();
    }
    // ── PARENT: no request until the child's request has been answered (refused) in blkcache. ──
    sleep_ms(u64::from(OWNER_DELAY_MS) + u64::from(WINDOW_MS) + 1500);
    // A request to blkcache sweeps the dead owner's registration (and takes the late completion).
    let Some(b) = w.register(VA_B, 2, REG_DIR_READ_INTO) else {
        w.expect("owner_exit", "register", false);
        return;
    };
    let r = w.rio(true, &b, 1, 9, 0);
    w.retire(b);
    let reap = reap_child(pm_send, pm_recv, fr.ret0);
    yarm_user_rt::user_log!(
        "ST1_OWNER_EXIT child={} after_status={} reap_status={}",
        fr.ret0,
        status_name(r.status),
        reap
    );
    w.expect(
        "owner_exit",
        "reclaim",
        r.status == RegStatus::Ok as u32 && reap == 0,
    );
    checkpoint("owner_exit");
}

fn reap_child(pm_send: u64, pm_recv: u64, tid: u64) -> u64 {
    use crate::control_plane::process_manager::service::ST1_WITNESS_OP_REAP_EXITED_CHILD;
    let Ok(msg) = Message::with_header(
        0,
        ST1_WITNESS_OP_REAP_EXITED_CHILD,
        0,
        None,
        &tid.to_le_bytes(),
    ) else {
        return u64::MAX;
    };
    // SAFETY: init's PM SEND capability and reply endpoint.
    if unsafe { sys::ipc_call(pm_send, pm_recv, &msg) }.is_err() {
        return u64::MAX;
    }
    for _ in 0..16 {
        // SAFETY: as above.
        match unsafe { sys::ipc_recv_v2(pm_recv) } {
            Ok(Some(r)) if r.message.as_slice().len() == 8 => {
                return u64::from_le_bytes(r.message.as_slice().try_into().unwrap_or([0xff; 8]));
            }
            Ok(Some(r)) => {
                yarm_user_rt::user_log!("ST1_INIT_STRAY len={}", r.message.as_slice().len());
            }
            _ => return u64::MAX,
        }
    }
    u64::MAX
}

// ── entry ───────────────────────────────────────────────────────────────────────────────────

pub(super) fn run(
    bc: u64,
    bc_admin: Option<u64>,
    vb: u64,
    vb_admin: Option<u64>,
    pm_send: u64,
    pm_recv: u64,
) -> bool {
    yarm_user_rt::user_log!(
        "ST1_BEGIN blkcache_admin={} virtio_admin={}",
        bc_admin.is_some() as u8,
        vb_admin.is_some() as u8
    );
    let Some(bc_admin) = bc_admin else {
        yarm_user_rt::user_log!("ST1_WITNESS_DONE ok=0 reason=no_admin");
        return false;
    };
    let mut w = W {
        bc,
        bc_admin,
        vb,
        vb_admin,
        reply: pm_recv,
        next_id: 0x4900_0000,
        ok: true,
    };
    // Warm: blkcache sets up its staging buffer on the first registered transfer and keeps it.
    match w.register(VA_A, 2, REG_DIR_READ_INTO) {
        Some(b) => {
            let r = w.rio(true, &b, 1, 0, 0);
            w.expect("warm", "transfer", r.status == RegStatus::Ok as u32);
            w.retire(b);
        }
        None => w.expect("warm", "register", false),
    }
    checkpoint("warm");
    cycles(&mut w);
    inline(&mut w);
    refusals(&mut w);
    late(&mut w);
    queue(&mut w);
    partial(&mut w);
    backend_replace(&mut w, pm_send, pm_recv);
    cache_replace(&mut w, pm_send, pm_recv);
    owner_exit(&mut w, pm_send, pm_recv);
    yarm_user_rt::user_log!("ST1_WITNESS_DONE ok={}", w.ok as u8);
    w.ok
}
