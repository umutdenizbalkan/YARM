// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

use crate::arch::syscall_abi;
pub use yarm_kernel::ipc::{IpcError, Message, SharedMemoryRegion, ThreadId, TransferCapId};

/// U6 §7 — the identity of ONE blocking-send cycle, carried from the endpoint's sender-waiter
/// queue to the site that wakes that sender.
///
/// Every path that removes a `SenderWaiter` and wakes it now carries this instead of a bare
/// `ThreadId`, because waking is no longer the whole job: the sender's saved frame still holds
/// the producer's `WouldBlock`, so the waker must first PUBLISH the completion that makes the
/// woken sender's result true. A numeric TID cannot identify which cycle to complete — a
/// replacement incarnation reuses the number, and the same incarnation may have blocked more
/// than once — so the `{asid, send_generation}` pair rides along and is revalidated at
/// publication.
///
/// `asid` is `Option` only because a task with no bound address space has no incarnation to
/// name; such a sender is woken exactly as it was before U6 and completes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SenderWakeTarget {
    pub tid: ThreadId,
    pub asid: Option<crate::kernel::vm::Asid>,
    pub send_generation: u64,
}

impl SenderWakeTarget {
    /// The exact `{tid, asid, send_generation}` triple, or `None` for an ASID-less sender.
    #[must_use]
    pub fn exact(&self) -> Option<(u64, crate::kernel::vm::Asid, u64)> {
        self.asid
            .map(|asid| (self.tid.0, asid, self.send_generation))
    }
}

pub const IPC_REGISTER_WORDS: usize = syscall_abi::IPC_REGISTER_WORDS;
pub const IPC_REGISTER_BYTES: usize = IPC_REGISTER_WORDS * core::mem::size_of::<usize>();

/// Returns all `IPC_REGISTER_BYTES` unpacked bytes from the register lanes.
///
/// Only the first `len` bytes are semantically meaningful to the caller; any
/// remaining bytes are valid unpacked register contents but are considered
/// unused payload. In other words, `len` is a validity bound, not a trim hint.
pub fn unpack_register_payload(
    words: [usize; IPC_REGISTER_WORDS],
    len: usize,
) -> Option<[u8; IPC_REGISTER_BYTES]> {
    if len > IPC_REGISTER_BYTES {
        return None;
    }

    let mut out = [0u8; IPC_REGISTER_BYTES];
    for (i, word) in words.iter().enumerate() {
        let bytes = (*word).to_le_bytes();
        let start = i * core::mem::size_of::<usize>();
        let end = start + core::mem::size_of::<usize>();
        out[start..end].copy_from_slice(&bytes);
    }
    Some(out)
}

pub fn pack_register_payload(payload: &[u8]) -> Result<[usize; IPC_REGISTER_WORDS], IpcError> {
    if payload.len() > IPC_REGISTER_BYTES {
        return Err(IpcError::PayloadTooLarge);
    }
    let mut words = [0usize; IPC_REGISTER_WORDS];
    for (i, slot) in words.iter_mut().enumerate() {
        let start = i * core::mem::size_of::<usize>();
        let end = start + core::mem::size_of::<usize>();
        let mut lane = [0u8; core::mem::size_of::<usize>()];
        if start < payload.len() {
            let copy_end = core::cmp::min(end, payload.len());
            lane[..copy_end - start].copy_from_slice(&payload[start..copy_end]);
        }
        *slot = usize::from_le_bytes(lane);
    }
    Ok(words)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointMode {
    Buffered,
    /// Scheduling-level rendezvous behavior is enforced by `KernelState::ipc_send/ipc_recv`.
    /// The endpoint itself remains a bounded queue primitive.
    Synchronous,
}

pub const MAX_ENDPOINT_DEPTH: usize = 64;
const _: () = assert!(
    MAX_ENDPOINT_DEPTH.is_power_of_two(),
    "MAX_ENDPOINT_DEPTH must be a power of two for bitmask indexing",
);

#[derive(Debug)]
pub struct Endpoint {
    queue: [Option<Message>; MAX_ENDPOINT_DEPTH],
    head: usize,
    len: usize,
    max_depth: usize,
    mode: EndpointMode,
    /// STORAGE-TRANSPORT1 (D2 rule Q): this incarnation's `(index, generation)`, set once by the
    /// one owner that installs an endpoint (`spawn_ipc_cap_txn`), and the last sequence it
    /// assigned. Every enqueue stamps `queue_tag(index, generation, seq)` on the entry, under the
    /// IPC lock the queue is already mutated under.
    trace_index: u64,
    trace_generation: u64,
    last_seq: u64,
}

/// STORAGE-TRANSPORT1 (D2 rule Q): the queue identity's layout. The index fits in 8 bits
/// (`MAX_ENDPOINTS` is 256), the generation keeps its low 24 bits, the sequence its low 32.
/// A generation of 0 means the endpoint was never installed through `spawn_ipc_cap_txn` (a
/// hosted test's endpoint); installed generations start at 1.
pub const QUEUE_TAG_GENERATION_BITS: u32 = 24;

pub const fn queue_tag(index: u64, generation: u64, seq: u64) -> u64 {
    ((index & 0xff) << 56)
        | ((generation & ((1 << QUEUE_TAG_GENERATION_BITS) - 1)) << 32)
        | (seq & 0xffff_ffff)
}

/// `(index, generation mod 2^24, seq)` of a queue identity.
pub const fn queue_tag_parts(tag: u64) -> (u64, u64, u64) {
    (
        tag >> 56,
        (tag >> 32) & ((1 << QUEUE_TAG_GENERATION_BITS) - 1),
        tag & 0xffff_ffff,
    )
}

/// The receiver side of rule Q: a queued message reached `receiver_tid`'s user memory. Called
/// only once the delivery's writeback has succeeded; a message that never passed through an
/// endpoint queue (tag 0) prints nothing.
pub fn note_queued_delivery(receiver_tid: u64, msg: &Message, route: &str) {
    if msg.queue_tag() != 0 {
        let (i, g, q) = queue_tag_parts(msg.queue_tag());
        crate::yarm_log!(
            "IPC_RECV_QUEUED_DELIVERED tid={} q={}/{}/{} route={}",
            receiver_tid,
            i,
            g,
            q,
            route
        );
    }
}

/// A take whose delivery failed after the dequeue (the message is consumed, nothing reached the
/// receiver). Never a delivery.
pub fn note_queued_take_rolled_back(receiver_tid: u64, msg: &Message, site: &str) {
    if msg.queue_tag() != 0 {
        let (i, g, q) = queue_tag_parts(msg.queue_tag());
        crate::yarm_log!(
            "IPC_RECV_QUEUED_TAKE_ROLLED_BACK tid={} q={}/{}/{} site={}",
            receiver_tid,
            i,
            g,
            q,
            site
        );
    }
}

impl Endpoint {
    pub fn new(max_depth: usize) -> Result<Self, IpcError> {
        Self::new_with_mode(max_depth, EndpointMode::Buffered)
    }

    pub fn new_with_mode(max_depth: usize, mode: EndpointMode) -> Result<Self, IpcError> {
        if max_depth == 0 || max_depth > MAX_ENDPOINT_DEPTH {
            return Err(IpcError::InvalidEndpointDepth);
        }

        Ok(Self {
            queue: [const { None }; MAX_ENDPOINT_DEPTH],
            head: 0,
            len: 0,
            max_depth,
            mode,
            trace_index: 0,
            trace_generation: 0,
            last_seq: 0,
        })
    }

    /// Name this incarnation for its queue identities. Called once, by the installing owner.
    pub fn set_trace_identity(&mut self, index: usize, generation: u64) {
        self.trace_index = index as u64;
        self.trace_generation = generation;
    }

    pub fn mode(&self) -> EndpointMode {
        self.mode
    }

    /// Enqueue `msg`, stamping it with this endpoint's next queue identity, which is returned
    /// (and printed: `IPC_EP_ENQ`). A refused enqueue assigns nothing.
    pub fn send(&mut self, mut msg: Message) -> Result<u64, IpcError> {
        if self.len >= self.max_depth {
            return Err(IpcError::EndpointFull);
        }

        self.last_seq = self.last_seq.wrapping_add(1);
        let tag = queue_tag(self.trace_index, self.trace_generation, self.last_seq);
        msg.set_queue_tag(tag);
        let tail = (self.head + self.len) & (MAX_ENDPOINT_DEPTH - 1);
        self.queue[tail] = Some(msg);
        self.len += 1;
        let (i, g, q) = queue_tag_parts(tag);
        crate::yarm_log!(
            "IPC_EP_ENQ q={}/{}/{} sender={} kind={}",
            i,
            g,
            q,
            msg.sender_tid.0,
            if msg.flags & Message::FLAG_REPLY_CAP != 0 {
                "call"
            } else {
                "msg"
            }
        );
        Ok(tag)
    }

    pub fn recv(&mut self) -> Option<Message> {
        if self.len == 0 {
            return None;
        }

        let idx = self.head;
        self.head = (self.head + 1) & (MAX_ENDPOINT_DEPTH - 1);
        self.len -= 1;
        self.queue[idx].take()
    }

    pub fn peek(&self) -> Option<&Message> {
        if self.len == 0 {
            return None;
        }

        self.queue[self.head].as_ref()
    }

    pub fn queued(&self) -> usize {
        self.len
    }

    /// U9-FT3 §1: the queue's configured depth, so a caller can classify "would be full"
    /// BEFORE attempting a send. Read-only sibling of [`Self::queued`]; the authoritative
    /// full check remains `send`'s own `len >= max_depth`.
    pub fn capacity(&self) -> usize {
        self.max_depth
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem;

    #[test]
    fn endpoint_enforces_queue_limit() {
        let mut ep = Endpoint::new(1).expect("endpoint");
        let first = Message::new(1, b"hello").expect("valid message");
        let second = Message::new(2, b"world").expect("valid message");

        assert!(ep.send(first).is_ok());
        assert!(ep.send(second).is_err());
        assert_eq!(ep.recv().expect("first msg").sender_tid, ThreadId(1));
        assert!(ep.send(second).is_ok());
    }

    #[test]
    fn message_header_and_transfer_metadata_roundtrip() {
        let msg = Message::with_header(9, 0x33, Message::FLAG_CAP_TRANSFER, Some(77), b"xy")
            .expect("header message");

        assert_eq!(msg.opcode, 0x33);
        assert_eq!(
            msg.flags & Message::FLAG_CAP_TRANSFER,
            Message::FLAG_CAP_TRANSFER
        );
        assert_eq!(msg.transferred_cap(), Some(TransferCapId(77)));
        assert_eq!(msg.as_slice(), b"xy");
    }

    #[test]
    fn message_transfer_requires_flag() {
        assert_eq!(
            Message::with_header(1, 0, 0, Some(3), b"x"),
            Err(IpcError::MissingCapTransferFlag)
        );
    }

    #[test]
    fn message_transfer_flag_requires_cap() {
        assert_eq!(
            Message::with_header(1, 0, Message::FLAG_CAP_TRANSFER, None, b"x"),
            Err(IpcError::InconsistentCapTransferFlag)
        );
    }

    #[test]
    fn register_payload_roundtrip() {
        let source = [0xAAu8; IPC_REGISTER_BYTES];
        let words = pack_register_payload(&source).expect("pack");
        let decoded = unpack_register_payload(words, IPC_REGISTER_BYTES).expect("decode");
        assert_eq!(decoded, source);
    }

    #[test]
    fn shared_memory_region_codec_roundtrip() {
        let region = SharedMemoryRegion {
            offset: 0x1000,
            len: 8192,
        };
        let encoded = region.encode();
        assert_eq!(SharedMemoryRegion::decode(&encoded), Some(region));
    }

    #[test]
    fn endpoint_rejects_invalid_depths() {
        assert!(matches!(
            Endpoint::new(0),
            Err(IpcError::InvalidEndpointDepth)
        ));
        assert!(matches!(
            Endpoint::new(MAX_ENDPOINT_DEPTH + 1),
            Err(IpcError::InvalidEndpointDepth)
        ));
    }

    #[test]
    fn extracted_ipc_types_are_reexported_without_layout_drift() {
        assert_eq!(
            mem::size_of::<Message>(),
            mem::size_of::<yarm_kernel::ipc::Message>()
        );
        assert_eq!(
            mem::size_of::<ThreadId>(),
            mem::size_of::<yarm_kernel::ipc::ThreadId>()
        );
        assert_eq!(
            mem::size_of::<TransferCapId>(),
            mem::size_of::<yarm_kernel::ipc::TransferCapId>()
        );

        let message = Message::new(7, b"pass-a").expect("message");
        let _kernel_message: yarm_kernel::ipc::Message = message;
    }

    #[test]
    fn pass_a_guardrail_keeps_ipc_core_owned_by_yarm_kernel_crate() {
        let src = include_str!("ipc.rs");
        assert!(
            src.contains("pub use yarm_kernel::ipc::{"),
            "kernel ipc module must keep yarm-kernel re-export bridge"
        );
    }
}
