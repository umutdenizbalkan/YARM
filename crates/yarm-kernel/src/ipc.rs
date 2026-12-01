// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

use core::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ThreadId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TransferCapId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcError {
    PayloadTooLarge,
    MissingCapTransferFlag,
    InconsistentCapTransferFlag,
    InvalidEndpointDepth,
    EndpointFull,
}

impl fmt::Display for IpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::PayloadTooLarge => "IPC payload exceeds register/message capacity",
            Self::MissingCapTransferFlag => "transferred capability is missing the transfer flag",
            Self::InconsistentCapTransferFlag => {
                "capability transfer flag set without a transferred capability"
            }
            Self::InvalidEndpointDepth => "endpoint depth is outside the supported range",
            Self::EndpointFull => "endpoint queue is full",
        };
        f.write_str(message)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SharedMemoryRegion {
    pub offset: u64,
    pub len: u64,
}

impl SharedMemoryRegion {
    pub const ENCODED_LEN: usize = 16;

    pub const fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut out = [0u8; Self::ENCODED_LEN];
        let off = self.offset.to_le_bytes();
        let len = self.len.to_le_bytes();
        let mut i = 0;
        while i < 8 {
            out[i] = off[i];
            out[8 + i] = len[i];
            i += 1;
        }
        out
    }

    pub const fn decode(payload: &[u8]) -> Option<Self> {
        if payload.len() < Self::ENCODED_LEN {
            return None;
        }
        let mut off = [0u8; 8];
        let mut len = [0u8; 8];
        let mut i = 0;
        while i < 8 {
            off[i] = payload[i];
            len[i] = payload[8 + i];
            i += 1;
        }
        Some(Self {
            offset: u64::from_le_bytes(off),
            len: u64::from_le_bytes(len),
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Message {
    pub sender_tid: ThreadId,
    pub opcode: u16,
    pub flags: u16,
    transferred_cap: u64,
    pub len: u8,
    pub payload: [u8; Self::MAX_PAYLOAD],
    /// STORAGE-TRANSPORT1 (D2 rule Q): the identity the kernel endpoint stamped on this message
    /// when it enqueued it — endpoint index, endpoint generation and the endpoint-local sequence
    /// the endpoint assigned under the IPC lock — or 0 for a message that never passed through
    /// an endpoint queue. Kernel bookkeeping only: never copied to user space, and not part of
    /// a message's equality (two byte-identical messages stay interchangeable wherever they
    /// were before).
    queue_tag: u64,
}

impl PartialEq for Message {
    fn eq(&self, other: &Self) -> bool {
        self.sender_tid == other.sender_tid
            && self.opcode == other.opcode
            && self.flags == other.flags
            && self.transferred_cap == other.transferred_cap
            && self.len == other.len
            && self.payload == other.payload
    }
}

impl Eq for Message {}

const _: () = assert!(Message::MAX_PAYLOAD <= (u8::MAX as usize));

impl Message {
    pub const MAX_PAYLOAD: usize = 128;
    pub const FLAG_CAP_TRANSFER: u16 = 1 << 0;
    pub const FLAG_REPLY_CAP: u16 = 1 << 1;
    /// Marks a reply-with-cap message produced by `handle_ipc_reply`.
    ///
    /// Unlike `FLAG_CAP_TRANSFER` (used by ipc_send/ipc_call where user-rt
    /// prepends a 2-byte opcode prefix), this flag signals that the kernel
    /// message was produced by `handle_ipc_reply` and therefore the payload
    /// bytes do NOT have an opcode prefix.  `should_strip_inline_opcode_prefix`
    /// only checks `FLAG_CAP_TRANSFER` and `FLAG_REPLY_CAP`, so a message
    /// carrying this flag is never incorrectly stripped.
    ///
    /// Receive paths (`complete_blocked_recv_for_waiter`,
    /// `handle_ipc_recv_result_with_empty_error`, and
    /// `materialize_received_message_cap`) handle this flag identically to
    /// `FLAG_CAP_TRANSFER` — they set `SYSCALL_RECV_META_TRANSFERRED_CAP`
    /// and materialize the kernel-side cap into the receiver's cnode.
    pub const FLAG_CAP_TRANSFER_PLAIN: u16 = 1 << 2;
    pub const NO_TRANSFER_CAP: u64 = u64::MAX;

    pub fn new(sender_tid: u64, bytes: &[u8]) -> Result<Self, IpcError> {
        Self::with_header(sender_tid, 0, 0, None, bytes)
    }

    pub fn with_header(
        sender_tid: u64,
        opcode: u16,
        flags: u16,
        transferred_cap: Option<u64>,
        bytes: &[u8],
    ) -> Result<Self, IpcError> {
        if bytes.len() > Self::MAX_PAYLOAD {
            return Err(IpcError::PayloadTooLarge);
        }

        let has_cap = transferred_cap.is_some();
        let flag_set = (flags & Self::FLAG_CAP_TRANSFER) != 0;
        let plain_flag_set = (flags & Self::FLAG_CAP_TRANSFER_PLAIN) != 0;

        let reply_flag_set = (flags & Self::FLAG_REPLY_CAP) != 0;
        if has_cap && !(flag_set || reply_flag_set || plain_flag_set) {
            return Err(IpcError::MissingCapTransferFlag);
        }
        if !has_cap && (flag_set || reply_flag_set || plain_flag_set) {
            return Err(IpcError::InconsistentCapTransferFlag);
        }

        let mut payload = [0u8; Self::MAX_PAYLOAD];
        payload[..bytes.len()].copy_from_slice(bytes);

        Ok(Self {
            sender_tid: ThreadId(sender_tid),
            opcode,
            flags,
            transferred_cap: transferred_cap.unwrap_or(Self::NO_TRANSFER_CAP),
            len: bytes.len() as u8,
            payload,
            queue_tag: 0,
        })
    }

    /// The endpoint-queue identity (see the field), or 0 if this message was never queued.
    pub const fn queue_tag(&self) -> u64 {
        self.queue_tag
    }

    /// Stamp the endpoint-queue identity. Only an endpoint's enqueue calls this.
    pub fn set_queue_tag(&mut self, tag: u64) {
        self.queue_tag = tag;
    }

    pub const fn transferred_cap(&self) -> Option<TransferCapId> {
        if self.transferred_cap == Self::NO_TRANSFER_CAP {
            None
        } else {
            Some(TransferCapId(self.transferred_cap))
        }
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.payload[..self.len as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_roundtrip_preserves_header_and_payload() {
        let msg = Message::with_header(42, 0x88, 0, None, b"abc").expect("message");
        assert_eq!(msg.sender_tid, ThreadId(42));
        assert_eq!(msg.opcode, 0x88);
        assert_eq!(msg.flags, 0);
        assert_eq!(msg.transferred_cap(), None);
        assert_eq!(msg.as_slice(), b"abc");
    }

    #[test]
    fn message_requires_transfer_flag_consistency() {
        assert_eq!(
            Message::with_header(0, 1, 0, Some(9), &[]),
            Err(IpcError::MissingCapTransferFlag)
        );
        assert_eq!(
            Message::with_header(0, 1, Message::FLAG_CAP_TRANSFER, None, &[]),
            Err(IpcError::InconsistentCapTransferFlag)
        );
    }

    #[test]
    fn message_rejects_oversized_payload() {
        let payload = [0u8; Message::MAX_PAYLOAD + 1];
        assert_eq!(Message::new(0, &payload), Err(IpcError::PayloadTooLarge));
    }

    #[test]
    fn shared_memory_region_codec_roundtrip() {
        let region = SharedMemoryRegion {
            offset: 0x2000,
            len: 16384,
        };
        let encoded = region.encode();
        assert_eq!(SharedMemoryRegion::decode(&encoded), Some(region));
    }
}
