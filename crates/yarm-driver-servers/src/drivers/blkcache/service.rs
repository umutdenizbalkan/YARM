// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! blkcache's receive loop: decode, dispatch to the core (`cache.rs`), reply. STORAGE-TRANSPORT1
//! made every backend exchange correlated (F11) and added registered client buffers (F15).

use yarm_ipc_abi::blkcache_abi::*;
use yarm_ipc_abi::block_abi::{
    BLK_OP_GET_INFO, BLK_OP_READ, BlkGetInfoRequest, BlkReadReply, BlkReadRequest, BlkWriteReply,
    BlkWriteRequest,
};
use yarm_ipc_abi::regio_abi::{
    RegBeginReply, RegBeginRequest, RegCommitRequest, RegIoRequest, RegReply, RegStatus,
    RegUnregisterRequest,
};
use yarm_user_rt::ipc::Message;

use super::cache::{Cache, CacheOs, Event, Reply, SendError, register_backend};
use crate::drivers::regio::{Owner, Probe, RegOs, SyscallRegOs, instance_epoch};

#[cfg(test)]
use super::cache::{BackendRecord, MAX_BACKENDS, WriteThroughCache, block_reply};

/// The production [`CacheOs`]: blkcache's reply endpoint, its admin endpoint and the syscalls.
struct Sys {
    reply_recv: u64,
    admin: Option<SyscallRegOs>,
}

impl RegOs for Sys {
    fn probe_region(
        &mut self,
        window: usize,
        window_len: usize,
        write: bool,
    ) -> Result<Option<Probe>, ()> {
        match self.admin.as_mut() {
            Some(admin) => admin.probe_region(window, window_len, write),
            None => Err(()),
        }
    }
    fn read_ticket(&mut self, window: usize) -> u64 {
        // SAFETY: the region was just mapped at `window`.
        unsafe { core::ptr::read_volatile(window as *const u64) }
    }
    fn release_region(&mut self, cap: u64) {
        // SAFETY: this task's receiver-local copy.
        let _ = unsafe { yarm_user_rt::syscall::release_shared_region_mapping(cap) };
    }
    fn cap_live(&mut self, cap: u64) -> bool {
        matches!(
            yarm_user_rt::syscall::ipc_caller_session(cap),
            Err(yarm_user_rt::syscall::SyscallError::WrongObject)
        )
    }
    fn alive(&mut self, owner: Owner) -> bool {
        yarm_user_rt::syscall::ipc_session_live_threads(owner.tgid, owner.incarnation)
            .map(|n| n != 0)
            .unwrap_or(true)
    }
}

impl CacheOs for Sys {
    fn send(&mut self, send_cap: u64, opcode: u16, payload: &[u8]) -> Result<(), SendError> {
        let Ok(msg) = Message::with_header(0, opcode, 0, None, payload) else {
            return Err(SendError::Failed);
        };
        // SAFETY: `send_cap` is a backend SEND capability; replies come to `reply_recv`.
        match unsafe { yarm_user_rt::syscall::ipc_call(send_cap, self.reply_recv, &msg) } {
            Ok(()) => Ok(()),
            Err(
                yarm_user_rt::syscall::SyscallError::QueueFull
                | yarm_user_rt::syscall::SyscallError::WouldBlock,
            ) => Err(SendError::QueueFull),
            Err(_) => Err(SendError::Failed),
        }
    }

    fn recv_until(&mut self, deadline_ns: Option<u64>) -> Result<Option<Reply>, ()> {
        loop {
            // One receive covering ALL of the remaining budget, never a shorter slice: the
            // receive's deadline is also the kernel's deadline for the outstanding call's reply,
            // and when it expires the reply record is settled and the service's NR 7 is refused
            // (`IPCREPLY_DIRECT_REFUSED_PRE_LOCK ... terminal=Settled`). A 1-tick slice therefore
            // killed a reply that was still inside the budget whenever a tick boundary fell just
            // after the call (live, x86_64, where a tick is 800 ms). Deadlines are tick-granular,
            // so the wait is at least the remainder and at most one tick more.
            let ticks = match deadline_ns {
                None => 0,
                Some(d) => {
                    let now = self.now_ns();
                    if now >= d {
                        return Ok(None);
                    }
                    yarm_user_rt::syscall::ticks_covering_ns(d - now)
                }
            };
            // SAFETY: blkcache's own reply endpoint.
            match unsafe { yarm_user_rt::syscall::ipc_recv_timeout_quiet(self.reply_recv, ticks) } {
                Ok(Some(msg)) => return Ok(Some(Reply::from_slice(msg.as_slice()))),
                Ok(None) if deadline_ns.is_none() => return Ok(None),
                Ok(None) => {}
                Err(_) => return Err(()),
            }
        }
    }

    fn now_ns(&mut self) -> u64 {
        yarm_user_rt::syscall::clock_gettime(yarm_user_rt::syscall::CLOCK_MONOTONIC)
            .map(|ts| {
                (ts.sec as u64)
                    .wrapping_mul(1_000_000_000)
                    .wrapping_add(ts.nsec as u64)
            })
            .unwrap_or(0)
    }

    fn alloc_staging(&mut self, va: usize, len: u64) -> Result<u64, ()> {
        // SAFETY: the staging range is reserved for this and unmapped while no staging exists.
        unsafe { yarm_user_rt::syscall::vm_anon_map_object(va, len as usize, 0x3) }
            .map(|(_, _, cap)| cap)
            .map_err(|_| ())
    }

    fn release_staging(&mut self, cap: u64, va: usize, len: u64) {
        // SAFETY: the owner's own object, range and capability (NR 4 explicit form).
        let r =
            unsafe { yarm_user_rt::syscall::release_shared_region_range(cap, va, len as usize) };
        yarm_user_rt::user_log!(
            "BLKCACHE_ST_STAGING_RELEASE cap={} ok={}",
            cap,
            r.is_ok() as u8
        );
    }

    fn send_region(&mut self, admin_send: u64, cap: u64, len: u64) -> Result<(), ()> {
        // SAFETY: a SEND capability to the block service's admin endpoint; the whole object.
        unsafe { yarm_user_rt::syscall::send_shared_region_large(admin_send, cap, 0, len as usize) }
            .map_err(|_| ())
    }

    fn copy(&mut self, dst: usize, src: usize, len: usize) {
        for i in 0..len {
            // SAFETY: both ranges were resolved inside live mappings of this task.
            unsafe {
                let b = core::ptr::read_volatile((src + i) as *const u8);
                core::ptr::write_volatile((dst + i) as *mut u8, b);
            }
        }
    }

    fn write_bytes(&mut self, dst: usize, data: &[u8]) {
        for (i, b) in data.iter().enumerate() {
            // SAFETY: as above.
            unsafe { core::ptr::write_volatile((dst + i) as *mut u8, *b) };
        }
    }

    fn read_bytes(&mut self, src: usize, out: &mut [u8]) {
        for (i, b) in out.iter_mut().enumerate() {
            // SAFETY: as above.
            *b = unsafe { core::ptr::read_volatile((src + i) as *const u8) };
        }
    }

    fn note(&mut self, event: Event) {
        match event {
            Event::LateDiscarded { request_id } => {
                yarm_user_rt::user_log!("BLKCACHE_ST_LATE_DISCARDED request_id={:#x}", request_id)
            }
            Event::StrayDiscarded { len } => {
                yarm_user_rt::user_log!("BLKCACHE_ST_STRAY_DISCARDED len={}", len)
            }
            Event::TimedOut { request_id, slot } => yarm_user_rt::user_log!(
                "BLKCACHE_ST_TIMED_OUT request_id={:#x} slot={} quarantined=1",
                request_id,
                slot
            ),
            Event::QueueFull { request_id } => yarm_user_rt::user_log!(
                "BLKCACHE_ST_QUEUE_FULL request_id={:#x} received=0",
                request_id
            ),
            Event::StagingReady {
                epoch,
                reg_id,
                generation,
            } => yarm_user_rt::user_log!(
                "BLKCACHE_ST_STAGING_READY backend_epoch={:#x} reg_id={} generation={}",
                epoch,
                reg_id,
                generation
            ),
            Event::StagingReleased { reason } => {
                yarm_user_rt::user_log!("BLKCACHE_ST_STAGING_RELEASED reason={}", reason)
            }
            Event::OwnersSwept { count } => {
                yarm_user_rt::user_log!("BLKCACHE_ST_OWNERS_SWEPT count={}", count)
            }
            Event::QuarantineLifted { request_id } => yarm_user_rt::user_log!(
                "BLKCACHE_ST_QUARANTINE_LIFTED request_id={:#x} by=later_completion",
                request_id
            ),
        }
    }
}

fn reply_bytes(reply_cap: Option<u64>, opcode: u16, bytes: &[u8]) {
    if let Some(reply_cap) = reply_cap
        && let Ok(message) = Message::with_header(0, opcode, 0, None, bytes)
    {
        // SAFETY: the one-shot reply capability of the request being answered.
        // VFS-RING1 recovery: settled — `WouldBlock` (the caller still blocking) is retried, so
        // only a final refusal reaches this arm.
        if let Err(e) = unsafe { yarm_user_rt::syscall::ipc_reply_settled(reply_cap, &message) } {
            // The caller exited (or its own deadline settled the reply record) while its request
            // was being served: the reply is refused, nothing is delivered.
            yarm_user_rt::user_log!(
                "BLKCACHE_REPLY_REFUSED opcode={} reply_cap={} err={:?}",
                opcode,
                reply_cap,
                e
            );
        }
    }
}

fn return_reply(reply_cap: u64, opcode: u16, request_id: u64, status: u32) {
    let response = BlkCacheResponse {
        request_id,
        status,
        bytes_moved: 0,
        flags: 0,
    };
    reply_bytes(Some(reply_cap), opcode, &response.encode());
}

fn caller_of(reply_cap: Option<u64>) -> Option<Owner> {
    let (tgid, incarnation, _) = yarm_user_rt::syscall::ipc_caller_session(reply_cap?).ok()?;
    Some(Owner { tgid, incarnation })
}

fn reg_reply(request_id: u32, status: RegStatus, epoch: u64) -> RegReply {
    RegReply {
        request_id,
        status: status as u32,
        reg_id: 0,
        generation: 0,
        bytes: 0,
        epoch,
    }
}

pub fn run() {
    yarm_user_rt::user_log!("BLKCACHE_SRV_ENTRY");
    let ctx = yarm_user_rt::runtime::startup_context();
    let Some(reply_recv) = ctx.process_manager_reply_recv_cap else {
        yarm_user_rt::user_log!("BLKCACHE_NO_REPLY_RECV_CAP");
        loop {
            let _ = yarm_user_rt::syscall::yield_now();
        }
    };
    let Some(recv_cap) = ctx.process_manager_service_recv_ep else {
        yarm_user_rt::user_log!("BLKCACHE_NO_RECV_CAP");
        loop {
            let _ = yarm_user_rt::syscall::yield_now();
        }
    };
    let epoch = instance_epoch(recv_cap ^ reply_recv.rotate_left(17));
    let mut os = Sys {
        reply_recv,
        admin: ctx
            .service_admin_recv_ep
            .map(|admin_recv| SyscallRegOs { admin_recv }),
    };
    let mut cache = Cache::new(epoch);
    yarm_user_rt::user_log!(
        "BLKCACHE_SRV_READY epoch={:#x} admin={}",
        epoch,
        os.admin.is_some() as u8
    );

    loop {
        let received = match unsafe { yarm_user_rt::syscall::ipc_recv_v2(recv_cap) } {
            Ok(Some(received)) => received,
            Ok(None) => continue,
            Err(_) => {
                let _ = yarm_user_rt::syscall::yield_now();
                continue;
            }
        };
        let msg = received.message;
        let reply_cap = received.reply_cap;
        let payload = msg.as_slice();
        match msg.opcode {
            BLKCACHE_OP_WRITE_BLOCK => {
                let reply = match BlkWriteRequest::decode(payload) {
                    Ok(request) => cache.inline_write(&mut os, &request),
                    Err(status) => BlkWriteReply {
                        request_id: 0,
                        status,
                        bytes_accepted: 0,
                        sector_committed: 0,
                        lba: 0,
                        epoch,
                    },
                };
                reply_bytes(reply_cap, BLKCACHE_OP_WRITE_BLOCK, &reply.encode());
            }
            BLK_OP_GET_INFO => {
                let client_id = BlkGetInfoRequest::decode(payload).map_or(0, |r| r.request_id);
                let reply = cache.get_info(&mut os, client_id);
                yarm_user_rt::user_log!(
                    "BLKCACHE_GET_INFO_CALL_RETURN ok=1 status={}",
                    reply.status as u32
                );
                reply_bytes(reply_cap, BLK_OP_GET_INFO, &reply.encode());
            }
            BLK_OP_READ => {
                let reply = match BlkReadRequest::decode(payload) {
                    Ok(request) => cache.inline_read(&mut os, &request),
                    Err(status) => BlkReadReply {
                        request_id: 0,
                        status,
                        lba: 0,
                        sector_offset: 0,
                        bytes_read: 0,
                        data: [0; yarm_ipc_abi::block_abi::BLK_IPC_MAX_DATA_BYTES],
                    },
                };
                let (bytes, len) = reply.encode();
                reply_bytes(reply_cap, BLK_OP_READ, &bytes[..len]);
            }
            BLKCACHE_OP_REGISTER_BACKEND | BLKCACHE_OP_REPLACE_BACKEND => {
                let (Some(args), Some(tx_cap)) = (
                    RegisterBackendArgs::decode(payload),
                    received.transferred_cap,
                ) else {
                    yarm_user_rt::user_log!(
                        "BLKCACHE_BACKEND_REGISTER_REJECT opcode={} reason=DecodeOrCap",
                        msg.opcode
                    );
                    continue;
                };
                let result = if msg.opcode == BLKCACHE_OP_REGISTER_BACKEND {
                    register_backend(
                        &mut cache.backends,
                        args.backend_id,
                        tx_cap,
                        args.block_size,
                        args.block_count,
                    )
                } else {
                    cache.replace_backend(&mut os, args.backend_id, tx_cap, args.block_count)
                };
                yarm_user_rt::user_log!(
                    "BLKCACHE_BACKEND_REGISTERED backend_id={} opcode={} status={}",
                    args.backend_id,
                    msg.opcode,
                    result.err().unwrap_or(RegStatus::Ok) as u32
                );
                if result.is_ok() {
                    let blocks = cache.refresh_geometry(&mut os, args.backend_id);
                    yarm_user_rt::user_log!(
                        "BLKCACHE_BACKEND_GEOMETRY backend_id={} ok={} blocks={}",
                        args.backend_id,
                        blocks.is_some() as u8,
                        blocks.unwrap_or(0)
                    );
                }
                if result.is_ok()
                    && let Some(resp) = cache.probe_query_state(&mut os, args.backend_id)
                {
                    yarm_user_rt::user_log!(
                        "BLKCACHE_BACKEND_QUERY_STATE_RETURN backend_id={} status={} backend_epoch={:#x}",
                        args.backend_id,
                        resp.status,
                        resp.backend_generation
                    );
                }
            }
            BLKCACHE_OP_SET_BACKEND_ADMIN => {
                let result = match (
                    SetBackendAdminArgs::decode(payload),
                    received.transferred_cap,
                ) {
                    (Some(args), Some(cap)) => cache.set_backend_admin(args.backend_id, cap),
                    _ => Err(RegStatus::BadRequest),
                };
                yarm_user_rt::user_log!(
                    "BLKCACHE_BACKEND_ADMIN status={}",
                    result.err().unwrap_or(RegStatus::Ok) as u32
                );
            }
            BLKCACHE_OP_REG_BEGIN => {
                let (request_id, result) = match RegBeginRequest::decode(payload) {
                    None => (0, Err(RegStatus::BadRequest)),
                    Some(req) => (
                        req.request_id,
                        match caller_of(reply_cap) {
                            Some(owner) => {
                                cache.sweep(&mut os);
                                cache.clients.begin(owner, req.direction, req.len)
                            }
                            None => Err(RegStatus::Auth),
                        },
                    ),
                };
                let reply = RegBeginReply {
                    request_id,
                    status: result.err().unwrap_or(RegStatus::Ok) as u32,
                    ticket: result.unwrap_or(0),
                };
                reply_bytes(reply_cap, BLKCACHE_OP_REG_BEGIN, &reply.encode());
            }
            BLKCACHE_OP_REG_COMMIT => {
                let mut reply = reg_reply(0, RegStatus::BadRequest, epoch);
                if let Some(req) = RegCommitRequest::decode(payload) {
                    reply.request_id = req.request_id;
                    let result = match (caller_of(reply_cap), os.admin.is_some()) {
                        (Some(owner), true) => cache.clients.commit(&mut os, owner, req.ticket),
                        (None, _) => Err(RegStatus::Auth),
                        (_, false) => Err(RegStatus::Unavailable),
                    };
                    match result {
                        Ok((reg_id, generation, len)) => {
                            reply.status = RegStatus::Ok as u32;
                            reply.reg_id = reg_id;
                            reply.generation = generation;
                            reply.bytes = len;
                        }
                        Err(status) => reply.status = status as u32,
                    }
                }
                reply_bytes(reply_cap, BLKCACHE_OP_REG_COMMIT, &reply.encode());
            }
            BLKCACHE_OP_REG_UNREGISTER => {
                let mut reply = reg_reply(0, RegStatus::BadRequest, epoch);
                if let Some(req) = RegUnregisterRequest::decode(payload) {
                    reply.request_id = req.request_id;
                    reply.reg_id = req.reg_id;
                    reply.generation = req.generation;
                    let result = match caller_of(reply_cap) {
                        Some(owner) => {
                            cache
                                .clients
                                .unregister(&mut os, owner, req.reg_id, req.generation)
                        }
                        None => Err(RegStatus::Auth),
                    };
                    reply.status = result.err().unwrap_or(RegStatus::Ok) as u32;
                }
                reply_bytes(reply_cap, BLKCACHE_OP_REG_UNREGISTER, &reply.encode());
            }
            BLKCACHE_OP_READ_REG | BLKCACHE_OP_WRITE_REG => {
                let read = msg.opcode == BLKCACHE_OP_READ_REG;
                let reply = match (RegIoRequest::decode(payload), caller_of(reply_cap)) {
                    (Some(req), Some(owner)) => cache.reg_io(&mut os, owner, read, &req),
                    (Some(req), None) => reg_reply(req.request_id, RegStatus::Auth, epoch),
                    (None, _) => reg_reply(0, RegStatus::BadRequest, epoch),
                };
                reply_bytes(reply_cap, msg.opcode, &reply.encode());
            }
            BLKCACHE_OP_REGISTER_BUFFER
            | BLKCACHE_OP_UNREGISTER_BUFFER
            | BLKCACHE_OP_READ_BLOCK
            | BLKCACHE_OP_FLUSH
            | BLKCACHE_OP_INVALIDATE
            | BLKCACHE_OP_GET_STATS
            | BLKCACHE_OP_CANCEL => {
                if let Some(reply_cap) = reply_cap {
                    return_reply(reply_cap, msg.opcode, 0, BLKCACHE_STATUS_ERR_UNSUPPORTED);
                }
            }
            _ => {
                if let Some(reply_cap) = reply_cap {
                    return_reply(reply_cap, msg.opcode, 0, BLKCACHE_STATUS_ERR_BAD_REQUEST);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yarm_ipc_abi::block_abi::BlkStatus;

    #[test]
    fn register_backend_happy_duplicate_invalid_and_capacity() {
        let mut t = [BackendRecord::empty(); MAX_BACKENDS];
        assert_eq!(register_backend(&mut t, 1, 9, 512, 1), Ok(()));
        assert_eq!(register_backend(&mut t, 1, 9, 512, 1), Err(RegStatus::Busy));
        assert_eq!(
            register_backend(&mut t, 0, 9, 512, 1),
            Err(RegStatus::BadRequest)
        );
        assert_eq!(
            register_backend(&mut t, 2, 0, 512, 1),
            Err(RegStatus::BadRequest)
        );
        for i in 2..=MAX_BACKENDS as u64 {
            assert_eq!(register_backend(&mut t, i, i + 1, 512, 1), Ok(()));
        }
        assert_eq!(
            register_backend(&mut t, 99, 77, 512, 1),
            Err(RegStatus::NoMemory)
        );
        assert_eq!(t[0].incarnation, 1);
    }

    fn test_backend(block_count: u64) -> BackendRecord {
        BackendRecord {
            backend_id: 1,
            backend_send_cap: 9,
            admin_send_cap: None,
            block_size: 512,
            block_count,
            registered: true,
            incarnation: 1,
        }
    }

    fn write_sector(
        cache: &mut WriteThroughCache,
        backend: BackendRecord,
        downstream: &mut crate::drivers::virtio_blk::service::VirtioBlkWriteService<4>,
        request_id: u32,
        lba: u64,
        data: &[u8; 512],
    ) -> BlkWriteReply {
        use yarm_ipc_abi::block_abi::{
            BLK_SECTOR_SIZE, BLK_WRITE_F_FIRST, BLK_WRITE_F_LAST, BLK_WRITE_MAX_CHUNK_BYTES,
        };
        let mut offset = 0usize;
        let mut final_reply = None;
        while offset < BLK_SECTOR_SIZE as usize {
            let len = core::cmp::min(BLK_WRITE_MAX_CHUNK_BYTES, BLK_SECTOR_SIZE as usize - offset);
            let mut chunk = [0u8; BLK_WRITE_MAX_CHUNK_BYTES];
            chunk[..len].copy_from_slice(&data[offset..offset + len]);
            let request = BlkWriteRequest {
                request_id,
                flags: (if offset == 0 { BLK_WRITE_F_FIRST } else { 0 })
                    | (if offset + len == BLK_SECTOR_SIZE as usize {
                        BLK_WRITE_F_LAST
                    } else {
                        0
                    }),
                device_id: backend.backend_id,
                lba,
                sector_offset: offset as u32,
                data_len: len as u32,
                data: chunk,
            };
            final_reply =
                Some(cache.write(backend, &request, |chunk| downstream.handle_write(chunk)));
            offset += len;
        }
        final_reply.expect("write reply")
    }

    #[test]
    fn blkcache_write_through_then_read_and_overwrite_are_exact() {
        let backend = test_backend(4);
        let mut cache = WriteThroughCache::new();
        let mut downstream = crate::drivers::virtio_blk::service::VirtioBlkWriteService::<4>::new();
        let first = [0x6d; 512];
        let second = core::array::from_fn(|index| (index * 5) as u8);

        assert_eq!(
            write_sector(&mut cache, backend, &mut downstream, 1, 2, &first).status,
            BlkStatus::Success
        );
        assert_eq!(cache.read_sector(1, 2), Some(first));
        assert_eq!(downstream.read_sector(2), Ok(first));

        assert_eq!(
            write_sector(&mut cache, backend, &mut downstream, 2, 2, &second).status,
            BlkStatus::Success
        );
        assert_eq!(cache.read_sector(1, 2), Some(second));
        assert_eq!(downstream.read_sector(2), Ok(second));
        cache.invalidate(1, 2, 1);
        assert_eq!(cache.read_sector(1, 2), None);
    }

    #[test]
    fn blkcache_rejects_out_of_range_and_does_not_cache_failed_write() {
        use yarm_ipc_abi::block_abi::{BLK_WRITE_F_FIRST, BLK_WRITE_MAX_CHUNK_BYTES};
        let backend = test_backend(1);
        let mut cache = WriteThroughCache::new();
        let request = BlkWriteRequest {
            request_id: 1,
            flags: BLK_WRITE_F_FIRST,
            device_id: 1,
            lba: 1,
            sector_offset: 0,
            data_len: 1,
            data: [0xaa; BLK_WRITE_MAX_CHUNK_BYTES],
        };
        let reply = cache.write(backend, &request, |_| {
            block_reply(&request, BlkStatus::Success, 1, false)
        });
        assert_eq!(reply.status, BlkStatus::InvalidRequest);
        assert_eq!(cache.read_sector(1, 1), None);

        let request = BlkWriteRequest { lba: 0, ..request };
        let reply = cache.write(backend, &request, |_| {
            block_reply(&request, BlkStatus::IOError, 0, false)
        });
        assert_eq!(reply.status, BlkStatus::IOError);
        assert_eq!(cache.read_sector(1, 0), None);
    }
}
