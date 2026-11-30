// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! STORAGE-TRANSPORT1 — registered-buffer sector I/O, the wire records shared by both hops.
//!
//! A client registers a buffer it owns (an NR 13 object-mode MemoryObject) with a server once and
//! reuses it across requests. The same records serve both hops: a client registering with blkcache
//! (`BLKCACHE_OP_REG_*`) and blkcache registering its staging buffer with the block service
//! (`BLK_OP_REG_*`).
//!
//! Registration, in three steps:
//! 1. NR 6 `REG_BEGIN` ([`RegBeginRequest`]): the server resolves the caller with NR 21 op 0, opens
//!    a registration for it (direction, length) and replies a single-use ticket.
//! 2. The owner writes the ticket into the buffer's first [`REG_TICKET_BYTES`] bytes and sends the
//!    buffer (NR 1 large send of the object's capability) to the server's ADMIN endpoint.
//! 3. NR 6 `REG_COMMIT` ([`RegCommitRequest`]): the server receives the region (NR 5, deadline 0,
//!    mapped into a window reserved for the registration), and binds it only if the ticket in it,
//!    the caller, the length and the direction all match the open registration. The reply carries
//!    the registration id, its generation and the server's epoch.
//!
//! Why a ticket: the queued shared-region receive reports no sender (`ret0 = 0`), and recv-v2
//! metadata cannot be asked for on it because `args[4]` is also the map-intent word. The ticket
//! travels only in the reply to the authenticated caller; enqueueing a region needs the admin SEND
//! capability. It is not cryptographic.
//!
//! Every I/O request names `(reg_id, generation)`; an unregistered or re-registered slot answers
//! [`RegStatus::Stale`]. Every reply carries the server's epoch (one per service instance), so a
//! completion from a replaced instance never matches the current one.

/// Direction of a registration, from the DEVICE's side.
/// The server writes the buffer (device → buffer): reads land here.
pub const REG_DIR_READ_INTO: u32 = 1;
/// The server reads the buffer (buffer → device): writes come from here.
pub const REG_DIR_WRITE_FROM: u32 = 2;
/// Both (blkcache's staging buffer).
pub const REG_DIR_BOTH: u32 = REG_DIR_READ_INTO | REG_DIR_WRITE_FROM;

pub const REG_PAGE_BYTES: u64 = 4096;
/// The largest registered buffer, in pages.
pub const REG_MAX_PAGES: u64 = 4;
pub const REG_TICKET_BYTES: usize = 8;
/// The largest registered transfer, in sectors (4 KiB).
pub const REG_MAX_SECTORS_PER_IO: u32 = 8;
pub const REG_SECTOR_BYTES: u64 = 512;

/// `RegIoRequest::flags` bits that only a `storage-transport-witness` build accepts; any other
/// build refuses a request carrying them with `BadRequest`.
/// Delay the request `delay_ms` before touching the buffer.
pub const REG_IO_F_WITNESS_DELAY_BEFORE: u32 = 1 << 0;
/// Do the I/O at once, then delay the reply `delay_ms`.
pub const REG_IO_F_WITNESS_DELAY_AFTER: u32 = 1 << 1;
/// blkcache only, reads only: once the request has been SENT to the block service, write its
/// `request_id` (little-endian, 8 bytes) at the client's `buf_offset`. A client that watches its
/// buffer then knows its request is in flight in both servers — an ordering signal, not a timer.
/// blkcache strips the bit before forwarding.
pub const REG_IO_F_WITNESS_STAMP_FORWARDED: u32 = 1 << 2;
pub const REG_IO_F_WITNESS_MASK: u32 =
    REG_IO_F_WITNESS_DELAY_BEFORE | REG_IO_F_WITNESS_DELAY_AFTER | REG_IO_F_WITNESS_STAMP_FORWARDED;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum RegStatus {
    Ok = 0,
    BadRequest = 1,
    /// The commit's region did not carry the ticket, or the caller is not the opener.
    Auth = 2,
    /// No such registration (never opened, or a different service instance).
    UnknownRegistration = 3,
    /// The registration's generation moved on (unregistered, or re-registered).
    Stale = 4,
    WrongDirection = 5,
    OutOfRange = 6,
    /// The table, the open slot or the staging slots are in use.
    Busy = 7,
    /// The downstream service did not answer within the deadline.
    TimedOut = 8,
    /// The kernel refused the downstream send outright (`QueueFull` / `WouldBlock` from NR 6);
    /// nothing was received. An NR 6 to an endpoint whose queue is merely full does NOT end here:
    /// it parks the caller until the endpoint drains (NR 6 has no send timeout; STORAGE-TRANSPORT1
    /// finding F18), and the request then completes normally.
    QueueFull = 9,
    Io = 10,
    NoMemory = 11,
    /// No downstream service (or no staging) is registered.
    Unavailable = 12,
}

impl RegStatus {
    pub fn from_u32(v: u32) -> Option<Self> {
        Some(match v {
            0 => Self::Ok,
            1 => Self::BadRequest,
            2 => Self::Auth,
            3 => Self::UnknownRegistration,
            4 => Self::Stale,
            5 => Self::WrongDirection,
            6 => Self::OutOfRange,
            7 => Self::Busy,
            8 => Self::TimedOut,
            9 => Self::QueueFull,
            10 => Self::Io,
            11 => Self::NoMemory,
            12 => Self::Unavailable,
            _ => return None,
        })
    }
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}
fn u64_at(b: &[u8], i: usize) -> u64 {
    let mut w = [0u8; 8];
    w.copy_from_slice(&b[i..i + 8]);
    u64::from_le_bytes(w)
}

/// Is `len` a registrable buffer length (whole pages, 1..=`REG_MAX_PAGES`)?
pub fn reg_len_ok(len: u64) -> bool {
    len != 0 && len.is_multiple_of(REG_PAGE_BYTES) && len / REG_PAGE_BYTES <= REG_MAX_PAGES
}

pub fn reg_direction_ok(direction: u32) -> bool {
    matches!(
        direction,
        REG_DIR_READ_INTO | REG_DIR_WRITE_FROM | REG_DIR_BOTH
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegBeginRequest {
    pub request_id: u32,
    pub direction: u32,
    pub len: u64,
}
impl RegBeginRequest {
    pub const ENCODED_LEN: usize = 16;
    pub fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut o = [0u8; Self::ENCODED_LEN];
        o[0..4].copy_from_slice(&self.request_id.to_le_bytes());
        o[4..8].copy_from_slice(&self.direction.to_le_bytes());
        o[8..16].copy_from_slice(&self.len.to_le_bytes());
        o
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        (b.len() == Self::ENCODED_LEN).then(|| Self {
            request_id: u32_at(b, 0),
            direction: u32_at(b, 4),
            len: u64_at(b, 8),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegBeginReply {
    pub request_id: u32,
    pub status: u32,
    pub ticket: u64,
}
impl RegBeginReply {
    pub const ENCODED_LEN: usize = 16;
    pub fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut o = [0u8; Self::ENCODED_LEN];
        o[0..4].copy_from_slice(&self.request_id.to_le_bytes());
        o[4..8].copy_from_slice(&self.status.to_le_bytes());
        o[8..16].copy_from_slice(&self.ticket.to_le_bytes());
        o
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        (b.len() == Self::ENCODED_LEN).then(|| Self {
            request_id: u32_at(b, 0),
            status: u32_at(b, 4),
            ticket: u64_at(b, 8),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegCommitRequest {
    pub request_id: u32,
    pub _reserved0: u32,
    pub ticket: u64,
}
impl RegCommitRequest {
    pub const ENCODED_LEN: usize = 16;
    pub fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut o = [0u8; Self::ENCODED_LEN];
        o[0..4].copy_from_slice(&self.request_id.to_le_bytes());
        o[4..8].copy_from_slice(&self._reserved0.to_le_bytes());
        o[8..16].copy_from_slice(&self.ticket.to_le_bytes());
        o
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        (b.len() == Self::ENCODED_LEN).then(|| Self {
            request_id: u32_at(b, 0),
            _reserved0: u32_at(b, 4),
            ticket: u64_at(b, 8),
        })
    }
}

/// The reply to `REG_COMMIT`, `UNREGISTER` and every registered I/O request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegReply {
    pub request_id: u32,
    pub status: u32,
    /// The registration's id (commit) or 0.
    pub reg_id: u32,
    /// The registration's generation at the time of the reply.
    pub generation: u32,
    /// Bytes moved (I/O) or the registered length (commit).
    pub bytes: u64,
    /// The replying service instance's epoch.
    pub epoch: u64,
}
impl RegReply {
    pub const ENCODED_LEN: usize = 32;
    pub fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut o = [0u8; Self::ENCODED_LEN];
        o[0..4].copy_from_slice(&self.request_id.to_le_bytes());
        o[4..8].copy_from_slice(&self.status.to_le_bytes());
        o[8..12].copy_from_slice(&self.reg_id.to_le_bytes());
        o[12..16].copy_from_slice(&self.generation.to_le_bytes());
        o[16..24].copy_from_slice(&self.bytes.to_le_bytes());
        o[24..32].copy_from_slice(&self.epoch.to_le_bytes());
        o
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        (b.len() == Self::ENCODED_LEN).then(|| Self {
            request_id: u32_at(b, 0),
            status: u32_at(b, 4),
            reg_id: u32_at(b, 8),
            generation: u32_at(b, 12),
            bytes: u64_at(b, 16),
            epoch: u64_at(b, 24),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegUnregisterRequest {
    pub request_id: u32,
    pub reg_id: u32,
    pub generation: u32,
    pub _reserved0: u32,
}
impl RegUnregisterRequest {
    pub const ENCODED_LEN: usize = 16;
    pub fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut o = [0u8; Self::ENCODED_LEN];
        o[0..4].copy_from_slice(&self.request_id.to_le_bytes());
        o[4..8].copy_from_slice(&self.reg_id.to_le_bytes());
        o[8..12].copy_from_slice(&self.generation.to_le_bytes());
        o[12..16].copy_from_slice(&self._reserved0.to_le_bytes());
        o
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        (b.len() == Self::ENCODED_LEN).then(|| Self {
            request_id: u32_at(b, 0),
            reg_id: u32_at(b, 4),
            generation: u32_at(b, 8),
            _reserved0: u32_at(b, 12),
        })
    }
}

/// A registered read (device → buffer) or write (buffer → device) of `sectors` whole sectors at
/// `lba`, at byte `buf_offset` of the registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegIoRequest {
    pub request_id: u32,
    pub reg_id: u32,
    pub generation: u32,
    pub sectors: u32,
    pub lba: u64,
    pub buf_offset: u64,
    pub device_id: u64,
    pub flags: u32,
    pub delay_ms: u32,
}
impl RegIoRequest {
    pub const ENCODED_LEN: usize = 48;
    pub fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut o = [0u8; Self::ENCODED_LEN];
        o[0..4].copy_from_slice(&self.request_id.to_le_bytes());
        o[4..8].copy_from_slice(&self.reg_id.to_le_bytes());
        o[8..12].copy_from_slice(&self.generation.to_le_bytes());
        o[12..16].copy_from_slice(&self.sectors.to_le_bytes());
        o[16..24].copy_from_slice(&self.lba.to_le_bytes());
        o[24..32].copy_from_slice(&self.buf_offset.to_le_bytes());
        o[32..40].copy_from_slice(&self.device_id.to_le_bytes());
        o[40..44].copy_from_slice(&self.flags.to_le_bytes());
        o[44..48].copy_from_slice(&self.delay_ms.to_le_bytes());
        o
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        (b.len() == Self::ENCODED_LEN).then(|| Self {
            request_id: u32_at(b, 0),
            reg_id: u32_at(b, 4),
            generation: u32_at(b, 8),
            sectors: u32_at(b, 12),
            lba: u64_at(b, 16),
            buf_offset: u64_at(b, 24),
            device_id: u64_at(b, 32),
            flags: u32_at(b, 40),
            delay_ms: u32_at(b, 44),
        })
    }
    /// Byte length of the transfer, or `None` if the sector count is out of bounds.
    pub fn byte_len(&self) -> Option<u64> {
        (self.sectors != 0 && self.sectors <= REG_MAX_SECTORS_PER_IO)
            .then(|| u64::from(self.sectors) * REG_SECTOR_BYTES)
    }
}

const _: () = assert!(RegBeginRequest::ENCODED_LEN <= 126);
const _: () = assert!(RegCommitRequest::ENCODED_LEN <= 126);
const _: () = assert!(RegUnregisterRequest::ENCODED_LEN <= 126);
const _: () = assert!(RegIoRequest::ENCODED_LEN <= 126);
const _: () = assert!(RegReply::ENCODED_LEN <= 128);
const _: () = assert!(RegBeginReply::ENCODED_LEN <= 128);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_roundtrip_and_refuse_wrong_lengths() {
        let b = RegBeginRequest {
            request_id: 1,
            direction: REG_DIR_READ_INTO,
            len: 8192,
        };
        assert_eq!(RegBeginRequest::decode(&b.encode()), Some(b));
        let br = RegBeginReply {
            request_id: 1,
            status: 0,
            ticket: 0xfeed_beef,
        };
        assert_eq!(RegBeginReply::decode(&br.encode()), Some(br));
        let c = RegCommitRequest {
            request_id: 2,
            _reserved0: 0,
            ticket: 9,
        };
        assert_eq!(RegCommitRequest::decode(&c.encode()), Some(c));
        let r = RegReply {
            request_id: 3,
            status: RegStatus::Stale as u32,
            reg_id: 4,
            generation: 5,
            bytes: 6,
            epoch: 7,
        };
        assert_eq!(RegReply::decode(&r.encode()), Some(r));
        let u = RegUnregisterRequest {
            request_id: 8,
            reg_id: 9,
            generation: 10,
            _reserved0: 0,
        };
        assert_eq!(RegUnregisterRequest::decode(&u.encode()), Some(u));
        let io = RegIoRequest {
            request_id: 11,
            reg_id: 12,
            generation: 13,
            sectors: 8,
            lba: 14,
            buf_offset: 15,
            device_id: 1,
            flags: REG_IO_F_WITNESS_DELAY_AFTER,
            delay_ms: 16,
        };
        assert_eq!(RegIoRequest::decode(&io.encode()), Some(io));
        assert_eq!(RegIoRequest::decode(&[0u8; 47]), None);
        assert_eq!(RegReply::decode(&[0u8; 31]), None);
        assert_eq!(RegBeginRequest::decode(&[0u8; 15]), None);
    }

    #[test]
    fn statuses_are_frozen_and_distinct() {
        for v in 0..=12u32 {
            assert_eq!(RegStatus::from_u32(v).map(|s| s as u32), Some(v));
        }
        assert_eq!(RegStatus::from_u32(13), None);
    }

    #[test]
    fn length_direction_and_sector_bounds() {
        assert!(reg_len_ok(4096));
        assert!(reg_len_ok(REG_MAX_PAGES * 4096));
        assert!(!reg_len_ok(0));
        assert!(!reg_len_ok(4095));
        assert!(!reg_len_ok((REG_MAX_PAGES + 1) * 4096));
        assert!(reg_direction_ok(REG_DIR_BOTH));
        assert!(!reg_direction_ok(0));
        assert!(!reg_direction_ok(4));
        let io = |sectors| RegIoRequest {
            request_id: 1,
            reg_id: 1,
            generation: 1,
            sectors,
            lba: 0,
            buf_offset: 0,
            device_id: 1,
            flags: 0,
            delay_ms: 0,
        };
        assert_eq!(io(0).byte_len(), None);
        assert_eq!(io(8).byte_len(), Some(4096));
        assert_eq!(io(9).byte_len(), None);
    }
}
