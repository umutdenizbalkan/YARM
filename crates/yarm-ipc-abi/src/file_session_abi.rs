// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VFS-SESSION1 — delegated file sessions: an already-open file's I/O goes from the client
//! straight to the backend that holds it (ramfs), with no VFS hop.
//!
//! # What ABI v16 offers, and what this uses
//!
//! * No endpoint can be created at run time (endpoints come from spawn), so a session is NOT a
//!   private endpoint. The client receives, from VFS, a copy of VFS's SEND capability to the
//!   backend's ordinary service endpoint — a reach, not an authority: every backend has exactly
//!   one such endpoint, shared by VFS and by every session's owner.
//! * Authority is therefore re-established on EACH request. The backend asks the kernel who sent
//!   it (NR 21 op 0 on the request's one-shot reply capability: thread group and process
//!   incarnation) and admits the request only if that is the session's owner, the session id
//!   names a live slot of the same generation, and the right is held.
//! * A SEND capability cannot be revoked from another process's CNode, and NR 22 releases only
//!   MemoryObjects, so the reach is never taken back. Nothing depends on it: the events that end
//!   a session's authority are all the backend's own — the session's close (VFS's CLOSE of the
//!   descriptor, or VFS's reclaim of a dead owner's descriptors), the owner's exit (a new
//!   incarnation of the thread group never matches), the slot's reuse (a new generation) and the
//!   backend's replacement (a new instance epoch; the old endpoint is gone with its server).
//!   Endpoint revocation would need its own contract and is not part of this one.
//! * Inline I/O fits one IPC frame: 128 payload bytes. A READ reply is a 24-byte completion and at
//!   most [`DIRECT_INLINE_READ_MAX`] = 104 data bytes; a WRITE request is a 24-byte
//!   [`DirectIo`] header and at most [`DIRECT_INLINE_WRITE_MAX`] = 104 data bytes.
//! * Larger transfers use a registered window: the `regio_abi` registration (STORAGE-TRANSPORT1)
//!   of an NR 13 object-mode buffer, made by the session's owner with the backend; each request
//!   then names the session, the registration, the request id, the direction, the window offset,
//!   the length and the file offset ([`DirectRegIo`]), and the backend copies between the file and
//!   its own mapping of the window. No file byte travels in IPC.

/// Client → VFS: open `path` as a delegated session. Payload: `vfs_abi::OpenAtInlinePath`
/// (`flags` carries [`SESSION_RIGHT_READ`] / [`SESSION_RIGHT_WRITE`] and [`OPEN_F_WANT_REACH`]).
/// Reply: a `VfsCompletion` (`value` = VFS's descriptor) followed by a [`SessionGrant`], with the
/// backend SEND capability transferred when [`OPEN_F_WANT_REACH`] was asked for.
pub const VFS_OP_OPEN_SESSION: u16 = 40;
/// Client → VFS: a copy of the session backend's ADMIN SEND capability (where a registered
/// window's region is sent). Payload: `vfs_abi::ReadWriteArgs` with `fd` = the session's VFS
/// descriptor. Refused unless the caller holds that descriptor.
pub const VFS_OP_SESSION_ADMIN_REACH: u16 = 41;
/// VFS → backend: open a session for an authenticated owner. Payload: [`SessionOpenRequest`].
/// Reply: `VfsCompletion` (`value` = the file's length) followed by a [`SessionGrant`].
pub const VFS_BACKEND_OP_SESSION_OPEN: u16 = 42;
/// VFS → backend: end a session (the descriptor's close, a dead owner's reclaim, or the rollback
/// of an OPEN whose reply could not be delivered). Payload: [`SessionRef`].
pub const VFS_BACKEND_OP_SESSION_CLOSE: u16 = 43;
/// Administrator (init) → backend: which thread group is VFS (the only sender whose
/// `SESSION_OPEN` / `SESSION_CLOSE` the backend accepts). Payload: one `u64`.
pub const VFS_BACKEND_OP_TRUST_VFS: u16 = 44;

/// Client → backend, direct.
pub const DIRECT_OP_READ: u16 = 0x4401;
pub const DIRECT_OP_WRITE: u16 = 0x4402;
pub const DIRECT_OP_READ_REG: u16 = 0x4403;
pub const DIRECT_OP_WRITE_REG: u16 = 0x4404;
/// Registration of a window, `regio_abi` records: begin, commit, unregister.
pub const DIRECT_OP_REG_BEGIN: u16 = 0x4411;
pub const DIRECT_OP_REG_COMMIT: u16 = 0x4412;
pub const DIRECT_OP_REG_UNREGISTER: u16 = 0x4413;

pub const SESSION_RIGHT_READ: u64 = 1;
pub const SESSION_RIGHT_WRITE: u64 = 2;
/// Ask VFS to transfer the backend SEND capability with the OPEN reply (a client that already
/// holds it for this backend instance does not ask again).
pub const OPEN_F_WANT_REACH: u64 = 1 << 8;

/// `DirectIo::flags`: the request names its file offset; the session cursor is neither read nor
/// moved (pread/pwrite). Without it the session cursor is used and advanced (read/write).
pub const DIRECT_F_EXPLICIT_OFFSET: u32 = 1;

/// The IPC frame's payload, the completion header and the inline limits.
pub const DIRECT_FRAME_PAYLOAD: usize = 128;
pub const DIRECT_COMPLETION_BYTES: usize = 24;
pub const DIRECT_IO_HEADER_BYTES: usize = 24;
pub const DIRECT_INLINE_READ_MAX: usize = DIRECT_FRAME_PAYLOAD - DIRECT_COMPLETION_BYTES;
pub const DIRECT_INLINE_WRITE_MAX: usize = DIRECT_FRAME_PAYLOAD - DIRECT_IO_HEADER_BYTES;

/// Backend status codes beyond `vfs_abi`'s (`VFS_STATUS_*` are used as they are).
/// The session id/generation names no live session (closed, reused, or another instance).
pub const DIRECT_STATUS_STALE: u32 = 12;
/// The sender is not the session's owner (another process, or a new incarnation after exit).
pub const DIRECT_STATUS_NOT_OWNER: u32 = 13;
/// The session does not hold the right the operation needs.
pub const DIRECT_STATUS_NO_RIGHT: u32 = 14;
/// A registered window failed its check (`regio_abi::RegStatus` in the completion's `value`).
pub const DIRECT_STATUS_REG: u32 = 15;

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}
fn u64_at(b: &[u8], i: usize) -> u64 {
    let mut w = [0u8; 8];
    w.copy_from_slice(&b[i..i + 8]);
    u64::from_le_bytes(w)
}

/// VFS's backend handle for a session descriptor: the tag bit, the generation (31 bits) and the
/// slot id. ramfs's ordinary handles start at 100 and count up, so they never carry the tag; VFS's
/// CLOSE of such a descriptor (the client's close, an OPEN rollback, a dead owner's reclaim)
/// reaches the backend as an ordinary `VFS_OP_CLOSE` of this handle and ends the session.
pub const SESSION_HANDLE_TAG: u64 = 1 << 63;

pub const fn session_handle(s: SessionRef) -> u64 {
    SESSION_HANDLE_TAG | (((s.generation & 0x7FFF_FFFF) as u64) << 32) | s.id as u64
}

pub const fn session_of_handle(h: u64) -> Option<SessionRef> {
    if h & SESSION_HANDLE_TAG == 0 {
        return None;
    }
    Some(SessionRef {
        id: (h & 0xFFFF_FFFF) as u32,
        generation: ((h >> 32) & 0x7FFF_FFFF) as u32,
    })
}

/// A session's name: its slot and the slot's generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionRef {
    pub id: u32,
    pub generation: u32,
}

impl SessionRef {
    pub const ENCODED_LEN: usize = 8;
    pub fn encode(self) -> [u8; 8] {
        let mut o = [0u8; 8];
        o[0..4].copy_from_slice(&self.id.to_le_bytes());
        o[4..8].copy_from_slice(&self.generation.to_le_bytes());
        o
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        (b.len() >= 8).then(|| Self {
            id: u32_at(b, 0),
            generation: u32_at(b, 4),
        })
    }
}

/// What an OPEN grants: the session, the backend instance's epoch (a replaced backend has
/// another) and VFS's mount instance of that backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionGrant {
    pub session: SessionRef,
    pub epoch: u64,
    pub instance: u64,
}

impl SessionGrant {
    pub const ENCODED_LEN: usize = 24;
    pub fn encode(self) -> [u8; 24] {
        let mut o = [0u8; 24];
        o[0..8].copy_from_slice(&self.session.encode());
        o[8..16].copy_from_slice(&self.epoch.to_le_bytes());
        o[16..24].copy_from_slice(&self.instance.to_le_bytes());
        o
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        Some(Self {
            session: SessionRef::decode(b.get(..24)?)?,
            epoch: u64_at(b, 8),
            instance: u64_at(b, 16),
        })
    }
}

/// VFS → backend: open `path` for the owner VFS authenticated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionOpenRequest<'a> {
    pub owner_tgid: u64,
    pub owner_incarnation: u64,
    pub rights: u32,
    pub path: &'a [u8],
}

impl<'a> SessionOpenRequest<'a> {
    pub const HEADER_LEN: usize = 21;
    pub const PATH_MAX: usize = DIRECT_FRAME_PAYLOAD - Self::HEADER_LEN;
    pub fn encode(self) -> Option<([u8; DIRECT_FRAME_PAYLOAD], usize)> {
        if self.path.is_empty() || self.path.len() > Self::PATH_MAX {
            return None;
        }
        let mut o = [0u8; DIRECT_FRAME_PAYLOAD];
        o[0..8].copy_from_slice(&self.owner_tgid.to_le_bytes());
        o[8..16].copy_from_slice(&self.owner_incarnation.to_le_bytes());
        o[16..20].copy_from_slice(&self.rights.to_le_bytes());
        o[20] = self.path.len() as u8;
        o[21..21 + self.path.len()].copy_from_slice(self.path);
        Some((o, Self::HEADER_LEN + self.path.len()))
    }
    pub fn decode(b: &'a [u8]) -> Option<Self> {
        if b.len() < Self::HEADER_LEN {
            return None;
        }
        let n = b[20] as usize;
        if n == 0 || n > Self::PATH_MAX || b.len() < Self::HEADER_LEN + n {
            return None;
        }
        Some(Self {
            owner_tgid: u64_at(b, 0),
            owner_incarnation: u64_at(b, 8),
            rights: u32_at(b, 16),
            path: &b[21..21 + n],
        })
    }
}

/// Inline direct I/O header (READ: the whole request; WRITE: followed by the data).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectIo {
    pub session: SessionRef,
    pub flags: u32,
    pub len: u32,
    pub offset: u64,
}

impl DirectIo {
    pub fn encode(self) -> [u8; DIRECT_IO_HEADER_BYTES] {
        let mut o = [0u8; DIRECT_IO_HEADER_BYTES];
        o[0..8].copy_from_slice(&self.session.encode());
        o[8..12].copy_from_slice(&self.flags.to_le_bytes());
        o[12..16].copy_from_slice(&self.len.to_le_bytes());
        o[16..24].copy_from_slice(&self.offset.to_le_bytes());
        o
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        let b = b.get(..DIRECT_IO_HEADER_BYTES)?;
        Some(Self {
            session: SessionRef::decode(b)?,
            flags: u32_at(b, 8),
            len: u32_at(b, 12),
            offset: u64_at(b, 16),
        })
    }
}

/// Registered-window direct I/O: everything the backend needs to check and perform it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectRegIo {
    pub session: SessionRef,
    pub reg_id: u32,
    pub reg_generation: u32,
    pub request_id: u64,
    /// `regio_abi::REG_DIR_READ_INTO` (file → window) or `REG_DIR_WRITE_FROM` (window → file).
    pub direction: u32,
    pub flags: u32,
    pub buf_offset: u32,
    pub len: u32,
    pub file_offset: u64,
}

impl DirectRegIo {
    pub const ENCODED_LEN: usize = 48;
    pub fn encode(self) -> [u8; 48] {
        let mut o = [0u8; 48];
        o[0..8].copy_from_slice(&self.session.encode());
        o[8..12].copy_from_slice(&self.reg_id.to_le_bytes());
        o[12..16].copy_from_slice(&self.reg_generation.to_le_bytes());
        o[16..24].copy_from_slice(&self.request_id.to_le_bytes());
        o[24..28].copy_from_slice(&self.direction.to_le_bytes());
        o[28..32].copy_from_slice(&self.flags.to_le_bytes());
        o[32..36].copy_from_slice(&self.buf_offset.to_le_bytes());
        o[36..40].copy_from_slice(&self.len.to_le_bytes());
        o[40..48].copy_from_slice(&self.file_offset.to_le_bytes());
        o
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        let b = b.get(..Self::ENCODED_LEN)?;
        Some(Self {
            session: SessionRef::decode(b)?,
            reg_id: u32_at(b, 8),
            reg_generation: u32_at(b, 12),
            request_id: u64_at(b, 16),
            direction: u32_at(b, 24),
            flags: u32_at(b, 28),
            buf_offset: u32_at(b, 32),
            len: u32_at(b, 36),
            file_offset: u64_at(b, 40),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_inline_limits_are_the_frame_minus_the_header() {
        assert_eq!(DIRECT_INLINE_READ_MAX, 104);
        assert_eq!(DIRECT_INLINE_WRITE_MAX, 104);
        assert_eq!(DIRECT_COMPLETION_BYTES, 24);
    }

    #[test]
    fn records_round_trip() {
        let s = SessionRef {
            id: 3,
            generation: 0x8000_0001,
        };
        assert_eq!(SessionRef::decode(&s.encode()), Some(s));
        let g = SessionGrant {
            session: s,
            epoch: u64::MAX - 1,
            instance: 5,
        };
        assert_eq!(SessionGrant::decode(&g.encode()), Some(g));
        let io = DirectIo {
            session: s,
            flags: DIRECT_F_EXPLICIT_OFFSET,
            len: 104,
            offset: 1 << 40,
        };
        assert_eq!(DirectIo::decode(&io.encode()), Some(io));
        let r = DirectRegIo {
            session: s,
            reg_id: 1,
            reg_generation: 2,
            request_id: 0x0102_0304_0506_0708,
            direction: 1,
            flags: 0,
            buf_offset: 512,
            len: 4096,
            file_offset: 9,
        };
        assert_eq!(DirectRegIo::decode(&r.encode()), Some(r));
        let (b, n) = SessionOpenRequest {
            owner_tgid: 7,
            owner_incarnation: 2,
            rights: 3,
            path: b"/ram/b/f",
        }
        .encode()
        .expect("fits");
        let d = SessionOpenRequest::decode(&b[..n]).expect("decodes");
        assert_eq!(
            (d.owner_tgid, d.owner_incarnation, d.rights, d.path),
            (7, 2, 3, &b"/ram/b/f"[..])
        );
    }

    #[test]
    fn short_or_oversized_records_are_refused() {
        assert!(DirectIo::decode(&[0; 23]).is_none());
        assert!(DirectRegIo::decode(&[0; 47]).is_none());
        assert!(SessionGrant::decode(&[0; 23]).is_none());
        let long = [b'a'; SessionOpenRequest::PATH_MAX + 1];
        assert!(
            SessionOpenRequest {
                owner_tgid: 1,
                owner_incarnation: 1,
                rights: 1,
                path: &long
            }
            .encode()
            .is_none()
        );
        assert!(
            SessionOpenRequest {
                owner_tgid: 1,
                owner_incarnation: 1,
                rights: 1,
                path: b""
            }
            .encode()
            .is_none()
        );
    }
}
