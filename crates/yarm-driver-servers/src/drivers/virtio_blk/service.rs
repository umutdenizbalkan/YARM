// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

use yarm_ipc_abi::block_abi::{
    BLK_OP_GET_INFO, BLK_OP_READ, BLK_OP_READ_REG, BLK_OP_REG_BEGIN, BLK_OP_REG_COMMIT,
    BLK_OP_REG_UNREGISTER, BLK_OP_WRITE, BLK_OP_WRITE_REG, BLK_SECTOR_SIZE, BlkGetInfoReply,
    BlkGetInfoRequest, BlkReadReply, BlkReadRequest, BlkSectorWriteAssembler, BlkStatus,
    BlkWriteReply, BlkWriteRequest,
};
use yarm_ipc_abi::block_backend_abi::*;
use yarm_ipc_abi::regio_abi::{
    REG_DIR_READ_INTO, REG_DIR_WRITE_FROM, REG_IO_F_WITNESS_DELAY_AFTER,
    REG_IO_F_WITNESS_DELAY_BEFORE, REG_IO_F_WITNESS_MASK, REG_IO_F_WITNESS_STAMP_FORWARDED,
    REG_SECTOR_BYTES, RegBeginReply, RegBeginRequest, RegCommitRequest, RegIoRequest, RegReply,
    RegStatus, RegUnregisterRequest,
};
use yarm_user_rt::ipc::Message;

use crate::drivers::regio::{Owner, RegOs, RegTable, SyscallRegOs, instance_epoch};

/// STORAGE-TRANSPORT1: 32 sectors (16 KiB), so 8-sector transfers at nonzero LBAs fit with room
/// on both sides. Memory-backed: the "device" is this array; there is no virtqueue or DMA here.
pub const SERVICE_SECTORS: usize = 32;
/// Staging registrations the block service accepts (one per cache instance; two so a replacement
/// cache can register while the old instance's registration is still being retired).
pub const STAGING_REGISTRATIONS: usize = 2;
/// Where staging registrations are mapped in the block service (`REG_WINDOW_STRIDE` apart).
pub const STAGING_WINDOW_BASE: usize = 0x3400_0000;

pub use super::VirtioBlkWriteService;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockDeviceInfo {
    pub logical_block_size: u32,
    pub total_blocks: u64,
    pub feature_flags: u64,
}

/// Backend-neutral sector operations required by the existing block service.
pub trait BlockDeviceOps {
    fn get_info(&self) -> BlockDeviceInfo;
    fn read_sector(&mut self, lba: u64) -> Result<[u8; 512], ()>;
    fn write_sector(&mut self, lba: u64, data: &[u8; 512]) -> Result<u32, ()>;
}

/// Byte access to a registered buffer's mapping. Production: [`RawWindowMem`].
pub trait WindowMem {
    fn read(&mut self, addr: usize, out: &mut [u8]);
    fn write(&mut self, addr: usize, data: &[u8]);
}

/// Volatile copies through this task's mapping of a registered region.
pub struct RawWindowMem;

impl WindowMem for RawWindowMem {
    fn read(&mut self, addr: usize, out: &mut [u8]) {
        for (i, b) in out.iter_mut().enumerate() {
            // SAFETY: `addr..addr+out.len()` was resolved inside a live registration's mapping.
            *b = unsafe { core::ptr::read_volatile((addr + i) as *const u8) };
        }
    }
    fn write(&mut self, addr: usize, data: &[u8]) {
        for (i, b) in data.iter().enumerate() {
            // SAFETY: as above, and the registration's direction allows the server to write.
            unsafe { core::ptr::write_volatile((addr + i) as *mut u8, *b) };
        }
    }
}

/// Witness-only request flags are accepted only by a `storage-transport-witness` build.
pub const fn witness_flags_allowed() -> bool {
    cfg!(feature = "storage-transport-witness")
}

#[derive(Debug)]
pub struct BlockWriteService<D> {
    assembler: BlkSectorWriteAssembler,
    device: D,
    /// This service instance's identity (STORAGE-TRANSPORT1), carried in every reply.
    epoch: u64,
}

impl<D: BlockDeviceOps + Default> Default for BlockWriteService<D> {
    fn default() -> Self {
        Self::new()
    }
}

impl<D: BlockDeviceOps + Default> BlockWriteService<D> {
    pub fn new() -> Self {
        Self::with_backend(D::default())
    }
}

impl<D: BlockDeviceOps> BlockWriteService<D> {
    pub const fn with_backend(device: D) -> Self {
        Self::with_epoch(device, 0)
    }

    pub const fn with_epoch(device: D, epoch: u64) -> Self {
        Self {
            assembler: BlkSectorWriteAssembler::new(),
            device,
            epoch,
        }
    }

    pub fn backend(&self) -> &D {
        &self.device
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn handle_get_info(&self, request: &[u8]) -> BlkGetInfoReply {
        let (status, request_id) = match BlkGetInfoRequest::decode(request) {
            Some(req) => (BlkStatus::Success, req.request_id),
            None => (BlkStatus::InvalidRequest, 0),
        };
        let info = self.device.get_info();
        BlkGetInfoReply {
            status,
            request_id,
            logical_block_size: info.logical_block_size,
            epoch_lo: self.epoch as u32,
            total_blocks: info.total_blocks,
            feature_flags: info.feature_flags,
        }
    }

    /// STORAGE-TRANSPORT1 (F09): the inline read arm the service lacked — a byte range inside one
    /// sector.
    pub fn handle_read(&mut self, request: &BlkReadRequest) -> BlkReadReply {
        if request.validate().is_err() || request.lba >= self.device.get_info().total_blocks {
            return BlkReadReply::status_only(request, BlkStatus::InvalidRequest);
        }
        let Ok(sector) = self.device.read_sector(request.lba) else {
            return BlkReadReply::status_only(request, BlkStatus::IOError);
        };
        let mut reply = BlkReadReply::status_only(request, BlkStatus::Success);
        let start = request.sector_offset as usize;
        let n = request.byte_len as usize;
        reply.bytes_read = n as u32;
        reply.data[..n].copy_from_slice(&sector[start..start + n]);
        reply
    }

    pub fn handle_write(&mut self, request: &BlkWriteRequest) -> BlkWriteReply {
        let epoch = self.epoch;
        if request.lba >= self.device.get_info().total_blocks {
            self.assembler.reset();
            return write_reply(request, BlkStatus::InvalidRequest, 0, false, epoch);
        }
        let completed = match self.assembler.accept(request) {
            Ok(completed) => completed,
            Err(status) => return write_reply(request, status, 0, false, epoch),
        };
        let Some(sector) = completed else {
            return write_reply(request, BlkStatus::Success, request.data_len, false, epoch);
        };

        if self.device.write_sector(sector.lba, &sector.data).is_err() {
            return write_reply(request, BlkStatus::IOError, 0, false, epoch);
        }
        write_reply(request, BlkStatus::Success, request.data_len, true, epoch)
    }

    pub fn read_sector(&mut self, lba: u64) -> Result<[u8; 512], BlkStatus> {
        self.device
            .read_sector(lba)
            .map_err(|_| BlkStatus::InvalidRequest)
    }

    /// STORAGE-TRANSPORT1 — a registered transfer: `read` moves device sectors INTO the
    /// registration, otherwise FROM it to the device. Owner, generation, direction and range are
    /// enforced by the table; the LBA range by the device geometry.
    pub fn handle_reg_io<O: RegOs, M: WindowMem, const N: usize>(
        &mut self,
        table: &mut RegTable<N>,
        os: &mut O,
        mem: &mut M,
        owner: Option<Owner>,
        read: bool,
        request: &RegIoRequest,
    ) -> RegReply {
        let reply = |status: RegStatus, bytes: u64| RegReply {
            request_id: request.request_id,
            status: status as u32,
            reg_id: request.reg_id,
            generation: request.generation,
            bytes,
            epoch: self.epoch,
        };
        // The forwarded stamp is blkcache's (it strips the bit): never the block service's.
        if request.flags & !(REG_IO_F_WITNESS_MASK & !REG_IO_F_WITNESS_STAMP_FORWARDED) != 0
            || (request.flags != 0 && !witness_flags_allowed())
        {
            return reply(RegStatus::BadRequest, 0);
        }
        let Some(len) = request.byte_len() else {
            return reply(RegStatus::OutOfRange, 0);
        };
        let sectors = u64::from(request.sectors);
        let total = self.device.get_info().total_blocks;
        if request
            .lba
            .checked_add(sectors)
            .is_none_or(|end| end > total)
        {
            return reply(RegStatus::OutOfRange, 0);
        }
        let need = if read {
            REG_DIR_READ_INTO
        } else {
            REG_DIR_WRITE_FROM
        };
        let resolved = match table.resolve(
            os,
            owner,
            request.reg_id,
            request.generation,
            need,
            request.buf_offset,
            len,
        ) {
            Ok(resolved) => resolved,
            Err(status) => return reply(status, 0),
        };
        for i in 0..sectors {
            let addr = resolved.addr + (i * REG_SECTOR_BYTES) as usize;
            if read {
                let Ok(data) = self.device.read_sector(request.lba + i) else {
                    return reply(RegStatus::Io, i * REG_SECTOR_BYTES);
                };
                mem.write(addr, &data);
            } else {
                let mut data = [0u8; BLK_SECTOR_SIZE as usize];
                mem.read(addr, &mut data);
                if self.device.write_sector(request.lba + i, &data).is_err() {
                    return reply(RegStatus::Io, i * REG_SECTOR_BYTES);
                }
            }
        }
        reply(RegStatus::Ok, len)
    }
}

fn write_reply(
    request: &BlkWriteRequest,
    status: BlkStatus,
    bytes_accepted: u32,
    committed: bool,
    epoch: u64,
) -> BlkWriteReply {
    BlkWriteReply {
        request_id: request.request_id,
        status,
        bytes_accepted,
        sector_committed: u32::from(committed),
        lba: request.lba,
        epoch,
    }
}

fn decode_query_request(msg: &Message) -> Result<BlkBackendQueryRequest, i32> {
    BlkBackendQueryRequest::decode(msg.as_slice()).ok_or(BLK_BACKEND_STATUS_EINVAL)
}

fn decode_io_request(msg: &Message) -> Result<BlkBackendRequest, i32> {
    let req = BlkBackendRequest::decode(msg.as_slice()).ok_or(BLK_BACKEND_STATUS_EINVAL)?;
    if !req.is_valid_for_opcode(msg.opcode) {
        return Err(BLK_BACKEND_STATUS_EINVAL);
    }
    Ok(req)
}

fn build_resp(req_id: u32, status: i32, epoch: u64) -> BlkBackendResponse {
    BlkBackendResponse {
        req_id,
        status,
        actual_bytes: 0,
        backend_generation: epoch,
        logical_block_size: 512,
        physical_block_size: 512,
    }
}

fn reply_bytes(reply_cap: u64, opcode: u16, bytes: &[u8]) {
    if let Ok(message) = Message::with_header(0, opcode, 0, None, bytes) {
        // SAFETY: `reply_cap` is the one-shot reply capability of the request being answered.
        // VFS-RING1 recovery: settled — `WouldBlock` (the caller still blocking) is retried, so
        // only a final refusal reaches this arm.
        if let Err(e) = unsafe { yarm_user_rt::syscall::ipc_reply_settled(reply_cap, &message) } {
            // The caller is gone, or stopped waiting (its receive deadline settled the reply
            // record): the reply is refused; a dead caller's reply capability is freed by the
            // kernel on the refusal (VFS-SESSION1 F16).
            yarm_user_rt::user_log!(
                "VIRTIO_BLK_REPLY_REFUSED opcode={:#x} reply_cap={} err={:?}",
                opcode,
                reply_cap,
                e
            );
        }
    }
}

/// The caller of the request behind `reply_cap` (NR 21 op 0).
fn caller_of(reply_cap: u64) -> Option<Owner> {
    yarm_user_rt::syscall::ipc_caller_session(reply_cap)
        .ok()
        .map(|(tgid, incarnation, _)| Owner { tgid, incarnation })
}

#[cfg(feature = "storage-transport-witness")]
fn witness_delay(request: &RegIoRequest, phase: u32) {
    if request.flags & phase != 0 && request.delay_ms != 0 {
        yarm_user_rt::user_log!(
            "VIRTIO_BLK_WITNESS_DELAY request_id={} phase={} ms={}",
            request.request_id,
            if phase == REG_IO_F_WITNESS_DELAY_BEFORE {
                "before"
            } else {
                "after"
            },
            request.delay_ms
        );
        let _ = yarm_user_rt::syscall::nanosleep(
            &yarm_user_rt::syscall::Timespec::from_ns(u64::from(request.delay_ms) * 1_000_000),
            None,
        );
    }
}

#[cfg(not(feature = "storage-transport-witness"))]
fn witness_delay(_request: &RegIoRequest, _phase: u32) {}

pub fn run_with_backend<D: BlockDeviceOps>(device: D) {
    let ctx = yarm_user_rt::runtime::startup_context();
    let Some(recv_cap) = ctx.process_manager_service_recv_ep else {
        return;
    };
    let epoch = instance_epoch(recv_cap);
    let mut write_service = BlockWriteService::with_epoch(device, epoch);
    let mut staging = RegTable::<STAGING_REGISTRATIONS>::new(STAGING_WINDOW_BASE, epoch);
    let mut os = ctx
        .service_admin_recv_ep
        .map(|admin_recv| SyscallRegOs { admin_recv });
    yarm_user_rt::user_log!(
        "VIRTIO_BLK_SRV_READY sectors={} epoch={:#x} admin={}",
        SERVICE_SECTORS,
        epoch,
        os.is_some() as u8
    );
    loop {
        match unsafe { yarm_user_rt::syscall::ipc_recv_v2(recv_cap) } {
            Ok(Some(received)) => {
                let msg = received.message;
                let Some(reply_cap) = received.reply_cap else {
                    continue;
                };
                match msg.opcode {
                    BLK_OP_GET_INFO => {
                        yarm_user_rt::user_log!("VIRTIO_BLK_GET_INFO_REQUEST");
                        let reply = write_service.handle_get_info(msg.as_slice());
                        reply_bytes(reply_cap, BLK_OP_GET_INFO, &reply.encode());
                    }
                    BLK_OP_READ => {
                        let reply = match BlkReadRequest::decode(msg.as_slice()) {
                            Ok(request) => write_service.handle_read(&request),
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
                    BLK_OP_WRITE => {
                        yarm_user_rt::user_log!("VIRTIO_BLK_OP_WRITE_INLINE");
                        let reply = match BlkWriteRequest::decode(msg.as_slice()) {
                            Ok(request) => write_service.handle_write(&request),
                            Err(status) => BlkWriteReply {
                                request_id: 0,
                                status,
                                bytes_accepted: 0,
                                sector_committed: 0,
                                lba: 0,
                                epoch,
                            },
                        };
                        reply_bytes(reply_cap, BLK_OP_WRITE, &reply.encode());
                    }
                    BLK_OP_REG_BEGIN => {
                        let (request_id, result) = match RegBeginRequest::decode(msg.as_slice()) {
                            None => (0, Err(RegStatus::BadRequest)),
                            Some(req) => (
                                req.request_id,
                                match (caller_of(reply_cap), os.as_mut()) {
                                    (Some(owner), Some(os)) => {
                                        staging.sweep_dead(os);
                                        staging.begin(owner, req.direction, req.len)
                                    }
                                    (None, _) => Err(RegStatus::Auth),
                                    (_, None) => Err(RegStatus::Unavailable),
                                },
                            ),
                        };
                        let reply = RegBeginReply {
                            request_id,
                            status: result.err().unwrap_or(RegStatus::Ok) as u32,
                            ticket: result.unwrap_or(0),
                        };
                        reply_bytes(reply_cap, BLK_OP_REG_BEGIN, &reply.encode());
                    }
                    BLK_OP_REG_COMMIT => {
                        let mut reply = RegReply {
                            request_id: 0,
                            status: RegStatus::BadRequest as u32,
                            reg_id: 0,
                            generation: 0,
                            bytes: 0,
                            epoch,
                        };
                        if let Some(req) = RegCommitRequest::decode(msg.as_slice()) {
                            reply.request_id = req.request_id;
                            let result = match (caller_of(reply_cap), os.as_mut()) {
                                (Some(owner), Some(os)) => staging.commit(os, owner, req.ticket),
                                (None, _) => Err(RegStatus::Auth),
                                (_, None) => Err(RegStatus::Unavailable),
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
                        yarm_user_rt::user_log!(
                            "VIRTIO_BLK_STAGING_COMMIT status={} reg_id={} generation={}",
                            reply.status,
                            reply.reg_id,
                            reply.generation
                        );
                        reply_bytes(reply_cap, BLK_OP_REG_COMMIT, &reply.encode());
                    }
                    BLK_OP_REG_UNREGISTER => {
                        let mut reply = RegReply {
                            request_id: 0,
                            status: RegStatus::BadRequest as u32,
                            reg_id: 0,
                            generation: 0,
                            bytes: 0,
                            epoch,
                        };
                        if let Some(req) = RegUnregisterRequest::decode(msg.as_slice()) {
                            reply.request_id = req.request_id;
                            reply.reg_id = req.reg_id;
                            reply.generation = req.generation;
                            let result = match (caller_of(reply_cap), os.as_mut()) {
                                (Some(owner), Some(os)) => {
                                    staging.unregister(os, owner, req.reg_id, req.generation)
                                }
                                (None, _) => Err(RegStatus::Auth),
                                (_, None) => Err(RegStatus::Unavailable),
                            };
                            reply.status = result.err().unwrap_or(RegStatus::Ok) as u32;
                        }
                        reply_bytes(reply_cap, BLK_OP_REG_UNREGISTER, &reply.encode());
                    }
                    BLK_OP_READ_REG | BLK_OP_WRITE_REG => {
                        let read = msg.opcode == BLK_OP_READ_REG;
                        let reply = match RegIoRequest::decode(msg.as_slice()) {
                            None => RegReply {
                                request_id: 0,
                                status: RegStatus::BadRequest as u32,
                                reg_id: 0,
                                generation: 0,
                                bytes: 0,
                                epoch,
                            },
                            Some(req) => {
                                witness_delay(&req, REG_IO_F_WITNESS_DELAY_BEFORE);
                                let reply = match (caller_of(reply_cap), os.as_mut()) {
                                    (Some(owner), Some(os)) => write_service.handle_reg_io(
                                        &mut staging,
                                        os,
                                        &mut RawWindowMem,
                                        Some(owner),
                                        read,
                                        &req,
                                    ),
                                    _ => RegReply {
                                        request_id: req.request_id,
                                        status: RegStatus::Unavailable as u32,
                                        reg_id: req.reg_id,
                                        generation: req.generation,
                                        bytes: 0,
                                        epoch,
                                    },
                                };
                                witness_delay(&req, REG_IO_F_WITNESS_DELAY_AFTER);
                                reply
                            }
                        };
                        reply_bytes(reply_cap, msg.opcode, &reply.encode());
                    }
                    opcode => {
                        let (req_id, status) = match opcode {
                            BLK_BACKEND_OP_QUERY_STATE => match decode_query_request(&msg) {
                                Ok(req) => (req.req_id, BLK_BACKEND_STATUS_EAGAIN),
                                Err(error) => (0, error),
                            },
                            BLK_BACKEND_OP_READ | BLK_BACKEND_OP_WRITE | BLK_BACKEND_OP_FLUSH => {
                                match decode_io_request(&msg) {
                                    Ok(req) => (req.req_id, BLK_BACKEND_STATUS_ENOSYS),
                                    Err(error) => (0, error),
                                }
                            }
                            BLK_BACKEND_OP_GET_GEOM => match decode_query_request(&msg) {
                                Ok(req) => (req.req_id, BLK_BACKEND_STATUS_EAGAIN),
                                Err(error) => (0, error),
                            },
                            _ => (0, BLK_BACKEND_STATUS_EINVAL),
                        };
                        let response = build_resp(req_id, status, epoch);
                        reply_bytes(reply_cap, opcode, &response.encode());
                    }
                }
            }
            Ok(None) => {}
            Err(_) => {
                let _ = yarm_user_rt::syscall::yield_now();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yarm_ipc_abi::block_abi::{
        BLK_SECTOR_SIZE, BLK_WRITE_F_FIRST, BLK_WRITE_F_LAST, BLK_WRITE_MAX_CHUNK_BYTES,
    };

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct MockBlockDevice<const SECTORS: usize> {
        storage: [[u8; 512]; SECTORS],
        reads: usize,
        writes: usize,
    }

    impl<const SECTORS: usize> Default for MockBlockDevice<SECTORS> {
        fn default() -> Self {
            Self {
                storage: [[0; 512]; SECTORS],
                reads: 0,
                writes: 0,
            }
        }
    }

    impl<const SECTORS: usize> BlockDeviceOps for MockBlockDevice<SECTORS> {
        fn get_info(&self) -> BlockDeviceInfo {
            BlockDeviceInfo {
                logical_block_size: 512,
                total_blocks: SECTORS as u64,
                feature_flags: 0,
            }
        }

        fn read_sector(&mut self, lba: u64) -> Result<[u8; 512], ()> {
            let data = self.storage.get(lba as usize).copied().ok_or(())?;
            self.reads += 1;
            Ok(data)
        }

        fn write_sector(&mut self, lba: u64, data: &[u8; 512]) -> Result<u32, ()> {
            let slot = self.storage.get_mut(lba as usize).ok_or(())?;
            *slot = *data;
            self.writes += 1;
            Ok(512)
        }
    }

    fn write_sector<D: BlockDeviceOps>(
        service: &mut BlockWriteService<D>,
        request_id: u32,
        lba: u64,
        data: &[u8; 512],
    ) -> BlkWriteReply {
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
                device_id: 1,
                lba,
                sector_offset: offset as u32,
                data_len: len as u32,
                data: chunk,
            };
            final_reply = Some(service.handle_write(&request));
            offset += len;
        }
        final_reply.expect("write reply")
    }

    #[test]
    fn trait_backed_get_info_preserves_geometry_and_malformed_status() {
        let service = BlockWriteService::with_backend(MockBlockDevice::<4>::default());
        let valid = service.handle_get_info(
            &BlkGetInfoRequest {
                device_id: 1,
                request_id: 0,
                _reserved0: 0,
            }
            .encode(),
        );
        assert_eq!(valid.status, BlkStatus::Success);
        assert_eq!(valid.logical_block_size, 512);
        assert_eq!(valid.total_blocks, 4);
        assert_eq!(valid.feature_flags, 0);
        assert_eq!(
            service.handle_get_info(&[]).status,
            BlkStatus::InvalidRequest
        );
    }

    #[test]
    fn trait_backed_write_then_read_and_overwrite_are_exact() {
        let mut service = BlockWriteService::with_backend(MockBlockDevice::<4>::default());
        let first = [0x5a; 512];
        let second = core::array::from_fn(|index| index as u8);
        assert_eq!(
            write_sector(&mut service, 1, 2, &first).status,
            BlkStatus::Success
        );
        assert_eq!(service.read_sector(2), Ok(first));
        assert_eq!(
            write_sector(&mut service, 2, 2, &second).status,
            BlkStatus::Success
        );
        assert_eq!(service.read_sector(2), Ok(second));
        assert_eq!(service.backend().writes, 2);
        assert_eq!(service.backend().reads, 2);
    }

    #[test]
    fn trait_backed_out_of_range_write_is_rejected_without_mutation() {
        let mut service = BlockWriteService::with_backend(MockBlockDevice::<4>::default());
        let data = [0x11; 512];
        let reply = write_sector(&mut service, 9, 4, &data);
        assert_eq!(reply.status, BlkStatus::InvalidRequest);
        assert_eq!(service.backend().writes, 0);
    }

    // ── STORAGE-TRANSPORT1 ────────────────────────────────────────────────────────────────

    use crate::drivers::regio::tests::{A, FakeOs};
    use yarm_ipc_abi::block_abi::{BlkReadRequest, blk_read_chunks};
    use yarm_ipc_abi::regio_abi::{REG_DIR_BOTH, REG_DIR_READ_INTO, REG_IO_F_WITNESS_DELAY_AFTER};

    extern crate std;

    /// A registered buffer: the window addresses map onto a byte vector.
    struct FakeMem {
        base: usize,
        bytes: std::vec::Vec<u8>,
    }
    impl WindowMem for FakeMem {
        fn read(&mut self, addr: usize, out: &mut [u8]) {
            let o = addr - self.base;
            out.copy_from_slice(&self.bytes[o..o + out.len()]);
        }
        fn write(&mut self, addr: usize, data: &[u8]) {
            let o = addr - self.base;
            self.bytes[o..o + data.len()].copy_from_slice(data);
        }
    }

    fn device_with_pattern() -> BlockWriteService<MockBlockDevice<32>> {
        let mut dev = MockBlockDevice::<32>::default();
        for (lba, sector) in dev.storage.iter_mut().enumerate() {
            for (i, b) in sector.iter_mut().enumerate() {
                *b = (lba as u8).wrapping_mul(31) ^ (i as u8);
            }
        }
        BlockWriteService::with_epoch(dev, 0xE90C)
    }

    #[test]
    fn st1_inline_read_arm_returns_each_chunk_of_a_sector() {
        let mut service = device_with_pattern();
        let mut rebuilt = [0u8; 512];
        for (n, (off, len)) in blk_read_chunks().enumerate() {
            let req = BlkReadRequest {
                request_id: 100 + n as u32,
                sector_offset: off,
                device_id: 1,
                lba: 5,
                byte_len: len,
                _reserved0: 0,
            };
            let reply = service.handle_read(&req);
            assert_eq!(reply.status, BlkStatus::Success);
            assert_eq!(reply.request_id, req.request_id);
            assert_eq!(
                (reply.lba, reply.sector_offset, reply.bytes_read),
                (5, off, len)
            );
            rebuilt[off as usize..(off + len) as usize].copy_from_slice(reply.bytes());
        }
        assert_eq!(rebuilt, service.device.storage[5]);
        let beyond = BlkReadRequest {
            request_id: 1,
            sector_offset: 0,
            device_id: 1,
            lba: 32,
            byte_len: 8,
            _reserved0: 0,
        };
        assert_eq!(
            service.handle_read(&beyond).status,
            BlkStatus::InvalidRequest
        );
    }

    #[test]
    fn st1_replies_carry_the_request_id_and_the_instance_epoch() {
        let mut service = device_with_pattern();
        let info = service.handle_get_info(
            &BlkGetInfoRequest {
                device_id: 1,
                request_id: 9,
                _reserved0: 0,
            }
            .encode(),
        );
        assert_eq!(
            (info.request_id, info.epoch_lo, info.total_blocks),
            (9, 0xE90C, 32)
        );
        let reply = write_sector(&mut service, 3, 1, &[0x42; 512]);
        assert_eq!(reply.epoch, 0xE90C);
        assert_eq!(service.read_sector(1), Ok([0x42; 512]));
    }

    fn staging_registration(
        table: &mut RegTable<2>,
        os: &mut FakeOs,
        dir: u32,
        len: u64,
    ) -> (u32, u32) {
        let ticket = table.begin(A, dir, len).unwrap();
        os.queue_region(77, len, ticket);
        let (id, g, _) = table.commit(os, A, ticket).unwrap();
        (id, g)
    }

    fn io(reg: (u32, u32), sectors: u32, lba: u64, buf_offset: u64) -> RegIoRequest {
        RegIoRequest {
            request_id: 55,
            reg_id: reg.0,
            generation: reg.1,
            sectors,
            lba,
            buf_offset,
            device_id: 1,
            flags: 0,
            delay_ms: 0,
        }
    }

    #[test]
    fn st1_registered_read_and_write_move_whole_sectors_at_an_offset() {
        let mut service = device_with_pattern();
        let mut table = RegTable::<2>::new(STAGING_WINDOW_BASE, 0xE90C);
        let mut os = FakeOs::default();
        let reg = staging_registration(&mut table, &mut os, REG_DIR_BOTH, 8192);
        let mut mem = FakeMem {
            base: STAGING_WINDOW_BASE,
            bytes: std::vec![0xEE; 8192],
        };
        // 8 sectors from LBA 20 into the buffer at offset 512: guards on both sides untouched.
        let r = service.handle_reg_io(
            &mut table,
            &mut os,
            &mut mem,
            Some(A),
            true,
            &io(reg, 8, 20, 512),
        );
        assert_eq!(
            (r.status, r.bytes, r.epoch),
            (RegStatus::Ok as u32, 4096, 0xE90C)
        );
        assert!(mem.bytes[..512].iter().all(|&b| b == 0xEE));
        for i in 0..8 {
            let o = 512 + i * 512;
            assert_eq!(&mem.bytes[o..o + 512], &service.device.storage[20 + i][..]);
        }
        assert!(mem.bytes[512 + 4096..].iter().all(|&b| b == 0xEE));
        // A write of 3 sectors from offset 1024 lands on the device and nowhere else.
        for (i, b) in mem.bytes[1024..1024 + 1536].iter_mut().enumerate() {
            *b = (i % 253) as u8;
        }
        let before = service.device.storage;
        let w = service.handle_reg_io(
            &mut table,
            &mut os,
            &mut mem,
            Some(A),
            false,
            &io(reg, 3, 7, 1024),
        );
        assert_eq!((w.status, w.bytes), (RegStatus::Ok as u32, 1536));
        for lba in 0..32 {
            if (7..10).contains(&lba) {
                let o = 1024 + (lba - 7) * 512;
                assert_eq!(&service.device.storage[lba][..], &mem.bytes[o..o + 512]);
            } else {
                assert_eq!(service.device.storage[lba], before[lba]);
            }
        }
    }

    #[test]
    fn st1_registered_io_refusals_change_nothing() {
        let mut service = device_with_pattern();
        let mut table = RegTable::<2>::new(STAGING_WINDOW_BASE, 0xE90C);
        let mut os = FakeOs::default();
        let reg = staging_registration(&mut table, &mut os, REG_DIR_READ_INTO, 4096);
        let mut mem = FakeMem {
            base: STAGING_WINDOW_BASE,
            bytes: std::vec![0xEE; 4096],
        };
        let before = service.device.storage;
        let cases = [
            (false, io(reg, 1, 0, 0), RegStatus::WrongDirection),
            (true, io(reg, 9, 0, 0), RegStatus::OutOfRange),
            (true, io(reg, 0, 0, 0), RegStatus::OutOfRange),
            (true, io(reg, 2, 31, 0), RegStatus::OutOfRange),
            (true, io(reg, 8, 0, 512), RegStatus::OutOfRange),
            (true, io((reg.0, reg.1 + 1), 1, 0, 0), RegStatus::Stale),
            (true, io((2, reg.1), 1, 0, 0), RegStatus::Stale),
            (
                true,
                io((9, reg.1), 1, 0, 0),
                RegStatus::UnknownRegistration,
            ),
        ];
        for (read, req, want) in cases {
            let r = service.handle_reg_io(&mut table, &mut os, &mut mem, Some(A), read, &req);
            assert_eq!(r.status, want as u32, "{req:?}");
            assert_eq!(r.bytes, 0);
        }
        // A different owner.
        let other = Owner {
            tgid: 99,
            incarnation: 1,
        };
        let r = service.handle_reg_io(
            &mut table,
            &mut os,
            &mut mem,
            Some(other),
            true,
            &io(reg, 1, 0, 0),
        );
        assert_eq!(r.status, RegStatus::Auth as u32);
        // Witness flags: refused unless the witness build accepts them; unknown bits always.
        let mut flagged = io(reg, 1, 0, 0);
        flagged.flags = REG_IO_F_WITNESS_DELAY_AFTER;
        let r = service.handle_reg_io(&mut table, &mut os, &mut mem, Some(A), true, &flagged);
        let want = if witness_flags_allowed() {
            RegStatus::Ok
        } else {
            RegStatus::BadRequest
        };
        assert_eq!(r.status, want as u32);
        flagged.flags = 1 << 7;
        let r = service.handle_reg_io(&mut table, &mut os, &mut mem, Some(A), true, &flagged);
        assert_eq!(r.status, RegStatus::BadRequest as u32);
        // blkcache's stamp bit is refused here in every build.
        flagged.flags = yarm_ipc_abi::regio_abi::REG_IO_F_WITNESS_STAMP_FORWARDED;
        let r = service.handle_reg_io(&mut table, &mut os, &mut mem, Some(A), true, &flagged);
        assert_eq!(r.status, RegStatus::BadRequest as u32);
        assert_eq!(service.device.storage, before);
    }

    #[test]
    fn st1_a_revoked_staging_buffer_is_never_touched() {
        let mut service = device_with_pattern();
        let mut table = RegTable::<2>::new(STAGING_WINDOW_BASE, 0xE90C);
        let mut os = FakeOs::default();
        let reg = staging_registration(&mut table, &mut os, REG_DIR_BOTH, 4096);
        os.live_caps.clear(); // blkcache released (revoked) its staging object
        struct Untouchable;
        impl WindowMem for Untouchable {
            fn read(&mut self, _: usize, _: &mut [u8]) {
                panic!("read of a revoked buffer");
            }
            fn write(&mut self, _: usize, _: &[u8]) {
                panic!("write of a revoked buffer");
            }
        }
        let r = service.handle_reg_io(
            &mut table,
            &mut os,
            &mut Untouchable,
            Some(A),
            true,
            &io(reg, 1, 0, 0),
        );
        assert_eq!(r.status, RegStatus::Stale as u32);
    }

    #[test]
    fn generic_service_has_no_concrete_virtio_queue_or_device_dependency() {
        let source = include_str!("service.rs");
        for forbidden in [
            ["VirtioBlk", "MemoryDevice"].concat(),
            ["Virtq", "Chain"].concat(),
            ["build_", "write_chain"].concat(),
        ] {
            assert!(
                !source.contains(&forbidden),
                "generic service contains {forbidden}"
            );
        }
        assert!(source.contains("BlockDeviceOps"));
        assert!(source.contains("VIRTIO_BLK_SRV_READY"));
        assert!(source.contains("VIRTIO_BLK_GET_INFO_REQUEST"));
    }
}
