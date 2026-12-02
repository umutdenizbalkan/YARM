// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VfsCodecError {
    Malformed,
    UnsupportedFlags,
    InvalidDescriptor,
    RangeOverflow,
    PermissionMismatch,
}

pub const VFS_SERVER_ABI_VERSION: u16 = 1;

// ── VFS control-plane reply status codes ────────────────────────────────────
//
// Locally-generated error replies from the VFS router carry a 4-byte LE u32
// status in the reply payload (opcode=1 on error, opcode=0 on success).
// Backend success replies are forwarded verbatim and carry opcode=0.

pub const VFS_STATUS_OK: u32 = 0;
/// Opcode not handled by the VFS router (not STATX/OPENAT/READ/CLOSE).
pub const VFS_STATUS_ERR_UNKNOWN_OP: u32 = 1;
/// Path payload malformed, or path fails normalization (empty/non-abs/too-long).
pub const VFS_STATUS_ERR_INVALID_PATH: u32 = 2;
/// Normalized path matches no mount-table prefix.
pub const VFS_STATUS_ERR_NO_MOUNT: u32 = 3;
/// Fd absent from the table, or table entry belongs to a different client.
pub const VFS_STATUS_ERR_BAD_FD: u32 = 4;
/// Backend IPC timed out or returned no reply.
pub const VFS_STATUS_ERR_BACKEND: u32 = 5;
/// READ/CLOSE payload could not be decoded.
pub const VFS_STATUS_ERR_CODEC: u32 = 6;
/// VFS-CORRECT1A: the operation is not supported by this backend, including a backend that has no
/// byte source for a READ (it would report a count without bytes).
pub const VFS_STATUS_ERR_UNSUPPORTED: u32 = 7;
/// VFS-CORRECT1A: the backend's path policy refused the request.
pub const VFS_STATUS_ERR_PERMISSION: u32 = 8;
/// VFS-CORRECT1A: no file descriptor is free in the backend.
pub const VFS_STATUS_ERR_NO_FD: u32 = 9;
/// VFS-CORRECT1A: the router received a backend completion that failed validation; nothing of it
/// was relayed.
pub const VFS_STATUS_ERR_BACKEND_MALFORMED: u32 = 10;
/// VFS-SESSION1: the lane serving the request's mount is full (`doc/VFS.md` §3.6). Nothing was
/// forwarded; another mount's requests are unaffected. The client may retry later.
pub const VFS_STATUS_ERR_BUSY: u32 = 11;

// ── VFS-CORRECT1A: payload-level completion ─────────────────────────────────────
//
// NR 7 (IpcReply) delivers the reply's payload bytes and at most one transferred capability; the
// replier's `Message.opcode` does not reach the caller (the kernel rebuilds the message from the
// payload). A status kept only in the opcode is therefore lost on the hop. Every reply to an
// operation the router forwards (STATX, OPENAT, READ, CLOSE, FILE_GRANT_RO), and every
// router-local error for one, is a completion carried entirely in the payload:
//
// ```text
// offset  size  field
//      0     2  magic   VFS_COMPLETION_MAGIC (LE)
//      2     2  op      the VFS_OP_* this completes (LE)
//      4     4  status  VFS_STATUS_OK or a VFS_STATUS_ERR_* (LE)
//      8     8  value   OPENAT: fd; READ: byte count; STATX: the statx value; CLOSE: 0;
//                       FILE_GRANT_RO: file length; always 0 on error (LE)
//     16     8  fd      the request's fd (READ, CLOSE, FILE_GRANT_RO); 0 for path operations (LE)
//     24     n  data    READ success only: exactly `value` bytes; empty otherwise
// ```
//
// The reply carries a transferred capability exactly when it is a successful FILE_GRANT_RO.

/// Marks a payload as a VFS completion (`b"VC"` little-endian).
pub const VFS_COMPLETION_MAGIC: u16 = 0x4356;
/// Bytes of the completion header before any READ data.
pub const VFS_COMPLETION_HEADER_LEN: usize = 24;
/// Largest NR 7 reply payload (`Message::MAX_PAYLOAD`; NR 7 prepends nothing).
pub const VFS_REPLY_PAYLOAD_MAX: usize = 128;
/// NR 6 (IpcCall) carries the 2-byte application opcode in front of the request payload, inside
/// the same 128-byte limit.
pub const VFS_CALL_OPCODE_PREFIX_LEN: usize = 2;
/// Largest request payload one NR 6 call can carry.
pub const VFS_REQUEST_PAYLOAD_MAX: usize = VFS_REPLY_PAYLOAD_MAX - VFS_CALL_OPCODE_PREFIX_LEN;
/// Largest READ count one completion can carry: the reply limit less the completion header.
pub const VFS_INLINE_READ_MAX: usize = VFS_REPLY_PAYLOAD_MAX - VFS_COMPLETION_HEADER_LEN;
const _: () = assert!(VfsV1Args::ENCODED_LEN <= VFS_REQUEST_PAYLOAD_MAX);
const _: () = assert!(VFS_INLINE_READ_MAX == 104);

/// One decoded completion header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VfsCompletion {
    pub op: u16,
    pub status: u32,
    pub value: u64,
    pub fd: u64,
}

/// Why a payload is not a valid completion for the request it answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VfsCompletionFault {
    /// Shorter than the completion header.
    Truncated,
    /// The payload does not start with `VFS_COMPLETION_MAGIC`.
    BadMagic,
    /// The completion names another operation.
    WrongOp { expected: u16, got: u16 },
    /// The completion names another file descriptor than the request's.
    WrongFd { expected: u64, got: u64 },
    /// An error completion carries a nonzero value.
    ErrorWithValue,
    /// Bytes follow the header of a completion that carries none.
    UnexpectedData,
    /// A READ count that is not the number of bytes carried.
    CountMismatch { count: u64, data_len: usize },
    /// A READ count larger than the request asked for, or than one completion can carry.
    CountExceedsRequest { count: u64, requested: u64 },
    /// A capability arrived where none belongs.
    UnexpectedCap,
    /// A successful FILE_GRANT_RO arrived without its capability.
    MissingCap,
}

/// What the caller expects a completion to answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VfsCompletionExpect {
    pub op: u16,
    /// The request's fd for READ, CLOSE and FILE_GRANT_RO; 0 for STATX and OPENAT.
    pub fd: u64,
    /// READ only: the length the request asked for (at most `VFS_INLINE_READ_MAX`).
    pub requested: u64,
}

/// A validated completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VfsCompletionOutcome<'a> {
    /// `value` per the layout; `data` is the READ bytes (exactly `value` of them), empty otherwise.
    Ok { value: u64, data: &'a [u8] },
    /// The router or the backend reported this status; nothing else was carried.
    Status(u32),
}

impl VfsCompletion {
    pub const fn ok(op: u16, value: u64, fd: u64) -> Self {
        Self {
            op,
            status: VFS_STATUS_OK,
            value,
            fd,
        }
    }

    pub const fn err(op: u16, status: u32, fd: u64) -> Self {
        Self {
            op,
            status,
            value: 0,
            fd,
        }
    }

    /// Encode the header followed by `data`. `None` if `data` does not fit one reply.
    pub fn encode(self, data: &[u8]) -> Option<([u8; VFS_REPLY_PAYLOAD_MAX], usize)> {
        if data.len() > VFS_INLINE_READ_MAX {
            return None;
        }
        let mut out = [0u8; VFS_REPLY_PAYLOAD_MAX];
        out[0..2].copy_from_slice(&VFS_COMPLETION_MAGIC.to_le_bytes());
        out[2..4].copy_from_slice(&self.op.to_le_bytes());
        out[4..8].copy_from_slice(&self.status.to_le_bytes());
        out[8..16].copy_from_slice(&self.value.to_le_bytes());
        out[16..24].copy_from_slice(&self.fd.to_le_bytes());
        out[24..24 + data.len()].copy_from_slice(data);
        Some((out, VFS_COMPLETION_HEADER_LEN + data.len()))
    }

    /// Decode the header; the rest of `payload` is returned as the data.
    pub fn decode(payload: &[u8]) -> Result<(Self, &[u8]), VfsCompletionFault> {
        if payload.len() < VFS_COMPLETION_HEADER_LEN {
            return Err(VfsCompletionFault::Truncated);
        }
        let u16_at = |at: usize| u16::from_le_bytes([payload[at], payload[at + 1]]);
        let u32_at = |at: usize| {
            u32::from_le_bytes([
                payload[at],
                payload[at + 1],
                payload[at + 2],
                payload[at + 3],
            ])
        };
        let u64_at = |at: usize| {
            let mut b = [0u8; 8];
            b.copy_from_slice(&payload[at..at + 8]);
            u64::from_le_bytes(b)
        };
        if u16_at(0) != VFS_COMPLETION_MAGIC {
            return Err(VfsCompletionFault::BadMagic);
        }
        Ok((
            Self {
                op: u16_at(2),
                status: u32_at(4),
                value: u64_at(8),
                fd: u64_at(16),
            },
            &payload[VFS_COMPLETION_HEADER_LEN..],
        ))
    }
}

/// Validate a reply payload (and whether a capability came with it) against the request it answers.
///
/// Everything is checked before the caller copies a byte, publishes an fd or consumes a grant:
/// the header, the operation, the fd echo, the status, the READ count against the request and the
/// bytes actually carried, and the capability shape.
pub fn validate_vfs_completion(
    expect: VfsCompletionExpect,
    payload: &[u8],
    has_cap: bool,
) -> Result<VfsCompletionOutcome<'_>, VfsCompletionFault> {
    let (c, data) = VfsCompletion::decode(payload)?;
    if c.op != expect.op {
        return Err(VfsCompletionFault::WrongOp {
            expected: expect.op,
            got: c.op,
        });
    }
    if c.fd != expect.fd {
        return Err(VfsCompletionFault::WrongFd {
            expected: expect.fd,
            got: c.fd,
        });
    }
    if c.status != VFS_STATUS_OK {
        if c.value != 0 {
            return Err(VfsCompletionFault::ErrorWithValue);
        }
        if !data.is_empty() {
            return Err(VfsCompletionFault::UnexpectedData);
        }
        if has_cap {
            return Err(VfsCompletionFault::UnexpectedCap);
        }
        return Ok(VfsCompletionOutcome::Status(c.status));
    }
    match expect.op {
        VFS_OP_READ => {
            let limit = core::cmp::min(expect.requested, VFS_INLINE_READ_MAX as u64);
            if c.value > limit {
                return Err(VfsCompletionFault::CountExceedsRequest {
                    count: c.value,
                    requested: expect.requested,
                });
            }
            if c.value != data.len() as u64 {
                return Err(VfsCompletionFault::CountMismatch {
                    count: c.value,
                    data_len: data.len(),
                });
            }
            if has_cap {
                return Err(VfsCompletionFault::UnexpectedCap);
            }
        }
        VFS_OP_FILE_GRANT_RO => {
            if !data.is_empty() {
                return Err(VfsCompletionFault::UnexpectedData);
            }
            if !has_cap {
                return Err(VfsCompletionFault::MissingCap);
            }
        }
        // VFS-SESSION1: a session open answers with exactly its grant, and no capability (the
        // reach VFS hands the client is VFS's own copy, never the backend's).
        crate::file_session_abi::VFS_BACKEND_OP_SESSION_OPEN => {
            if data.len() != crate::file_session_abi::SessionGrant::ENCODED_LEN {
                return Err(VfsCompletionFault::UnexpectedData);
            }
            if has_cap {
                return Err(VfsCompletionFault::UnexpectedCap);
            }
        }
        _ => {
            if !data.is_empty() {
                return Err(VfsCompletionFault::UnexpectedData);
            }
            if has_cap {
                return Err(VfsCompletionFault::UnexpectedCap);
            }
        }
    }
    Ok(VfsCompletionOutcome::Ok {
        value: c.value,
        data,
    })
}

/// Encode a VFS control-plane status as a 4-byte little-endian payload.
pub fn encode_vfs_status(status: u32) -> [u8; 4] {
    status.to_le_bytes()
}

/// Decode the leading 4-byte LE status from a reply payload.
/// Returns `None` if `payload` is shorter than 4 bytes.
pub fn decode_vfs_status(payload: &[u8]) -> Option<u32> {
    if payload.len() < 4 {
        return None;
    }
    let mut b = [0u8; 4];
    b.copy_from_slice(&payload[..4]);
    Some(u32::from_le_bytes(b))
}
pub const VFS_CODEC_V1_VERSION: u16 = 1;

pub const VFS_OP_STATX: u16 = 22;
pub const VFS_OP_OPENAT: u16 = 10;
pub const VFS_OP_CLOSE: u16 = 11;
pub const VFS_OP_READ: u16 = 12;
pub const VFS_OP_WRITE: u16 = 13;
pub const VFS_OP_IOCTL: u16 = 14;
pub const VFS_OP_DUP: u16 = 15;
pub const VFS_OP_FCNTL: u16 = 16;
pub const VFS_OP_POLL: u16 = 17;
pub const VFS_OP_EPOLL_CREATE1: u16 = 18;
pub const VFS_OP_EPOLL_CTL: u16 = 19;
pub const VFS_OP_EPOLL_PWAIT: u16 = 20;
pub const VFS_OP_SENDFILE: u16 = 21;
pub const VFS_OP_MOUNT_REGISTER: u16 = 23;
/// Phase 2 bulk read opcode (4 KiB per IPC round trip via kernel-mediated copy bridge).
/// VFS router routes this via fd-table lookup, same as VFS_OP_READ.
/// Phase 3 will replace the kernel-mediated copy with page-cap zero-copy.
pub const VFS_OP_READ_BULK: u16 = 24;
/// Phase 3A: Request a read-only MemoryObject capability for the full content of an
/// already-opened file descriptor.  VFS routes this via fd-table lookup to the backend
/// (initramfs_srv).  The reply carries a transferred MemoryObject cap and the file length.
pub const VFS_OP_FILE_GRANT_RO: u16 = 25;
/// FS-11 reserved service opcode for the helper-only READ_SHARED_REPLY protocol.
/// No router or filesystem backend dispatches this opcode yet.
pub const VFS_OP_READ_SHARED_REPLY: u16 = 26;
/// FS-11 reserved service opcode for the helper-only WRITE_SHARED_REQUEST protocol.
/// No router or filesystem backend dispatches this opcode yet.
pub const VFS_OP_WRITE_SHARED_REQUEST: u16 = 27;
/// FS-13 reserved service opcode for a bounded helper-only inline write payload.
/// Live VFS dispatch continues to use the legacy length-only `VFS_OP_WRITE` path.
pub const VFS_OP_WRITE_INLINE: u16 = 28;
/// VFS-CORRECT1B — stage a mount (step 1 of 2). Sent with NR 1 (`IpcSend`) to the VFS
/// **mount-admin endpoint**, whose SEND capability only the mount administrator holds, carrying
/// the backend's service endpoint as the TRANSFERRED capability (`FLAG_CAP_TRANSFER`). Payload:
/// [`MountStageArgs`]. There is no reply: NR 1 carries none.
pub const VFS_OP_MOUNT_STAGE: u16 = 29;
/// VFS-CORRECT1B — commit a staged mount (step 2 of 2). Sent with NR 6 to the PUBLIC VFS
/// endpoint; payload: the prefix bytes of the staged mount. The reply is the 4-byte status
/// (`VFS_MOUNT_STATUS_*`) and carries no capability. A refused commit leaves the routing table as
/// it was; the staged backend capability (a delegated copy: the sender keeps its own) moves to
/// VFS's bounded retained record, logged and never routed.
pub const VFS_OP_MOUNT_COMMIT: u16 = 30;
/// VFS-SESSION1 — sent with NR 1 to VFS's ADMIN endpoint by the mount administrator, the
/// TRANSFERRED capability a SEND capability for VFS's own public endpoint: VFS's lanes wake its
/// dispatcher with it (`doc/VFS.md` §3.6). No payload, no reply. Until it arrives VFS serves every
/// request on its dispatcher, synchronously.
pub const VFS_OP_ADMIN_SELF_SEND: u16 = 31;
/// VFS-SESSION1 — sent with NR 1 to VFS's ADMIN endpoint before the commit of the prefix in the
/// payload; the TRANSFERRED capability is a RECEIVE capability for an endpoint VFS may use as the
/// reply endpoint of that mount's lane (the backend's own spare reply endpoint). No reply.
pub const VFS_OP_MOUNT_STAGE_LANE: u16 = 32;
/// VFS-SESSION1 — sent with NR 6 by the mount administrator (init, which spawned the backend) to
/// a backend's own endpoint: "give VFS a lane". A backend that makes no calls of its own (ramfs)
/// answers once, transferring the RECEIVE capability of its spawn-provisioned reply endpoint; any
/// later request, or one from another sender, is refused (`VFS_STATUS_ERR_PERMISSION`).
pub const VFS_BACKEND_OP_LANE_EP: u16 = 33;
/// VFS-SESSION1 — sent with NR 1 to VFS's ADMIN endpoint before the commit of the prefix in the
/// payload; the TRANSFERRED capability is a SEND capability for that mount backend's ADMIN
/// endpoint (where a delegated session's owner sends the region it registers). VFS hands a copy
/// only to a client holding a session on that mount (`file_session_abi::VFS_OP_SESSION_ADMIN_REACH`).
/// No reply.
pub const VFS_OP_MOUNT_STAGE_ADMIN: u16 = 34;
pub const VFS_OPENAT_INLINE_PATH_MAX: usize = 96;
pub const VFS_OPENAT_INLINE_PATH_HEADER_BYTES: usize = 25;
pub const VFS_OPENAT_INLINE_PATH_MAX_BYTES: usize =
    VFS_OPENAT_INLINE_PATH_HEADER_BYTES + VFS_OPENAT_INLINE_PATH_MAX;
pub const VFS_STATX_INLINE_PATH_MAX: usize = 96;
pub const VFS_STATX_INLINE_PATH_HEADER_BYTES: usize = 25;
pub const VFS_STATX_INLINE_PATH_MAX_BYTES: usize =
    VFS_STATX_INLINE_PATH_HEADER_BYTES + VFS_STATX_INLINE_PATH_MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenAtInlinePath<'a> {
    pub dirfd: u64,
    pub flags: u64,
    pub mode: u64,
    pub path: &'a [u8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatxInlinePath<'a> {
    pub dirfd: u64,
    pub flags: u64,
    pub mask_or_buf: u64,
    pub path: &'a [u8],
}

impl<'a> StatxInlinePath<'a> {
    pub fn encode(self) -> Option<([u8; VFS_STATX_INLINE_PATH_MAX_BYTES], usize)> {
        if self.path.is_empty() || self.path.len() > VFS_STATX_INLINE_PATH_MAX {
            return None;
        }
        let mut out = [0u8; VFS_STATX_INLINE_PATH_MAX_BYTES];
        out[0..8].copy_from_slice(&self.dirfd.to_le_bytes());
        out[8..16].copy_from_slice(&self.flags.to_le_bytes());
        out[16..24].copy_from_slice(&self.mask_or_buf.to_le_bytes());
        out[24] = self.path.len() as u8;
        out[25..25 + self.path.len()].copy_from_slice(self.path);
        Some((out, VFS_STATX_INLINE_PATH_HEADER_BYTES + self.path.len()))
    }

    pub fn decode(bytes: &'a [u8]) -> Option<Self> {
        if bytes.len() < VFS_STATX_INLINE_PATH_HEADER_BYTES {
            return None;
        }
        let path_len = bytes[24] as usize;
        if path_len == 0 || path_len > VFS_STATX_INLINE_PATH_MAX {
            return None;
        }
        let total = VFS_STATX_INLINE_PATH_HEADER_BYTES + path_len;
        if bytes.len() < total {
            return None;
        }
        let mut dirfd = [0u8; 8];
        let mut flags = [0u8; 8];
        let mut mask_or_buf = [0u8; 8];
        dirfd.copy_from_slice(&bytes[0..8]);
        flags.copy_from_slice(&bytes[8..16]);
        mask_or_buf.copy_from_slice(&bytes[16..24]);
        Some(Self {
            dirfd: u64::from_le_bytes(dirfd),
            flags: u64::from_le_bytes(flags),
            mask_or_buf: u64::from_le_bytes(mask_or_buf),
            path: &bytes[25..25 + path_len],
        })
    }
}

impl<'a> OpenAtInlinePath<'a> {
    pub fn encode(self) -> Option<([u8; VFS_OPENAT_INLINE_PATH_MAX_BYTES], usize)> {
        if self.path.is_empty() || self.path.len() > VFS_OPENAT_INLINE_PATH_MAX {
            return None;
        }
        let mut out = [0u8; VFS_OPENAT_INLINE_PATH_MAX_BYTES];
        out[0..8].copy_from_slice(&self.dirfd.to_le_bytes());
        out[8..16].copy_from_slice(&self.flags.to_le_bytes());
        out[16..24].copy_from_slice(&self.mode.to_le_bytes());
        out[24] = self.path.len() as u8;
        out[25..25 + self.path.len()].copy_from_slice(self.path);
        Some((out, VFS_OPENAT_INLINE_PATH_HEADER_BYTES + self.path.len()))
    }

    pub fn decode(bytes: &'a [u8]) -> Option<Self> {
        if bytes.len() < VFS_OPENAT_INLINE_PATH_HEADER_BYTES {
            return None;
        }
        let path_len = bytes[24] as usize;
        if path_len == 0 || path_len > VFS_OPENAT_INLINE_PATH_MAX {
            return None;
        }
        let total = VFS_OPENAT_INLINE_PATH_HEADER_BYTES + path_len;
        if bytes.len() < total {
            return None;
        }
        let mut dirfd = [0u8; 8];
        let mut flags = [0u8; 8];
        let mut mode = [0u8; 8];
        dirfd.copy_from_slice(&bytes[0..8]);
        flags.copy_from_slice(&bytes[8..16]);
        mode.copy_from_slice(&bytes[16..24]);
        Some(Self {
            dirfd: u64::from_le_bytes(dirfd),
            flags: u64::from_le_bytes(flags),
            mode: u64::from_le_bytes(mode),
            path: &bytes[25..25 + path_len],
        })
    }
}

// ── VFS_OP_MOUNT_REGISTER ────────────────────────────────────────────────────

/// Maximum byte length of a mount-register prefix in the wire payload.
/// Matches `VFS_INLINE_PATH_MAX`; the server normalizes and appends `/`.
pub const VFS_MOUNT_REGISTER_PREFIX_MAX: usize = 96;

/// Byte offset at which the inline prefix starts in the request payload.
pub const VFS_MOUNT_REGISTER_HEADER_BYTES: usize = 17; // 8 + 8 + 1

/// Maximum total byte length of a `MountRegisterArgs` payload.
pub const VFS_MOUNT_REGISTER_MAX_BYTES: usize =
    VFS_MOUNT_REGISTER_HEADER_BYTES + VFS_MOUNT_REGISTER_PREFIX_MAX;

// Reply status codes embedded in the 4-byte LE payload of the reply message.
pub const VFS_MOUNT_STATUS_OK: u32 = 0;
pub const VFS_MOUNT_STATUS_ERR_DUPLICATE: u32 = 1;
pub const VFS_MOUNT_STATUS_ERR_FULL: u32 = 2;
pub const VFS_MOUNT_STATUS_ERR_INVALID_CAP: u32 = 3;
pub const VFS_MOUNT_STATUS_ERR_INVALID_PREFIX: u32 = 4;
/// VFS-CORRECT1B: the caller has no mount-administration authority. Every `VFS_OP_MOUNT_REGISTER`
/// (the retired numeric-capability form) gets this, as does a commit when VFS has no admin
/// endpoint.
pub const VFS_MOUNT_STATUS_ERR_PERMISSION: u32 = 5;
/// VFS-CORRECT1B: no mount staged through the admin endpoint matches this commit's sender and
/// prefix.
pub const VFS_MOUNT_STATUS_ERR_NOT_STAGED: u32 = 6;
/// VFS-CORRECT1B: the registration handshake with the staged backend endpoint failed: the kernel
/// refused the call (wrong object kind, no SEND right, stale generation), or the backend gave no
/// valid completion.
pub const VFS_MOUNT_STATUS_ERR_BACKEND: u32 = 7;
/// VFS-CORRECT1B: the flags carry a bit VFS does not support.
pub const VFS_MOUNT_STATUS_ERR_UNSUPPORTED_FLAGS: u32 = 8;

/// VFS-CORRECT1B — the one supported mount flag: the mount is read-only.
pub const VFS_MOUNT_FLAG_READONLY: u64 = 1;
/// Every flag bit VFS accepts; any other bit refuses the commit.
pub const VFS_MOUNT_FLAGS_SUPPORTED: u64 = VFS_MOUNT_FLAG_READONLY;

/// Header bytes of a [`MountStageArgs`] payload: flags (8), sender-local cap (8), prefix length (1).
pub const VFS_MOUNT_STAGE_HEADER_BYTES: usize = 17;
/// Maximum byte length of a [`MountStageArgs`] payload.
pub const VFS_MOUNT_STAGE_MAX_BYTES: usize =
    VFS_MOUNT_STAGE_HEADER_BYTES + VFS_MOUNT_REGISTER_PREFIX_MAX;

/// VFS-CORRECT1B — wire layout of a `VFS_OP_MOUNT_STAGE` payload (the backend endpoint itself
/// travels as the message's transferred capability, never in the payload).
///
/// ```text
/// offset  size  field
/// ------  ----  -----
///      0     8  flags              LE u64 — VFS_MOUNT_FLAG_* bits
///      8     8  sender_local_cap   LE u64 — the administrator's OWN slot for the backend
///                                  endpoint, for the record only: VFS logs it and never
///                                  resolves it (it names nothing in VFS's CNode)
///     16     1  prefix_len         1..=96
///     17     N  prefix             raw path bytes
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MountStageArgs<'a> {
    pub flags: u64,
    pub sender_local_cap: u64,
    pub prefix: &'a [u8],
}

impl<'a> MountStageArgs<'a> {
    pub fn encode(self) -> Option<([u8; VFS_MOUNT_STAGE_MAX_BYTES], usize)> {
        if self.prefix.is_empty() || self.prefix.len() > VFS_MOUNT_REGISTER_PREFIX_MAX {
            return None;
        }
        let mut out = [0u8; VFS_MOUNT_STAGE_MAX_BYTES];
        out[0..8].copy_from_slice(&self.flags.to_le_bytes());
        out[8..16].copy_from_slice(&self.sender_local_cap.to_le_bytes());
        out[16] = self.prefix.len() as u8;
        out[17..17 + self.prefix.len()].copy_from_slice(self.prefix);
        Some((out, VFS_MOUNT_STAGE_HEADER_BYTES + self.prefix.len()))
    }

    /// Exact decode: the payload is the header plus exactly `prefix_len` prefix bytes.
    pub fn decode(bytes: &'a [u8]) -> Option<Self> {
        if bytes.len() < VFS_MOUNT_STAGE_HEADER_BYTES {
            return None;
        }
        let prefix_len = bytes[16] as usize;
        if prefix_len == 0
            || prefix_len > VFS_MOUNT_REGISTER_PREFIX_MAX
            || bytes.len() != VFS_MOUNT_STAGE_HEADER_BYTES + prefix_len
        {
            return None;
        }
        Some(Self {
            flags: u64::from_le_bytes(bytes[0..8].try_into().ok()?),
            sender_local_cap: u64::from_le_bytes(bytes[8..16].try_into().ok()?),
            prefix: &bytes[17..17 + prefix_len],
        })
    }
}

/// Wire layout of a `VFS_OP_MOUNT_REGISTER` request payload.
///
/// ```text
/// offset  size  field
/// ------  ----  -----
///      0     8  backend_send_cap   LE u64 — capability to backend service
///      8     8  flags              LE u64 — mount flags (0 = none)
///     16     1  prefix_len         byte count of the inline prefix (1..=96)
///     17     N  prefix             raw path bytes, N = prefix_len
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MountRegisterArgs<'a> {
    pub backend_send_cap: u64,
    pub flags: u64,
    pub prefix: &'a [u8],
}

impl<'a> MountRegisterArgs<'a> {
    pub fn encode(self) -> Option<([u8; VFS_MOUNT_REGISTER_MAX_BYTES], usize)> {
        if self.prefix.is_empty() || self.prefix.len() > VFS_MOUNT_REGISTER_PREFIX_MAX {
            return None;
        }
        let mut out = [0u8; VFS_MOUNT_REGISTER_MAX_BYTES];
        out[0..8].copy_from_slice(&self.backend_send_cap.to_le_bytes());
        out[8..16].copy_from_slice(&self.flags.to_le_bytes());
        out[16] = self.prefix.len() as u8;
        out[17..17 + self.prefix.len()].copy_from_slice(self.prefix);
        Some((out, VFS_MOUNT_REGISTER_HEADER_BYTES + self.prefix.len()))
    }

    pub fn decode(bytes: &'a [u8]) -> Option<Self> {
        if bytes.len() < VFS_MOUNT_REGISTER_HEADER_BYTES {
            return None;
        }
        let prefix_len = bytes[16] as usize;
        if prefix_len == 0 || prefix_len > VFS_MOUNT_REGISTER_PREFIX_MAX {
            return None;
        }
        let total = VFS_MOUNT_REGISTER_HEADER_BYTES + prefix_len;
        if bytes.len() < total {
            return None;
        }
        let mut cap_bytes = [0u8; 8];
        let mut flags_bytes = [0u8; 8];
        cap_bytes.copy_from_slice(&bytes[0..8]);
        flags_bytes.copy_from_slice(&bytes[8..16]);
        Some(Self {
            backend_send_cap: u64::from_le_bytes(cap_bytes),
            flags: u64::from_le_bytes(flags_bytes),
            prefix: &bytes[17..17 + prefix_len],
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadWriteArgs {
    pub fd: u64,
    pub buf_ptr: u64,
    pub len: u64,
}

impl ReadWriteArgs {
    pub const VERSION: u16 = VFS_CODEC_V1_VERSION;

    pub const fn new(fd: u64, buf_ptr: u64, len: u64) -> Self {
        Self { fd, buf_ptr, len }
    }

    pub const fn encode(self) -> [u8; VfsV1Args::ENCODED_LEN] {
        VfsV1Args::new(self.fd, self.buf_ptr, self.len, 0).encode()
    }

    pub fn decode(payload: &[u8]) -> Result<Self, VfsCodecError> {
        let args = VfsV1Args::decode(payload)?;
        Ok(Self::new(args.arg0, args.arg1, args.arg2))
    }
}

/// Header bytes in a helper-only inline write request.
pub const VFS_WRITE_INLINE_HEADER_BYTES: usize = 32;
/// Maximum exact write bytes carried in one 128-byte service IPC message.
pub const VFS_WRITE_INLINE_MAX_BYTES: usize = 128 - VFS_WRITE_INLINE_HEADER_BYTES;

/// Helper-only exact-byte write request. This does not replace the live length-only write opcode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VfsWriteInlineRequest<'a> {
    pub fd: u64,
    pub file_offset: u64,
    pub request_id: u64,
    pub flags: u32,
    pub bytes: &'a [u8],
}

impl<'a> VfsWriteInlineRequest<'a> {
    pub const MAX_BYTES: usize = VFS_WRITE_INLINE_MAX_BYTES;

    pub fn encode(self) -> Result<([u8; 128], usize), VfsCodecError> {
        self.validate()?;
        let mut out = [0u8; 128];
        out[0..8].copy_from_slice(&self.fd.to_le_bytes());
        out[8..16].copy_from_slice(&self.file_offset.to_le_bytes());
        out[16..24].copy_from_slice(&self.request_id.to_le_bytes());
        out[24..28].copy_from_slice(&self.flags.to_le_bytes());
        out[28..32].copy_from_slice(&(self.bytes.len() as u32).to_le_bytes());
        out[32..32 + self.bytes.len()].copy_from_slice(self.bytes);
        Ok((out, VFS_WRITE_INLINE_HEADER_BYTES + self.bytes.len()))
    }

    pub fn decode(payload: &'a [u8]) -> Result<Self, VfsCodecError> {
        if payload.len() < VFS_WRITE_INLINE_HEADER_BYTES {
            return Err(VfsCodecError::Malformed);
        }
        let data_len = decode_u32_at(payload, 28)? as usize;
        if data_len == 0 || data_len > VFS_WRITE_INLINE_MAX_BYTES {
            return Err(VfsCodecError::InvalidDescriptor);
        }
        if payload.len() != VFS_WRITE_INLINE_HEADER_BYTES + data_len {
            return Err(VfsCodecError::Malformed);
        }
        let value = Self {
            fd: decode_u64_at(payload, 0)?,
            file_offset: decode_u64_at(payload, 8)?,
            request_id: decode_u64_at(payload, 16)?,
            flags: decode_u32_at(payload, 24)?,
            bytes: &payload[32..],
        };
        value.validate()?;
        Ok(value)
    }

    pub fn validate(self) -> Result<(), VfsCodecError> {
        if self.request_id == 0 || self.bytes.is_empty() {
            return Err(VfsCodecError::InvalidDescriptor);
        }
        if self.bytes.len() > VFS_WRITE_INLINE_MAX_BYTES {
            return Err(VfsCodecError::InvalidDescriptor);
        }
        validate_write_flags(self.flags, self.file_offset)
    }
}

fn validate_write_flags(flags: u32, file_offset: u64) -> Result<(), VfsCodecError> {
    if flags & !VFS_SHARED_IO_F_KNOWN != 0 {
        return Err(VfsCodecError::UnsupportedFlags);
    }
    if flags & VFS_SHARED_IO_F_CURRENT_OFFSET != 0 && file_offset != 0 {
        return Err(VfsCodecError::Malformed);
    }
    Ok(())
}

/// Shared-I/O capability bits advertised by a future VFS/filesystem handshake.
/// FS-11 defines the wire model only; no live endpoint advertises either bit.
pub const VFS_SHARED_IO_CAP_READ_SHARED_REPLY: u32 = 1 << 0;
pub const VFS_SHARED_IO_CAP_WRITE_SHARED_REQUEST: u32 = 1 << 1;
pub const VFS_SHARED_IO_CAP_KNOWN: u32 =
    VFS_SHARED_IO_CAP_READ_SHARED_REPLY | VFS_SHARED_IO_CAP_WRITE_SHARED_REQUEST;

/// Request uses the open file description's current offset. When set, `file_offset` must be zero.
pub const VFS_SHARED_IO_F_CURRENT_OFFSET: u32 = 1 << 0;
/// Requester permits the endpoint to fall back to the existing inline protocol.
pub const VFS_SHARED_IO_F_ALLOW_INLINE_FALLBACK: u32 = 1 << 1;
pub const VFS_SHARED_IO_F_KNOWN: u32 =
    VFS_SHARED_IO_F_CURRENT_OFFSET | VFS_SHARED_IO_F_ALLOW_INLINE_FALLBACK;

/// The filesystem server may read, but must not mutate, the shared object.
pub const VFS_SHARED_BUFFER_FS_READ: u32 = 1 << 0;
/// The filesystem server may write the shared object for a read reply.
pub const VFS_SHARED_BUFFER_FS_WRITE: u32 = 1 << 1;
pub const VFS_SHARED_BUFFER_ACCESS_KNOWN: u32 =
    VFS_SHARED_BUFFER_FS_READ | VFS_SHARED_BUFFER_FS_WRITE;

pub const VFS_SHARED_IO_STATUS_OK: u32 = 0;
pub const VFS_SHARED_IO_STATUS_INVALID_DESCRIPTOR: u32 = 1;
pub const VFS_SHARED_IO_STATUS_PERMISSION: u32 = 2;
pub const VFS_SHARED_IO_STATUS_BACKEND: u32 = 3;
pub const VFS_SHARED_IO_STATUS_CANCELLED: u32 = 4;
pub const VFS_SHARED_IO_STATUS_UNSUPPORTED: u32 = 5;

/// Helper-only placeholder for a future userspace-visible MemoryObject transfer.
///
/// `object_handle` and `object_generation` are opaque correlation fields. They are not kernel
/// capability slots and FS-11 does not define how they are transferred, mapped, or revoked.
/// Live code must validate the actual object size and rights after a future transfer primitive
/// resolves this descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VfsSharedBufferDescriptor {
    pub object_handle: u64,
    pub object_generation: u64,
    pub buffer_offset: u64,
    pub buffer_len: u64,
    pub access: u32,
}

impl VfsSharedBufferDescriptor {
    pub const ENCODED_LEN: usize = 40;

    pub const fn new(
        object_handle: u64,
        object_generation: u64,
        buffer_offset: u64,
        buffer_len: u64,
        access: u32,
    ) -> Self {
        Self {
            object_handle,
            object_generation,
            buffer_offset,
            buffer_len,
            access,
        }
    }

    pub fn validate(self, required_access: u32, requested_len: u64) -> Result<(), VfsCodecError> {
        if self.object_handle == 0
            || self.object_generation == 0
            || requested_len == 0
            || self.buffer_len < requested_len
        {
            return Err(VfsCodecError::InvalidDescriptor);
        }
        if self.access & !VFS_SHARED_BUFFER_ACCESS_KNOWN != 0 {
            return Err(VfsCodecError::UnsupportedFlags);
        }
        if self.access != required_access {
            return Err(VfsCodecError::PermissionMismatch);
        }
        self.buffer_offset
            .checked_add(self.buffer_len)
            .ok_or(VfsCodecError::RangeOverflow)?;
        Ok(())
    }

    fn encode_into(self, out: &mut [u8]) {
        out[0..8].copy_from_slice(&self.object_handle.to_le_bytes());
        out[8..16].copy_from_slice(&self.object_generation.to_le_bytes());
        out[16..24].copy_from_slice(&self.buffer_offset.to_le_bytes());
        out[24..32].copy_from_slice(&self.buffer_len.to_le_bytes());
        out[32..36].copy_from_slice(&self.access.to_le_bytes());
        // bytes 36..40 are reserved and remain zero
    }

    fn decode_from(bytes: &[u8]) -> Result<Self, VfsCodecError> {
        if bytes.len() != Self::ENCODED_LEN || bytes[36..40] != [0; 4] {
            return Err(VfsCodecError::Malformed);
        }
        Ok(Self {
            object_handle: decode_u64_at(bytes, 0)?,
            object_generation: decode_u64_at(bytes, 8)?,
            buffer_offset: decode_u64_at(bytes, 16)?,
            buffer_len: decode_u64_at(bytes, 24)?,
            access: decode_u32_at(bytes, 32)?,
        })
    }
}

macro_rules! shared_request {
    ($name:ident, $required_access:expr) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct $name {
            pub fd: u64,
            pub file_offset: u64,
            pub requested_len: u64,
            pub request_id: u64,
            pub flags: u32,
            pub buffer: VfsSharedBufferDescriptor,
        }

        impl $name {
            pub const ENCODED_LEN: usize = 80;

            pub fn validate(self) -> Result<(), VfsCodecError> {
                if self.request_id == 0 {
                    return Err(VfsCodecError::InvalidDescriptor);
                }
                validate_write_flags(self.flags, self.file_offset)?;
                self.buffer.validate($required_access, self.requested_len)
            }

            pub fn encode(self) -> Result<[u8; Self::ENCODED_LEN], VfsCodecError> {
                self.validate()?;
                let mut out = [0u8; Self::ENCODED_LEN];
                out[0..8].copy_from_slice(&self.fd.to_le_bytes());
                out[8..16].copy_from_slice(&self.file_offset.to_le_bytes());
                out[16..24].copy_from_slice(&self.requested_len.to_le_bytes());
                out[24..32].copy_from_slice(&self.request_id.to_le_bytes());
                out[32..36].copy_from_slice(&self.flags.to_le_bytes());
                // bytes 36..40 are reserved and remain zero
                self.buffer.encode_into(&mut out[40..80]);
                Ok(out)
            }

            pub fn decode(payload: &[u8]) -> Result<Self, VfsCodecError> {
                if payload.len() != Self::ENCODED_LEN || payload[36..40] != [0; 4] {
                    return Err(VfsCodecError::Malformed);
                }
                let value = Self {
                    fd: decode_u64_at(payload, 0)?,
                    file_offset: decode_u64_at(payload, 8)?,
                    requested_len: decode_u64_at(payload, 16)?,
                    request_id: decode_u64_at(payload, 24)?,
                    flags: decode_u32_at(payload, 32)?,
                    buffer: VfsSharedBufferDescriptor::decode_from(&payload[40..80])?,
                };
                value.validate()?;
                Ok(value)
            }
        }
    };
}

shared_request!(VfsReadSharedRequest, VFS_SHARED_BUFFER_FS_WRITE);
shared_request!(VfsWriteSharedRequest, VFS_SHARED_BUFFER_FS_READ);

macro_rules! shared_reply {
    ($name:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct $name {
            pub request_id: u64,
            pub bytes_completed: u64,
            pub status: u32,
            pub flags: u32,
        }

        impl $name {
            pub const ENCODED_LEN: usize = 24;

            pub fn encode(self) -> Result<[u8; Self::ENCODED_LEN], VfsCodecError> {
                if self.flags != 0 {
                    return Err(VfsCodecError::UnsupportedFlags);
                }
                let mut out = [0u8; Self::ENCODED_LEN];
                out[0..8].copy_from_slice(&self.request_id.to_le_bytes());
                out[8..16].copy_from_slice(&self.bytes_completed.to_le_bytes());
                out[16..20].copy_from_slice(&self.status.to_le_bytes());
                out[20..24].copy_from_slice(&self.flags.to_le_bytes());
                Ok(out)
            }

            pub fn decode(payload: &[u8]) -> Result<Self, VfsCodecError> {
                if payload.len() != Self::ENCODED_LEN {
                    return Err(VfsCodecError::Malformed);
                }
                let value = Self {
                    request_id: decode_u64_at(payload, 0)?,
                    bytes_completed: decode_u64_at(payload, 8)?,
                    status: decode_u32_at(payload, 16)?,
                    flags: decode_u32_at(payload, 20)?,
                };
                if value.flags != 0 {
                    return Err(VfsCodecError::UnsupportedFlags);
                }
                Ok(value)
            }
        }
    };
}

shared_reply!(VfsReadSharedReply);
shared_reply!(VfsWriteSharedReply);
shared_reply!(VfsWriteInlineReply);

fn decode_u64_at(bytes: &[u8], offset: usize) -> Result<u64, VfsCodecError> {
    let input = bytes
        .get(offset..offset + 8)
        .ok_or(VfsCodecError::Malformed)?;
    let mut value = [0u8; 8];
    value.copy_from_slice(input);
    Ok(u64::from_le_bytes(value))
}

fn decode_u32_at(bytes: &[u8], offset: usize) -> Result<u32, VfsCodecError> {
    let input = bytes
        .get(offset..offset + 4)
        .ok_or(VfsCodecError::Malformed)?;
    let mut value = [0u8; 4];
    value.copy_from_slice(input);
    Ok(u32::from_le_bytes(value))
}

/// Wire format for VFS_OP_READ_BULK requests (fits in 32 bytes).
///
/// Layout (32 bytes, LE):
/// ```text
/// offset  size  field
///      0     8  fd              file descriptor
///      8     8  requested_len   bytes to read (≤4096)
///     16     8  offset          byte offset in file (absolute)
///     24     8  dst_ptr         caller's VA for transfer buffer
///                               (Phase 2B: PM passes its bulk_buf address here;
///                                was "reserved=0" before Phase 2B — wire-compatible)
/// ```
///
/// Legacy transfer-buffer bulk-read args. This opcode drove kernel syscall NR 27
/// (InitramfsReadChunk), removed in Stage 197A; `initramfs_srv` now declines
/// `VFS_OP_READ_BULK`. The `MemoryObject` capability-grant zero-copy path
/// (`VFS_OP_FILE_GRANT_RO` + `SpawnFromMemoryObject`) is the mandatory ELF-load path. The
/// struct is retained for wire/codec completeness and its unit tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BulkReadArgs {
    pub fd: u64,
    pub requested_len: u64,
    pub offset: u64,
    /// Phase 2B: caller's destination buffer VA (was reserved=0 before Phase 2B).
    /// Wire-compatible with prior encoding (reserved field promoted to named field).
    pub dst_ptr: u64,
}

impl BulkReadArgs {
    pub const fn new(fd: u64, requested_len: u64, offset: u64) -> Self {
        Self {
            fd,
            requested_len,
            offset,
            dst_ptr: 0,
        }
    }

    pub const fn new_with_dst(fd: u64, requested_len: u64, offset: u64, dst_ptr: u64) -> Self {
        Self {
            fd,
            requested_len,
            offset,
            dst_ptr,
        }
    }

    pub const fn encode(self) -> [u8; VfsV1Args::ENCODED_LEN] {
        VfsV1Args::new(self.fd, self.requested_len, self.offset, self.dst_ptr).encode()
    }

    pub fn decode(payload: &[u8]) -> Result<Self, VfsCodecError> {
        let args = VfsV1Args::decode(payload)?;
        Ok(Self {
            fd: args.arg0,
            requested_len: args.arg1,
            offset: args.arg2,
            dst_ptr: args.arg3,
        })
    }
}

/// Reply payload for VFS_OP_READ_BULK (12 bytes).
///
/// Layout:
/// ```text
/// offset  size  field
///      0     8  copied_len  bytes actually copied into caller's buffer
///      8     1  eof         1 = end of file reached, 0 = more data available
///      9     3  pad         reserved, zero
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BulkReadReply {
    pub copied_len: u64,
    pub eof: bool,
}

impl BulkReadReply {
    pub const ENCODED_LEN: usize = 12;

    pub fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut out = [0u8; Self::ENCODED_LEN];
        out[0..8].copy_from_slice(&self.copied_len.to_le_bytes());
        out[8] = if self.eof { 1 } else { 0 };
        out
    }

    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.len() < Self::ENCODED_LEN {
            return None;
        }
        let mut b = [0u8; 8];
        b.copy_from_slice(&payload[0..8]);
        let copied_len = u64::from_le_bytes(b);
        let eof = payload[8] != 0;
        Some(Self { copied_len, eof })
    }
}

/// Wire format for VFS_OP_FILE_GRANT_RO requests (32 bytes, 4 × u64 LE).
///
/// Phase 3A: requests a read-only MemoryObject cap for the file referenced by `fd`.
/// `flags`, `offset`, `len` are reserved for future use and must be 0 in Phase 3A.
///
/// Layout:
/// ```text
/// offset  size  field
///      0     8  fd       file descriptor (already opened by caller)
///      8     8  flags    reserved — must be 0
///     16     8  offset   reserved — must be 0 (full-file grant only in Phase 3A)
///     24     8  len      reserved — must be 0 (full-file grant only in Phase 3A)
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileGrantRoArgs {
    pub fd: u64,
    pub flags: u64,
    pub offset: u64,
    pub len: u64,
}

impl FileGrantRoArgs {
    pub const fn new(fd: u64) -> Self {
        Self {
            fd,
            flags: 0,
            offset: 0,
            len: 0,
        }
    }

    pub const fn encode(self) -> [u8; VfsV1Args::ENCODED_LEN] {
        VfsV1Args::new(self.fd, self.flags, self.offset, self.len).encode()
    }

    pub fn decode(payload: &[u8]) -> Result<Self, VfsCodecError> {
        let args = VfsV1Args::decode(payload)?;
        Ok(Self {
            fd: args.arg0,
            flags: args.arg1,
            offset: args.arg2,
            len: args.arg3,
        })
    }
}

/// Reply payload for VFS_OP_FILE_GRANT_RO (12 bytes).
///
/// The reply MESSAGE also carries a transferred MemoryObject cap via FLAG_CAP_TRANSFER.
/// The payload contains the file length for convenience so the receiver does not need
/// to stat the file separately.
///
/// Layout:
/// ```text
/// offset  size  field
///      0     8  file_len  exact file data length in bytes (u64 LE)
///      8     4  status    0=ok, non-zero=error (u32 LE)
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileGrantRoReply {
    pub file_len: u64,
    pub status: u32,
}

impl FileGrantRoReply {
    pub const ENCODED_LEN: usize = 12;

    pub fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut out = [0u8; Self::ENCODED_LEN];
        out[0..8].copy_from_slice(&self.file_len.to_le_bytes());
        out[8..12].copy_from_slice(&self.status.to_le_bytes());
        out
    }

    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.len() < Self::ENCODED_LEN {
            return None;
        }
        let mut b8 = [0u8; 8];
        let mut b4 = [0u8; 4];
        b8.copy_from_slice(&payload[0..8]);
        b4.copy_from_slice(&payload[8..12]);
        Some(Self {
            file_len: u64::from_le_bytes(b8),
            status: u32::from_le_bytes(b4),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VfsV1Args {
    pub arg0: u64,
    pub arg1: u64,
    pub arg2: u64,
    pub arg3: u64,
}

impl VfsV1Args {
    pub const VERSION: u16 = VFS_CODEC_V1_VERSION;
    pub const ENCODED_LEN: usize = 32;

    pub const fn new(arg0: u64, arg1: u64, arg2: u64, arg3: u64) -> Self {
        Self {
            arg0,
            arg1,
            arg2,
            arg3,
        }
    }

    pub const fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut payload = [0u8; Self::ENCODED_LEN];
        let values = [self.arg0, self.arg1, self.arg2, self.arg3];
        let mut idx = 0;
        while idx < values.len() {
            let bytes = values[idx].to_le_bytes();
            let mut offset = 0;
            while offset < 8 {
                payload[idx * 8 + offset] = bytes[offset];
                offset += 1;
            }
            idx += 1;
        }
        payload
    }

    pub fn decode(payload: &[u8]) -> Result<Self, VfsCodecError> {
        if payload.len() != Self::ENCODED_LEN {
            return Err(VfsCodecError::Malformed);
        }
        let mut values = [0u64; 4];
        let mut idx = 0;
        while idx < values.len() {
            let start = idx * 8;
            let end = start + 8;
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(&payload[start..end]);
            values[idx] = u64::from_le_bytes(bytes);
            idx += 1;
        }
        Ok(Self::new(values[0], values[1], values[2], values[3]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vfs_v1_roundtrip() {
        let args = VfsV1Args::new(1, 2, 3, 4);
        let enc = args.encode();
        assert_eq!(VfsV1Args::decode(&enc), Ok(args));
    }

    #[test]
    fn vfs_v1_rejects_non_exact_payload_lengths() {
        let short = [0u8; VfsV1Args::ENCODED_LEN - 1];
        assert_eq!(VfsV1Args::decode(&short), Err(VfsCodecError::Malformed));

        let long = [0u8; VfsV1Args::ENCODED_LEN + 1];
        assert_eq!(VfsV1Args::decode(&long), Err(VfsCodecError::Malformed));
    }

    #[test]
    fn vfs_v1_constants_are_stable() {
        assert_eq!(VFS_SERVER_ABI_VERSION, 1);
        assert_eq!(VFS_CODEC_V1_VERSION, 1);
        assert_eq!(VfsV1Args::VERSION, VFS_CODEC_V1_VERSION);
        assert_eq!(VfsV1Args::ENCODED_LEN, 32);
        assert_eq!(ReadWriteArgs::VERSION, VFS_CODEC_V1_VERSION);
        assert_eq!(VFS_OP_OPENAT, 10);
        assert_eq!(VFS_OP_READ, 12);
    }

    #[test]
    fn typed_vfs_wrappers_roundtrip_via_frozen_codec() {
        let rw = ReadWriteArgs::new(7, 8, 9);
        assert_eq!(ReadWriteArgs::decode(&rw.encode()), Ok(rw));
    }

    #[test]
    fn openat_inline_path_roundtrip() {
        let (encoded, len) = OpenAtInlinePath {
            dirfd: 1,
            flags: 2,
            mode: 3,
            path: b"/initramfs/boot-marker",
        }
        .encode()
        .expect("encode");
        let decoded = OpenAtInlinePath::decode(&encoded[..len]).expect("decode");
        assert_eq!(decoded.dirfd, 1);
        assert_eq!(decoded.flags, 2);
        assert_eq!(decoded.mode, 3);
        assert_eq!(decoded.path, b"/initramfs/boot-marker");
    }

    #[test]
    fn statx_inline_path_roundtrip() {
        let (encoded, len) = StatxInlinePath {
            dirfd: 4,
            flags: 5,
            mask_or_buf: 6,
            path: b"/initramfs/vfs",
        }
        .encode()
        .expect("encode");
        let decoded = StatxInlinePath::decode(&encoded[..len]).expect("decode");
        assert_eq!(decoded.dirfd, 4);
        assert_eq!(decoded.flags, 5);
        assert_eq!(decoded.mask_or_buf, 6);
        assert_eq!(decoded.path, b"/initramfs/vfs");
    }

    #[test]
    fn vfs_v1_golden_vector_is_stable() {
        let args = VfsV1Args::new(
            0x0102_0304_0506_0708,
            0x1112_1314_1516_1718,
            0x2122_2324_2526_2728,
            0x3132_3334_3536_3738,
        );
        let expected = [
            0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, // arg0 LE
            0x18, 0x17, 0x16, 0x15, 0x14, 0x13, 0x12, 0x11, // arg1 LE
            0x28, 0x27, 0x26, 0x25, 0x24, 0x23, 0x22, 0x21, // arg2 LE
            0x38, 0x37, 0x36, 0x35, 0x34, 0x33, 0x32, 0x31, // arg3 LE
        ];
        assert_eq!(args.encode(), expected);
        assert_eq!(VfsV1Args::decode(&expected), Ok(args));
    }

    #[test]
    fn mount_register_args_roundtrip() {
        let args = MountRegisterArgs {
            backend_send_cap: 0xDEAD_BEEF_0000_0001,
            flags: 0,
            prefix: b"/initramfs/",
        };
        let (encoded, len) = args.encode().expect("encode");
        let decoded = MountRegisterArgs::decode(&encoded[..len]).expect("decode");
        assert_eq!(decoded.backend_send_cap, args.backend_send_cap);
        assert_eq!(decoded.flags, 0);
        assert_eq!(decoded.prefix, b"/initramfs/");
    }

    #[test]
    fn mount_register_args_golden_vector_is_stable() {
        // cap=0x0102030405060708, flags=0, prefix=b"/dev/"
        let args = MountRegisterArgs {
            backend_send_cap: 0x0102_0304_0506_0708,
            flags: 0,
            prefix: b"/dev/",
        };
        let (encoded, len) = args.encode().expect("encode");
        assert_eq!(len, 22); // 17 header + 5 prefix bytes
        // bytes 0-7: cap LE
        assert_eq!(
            &encoded[0..8],
            &[0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01]
        );
        // bytes 8-15: flags LE (zero)
        assert_eq!(&encoded[8..16], &[0u8; 8]);
        // byte 16: prefix_len = 5
        assert_eq!(encoded[16], 5);
        // bytes 17-21: b"/dev/"
        assert_eq!(&encoded[17..22], b"/dev/");
    }

    #[test]
    fn mount_register_args_rejects_empty_prefix() {
        let args = MountRegisterArgs {
            backend_send_cap: 1,
            flags: 0,
            prefix: b"",
        };
        assert!(args.encode().is_none());
    }

    #[test]
    fn mount_register_args_rejects_oversized_prefix() {
        let long_prefix = [b'a'; VFS_MOUNT_REGISTER_PREFIX_MAX + 1];
        let args = MountRegisterArgs {
            backend_send_cap: 1,
            flags: 0,
            prefix: &long_prefix,
        };
        assert!(args.encode().is_none());
    }

    #[test]
    fn mount_register_args_decode_rejects_short_payload() {
        let short = [0u8; VFS_MOUNT_REGISTER_HEADER_BYTES - 1];
        assert!(MountRegisterArgs::decode(&short).is_none());
    }

    #[test]
    fn mount_register_args_decode_rejects_truncated_prefix() {
        // Build a valid encoding, then trim it
        let args = MountRegisterArgs {
            backend_send_cap: 1,
            flags: 0,
            prefix: b"/initramfs/",
        };
        let (encoded, len) = args.encode().expect("encode");
        // Remove 3 bytes from the end — prefix is now truncated
        assert!(MountRegisterArgs::decode(&encoded[..len - 3]).is_none());
    }

    #[test]
    fn mount_register_opcode_and_status_constants_are_stable() {
        assert_eq!(VFS_OP_MOUNT_REGISTER, 23);
        assert_eq!(VFS_MOUNT_STATUS_OK, 0);
        assert_eq!(VFS_MOUNT_STATUS_ERR_DUPLICATE, 1);
        assert_eq!(VFS_MOUNT_STATUS_ERR_FULL, 2);
        assert_eq!(VFS_MOUNT_STATUS_ERR_INVALID_CAP, 3);
        assert_eq!(VFS_MOUNT_STATUS_ERR_INVALID_PREFIX, 4);
    }

    // ── VFS router status code tests ─────────────────────────────────────────

    #[test]
    fn vfs_status_constants_are_frozen() {
        assert_eq!(VFS_STATUS_OK, 0);
        assert_eq!(VFS_STATUS_ERR_UNKNOWN_OP, 1);
        assert_eq!(VFS_STATUS_ERR_INVALID_PATH, 2);
        assert_eq!(VFS_STATUS_ERR_NO_MOUNT, 3);
        assert_eq!(VFS_STATUS_ERR_BAD_FD, 4);
        assert_eq!(VFS_STATUS_ERR_BACKEND, 5);
        assert_eq!(VFS_STATUS_ERR_CODEC, 6);
    }

    #[test]
    fn encode_decode_vfs_status_roundtrips_all_codes() {
        let codes = [
            VFS_STATUS_OK,
            VFS_STATUS_ERR_UNKNOWN_OP,
            VFS_STATUS_ERR_INVALID_PATH,
            VFS_STATUS_ERR_NO_MOUNT,
            VFS_STATUS_ERR_BAD_FD,
            VFS_STATUS_ERR_BACKEND,
            VFS_STATUS_ERR_CODEC,
        ];
        for &status in &codes {
            let encoded = encode_vfs_status(status);
            assert_eq!(
                decode_vfs_status(&encoded),
                Some(status),
                "roundtrip failed for status={status}"
            );
        }
    }

    #[test]
    fn decode_vfs_status_rejects_short_payload() {
        assert_eq!(decode_vfs_status(&[]), None);
        assert_eq!(decode_vfs_status(&[0u8; 1]), None);
        assert_eq!(decode_vfs_status(&[0u8; 3]), None);
        // Exactly 4 bytes succeeds.
        assert_eq!(decode_vfs_status(&[0u8; 4]), Some(0));
    }

    #[test]
    fn decode_vfs_status_reads_first_four_bytes_ignores_trailing() {
        // VFS_STATUS_ERR_BAD_FD=4 in LE, followed by noise.
        let payload = [4u8, 0, 0, 0, 0xFF, 0xFF, 0xFF];
        assert_eq!(decode_vfs_status(&payload), Some(VFS_STATUS_ERR_BAD_FD));
    }

    #[test]
    fn encode_vfs_status_is_little_endian() {
        // VFS_STATUS_ERR_INVALID_PATH = 2 → [0x02, 0x00, 0x00, 0x00]
        assert_eq!(encode_vfs_status(VFS_STATUS_ERR_INVALID_PATH), [2, 0, 0, 0]);
        // VFS_STATUS_ERR_NO_MOUNT = 3 → [0x03, 0x00, 0x00, 0x00]
        assert_eq!(encode_vfs_status(VFS_STATUS_ERR_NO_MOUNT), [3, 0, 0, 0]);
        // VFS_STATUS_ERR_BAD_FD = 4 → [0x04, 0x00, 0x00, 0x00]
        assert_eq!(encode_vfs_status(VFS_STATUS_ERR_BAD_FD), [4, 0, 0, 0]);
    }

    #[test]
    fn vfs_error_path_mapping_invariants() {
        // Path normalization / decode failures → INVALID_PATH (not NO_MOUNT)
        assert_ne!(VFS_STATUS_ERR_INVALID_PATH, VFS_STATUS_ERR_NO_MOUNT);
        // Mount miss → NO_MOUNT (not BAD_FD, the path was valid)
        assert_ne!(VFS_STATUS_ERR_NO_MOUNT, VFS_STATUS_ERR_BAD_FD);
        // Fd miss / wrong client → BAD_FD (not BACKEND)
        assert_ne!(VFS_STATUS_ERR_BAD_FD, VFS_STATUS_ERR_BACKEND);
        // Codec failure on fd-op → CODEC (distinct from BAD_FD)
        assert_ne!(VFS_STATUS_ERR_CODEC, VFS_STATUS_ERR_BAD_FD);
        // All error codes are non-zero (distinct from OK)
        for &code in &[
            VFS_STATUS_ERR_UNKNOWN_OP,
            VFS_STATUS_ERR_INVALID_PATH,
            VFS_STATUS_ERR_NO_MOUNT,
            VFS_STATUS_ERR_BAD_FD,
            VFS_STATUS_ERR_BACKEND,
            VFS_STATUS_ERR_CODEC,
        ] {
            assert_ne!(code, VFS_STATUS_OK, "error code {code} must not equal OK");
        }
    }

    // ── BulkReadArgs / BulkReadReply tests ───────────────────────────────────

    #[test]
    fn bulk_read_args_roundtrip() {
        let args = BulkReadArgs::new(7, 4096, 0);
        let enc = args.encode();
        let dec = BulkReadArgs::decode(&enc).expect("decode");
        assert_eq!(dec.fd, 7);
        assert_eq!(dec.requested_len, 4096);
        assert_eq!(dec.offset, 0);
        // new() must set dst_ptr=0 (wire-compatible with Phase 2A reserved=0).
        assert_eq!(dec.dst_ptr, 0);
    }

    #[test]
    fn bulk_read_args_new_sets_dst_ptr_zero() {
        // Phase 2A compatibility: BulkReadArgs::new() must have dst_ptr=0.
        let args = BulkReadArgs::new(3, 512, 100);
        assert_eq!(args.dst_ptr, 0);
    }

    #[test]
    fn bulk_read_args_new_with_dst_roundtrip() {
        // Phase 2B: new_with_dst encodes the PM transfer buffer VA in dst_ptr.
        let dst = 0xFFFF_0000_1000usize as u64;
        let args = BulkReadArgs::new_with_dst(5, 4096, 8192, dst);
        let enc = args.encode();
        let dec = BulkReadArgs::decode(&enc).expect("decode");
        assert_eq!(dec.fd, 5);
        assert_eq!(dec.requested_len, 4096);
        assert_eq!(dec.offset, 8192);
        assert_eq!(dec.dst_ptr, dst);
    }

    #[test]
    fn bulk_read_args_rejects_oversized_payload() {
        // BulkReadArgs uses VfsV1Args::decode which requires exactly 32 bytes.
        let short = [0u8; 16];
        assert!(BulkReadArgs::decode(&short).is_err());
    }

    #[test]
    fn bulk_read_reply_roundtrip() {
        let r = BulkReadReply {
            copied_len: 4096,
            eof: false,
        };
        let enc = r.encode();
        let dec = BulkReadReply::decode(&enc).expect("decode");
        assert_eq!(dec.copied_len, 4096);
        assert!(!dec.eof);
    }

    #[test]
    fn bulk_read_reply_eof_roundtrip() {
        let r = BulkReadReply {
            copied_len: 512,
            eof: true,
        };
        let enc = r.encode();
        let dec = BulkReadReply::decode(&enc).expect("decode");
        assert_eq!(dec.copied_len, 512);
        assert!(dec.eof);
    }

    #[test]
    fn bulk_read_reply_rejects_short_payload() {
        assert!(BulkReadReply::decode(&[0u8; 11]).is_none());
    }

    #[test]
    fn vfs_op_read_bulk_constant_is_distinct() {
        assert_ne!(VFS_OP_READ_BULK, VFS_OP_READ);
        assert_ne!(VFS_OP_READ_BULK, VFS_OP_OPENAT);
        assert_ne!(VFS_OP_READ_BULK, VFS_OP_CLOSE);
        assert_ne!(VFS_OP_READ_BULK, VFS_OP_STATX);
        assert_ne!(VFS_OP_READ_BULK, VFS_OP_MOUNT_REGISTER);
        assert_eq!(VFS_OP_READ_BULK, 24);
    }

    #[test]
    fn vfs_op_file_grant_ro_constant_is_distinct() {
        assert_eq!(VFS_OP_FILE_GRANT_RO, 25);
        assert_ne!(VFS_OP_FILE_GRANT_RO, VFS_OP_READ_BULK);
        assert_ne!(VFS_OP_FILE_GRANT_RO, VFS_OP_READ);
        assert_ne!(VFS_OP_FILE_GRANT_RO, VFS_OP_OPENAT);
    }

    #[test]
    fn file_grant_ro_args_roundtrip() {
        let args = FileGrantRoArgs::new(42);
        let enc = args.encode();
        let dec = FileGrantRoArgs::decode(&enc).expect("decode");
        assert_eq!(dec.fd, 42);
        assert_eq!(dec.flags, 0);
        assert_eq!(dec.offset, 0);
        assert_eq!(dec.len, 0);
    }

    #[test]
    fn file_grant_ro_reply_roundtrip() {
        let r = FileGrantRoReply {
            file_len: 0xDEAD_BEEF_1234,
            status: 0,
        };
        let enc = r.encode();
        let dec = FileGrantRoReply::decode(&enc).expect("decode");
        assert_eq!(dec.file_len, 0xDEAD_BEEF_1234);
        assert_eq!(dec.status, 0);
    }

    #[test]
    fn file_grant_ro_reply_error_status_roundtrip() {
        let r = FileGrantRoReply {
            file_len: 0,
            status: 5,
        };
        let enc = r.encode();
        let dec = FileGrantRoReply::decode(&enc).expect("decode");
        assert_eq!(dec.file_len, 0);
        assert_eq!(dec.status, 5);
    }

    #[test]
    fn file_grant_ro_reply_rejects_short_payload() {
        assert!(FileGrantRoReply::decode(&[0u8; 11]).is_none());
    }

    #[test]
    fn vfs_status_golden_vectors_for_each_error_path() {
        // Unknown opcode → status=1, LE [01 00 00 00]
        assert_eq!(encode_vfs_status(VFS_STATUS_ERR_UNKNOWN_OP), [1, 0, 0, 0]);
        // Invalid path  → status=2
        assert_eq!(encode_vfs_status(VFS_STATUS_ERR_INVALID_PATH), [2, 0, 0, 0]);
        // No mount      → status=3
        assert_eq!(encode_vfs_status(VFS_STATUS_ERR_NO_MOUNT), [3, 0, 0, 0]);
        // Bad fd        → status=4
        assert_eq!(encode_vfs_status(VFS_STATUS_ERR_BAD_FD), [4, 0, 0, 0]);
        // Backend error → status=5
        assert_eq!(encode_vfs_status(VFS_STATUS_ERR_BACKEND), [5, 0, 0, 0]);
        // Codec error   → status=6
        assert_eq!(encode_vfs_status(VFS_STATUS_ERR_CODEC), [6, 0, 0, 0]);
    }
    fn read_shared_request() -> VfsReadSharedRequest {
        VfsReadSharedRequest {
            fd: 7,
            file_offset: 0,
            requested_len: 4096,
            request_id: 0x1122_3344,
            flags: VFS_SHARED_IO_F_CURRENT_OFFSET | VFS_SHARED_IO_F_ALLOW_INLINE_FALLBACK,
            buffer: VfsSharedBufferDescriptor::new(9, 3, 8192, 4096, VFS_SHARED_BUFFER_FS_WRITE),
        }
    }

    fn write_shared_request() -> VfsWriteSharedRequest {
        VfsWriteSharedRequest {
            fd: 8,
            file_offset: 64,
            requested_len: 512,
            request_id: 0x5566_7788,
            flags: 0,
            buffer: VfsSharedBufferDescriptor::new(10, 4, 128, 1024, VFS_SHARED_BUFFER_FS_READ),
        }
    }

    #[test]
    fn shared_read_request_and_reply_roundtrip() {
        let request = read_shared_request();
        let encoded = request.encode().expect("encode read shared request");
        assert_eq!(VfsReadSharedRequest::decode(&encoded), Ok(request));

        let reply = VfsReadSharedReply {
            request_id: request.request_id,
            bytes_completed: 2048,
            status: VFS_SHARED_IO_STATUS_OK,
            flags: 0,
        };
        let encoded = reply.encode().expect("encode read shared reply");
        assert_eq!(VfsReadSharedReply::decode(&encoded), Ok(reply));
    }

    #[test]
    fn shared_write_request_and_reply_roundtrip() {
        let request = write_shared_request();
        let encoded = request.encode().expect("encode write shared request");
        assert_eq!(VfsWriteSharedRequest::decode(&encoded), Ok(request));

        let reply = VfsWriteSharedReply {
            request_id: request.request_id,
            bytes_completed: 256,
            status: VFS_SHARED_IO_STATUS_BACKEND,
            flags: 0,
        };
        let encoded = reply.encode().expect("encode write shared reply");
        assert_eq!(VfsWriteSharedReply::decode(&encoded), Ok(reply));
    }

    #[test]
    fn shared_requests_reject_bad_lengths_overflow_flags_and_permissions() {
        let read = read_shared_request();
        let encoded = read.encode().expect("encode");
        assert_eq!(
            VfsReadSharedRequest::decode(&encoded[..encoded.len() - 1]),
            Err(VfsCodecError::Malformed)
        );

        let mut too_long = read;
        too_long.requested_len = too_long.buffer.buffer_len + 1;
        assert_eq!(too_long.encode(), Err(VfsCodecError::InvalidDescriptor));

        let mut overflow = read;
        overflow.buffer.buffer_offset = u64::MAX - 8;
        overflow.buffer.buffer_len = 16;
        overflow.requested_len = 16;
        assert_eq!(overflow.encode(), Err(VfsCodecError::RangeOverflow));

        let mut unknown_flags = read;
        unknown_flags.flags |= 1 << 31;
        assert_eq!(unknown_flags.encode(), Err(VfsCodecError::UnsupportedFlags));

        let mut wrong_permission = read;
        wrong_permission.buffer.access = VFS_SHARED_BUFFER_FS_READ;
        assert_eq!(
            wrong_permission.encode(),
            Err(VfsCodecError::PermissionMismatch)
        );

        let mut write_permission = write_shared_request();
        write_permission.buffer.access = VFS_SHARED_BUFFER_FS_WRITE;
        assert_eq!(
            write_permission.encode(),
            Err(VfsCodecError::PermissionMismatch)
        );
    }

    #[test]
    fn shared_current_offset_and_reserved_bytes_are_strict() {
        let mut request = read_shared_request();
        request.file_offset = 1;
        assert_eq!(request.encode(), Err(VfsCodecError::Malformed));

        let mut encoded = read_shared_request().encode().expect("encode");
        encoded[36] = 1;
        assert_eq!(
            VfsReadSharedRequest::decode(&encoded),
            Err(VfsCodecError::Malformed)
        );

        let reply = VfsWriteSharedReply {
            request_id: 1,
            bytes_completed: 0,
            status: VFS_SHARED_IO_STATUS_UNSUPPORTED,
            flags: 1,
        };
        assert_eq!(reply.encode(), Err(VfsCodecError::UnsupportedFlags));
    }

    #[test]
    fn shared_io_reservations_do_not_change_live_read_write_opcodes() {
        assert_eq!(VFS_OP_READ, 12);
        assert_eq!(VFS_OP_WRITE, 13);
        assert_eq!(VFS_OP_READ_SHARED_REPLY, 26);
        assert_eq!(VFS_OP_WRITE_SHARED_REQUEST, 27);
        assert_eq!(
            VFS_SHARED_IO_CAP_KNOWN,
            VFS_SHARED_IO_CAP_READ_SHARED_REPLY | VFS_SHARED_IO_CAP_WRITE_SHARED_REQUEST
        );

        let legacy = ReadWriteArgs::new(1, 2, 3);
        assert_eq!(ReadWriteArgs::decode(&legacy.encode()), Ok(legacy));
    }

    #[test]
    fn inline_write_request_and_reply_roundtrip_exact_bytes() {
        let request = VfsWriteInlineRequest {
            fd: 44,
            file_offset: 0,
            request_id: 55,
            flags: VFS_SHARED_IO_F_CURRENT_OFFSET,
            bytes: b"exact inline payload",
        };
        let (encoded, len) = request.encode().expect("encode inline write");
        assert_eq!(VfsWriteInlineRequest::decode(&encoded[..len]), Ok(request));
        let reply = VfsWriteInlineReply {
            request_id: request.request_id,
            bytes_completed: request.bytes.len() as u64,
            status: VFS_SHARED_IO_STATUS_OK,
            flags: 0,
        };
        assert_eq!(
            VfsWriteInlineReply::decode(&reply.encode().expect("encode reply")),
            Ok(reply)
        );
    }

    #[test]
    fn inline_write_rejects_empty_oversized_unknown_flags_and_bad_lengths() {
        let empty = VfsWriteInlineRequest {
            fd: 1,
            file_offset: 0,
            request_id: 1,
            flags: 0,
            bytes: b"",
        };
        assert_eq!(empty.encode(), Err(VfsCodecError::InvalidDescriptor));

        let oversized = [0u8; VFS_WRITE_INLINE_MAX_BYTES + 1];
        let request = VfsWriteInlineRequest {
            bytes: &oversized,
            ..empty
        };
        assert_eq!(request.encode(), Err(VfsCodecError::InvalidDescriptor));

        let request = VfsWriteInlineRequest {
            bytes: b"x",
            flags: 1 << 31,
            ..empty
        };
        assert_eq!(request.encode(), Err(VfsCodecError::UnsupportedFlags));

        let request = VfsWriteInlineRequest {
            bytes: b"x",
            request_id: 2,
            ..empty
        };
        let (encoded, len) = request.encode().expect("encode");
        assert_eq!(
            VfsWriteInlineRequest::decode(&encoded[..len - 1]),
            Err(VfsCodecError::Malformed)
        );
    }

    #[test]
    fn shared_write_requires_nonzero_generation_length_and_read_only_access() {
        let mut request = write_shared_request();
        request.buffer.object_generation = 0;
        assert_eq!(request.encode(), Err(VfsCodecError::InvalidDescriptor));

        let mut request = write_shared_request();
        request.requested_len = 0;
        assert_eq!(request.encode(), Err(VfsCodecError::InvalidDescriptor));

        let mut request = write_shared_request();
        request.buffer.access = VFS_SHARED_BUFFER_FS_WRITE;
        assert_eq!(request.encode(), Err(VfsCodecError::PermissionMismatch));
    }

    #[test]
    fn inline_write_opcode_is_reserved_without_changing_legacy_write() {
        assert_eq!(VFS_OP_WRITE, 13);
        assert_eq!(VFS_OP_WRITE_INLINE, 28);
        assert_eq!(VFS_WRITE_INLINE_MAX_BYTES, 96);
    }

    // ── VFS-CORRECT1A: completion codec and validator ────────────────────────────

    fn read_expect(fd: u64, requested: u64) -> VfsCompletionExpect {
        VfsCompletionExpect {
            op: VFS_OP_READ,
            fd,
            requested,
        }
    }

    fn encoded(c: VfsCompletion, data: &[u8]) -> ([u8; VFS_REPLY_PAYLOAD_MAX], usize) {
        c.encode(data).expect("encode")
    }

    #[test]
    fn vc1a_limits_follow_the_reply_and_request_layouts() {
        assert_eq!(VFS_REPLY_PAYLOAD_MAX, 128);
        assert_eq!(VFS_COMPLETION_HEADER_LEN, 24);
        assert_eq!(VFS_INLINE_READ_MAX, 128 - 24);
        assert_eq!(VFS_REQUEST_PAYLOAD_MAX, 126);
        // A READ request (32 bytes) plus NR 6's 2-byte opcode prefix fits one call.
        assert!(ReadWriteArgs::new(3, 0, 4096).encode().len() + VFS_CALL_OPCODE_PREFIX_LEN <= 128);
    }

    #[test]
    fn vc1a_completion_roundtrips_header_and_data() {
        let (buf, len) = encoded(VfsCompletion::ok(VFS_OP_READ, 3, 14), b"abc");
        assert_eq!(len, 27);
        let (c, data) = VfsCompletion::decode(&buf[..len]).expect("decode");
        assert_eq!(c, VfsCompletion::ok(VFS_OP_READ, 3, 14));
        assert_eq!(data, b"abc");
        assert_eq!(&buf[0..2], b"VC");
    }

    #[test]
    fn vc1a_encode_refuses_data_beyond_one_reply() {
        let data = [7u8; VFS_INLINE_READ_MAX + 1];
        assert!(
            VfsCompletion::ok(VFS_OP_READ, data.len() as u64, 1)
                .encode(&data)
                .is_none()
        );
        let data = [7u8; VFS_INLINE_READ_MAX];
        let (_, len) = encoded(VfsCompletion::ok(VFS_OP_READ, data.len() as u64, 1), &data);
        assert_eq!(len, VFS_REPLY_PAYLOAD_MAX);
    }

    #[test]
    fn vc1a_validate_accepts_an_exact_read() {
        let (buf, len) = encoded(VfsCompletion::ok(VFS_OP_READ, 4, 9), b"wxyz");
        assert_eq!(
            validate_vfs_completion(read_expect(9, 50), &buf[..len], false),
            Ok(VfsCompletionOutcome::Ok {
                value: 4,
                data: b"wxyz"
            })
        );
    }

    #[test]
    fn vc1a_validate_accepts_eof_and_zero_length() {
        let (buf, len) = encoded(VfsCompletion::ok(VFS_OP_READ, 0, 9), &[]);
        assert_eq!(
            validate_vfs_completion(read_expect(9, 64), &buf[..len], false),
            Ok(VfsCompletionOutcome::Ok {
                value: 0,
                data: &[]
            })
        );
        assert_eq!(
            validate_vfs_completion(read_expect(9, 0), &buf[..len], false),
            Ok(VfsCompletionOutcome::Ok {
                value: 0,
                data: &[]
            })
        );
    }

    #[test]
    fn vc1a_validate_rejects_truncated_and_foreign_payloads() {
        let (buf, len) = encoded(VfsCompletion::ok(VFS_OP_READ, 2, 9), b"hi");
        for cut in 0..VFS_COMPLETION_HEADER_LEN {
            assert_eq!(
                validate_vfs_completion(read_expect(9, 8), &buf[..cut], false),
                Err(VfsCompletionFault::Truncated)
            );
        }
        // The legacy 8-byte ReadLen reply and the router's legacy 4-byte status are not completions.
        assert_eq!(
            validate_vfs_completion(read_expect(9, 8), &64u64.to_le_bytes(), false),
            Err(VfsCompletionFault::Truncated)
        );
        let mut legacy = [0u8; 80];
        legacy[..8].copy_from_slice(&64u64.to_le_bytes());
        assert_eq!(
            validate_vfs_completion(read_expect(9, 64), &legacy, false),
            Err(VfsCompletionFault::BadMagic)
        );
        // A completion cut inside its data: count no longer matches the bytes carried.
        assert_eq!(
            validate_vfs_completion(read_expect(9, 8), &buf[..len - 1], false),
            Err(VfsCompletionFault::CountMismatch {
                count: 2,
                data_len: 1
            })
        );
    }

    #[test]
    fn vc1a_validate_rejects_inconsistent_counts() {
        // More bytes than the count.
        let mut c = VfsCompletion::ok(VFS_OP_READ, 2, 9);
        let (buf, len) = encoded(c, b"abc");
        assert_eq!(
            validate_vfs_completion(read_expect(9, 8), &buf[..len], false),
            Err(VfsCompletionFault::CountMismatch {
                count: 2,
                data_len: 3
            })
        );
        // A count with no bytes behind it (the baseline defect's shape).
        c.value = 64;
        let (buf, len) = encoded(c, &[]);
        assert_eq!(
            validate_vfs_completion(read_expect(9, 64), &buf[..len], false),
            Err(VfsCompletionFault::CountMismatch {
                count: 64,
                data_len: 0
            })
        );
        // More than the request asked for.
        let (buf, len) = encoded(VfsCompletion::ok(VFS_OP_READ, 5, 9), b"12345");
        assert_eq!(
            validate_vfs_completion(read_expect(9, 4), &buf[..len], false),
            Err(VfsCompletionFault::CountExceedsRequest {
                count: 5,
                requested: 4
            })
        );
    }

    #[test]
    fn vc1a_validate_rejects_wrong_op_and_wrong_fd() {
        let (buf, len) = encoded(VfsCompletion::ok(VFS_OP_CLOSE, 0, 9), &[]);
        assert_eq!(
            validate_vfs_completion(read_expect(9, 8), &buf[..len], false),
            Err(VfsCompletionFault::WrongOp {
                expected: VFS_OP_READ,
                got: VFS_OP_CLOSE
            })
        );
        let (buf, len) = encoded(VfsCompletion::ok(VFS_OP_READ, 1, 10), b"x");
        assert_eq!(
            validate_vfs_completion(read_expect(9, 8), &buf[..len], false),
            Err(VfsCompletionFault::WrongFd {
                expected: 9,
                got: 10
            })
        );
    }

    #[test]
    fn vc1a_validate_enforces_capability_shape() {
        let (buf, len) = encoded(VfsCompletion::ok(VFS_OP_READ, 1, 9), b"x");
        assert_eq!(
            validate_vfs_completion(read_expect(9, 8), &buf[..len], true),
            Err(VfsCompletionFault::UnexpectedCap)
        );
        let grant = VfsCompletionExpect {
            op: VFS_OP_FILE_GRANT_RO,
            fd: 9,
            requested: 0,
        };
        let (buf, len) = encoded(VfsCompletion::ok(VFS_OP_FILE_GRANT_RO, 4096, 9), &[]);
        assert_eq!(
            validate_vfs_completion(grant, &buf[..len], true),
            Ok(VfsCompletionOutcome::Ok {
                value: 4096,
                data: &[]
            })
        );
        assert_eq!(
            validate_vfs_completion(grant, &buf[..len], false),
            Err(VfsCompletionFault::MissingCap)
        );
        let (buf, len) = encoded(
            VfsCompletion::err(VFS_OP_FILE_GRANT_RO, VFS_STATUS_ERR_BAD_FD, 9),
            &[],
        );
        assert_eq!(
            validate_vfs_completion(grant, &buf[..len], true),
            Err(VfsCompletionFault::UnexpectedCap)
        );
        assert_eq!(
            validate_vfs_completion(grant, &buf[..len], false),
            Ok(VfsCompletionOutcome::Status(VFS_STATUS_ERR_BAD_FD))
        );
    }

    #[test]
    fn vc1a_validate_reports_status_and_rejects_error_payloads() {
        let (buf, len) = encoded(
            VfsCompletion::err(VFS_OP_READ, VFS_STATUS_ERR_BAD_FD, 9),
            &[],
        );
        assert_eq!(
            validate_vfs_completion(read_expect(9, 8), &buf[..len], false),
            Ok(VfsCompletionOutcome::Status(VFS_STATUS_ERR_BAD_FD))
        );
        let mut c = VfsCompletion::err(VFS_OP_READ, VFS_STATUS_ERR_BAD_FD, 9);
        c.value = 3;
        let (buf, len) = encoded(c, &[]);
        assert_eq!(
            validate_vfs_completion(read_expect(9, 8), &buf[..len], false),
            Err(VfsCompletionFault::ErrorWithValue)
        );
        let (buf, len) = encoded(
            VfsCompletion::err(VFS_OP_READ, VFS_STATUS_ERR_BAD_FD, 9),
            b"x",
        );
        assert_eq!(
            validate_vfs_completion(read_expect(9, 8), &buf[..len], false),
            Err(VfsCompletionFault::UnexpectedData)
        );
        let open = VfsCompletionExpect {
            op: VFS_OP_OPENAT,
            fd: 0,
            requested: 0,
        };
        let (buf, len) = encoded(VfsCompletion::ok(VFS_OP_OPENAT, 14, 0), b"!");
        assert_eq!(
            validate_vfs_completion(open, &buf[..len], false),
            Err(VfsCompletionFault::UnexpectedData)
        );
    }
}
