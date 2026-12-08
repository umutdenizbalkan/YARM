// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VFS-RING1 — a delegated file session's submission/completion queue pair (doc/VFS.md §3.8).
//!
//! A client that holds a delegated session (`file_session_abi`, VFS-SESSION1) may bind ONE queue
//! pair to it: a single-producer/single-consumer submission queue (SQ, client → backend) and a
//! completion queue (CQ, backend → client) in a buffer the client owns and has registered with the
//! backend (`regio_abi`'s ticketed registration, direction both). Each SQ entry names a registered
//! window range and an explicit file offset; the backend copies between the file and its own
//! mapping of the window and posts one CQ entry. A doorbell is an ordinary NR 1 message on the
//! backend's service endpoint and means only "work may exist".
//!
//! # Authority (why shared memory needs a binding)
//!
//! A direct RPC is authenticated on its own reply capability (NR 21 op 0). A queue entry has no
//! such capability, so the authority is established once, at [`RING_OP_CREATE`] (NR 6, NR 21 on
//! its reply capability), and pinned: the ring is bound to the creating process's
//! `(thread group, incarnation)`, the session's `(id, generation)` and rights, the control
//! registration's `(reg_id, generation)` and the backend's epoch. Every entry is checked against
//! that binding before it is accepted: the session must still be live with the same generation,
//! the operation's right must be held, and the window must be a live registration of the SAME
//! owner (never the ring's own control area). Nothing the client writes into the ring can change
//! the binding.
//!
//! # Index ownership and ordering (32-bit free-running indices, `entries` a power of two)
//!
//! | word | writer | reader | ordering |
//! |---|---|---|---|
//! | `sq_tail` | client | backend | client: entry stores, then RELEASE store; backend: ACQUIRE load |
//! | `sq_head` | backend | client | backend: RELEASE store after it snapshotted the entries |
//! | `cq_tail` | backend | client | backend: entry stores, then RELEASE store; client: ACQUIRE |
//! | `cq_head` | client | backend | client: RELEASE store after it read the entries |
//!
//! Slot of index `i` = `i & (entries - 1)`; counts are `tail.wrapping_sub(head)`. The backend keeps
//! its own `sq_head` and `cq_tail` and never reads them back from shared memory; it validates
//! every value it reads (`sq_tail - sq_head <= entries`, `cq_tail - cq_head <= entries`, else the
//! ring is poisoned and torn down: [`RING_REASON_POISON`]).
//!
//! # Acceptance and completion reservation
//!
//! An entry is ACCEPTED when the backend has (1) reserved a CQ slot for it
//! (`cq_tail + accepted_unposted - cq_head < entries`), (2) copied the 32-byte entry into its own
//! memory (the snapshot; the shared slot is never read again) and (3) advanced its `sq_head` past
//! it. Every accepted entry gets EXACTLY ONE CQ entry, success or refusal (a malformed or
//! unauthorized entry is accepted and refused by status). An entry the backend cannot reserve room
//! for stays in the SQ, unaccepted: the backend sets [`RingHeader::cq_space_wanted`] and serves
//! other rings. A client may therefore have up to `entries` entries in the SQ and `entries` in the
//! CQ; it reuses an SQ slot once `sq_head` passed it and a buffer range once its CQ entry arrived.
//! When a ring is torn down (destroy, session end, owner gone, poison), the backend publishes
//! `state = DEAD` with its final `sq_head`: every index below it was accepted and completed, every
//! index at or above it was never accepted and never will be.
//!
//! # Wake protocol (Dekker flags; each side: publish, full fence, check the other's flag)
//!
//! * Backend asleep: before blocking on its endpoint it stores `backend_idle = 1`, issues a SeqCst
//!   fence and re-reads every armed ring's `sq_tail` (and `cq_head` for a ring waiting for CQ
//!   space); only if nothing changed does it block. A producer stores `sq_tail` (release), issues a
//!   SeqCst fence, and if `backend_idle` swaps 1 → 0 it sends one doorbell. Either the backend's
//!   re-read sees the entry or the producer sees the flag.
//! * Reverse wake (CQ space): the backend that stopped on a full CQ stores `cq_space_wanted = 1`,
//!   fences and re-reads `cq_head`; the client that advanced `cq_head` (release) fences and, if it
//!   swaps `cq_space_wanted` 1 → 0, sends one doorbell.
//! * Client asleep: the client stores `client_waiting = 1`, fences, re-reads `cq_tail` and then
//!   waits on the `cq_tail` word with a SHARED futex (the kernel compares the word before
//!   parking). The backend that posted entries (release `cq_tail`) fences and, if it swaps
//!   `client_waiting` 1 → 0, calls futex wake on the same word.
//!
//! A doorbell or futex wake carries no information: either side re-reads the indices on every
//! wake and treats a spurious wake as nothing to do.

use crate::file_session_abi::SessionRef;

/// Client → backend (NR 6): create a queue pair. Payload: [`RingCreateRequest`]. Reply:
/// [`RingReply`].
pub const RING_OP_CREATE: u16 = 0x4421;
/// Client → backend (NR 6): tear a queue pair down. Payload: [`RingDestroyRequest`]. Reply:
/// [`RingReply`] (`sq_head`/`cq_tail` final).
pub const RING_OP_DESTROY: u16 = 0x4422;
/// Anyone → backend (NR 1, no reply capability): a doorbell. Payload: the ring's id and generation
/// (two `u32`), a hint the backend may ignore; never answered.
pub const RING_OP_DOORBELL: u16 = 0x4423;

/// Is a received message a doorbell? An NR 1 that carries neither a reply nor a transferred
/// capability is delivered with the kernel's inline opcode (0) and the sender's 2-byte opcode
/// still at the front of the payload (the kernel strips that prefix only from a message carrying a
/// capability); a doorbell may arrive either way.
pub fn is_doorbell(opcode: u16, payload: &[u8]) -> bool {
    opcode == RING_OP_DOORBELL
        || (opcode == 0 && payload.get(..2) == Some(&RING_OP_DOORBELL.to_le_bytes()[..]))
}

pub const RING_MAGIC: u32 = 0x3151_5259; // "YRQ1"
pub const RING_VERSION: u32 = 1;
pub const RING_MIN_ENTRIES: u32 = 1;
pub const RING_MAX_ENTRIES: u32 = 256;
pub const RING_SQE_BYTES: usize = 32;
pub const RING_CQE_BYTES: usize = 16;
/// The SQ starts at the second page; the CQ follows it.
pub const RING_SQ_OFFSET: usize = 0x1000;
pub const RING_PAGE_BYTES: usize = 4096;

/// Bytes the control area of a ring of `entries` needs (page multiple).
pub const fn ring_bytes(entries: u32) -> usize {
    let raw = RING_SQ_OFFSET + entries as usize * (RING_SQE_BYTES + RING_CQE_BYTES);
    raw.div_ceil(RING_PAGE_BYTES) * RING_PAGE_BYTES
}
pub const fn ring_cq_offset(entries: u32) -> usize {
    RING_SQ_OFFSET + entries as usize * RING_SQE_BYTES
}
pub const fn ring_entries_ok(entries: u32) -> bool {
    entries >= RING_MIN_ENTRIES && entries <= RING_MAX_ENTRIES && entries.is_power_of_two()
}

/// Byte offsets of the header words (each on its own 64-byte line: no false sharing between the
/// producer's and the consumer's words).
pub struct RingHeader;
impl RingHeader {
    /// [`RingInfo`], written by the backend at creation (the client reads it; the backend never
    /// reads it back).
    pub const INFO: usize = 0x000;
    pub const SQ_TAIL: usize = 0x040;
    pub const SQ_HEAD: usize = 0x080;
    pub const CQ_TAIL: usize = 0x0C0;
    pub const CQ_HEAD: usize = 0x100;
    /// Backend → client: "I am about to block on my endpoint; ring me" (client swaps it to 0).
    pub const BACKEND_IDLE: usize = 0x140;
    /// Client → backend: "I am about to wait on `cq_tail`; wake me" (backend swaps it to 0).
    pub const CLIENT_WAITING: usize = 0x180;
    /// Backend → client: "I stopped on a full CQ; ring me when you drain" (client swaps to 0).
    pub const CQ_SPACE_WANTED: usize = 0x1C0;
    /// Backend: [`RING_STATE_LIVE`] / [`RING_STATE_DEAD`]; then the final `sq_head`, the final
    /// `cq_tail` and the reason (`RING_REASON_*`), each a `u32`, written before `state`.
    pub const STATE: usize = 0x200;
    pub const FINAL_SQ_HEAD: usize = 0x204;
    pub const FINAL_CQ_TAIL: usize = 0x208;
    pub const REASON: usize = 0x20C;
    /// Witness builds only (`vfs-ring-witness`): the forced-race handshake words.
    pub const RACE_REQUEST: usize = 0x240;
    pub const RACE_PHASE: usize = 0x244;
    pub const RACE_GO: usize = 0x248;
}

pub const RING_STATE_LIVE: u32 = 1;
pub const RING_STATE_DEAD: u32 = 2;
pub const RING_REASON_DESTROYED: u32 = 1;
pub const RING_REASON_SESSION_ENDED: u32 = 2;
pub const RING_REASON_OWNER_GONE: u32 = 3;
pub const RING_REASON_POISON: u32 = 4;
pub const RING_REASON_CONTROL_LOST: u32 = 5;

/// Witness race points ([`RingHeader::RACE_REQUEST`] / `RACE_PHASE`): where the backend pauses.
/// After it found the SQ empty, before it arms `backend_idle`.
pub const RACE_BEFORE_ARM: u32 = 1;
/// After it armed `backend_idle`, before its re-read.
pub const RACE_AFTER_ARM: u32 = 2;
/// After it found the CQ full, before it arms `cq_space_wanted`.
pub const RACE_CQ_BEFORE_ARM: u32 = 3;

/// Entry operations. The window direction is from the backend's side, as in `regio_abi`.
pub const SQE_OP_NOP: u8 = 0;
/// File → window (`REG_DIR_READ_INTO`, needs the READ right).
pub const SQE_OP_READ: u8 = 1;
/// Window → file (`REG_DIR_WRITE_FROM`, needs the WRITE right).
pub const SQE_OP_WRITE: u8 = 2;
/// `flags`: the entry names its file offset. Required: queued I/O never reads or moves the
/// session's shared cursor (the synchronous calls keep the cursor contract).
pub const SQE_F_EXPLICIT_OFFSET: u8 = 1;

/// CQ entry statuses beyond `file_session_abi`'s (STALE 12, NO_RIGHT 14, REG 15 with the
/// `RegStatus` in `value`) and `vfs_abi`'s.
/// Malformed entry: unknown op or flag, cursor I/O, zero length.
pub const CQE_STATUS_BAD_ENTRY: u32 = 16;
/// The range overlaps another accepted, unsettled entry's range and one of them writes the window.
pub const CQE_STATUS_CONFLICT: u32 = 17;
/// The entry names the ring's own control area.
pub const CQE_STATUS_CONTROL_AREA: u32 = 18;

/// Ring RPC statuses ([`RingReply::status`]); `file_session_abi`'s STALE / NOT_OWNER / NO_RIGHT
/// and REG (with the `RegStatus` in `reg_status`) are used as they are.
pub const RING_STATUS_OK: u32 = 0;
pub const RING_STATUS_BAD_REQUEST: u32 = 20;
/// The session already has a ring, or the backend's ring table is full.
pub const RING_STATUS_BUSY: u32 = 21;
/// The control registration is too small, not direction both, or already a ring's.
pub const RING_STATUS_BAD_CONTROL: u32 = 22;
/// No such ring (destroyed, torn down, another instance).
pub const RING_STATUS_STALE_RING: u32 = 23;

fn le32(b: &[u8], o: usize) -> u32 {
    let mut a = [0u8; 4];
    a.copy_from_slice(&b[o..o + 4]);
    u32::from_le_bytes(a)
}
fn le64(b: &[u8], o: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(a)
}

/// One submission queue entry (32 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sqe {
    pub op: u8,
    pub flags: u8,
    pub len: u32,
    pub reg_id: u32,
    pub reg_generation: u32,
    pub buf_offset: u32,
    /// The client's name for this request, echoed in its CQ entry.
    pub tag: u32,
    pub file_offset: u64,
}

impl Sqe {
    pub fn encode(self) -> [u8; RING_SQE_BYTES] {
        let mut b = [0u8; RING_SQE_BYTES];
        b[0] = self.op;
        b[1] = self.flags;
        b[4..8].copy_from_slice(&self.len.to_le_bytes());
        b[8..12].copy_from_slice(&self.reg_id.to_le_bytes());
        b[12..16].copy_from_slice(&self.reg_generation.to_le_bytes());
        b[16..20].copy_from_slice(&self.buf_offset.to_le_bytes());
        b[20..24].copy_from_slice(&self.tag.to_le_bytes());
        b[24..32].copy_from_slice(&self.file_offset.to_le_bytes());
        b
    }
    /// Every 32-byte pattern decodes (validation is the backend's, after the snapshot); bytes 2..4
    /// are reserved and must be zero for the entry to be valid ([`Sqe::reserved_zero`]).
    pub fn decode(b: &[u8; RING_SQE_BYTES]) -> (Self, bool) {
        (
            Self {
                op: b[0],
                flags: b[1],
                len: le32(b, 4),
                reg_id: le32(b, 8),
                reg_generation: le32(b, 12),
                buf_offset: le32(b, 16),
                tag: le32(b, 20),
                file_offset: le64(b, 24),
            },
            b[2] == 0 && b[3] == 0,
        )
    }
}

/// One completion queue entry (16 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cqe {
    pub tag: u32,
    /// 0, or a refusal (`CQE_STATUS_*`, `DIRECT_STATUS_*`, `VFS_STATUS_*`).
    pub status: u32,
    /// Bytes transferred (status 0), or the `RegStatus` (status `DIRECT_STATUS_REG`).
    pub value: u32,
    /// The SQ index the entry was accepted at.
    pub sq_index: u32,
}

impl Cqe {
    pub fn encode(self) -> [u8; RING_CQE_BYTES] {
        let mut b = [0u8; RING_CQE_BYTES];
        b[0..4].copy_from_slice(&self.tag.to_le_bytes());
        b[4..8].copy_from_slice(&self.status.to_le_bytes());
        b[8..12].copy_from_slice(&self.value.to_le_bytes());
        b[12..16].copy_from_slice(&self.sq_index.to_le_bytes());
        b
    }
    pub fn decode(b: &[u8; RING_CQE_BYTES]) -> Self {
        Self {
            tag: le32(b, 0),
            status: le32(b, 4),
            value: le32(b, 8),
            sq_index: le32(b, 12),
        }
    }
}

/// What the backend writes at [`RingHeader::INFO`] at creation (48 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingInfo {
    pub magic: u32,
    pub version: u32,
    pub entries: u32,
    pub sq_offset: u32,
    pub cq_offset: u32,
    pub ring_id: u32,
    pub ring_generation: u32,
    pub session: SessionRef,
    pub epoch: u64,
}

impl RingInfo {
    pub const ENCODED_LEN: usize = 44;
    pub fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut b = [0u8; Self::ENCODED_LEN];
        b[0..4].copy_from_slice(&self.magic.to_le_bytes());
        b[4..8].copy_from_slice(&self.version.to_le_bytes());
        b[8..12].copy_from_slice(&self.entries.to_le_bytes());
        b[12..16].copy_from_slice(&self.sq_offset.to_le_bytes());
        b[16..20].copy_from_slice(&self.cq_offset.to_le_bytes());
        b[20..24].copy_from_slice(&self.ring_id.to_le_bytes());
        b[24..28].copy_from_slice(&self.ring_generation.to_le_bytes());
        b[28..36].copy_from_slice(&self.session.encode());
        b[36..44].copy_from_slice(&self.epoch.to_le_bytes());
        b
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < Self::ENCODED_LEN {
            return None;
        }
        Some(Self {
            magic: le32(b, 0),
            version: le32(b, 4),
            entries: le32(b, 8),
            sq_offset: le32(b, 12),
            cq_offset: le32(b, 16),
            ring_id: le32(b, 20),
            ring_generation: le32(b, 24),
            session: SessionRef::decode(&b[28..36])?,
            epoch: le64(b, 36),
        })
    }
}

/// [`RING_OP_CREATE`] payload (24 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingCreateRequest {
    pub session: SessionRef,
    /// The control area: a registration of the caller, direction both, at least
    /// [`ring_bytes`]`(entries)` long.
    pub reg_id: u32,
    pub reg_generation: u32,
    pub entries: u32,
    pub flags: u32,
}

impl RingCreateRequest {
    pub const ENCODED_LEN: usize = 24;
    pub fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut b = [0u8; Self::ENCODED_LEN];
        b[0..8].copy_from_slice(&self.session.encode());
        b[8..12].copy_from_slice(&self.reg_id.to_le_bytes());
        b[12..16].copy_from_slice(&self.reg_generation.to_le_bytes());
        b[16..20].copy_from_slice(&self.entries.to_le_bytes());
        b[20..24].copy_from_slice(&self.flags.to_le_bytes());
        b
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != Self::ENCODED_LEN {
            return None;
        }
        Some(Self {
            session: SessionRef::decode(&b[0..8])?,
            reg_id: le32(b, 8),
            reg_generation: le32(b, 12),
            entries: le32(b, 16),
            flags: le32(b, 20),
        })
    }
}

/// [`RING_OP_DESTROY`] payload (8 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingDestroyRequest {
    pub ring_id: u32,
    pub ring_generation: u32,
}

impl RingDestroyRequest {
    pub const ENCODED_LEN: usize = 8;
    pub fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut b = [0u8; Self::ENCODED_LEN];
        b[0..4].copy_from_slice(&self.ring_id.to_le_bytes());
        b[4..8].copy_from_slice(&self.ring_generation.to_le_bytes());
        b
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != Self::ENCODED_LEN {
            return None;
        }
        Some(Self {
            ring_id: le32(b, 0),
            ring_generation: le32(b, 4),
        })
    }
}

/// The reply to both ring RPCs (40 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RingReply {
    pub status: u32,
    /// The `RegStatus` when `status` is `DIRECT_STATUS_REG`.
    pub reg_status: u32,
    pub ring_id: u32,
    pub ring_generation: u32,
    pub entries: u32,
    /// DESTROY: the final `sq_head` (indices below it were accepted and completed).
    pub sq_head: u32,
    /// DESTROY: the final `cq_tail`.
    pub cq_tail: u32,
    pub _reserved: u32,
    pub epoch: u64,
}

impl RingReply {
    pub const ENCODED_LEN: usize = 40;
    pub fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut b = [0u8; Self::ENCODED_LEN];
        for (i, w) in [
            self.status,
            self.reg_status,
            self.ring_id,
            self.ring_generation,
            self.entries,
            self.sq_head,
            self.cq_tail,
            self._reserved,
        ]
        .iter()
        .enumerate()
        {
            b[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        b[32..40].copy_from_slice(&self.epoch.to_le_bytes());
        b
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != Self::ENCODED_LEN {
            return None;
        }
        Some(Self {
            status: le32(b, 0),
            reg_status: le32(b, 4),
            ring_id: le32(b, 8),
            ring_generation: le32(b, 12),
            entries: le32(b, 16),
            sq_head: le32(b, 20),
            cq_tail: le32(b, 24),
            _reserved: le32(b, 28),
            epoch: le64(b, 32),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip() {
        let s = Sqe {
            op: SQE_OP_READ,
            flags: SQE_F_EXPLICIT_OFFSET,
            len: 4096,
            reg_id: 3,
            reg_generation: 7,
            buf_offset: 512,
            tag: 0xDEAD,
            file_offset: 0x1_0000_0001,
        };
        assert_eq!(Sqe::decode(&s.encode()), (s, true));
        let mut raw = s.encode();
        raw[3] = 1;
        assert!(!Sqe::decode(&raw).1);
        let c = Cqe {
            tag: 9,
            status: CQE_STATUS_CONFLICT,
            value: 1,
            sq_index: u32::MAX,
        };
        assert_eq!(Cqe::decode(&c.encode()), c);
        let r = RingCreateRequest {
            session: SessionRef {
                id: 2,
                generation: 5,
            },
            reg_id: 1,
            reg_generation: 4,
            entries: 128,
            flags: 0,
        };
        assert_eq!(RingCreateRequest::decode(&r.encode()), Some(r));
        let d = RingDestroyRequest {
            ring_id: 1,
            ring_generation: 2,
        };
        assert_eq!(RingDestroyRequest::decode(&d.encode()), Some(d));
        let rep = RingReply {
            status: 0,
            reg_status: 0,
            ring_id: 1,
            ring_generation: 2,
            entries: 8,
            sq_head: 3,
            cq_tail: 3,
            _reserved: 0,
            epoch: 77,
        };
        assert_eq!(RingReply::decode(&rep.encode()), Some(rep));
        let i = RingInfo {
            magic: RING_MAGIC,
            version: RING_VERSION,
            entries: 64,
            sq_offset: RING_SQ_OFFSET as u32,
            cq_offset: ring_cq_offset(64) as u32,
            ring_id: 1,
            ring_generation: 9,
            session: SessionRef {
                id: 1,
                generation: 2,
            },
            epoch: 5,
        };
        assert_eq!(RingInfo::decode(&i.encode()), Some(i));
    }

    #[test]
    fn a_doorbell_is_recognized_framed_or_not() {
        assert!(is_doorbell(RING_OP_DOORBELL, &[]));
        assert!(is_doorbell(0, &[0x23, 0x44, 1, 0, 0, 0, 1, 0, 0, 0]));
        assert!(!is_doorbell(0, &[0x22, 0x44]));
        assert!(!is_doorbell(0, &[0x23]));
        assert!(!is_doorbell(RING_OP_CREATE, &[0x23, 0x44]));
    }

    #[test]
    fn layout_fits_a_registration_and_lines_do_not_share() {
        assert!(ring_entries_ok(1) && ring_entries_ok(128) && ring_entries_ok(256));
        assert!(!ring_entries_ok(0) && !ring_entries_ok(96) && !ring_entries_ok(512));
        assert_eq!(ring_bytes(256), 16384);
        assert!(ring_bytes(256) as u64 <= crate::regio_abi::REG_MAX_PAGES * 4096);
        assert_eq!(ring_bytes(8), 8192);
        let words = [
            RingHeader::SQ_TAIL,
            RingHeader::SQ_HEAD,
            RingHeader::CQ_TAIL,
            RingHeader::CQ_HEAD,
            RingHeader::BACKEND_IDLE,
            RingHeader::CLIENT_WAITING,
            RingHeader::CQ_SPACE_WANTED,
            RingHeader::STATE,
            RingHeader::RACE_REQUEST,
        ];
        for w in words.windows(2) {
            assert_eq!(w[1] - w[0], 64);
        }
        assert!(RingInfo::ENCODED_LEN <= RingHeader::SQ_TAIL);
        assert!(RingHeader::RACE_GO + 4 <= RING_SQ_OFFSET);
    }
}
