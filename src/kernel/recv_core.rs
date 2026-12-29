// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! Stage 33+34: Canonical internal IPC receive engine.
//!
//! # Purpose
//!
//! All public receive ABIs (ipc_recv NR2, ipc_recv_timeout NR5, recv-v2,
//! future recv_shared_v3) are thin adapters over the types defined here.
//! No public syscall number is added in this stage; `SYSCALL_COUNT` remains 30.
//!
//! # Adapter map
//!
//! ```text
//! ipc_recv (NR 2)          ── RecvRequest::from_legacy_ipc_recv     ─┐
//! ipc_recv_timeout (NR 5)  ── RecvRequest::from_ipc_recv_timeout    ─┤
//! recv-v2                  ── RecvRequest::from_recv_v2             ─┤─► recv_core engine
//! legacy mapped receive    ── RecvRequest::from_legacy_mapped_recv  ─┤
//! future recv_shared_v3    ── RecvRequest::future_shared_v3 [test]  ─┘
//! ```
//!
//! # Stage 33+34 live scope
//!
//! - **LIVE**: kernel-task queued plain recv via [`try_recv_core_kernel_plain`].
//! - **FALLBACK** (global-lock): user-ASID, recv-v2 metadata, timeout/blocking,
//!   cap-transfer, reply-cap, sender-waiter refill, mapped receive.
//! - **HELPER-ONLY**: [`recv_shared_v3`] request/output validation scaffold.
//! - **NOT ADDED**: any new public syscall number.
//!
//! # User-ASID copy-failure semantics (Stage 33 formalization, Stage 36+37 live-enable)
//!
//! See `doc/KERNEL_LOCKING.md §52` for the Stage 33+34 copy-failure semantics
//! table, `doc/KERNEL_LOCKING.md §54` for the Stage 36 semantics proof and
//! live-enable documentation, and `doc/KERNEL_LOCKING.md §55` for the Stage 37
//! recv-v2 metadata writeback semantics proof.
//!
//! **Stage 36 change:** narrow user-ASID plain recv (no meta, no map_intent)
//! is now eligible for the split path via [`try_recv_core_user_plain`] and
//! [`execute_user_asid_plain_writeback`].  The copy-failure semantics are
//! **proven equivalent** to the full path: dequeue happens first (under
//! `ipc_state_lock`), then the copy runs after the lock is released.  A copy
//! fault consumes the message and records a user fault — identical to the
//! global-lock full path.  See `doc/KERNEL_LOCKING.md §54` for the proof table.
//!
//! **Stage 37 change:** user-ASID recv-v2 plain recv (V2 meta, no map_intent)
//! is now eligible for the split path via [`try_recv_core_user_plain_v2`] and
//! [`execute_user_asid_plain_v2_writeback`].  Meta is written first (matching
//! the full-path ordering), then payload.  All three failure modes (meta fault,
//! payload undersized, payload fault) are reproduced exactly.  See §55.
//!
//! **Stage 38+39 change:** sender-waiter refill for plain messages is now
//! handled correctly on the split path.  When [`ipc_try_recv_queued_plain_endpoint_only`]
//! returns `ReceivedWithSenderWake(msg, wake_tid)`, the canonical core functions
//! return [`RecvOutcome::Delivered`] with [`RecvSchedulerWakePlan::WakeSender`]
//! instead of [`RecvOutcome::FallbackRequired`].  The caller
//! (`try_split_recv_queued_plain_with_snapshot_locked`) applies the wake plan
//! BEFORE writeback — matching the full-path order.  See §56.
//!
//! All three failure blockers that remain on the fallback list: cap-transfer
//! messages (FLAG_CAP_TRANSFER / FLAG_REPLY_CAP), sender-waiters with
//! cap-transfer messages, and mapped/shared receive.  See §56.

use super::boot::{IpcEndpointRecvResult, IpcEndpointSplitRejectReason, KernelError, KernelState};
use super::capabilities::{CapId, CapObject};
use super::ipc::Message;

/// Minimum metadata buffer length for a recv-v2 request.
///
/// Mirrors `IPC_RECV_META_V2_ENCODED_LEN` in `syscall.rs` — do not change
/// these independently; they must stay equal.
pub(crate) const META_V2_MIN_LEN: usize = 40;

// ─── Request model ────────────────────────────────────────────────────────────

/// ABI variant that produced this receive request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvRequestKind {
    /// Legacy `ipc_recv` (NR 2) — no explicit timeout.
    LegacyRecv,
    /// `ipc_recv_timeout` (NR 5) — explicit timeout_ticks / deadline.
    TimedRecv,
    /// Non-blocking probe (`timeout_ticks == 0`, NR 5 fast-path).
    NonblockingProbe,
    /// Future `recv_shared_v3` — **helper-only / test-only**, never dispatched
    /// through a live public syscall number.
    SharedV3Future,
}

/// Where the received message payload should be delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvPayloadTarget {
    /// Kernel task: return payload in inline register words.  No user-memory
    /// copy is required or permitted.
    KernelRegister,
    /// User-ASID task: copy payload bytes to `(ptr, len)` in user address space.
    ///
    /// **Copy-failure blocker active.** This variant is constructed by the adapter
    /// functions for documentation purposes, but [`try_recv_core_kernel_plain`]
    /// returns `FallbackRequired(UserAsidCopySemantics)` whenever it is present.
    /// See `doc/KERNEL_LOCKING.md §52`.
    UserMemory { ptr: usize, len: usize },
}

/// Where receive metadata should be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvMetaTarget {
    /// No metadata expected (legacy `ipc_recv` without v2 meta pointer).
    None,
    /// recv-v2: 40-byte `IpcRecvMetaV2` struct at `(ptr, len)`.
    V2 { ptr: usize, len: usize },
    /// Future `recv_shared_v3`: versioned output record at `(ptr, len)`.
    V3Future { ptr: usize, len: usize },
}

/// How long the receiver is willing to wait for a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvBlockingPolicy {
    /// Return immediately; do not block even if the queue is empty.
    NoWait,
    /// Block indefinitely until a message arrives.
    WaitForever,
    /// Block until the absolute scheduler tick `deadline` expires.
    Deadline(u64),
}

/// Which message transfer types this receive may accept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvTransferPolicy {
    /// Accept only plain (unflagged) messages. Cap-transfer, reply-cap, and
    /// shared-memory messages are all rejected.
    PlainOnly,
    /// Accept any transfer type the message carries.  Used by the global-lock
    /// full path which can handle materialization and mapping.
    LegacyFull,
}

/// Map intent for future shared-memory receive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvMapIntent {
    /// No shared-memory mapping requested.
    None,
    /// Map the transferred region read-only.
    ReadOnly,
    /// Map the transferred region read-write.
    ReadWrite,
}

/// Canonical internal IPC receive request.
///
/// **Internal only** — not part of any public ABI. Constructed by the
/// adapter functions ([`RecvRequest::from_legacy_ipc_recv`] etc.) which
/// decode existing syscall frames into this representation without altering
/// the public register ABI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecvRequest {
    pub kind: RecvRequestKind,
    pub requester_tid: u64,
    pub recv_cap: CapId,
    pub payload_target: RecvPayloadTarget,
    pub meta_target: RecvMetaTarget,
    pub blocking: RecvBlockingPolicy,
    pub transfer: RecvTransferPolicy,
    pub map_intent: RecvMapIntent,
}

impl RecvRequest {
    /// Decode an `ipc_recv` (NR 2) syscall frame into a canonical request.
    ///
    /// `is_kernel_task` must be `true` when the requester has no user ASID
    /// (kernel task); `false` for a user-ASID task.
    pub(crate) fn from_legacy_ipc_recv(
        requester_tid: u64,
        recv_cap: CapId,
        payload_ptr: usize,
        payload_len: usize,
        meta_ptr: usize,
        meta_len: usize,
        is_kernel_task: bool,
    ) -> Self {
        let payload_target = if is_kernel_task {
            RecvPayloadTarget::KernelRegister
        } else {
            RecvPayloadTarget::UserMemory {
                ptr: payload_ptr,
                len: payload_len,
            }
        };
        let meta_target = if meta_ptr != 0 && meta_len >= META_V2_MIN_LEN {
            RecvMetaTarget::V2 {
                ptr: meta_ptr,
                len: meta_len,
            }
        } else {
            RecvMetaTarget::None
        };
        RecvRequest {
            kind: RecvRequestKind::LegacyRecv,
            requester_tid,
            recv_cap,
            payload_target,
            meta_target,
            blocking: RecvBlockingPolicy::WaitForever,
            transfer: RecvTransferPolicy::LegacyFull,
            map_intent: RecvMapIntent::None,
        }
    }

    /// Decode an `ipc_recv_timeout` (NR 5) syscall into a canonical request.
    ///
    /// - `timeout_ticks == 0` → [`RecvRequestKind::NonblockingProbe`] with
    ///   [`RecvBlockingPolicy::NoWait`].
    /// - `timeout_ticks > 0`  → [`RecvRequestKind::TimedRecv`] with
    ///   [`RecvBlockingPolicy::Deadline`] using `absolute_deadline`.
    pub(crate) fn from_ipc_recv_timeout(
        requester_tid: u64,
        recv_cap: CapId,
        payload_ptr: usize,
        payload_len: usize,
        timeout_ticks: u64,
        absolute_deadline: Option<u64>,
        is_kernel_task: bool,
    ) -> Self {
        let (kind, blocking) = if timeout_ticks == 0 {
            (
                RecvRequestKind::NonblockingProbe,
                RecvBlockingPolicy::NoWait,
            )
        } else {
            let dl = absolute_deadline.unwrap_or(u64::MAX);
            (RecvRequestKind::TimedRecv, RecvBlockingPolicy::Deadline(dl))
        };
        let payload_target = if is_kernel_task {
            RecvPayloadTarget::KernelRegister
        } else {
            RecvPayloadTarget::UserMemory {
                ptr: payload_ptr,
                len: payload_len,
            }
        };
        RecvRequest {
            kind,
            requester_tid,
            recv_cap,
            payload_target,
            meta_target: RecvMetaTarget::None,
            blocking,
            transfer: RecvTransferPolicy::LegacyFull,
            map_intent: RecvMapIntent::None,
        }
    }

    /// Decode a recv-v2 request into a canonical request.
    ///
    /// When `meta_ptr == 0` or `meta_len < META_V2_MIN_LEN` the meta target
    /// is `None` (treated as legacy recv without v2 metadata).
    pub(crate) fn from_recv_v2(
        requester_tid: u64,
        recv_cap: CapId,
        payload_ptr: usize,
        payload_len: usize,
        meta_ptr: usize,
        meta_len: usize,
        is_kernel_task: bool,
    ) -> Self {
        let payload_target = if is_kernel_task {
            RecvPayloadTarget::KernelRegister
        } else {
            RecvPayloadTarget::UserMemory {
                ptr: payload_ptr,
                len: payload_len,
            }
        };
        let meta_target = if meta_ptr != 0 && meta_len >= META_V2_MIN_LEN {
            RecvMetaTarget::V2 {
                ptr: meta_ptr,
                len: meta_len,
            }
        } else {
            RecvMetaTarget::None
        };
        RecvRequest {
            kind: RecvRequestKind::LegacyRecv,
            requester_tid,
            recv_cap,
            payload_target,
            meta_target,
            blocking: RecvBlockingPolicy::WaitForever,
            transfer: RecvTransferPolicy::LegacyFull,
            map_intent: RecvMapIntent::None,
        }
    }

    /// Decode a legacy mapped-receive request into a canonical request.
    ///
    /// The mapped-receive path currently lives entirely on the global-lock full
    /// path. This adapter is provided for documentation and future conversion;
    /// `plan_recv_core` will return `FallbackRequired` for this request shape
    /// until the user-ASID writeback semantics are resolved.
    pub(crate) fn from_legacy_mapped_recv(
        requester_tid: u64,
        recv_cap: CapId,
        payload_ptr: usize,
        payload_len: usize,
        map_intent: RecvMapIntent,
    ) -> Self {
        RecvRequest {
            kind: RecvRequestKind::LegacyRecv,
            requester_tid,
            recv_cap,
            payload_target: RecvPayloadTarget::UserMemory {
                ptr: payload_ptr,
                len: payload_len,
            },
            meta_target: RecvMetaTarget::None,
            blocking: RecvBlockingPolicy::WaitForever,
            transfer: RecvTransferPolicy::LegacyFull,
            map_intent,
        }
    }

    /// Build a future `recv_shared_v3` request descriptor.
    ///
    /// **Helper-only / test-only.** This adapter is NOT routed through any live
    /// syscall dispatch path and does NOT add a public syscall number.  It
    /// exists solely to model future v3 requests for design validation and
    /// adapter equivalence tests.
    /// Build a `RecvRequest` from a validated `RecvSharedV3Request` ABI record.
    ///
    /// Calls `validate_v3_request` internally; returns `Err` on validation failure.
    /// The resulting request always has `kind = SharedV3Future`, so
    /// `plan_recv_core` will return `FallbackRequired(SharedV3HelperOnly)` —
    /// no live syscall dispatch is triggered (Stage 40+41 scaffold).
    pub(crate) fn from_v3_abi_request(
        requester_tid: u64,
        abi: &recv_shared_v3::RecvSharedV3Request,
    ) -> Result<Self, recv_shared_v3::RecvSharedV3Error> {
        recv_shared_v3::validate_v3_request(abi)?;
        let map_intent = if abi.map_intent == 0 {
            RecvMapIntent::None
        } else if abi.map_intent & recv_shared_v3::MAP_WRITE != 0 {
            RecvMapIntent::ReadWrite
        } else {
            RecvMapIntent::ReadOnly
        };
        let blocking = match abi.timeout_ticks {
            0 => RecvBlockingPolicy::NoWait,
            u64::MAX => RecvBlockingPolicy::WaitForever,
            dl => RecvBlockingPolicy::Deadline(dl),
        };
        let payload_target = RecvPayloadTarget::UserMemory {
            ptr: abi.payload_ptr as usize,
            len: abi.payload_len as usize,
        };
        let meta_target = if abi.metadata_ptr != 0
            && abi.metadata_len >= recv_shared_v3::V3_MIN_OUTPUT_LEN as u64
        {
            RecvMetaTarget::V3Future {
                ptr: abi.metadata_ptr as usize,
                len: abi.metadata_len as usize,
            }
        } else {
            RecvMetaTarget::None
        };
        Ok(RecvRequest {
            kind: RecvRequestKind::SharedV3Future,
            requester_tid,
            recv_cap: CapId(abi.endpoint_cap),
            payload_target,
            meta_target,
            blocking,
            transfer: RecvTransferPolicy::LegacyFull,
            map_intent,
        })
    }

    #[cfg(test)]
    pub(crate) fn future_shared_v3(
        requester_tid: u64,
        recv_cap: CapId,
        payload_ptr: usize,
        payload_len: usize,
        metadata_ptr: usize,
        metadata_len: usize,
        map_intent: RecvMapIntent,
        timeout: Option<u64>,
    ) -> Self {
        let blocking = match timeout {
            None => RecvBlockingPolicy::WaitForever,
            Some(0) => RecvBlockingPolicy::NoWait,
            Some(dl) => RecvBlockingPolicy::Deadline(dl),
        };
        RecvRequest {
            kind: RecvRequestKind::SharedV3Future,
            requester_tid,
            recv_cap,
            payload_target: RecvPayloadTarget::UserMemory {
                ptr: payload_ptr,
                len: payload_len,
            },
            meta_target: RecvMetaTarget::V3Future {
                ptr: metadata_ptr,
                len: metadata_len,
            },
            blocking,
            transfer: RecvTransferPolicy::LegacyFull,
            map_intent,
        }
    }
}

// ─── Outcome model ────────────────────────────────────────────────────────────

/// Pending capability materialization for a cap-transfer or reply-cap message
/// dequeued on the split path.
///
/// Produced by [`try_recv_core_user_plain`], [`try_recv_core_user_plain_v2`], and
/// [`try_recv_core_kernel_plain`] when the dequeued message has
/// `FLAG_CAP_TRANSFER`, `FLAG_CAP_TRANSFER_PLAIN`, or `FLAG_REPLY_CAP` set.
///
/// The caller in `syscall.rs` must call `materialize_received_message_cap` using
/// this plan BEFORE executing the user-space writeback.  If the writeback
/// subsequently fails, the caller must call `rollback_materialized_recv_cap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecvCapTransferPlan {
    /// Raw transfer envelope handle from `msg.transferred_cap()`.
    pub raw_handle: u64,
    /// True when `FLAG_REPLY_CAP` is set (direct-mint path); false for
    /// `FLAG_CAP_TRANSFER` / `FLAG_CAP_TRANSFER_PLAIN` (delegation path).
    pub is_reply_cap: bool,
}

/// Why the canonical receive engine delegated to the global-lock full path.
///
/// This enum is part of the documented copy-failure semantics table in
/// `doc/KERNEL_LOCKING.md §52`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackReason {
    /// Receiver has a user ASID and the request shape is not narrow-plain-eligible:
    /// `map_intent != None` (mapped receive).  Plain user-ASID recv without
    /// map_intent is now `UserPlainEligible` (see §54); plain recv-v2 without
    /// map_intent is now `UserPlainV2Eligible` (see §55).  Only mapped/non-plain
    /// requests remain here.
    UserAsidCopySemantics,
    /// recv-v2 or v3-future metadata output pointer with a kernel-task receiver,
    /// or v3-future meta with a user-ASID receiver.  User-ASID + V2 meta +
    /// no map_intent is promoted to [`RecvPlan::UserPlainV2Eligible`] (Stage 37).
    RecvV2MetaUserCopy,
    /// Timeout/deadline path requires scheduler interaction.
    TimeoutScheduler,
    /// Reserved — cap-transfer on the split path is now handled by
    /// [`try_recv_core_user_plain`] / [`try_recv_core_user_plain_v2`] /
    /// [`try_recv_core_kernel_plain`] using [`RecvCapTransferPlan`] in the
    /// delivery.  This variant is no longer produced by those functions in
    /// Stage 42+43.  It is kept for external callers that may still distinguish
    /// the reason, and for the sender-waiter-with-cap-transfer fallback case
    /// (deferred to a future stage).
    CapTransfer,
    /// Sender-waiter present but split-unsafe: either the sender-waiter's message
    /// carries cap-transfer / reply-cap flags (requires capability materialization
    /// on refill, which the split path cannot perform), or the sender-waiter queue
    /// is sparse (position 0 is empty but later slots are occupied — indicates a
    /// timed-out sender was removed without compacting the queue).
    ///
    /// Note: a sender-waiter with a **plain** (unflagged) message is now handled
    /// correctly — the dequeued first message is returned as [`RecvOutcome::Delivered`]
    /// with [`RecvSchedulerWakePlan::WakeSender`], applied before writeback.  Only
    /// the cases above (complex message or sparse queue) still produce this fallback.
    SenderWaiterWake,
    /// Empty queue with a blocking policy; requires task block / scheduler.
    Blocking,
    /// Future `recv_shared_v3` request: no live dispatch path exists yet.
    SharedV3HelperOnly,
}

/// Deferred scheduler wake plan produced alongside a delivery.
///
/// Must be applied **after all locks are released**.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvSchedulerWakePlan {
    None,
    WakeSender(super::ipc::SenderWakeTarget),
}

/// How the received payload should be written after the IPC dequeue.
///
/// The plan carries everything needed for the writeback so it can be applied
/// after `ipc_state_lock` (rank 3) is released.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvWritebackPlan {
    /// Kernel task: write `sender_tid` into `ret0`, `raw_len` into `ret1`,
    /// and pack the inline payload words into `arg[3]`/`arg[4]`.
    KernelRegister { sender_tid: usize, raw_len: usize },
    /// User-ASID task: copy the message payload to `ptr` in user space.
    ///
    /// `user_buf_len` is the **capacity** of the caller's buffer (from
    /// `RecvPayloadTarget::UserMemory.len`).  The actual payload to copy is
    /// `delivery.msg.as_slice()`.  The undersized check (`user_buf_len <
    /// payload.len()`) is performed by [`execute_user_asid_plain_writeback`].
    ///
    /// **Stage 36:** live-enabled for narrow plain recv (no meta, no map).
    UserMemory {
        ptr: usize,
        user_buf_len: usize,
        sender_tid: usize,
    },
    /// User-ASID task with recv-v2 metadata: write the 40-byte `IpcRecvMetaV2`
    /// struct to `meta_ptr` first, then copy the payload to `ptr`.
    ///
    /// `meta_ptr`/`meta_len` are the caller's meta buffer (`RecvMetaTarget::V2`).
    /// `user_buf_len` is the payload buffer capacity.  Both copies are performed
    /// by [`execute_user_asid_plain_v2_writeback`] in meta-first order.
    ///
    /// **Stage 37:** live-enabled for user-ASID plain recv-v2 (no map).
    UserMemoryV2 {
        ptr: usize,
        user_buf_len: usize,
        sender_tid: usize,
        meta_ptr: usize,
        meta_len: usize,
    },
}

/// A message delivery produced by the canonical receive engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecvDelivery {
    /// The dequeued message.
    pub msg: Message,
    /// Frame writeback instructions.
    pub writeback: RecvWritebackPlan,
    /// Deferred sender wake to apply after all locks release.
    pub scheduler: RecvSchedulerWakePlan,
    /// Stage 42+43: if `Some`, the caller must call `materialize_received_message_cap`
    /// BEFORE the writeback, then `rollback_materialized_recv_cap` on writeback
    /// failure (meta fault or undersized payload).
    pub cap_transfer: Option<RecvCapTransferPlan>,
}

/// Outcome of a `try_recv_core_kernel_plain` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecvOutcome {
    /// A plain message was dequeued; caller applies `delivery.writeback` and
    /// `delivery.scheduler` to the frame and scheduler respectively.
    Delivered(RecvDelivery),
    /// No message available (empty queue); caller handles blocking or
    /// returns `WouldBlock` to userspace.
    WouldBlock,
    /// Timed-out (not produced by `try_recv_core_kernel_plain` directly;
    /// reserved for future timed-recv integration).
    TimedOut,
    /// The core cannot service this request on the split path; caller
    /// **must** use the unchanged global-lock full path.
    FallbackRequired(FallbackReason),
    /// Domain error identical to what the global-lock path would return.
    Error(KernelError),
}

// ─── Cap-transfer plan helper ─────────────────────────────────────────────────

/// Extract a [`RecvCapTransferPlan`] from a dequeued message, if applicable.
///
/// Returns `Some` if the message has `FLAG_REPLY_CAP`, `FLAG_CAP_TRANSFER`, or
/// `FLAG_CAP_TRANSFER_PLAIN` AND `transferred_cap()` is `Some`. Returns `None`
/// for plain (unflagged) messages.
///
/// VALIDATION: SPLIT_FAST_PATH_ONLY
/// Stage 101 / D1 pre-audit: this helper extracts the plan that the syscall-side
/// caller (`materialize_received_message_cap`) will use. Today the materialize
/// step still runs under the same `&mut KernelState` as the split-recv adapter
/// (i.e. inside the SharedKernel::with closure), so cap materialization is NOT
/// rank-4 split-wired yet. D1 (Stage 102+) splits Phase A (rank 3 dequeue
/// here) from Phase B (rank 4 materialize) from Phase C (writeback).
/// See doc/KERNEL_UNLOCKING.md
pub(crate) fn extract_cap_transfer_plan(msg: &Message) -> Option<RecvCapTransferPlan> {
    let raw_handle = msg.transferred_cap()?.0;
    let is_reply_cap = (msg.flags & Message::FLAG_REPLY_CAP) != 0;
    Some(RecvCapTransferPlan {
        raw_handle,
        is_reply_cap,
    })
}

// ─── Core planning ────────────────────────────────────────────────────────────

/// Split-eligibility plan based on the **request shape alone**.
///
/// No IPC state is read here; the actual dequeue may still produce a fallback
/// for reasons determined at dequeue time (empty queue, sender-waiter, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvPlan {
    /// Kernel task (no user ASID), no meta: compatible with the fast
    /// kernel-plain split path.  Execute via [`try_recv_core_kernel_plain`].
    KernelPlainEligible,
    /// **Stage 36:** User-ASID plain recv (no meta, no map_intent).
    /// Compatible with the user-plain split path.
    /// Execute via [`try_recv_core_user_plain`] then
    /// [`execute_user_asid_plain_writeback`].  Copy-failure semantics proven
    /// equivalent to the full path (see `doc/KERNEL_LOCKING.md §54`).
    UserPlainEligible,
    /// **Stage 37:** User-ASID recv-v2 plain recv (V2 meta, no map_intent).
    /// Compatible with the user-plain-v2 split path.
    /// Execute via [`try_recv_core_user_plain_v2`] then
    /// [`execute_user_asid_plain_v2_writeback`].  Meta-first copy ordering and
    /// all three failure modes proven equivalent to the full path (see §55).
    UserPlainV2Eligible,
    /// U9-RECV-BLOCK1 §1(c) — **kernel-register payload WITH a recv-v2 metadata buffer**: the
    /// message is taken and materialized, and the metadata write then faults.
    ///
    /// This used to be `FallbackRequired(RecvV2MetaUserCopy)`, refused BEFORE the dequeue on the
    /// reasoning that "no user ASID exists to copy to". The reasoning is right and the
    /// disposition was wrong: the canonical owner does not refuse either, it proceeds and faults,
    /// and where it faults decides what the caller observes.
    ///
    /// `handle_ipc_recv_result_with_empty_error` computes
    /// `recv_v2_meta_written = meta_ptr != 0 && meta_len >= 40` from the caller's arguments — it
    /// never asks whether the receiver has an address space — encodes the struct, and calls
    /// `copy_to_current_user`, which is `task_asid(tid).ok_or(KernelError::UserMemoryFault)`
    /// (`user_memory_state.rs:325`) and maps to `SyscallError::PageFault`. By then the message is
    /// CONSUMED and the transferred capability is MINTED, so the canonical outcome is a fault
    /// *plus* the rollback that undoes the mint and clears the return lane — not a receive that
    /// never happened.
    ///
    /// Refusing earlier would have moved the error ahead of the dequeue and turned a consumed
    /// message into an unconsumed one. The plan therefore says "kernel register, and a metadata
    /// write is owed", and the owner performs it and fails where the canonical owner fails.
    KernelRegisterV2MetaFaults,
    /// The request requires the global-lock full path.
    FallbackRequired(FallbackReason),
}

/// Check whether a receive request is eligible for a split path based on its
/// **shape alone**.
///
/// This is a pure function: no kernel state is accessed.  The actual dequeue
/// may still fall back for runtime reasons (empty queue, cap-transfer message
/// at queue head, etc.).
///
/// # Return values
///
/// - [`RecvPlan::KernelPlainEligible`] — kernel task, no meta; use
///   [`try_recv_core_kernel_plain`].
/// - [`RecvPlan::UserPlainEligible`] — user-ASID, no meta, no map_intent;
///   use [`try_recv_core_user_plain`] + [`execute_user_asid_plain_writeback`].
///   Copy-failure semantics proven equivalent to full path (§54).
/// - [`RecvPlan::UserPlainV2Eligible`] — user-ASID, V2 meta, no map_intent;
///   use [`try_recv_core_user_plain_v2`] + [`execute_user_asid_plain_v2_writeback`].
///   Meta-first ordering and all failure modes proven equivalent (§55).
/// - [`RecvPlan::FallbackRequired`] — everything else; use global-lock path.
pub(crate) fn plan_recv_core(request: &RecvRequest) -> RecvPlan {
    // Future v3 is helper-only: never route to live engine.
    if matches!(request.kind, RecvRequestKind::SharedV3Future) {
        return RecvPlan::FallbackRequired(FallbackReason::SharedV3HelperOnly);
    }

    match request.payload_target {
        RecvPayloadTarget::KernelRegister => {
            // U9-RECV-BLOCK1 §1(c): a V2 metadata buffer on a kernel-register receive is owed a
            // write that cannot succeed — but the canonical owner discovers that at the COPY,
            // after the dequeue and the mint, and answers `PageFault` with a rollback. Saying so
            // here keeps the failure where the canonical route puts it.
            //
            // `V3Future` keeps the fallback: it is a helper-only shape neither
            // `from_legacy_ipc_recv` nor `from_ipc_recv_timeout` can produce, so it has no
            // production outcome to match and inventing one would be inventing a population.
            if matches!(request.meta_target, RecvMetaTarget::V3Future { .. }) {
                return RecvPlan::FallbackRequired(FallbackReason::RecvV2MetaUserCopy);
            }
            if matches!(request.meta_target, RecvMetaTarget::V2 { .. }) {
                return RecvPlan::KernelRegisterV2MetaFaults;
            }
            RecvPlan::KernelPlainEligible
        }
        RecvPayloadTarget::UserMemory { .. } => {
            // Mapped receive (map_intent != None) requires page-table operations
            // and region-descriptor copy not yet split-extracted.
            if request.map_intent != RecvMapIntent::None {
                return RecvPlan::FallbackRequired(FallbackReason::UserAsidCopySemantics);
            }
            match request.meta_target {
                // V3Future meta is helper-only; fall back regardless of payload target.
                RecvMetaTarget::V3Future { .. } => {
                    RecvPlan::FallbackRequired(FallbackReason::RecvV2MetaUserCopy)
                }
                // Stage 37: V2 meta + user-ASID + no map_intent → live recv-v2 split path.
                // Meta-first copy ordering and failure modes proven equivalent (§55).
                RecvMetaTarget::V2 { .. } => RecvPlan::UserPlainV2Eligible,
                // Stage 36: no meta + user-ASID + no map_intent → live plain split path (§54).
                RecvMetaTarget::None => RecvPlan::UserPlainEligible,
            }
        }
    }
}

// ─── Core execution ───────────────────────────────────────────────────────────

// ─── Stage 36: user-ASID plain recv execution ────────────────────────────────

/// Outcome of a user-ASID plain writeback attempt (`execute_user_asid_plain_writeback`).
///
/// The caller in `syscall.rs` maps each variant to the appropriate frame state
/// and error/fault path — matching the global-lock full path exactly (§54).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvUserWritebackOutcome {
    /// Payload copied successfully.  Caller should call
    /// `frame.set_ok(sender_tid, copied_len, frame.ret2())`.
    Ok,
    /// User buffer capacity (`user_buf_len`) was smaller than the message
    /// payload.  Message consumed.  Caller should return `Err(InvalidArgs)`.
    UndersizedBuffer,
    /// `copy_to_current_user` returned `UserMemoryFault`.  Message consumed.
    /// Caller should call `record_user_fault(kernel, frame, user_ptr, Write)`
    /// and return `Ok(())`.
    CopyFault { user_ptr: usize },
}

/// Execute the fast user-ASID plain split recv path.
///
/// Attempts to dequeue one plain (unflagged) message from `endpoint` under
/// the IPC domain (`ipc_state_lock`, rank 3) and returns a [`RecvDelivery`]
/// with a `UserMemory` writeback plan.  The ipc_state_lock is released before
/// this function returns.  The actual user-space copy is performed by the
/// caller via [`execute_user_asid_plain_writeback`].
///
/// # Preconditions (caller-enforced via [`plan_recv_core`])
///
/// - `request.payload_target == UserMemory { .. }`
/// - `request.meta_target == None`
/// - `request.map_intent == None`
/// - No capability lock or `ipc_state_lock` held by caller.
///
/// # Lock order
///
/// Acquires and releases `ipc_state_lock` (rank 3) only.
/// Must not be called while holding scheduler (1), task (2), or cap (4) locks.
/// User-ASID plain queued-recv core. U9-C: dequeue + the shared mapping.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn try_recv_core_user_plain(
    kernel: &mut KernelState,
    request: &RecvRequest,
    endpoint: CapObject,
) -> RecvOutcome {
    let _ = request;
    let endpoint_idx = match kernel.resolve_endpoint_index(endpoint) {
        Ok(idx) => idx,
        Err(e) => return RecvOutcome::Error(e),
    };
    // Stage 42+43: cap-transfer-aware dequeue; materialization is deferred to the caller
    // through the delivery's `RecvCapTransferPlan`.
    let result = kernel.ipc_try_recv_queued_with_cap_transfer(endpoint_idx);
    if queued_recv_result_delivered(&result) {
        kernel.note_endpoint_only_queued_recv_split();
    }
    map_queued_recv_outcome(result, |_msg, sender_tid| {
        user_memory_plan(request, sender_tid)
    })
}

/// U9-XFER1 §3 — the NON-CONSUMING twin of [`try_recv_core_user_plain`], for NR 30.
///
/// Produces the SAME `RecvDelivery` shape from the SAME gates, built from a PEEK instead of a
/// dequeue. Nothing is consumed and no sender is settled, so every fallible step NR 30 performs
/// next — minting the transferred capability, resolving the object, mapping its pages, registering
/// the active-transfer entry — happens while the message is still the sender's.
///
/// The returned delivery's `scheduler` is deliberately `None`: the sender's wake belongs to the
/// COMMIT, not to the plan, and is produced by
/// [`KernelState::commit_peeked_recv_with_cap_transfer`] when it actually consumes the message.
pub(crate) fn peek_recv_core_user_plain(
    kernel: &mut KernelState,
    request: &RecvRequest,
    endpoint: CapObject,
) -> RecvOutcome {
    let endpoint_idx = match kernel.resolve_endpoint_index(endpoint) {
        Ok(idx) => idx,
        Err(e) => return RecvOutcome::Error(e),
    };
    let peeked = kernel.peek_queued_with_cap_transfer(endpoint_idx);
    map_queued_recv_outcome(
        match peeked {
            crate::kernel::boot::IpcEndpointPeekResult::Peeked(msg) => {
                IpcEndpointRecvResult::Received(msg)
            }
            crate::kernel::boot::IpcEndpointPeekResult::Ineligible(reason) => {
                IpcEndpointRecvResult::Ineligible(reason)
            }
        },
        |_msg, sender_tid| user_memory_plan(request, sender_tid),
    )
}

/// Perform the user-space copy for a dequeued plain message.
///
/// Called after the ipc_state_lock (rank 3) is released.  The global lock
/// (state spinlock) may still be held by the caller — that is not prohibited
/// by the hard rules, which only forbid holding `ipc_state_lock` or the
/// capability lock during user copies.
///
/// Returns [`RecvUserWritebackOutcome`]; the caller applies frame writes and
/// fault recording based on the outcome.  This matches the global-lock full
/// path semantics exactly (see `doc/KERNEL_LOCKING.md §54`):
///
/// - Undersized buffer → `UndersizedBuffer` (message consumed, same as full path `Err(InvalidArgs)`)
/// - `UserMemoryFault` → `CopyFault` (message consumed, same as full path `record_user_fault + Ok()`)
/// - Success → `Ok` (message delivered to user)
pub(crate) fn execute_user_asid_plain_writeback(
    kernel: &mut KernelState,
    delivery: &RecvDelivery,
) -> RecvUserWritebackOutcome {
    let (ptr, user_buf_len) = match delivery.writeback {
        RecvWritebackPlan::UserMemory {
            ptr, user_buf_len, ..
        } => (ptr, user_buf_len),
        _ => unreachable!("execute_user_asid_plain_writeback: non-UserMemory plan"),
    };
    let payload = delivery.msg.as_slice();
    if user_buf_len < payload.len() {
        return RecvUserWritebackOutcome::UndersizedBuffer;
    }
    match kernel.copy_to_current_user(ptr, payload) {
        Ok(()) => RecvUserWritebackOutcome::Ok,
        Err(KernelError::UserMemoryFault) => RecvUserWritebackOutcome::CopyFault { user_ptr: ptr },
        Err(_) => RecvUserWritebackOutcome::CopyFault { user_ptr: ptr },
    }
}

// ─── Stage 37: user-ASID recv-v2 plain recv execution ────────────────────────

/// Outcome of a user-ASID recv-v2 plain writeback attempt.
///
/// The caller in `syscall.rs` maps each variant to the exact frame state and
/// return value that the global-lock full path produces (§55).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvV2WritebackOutcome {
    /// Meta struct and payload both copied successfully.
    /// Caller should call `frame.set_ok(0, payload_len, frame.ret2())`.
    /// (`ret0 = 0` in recv-v2 mode, matching the full path.)
    Ok,
    /// Meta copy succeeded but the user payload buffer was too small.
    /// Message consumed.  Caller should return `Err(InvalidArgs)`.
    PayloadUndersized,
    /// `copy_to_current_user` returned `UserMemoryFault` for the **meta** buffer.
    /// Message consumed.  Caller should return `Err(SyscallError::PageFault)`,
    /// matching the full-path `return Err(SyscallError::from(copy_err))` (§55).
    MetaCopyFault { meta_ptr: usize },
    /// Meta copy succeeded but `copy_to_current_user` failed for the payload.
    /// Message consumed.  Caller should call `record_user_fault(kernel, frame,
    /// user_ptr, Write)` and return `Ok(())`.
    PayloadCopyFault { user_ptr: usize },
}

/// Perform the user-space copies for a dequeued recv-v2 plain message.
///
/// Called after the ipc_state_lock (rank 3) is released.  Copy ordering
/// matches the global-lock full path **exactly** (§55): meta struct is written
/// first, payload second.  All three failure modes are reproduced:
///
/// - Meta `UserMemoryFault` → `MetaCopyFault` (message consumed; caller returns
///   `Err(PageFault)`, matching the full-path `return Err(SyscallError::from(copy_err))`)
/// - Payload undersized (after meta succeeds) → `PayloadUndersized` (message consumed;
///   caller returns `Err(InvalidArgs)`)
/// - Payload `UserMemoryFault` (after meta succeeds) → `PayloadCopyFault` (message
///   consumed; caller calls `record_user_fault + Ok()`)
///
/// For plain messages: `recv_meta_flags = 0`, `recv_local_transfer = None`,
/// no cap rollback on any failure.  `app_payload = msg.as_slice()` (no prefix
/// stripping).  Transfer-cap field in meta = `Message::NO_TRANSFER_CAP`.
///
/// **Stage 187A:** the live queued-split caller moved to the boundary sibling
/// [`execute_user_asid_plain_v2_writeback_boundary`] (186E seam copy after the
/// global-lock borrow drops). This `&mut KernelState` version is retained
/// unchanged for the §55 semantics-equivalence regression tests, mirroring the
/// retained Stage 31 `try_split_recv_queued_plain_into_frame_locked` pattern.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn execute_user_asid_plain_v2_writeback(
    kernel: &mut KernelState,
    delivery: &RecvDelivery,
) -> RecvV2WritebackOutcome {
    let (ptr, user_buf_len, meta_ptr) = match delivery.writeback {
        RecvWritebackPlan::UserMemoryV2 {
            ptr,
            user_buf_len,
            meta_ptr,
            ..
        } => (ptr, user_buf_len, meta_ptr),
        _ => unreachable!("execute_user_asid_plain_v2_writeback: non-UserMemoryV2 plan"),
    };
    let msg = &delivery.msg;
    let app_payload = msg.as_slice();

    // Build the 40-byte IpcRecvMetaV2 struct via the single recv-v2 codec.
    // Stage 155: byte-identical to the prior inline encoding and to
    // handle_ipc_recv_result_with_empty_error (§55). For this plain user-ASID
    // split path: status ([0..8]) and sender ([32..40]) both = msg.sender_tid.0
    // (same value for 64-bit usize); [10..12] = msg.flags; cap id =
    // NO_TRANSFER_CAP and recv_meta_flags = 0 (plain: no reply/transfer flags).
    let meta = crate::kernel::syscall::ipc_recv_core::encode_recv_v2_meta(
        msg.sender_tid.0,
        msg.opcode,
        msg.flags,
        app_payload.len() as u32,
        Message::NO_TRANSFER_CAP,
        0,
        msg.sender_tid.0,
    );

    // Copy meta FIRST — matching full-path ordering (§55).
    // On fault: message consumed, caller returns Err(PageFault) (no cap rollback for plain).
    match kernel.copy_to_current_user(meta_ptr, &meta) {
        Ok(()) => {}
        Err(KernelError::UserMemoryFault) => {
            return RecvV2WritebackOutcome::MetaCopyFault { meta_ptr };
        }
        Err(_) => return RecvV2WritebackOutcome::MetaCopyFault { meta_ptr },
    }

    // Undersized buffer check — after meta copy succeeds; message consumed on failure.
    if user_buf_len < app_payload.len() {
        return RecvV2WritebackOutcome::PayloadUndersized;
    }

    // Copy payload SECOND — matching full-path ordering (§55).
    // On fault: message consumed, caller calls record_user_fault + Ok().
    match kernel.copy_to_current_user(ptr, app_payload) {
        Ok(()) => RecvV2WritebackOutcome::Ok,
        Err(KernelError::UserMemoryFault) => {
            RecvV2WritebackOutcome::PayloadCopyFault { user_ptr: ptr }
        }
        Err(_) => RecvV2WritebackOutcome::PayloadCopyFault { user_ptr: ptr },
    }
}

// ─── Stage 187A: recv delivery boundary split (Phase B user-copy seam) ────────

/// Stage 187A — by-value snapshot of a queued-split recv delivery whose
/// user-space writeback is deferred past the global-lock boundary.
///
/// Produced by `try_split_recv_queued_plain_with_snapshot_locked` (Phase A,
/// inside `with_cpu`) AFTER the dequeue, cap materialization, and sender wake
/// have completed under the global lock — i.e. everything except the user copy.
/// Consumed by `SharedKernel` (Phase B/C, runtime.rs) AFTER the `with_cpu`
/// closure returns and the broad `&mut KernelState` borrow is dead.
///
/// Contains ONLY owned values — no `&mut KernelState`, no borrowed subsystem
/// references — so the 186E user-copy seam can run against it without aliasing
/// the (already released) global-lock borrow. It carries NO sender-local CapId:
/// `materialized_cap` is the RECEIVER-local cap already minted in Phase A,
/// carried solely so a writeback failure can roll it back (legacy §58
/// semantics), never as transferable authority.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct RecvBoundaryUserCopySnapshot {
    /// Receiver's ASID captured in Phase A (same resolution
    /// `copy_to_current_user` performs: `current_tid → task_asid`). `None`
    /// maps to the same fault outcome the legacy copy would produce.
    pub(crate) asid: Option<crate::kernel::vm::Asid>,
    /// Receiver TID (the current task in Phase A; needed for cap rollback).
    pub(crate) receiver_tid: u64,
    /// The dequeued message, by value (one-shot: consumed in Phase A, never
    /// re-dequeued; a Phase B failure consumes it exactly like legacy).
    pub(crate) msg: Message,
    /// The writeback plan (`UserMemory` or `UserMemoryV2` only).
    pub(crate) writeback: RecvWritebackPlan,
    /// Receiver-local cap minted in Phase A (for rollback on writeback
    /// failure), plus whether it is a reply cap (selects the rollback flavor).
    pub(crate) materialized_cap: Option<u64>,
    /// Reply-cap flag for the rollback flavor (legacy §58).
    pub(crate) is_reply_cap: bool,
    /// U9-C — when the materialized cap is a Reply cap, the EXACT reply record it was aliased
    /// from. Present only for the reply class; `None` for plain and ordinary caps, which keep
    /// the unchanged broad rollback. The rollback needs the record identity so a reused slot or
    /// an advanced record is refused rather than a successor's alias cleared.
    pub reply_record: Option<(usize, u64)>,
}

/// Stage 187B — by-value snapshot of an **ordinary** cap-transfer queued-split
/// recv delivery whose cap materialization AND user writeback are BOTH deferred
/// past the global-lock boundary, so the cap is minted through the Stage
/// 186D2/186D3 cap-transfer seam (not the legacy in-lock router).
///
/// Produced by `try_split_recv_queued_plain_with_snapshot_locked` (Phase A,
/// inside `with_cpu`) for a NON-shared-region ordinary transfer
/// (`FLAG_CAP_TRANSFER`/`FLAG_CAP_TRANSFER_PLAIN`, non-reply) to a user-ASID
/// receiver, AFTER the transfer envelope has been consumed once under
/// `ipc_state_lock` (rank 3) and the source object/rights + receiver cnode
/// resolved. It carries ONLY owned identity — no `&mut KernelState`, no borrows,
/// and **no sender-local CapId as receiver authority**: `source_cap` is carried
/// solely as the delegation-link parent edge (bookkeeping), never resolved-to-
/// mint; the receiver-local CapId is freshly minted by the seam in Phase B.
///
/// The deferred sender wake (`wake_tid`) is applied in Phase B AFTER the seam
/// mint and BEFORE the user writeback — preserving the §56/§58 order
/// `materialize → wake → writeback` (the reason materialization is not done
/// before the wake decision, per the Stage 187B contract).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct RecvBoundaryOrdinaryCapSnapshot {
    /// Receiver's destination cnode (resolved in Phase A under the lock).
    pub(crate) receiver_cnode: super::capabilities::CNodeId,
    /// The transferred object identity (resolved from the consumed envelope's
    /// source capability). Never a Reply object on this path.
    pub(crate) object: CapObject,
    /// Attenuated rights (the source capability's rights; the legacy grant's
    /// `derive(source_rights)` is a no-op — byte-identical minted rights).
    pub(crate) rights: super::capabilities::CapRights,
    /// Source task TID — delegation-link parent owner (bookkeeping only).
    pub(crate) source_tid: u64,
    /// Source CapId — delegation-link parent edge (bookkeeping only; NEVER
    /// receiver authority).
    pub(crate) source_cap: CapId,
    /// Deferred sender-waiter wake, applied in Phase B after the seam mint and
    /// before the user writeback.
    pub(crate) wake_tid: Option<super::ipc::SenderWakeTarget>,
    /// Receiver ASID (Phase A resolution); `None` faults identically to legacy.
    pub(crate) asid: Option<crate::kernel::vm::Asid>,
    /// Receiver TID (delegation dest + rollback target).
    pub(crate) receiver_tid: u64,
    /// The dequeued message, by value (one-shot: envelope already consumed).
    pub(crate) msg: Message,
    /// The user writeback plan (`UserMemory` or `UserMemoryV2` only).
    pub(crate) writeback: RecvWritebackPlan,
}

/// U9-RECV-QUEUE1 §2 — by-value snapshot of a queued **shared-region** transfer
/// (`OPCODE_SHARED_MEM`) to a user-ASID receiver, taken after the rank-3 dequeue and before any
/// of the receiver-side transaction has run.
///
/// This class is not a variant of the ordinary cap transfer: its receiver-side obligations are
/// a mapping, an active-transfer registration and a completely different frame writeback, and
/// they live in `handle_ipc_recv_result_with_empty_error` **after** materialization rather than
/// in the materializer. So it carries what that transaction reads and nothing else.
///
/// Deliberately absent: a metadata pointer/length pair. The map-intent word and the recv-v2
/// metadata slots are read from the caller's own frame at completion time, because NR 2 and
/// NR 5 put them in DIFFERENT argument registers and the canonical result owner reads the frame
/// directly for both. Carrying a decoded pair here would mean choosing one syscall's decode for
/// the other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecvBoundarySharedRegionSnapshot {
    /// The endpoint the message came from — the envelope's binding, re-stated for the
    /// materializer.
    pub(crate) endpoint: CapObject,
    /// Receiver TID (mint target, mapping owner, rollback target).
    pub(crate) receiver_tid: u64,
    /// Receiver ASID, resolved in Phase A. A shared-region delivery only reaches this snapshot
    /// for a user-ASID receiver, so this is `Some` by construction.
    pub(crate) asid: Option<crate::kernel::vm::Asid>,
    /// The dequeued message, by value. Its payload is the `SharedMemoryRegion` descriptor.
    pub(crate) msg: Message,
    /// The receiver's requested mapping base and byte budget — NR 2 and NR 5 both put these in
    /// args 1/2, so there is one decode and it is not syscall-specific.
    pub(crate) user_ptr: usize,
    pub(crate) user_len: usize,
    /// Deferred sender-waiter wake, applied after the mint and before any writeback (§56 order).
    pub(crate) wake_tid: Option<super::ipc::SenderWakeTarget>,
}

/// Stage 187A — Phase B sibling of [`execute_user_asid_plain_writeback`]
/// running on the 186E user-copy seam AFTER the global-lock borrow is dead.
///
/// Byte-identical outcome mapping to the `&mut KernelState` sibling:
/// undersized → `UndersizedBuffer`; copy fault (including a missing ASID,
/// which `copy_to_current_user` maps to `UserMemoryFault`/`TaskMissing`) →
/// `CopyFault`. Takes ONLY `&SharedKernel`; the copy goes through
/// `copy_to_user_split` (VM rank 5 + memory rank 6 seams) — no
/// `ipc_state_lock`, no capability lock, no broad `&mut KernelState`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn execute_user_asid_plain_writeback_boundary(
    shared: &crate::runtime::SharedKernel,
    snapshot: &RecvBoundaryUserCopySnapshot,
) -> RecvUserWritebackOutcome {
    let (ptr, user_buf_len) = match snapshot.writeback {
        RecvWritebackPlan::UserMemory {
            ptr, user_buf_len, ..
        } => (ptr, user_buf_len),
        _ => unreachable!("execute_user_asid_plain_writeback_boundary: non-UserMemory plan"),
    };
    // U9-RX4 — the same canonical receiver-visible projection its recv-v2 sibling applies, for
    // the same reason: the broad legacy receive opens with it, and a framed cap-bearing message
    // copied raw hands the receiver two prefix bytes it does not expect. Identity for a plain
    // message, so that class copies exactly the bytes it copied before.
    let payload =
        crate::kernel::syscall::ipc_recv_core::project_recv_delivery(&snapshot.msg).app_payload;
    if user_buf_len < payload.len() {
        return RecvUserWritebackOutcome::UndersizedBuffer;
    }
    let Some(asid) = snapshot.asid else {
        // Legacy copy_to_current_user maps a missing ASID to UserMemoryFault →
        // the caller's CopyFault arm. Same outcome here.
        return RecvUserWritebackOutcome::CopyFault { user_ptr: ptr };
    };
    match shared.copy_to_user_split(asid, crate::kernel::vm::VirtAddr(ptr as u64), payload) {
        Ok(()) => RecvUserWritebackOutcome::Ok,
        Err(_) => RecvUserWritebackOutcome::CopyFault { user_ptr: ptr },
    }
}

/// Stage 187A — Phase B sibling of [`execute_user_asid_plain_v2_writeback`]
/// running on the 186E user-copy seam AFTER the global-lock borrow is dead.
///
/// Reproduces the §55 meta-first ordering and all three failure modes
/// byte-identically: meta fault → `MetaCopyFault`; payload undersized (after
/// meta succeeds) → `PayloadUndersized`; payload fault → `PayloadCopyFault`.
/// The 40-byte meta encoding is the same single pure `encode_recv_v2_meta`
/// codec with the same plain-path constants (`NO_TRANSFER_CAP`,
/// `recv_meta_flags = 0`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn execute_user_asid_plain_v2_writeback_boundary(
    shared: &crate::runtime::SharedKernel,
    snapshot: &RecvBoundaryUserCopySnapshot,
) -> RecvV2WritebackOutcome {
    let (ptr, user_buf_len, meta_ptr) = match snapshot.writeback {
        RecvWritebackPlan::UserMemoryV2 {
            ptr,
            user_buf_len,
            meta_ptr,
            ..
        } => (ptr, user_buf_len, meta_ptr),
        _ => unreachable!("execute_user_asid_plain_v2_writeback_boundary: non-UserMemoryV2 plan"),
    };
    let msg = &snapshot.msg;
    // U9-RX4 — the SECOND half of the same divergence, in the same owner.
    //
    // The broad receives open with `project_recv_delivery`, described there as the "canonical
    // receiver-visible projection (single rule, shared with every other delivery path)". It
    // strips the two-byte inline opcode prefix a framed cap-bearing message carries, so the
    // receiver sees the APPLICATION opcode and the application payload. This boundary
    // executor read `msg.opcode` and `msg.as_slice()` raw, so the same message that the broad
    // path delivered as `opcode=12 len=8` arrived here as `opcode=0 len=10` — PM's decode then
    // failed on the opcode even once its reply cap was restored.
    //
    // The predicate is `opcode == OPCODE_INLINE && (FLAG_REPLY_CAP | FLAG_CAP_TRANSFER)`, so
    // the projection is the IDENTITY for a plain message: that class copies exactly the bytes
    // it copied before, from exactly the same slice.
    let delivery = crate::kernel::syscall::ipc_recv_core::project_recv_delivery(msg);
    let app_payload = delivery.app_payload;

    // U9-RX4 — THE FIX, and it is one call.
    //
    // Stage 193F surfaced the receiver-local cap for an ORDINARY transfer here but
    // deliberately kept hiding a REPLY cap, on the stated belief that "the reply-cap
    // delivery contract on this queued split depends on the meta reporting no cap".
    // Live evidence contradicted that: PM receives a one-shot reply cap through exactly
    // this writeback, decodes `IpcRecvMetaV2.reply_cap` as `u32::MAX`, answers
    // `PM_RECV_DECODE_FAIL opcode=0 reply_cap=4294967295`, and never replies — leaving its
    // caller blocked for the rest of the boot and the minted cap orphaned in PM's cnode
    // with no CapId ever exposed.
    //
    // The broad blocked-waiter completion derived this correctly the whole time. Rather
    // than copy its derivation into a second place, both now call the ONE projection, so a
    // divergence between what the broad and split receives tell userspace is no longer
    // expressible. Nothing about the layout, the ABI or the plain-message case changes:
    // a plain message still yields `NO_TRANSFER_CAP` + no flags, byte-identically.
    let (meta_cap_id, meta_recv_flags) =
        crate::kernel::syscall::ipc_recv_core::recv_meta_cap_projection(
            msg.flags,
            snapshot.materialized_cap,
        );
    debug_assert!(
        !snapshot.is_reply_cap
            || (msg.flags & Message::FLAG_REPLY_CAP) != 0
            || snapshot.materialized_cap.is_none(),
        "a snapshot flagged as a reply cap must carry a reply-cap message"
    );

    // Same single pure recv-v2 codec, same plain-path constants as the
    // `&mut KernelState` sibling (§55 / Stage 155 convergence).
    let meta = crate::kernel::syscall::ipc_recv_core::encode_recv_v2_meta(
        msg.sender_tid.0,
        delivery.app_opcode,
        msg.flags,
        app_payload.len() as u32,
        meta_cap_id,
        meta_recv_flags,
        msg.sender_tid.0,
    );

    let Some(asid) = snapshot.asid else {
        // Missing ASID surfaces at the FIRST copy (meta) exactly as the legacy
        // copy_to_current_user would fault there.
        return RecvV2WritebackOutcome::MetaCopyFault { meta_ptr };
    };

    // Copy meta FIRST — §55 ordering.
    match shared.copy_to_user_split(asid, crate::kernel::vm::VirtAddr(meta_ptr as u64), &meta) {
        Ok(()) => {}
        Err(_) => return RecvV2WritebackOutcome::MetaCopyFault { meta_ptr },
    }

    // Undersized check — after meta copy succeeds (message consumed on failure).
    if user_buf_len < app_payload.len() {
        return RecvV2WritebackOutcome::PayloadUndersized;
    }

    // Copy payload SECOND — §55 ordering.
    match shared.copy_to_user_split(asid, crate::kernel::vm::VirtAddr(ptr as u64), app_payload) {
        Ok(()) => RecvV2WritebackOutcome::Ok,
        Err(_) => RecvV2WritebackOutcome::PayloadCopyFault { user_ptr: ptr },
    }
}

// ─── recv_shared_v3 scaffold ──────────────────────────────────────────────────

/// Future `recv_shared_v3` ABI design scaffold.
///
/// **Helper-only / test-only.** No public syscall number is added in Stage
/// 33+34.  These types model the future v3 ABI for design validation only.
///
/// # Why v3 exists
///
/// Legacy `ipc_recv` and `recv-v2` have accumulated implicit ABI constraints
/// that make it hard to extend cleanly (e.g. exact region length is unknown
/// from frozen legacy mapped receive; cleanup tokens cannot be expressed;
/// object kind/rights/size are not surfaced).  A versioned request/output
/// struct with explicit record-length fields allows future extension without
/// breaking existing callers.
///
/// # Why old recv/v2/mapped remain public compatibility adapters
///
/// ABI stability: userspace already compiled against NR 2/5 syscalls.
/// Switching to v3 requires a coordinated userspace update; v3 therefore starts
/// as an optional new syscall (when eventually added) that old code never sees.
///
/// # Why no public v3 syscall in Stage 33+34
///
/// The canonical receive engine and copy-failure semantics are not yet
/// fully formalized for all user-ASID paths.  Adding a public syscall before
/// the engine is stable would freeze an incomplete ABI.  Stage 36 is the
/// planned public v3 proposal stage.
pub mod recv_shared_v3 {
    /// ABI version number embedded in all v3 request and output records.
    pub const V3_VERSION: u32 = 3;

    /// Minimum byte length of a v3 request record.
    pub const V3_MIN_REQUEST_LEN: u32 = 64;

    /// Minimum byte length of a v3 output record.
    pub const V3_MIN_OUTPUT_LEN: u32 = 80;

    /// Minimum output length when live mapping is requested (`map_intent != 0`).
    ///
    /// Covers all mapping fields through `cleanup_token @112`.  Callers that
    /// provide fewer than this many bytes while requesting mapping receive
    /// `InvalidArgs`.  The extra bytes (through @119) are written as zero.
    pub const V3_LIVE_OUTPUT_LEN: u32 = 120;

    /// Actual mapping permission value for read-only mappings (output field).
    pub const MAP_PERM_READ_ONLY: u32 = 1;
    /// Actual mapping permission value for read-write mappings (output field).
    pub const MAP_PERM_READ_WRITE: u32 = 3;

    /// Map intent flag: map the transferred region read-only.
    pub const MAP_READ: u32 = 0x1;
    /// Map intent flag: map the transferred region read-write (implies READ).
    pub const MAP_WRITE: u32 = 0x2;

    /// Future `recv_shared_v3` versioned request struct.
    ///
    /// All fields are little-endian when serialised.  `reserved` fields must
    /// be zero on input (validated by [`validate_v3_request`]).
    ///
    /// **Unavailable fields (marked FUTURE):** These fields cannot be
    /// populated from today's kernel state and are documented only to reserve
    /// space in the record layout.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct RecvSharedV3Request {
        /// Must equal [`V3_VERSION`].
        pub version: u32,
        /// Total byte length of this record; must be ≥ [`V3_MIN_REQUEST_LEN`].
        pub record_len: u32,
        /// Endpoint capability ID to receive on.
        pub endpoint_cap: u64,
        /// Pointer to user payload buffer.
        pub payload_ptr: u64,
        /// Capacity of user payload buffer in bytes.
        pub payload_len: u64,
        /// Pointer to output metadata record buffer (0 if not needed).
        pub metadata_ptr: u64,
        /// Capacity of output metadata record in bytes.
        pub metadata_len: u64,
        /// Mapping intent flags (`MAP_READ | MAP_WRITE` or 0).
        ///
        /// Must be 0 if `metadata_ptr == 0` (no buffer to receive result).
        pub map_intent: u32,
        /// Behaviour flags (reserved; must be 0).
        pub flags: u32,
        /// Timeout ticks (0 = non-blocking, u64::MAX = block forever).
        pub timeout_ticks: u64,
        /// Reserved; must be zero.
        pub reserved: [u64; 2],
    }

    /// Future `recv_shared_v3` versioned output record.
    ///
    /// Fields marked **FUTURE (unavailable)** cannot be populated from
    /// today's kernel state.  They are present only to reserve record
    /// positions and will be filled in future stages.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct RecvSharedV3Output {
        /// Must equal [`V3_VERSION`].
        pub version: u32,
        /// Total byte length of this record; must be ≥ [`V3_MIN_OUTPUT_LEN`].
        pub record_len: u32,
        /// Syscall ABI version (currently 10).
        pub abi_version: u32,
        /// Result status (0 = success).
        pub result_status: u32,
        /// Sender thread ID.
        pub sender_tid: u64,
        /// Received message payload length in bytes.
        pub message_len: u32,
        /// Message flags.
        pub message_flags: u32,
        /// Transferred capability ID in receiver's cnode (`u64::MAX` if none).
        pub transferred_cap: u64,
        /// FUTURE (unavailable): transferred object kind.
        pub object_kind: u32,
        /// FUTURE (unavailable): transferred object generation.
        pub object_generation: u64,
        /// FUTURE (unavailable): effective rights on transferred cap.
        pub effective_rights: u32,
        /// FUTURE (unavailable): exact object size in bytes.
        pub exact_object_size: u64,
        /// Shared-memory region offset (0 if no shared-memory transfer).
        pub region_offset: u64,
        /// FUTURE (unavailable): exact unrounded region length.
        pub exact_region_len: u64,
        /// Mapped virtual base address (0 if no mapping).
        pub mapped_base: u64,
        /// Page-rounded mapped length (0 if no mapping).
        pub page_rounded_mapped_len: u64,
        /// Actual mapping permissions granted.
        pub actual_mapping_perm: u32,
        /// FUTURE (unavailable): cleanup token identity.
        pub cleanup_token: u64,
        /// FUTURE: request ID / descriptor generation for VFS shared I/O.
        pub request_id: u64,
    }

    /// Validation error for v3 request or output records.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum RecvSharedV3Error {
        /// `version` field does not equal [`V3_VERSION`].
        BadVersion,
        /// `record_len` is below the minimum.
        ShortRecord,
        /// A `reserved` field was non-zero.
        NonzeroReserved,
        /// `map_intent != 0` but `metadata_ptr == 0`; nowhere to write the
        /// mapping result.
        MetaMapIntentConflict,
        /// `map_intent` contains unrecognised flag bits.
        BadMapIntent,
        /// Output record version or length is invalid.
        BadOutputRecord,
    }

    /// Validate a v3 request record.
    ///
    /// Returns `Ok(())` if the record is well-formed; returns the first
    /// validation error found otherwise.
    pub fn validate_v3_request(req: &RecvSharedV3Request) -> Result<(), RecvSharedV3Error> {
        if req.version != V3_VERSION {
            return Err(RecvSharedV3Error::BadVersion);
        }
        if req.record_len < V3_MIN_REQUEST_LEN {
            return Err(RecvSharedV3Error::ShortRecord);
        }
        // Nonzero reserved fields are a hard reject.
        for &r in &req.reserved {
            if r != 0 {
                return Err(RecvSharedV3Error::NonzeroReserved);
            }
        }
        // flags must be zero in this version.
        if req.flags != 0 {
            return Err(RecvSharedV3Error::NonzeroReserved);
        }
        // map_intent without a metadata buffer is a programming error.
        if req.map_intent != 0 && req.metadata_ptr == 0 {
            return Err(RecvSharedV3Error::MetaMapIntentConflict);
        }
        // Only the defined MAP_READ and MAP_WRITE bits are allowed.
        let known = MAP_READ | MAP_WRITE;
        if req.map_intent & !known != 0 {
            return Err(RecvSharedV3Error::BadMapIntent);
        }
        // WRITE without READ is not a valid mapping mode; all writable mappings are readable.
        if req.map_intent & MAP_WRITE != 0 && req.map_intent & MAP_READ == 0 {
            return Err(RecvSharedV3Error::BadMapIntent);
        }
        Ok(())
    }

    /// Validate a v3 output record header.
    pub fn validate_v3_output_record(out: &RecvSharedV3Output) -> Result<(), RecvSharedV3Error> {
        if out.version != V3_VERSION {
            return Err(RecvSharedV3Error::BadVersion);
        }
        if out.record_len < V3_MIN_OUTPUT_LEN {
            return Err(RecvSharedV3Error::BadOutputRecord);
        }
        Ok(())
    }

    // ── Stage 54+55: mapping plan ─────────────────────────────────────────────

    /// IPC opcode for shared-memory messages (mirrors `OPCODE_SHARED_MEM` in
    /// `syscall.rs`; mirrored here to avoid a circular import dependency).
    pub const OPCODE_SHARED_MEM_VALUE: u16 = 1;

    /// `CapRights::WRITE.bits()` — write right bit (mirrors yarm_kernel::capability).
    pub const CAP_RIGHT_WRITE: u8 = 0x02;

    /// `CapRights::MAP.bits()` — map right bit (mirrors yarm_kernel::capability).
    pub const CAP_RIGHT_MAP: u8 = 0x04;

    /// Result of computing a receive-time shared-memory mapping plan.
    ///
    /// **Helper-only / test-only.** No VM state is modified by
    /// [`compute_recv_v3_mapping_plan`].  This enum documents the decision
    /// that the kernel would make if live `map_intent` were enabled.
    ///
    /// The live mapping gate (`map_intent != 0 → InvalidArgs`) remains in
    /// place; this type exists solely to validate the decision logic.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum RecvV3MappingPlan {
        /// No mapping applies: `map_intent == 0` or the message opcode is not
        /// [`OPCODE_SHARED_MEM_VALUE`] (e.g. plain cap-transfer, plain message).
        Skip,
        /// Mapping would proceed with these parameters.
        Map {
            /// Mapping VA = `payload_ptr` (caller-supplied).
            map_va: u64,
            /// Page-rounded byte length of the mapping.
            mapped_len: u64,
            /// `true` when only `MAP_READ` was requested (no WRITE bit).
            read_only: bool,
        },
        /// Cannot map: the transferred cap lacks a required right.
        /// Either MAP right is absent, or WRITE was requested but the cap
        /// has only READ|MAP.
        InsufficientRights,
        /// Cannot map: invalid region parameters.
        /// Triggers on: `payload_ptr == 0`, `region_len == 0`,
        /// page-rounding overflow, or `payload_len < mapped_len`.
        InvalidRegion,
    }

    /// Compute the mapping plan for a future mapped `recv_shared_v3` call.
    ///
    /// **Pure / side-effect free** — no VM state is modified.  This function
    /// is intended for planning-phase tests and design validation only.
    ///
    /// # Parameters
    ///
    /// - `msg_opcode` — opcode of the dequeued message.
    /// - `map_intent` — raw `map_intent` field from the v3 request (0, `MAP_READ`,
    ///   or `MAP_READ | MAP_WRITE`).
    /// - `payload_ptr` — caller's payload buffer VA (proposed mapping base).
    /// - `payload_len` — caller's payload buffer capacity in bytes.
    /// - `cap_rights_bits` — `rights_bits()` of the materialized transferred cap.
    /// - `region_len` — declared shared-memory region length in bytes (from
    ///   `SharedMemoryRegion::len` in the message payload).
    /// - `page_size` — page size in bytes (must be a power of two > 0).
    pub fn compute_recv_v3_mapping_plan(
        msg_opcode: u16,
        map_intent: u32,
        payload_ptr: u64,
        payload_len: u64,
        cap_rights_bits: u8,
        region_len: u64,
        page_size: u64,
    ) -> RecvV3MappingPlan {
        if map_intent == 0 || msg_opcode != OPCODE_SHARED_MEM_VALUE {
            return RecvV3MappingPlan::Skip;
        }
        if payload_ptr == 0 || region_len == 0 || page_size == 0 {
            return RecvV3MappingPlan::InvalidRegion;
        }
        let mapped_len = match region_len.checked_add(page_size - 1) {
            Some(v) => v & !(page_size - 1),
            None => return RecvV3MappingPlan::InvalidRegion,
        };
        if payload_len < mapped_len {
            return RecvV3MappingPlan::InvalidRegion;
        }
        if (cap_rights_bits & CAP_RIGHT_MAP) == 0 {
            return RecvV3MappingPlan::InsufficientRights;
        }
        let wants_write = (map_intent & MAP_WRITE) != 0;
        if wants_write && (cap_rights_bits & CAP_RIGHT_WRITE) == 0 {
            return RecvV3MappingPlan::InsufficientRights;
        }
        RecvV3MappingPlan::Map {
            map_va: payload_ptr,
            mapped_len,
            read_only: !wants_write,
        }
    }

    // ── Stage 56+57: Cleanup-token registry (helper-only) ────────────────────

    /// Fixed capacity of the helper-only cleanup registry.
    ///
    /// No live syscall path uses the registry; it exists only to validate
    /// token-lifecycle semantics in tests.
    pub const RECV_V3_CLEANUP_REGISTRY_CAPACITY: usize = 16;

    /// Opaque cleanup token returned by [`RecvV3CleanupRegistry::allocate`].
    ///
    /// Encoding: `(slot_index + 1) | (generation << 16)`.
    /// - `NONE` (0) is the sentinel for "no active mapping".
    /// - `slot_index + 1` occupies bits 0..15 (values 1..=CAPACITY).
    /// - `generation` occupies bits 16..47; starts at 1 so the first
    ///   allocation of each slot always produces a nonzero token.
    ///
    /// The embedded generation prevents stale-release: a released slot
    /// increments its generation before being reused, making old tokens
    /// return [`RecvV3CleanupReleaseResult::StaleGeneration`].
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct RecvV3CleanupToken(u64);

    impl RecvV3CleanupToken {
        /// Sentinel for "no active mapping / no cleanup needed".
        pub const NONE: Self = Self(0);

        /// Returns `true` when this token represents an active mapping obligation.
        pub const fn is_valid(self) -> bool {
            self.0 != 0
        }

        /// Returns the raw u64 value for writing to [`RecvSharedV3Output::cleanup_token`].
        pub const fn raw(self) -> u64 {
            self.0
        }

        fn slot_index(self) -> Option<usize> {
            let low = self.0 & 0xFFFF;
            if low == 0 {
                None
            } else {
                Some((low - 1) as usize)
            }
        }

        fn generation(self) -> u32 {
            (self.0 >> 16) as u32
        }
    }

    /// Full cleanup identity for a receive-time shared-memory mapping.
    ///
    /// **Kernel-internal / helper-only** — no live syscall path creates one.
    /// Used in tests to validate token-lifecycle behaviour before live VM
    /// mutation is permitted.
    ///
    /// # Field availability
    ///
    /// | Field | Available |
    /// |---|---|
    /// | `receiver_tid` | Now |
    /// | `receiver_asid` | Now |
    /// | `receiver_local_cap` | Now (after cap materialisation) |
    /// | `object_kind` | Now |
    /// | `object_generation` | Now |
    /// | `exact_region_len` | Now (DmaRegion cap field) |
    /// | `map_intent` | Now (request field) |
    /// | `mapped_base` | After live mapping |
    /// | `mapped_len` | After live mapping |
    /// | `actual_mapping_perm` | After live mapping |
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct RecvV3CleanupIdentity {
        /// Receiver process/task TID.
        pub receiver_tid: u64,
        /// Receiver address-space ID.
        pub receiver_asid: u64,
        /// Receiver-local materialised capability ID (`u64::MAX` = none).
        pub receiver_local_cap: u64,
        /// Object kind discriminant of the transferred cap.
        pub object_kind: u32,
        /// Object generation of the transferred cap (0 if unavailable).
        pub object_generation: u64,
        /// Mapped VA in the receiver's address space (0 until live mapping).
        pub mapped_base: u64,
        /// Page-rounded mapped length in bytes (0 until live mapping).
        pub mapped_len: u64,
        /// Actual mapping permissions granted (0 until live mapping).
        pub actual_mapping_perm: u32,
        /// Exact sub-region length for DmaRegion caps; 0 for other kinds.
        pub exact_region_len: u64,
        /// Map intent flags from the request (`MAP_READ` / `MAP_READ|MAP_WRITE`).
        pub map_intent: u32,
    }

    impl RecvV3CleanupIdentity {
        /// Construct a zeroed identity; `receiver_local_cap` set to `u64::MAX` (sentinel).
        pub const fn zeroed() -> Self {
            Self {
                receiver_tid: 0,
                receiver_asid: 0,
                receiver_local_cap: u64::MAX,
                object_kind: 0,
                object_generation: 0,
                mapped_base: 0,
                mapped_len: 0,
                actual_mapping_perm: 0,
                exact_region_len: 0,
                map_intent: 0,
            }
        }

        /// Returns `true` when both `mapped_base` and `mapped_len` are non-zero,
        /// indicating that a live mapping has been recorded.
        ///
        /// Always `false` in the current stage (no live mapping exists).
        pub const fn is_mapped(&self) -> bool {
            self.mapped_base != 0 && self.mapped_len != 0
        }
    }

    /// Result of a [`RecvV3CleanupRegistry::release`] call.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum RecvV3CleanupReleaseResult {
        /// Token was valid and active; slot is now free for reuse.
        Released,
        /// Token encodes a valid, non-recycled slot that is already free.
        /// (Duplicate release before any reallocation of this slot.)
        AlreadyReleased,
        /// Token encodes a zero slot index or an out-of-bounds index.
        InvalidToken,
        /// Token encodes a valid slot index whose generation has advanced
        /// (the slot was recycled for a newer mapping after this token's
        /// mapping was released).
        StaleGeneration,
    }

    #[derive(Clone, Copy)]
    struct RecvV3CleanupSlot {
        occupied: bool,
        /// Per-slot generation counter. Incremented on every allocation.
        /// Starts at 0; first allocation increments to 1 so the first
        /// valid token is always nonzero.
        generation: u32,
        identity: RecvV3CleanupIdentity,
    }

    impl RecvV3CleanupSlot {
        const EMPTY: Self = Self {
            occupied: false,
            generation: 0,
            identity: RecvV3CleanupIdentity::zeroed(),
        };
    }

    /// Fixed-capacity helper-only cleanup registry.
    ///
    /// Holds at most [`RECV_V3_CLEANUP_REGISTRY_CAPACITY`] simultaneous
    /// mapping obligations.  No live syscall path uses this type; it exists
    /// solely to prove token-lifecycle semantics in tests.
    ///
    /// # Token lifecycle
    ///
    /// 1. `allocate(identity)` → `Some(token)` if a free slot exists.
    /// 2. `release(token)` → `Released` on success.
    /// 3. Duplicate `release(token)` before slot reuse → `AlreadyReleased`.
    /// 4. `release(old_token)` after slot reuse → `StaleGeneration`.
    /// 5. `release(NONE)` or out-of-range → `InvalidToken`.
    pub struct RecvV3CleanupRegistry {
        slots: [RecvV3CleanupSlot; RECV_V3_CLEANUP_REGISTRY_CAPACITY],
    }

    impl RecvV3CleanupRegistry {
        /// Create an empty registry with no occupied slots.
        pub const fn new() -> Self {
            Self {
                slots: [RecvV3CleanupSlot::EMPTY; RECV_V3_CLEANUP_REGISTRY_CAPACITY],
            }
        }

        /// Allocate a slot for `identity`, returning a fresh nonzero token.
        ///
        /// Returns `None` when all [`RECV_V3_CLEANUP_REGISTRY_CAPACITY`] slots
        /// are occupied.  The returned token embeds the slot index and the
        /// updated generation so that stale releases are detectable.
        pub fn allocate(&mut self, identity: RecvV3CleanupIdentity) -> Option<RecvV3CleanupToken> {
            for (i, slot) in self.slots.iter_mut().enumerate() {
                if !slot.occupied {
                    slot.generation = slot.generation.wrapping_add(1);
                    if slot.generation == 0 {
                        slot.generation = 1;
                    }
                    slot.occupied = true;
                    slot.identity = identity;
                    let token =
                        RecvV3CleanupToken((i as u64 + 1) | ((slot.generation as u64) << 16));
                    return Some(token);
                }
            }
            None
        }

        /// Release a mapping obligation identified by `token`.
        ///
        /// See [`RecvV3CleanupReleaseResult`] for all possible outcomes.
        pub fn release(&mut self, token: RecvV3CleanupToken) -> RecvV3CleanupReleaseResult {
            let idx = match token.slot_index() {
                None => return RecvV3CleanupReleaseResult::InvalidToken,
                Some(i) => i,
            };
            if idx >= RECV_V3_CLEANUP_REGISTRY_CAPACITY {
                return RecvV3CleanupReleaseResult::InvalidToken;
            }
            let slot = &mut self.slots[idx];
            if token.generation() != slot.generation {
                return RecvV3CleanupReleaseResult::StaleGeneration;
            }
            if !slot.occupied {
                return RecvV3CleanupReleaseResult::AlreadyReleased;
            }
            slot.occupied = false;
            RecvV3CleanupReleaseResult::Released
        }

        /// Return a reference to the identity bound to `token`, or `None` if
        /// the token is invalid, stale, or the slot is already free.
        pub fn lookup(&self, token: RecvV3CleanupToken) -> Option<&RecvV3CleanupIdentity> {
            let idx = token.slot_index()?;
            if idx >= RECV_V3_CLEANUP_REGISTRY_CAPACITY {
                return None;
            }
            let slot = &self.slots[idx];
            if token.generation() != slot.generation || !slot.occupied {
                return None;
            }
            Some(&slot.identity)
        }

        /// Return the number of currently occupied slots.
        pub fn count_occupied(&self) -> usize {
            self.slots.iter().filter(|s| s.occupied).count()
        }
    }
}

// ─── Tests ────────────────────────────────────────────────────────────────────

/// U9-C — the ONE post-dequeue mapping every queued-recv core shares.
///
/// The three cores below (`kernel_plain`, `user_plain`, `user_plain_v2`) differed only in the
/// `RecvWritebackPlan` they built; the dequeue-result match, the `sender_tid` narrowing, the
/// cap-transfer extraction and the four ineligibility mappings were copied three times. They
/// are now written once here, with the per-core difference supplied as `plan_for`.
///
/// This matters beyond tidiness: `SharedKernel`'s off-lock Phase A drives the SAME mapping, so
/// the split recv route and the broad route cannot diverge in how they classify a dequeue.
///
/// Telemetry is deliberately NOT bumped here — the owner does it, before mapping, exactly where
/// the broad cores did, so the `TaskMissing` edge case keeps its original ordering.
pub(crate) fn map_queued_recv_outcome(
    result: IpcEndpointRecvResult,
    plan_for: impl Fn(&Message, usize) -> RecvWritebackPlan,
) -> RecvOutcome {
    let build = |msg: Message, scheduler: RecvSchedulerWakePlan| -> RecvOutcome {
        let sender_tid = match usize::try_from(msg.sender_tid.0) {
            Ok(s) => s,
            Err(_) => return RecvOutcome::Error(KernelError::TaskMissing),
        };
        let writeback = plan_for(&msg, sender_tid);
        let cap_transfer = extract_cap_transfer_plan(&msg);
        RecvOutcome::Delivered(RecvDelivery {
            writeback,
            scheduler,
            msg,
            cap_transfer,
        })
    };
    match result {
        IpcEndpointRecvResult::Received(msg) => build(msg, RecvSchedulerWakePlan::None),
        IpcEndpointRecvResult::ReceivedWithSenderWake(msg, wake_tid) => {
            build(msg, RecvSchedulerWakePlan::WakeSender(wake_tid))
        }
        IpcEndpointRecvResult::Ineligible(reason) => match reason {
            IpcEndpointSplitRejectReason::EmptyQueue
            | IpcEndpointSplitRejectReason::ReceiverWaiterPresent => RecvOutcome::WouldBlock,
            IpcEndpointSplitRejectReason::SenderWaiterPresent => {
                RecvOutcome::FallbackRequired(FallbackReason::SenderWaiterWake)
            }
            _ => RecvOutcome::WouldBlock,
        },
    }
}

/// U9-C — did the dequeue actually hand over a message? The owner bumps the queued-recv
/// telemetry exactly for these two cases, matching the broad cores.
pub(crate) fn queued_recv_result_delivered(result: &IpcEndpointRecvResult) -> bool {
    matches!(
        result,
        IpcEndpointRecvResult::Received(_) | IpcEndpointRecvResult::ReceivedWithSenderWake(..)
    )
}

/// Kernel-task (register writeback) queued-recv core.
///
/// **U9-C: production-dead, deliberately retained.** Its only production caller was the broad
/// Phase A, which is retired; `SharedKernel`'s off-lock Phase A drives the same dequeue and the
/// same `map_queued_recv_outcome` directly. This wrapper is kept — fenced, not deleted — because
/// the semantics-equivalence regression tests compare the off-lock route against it, which is
/// exactly the guarantee that would be lost by removing it. Same reason
/// `try_split_recv_queued_plain_into_frame_locked` and `execute_user_asid_plain_v2_writeback`
/// are retained.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn try_recv_core_kernel_plain(
    kernel: &mut KernelState,
    request: &RecvRequest,
    endpoint: CapObject,
) -> RecvOutcome {
    let _ = request;
    let endpoint_idx = match kernel.resolve_endpoint_index(endpoint) {
        Ok(idx) => idx,
        Err(e) => return RecvOutcome::Error(e),
    };
    let result = kernel.ipc_try_recv_queued_with_cap_transfer(endpoint_idx);
    if queued_recv_result_delivered(&result) {
        kernel.note_endpoint_only_queued_recv_split();
    }
    map_queued_recv_outcome(result, kernel_register_plan)
}

/// User-ASID recv-v2 queued-recv core. Production-dead and retained for the same reason as
/// [`try_recv_core_kernel_plain`] above.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn try_recv_core_user_plain_v2(
    kernel: &mut KernelState,
    request: &RecvRequest,
    endpoint: CapObject,
) -> RecvOutcome {
    let endpoint_idx = match kernel.resolve_endpoint_index(endpoint) {
        Ok(idx) => idx,
        Err(e) => return RecvOutcome::Error(e),
    };
    let result = kernel.ipc_try_recv_queued_with_cap_transfer(endpoint_idx);
    if queued_recv_result_delivered(&result) {
        kernel.note_endpoint_only_queued_recv_split();
    }
    map_queued_recv_outcome(result, |_m, tid| user_memory_v2_plan(request, tid))
}

/// U9-C — the `RecvWritebackPlan` builders, one per receiver class, shared by every owner.
///
/// `kernel_register_plan` is driven by `SharedKernel`'s off-lock Phase A. Since VM-COPYOUT2 the
/// other two serve hosted tests, and `user_memory_v2_plan` also the witness-only notification
/// probe: a receiver with user memory is served by `boot::recv_commit`. The two broad cores that used to wrap the first and third
/// (`try_recv_core_kernel_plain`, `try_recv_core_user_plain_v2`) died with the broad Phase A and
/// were deleted rather than left as unreachable duplicates.
pub(crate) fn kernel_register_plan(msg: &Message, sender_tid: usize) -> RecvWritebackPlan {
    RecvWritebackPlan::KernelRegister {
        sender_tid,
        raw_len: msg.as_slice().len(),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn user_memory_plan(request: &RecvRequest, sender_tid: usize) -> RecvWritebackPlan {
    let (ptr, user_buf_len) = match request.payload_target {
        RecvPayloadTarget::UserMemory { ptr, len } => (ptr, len),
        _ => unreachable!("user_memory_plan: non-UserMemory payload_target"),
    };
    RecvWritebackPlan::UserMemory {
        ptr,
        user_buf_len,
        sender_tid,
    }
}

pub(crate) fn user_memory_v2_plan(request: &RecvRequest, sender_tid: usize) -> RecvWritebackPlan {
    let (ptr, user_buf_len) = match request.payload_target {
        RecvPayloadTarget::UserMemory { ptr, len } => (ptr, len),
        _ => unreachable!("user_memory_v2_plan: non-UserMemory payload_target"),
    };
    let (meta_ptr, meta_len) = match request.meta_target {
        RecvMetaTarget::V2 { ptr, len } => (ptr, len),
        _ => unreachable!("user_memory_v2_plan: non-V2 meta_target"),
    };
    RecvWritebackPlan::UserMemoryV2 {
        ptr,
        user_buf_len,
        sender_tid,
        meta_ptr,
        meta_len,
    }
}

#[cfg(test)]
mod tests {
    use super::recv_shared_v3::*;
    use super::*;
    use crate::kernel::capabilities::CapId;

    const CAP0: CapId = CapId(1);

    // ── A. Legacy ipc_recv adapter tests ─────────────────────────────────────

    #[test]
    fn recv_core_legacy_adapter_kernel_task_sets_register_target() {
        let req = RecvRequest::from_legacy_ipc_recv(7, CAP0, 0, 0, 0, 0, true);
        assert_eq!(req.kind, RecvRequestKind::LegacyRecv);
        assert_eq!(req.requester_tid, 7);
        assert_eq!(req.recv_cap, CAP0);
        assert_eq!(req.payload_target, RecvPayloadTarget::KernelRegister);
        assert_eq!(req.meta_target, RecvMetaTarget::None);
        assert_eq!(req.blocking, RecvBlockingPolicy::WaitForever);
        assert_eq!(req.transfer, RecvTransferPolicy::LegacyFull);
        assert_eq!(req.map_intent, RecvMapIntent::None);
    }

    #[test]
    fn recv_core_legacy_adapter_user_asid_sets_user_memory_target() {
        let req = RecvRequest::from_legacy_ipc_recv(3, CAP0, 0x4000, 256, 0, 0, false);
        assert_eq!(
            req.payload_target,
            RecvPayloadTarget::UserMemory {
                ptr: 0x4000,
                len: 256
            }
        );
        assert_eq!(req.meta_target, RecvMetaTarget::None);
    }

    #[test]
    fn recv_core_legacy_adapter_v2_meta_detected_when_ptr_and_len_valid() {
        let req = RecvRequest::from_legacy_ipc_recv(1, CAP0, 0x4000, 128, 0x5000, 40, false);
        assert_eq!(
            req.meta_target,
            RecvMetaTarget::V2 {
                ptr: 0x5000,
                len: 40
            }
        );
    }

    #[test]
    fn recv_core_legacy_adapter_no_v2_meta_when_ptr_zero() {
        let req = RecvRequest::from_legacy_ipc_recv(1, CAP0, 0x4000, 128, 0, 40, false);
        assert_eq!(req.meta_target, RecvMetaTarget::None);
    }

    #[test]
    fn recv_core_legacy_adapter_no_v2_meta_when_len_too_small() {
        // meta_len = 39 (< 40) → no V2
        let req = RecvRequest::from_legacy_ipc_recv(1, CAP0, 0x4000, 128, 0x5000, 39, false);
        assert_eq!(req.meta_target, RecvMetaTarget::None);
    }

    // ── B. IpcRecvTimeout adapter tests ──────────────────────────────────────

    #[test]
    fn recv_core_timeout_adapter_zero_ticks_is_nonblocking_probe() {
        let req = RecvRequest::from_ipc_recv_timeout(5, CAP0, 0, 0, 0, None, true);
        assert_eq!(req.kind, RecvRequestKind::NonblockingProbe);
        assert_eq!(req.blocking, RecvBlockingPolicy::NoWait);
    }

    #[test]
    fn recv_core_timeout_adapter_nonzero_ticks_is_timed_recv() {
        let req = RecvRequest::from_ipc_recv_timeout(5, CAP0, 0, 0, 100, Some(9999), true);
        assert_eq!(req.kind, RecvRequestKind::TimedRecv);
        assert_eq!(req.blocking, RecvBlockingPolicy::Deadline(9999));
    }

    #[test]
    fn recv_core_timeout_adapter_nonzero_ticks_without_preread_uses_max() {
        let req = RecvRequest::from_ipc_recv_timeout(5, CAP0, 0, 0, 50, None, true);
        assert_eq!(req.blocking, RecvBlockingPolicy::Deadline(u64::MAX));
    }

    // ── C. recv-v2 adapter tests ──────────────────────────────────────────────

    #[test]
    fn recv_core_recv_v2_adapter_meta_target_populated() {
        let req = RecvRequest::from_recv_v2(2, CAP0, 0x1000, 64, 0x2000, 40, false);
        assert_eq!(
            req.meta_target,
            RecvMetaTarget::V2 {
                ptr: 0x2000,
                len: 40
            }
        );
        assert_eq!(
            req.payload_target,
            RecvPayloadTarget::UserMemory {
                ptr: 0x1000,
                len: 64
            }
        );
    }

    #[test]
    fn recv_core_recv_v2_adapter_small_meta_len_yields_no_meta() {
        let req = RecvRequest::from_recv_v2(2, CAP0, 0x1000, 64, 0x2000, 5, false);
        assert_eq!(req.meta_target, RecvMetaTarget::None);
    }

    // ── D. Copy-failure semantics tests ──────────────────────────────────────
    //
    // These tests document the current copy-failure behaviour without changing
    // it.  See doc/KERNEL_LOCKING.md §52 for the full semantics table.

    #[test]
    fn recv_core_plan_user_asid_plain_is_eligible() {
        // Stage 36: plain user-ASID recv (no meta, no map_intent) is now
        // UserPlainEligible.  Copy-failure semantics proven equivalent to full
        // path; see doc/KERNEL_LOCKING.md §54.
        let req = RecvRequest::from_legacy_ipc_recv(1, CAP0, 0x4000, 128, 0, 0, false);
        assert_eq!(
            plan_recv_core(&req),
            RecvPlan::UserPlainEligible,
            "plain user-ASID recv must be UserPlainEligible (Stage 36)"
        );
    }

    #[test]
    fn recv_core_plan_recv_v2_returns_fallback_meta_copy() {
        // Use is_kernel_task=true so payload_target=KernelRegister bypasses the
        // user-ASID check and the V2 meta check is reached instead.
        //
        // U9-RECV-BLOCK1 §1(c) re-derived the answer. This shape used to be refused BEFORE the
        // dequeue as `FallbackRequired(RecvV2MetaUserCopy)`; the canonical owner does not refuse
        // it — it dequeues, mints, encodes, and faults at `copy_to_current_user` because the
        // kernel task has no ASID, then rolls the mint back and answers `PageFault`. The plan
        // now names that outcome so the failure stays where the canonical owner puts it.
        let req = RecvRequest::from_recv_v2(1, CAP0, 0, 0, 0x2000, 40, true);
        assert_eq!(
            plan_recv_core(&req),
            RecvPlan::KernelRegisterV2MetaFaults,
            "recv-v2 with V2 meta on a kernel-register receive is owed a write that faults"
        );
    }

    #[test]
    fn recv_core_plan_v3_future_meta_still_falls_back() {
        // The V3 metadata shape keeps the fallback: neither `from_legacy_ipc_recv` nor
        // `from_ipc_recv_timeout` can construct it, so it has no production outcome to match and
        // inventing one would be inventing a population.
        let mut req = RecvRequest::from_recv_v2(1, CAP0, 0, 0, 0x2000, 40, true);
        req.meta_target = RecvMetaTarget::V3Future {
            ptr: 0x2000,
            len: 40,
        };
        assert_eq!(
            plan_recv_core(&req),
            RecvPlan::FallbackRequired(FallbackReason::RecvV2MetaUserCopy),
        );
    }

    #[test]
    fn recv_core_plan_kernel_task_no_meta_is_eligible() {
        let req = RecvRequest::from_legacy_ipc_recv(0, CAP0, 0, 0, 0, 0, true);
        assert_eq!(
            plan_recv_core(&req),
            RecvPlan::KernelPlainEligible,
            "kernel-task plain recv with no meta must be eligible"
        );
    }

    #[test]
    fn recv_core_plan_kernel_task_with_v2_meta_falls_back() {
        // U9-RECV-BLOCK1 §1(c). A kernel-task receiver with a v2 meta pointer is NOT refused: the
        // meta write is owed, it is performed after the dequeue and the mint, and it faults there
        // — the same position and the same `PageFault` the canonical owner produces.
        let req = RecvRequest::from_recv_v2(0, CAP0, 0, 0, 0x5000, 40, true);
        assert_eq!(plan_recv_core(&req), RecvPlan::KernelRegisterV2MetaFaults);
    }

    // ── E. recv_shared_v3 design tests ───────────────────────────────────────

    fn minimal_v3_request() -> RecvSharedV3Request {
        RecvSharedV3Request {
            version: V3_VERSION,
            record_len: V3_MIN_REQUEST_LEN,
            endpoint_cap: 1,
            payload_ptr: 0x1000,
            payload_len: 128,
            metadata_ptr: 0,
            metadata_len: 0,
            map_intent: 0,
            flags: 0,
            timeout_ticks: u64::MAX,
            reserved: [0; 2],
        }
    }

    fn minimal_v3_output() -> RecvSharedV3Output {
        RecvSharedV3Output {
            version: V3_VERSION,
            record_len: V3_MIN_OUTPUT_LEN,
            abi_version: 11,
            result_status: 0,
            sender_tid: 0,
            message_len: 0,
            message_flags: 0,
            transferred_cap: u64::MAX,
            object_kind: 0,
            object_generation: 0,
            effective_rights: 0,
            exact_object_size: 0,
            region_offset: 0,
            exact_region_len: 0,
            mapped_base: 0,
            page_rounded_mapped_len: 0,
            actual_mapping_perm: 0,
            cleanup_token: 0,
            request_id: 0,
        }
    }

    #[test]
    fn recv_shared_v3_valid_request_passes() {
        assert_eq!(validate_v3_request(&minimal_v3_request()), Ok(()));
    }

    #[test]
    fn recv_shared_v3_rejects_bad_version() {
        let mut req = minimal_v3_request();
        req.version = 2;
        assert_eq!(
            validate_v3_request(&req),
            Err(RecvSharedV3Error::BadVersion)
        );
    }

    #[test]
    fn recv_shared_v3_rejects_version_zero() {
        let mut req = minimal_v3_request();
        req.version = 0;
        assert_eq!(
            validate_v3_request(&req),
            Err(RecvSharedV3Error::BadVersion)
        );
    }

    #[test]
    fn recv_shared_v3_rejects_short_record() {
        let mut req = minimal_v3_request();
        req.record_len = V3_MIN_REQUEST_LEN - 1;
        assert_eq!(
            validate_v3_request(&req),
            Err(RecvSharedV3Error::ShortRecord)
        );
    }

    #[test]
    fn recv_shared_v3_rejects_zero_record_len() {
        let mut req = minimal_v3_request();
        req.record_len = 0;
        assert_eq!(
            validate_v3_request(&req),
            Err(RecvSharedV3Error::ShortRecord)
        );
    }

    #[test]
    fn recv_shared_v3_rejects_nonzero_reserved() {
        let mut req = minimal_v3_request();
        req.reserved[0] = 1;
        assert_eq!(
            validate_v3_request(&req),
            Err(RecvSharedV3Error::NonzeroReserved)
        );
    }

    #[test]
    fn recv_shared_v3_rejects_nonzero_flags() {
        let mut req = minimal_v3_request();
        req.flags = 0x1;
        assert_eq!(
            validate_v3_request(&req),
            Err(RecvSharedV3Error::NonzeroReserved)
        );
    }

    #[test]
    fn recv_shared_v3_rejects_map_intent_without_metadata_buffer() {
        // map_intent != 0 but metadata_ptr == 0 → MetaMapIntentConflict
        let mut req = minimal_v3_request();
        req.map_intent = MAP_READ;
        req.metadata_ptr = 0;
        assert_eq!(
            validate_v3_request(&req),
            Err(RecvSharedV3Error::MetaMapIntentConflict)
        );
    }

    #[test]
    fn recv_shared_v3_accepts_read_only_map_intent() {
        let mut req = minimal_v3_request();
        req.map_intent = MAP_READ;
        req.metadata_ptr = 0x8000;
        req.metadata_len = V3_MIN_OUTPUT_LEN as u64;
        assert_eq!(validate_v3_request(&req), Ok(()));
    }

    #[test]
    fn recv_shared_v3_accepts_read_write_map_intent() {
        let mut req = minimal_v3_request();
        req.map_intent = MAP_READ | MAP_WRITE;
        req.metadata_ptr = 0x8000;
        req.metadata_len = V3_MIN_OUTPUT_LEN as u64;
        assert_eq!(validate_v3_request(&req), Ok(()));
    }

    #[test]
    fn recv_shared_v3_rejects_unknown_map_intent_bits() {
        let mut req = minimal_v3_request();
        req.map_intent = 0x8; // unknown bit
        req.metadata_ptr = 0x8000;
        assert_eq!(
            validate_v3_request(&req),
            Err(RecvSharedV3Error::BadMapIntent)
        );
    }

    #[test]
    fn recv_shared_v3_output_record_valid_passes() {
        assert_eq!(validate_v3_output_record(&minimal_v3_output()), Ok(()));
    }

    #[test]
    fn recv_shared_v3_output_record_rejects_bad_version() {
        let mut out = minimal_v3_output();
        out.version = 1;
        assert_eq!(
            validate_v3_output_record(&out),
            Err(RecvSharedV3Error::BadVersion)
        );
    }

    #[test]
    fn recv_shared_v3_output_record_rejects_short_len() {
        let mut out = minimal_v3_output();
        out.record_len = V3_MIN_OUTPUT_LEN - 1;
        assert_eq!(
            validate_v3_output_record(&out),
            Err(RecvSharedV3Error::BadOutputRecord)
        );
    }

    #[test]
    fn recv_shared_v3_future_adapter_helper_only_falls_back() {
        let req = RecvRequest::future_shared_v3(
            1,
            CAP0,
            0x1000,
            64,
            0x2000,
            V3_MIN_OUTPUT_LEN as usize,
            RecvMapIntent::ReadOnly,
            Some(1000),
        );
        assert_eq!(req.kind, RecvRequestKind::SharedV3Future);
        assert_eq!(req.blocking, RecvBlockingPolicy::Deadline(1000));
        assert_eq!(req.map_intent, RecvMapIntent::ReadOnly);
        // v3 is always FallbackRequired
        assert_eq!(
            plan_recv_core(&req),
            RecvPlan::FallbackRequired(FallbackReason::SharedV3HelperOnly),
        );
    }

    #[test]
    fn recv_shared_v3_future_adapter_nowait() {
        let req = RecvRequest::future_shared_v3(1, CAP0, 0, 0, 0, 0, RecvMapIntent::None, Some(0));
        assert_eq!(req.blocking, RecvBlockingPolicy::NoWait);
    }

    #[test]
    fn recv_shared_v3_future_adapter_wait_forever() {
        let req = RecvRequest::future_shared_v3(1, CAP0, 0, 0, 0, 0, RecvMapIntent::None, None);
        assert_eq!(req.blocking, RecvBlockingPolicy::WaitForever);
    }

    // ── plan_recv_core exhaustive coverage ───────────────────────────────────

    #[test]
    fn plan_recv_core_legacy_mapped_recv_falls_back_user_asid() {
        let req =
            RecvRequest::from_legacy_mapped_recv(1, CAP0, 0x4000, 128, RecvMapIntent::ReadOnly);
        assert_eq!(
            plan_recv_core(&req),
            RecvPlan::FallbackRequired(FallbackReason::UserAsidCopySemantics),
        );
    }

    #[test]
    fn plan_recv_core_timed_recv_kernel_task_eligible() {
        // Timed recv with kernel-task target and no meta is shape-eligible.
        // (The timeout is handled at the caller level; the shape here only
        //  says "no user-copy needed".)
        let req = RecvRequest::from_ipc_recv_timeout(0, CAP0, 0, 0, 0, None, true);
        assert_eq!(plan_recv_core(&req), RecvPlan::KernelPlainEligible);
    }
}
