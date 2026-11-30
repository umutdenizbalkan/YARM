// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

use core::mem::{align_of, size_of};

/// Must remain in sync with `yarm_kernel::ipc::Message::MAX_PAYLOAD`.
pub const IPC_INLINE_PAYLOAD_MAX_BYTES: usize = 128;
/// STORAGE-TRANSPORT1 (F10): what an NR 6 request can carry. NR 6 frames the request as a 2-byte
/// opcode followed by the payload, and the whole frame is bounded by `MAX_PAYLOAD`, so a request
/// payload is at most 126 bytes. Every block REQUEST is sized against this, not against 128.
pub const BLK_IPC_CALL_PAYLOAD_MAX_BYTES: usize = IPC_INLINE_PAYLOAD_MAX_BYTES - 2;
/// What an NR 7 reply can carry: the raw payload, no opcode prefix.
pub const BLK_IPC_REPLY_PAYLOAD_MAX_BYTES: usize = IPC_INLINE_PAYLOAD_MAX_BYTES;
pub const BLK_SECTOR_SIZE: u32 = 512;

pub const BLK_OP_GET_INFO: u16 = 0x0201;
pub const BLK_OP_READ: u16 = 0x0202;
pub const BLK_OP_WRITE: u16 = 0x0203;
/// STORAGE-TRANSPORT1 — registered staging I/O at the block service (`regio_abi` records).
pub const BLK_OP_REG_BEGIN: u16 = 0x0210;
pub const BLK_OP_REG_COMMIT: u16 = 0x0211;
pub const BLK_OP_REG_UNREGISTER: u16 = 0x0212;
pub const BLK_OP_READ_REG: u16 = 0x0213;
pub const BLK_OP_WRITE_REG: u16 = 0x0214;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[repr(u32)]
pub enum BlkStatus {
    Success = 0,
    InvalidAlignment = 1,
    OversizedRequest = 2,
    DeviceUnavailable = 3,
    NotReady = 4,
    IOError = 5,
    InvalidRequest = 6,
}

/// STORAGE-TRANSPORT1 (F09): an inline read moves a byte range INSIDE one sector; the reply is a
/// 24-byte header and at most this many data bytes (24 + 104 = the 128-byte reply bound). A whole
/// sector is five reads (4 × 104 + 96). It used to be 120 data bytes of a whole-sector-multiple
/// request, a combination with no valid size.
pub const BLK_READ_REPLY_HEADER_BYTES: usize = 24;
pub const BLK_IPC_MAX_DATA_BYTES: usize =
    BLK_IPC_REPLY_PAYLOAD_MAX_BYTES - BLK_READ_REPLY_HEADER_BYTES;

/// GET_INFO request. STORAGE-TRANSPORT1 (F11): it carries a request id, echoed in the reply, so a
/// caller can tell its own reply from a late one. The 8-byte form (no id, read as id 0) is still
/// accepted.
#[repr(C, align(8))]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct BlkGetInfoRequest {
    pub device_id: u64,
    pub request_id: u32,
    pub _reserved0: u32,
}
impl BlkGetInfoRequest {
    pub const ENCODED_LEN: usize = 16;
    pub const LEGACY_ENCODED_LEN: usize = 8;
    pub fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut out = [0u8; Self::ENCODED_LEN];
        out[0..8].copy_from_slice(&self.device_id.to_le_bytes());
        out[8..12].copy_from_slice(&self.request_id.to_le_bytes());
        out[12..16].copy_from_slice(&self._reserved0.to_le_bytes());
        out
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        match b.len() {
            Self::LEGACY_ENCODED_LEN => Some(Self {
                device_id: u64::from_le_bytes(b.try_into().ok()?),
                request_id: 0,
                _reserved0: 0,
            }),
            Self::ENCODED_LEN => Some(Self {
                device_id: u64::from_le_bytes(b[0..8].try_into().ok()?),
                request_id: u32::from_le_bytes(b[8..12].try_into().ok()?),
                _reserved0: u32::from_le_bytes(b[12..16].try_into().ok()?),
            }),
            _ => None,
        }
    }
}

#[repr(C, align(8))]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct BlkGetInfoReply {
    pub status: BlkStatus,
    /// The request's id (STORAGE-TRANSPORT1; formerly reserved, zero).
    pub request_id: u32,
    pub logical_block_size: u32,
    /// The low 32 bits of the replying service instance's epoch (formerly reserved, zero).
    pub epoch_lo: u32,
    pub total_blocks: u64,
    pub feature_flags: u64,
}
impl BlkGetInfoReply {
    pub const ENCODED_LEN: usize = 32;
    pub fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut out = [0u8; Self::ENCODED_LEN];
        out[0..4].copy_from_slice(&(self.status as u32).to_le_bytes());
        out[4..8].copy_from_slice(&self.request_id.to_le_bytes());
        out[8..12].copy_from_slice(&self.logical_block_size.to_le_bytes());
        out[12..16].copy_from_slice(&self.epoch_lo.to_le_bytes());
        out[16..24].copy_from_slice(&self.total_blocks.to_le_bytes());
        out[24..32].copy_from_slice(&self.feature_flags.to_le_bytes());
        out
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != Self::ENCODED_LEN {
            return None;
        }
        let status = decode_status(u32::from_le_bytes(b[0..4].try_into().ok()?))?;
        Some(Self {
            status,
            request_id: u32::from_le_bytes(b[4..8].try_into().ok()?),
            logical_block_size: u32::from_le_bytes(b[8..12].try_into().ok()?),
            epoch_lo: u32::from_le_bytes(b[12..16].try_into().ok()?),
            total_blocks: u64::from_le_bytes(b[16..24].try_into().ok()?),
            feature_flags: u64::from_le_bytes(b[24..32].try_into().ok()?),
        })
    }
}

/// Inline write chunks reserve 32 bytes for metadata and use the rest of the NR 6 request payload
/// for data. A complete logical-sector transaction is therefore split into ordered chunks.
/// STORAGE-TRANSPORT1 (F10): sized against the 126-byte NR 6 request payload (94 data bytes, six
/// chunks a sector). It was sized against 128, so a full chunk made a 130-byte frame that NR 6
/// refuses.
pub const BLK_WRITE_HEADER_BYTES: usize = 32;
pub const BLK_WRITE_MAX_CHUNK_BYTES: usize =
    BLK_IPC_CALL_PAYLOAD_MAX_BYTES - BLK_WRITE_HEADER_BYTES;
pub const BLK_WRITE_F_FIRST: u32 = 1 << 0;
pub const BLK_WRITE_F_LAST: u32 = 1 << 1;
pub const BLK_WRITE_F_KNOWN: u32 = BLK_WRITE_F_FIRST | BLK_WRITE_F_LAST;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct BlkWriteRequest {
    pub request_id: u32,
    pub flags: u32,
    pub device_id: u64,
    pub lba: u64,
    pub sector_offset: u32,
    pub data_len: u32,
    pub data: [u8; BLK_WRITE_MAX_CHUNK_BYTES],
}

impl BlkWriteRequest {
    pub const ENCODED_LEN: usize = BLK_IPC_CALL_PAYLOAD_MAX_BYTES;

    pub fn validate(&self) -> Result<(), BlkStatus> {
        if self.request_id == 0 || self.flags & !BLK_WRITE_F_KNOWN != 0 {
            return Err(BlkStatus::InvalidRequest);
        }
        let data_len = self.data_len as usize;
        if data_len == 0 || data_len > BLK_WRITE_MAX_CHUNK_BYTES {
            return Err(BlkStatus::OversizedRequest);
        }
        let end = self
            .sector_offset
            .checked_add(self.data_len)
            .ok_or(BlkStatus::InvalidRequest)?;
        if end > BLK_SECTOR_SIZE {
            return Err(BlkStatus::InvalidAlignment);
        }
        if self.flags & BLK_WRITE_F_FIRST != 0 && self.sector_offset != 0 {
            return Err(BlkStatus::InvalidRequest);
        }
        if self.flags & BLK_WRITE_F_LAST != 0 && end != BLK_SECTOR_SIZE {
            return Err(BlkStatus::InvalidRequest);
        }
        self.lba.checked_add(1).ok_or(BlkStatus::InvalidRequest)?;
        Ok(())
    }

    pub fn encode(self) -> Result<[u8; Self::ENCODED_LEN], BlkStatus> {
        self.validate()?;
        let mut out = [0u8; Self::ENCODED_LEN];
        out[0..4].copy_from_slice(&self.request_id.to_le_bytes());
        out[4..8].copy_from_slice(&self.flags.to_le_bytes());
        out[8..16].copy_from_slice(&self.device_id.to_le_bytes());
        out[16..24].copy_from_slice(&self.lba.to_le_bytes());
        out[24..28].copy_from_slice(&self.sector_offset.to_le_bytes());
        out[28..32].copy_from_slice(&self.data_len.to_le_bytes());
        out[32..].copy_from_slice(&self.data);
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, BlkStatus> {
        if bytes.len() != Self::ENCODED_LEN {
            return Err(BlkStatus::InvalidRequest);
        }
        let mut data = [0u8; BLK_WRITE_MAX_CHUNK_BYTES];
        data.copy_from_slice(&bytes[32..]);
        let request = Self {
            request_id: u32::from_le_bytes(
                bytes[0..4]
                    .try_into()
                    .map_err(|_| BlkStatus::InvalidRequest)?,
            ),
            flags: u32::from_le_bytes(
                bytes[4..8]
                    .try_into()
                    .map_err(|_| BlkStatus::InvalidRequest)?,
            ),
            device_id: u64::from_le_bytes(
                bytes[8..16]
                    .try_into()
                    .map_err(|_| BlkStatus::InvalidRequest)?,
            ),
            lba: u64::from_le_bytes(
                bytes[16..24]
                    .try_into()
                    .map_err(|_| BlkStatus::InvalidRequest)?,
            ),
            sector_offset: u32::from_le_bytes(
                bytes[24..28]
                    .try_into()
                    .map_err(|_| BlkStatus::InvalidRequest)?,
            ),
            data_len: u32::from_le_bytes(
                bytes[28..32]
                    .try_into()
                    .map_err(|_| BlkStatus::InvalidRequest)?,
            ),
            data,
        };
        request.validate()?;
        Ok(request)
    }

    pub fn chunk(&self) -> &[u8] {
        &self.data[..self.data_len as usize]
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct BlkAssembledSector {
    pub request_id: u32,
    pub device_id: u64,
    pub lba: u64,
    pub data: [u8; BLK_SECTOR_SIZE as usize],
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct BlkSectorWriteAssembler {
    active: bool,
    request_id: u32,
    device_id: u64,
    lba: u64,
    next_offset: u32,
    data: [u8; BLK_SECTOR_SIZE as usize],
}

impl Default for BlkSectorWriteAssembler {
    fn default() -> Self {
        Self::new()
    }
}

impl BlkSectorWriteAssembler {
    pub const fn new() -> Self {
        Self {
            active: false,
            request_id: 0,
            device_id: 0,
            lba: 0,
            next_offset: 0,
            data: [0; BLK_SECTOR_SIZE as usize],
        }
    }

    pub fn reset(&mut self) {
        self.active = false;
        self.request_id = 0;
        self.device_id = 0;
        self.lba = 0;
        self.next_offset = 0;
        self.data.fill(0);
    }

    pub fn accept(
        &mut self,
        request: &BlkWriteRequest,
    ) -> Result<Option<BlkAssembledSector>, BlkStatus> {
        if let Err(status) = request.validate() {
            self.reset();
            return Err(status);
        }
        let first = request.flags & BLK_WRITE_F_FIRST != 0;
        let last = request.flags & BLK_WRITE_F_LAST != 0;
        if first {
            self.reset();
            self.active = true;
            self.request_id = request.request_id;
            self.device_id = request.device_id;
            self.lba = request.lba;
        } else if !self.active
            || self.request_id != request.request_id
            || self.device_id != request.device_id
            || self.lba != request.lba
        {
            self.reset();
            return Err(BlkStatus::InvalidRequest);
        }
        if request.sector_offset != self.next_offset {
            self.reset();
            return Err(BlkStatus::InvalidAlignment);
        }
        let end = request.sector_offset + request.data_len;
        if !last && end == BLK_SECTOR_SIZE {
            self.reset();
            return Err(BlkStatus::InvalidRequest);
        }
        self.data[request.sector_offset as usize..end as usize].copy_from_slice(request.chunk());
        self.next_offset = end;
        if !last {
            return Ok(None);
        }
        let completed = BlkAssembledSector {
            request_id: self.request_id,
            device_id: self.device_id,
            lba: self.lba,
            data: self.data,
        };
        self.reset();
        Ok(Some(completed))
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct BlkWriteReply {
    pub request_id: u32,
    pub status: BlkStatus,
    pub bytes_accepted: u32,
    pub sector_committed: u32,
    pub lba: u64,
    /// The replying service instance's epoch (STORAGE-TRANSPORT1): a reply from a replaced
    /// instance never matches the current one's.
    pub epoch: u64,
}

impl BlkWriteReply {
    pub const ENCODED_LEN: usize = 32;

    pub fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut out = [0u8; Self::ENCODED_LEN];
        out[0..4].copy_from_slice(&self.request_id.to_le_bytes());
        out[4..8].copy_from_slice(&(self.status as u32).to_le_bytes());
        out[8..12].copy_from_slice(&self.bytes_accepted.to_le_bytes());
        out[12..16].copy_from_slice(&self.sector_committed.to_le_bytes());
        out[16..24].copy_from_slice(&self.lba.to_le_bytes());
        out[24..32].copy_from_slice(&self.epoch.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::ENCODED_LEN {
            return None;
        }
        let status = decode_status(u32::from_le_bytes(bytes[4..8].try_into().ok()?))?;
        let sector_committed = u32::from_le_bytes(bytes[12..16].try_into().ok()?);
        if sector_committed > 1 {
            return None;
        }
        Some(Self {
            request_id: u32::from_le_bytes(bytes[0..4].try_into().ok()?),
            status,
            bytes_accepted: u32::from_le_bytes(bytes[8..12].try_into().ok()?),
            sector_committed,
            lba: u64::from_le_bytes(bytes[16..24].try_into().ok()?),
            epoch: u64::from_le_bytes(bytes[24..32].try_into().ok()?),
        })
    }
}

pub fn decode_status(value: u32) -> Option<BlkStatus> {
    Some(match value {
        0 => BlkStatus::Success,
        1 => BlkStatus::InvalidAlignment,
        2 => BlkStatus::OversizedRequest,
        3 => BlkStatus::DeviceUnavailable,
        4 => BlkStatus::NotReady,
        5 => BlkStatus::IOError,
        6 => BlkStatus::InvalidRequest,
        _ => return None,
    })
}

/// STORAGE-TRANSPORT1 (F09) — an inline read of `byte_len` bytes at `sector_offset` inside sector
/// `lba`, answered by one [`BlkReadReply`]. Callers read a sector as a run of these (see
/// [`blk_read_chunks`]); the registered path moves whole sectors without them.
#[repr(C, align(8))]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct BlkReadRequest {
    pub request_id: u32,
    pub sector_offset: u32,
    pub device_id: u64,
    pub lba: u64,
    pub byte_len: u32,
    pub _reserved0: u32,
}

impl BlkReadRequest {
    pub const ENCODED_LEN: usize = 32;

    pub fn validate(&self) -> Result<(), BlkStatus> {
        if self.request_id == 0 || self.byte_len == 0 || self._reserved0 != 0 {
            return Err(BlkStatus::InvalidRequest);
        }
        if self.byte_len as usize > BLK_IPC_MAX_DATA_BYTES {
            return Err(BlkStatus::OversizedRequest);
        }
        let end = self
            .sector_offset
            .checked_add(self.byte_len)
            .ok_or(BlkStatus::InvalidRequest)?;
        if end > BLK_SECTOR_SIZE {
            return Err(BlkStatus::InvalidAlignment);
        }
        if self.lba.checked_add(1).is_none() {
            return Err(BlkStatus::InvalidRequest);
        }
        Ok(())
    }

    pub fn encode(self) -> Result<[u8; Self::ENCODED_LEN], BlkStatus> {
        self.validate()?;
        let mut out = [0u8; Self::ENCODED_LEN];
        out[0..4].copy_from_slice(&self.request_id.to_le_bytes());
        out[4..8].copy_from_slice(&self.sector_offset.to_le_bytes());
        out[8..16].copy_from_slice(&self.device_id.to_le_bytes());
        out[16..24].copy_from_slice(&self.lba.to_le_bytes());
        out[24..28].copy_from_slice(&self.byte_len.to_le_bytes());
        out[28..32].copy_from_slice(&self._reserved0.to_le_bytes());
        Ok(out)
    }

    pub fn decode(b: &[u8]) -> Result<Self, BlkStatus> {
        if b.len() != Self::ENCODED_LEN {
            return Err(BlkStatus::InvalidRequest);
        }
        let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let u64_at = |i: usize| {
            let mut w = [0u8; 8];
            w.copy_from_slice(&b[i..i + 8]);
            u64::from_le_bytes(w)
        };
        let request = Self {
            request_id: u32_at(0),
            sector_offset: u32_at(4),
            device_id: u64_at(8),
            lba: u64_at(16),
            byte_len: u32_at(24),
            _reserved0: u32_at(28),
        };
        request.validate()?;
        Ok(request)
    }
}

/// The reply to one [`BlkReadRequest`]: a 24-byte header, then `bytes_read` data bytes.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct BlkReadReply {
    pub request_id: u32,
    pub status: BlkStatus,
    pub lba: u64,
    pub sector_offset: u32,
    pub bytes_read: u32,
    pub data: [u8; BLK_IPC_MAX_DATA_BYTES],
}

impl BlkReadReply {
    /// A data-less reply (any failure).
    pub fn status_only(request: &BlkReadRequest, status: BlkStatus) -> Self {
        Self {
            request_id: request.request_id,
            status,
            lba: request.lba,
            sector_offset: request.sector_offset,
            bytes_read: 0,
            data: [0; BLK_IPC_MAX_DATA_BYTES],
        }
    }

    /// Encode into a reply buffer; returns the buffer and the number of bytes to send.
    pub fn encode(&self) -> ([u8; BLK_IPC_REPLY_PAYLOAD_MAX_BYTES], usize) {
        let mut out = [0u8; BLK_IPC_REPLY_PAYLOAD_MAX_BYTES];
        let n = core::cmp::min(self.bytes_read as usize, BLK_IPC_MAX_DATA_BYTES);
        out[0..4].copy_from_slice(&self.request_id.to_le_bytes());
        out[4..8].copy_from_slice(&(self.status as u32).to_le_bytes());
        out[8..16].copy_from_slice(&self.lba.to_le_bytes());
        out[16..20].copy_from_slice(&self.sector_offset.to_le_bytes());
        out[20..24].copy_from_slice(&(n as u32).to_le_bytes());
        out[24..24 + n].copy_from_slice(&self.data[..n]);
        (out, BLK_READ_REPLY_HEADER_BYTES + n)
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < BLK_READ_REPLY_HEADER_BYTES || b.len() > BLK_IPC_REPLY_PAYLOAD_MAX_BYTES {
            return None;
        }
        let status = decode_status(u32::from_le_bytes(b[4..8].try_into().ok()?))?;
        let bytes_read = u32::from_le_bytes(b[20..24].try_into().ok()?);
        if b.len() != BLK_READ_REPLY_HEADER_BYTES + bytes_read as usize {
            return None;
        }
        let mut data = [0u8; BLK_IPC_MAX_DATA_BYTES];
        data[..bytes_read as usize].copy_from_slice(&b[BLK_READ_REPLY_HEADER_BYTES..]);
        Some(Self {
            request_id: u32::from_le_bytes(b[0..4].try_into().ok()?),
            status,
            lba: u64::from_le_bytes(b[8..16].try_into().ok()?),
            sector_offset: u32::from_le_bytes(b[16..20].try_into().ok()?),
            bytes_read,
            data,
        })
    }

    pub fn bytes(&self) -> &[u8] {
        &self.data[..core::cmp::min(self.bytes_read as usize, BLK_IPC_MAX_DATA_BYTES)]
    }
}

/// The `(sector_offset, byte_len)` runs that read one whole sector inline.
pub fn blk_read_chunks() -> impl Iterator<Item = (u32, u32)> {
    (0..BLK_SECTOR_SIZE)
        .step_by(BLK_IPC_MAX_DATA_BYTES)
        .map(|off| {
            (
                off,
                core::cmp::min(BLK_IPC_MAX_DATA_BYTES as u32, BLK_SECTOR_SIZE - off),
            )
        })
}

const _: () = assert!(size_of::<BlkStatus>() == 4);
const _: () = assert!(align_of::<BlkGetInfoRequest>() >= 8);
const _: () = assert!(align_of::<BlkGetInfoReply>() >= 8);
const _: () = assert!(align_of::<BlkReadRequest>() >= 8);
const _: () = assert!(size_of::<BlkGetInfoRequest>() <= IPC_INLINE_PAYLOAD_MAX_BYTES);
const _: () = assert!(size_of::<BlkGetInfoReply>() <= IPC_INLINE_PAYLOAD_MAX_BYTES);
const _: () = assert!(size_of::<BlkReadRequest>() <= IPC_INLINE_PAYLOAD_MAX_BYTES);
const _: () = assert!(
    BLK_READ_REPLY_HEADER_BYTES + BLK_IPC_MAX_DATA_BYTES <= BLK_IPC_REPLY_PAYLOAD_MAX_BYTES
);

// Requests are bounded by the NR 6 request payload (126), replies by the NR 7 payload (128).
const _: () = assert!(BlkGetInfoRequest::ENCODED_LEN <= BLK_IPC_CALL_PAYLOAD_MAX_BYTES);
const _: () = assert!(BlkReadRequest::ENCODED_LEN <= BLK_IPC_CALL_PAYLOAD_MAX_BYTES);
const _: () = assert!(BlkWriteRequest::ENCODED_LEN <= BLK_IPC_CALL_PAYLOAD_MAX_BYTES);
const _: () = assert!(BlkWriteReply::ENCODED_LEN <= BLK_IPC_REPLY_PAYLOAD_MAX_BYTES);

#[cfg(test)]
mod tests {
    use super::*;

    fn read_req(sector_offset: u32, byte_len: u32) -> BlkReadRequest {
        BlkReadRequest {
            request_id: 5,
            sector_offset,
            device_id: 1,
            lba: 3,
            byte_len,
            _reserved0: 0,
        }
    }

    #[test]
    fn block_struct_sizes_fit_inline_payload_limit() {
        assert_eq!(IPC_INLINE_PAYLOAD_MAX_BYTES, 128);
        assert_eq!(BLK_IPC_CALL_PAYLOAD_MAX_BYTES, 126);
        assert!(BlkGetInfoRequest::ENCODED_LEN <= BLK_IPC_CALL_PAYLOAD_MAX_BYTES);
        assert!(BlkGetInfoReply::ENCODED_LEN <= BLK_IPC_REPLY_PAYLOAD_MAX_BYTES);
        assert!(BlkReadRequest::ENCODED_LEN <= BLK_IPC_CALL_PAYLOAD_MAX_BYTES);
        assert_eq!(
            BLK_READ_REPLY_HEADER_BYTES + BLK_IPC_MAX_DATA_BYTES,
            BLK_IPC_REPLY_PAYLOAD_MAX_BYTES
        );
    }

    #[test]
    fn block_struct_alignments_are_8_byte_stable() {
        assert!(align_of::<BlkGetInfoRequest>() >= 8);
        assert!(align_of::<BlkGetInfoReply>() >= 8);
        assert!(align_of::<BlkReadRequest>() >= 8);
    }

    #[test]
    fn block_status_values_are_stable() {
        assert_eq!(BlkStatus::Success as u32, 0);
        assert_eq!(BlkStatus::InvalidAlignment as u32, 1);
        assert_eq!(BlkStatus::OversizedRequest as u32, 2);
        assert_eq!(BlkStatus::DeviceUnavailable as u32, 3);
        assert_eq!(BlkStatus::NotReady as u32, 4);
        assert_eq!(BlkStatus::IOError as u32, 5);
        assert_eq!(BlkStatus::InvalidRequest as u32, 6);
    }

    /// F09: at bae150be no inline read size was valid (a nonzero multiple of 512 bytes that fits
    /// in 120). Now every run of the sector is valid and the whole sector is covered exactly.
    #[test]
    fn f09_every_inline_read_chunk_of_a_sector_is_valid_and_covers_it() {
        let mut covered = 0u32;
        let mut runs = 0;
        for (off, len) in blk_read_chunks() {
            assert_eq!(off, covered);
            assert_eq!(read_req(off, len).validate(), Ok(()));
            covered += len;
            runs += 1;
        }
        assert_eq!(covered, BLK_SECTOR_SIZE);
        assert_eq!(runs, 5);
        assert_eq!(BLK_IPC_MAX_DATA_BYTES, 104);
    }

    #[test]
    fn block_read_request_refusals() {
        assert_eq!(read_req(0, 0).validate(), Err(BlkStatus::InvalidRequest));
        assert_eq!(
            read_req(0, BLK_IPC_MAX_DATA_BYTES as u32 + 1).validate(),
            Err(BlkStatus::OversizedRequest)
        );
        assert_eq!(
            read_req(500, 20).validate(),
            Err(BlkStatus::InvalidAlignment)
        );
        assert_eq!(
            BlkReadRequest {
                request_id: 0,
                ..read_req(0, 8)
            }
            .validate(),
            Err(BlkStatus::InvalidRequest)
        );
        assert_eq!(
            BlkReadRequest {
                lba: u64::MAX,
                ..read_req(0, 8)
            }
            .validate(),
            Err(BlkStatus::InvalidRequest)
        );
        assert_eq!(
            BlkReadRequest::decode(&[0u8; BlkReadRequest::ENCODED_LEN - 1]),
            Err(BlkStatus::InvalidRequest)
        );
    }

    #[test]
    fn block_read_request_and_reply_roundtrip() {
        let request = read_req(104, 104);
        assert_eq!(
            BlkReadRequest::decode(&request.encode().unwrap()),
            Ok(request)
        );
        let mut reply = BlkReadReply::status_only(&request, BlkStatus::Success);
        reply.bytes_read = 104;
        for (i, b) in reply.data.iter_mut().enumerate() {
            *b = i as u8 ^ 0x5a;
        }
        let (bytes, len) = reply.encode();
        assert_eq!(len, BLK_IPC_REPLY_PAYLOAD_MAX_BYTES);
        assert_eq!(BlkReadReply::decode(&bytes[..len]), Some(reply));
        // A truncated or padded reply is refused.
        assert_eq!(BlkReadReply::decode(&bytes[..len - 1]), None);
        let short = BlkReadReply::status_only(&request, BlkStatus::IOError);
        let (bytes, len) = short.encode();
        assert_eq!(len, BLK_READ_REPLY_HEADER_BYTES);
        assert_eq!(BlkReadReply::decode(&bytes[..len]), Some(short));
    }

    #[test]
    fn get_info_carries_and_echoes_a_request_id_and_accepts_the_legacy_form() {
        let req = BlkGetInfoRequest {
            device_id: 1,
            request_id: 77,
            _reserved0: 0,
        };
        assert_eq!(BlkGetInfoRequest::decode(&req.encode()), Some(req));
        assert_eq!(
            BlkGetInfoRequest::decode(&9u64.to_le_bytes()),
            Some(BlkGetInfoRequest {
                device_id: 9,
                request_id: 0,
                _reserved0: 0
            })
        );
        assert_eq!(BlkGetInfoRequest::decode(&[0u8; 12]), None);
        let reply = BlkGetInfoReply {
            status: BlkStatus::Success,
            request_id: 77,
            logical_block_size: 512,
            epoch_lo: 0xdead,
            total_blocks: 32,
            feature_flags: 0,
        };
        assert_eq!(BlkGetInfoReply::decode(&reply.encode()), Some(reply));
    }

    fn write_chunk(offset: u32, len: u32, flags: u32) -> BlkWriteRequest {
        let mut data = [0u8; BLK_WRITE_MAX_CHUNK_BYTES];
        for (index, byte) in data[..len as usize].iter_mut().enumerate() {
            *byte = (offset as usize + index) as u8;
        }
        BlkWriteRequest {
            request_id: 7,
            flags,
            device_id: 3,
            lba: 9,
            sector_offset: offset,
            data_len: len,
            data,
        }
    }

    #[test]
    fn block_write_request_and_reply_roundtrip() {
        let request = write_chunk(0, BLK_WRITE_MAX_CHUNK_BYTES as u32, BLK_WRITE_F_FIRST);
        let encoded = request.encode().expect("encode write chunk");
        assert_eq!(BlkWriteRequest::decode(&encoded), Ok(request));
        let reply = BlkWriteReply {
            request_id: request.request_id,
            status: BlkStatus::Success,
            bytes_accepted: request.data_len,
            sector_committed: 0,
            lba: request.lba,
            epoch: 0x1234_5678_9abc,
        };
        assert_eq!(BlkWriteReply::decode(&reply.encode()), Some(reply));
    }

    #[test]
    fn block_write_request_rejects_bad_payload_and_sector_bounds() {
        assert_eq!(
            BlkWriteRequest::decode(&[0u8; BlkWriteRequest::ENCODED_LEN - 1]),
            Err(BlkStatus::InvalidRequest)
        );
        assert_eq!(
            write_chunk(0, 0, BLK_WRITE_F_FIRST).validate(),
            Err(BlkStatus::OversizedRequest)
        );
        assert_eq!(
            write_chunk(500, 20, 0).validate(),
            Err(BlkStatus::InvalidAlignment)
        );
        assert_eq!(
            write_chunk(1, 1, BLK_WRITE_F_FIRST).validate(),
            Err(BlkStatus::InvalidRequest)
        );
        assert_eq!(
            write_chunk(0, 1, BLK_WRITE_F_LAST).validate(),
            Err(BlkStatus::InvalidRequest)
        );
    }

    #[test]
    fn block_write_constants_are_stable_and_fit_inline_payload() {
        assert_eq!(BLK_OP_WRITE, 0x0203);
        assert_eq!(BLK_WRITE_MAX_CHUNK_BYTES, 94);
        assert_eq!(BlkWriteRequest::ENCODED_LEN, BLK_IPC_CALL_PAYLOAD_MAX_BYTES);
    }

    /// F10: the full-size chunk plus the 2-byte NR 6 opcode must fit the 128-byte frame. At
    /// bae150be it was 32 + 96 + 2 = 130.
    #[test]
    fn f10_a_full_write_chunk_fits_the_nr6_frame() {
        let request = write_chunk(0, BLK_WRITE_MAX_CHUNK_BYTES as u32, BLK_WRITE_F_FIRST);
        let encoded = request.encode().expect("encode");
        assert!(2 + encoded.len() <= IPC_INLINE_PAYLOAD_MAX_BYTES);
        assert_eq!(2 + encoded.len(), IPC_INLINE_PAYLOAD_MAX_BYTES);
    }

    #[test]
    fn block_write_assembler_requires_ordered_complete_sector() {
        let mut assembler = BlkSectorWriteAssembler::new();
        let mut offset = 0u32;
        let mut completed = None;
        while offset < BLK_SECTOR_SIZE {
            let len = core::cmp::min(BLK_WRITE_MAX_CHUNK_BYTES as u32, BLK_SECTOR_SIZE - offset);
            let flags = (if offset == 0 { BLK_WRITE_F_FIRST } else { 0 })
                | (if offset + len == BLK_SECTOR_SIZE {
                    BLK_WRITE_F_LAST
                } else {
                    0
                });
            completed = assembler
                .accept(&write_chunk(offset, len, flags))
                .expect("accept chunk");
            offset += len;
        }
        let sector = completed.expect("complete sector");
        for (index, byte) in sector.data.iter().enumerate() {
            assert_eq!(*byte, index as u8);
        }

        let mut assembler = BlkSectorWriteAssembler::new();
        assembler
            .accept(&write_chunk(0, 94, BLK_WRITE_F_FIRST))
            .expect("first");
        assert_eq!(
            assembler.accept(&write_chunk(100, 94, 0)),
            Err(BlkStatus::InvalidAlignment)
        );
    }
}
