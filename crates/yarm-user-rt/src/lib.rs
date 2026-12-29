// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

#![no_std]

mod arch;
// VFS-SESSION1 — the client half of a delegated file session (direct client↔backend I/O).
pub mod file_ring;
pub mod file_session;
pub mod recv_v3_draft;
// U9-VM-ENTRY1 §4 — the minimal userspace witness for NR 3 / NR 13 / NR 14, which had no live
// issuer anywhere in the system before this mission.
#[cfg(feature = "pagefault1-demand-witness")]
pub mod pagefault1_demand_witness;
// QEMU-BASELINE1 §3 — the controlled workload for the strict timer contract.
#[cfg(feature = "timer-contract-witness")]
pub mod timer_contract_witness;
pub mod vm_entry_witness;

#[macro_export]
macro_rules! user_log {
    ($($arg:tt)*) => {{
        $crate::__user_log_emit(core::format_args!($($arg)*));
    }};
}

/// VFS-PERF1 — [`user_log!`] only when `$on` is true. The call sits inside `if $on { … }`, so
/// when `$on` is a constant `false` (an opt-in trace compiled out) neither the arguments are
/// evaluated nor the message formatted, and NR 15 is never entered: the branch is dead code.
#[macro_export]
macro_rules! log_if {
    ($on:expr, $($arg:tt)*) => {{
        if $on {
            $crate::user_log!($($arg)*);
        }
    }};
}

#[doc(hidden)]
pub fn __user_log_emit(args: core::fmt::Arguments<'_>) {
    syscall::debug_log(args);
}

pub mod ipc {
    pub use yarm_ipc_abi::vfs_abi::{
        ReadWriteArgs, VFS_OP_OPENAT, VFS_OP_READ, VFS_OP_STATX, VFS_OP_WRITE,
    };
    pub use yarm_kernel::ipc::{IpcError, Message, SharedMemoryRegion, ThreadId, TransferCapId};
}

pub mod capability {
    pub use yarm_kernel::capability::{CapId, CapRights};
}

pub mod syscall {
    use crate::ipc::Message;

    pub mod recv_v3;
    pub mod shared_transfer;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[repr(usize)]
    pub enum SyscallError {
        InvalidNumber = 1,
        InvalidArgs = 2,
        InvalidCapability = 3,
        MissingRight = 4,
        WrongObject = 5,
        QueueFull = 6,
        WouldBlock = 7,
        PageFault = 8,
        TimedOut = 9,
        /// Stage 200D — the authorized IPC replier ceased to exist before completing
        /// the reply. Must stay numerically identical to `kernel::syscall::SyscallError`
        /// (both are `10`); the Stage 200D ABI guards assert the two enums agree.
        ServerDied = 10,
        /// SCHED-TIME-FOUNDATION1 (ABI v12) — the clock has no source (`CLOCK_REALTIME` before an
        /// authorized caller set its epoch). Must match `kernel::syscall::SyscallError` (`11`).
        Unavailable = 11,
        Internal = 255,
    }

    const SYSCALL_IPC_SEND_NR: usize = 1;
    // U9-RECV-QUEUE1 §3: re-exposed so `ipc_recv_raw_mapping`'s caller can name which of the two
    // receive syscalls it is issuing. These are the existing frozen numbers; nothing is added.
    pub const SYSCALL_IPC_RECV_NR: usize = 2;
    pub const SYSCALL_IPC_RECV_TIMEOUT_NR: usize = 5;
    const SYSCALL_IPC_CALL_NR: usize = 6;
    const SYSCALL_IPC_REPLY_NR: usize = 7;
    /// Control-plane: resize a process cnode (NR 8). Already part of the frozen
    /// syscall ABI; this constant only re-exposes the existing number, it does
    /// not add a syscall.
    pub const SYSCALL_CONTROL_PLANE_SET_CNODE_SLOTS_NR: usize = 8;
    const SYSCALL_FUTEX_WAIT_NR: usize = 9;
    const SYSCALL_FUTEX_WAKE_NR: usize = 10;
    /// FUTEX-REQUEUE1 (ABI v11): compare-and-requeue (NR 17). Must match
    /// `kernel::syscall::SYSCALL_FUTEX_CMP_REQUEUE_NR`.
    pub const SYSCALL_FUTEX_CMP_REQUEUE_NR: usize = 17;
    /// SCHED-TIME-FOUNDATION1 (ABI v12): `ClockGetTime` (NR 18) and `ClockSetRealtime` (NR 19).
    /// Must match `kernel::syscall`.
    pub const SYSCALL_CLOCK_GETTIME_NR: usize = 18;
    pub const SYSCALL_CLOCK_SET_REALTIME_NR: usize = 19;
    /// SCHED-TIME-FOUNDATION1 (ABI v12): `ClockNanosleep` (NR 20). Must match `kernel::syscall`.
    pub const SYSCALL_CLOCK_NANOSLEEP_NR: usize = 20;
    /// VFS-CORRECT1C (ABI v14) — NR 21 `IpcCallerSession`: see [`ipc_caller_session`].
    pub const SYSCALL_IPC_CALLER_SESSION_NR: usize = 21;
    /// VFS-LIFETIME1 (ABI v15) — NR 22 `CapRelinquish`: see [`cap_relinquish`].
    pub const SYSCALL_CAP_RELINQUISH_NR: usize = 22;
    /// NR 22 success marker in `ret2`. Must match `kernel::syscall`.
    pub const CAP_RELINQUISH_STATUS_DONE: usize = 1;
    /// STORAGE-TRANSPORT1 (ABI v16) — NR 13 `args[4]` bit 0: see [`vm_anon_map_object`].
    /// Must match `kernel::syscall`.
    pub const VM_ANON_F_OBJECT: usize = 1;
    /// VM-SHARED2 (ABI v17) — NR 13 `args[4]` bit 1, only with bit 0: see
    /// [`vm_anon_map_fork_excluded`]. Must match `kernel::syscall`.
    pub const VM_ANON_F_FORK_EXCLUDED: usize = 2;
    /// The largest NR 13 object, in pages. Must match `kernel::syscall`.
    pub const VM_ANON_OBJECT_MAX_PAGES: usize = 16;
    /// NR 20 flag: the request is an absolute time on its clock (`kernel::syscall::clock`).
    pub const TIMER_ABSTIME: usize = 1;
    /// The clock ids (`kernel::timekeeping`).
    pub const CLOCK_REALTIME: usize = 0;
    pub const CLOCK_MONOTONIC: usize = 1;

    /// SCHED-TIME-FOUNDATION1 — the kernel's `timespec`: 16 bytes, 8-aligned. A valid value has
    /// `0 <= nsec < 1_000_000_000`; `sec` is signed.
    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
    pub struct Timespec {
        pub sec: i64,
        pub nsec: i64,
    }

    impl Timespec {
        pub const fn from_ns(ns: u64) -> Self {
            Self {
                sec: (ns / 1_000_000_000) as i64,
                nsec: (ns % 1_000_000_000) as i64,
            }
        }
        /// Nanoseconds, for a non-negative normalized value.
        pub fn as_ns(&self) -> Option<u64> {
            if self.sec < 0 || self.nsec < 0 || self.nsec >= 1_000_000_000 {
                return None;
            }
            (self.sec as u64)
                .checked_mul(1_000_000_000)?
                .checked_add(self.nsec as u64)
        }
    }
    /// NR 17 flag bits (argument slot 5). Must match `kernel::syscall::sched`.
    pub const FUTEX_REQUEUE_SOURCE_SHARED: usize = 1 << 0;
    pub const FUTEX_REQUEUE_TARGET_SHARED: usize = 1 << 1;
    /// NR 17 success status word (`ret2`): `DONE` is always set on success, so on AArch64 and
    /// RISC-V (error in `ret0`, `ret2` zero) a success is never read as an error.
    pub const FUTEX_REQUEUE_STATUS_DONE: usize = 1 << 8;
    pub const FUTEX_REQUEUE_STATUS_CAPACITY_LIMITED: usize = 1 << 0;
    const SYSCALL_SPAWN_THREAD_NR: usize = 11;
    const SYSCALL_YIELD_NR: usize = 0;
    /// Stage 163 proof-only: `Fork` (NR 12). Already part of the frozen syscall
    /// ABI; this constant only re-exposes the existing number for the sender-wake
    /// proof's second execution context — it does NOT add a syscall.
    const SYSCALL_FORK_NR: usize = 12;
    pub const SYSCALL_SPAWN_PROCESS_NR: usize = 23;
    // NR 24 (SpawnProcessFromUserBuf) retired in U9-SPAWN2 §1. The number stays unassigned:
    // see `RETIRED_SYSCALL_NUMBERS` in the kernel's syscall table for why it is not reusable.
    // NR 26 (SpawnFromInitramfsFile) retired in U9-ASPACE1 §2. The number stays unassigned:
    // see `RETIRED_SYSCALL_NUMBERS` in the kernel's syscall table for why it is not reusable.
    // NR 27 (InitramfsReadChunk) removed in Stage 197A — the number is now unused.
    /// Phase 3A: Create a read-only MemoryObject for a named CPIO file slice.
    pub const SYSCALL_CREATE_INITRAMFS_FILE_SLICE_MO_NR: usize = 28;
    /// Phase 3A: Spawn a process from a MemoryObject capability.
    pub const SYSCALL_SPAWN_FROM_MEMORY_OBJECT_NR: usize = 29;
    /// SUP-L7K-A: PM-only reap of a terminal faulted/exited task after restart.
    pub const SYSCALL_REAP_FAULTED_TASK_NR: usize = 31;
    /// Stage 200D-0: terminate the CALLING task (NR 16). Must match
    /// `kernel::syscall::SYSCALL_EXIT_CURRENT_TASK_NR`.
    pub const SYSCALL_EXIT_CURRENT_TASK_NR: usize = 16;
    /// The `ret2` sentinel a syscall returns when it transfers NO capability. `pub` since
    /// Stage 199D HARD-STOP C so an oracle can attest the NR6/NR7 success return-lane ABI
    /// live; it is the same value the kernel's `SYSCALL_NO_TRANSFER_CAP` writes.
    pub const SYSCALL_NO_TRANSFER_CAP: u64 = Message::NO_TRANSFER_CAP;
    const SYSCALL_RECV_MAP_INTENT_DEFAULT: usize = 0;
    /// U9-RECV-QUEUE1 §3 — the kernel's read-only map intent, for `ipc_recv_raw_mapping`. The
    /// existing frozen bit, re-exposed; nothing is added.
    pub const SYSCALL_RECV_MAP_INTENT_READ: usize = 0x1;
    const SYSCALL_RECV_META_REPLY_CAP: usize = 1 << 0;
    const SYSCALL_RECV_META_TRANSFERRED_CAP: usize = 1 << 1;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct ReceivedMessage {
        pub message: Message,
        pub reply_cap: Option<u64>,
        pub transferred_cap: Option<u64>,
        pub sender_tid: u64,
    }
    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    struct IpcRecvMetaV2 {
        status: u64,
        opcode: u16,
        flags: u16,
        payload_len: u32,
        cap_id: u64,
        recv_meta_flags: u64,
        sender_tid: u64,
    }
    const _: () = assert!(core::mem::size_of::<IpcRecvMetaV2>() == 40);

    pub trait IpcTransport {
        fn send(&mut self, ep_cap: u64, msg: &Message) -> core::result::Result<(), SyscallError>;
        fn recv(&mut self, ep_cap: u64) -> core::result::Result<Option<Message>, SyscallError>;
        fn recv_with_deadline(
            &mut self,
            ep_cap: u64,
            timeout_ticks: u64,
        ) -> core::result::Result<Option<Message>, SyscallError>;
        fn recv_v2(
            &mut self,
            ep_cap: u64,
        ) -> core::result::Result<Option<ReceivedMessage>, SyscallError> {
            match self.recv(ep_cap) {
                Ok(Some(msg)) => Ok(Some(ReceivedMessage {
                    message: msg,
                    reply_cap: None,
                    transferred_cap: msg.transferred_cap().map(|c| c.0),
                    sender_tid: msg.sender_tid.0,
                })),
                Ok(None) => Ok(None),
                Err(e) => Err(e),
            }
        }
        fn ipc_reply_v2(
            &mut self,
            reply_cap: u64,
            msg: &Message,
        ) -> core::result::Result<(), SyscallError> {
            unsafe { ipc_reply(reply_cap, msg) }
        }
    }

    #[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
    pub struct SyscallIpcTransport;

    impl IpcTransport for SyscallIpcTransport {
        #[inline]
        fn send(&mut self, ep_cap: u64, msg: &Message) -> core::result::Result<(), SyscallError> {
            // SAFETY: forwards directly to syscall wrapper.
            unsafe { ipc_send(ep_cap, msg) }
        }

        #[inline]
        fn recv(&mut self, ep_cap: u64) -> core::result::Result<Option<Message>, SyscallError> {
            // SAFETY: forwards directly to syscall wrapper.
            unsafe { ipc_recv(ep_cap) }
        }

        #[inline]
        fn recv_with_deadline(
            &mut self,
            ep_cap: u64,
            timeout_ticks: u64,
        ) -> core::result::Result<Option<Message>, SyscallError> {
            // SAFETY: forwards directly to syscall wrapper.
            unsafe { ipc_recv_with_deadline(ep_cap, timeout_ticks) }
        }

        #[inline]
        fn recv_v2(
            &mut self,
            ep_cap: u64,
        ) -> core::result::Result<Option<ReceivedMessage>, SyscallError> {
            // SAFETY: forwards directly to syscall wrapper.
            unsafe { ipc_recv_v2(ep_cap) }
        }
    }

    /// VFS-PERF1 (`debug-log-count`): NR 15 calls this process has made through [`debug_log`].
    #[cfg(feature = "debug-log-count")]
    static DEBUG_LOG_CALLS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

    /// VFS-SESSION1 (`debug-log-count`): this process's mapping syscalls — NR 13 (anonymous and
    /// object-mode maps), NR 4 (region releases, which unmap) and map-intent receives (which map
    /// a received region) — so a witness can show a steady state that maps and unmaps nothing.
    #[cfg(feature = "debug-log-count")]
    static MAP_OPS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

    #[inline(always)]
    fn note_map_op() {
        #[cfg(feature = "debug-log-count")]
        MAP_OPS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }

    /// VFS-SESSION1: this process's mapping syscalls so far (`debug-log-count`; 0 without it).
    pub fn map_ops() -> u64 {
        #[cfg(feature = "debug-log-count")]
        {
            MAP_OPS.load(core::sync::atomic::Ordering::Relaxed)
        }
        #[cfg(not(feature = "debug-log-count"))]
        {
            0
        }
    }

    /// VFS-PERF1: this process's NR 15 calls so far (`debug-log-count`; 0 without it).
    pub fn debug_log_calls() -> u64 {
        #[cfg(feature = "debug-log-count")]
        {
            DEBUG_LOG_CALLS.load(core::sync::atomic::Ordering::Relaxed)
        }
        #[cfg(not(feature = "debug-log-count"))]
        {
            0
        }
    }

    #[inline]
    pub fn debug_log(args: core::fmt::Arguments<'_>) {
        #[cfg(target_os = "none")]
        {
            const SYSCALL_DEBUG_LOG_NR: usize = 15;
            // Stage 198B: 192 (was 128) so the canonical ordinary-cap attestations
            // (`IPCSEND_ORDINARY_CAP_*_ORACLE_DONE arch=<arch> result=ok payload_len=<n> ...
            // fresh_cap=1 object_identity_ok=1`, ~138 bytes with `arch=riscv64`/`aarch64`) fit
            // untruncated. A per-emit stack buffer; the wider size is inert for shorter messages.
            const MAX_LOG_LEN: usize = 192;
            struct LogBuf {
                buf: [u8; MAX_LOG_LEN],
                len: usize,
            }
            impl core::fmt::Write for LogBuf {
                fn write_str(&mut self, s: &str) -> core::fmt::Result {
                    let bytes = s.as_bytes();
                    let available = MAX_LOG_LEN - self.len;
                    let to_copy = bytes.len().min(available);
                    self.buf[self.len..self.len + to_copy].copy_from_slice(&bytes[..to_copy]);
                    self.len += to_copy;
                    Ok(())
                }
            }
            let mut buf = LogBuf {
                buf: [0u8; MAX_LOG_LEN],
                len: 0,
            };
            let _ = core::fmt::write(&mut buf, args);
            if buf.len > 0 {
                #[cfg(feature = "debug-log-count")]
                DEBUG_LOG_CALLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                let sysargs = [buf.buf.as_ptr() as usize, buf.len, 0, 0, 0, 0];
                // SAFETY: kernel validates ptr/len from current user task's memory.
                unsafe { crate::arch::raw_syscall(SYSCALL_DEBUG_LOG_NR, sysargs) };
            }
        }
        #[cfg(not(target_os = "none"))]
        {
            let _ = args;
        }
    }

    #[inline]
    const fn decode_syscall_error(code: usize) -> SyscallError {
        match code {
            1 => SyscallError::InvalidNumber,
            2 => SyscallError::InvalidArgs,
            3 => SyscallError::InvalidCapability,
            4 => SyscallError::MissingRight,
            5 => SyscallError::WrongObject,
            6 => SyscallError::QueueFull,
            7 => SyscallError::WouldBlock,
            8 => SyscallError::PageFault,
            9 => SyscallError::TimedOut,
            10 => SyscallError::ServerDied,
            11 => SyscallError::Unavailable,
            // Unknown codes still fall back to `Internal` — unchanged by Stage 200D.
            _ => SyscallError::Internal,
        }
    }

    /// Stage 200D-0A — terminate the CALLING task (NR 16).
    ///
    /// Takes no arguments: the kernel derives the exact `{tid, asid}` from scheduler
    /// state, so a task can only ever end itself and no capability is involved.
    ///
    /// # Return contract
    ///
    /// There are exactly two outcomes, and the signature makes the asymmetry explicit
    /// rather than promising a `!` the kernel cannot always deliver:
    ///
    /// * **Accepted** — the call does not return. The task transitions to `Exiting`,
    ///   teardown takes ownership, and the instruction after the trap never executes. The
    ///   `Infallible` in the success position encodes that: there is no success value to
    ///   observe, because observing one would mean the task resumed.
    /// * **Preflight refusal** — `Err(SyscallError::WouldBlock)`. This is the ONLY
    ///   returning outcome, and it happens strictly BEFORE anything irreversible: the
    ///   kernel could not reserve the bounded deferred capacity needed to hand off a reply
    ///   this task still owes. Nothing changed; the task is still runnable and retrying
    ///   later is valid. A partially-exited task is never returned to.
    ///
    /// # Safety
    /// On acceptance this ends the current thread of execution; nothing after it runs.
    #[inline]
    pub unsafe fn exit_current_task()
    -> core::result::Result<core::convert::Infallible, SyscallError> {
        // SAFETY: no pointer arguments; the kernel reads no user memory for this call.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_EXIT_CURRENT_TASK_NR, [0; 6]) };
        // Only reached when the kernel DECLINED the exit before mutating anything.
        #[cfg(target_arch = "x86_64")]
        let code = ret.error;
        #[cfg(not(target_arch = "x86_64"))]
        let code = ret.ret0;
        Err(decode_syscall_error(code))
    }

    #[inline]
    pub unsafe fn ipc_send(ep_cap: u64, msg: &Message) -> core::result::Result<(), SyscallError> {
        let (frame, frame_len, _tx_cap, _msg_flags) = ipc_call_prepare(msg);
        let transfer_cap = msg
            .transferred_cap()
            .map(|cap| cap.0 as usize)
            .unwrap_or(SYSCALL_NO_TRANSFER_CAP as usize);
        let args = [
            ep_cap as usize,
            frame.as_ptr() as usize,
            frame_len,
            0,
            0,
            transfer_cap,
        ];
        // SAFETY: Uses architecture syscall ABI to enter kernel.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_IPC_SEND_NR, args) };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret0 != 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok(())
    }

    /// U9-SEND-FINAL §3 — issue `IpcSend` with an ARBITRARY source pointer.
    ///
    /// `ipc_send` above always passes a pointer to a local frame it just built, so no caller of
    /// it can ever hand the kernel a buffer it cannot read. That is correct for production and it
    /// is exactly why the source-fault arm of NR 1 — `record_user_fault(.., Read)` and a
    /// `PageFault` return — has never been exercised by a live boot: nothing can issue the shape.
    ///
    /// This is the same syscall, the same argument slots and the same error decoding; the ONLY
    /// difference is that the caller chooses `ptr` and `len` instead of having them derived from
    /// a `Message`. It adds no syscall number and no ABI.
    ///
    /// # Safety
    ///
    /// The caller names a raw user address the kernel will attempt to read. Passing an address
    /// the task cannot read is the intended use and is SAFE for the caller — the kernel validates
    /// every byte through its own page tables and answers with a recorded fault rather than
    /// touching the address in this task's context. Passing a readable address performs an
    /// ordinary send of those `len` bytes.
    #[inline]
    pub unsafe fn ipc_send_raw_source(
        ep_cap: u64,
        ptr: usize,
        len: usize,
    ) -> core::result::Result<(), SyscallError> {
        let args = [
            ep_cap as usize,
            ptr,
            len,
            0,
            0,
            SYSCALL_NO_TRANSFER_CAP as usize,
        ];
        // SAFETY: Uses architecture syscall ABI to enter kernel, exactly as `ipc_send` does.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_IPC_SEND_NR, args) };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret0 != 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok(())
    }

    /// What a raw receive reported: the frame's three return lanes and its error lane.
    ///
    /// Deliberately not a `Message`: a shared-region receive does not return a payload at all —
    /// it returns a MAPPING. `ret1` is the page-rounded mapped length and `ret2` the
    /// receiver-local transfer capability; decoding the frame through `ipc_recv_v2`'s metadata
    /// struct would discard both.
    ///
    /// The mapped BASE is deliberately absent. The kernel maps at exactly the address the
    /// receiver asked for (`Ok((requested_va, mapped_len))`), so the caller already knows it —
    /// and the base is reported in an inline ARGUMENT register that the x86_64 syscall stub does
    /// not carry back. Surfacing it would mean changing every port's syscall return convention
    /// to serve a witness, which is the wrong trade: reading the mapped bytes proves the mapping
    /// exists more convincingly than echoing the address back would.
    #[derive(Debug, Clone, Copy)]
    pub struct RawRecvRet {
        pub ret0: u64,
        pub ret1: u64,
        pub ret2: u64,
        pub err: u64,
    }

    impl RawRecvRet {
        /// The syscall's error code, from whichever lane this port puts it in.
        ///
        /// x86_64 carries it in its own error register; aarch64 and riscv64 put it in `ret0`,
        /// which a successful shared-region receive sets to `0` (`frame.set_ok(0, ..)`).
        #[must_use]
        pub fn error_code(&self) -> u64 {
            #[cfg(target_arch = "x86_64")]
            {
                self.err
            }
            #[cfg(not(target_arch = "x86_64"))]
            {
                self.ret0
            }
        }
    }

    /// U9-RECV-QUEUE1 §3 — issue `IpcRecv` (NR 2) or `IpcRecvTimeout` (NR 5) with NO recv-v2
    /// metadata buffer, and report the raw frame.
    ///
    /// Every other receive wrapper here supplies a 40-byte metadata buffer, which is right for a
    /// payload receive and makes a SHARED-REGION receive impossible to issue: the kernel's
    /// `recv_shared_mem_map_intent_flags` reads its map-intent word from argument 4, and argument
    /// 4 is where those wrappers put the metadata LENGTH (NR 2) or POINTER (NR 5). A metadata
    /// buffer therefore presents itself as an unknown map-intent bit pattern and the canonical
    /// handler answers `InvalidArgs` before it maps anything.
    ///
    /// With `meta = 0` the map-intent word is `0`, which the canonical reader defines as
    /// read-write — the shape a shared-region receive needs. This adds no syscall number and no
    /// ABI; it is the same two syscalls with the arguments a mapping receive requires.
    ///
    /// `map_intent` goes in argument 4, which is where the kernel's
    /// `recv_shared_mem_map_intent_flags` reads it on BOTH syscalls. `0` means the kernel's
    /// default read-write; `SYSCALL_RECV_MAP_INTENT_READ` asks for a read-only mapping, which is
    /// what a capability granted `READ | MAP` can actually back.
    ///
    /// Putting it there is also what keeps argument 4 from being read as a metadata field: for
    /// NR 2 arg 4 is the metadata LENGTH and `MAP_INTENT_READ` is far below the 40 bytes that
    /// would select a recv-v2 writeback, and for NR 5 it is the metadata POINTER whose length in
    /// arg 5 is zero. Neither syscall writes a metadata struct here.
    ///
    /// `timeout_ticks` is ignored for NR 2, which has no timeout slot.
    ///
    /// # Safety
    ///
    /// The caller names a raw user address range the kernel may MAP INTO. It must be a range this
    /// task owns and does not already have mapped, or the kernel refuses through its own
    /// validation rather than corrupting anything.
    #[inline]
    pub unsafe fn ipc_recv_raw_mapping(
        nr: usize,
        ep_cap: u64,
        ptr: usize,
        len: usize,
        timeout_ticks: u64,
        map_intent: usize,
    ) -> RawRecvRet {
        // NR 2: arg 3 is the recv-v2 metadata POINTER (zero here), arg 4 its LENGTH.
        // NR 5: arg 3 is the timeout, arg 4 the metadata POINTER, arg 5 its LENGTH (zero here).
        // On both, arg 4 is also the map-intent word.
        let args = if nr == SYSCALL_IPC_RECV_TIMEOUT_NR {
            [
                ep_cap as usize,
                ptr,
                len,
                timeout_ticks as usize,
                map_intent,
                0,
            ]
        } else {
            [ep_cap as usize, ptr, len, 0, map_intent, 0]
        };
        // SAFETY: Uses architecture syscall ABI to enter kernel, exactly as `ipc_recv` does.
        let ret = unsafe { crate::arch::raw_syscall(nr, args) };
        RawRecvRet {
            ret0: ret.ret0 as u64,
            ret1: ret.ret1 as u64,
            ret2: ret.ret2 as u64,
            err: ret.error as u64,
        }
    }

    /// A receive exactly as `nr` and `args` say, once, and what the registers hold after it. The
    /// buffers are looked at by nobody but the kernel: a witness that must not touch them before
    /// the call reads them itself afterwards.
    ///
    /// # Safety
    ///
    /// The caller names raw user addresses the kernel may WRITE TO: the payload at `args[1]` and
    /// the metadata where `nr` has its pointer (NR 2: `args[3]`; NR 5: `args[4]`).
    #[inline]
    pub unsafe fn ipc_recv_raw(nr: usize, args: [usize; 6]) -> RawRecvRet {
        // SAFETY: Uses architecture syscall ABI to enter kernel, exactly as `ipc_recv` does.
        let ret = unsafe { crate::arch::raw_syscall(nr, args) };
        RawRecvRet {
            ret0: ret.ret0 as u64,
            ret1: ret.ret1 as u64,
            ret2: ret.ret2 as u64,
            err: ret.error as u64,
        }
    }

    /// Stage 163 proof-only: timed/blocking `IpcSend`. Identical to `ipc_send`
    /// except it sets the send-timeout field (`SYSCALL_ARG_INLINE_PAYLOAD1`, arg
    /// slot 4) to `timeout_ticks`, which the kernel routes through
    /// `ipc_send_with_deadline`. On a FULL endpoint the sender then becomes a real
    /// blocked sender-waiter (instead of the non-blocking `ipc_send`'s immediate
    /// `WouldBlock`), and the send completes successfully once a receiver drain
    /// frees a slot and refills this sender's message. Reuses the existing
    /// `IpcSend` syscall + ABI — no syscall number or IPC ABI change. Returns the
    /// kernel result (`Ok` on woken-and-delivered; `TimedOut` if the deadline
    /// elapses first).
    #[inline]
    pub unsafe fn ipc_send_timeout_ticks(
        ep_cap: u64,
        msg: &Message,
        timeout_ticks: u64,
    ) -> core::result::Result<(), SyscallError> {
        let (frame, frame_len, _tx_cap, _msg_flags) = ipc_call_prepare(msg);
        let transfer_cap = msg
            .transferred_cap()
            .map(|cap| cap.0 as usize)
            .unwrap_or(SYSCALL_NO_TRANSFER_CAP as usize);
        let args = [
            ep_cap as usize,
            frame.as_ptr() as usize,
            frame_len,
            0,
            timeout_ticks as usize,
            transfer_cap,
        ];
        // SAFETY: Uses architecture syscall ABI to enter kernel.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_IPC_SEND_NR, args) };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret0 != 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok(())
    }

    /// VFS-RING1 / VFS-FORK1 — this runtime's fork epoch. [`fork`] and [`fork_raw`] advance it
    /// twice: once before entering NR 12 and once after it returns (in the parent, and in the
    /// child, which inherits the first advance), whether the fork succeeded or not.
    ///
    /// Every registered window, registration buffer and ring control window records the epoch
    /// read *before* its memory was mapped (`file_session::RegBuf`), and every use refuses once
    /// the epoch differs: after a fork every writable page is copy-on-write in both processes, so
    /// neither side's writes reach a backend's mapping of that memory any more. The advance before
    /// the syscall makes a sibling thread's check fail from the moment a fork starts; the advance
    /// after it makes memory mapped while the fork was in progress stale too. A failed fork moves
    /// the epoch as well, whether or not it was refused by the kernel (conservative everywhere).
    ///
    /// Runtime-only: an NR 12 issued without these wrappers does not move the epoch, and the
    /// kernel enforces none of this.
    static FORK_EPOCH: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

    pub fn fork_epoch() -> u64 {
        FORK_EPOCH.load(core::sync::atomic::Ordering::Acquire)
    }

    /// One advance of the fork epoch. The fork wrappers call it before and after NR 12; hosted
    /// tests call it to stand for those two points (no real fork there).
    #[doc(hidden)]
    pub fn note_fork_boundary() {
        FORK_EPOCH.fetch_add(1, core::sync::atomic::Ordering::AcqRel);
    }

    /// The lowest TID the kernel gives a fork child: its `INITIAL_DYNAMIC_TID`, the floor its
    /// allocator starts from and wraps back to.
    pub const FORK_CHILD_TID_MIN: u64 = 10_000;

    /// What a `Fork` (NR 12) returned: `Some(0)` in the child, `Some(child_tid)` in the parent,
    /// `None` when there is no child.
    ///
    /// AArch64 and RISC-V have no error lane: a refusal is the error code in the first return
    /// lane. Codes are 1..=11 and 255 and a child TID is never below [`FORK_CHILD_TID_MIN`], so
    /// the lane alone tells them apart. x86_64 also has the error lane, and the same rule holds.
    pub const fn decode_fork_return(ret0: u64, error: u64) -> Option<u64> {
        if error != 0 || (ret0 != 0 && ret0 < FORK_CHILD_TID_MIN) {
            None
        } else {
            Some(ret0)
        }
    }

    /// Fork this process: `Some(0)` in the child, `Some(child_tid)` in the parent, `None` if the
    /// kernel refused and no child exists (see [`decode_fork_return`]; [`fork_raw`] keeps the
    /// lanes and so the reason).
    ///
    /// # Safety
    /// The child is a copy of the calling thread alone: it must not rely on any other thread of
    /// this process, nor touch memory excluded from fork.
    #[inline]
    pub unsafe fn fork() -> Option<u64> {
        let args = [0usize; 6];
        note_fork_boundary();
        // SAFETY: Uses architecture syscall ABI to enter kernel.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_FORK_NR, args) };
        note_fork_boundary();
        decode_fork_return(ret.ret0 as u64, ret.error as u64)
    }

    /// All raw return lanes from a `Fork` (NR 12) syscall, exposed without lossy
    /// conversion. Stage 163C: the previous wrappers collapsed every fork outcome to
    /// `None`/`Some` and hid the actual error code; this lets the proof workload log
    /// `ret0/ret1/ret2/err` and decode role + error meaning faithfully. `arch` is the
    /// target name so the log records which ABI produced these lanes.
    #[derive(Debug, Clone, Copy)]
    pub struct ForkSyscallRet {
        pub ret0: u64,
        pub ret1: u64,
        pub ret2: u64,
        pub err: u64,
        pub arch: &'static str,
    }

    /// Stage 163C proof-only: raw `Fork` (NR 12) that returns every return lane
    /// (`ret0/ret1/ret2/err`) without conversion, so the caller can log the exact
    /// kernel return and decode role/error itself. Reuses the existing `Fork`
    /// syscall — no ABI change.
    #[inline]
    pub unsafe fn fork_raw() -> ForkSyscallRet {
        let args = [0usize; 6];
        note_fork_boundary();
        // SAFETY: Uses architecture syscall ABI to enter kernel.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_FORK_NR, args) };
        note_fork_boundary();
        let arch = if cfg!(target_arch = "x86_64") {
            "x86_64"
        } else if cfg!(target_arch = "aarch64") {
            "aarch64"
        } else if cfg!(target_arch = "riscv64") {
            "riscv64"
        } else {
            "unknown"
        };
        ForkSyscallRet {
            ret0: ret.ret0 as u64,
            ret1: ret.ret1 as u64,
            ret2: ret.ret2 as u64,
            err: ret.error as u64,
            arch,
        }
    }

    /// A blocking receive. `Ok(None)` is no longer produced (see [`ipc_recv_v2`]); the type is
    /// kept for its callers.
    #[inline]
    pub unsafe fn ipc_recv(ep_cap: u64) -> core::result::Result<Option<Message>, SyscallError> {
        match unsafe { ipc_recv_v2(ep_cap) }? {
            Some(received) => Ok(Some(received.message)),
            None => Ok(None),
        }
    }

    #[inline]
    pub unsafe fn ipc_recv_v2(
        ep_cap: u64,
    ) -> core::result::Result<Option<ReceivedMessage>, SyscallError> {
        // Receive buffer is sized for legacy inline-request framing cases where the
        // kernel may strip a request prefix before exposing payload via out-meta.
        // Userspace decodes payload/opcode exclusively from IpcRecvMetaV2.
        const FRAMED_MAX: usize = 2 + Message::MAX_PAYLOAD;
        let mut payload = [0u8; FRAMED_MAX];
        let mut meta = IpcRecvMetaV2 {
            status: u64::MAX,
            opcode: 0,
            flags: 0,
            payload_len: 0,
            cap_id: SYSCALL_NO_TRANSFER_CAP,
            recv_meta_flags: 0,
            sender_tid: 0,
        };
        let args = [
            ep_cap as usize,
            payload.as_mut_ptr() as usize,
            FRAMED_MAX,
            (&mut meta as *mut IpcRecvMetaV2) as usize,
            core::mem::size_of::<IpcRecvMetaV2>(),
            SYSCALL_RECV_MAP_INTENT_DEFAULT,
        ];
        // VFS-SESSION1 (VS1-K1): a blocking receive the kernel ends WITHOUT a delivery answers
        // `WouldBlock`. That happens only when a concurrent send or queued reply took this thread
        // as the endpoint's waiter while the message went onto the endpoint's queue; the kernel's
        // contract (`wake_waiter_for_endpoint_split`, `wake_taken_endpoint_waiter_split`) is that
        // the receiver receives again and finds it. This is the runtime's half of that contract:
        // a caller waiting for its reply must not read "nothing" and abandon the call, which
        // would leave the reply queued for its NEXT call.
        loop {
            // SAFETY: Uses architecture syscall ABI to enter kernel.
            let ret = unsafe { crate::arch::raw_syscall(SYSCALL_IPC_RECV_NR, args) };
            #[cfg(target_arch = "x86_64")]
            let failed = (ret.error != 0).then(|| decode_syscall_error(ret.error));
            #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
            let failed =
                (ret.ret0 != 0 && meta.status == u64::MAX).then(|| decode_syscall_error(ret.ret0));
            match failed {
                None => return decode_recv_meta_v2(&meta, &payload).map(Some),
                Some(err) if recv_again_after(err) => {
                    RECV_UNDELIVERED_RETRIES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                    let _ = yield_now();
                }
                Some(err) => return Err(err),
            }
        }
    }

    /// IPC-LEASE1 — what [`ipc_recv_v2_once_into`] delivered.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct RecvInto {
        /// Bytes written at the start of the payload buffer.
        pub payload_len: usize,
        pub opcode: u16,
        /// The reply capability, when the message carries one.
        pub reply_cap: Option<u64>,
        pub sender_tid: u64,
    }

    /// IPC-LEASE1 — ONE recv-v2 into CALLER-OWNED buffers: the payload into `payload`, the
    /// 40-byte recv-v2 metadata into `meta`. Unlike [`ipc_recv_v2`] it is issued exactly once: a
    /// blocking receive that the kernel ends without a delivery is returned as `WouldBlock`, and
    /// the caller decides whether to receive again. For a witness that must see exactly where
    /// each receive's bytes land, so the buffers are the caller's, never this frame's.
    ///
    /// # Safety
    /// `ep_cap` must carry RECEIVE; the buffers must stay valid for the call.
    pub unsafe fn ipc_recv_v2_once_into(
        ep_cap: u64,
        payload: &mut [u8],
        meta: &mut [u8; 40],
    ) -> core::result::Result<RecvInto, SyscallError> {
        meta.fill(0);
        meta[..8].copy_from_slice(&u64::MAX.to_le_bytes());
        meta[16..24].copy_from_slice(&SYSCALL_NO_TRANSFER_CAP.to_le_bytes());
        let args = [
            ep_cap as usize,
            payload.as_mut_ptr() as usize,
            payload.len(),
            meta.as_mut_ptr() as usize,
            meta.len(),
            SYSCALL_RECV_MAP_INTENT_DEFAULT,
        ];
        // SAFETY: Uses architecture syscall ABI to enter kernel; both buffers are writable.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_IPC_RECV_NR, args) };
        let word = |at: usize| u64::from_le_bytes(meta[at..at + 8].try_into().unwrap_or([0; 8]));
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret0 != 0 && word(0) == u64::MAX {
            return Err(decode_syscall_error(ret.ret0));
        }
        let payload_len = u32::from_le_bytes([meta[12], meta[13], meta[14], meta[15]]) as usize;
        if payload_len > payload.len() {
            return Err(SyscallError::Internal);
        }
        let cap = word(16);
        let flags = word(24) as usize;
        Ok(RecvInto {
            payload_len,
            opcode: u16::from_le_bytes([meta[8], meta[9]]),
            reply_cap: ((flags & SYSCALL_RECV_META_REPLY_CAP) != 0
                && cap != SYSCALL_NO_TRANSFER_CAP)
                .then_some(cap),
            sender_tid: word(32),
        })
    }

    /// VS1-K1: whether a blocking receive that failed with `err` is to be issued again — only
    /// the kernel's "woken without a delivery" answer, `WouldBlock`.
    pub fn recv_again_after(err: SyscallError) -> bool {
        matches!(err, SyscallError::WouldBlock)
    }

    /// VS1-K1: how many times [`ipc_recv_v2`] received again after an undelivered wake,
    /// process-wide.
    pub static RECV_UNDELIVERED_RETRIES: core::sync::atomic::AtomicU64 =
        core::sync::atomic::AtomicU64::new(0);

    /// The pure half of [`ipc_recv_v2`]: turn the kernel's out-metadata and payload buffer into a
    /// [`ReceivedMessage`]. `cap_id` is carried full width (VFS-CORRECT1B: it used to be cut to
    /// 32 bits, which loses a generation above 65,535); the metadata flags say whether it is a
    /// reply capability or a transferred one, and `SYSCALL_NO_TRANSFER_CAP` means neither.
    fn decode_recv_meta_v2(
        meta: &IpcRecvMetaV2,
        payload: &[u8],
    ) -> core::result::Result<ReceivedMessage, SyscallError> {
        let payload_len = meta.payload_len as usize;
        if payload_len > Message::MAX_PAYLOAD || payload_len > payload.len() {
            return Err(SyscallError::Internal);
        }
        let opcode = meta.opcode;
        let msg_payload = &payload[..payload_len];
        let data_len = msg_payload.len();
        let returned_cap = if meta.cap_id == SYSCALL_NO_TRANSFER_CAP {
            None
        } else {
            Some(meta.cap_id)
        };
        let preview_len = core::cmp::min(data_len, 32);
        let _ = preview_len;
        let recv_meta_flags = meta.recv_meta_flags as usize;
        let reply_cap = if (recv_meta_flags & SYSCALL_RECV_META_REPLY_CAP) != 0 {
            returned_cap
        } else {
            None
        };
        let transferred_cap = if (recv_meta_flags & SYSCALL_RECV_META_TRANSFERRED_CAP) != 0 {
            returned_cap
        } else {
            None
        };
        let flags = if transferred_cap.is_some() {
            Message::FLAG_CAP_TRANSFER
        } else {
            0
        };
        let msg =
            Message::with_header(meta.sender_tid, opcode, flags, transferred_cap, msg_payload)
                .map_err(|_| SyscallError::InvalidArgs)?;
        Ok(ReceivedMessage {
            message: msg,
            reply_cap,
            transferred_cap,
            sender_tid: meta.sender_tid,
        })
    }

    // ── Stage 198E3C1: narrow userspace shared-region (IpcSendSharedRegionDirect) helpers ─────────
    // These reuse the EXISTING IpcSend / IpcRecv / TransferRelease syscalls + the existing cap-transfer
    // Message representation — no new syscall, ABI field, or second shared-region representation.

    /// Message opcode selecting a shared-region cap transfer (IPC message ABI; mirrors the kernel's
    /// `OPCODE_SHARED_MEM`). Not a new syscall/ABI variant — just the header opcode value.
    pub const OPCODE_SHARED_MEM: u16 = 1;
    /// `Syscall::TransferRelease` number (mirrors `SYSCALL_TRANSFER_RELEASE_NR`).
    const SYSCALL_TRANSFER_RELEASE_NR: usize = 4;

    /// Outcome of a successful shared-region receive.
    pub struct SharedRegionRecv {
        /// Receiver-local transferred cap — ALSO the cleanup token. Nonzero; differs from the sender's
        /// source cap.
        pub receiver_cap: u64,
        /// VA the two-page region is mapped at (the caller-provided window).
        pub mapped_base: usize,
        pub mapped_len: usize,
        pub sender_tid: u64,
        pub opcode: u16,
        pub payload_len: usize,
    }

    /// Kernel `Message::MAX_PAYLOAD` (mirror). An `IpcSend` whose `arg(LEN)` EXCEEDS this selects the
    /// large shared-region transfer branch; `arg(LEN) <= this` is an ordinary inline cap transfer.
    pub const IPC_MESSAGE_MAX_PAYLOAD: usize = 128;
    /// Kernel `SharedMemoryRegion::ENCODED_LEN` (mirror): the region descriptor the kernel builds.
    pub const SHARED_REGION_DESCRIPTOR_LEN: usize = 16;
    /// Descriptor field byte offsets (mirror of `SharedMemoryRegion::encode`): offset `u64` then len
    /// `u64`, little-endian.
    pub const SHARED_REGION_DESCRIPTOR_OFFSET_AT: usize = 0;
    pub const SHARED_REGION_DESCRIPTOR_LEN_AT: usize = 8;

    /// Stage 198E3C2A: the CANONICAL, architecture-neutral shared-region send. The kernel selects the
    /// shared-region transfer purely by the LARGE-transfer form of `IpcSend` — `arg(SYSCALL_ARG_PTR)`
    /// carries the byte OFFSET into the source object and `arg(SYSCALL_ARG_LEN)` carries the region
    /// byte length, which MUST exceed `IPC_MESSAGE_MAX_PAYLOAD` (128) or the send is decoded as an
    /// ordinary inline cap transfer. The transferred source cap rides in `arg(SYSCALL_ARG_TRANSFER_
    /// CAP)`. This helper builds NO inline `Message` and depends on NO `OPCODE_SHARED_MEM` framing —
    /// the kernel produces the opcode + the 16-byte `SharedMemoryRegion` descriptor. The source cap
    /// is PRESERVED (delegated through the transfer envelope, not moved). Rejects `region_len <=
    /// IPC_MESSAGE_MAX_PAYLOAD` and an overflowing `offset + region_len` locally with `InvalidArgs`.
    /// Returns the canonical kernel `SyscallError` unchanged (`WouldBlock` on the pre-ack retry path).
    ///
    /// # Safety
    /// `send_ep` must be a valid SEND cap and `mem_cap` a valid transferable MemoryObject/DmaRegion.
    pub unsafe fn send_shared_region_large(
        send_ep: u64,
        mem_cap: u64,
        offset: usize,
        region_len: usize,
    ) -> core::result::Result<(), SyscallError> {
        if mem_cap == 0 {
            return Err(SyscallError::InvalidArgs);
        }
        // Local guards mirroring the kernel: the large-transfer branch requires len > MAX_PAYLOAD,
        // and `offset + region_len` must not overflow (the kernel's validate_user_region rejects an
        // overflow / out-of-range region).
        if region_len <= IPC_MESSAGE_MAX_PAYLOAD {
            return Err(SyscallError::InvalidArgs);
        }
        if offset.checked_add(region_len).is_none() {
            return Err(SyscallError::InvalidArgs);
        }
        // args: [ep_cap(ARG_CAP=0), offset(ARG_PTR=1), region_len(ARG_LEN=2), _, _, mem_cap(
        // ARG_TRANSFER_CAP=5)]. The kernel stashes exactly one transfer envelope, builds the
        // OPCODE_SHARED_MEM message with the encoded descriptor, and (for a blocked recv-v2 waiter)
        // delivers it directly.
        let args = [send_ep as usize, offset, region_len, 0, 0, mem_cap as usize];
        // SAFETY: architecture syscall ABI entry; the transferred cap authorizes the region.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_IPC_SEND_NR, args) };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret0 != 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok(())
    }

    /// Oracle convenience over [`send_shared_region_large`]: transfer the WHOLE two-page oracle
    /// region at offset 0 (`SHARED_REGION_ORACLE_LEN = 8192 > 128`). Identical encoding to the
    /// sealed x86_64 live oracle.
    ///
    /// # Safety
    /// Same contract as [`send_shared_region_large`].
    pub unsafe fn send_shared_region(
        send_ep: u64,
        mem_cap: u64,
    ) -> core::result::Result<(), SyscallError> {
        // SAFETY: forwards to the canonical helper with the oracle's offset 0 + two-page length.
        unsafe { send_shared_region_large(send_ep, mem_cap, 0, SHARED_REGION_ORACLE_LEN) }
    }

    /// Stage 198E3C1: recv-v2 shared-region receive with a DEDICATED page-aligned two-page destination
    /// window. The blocked-waiter DIRECT delivery maps the region READ-ONLY at `map_va` (the producer
    /// hardcodes `map_write=false`), so no map-intent argument is needed — the child only supplies the
    /// destination window + a valid metadata buffer. On success the receiver-local cap is decoded from
    /// `IpcRecvMetaV2.cap_id` (present iff the `TRANSFERRED_CAP` meta flag is set); the two mapped
    /// pages are then readable at `map_va`. Rejects a malformed (non-aligned / non-two-page) window and
    /// missing transferred-cap metadata locally.
    ///
    /// # Safety
    /// `map_va..map_va+map_len` must be a currently-unmapped, page-aligned two-page userspace window.
    pub unsafe fn recv_shared_region_v2(
        recv_ep: u64,
        map_va: usize,
        map_len: usize,
    ) -> core::result::Result<Option<SharedRegionRecv>, SyscallError> {
        const PAGE: usize = 4096;
        if map_va == 0
            || map_va % PAGE != 0
            || map_len == 0
            || map_len % PAGE != 0
            || map_len != 2 * PAGE
        {
            return Err(SyscallError::InvalidArgs);
        }
        let mut meta = IpcRecvMetaV2 {
            status: u64::MAX,
            opcode: 0,
            flags: 0,
            payload_len: 0,
            cap_id: SYSCALL_NO_TRANSFER_CAP,
            recv_meta_flags: 0,
            sender_tid: 0,
        };
        // args: [recv_ep, payload_ptr = map_va, payload_len = map_len, meta_ptr, meta_len, unused].
        let args = [
            recv_ep as usize,
            map_va,
            map_len,
            (&mut meta as *mut IpcRecvMetaV2) as usize,
            core::mem::size_of::<IpcRecvMetaV2>(),
            0,
        ];
        // SAFETY: architecture syscall ABI entry; buffers outlive the call.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_IPC_RECV_NR, args) };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            let err = decode_syscall_error(ret.error);
            return if matches!(err, SyscallError::WouldBlock) {
                Ok(None)
            } else {
                Err(err)
            };
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret0 != 0 && meta.status == u64::MAX {
            let err = decode_syscall_error(ret.ret0);
            return if matches!(err, SyscallError::WouldBlock) {
                Ok(None)
            } else {
                Err(err)
            };
        }
        let has_cap = (meta.recv_meta_flags as usize & SYSCALL_RECV_META_TRANSFERRED_CAP) != 0
            && meta.cap_id != SYSCALL_NO_TRANSFER_CAP;
        if !has_cap {
            // A shared-region delivery MUST carry the receiver-local cap; malformed metadata otherwise.
            return Err(SyscallError::InvalidArgs);
        }
        Ok(Some(SharedRegionRecv {
            receiver_cap: meta.cap_id,
            mapped_base: map_va,
            mapped_len: map_len,
            sender_tid: meta.sender_tid,
            opcode: meta.opcode as u16,
            payload_len: meta.payload_len as usize,
        }))
    }

    /// Stage 198E3C1: release the shared-region mapping via its cleanup token (the receiver-local
    /// cap). `TransferRelease(cap, base=0, len=0)` lets the kernel resolve the active mapping, unmap
    /// it (two-phase shootdown), revoke the cap, and remove the mapping. The FIRST release returns
    /// `Ok(map_len)`; a DUPLICATE release returns `SyscallError::InvalidArgs` (the cap + mapping are
    /// gone) — the canonical stale/invalid rejection, surfaced verbatim.
    ///
    /// # Safety
    /// `cleanup_cap` must be the receiver-local cap returned by `recv_shared_region_v2`.
    /// U9-XFER2 §4 — NR 4's EXPLICIT-RANGE shape: release `base..base+len` in the caller's own
    /// address space, naming `cleanup_cap` as the capability to revoke.
    ///
    /// The source has always implemented this shape; what it lacked was a caller, and therefore
    /// evidence. This is that caller. It is not a new ABI — the same three registers the
    /// registered-range form uses, with the base/len pair non-zero instead of `(0, 0)`.
    ///
    /// # Safety
    /// Architecture syscall ABI entry.
    pub unsafe fn release_shared_region_range(
        cleanup_cap: u64,
        base: usize,
        len: usize,
    ) -> core::result::Result<usize, SyscallError> {
        if cleanup_cap == 0 || base == 0 || len == 0 {
            return Err(SyscallError::InvalidArgs);
        }
        let args = [cleanup_cap as usize, base, len, 0, 0, 0];
        // SAFETY: architecture syscall ABI entry.
        note_map_op();
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_TRANSFER_RELEASE_NR, args) };
        #[cfg(target_arch = "x86_64")]
        {
            if ret.error != 0 {
                return Err(decode_syscall_error(ret.error));
            }
            Ok(ret.ret0)
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            const PAGE: usize = 4096;
            if ret.ret0 < PAGE || !ret.ret0.is_multiple_of(PAGE) {
                return Err(decode_syscall_error(ret.ret0));
            }
            Ok(ret.ret0)
        }
    }

    /// U9-XFER2 §4 — NR 13 `VmAnonMap`, used by the grant witness to prove a released window is
    /// genuinely unmapped: a fresh anonymous mapping over it can only succeed if the release
    /// really removed the pages, not merely the registry entry.
    ///
    /// # Safety
    /// Architecture syscall ABI entry.
    pub unsafe fn vm_anon_map(
        addr: usize,
        len: usize,
        prot: usize,
    ) -> core::result::Result<usize, SyscallError> {
        const SYSCALL_VM_ANON_MAP_NR: usize = 13;
        let args = [0, addr, len, prot, 0, 0];
        // SAFETY: architecture syscall ABI entry.
        note_map_op();
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_VM_ANON_MAP_NR, args) };
        #[cfg(target_arch = "x86_64")]
        {
            if ret.error != 0 {
                return Err(decode_syscall_error(ret.error));
            }
            Ok(ret.ret0)
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            const PAGE: usize = 4096;
            if ret.ret0 < PAGE || !ret.ret0.is_multiple_of(PAGE) {
                return Err(decode_syscall_error(ret.ret0));
            }
            Ok(ret.ret0)
        }
    }

    /// STORAGE-TRANSPORT1 (ABI v16) — NR 13 object mode: allocate ONE zeroed system-RAM
    /// MemoryObject covering `addr..addr+len` (rounded up to pages, at most
    /// `VM_ANON_OBJECT_MAX_PAGES`), map it there, and return `(addr, mapped_len, cap)`. `prot` must
    /// include READ and must not include EXEC; every page of the range must be unmapped. All or
    /// nothing: on any error nothing is mapped, held or allocated.
    ///
    /// The capability is the owner's handle: send it (NR 1 large send) to share the buffer, and
    /// release everything with [`release_shared_region_range`]`(cap, addr, mapped_len)` (NR 4
    /// explicit form), which unmaps the owner's range, revokes every delegated copy and returns the
    /// frames once nothing else references them.
    ///
    /// # Safety
    /// Architecture syscall ABI entry; the range must be one the caller does not otherwise use.
    pub unsafe fn vm_anon_map_object(
        addr: usize,
        len: usize,
        prot: usize,
    ) -> core::result::Result<(usize, usize, u64), SyscallError> {
        // SAFETY: the caller's contract.
        unsafe { vm_anon_map_object_mode(addr, len, prot, VM_ANON_F_OBJECT) }
    }

    /// VM-SHARED2 (ABI v17) — [`vm_anon_map_object`] for an object EXCLUDED FROM FORK: a fork
    /// leaves the caller's mappings of it exactly as they are, and the child gets neither a mapping
    /// of it nor a capability to it. The property is the object's, fixed here.
    ///
    /// Data that the child must see has to live elsewhere, and a child must not touch the range:
    /// it is unmapped there.
    ///
    /// # Safety
    /// As [`vm_anon_map_object`].
    pub unsafe fn vm_anon_map_fork_excluded(
        addr: usize,
        len: usize,
        prot: usize,
    ) -> core::result::Result<(usize, usize, u64), SyscallError> {
        // SAFETY: the caller's contract.
        unsafe {
            vm_anon_map_object_mode(addr, len, prot, VM_ANON_F_OBJECT | VM_ANON_F_FORK_EXCLUDED)
        }
    }

    unsafe fn vm_anon_map_object_mode(
        addr: usize,
        len: usize,
        prot: usize,
        mode: usize,
    ) -> core::result::Result<(usize, usize, u64), SyscallError> {
        const SYSCALL_VM_ANON_MAP_NR: usize = 13;
        let args = [0, addr, len, prot, mode, 0];
        // SAFETY: architecture syscall ABI entry.
        note_map_op();
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_VM_ANON_MAP_NR, args) };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        // AArch64 / RISC-V: an error leaves `ret1`/`ret2` zero; success always names a capability.
        if ret.ret2 == 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok((ret.ret0, ret.ret1, ret.ret2 as u64))
    }

    /// A shared region taken off an endpoint by [`recv_shared_region_probe`].
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ProbedMessage {
        /// A region, mapped at the window's base: the receiver-local capability (release it with
        /// [`release_shared_region_mapping`]) and the mapped length.
        Region { cap: u64, len: usize },
        /// An ordinary inline message (copied into the window and otherwise ignored).
        Inline { len: usize },
    }

    /// STORAGE-TRANSPORT1 — take ONE queued message off `recv_ep` without blocking (NR 5,
    /// deadline 0) into the page-aligned window `window..window+window_len`. A shared region is
    /// mapped there — writable only if `write` (the map-intent word) and only if the transferred
    /// capability allows it — and a receiver-local capability minted.
    ///
    /// No recv-v2 metadata is requested, deliberately: NR 5's metadata pointer is also the
    /// map-intent word (`args[4]`), so the two cannot both be given; and the queued region receive
    /// reports no sender. `Ok(None)` when nothing is queued.
    ///
    /// # Safety
    /// The window must be unmapped, page-aligned, and at least as long as any region that may be
    /// queued (a shorter window consumes the region and fails).
    pub unsafe fn recv_shared_region_probe(
        recv_ep: u64,
        window: usize,
        window_len: usize,
        write: bool,
    ) -> core::result::Result<Option<ProbedMessage>, SyscallError> {
        const PAGE: usize = 4096;
        if window == 0 || window % PAGE != 0 || window_len == 0 || window_len % PAGE != 0 {
            return Err(SyscallError::InvalidArgs);
        }
        let intent = SYSCALL_RECV_MAP_INTENT_READ | if write { 0x2 } else { 0 };
        let args = [recv_ep as usize, window, window_len, 0, intent, 0];
        note_map_op();
        // SAFETY: architecture syscall ABI entry; the window is the caller's.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_IPC_RECV_TIMEOUT_NR, args) };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            let err = decode_syscall_error(ret.error);
            return if matches!(err, SyscallError::WouldBlock | SyscallError::TimedOut) {
                Ok(None)
            } else {
                Err(err)
            };
        }
        // AArch64 / RISC-V: an error zeroes `ret1`/`ret2`; every success leaves a capability or
        // the no-transfer sentinel in `ret2`.
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret2 == 0 {
            let err = decode_syscall_error(ret.ret0);
            return if matches!(err, SyscallError::WouldBlock | SyscallError::TimedOut) {
                Ok(None)
            } else {
                Err(err)
            };
        }
        let cap = ret.ret2 as u64;
        // A region answers `(0, mapped_len, cap)` with a page-multiple length; an inline message
        // answers `(sender, payload_len <= 128, cap-or-sentinel)`.
        if cap != SYSCALL_NO_TRANSFER_CAP && ret.ret1 >= PAGE && ret.ret1 % PAGE == 0 {
            Ok(Some(ProbedMessage::Region { cap, len: ret.ret1 }))
        } else {
            Ok(Some(ProbedMessage::Inline { len: ret.ret1 }))
        }
    }

    pub unsafe fn release_shared_region_mapping(
        cleanup_cap: u64,
    ) -> core::result::Result<usize, SyscallError> {
        if cleanup_cap == 0 {
            return Err(SyscallError::InvalidArgs);
        }
        let args = [cleanup_cap as usize, 0, 0, 0, 0, 0];
        // SAFETY: architecture syscall ABI entry.
        note_map_op();
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_TRANSFER_RELEASE_NR, args) };
        #[cfg(target_arch = "x86_64")]
        {
            if ret.error != 0 {
                return Err(decode_syscall_error(ret.error));
            }
            Ok(ret.ret0 as usize)
        }
        // AArch64/RISC-V return-lane ABI (mirrors the frozen `decode_release` for NR 4): there is NO
        // separate error register — the kernel's `set_ok(map_len, 0, 0)` exports X0 = the released
        // length on success, while an error exports X0 = the small `SyscallError` code. Because a
        // released length is ALWAYS a nonzero page-multiple (>= PAGE) and every error code is a small
        // value below PAGE, the page-alignment test is the authoritative success/error discriminator
        // (X0 = value on OK vs X0 = error otherwise — the earlier `ret1` read was wrong: the kernel
        // leaves ret1 = 0 on this syscall). The duplicate release therefore surfaces `InvalidArgs`.
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        {
            const PAGE: usize = 4096;
            if ret.ret0 < PAGE || !ret.ret0.is_multiple_of(PAGE) {
                return Err(decode_syscall_error(ret.ret0));
            }
            Ok(ret.ret0)
        }
    }

    // ── Stage 198E3C1B: canonical two-page oracle map window + startup-slot layout ───────────────
    // The child's recv-v2 payload pointer is this dedicated, currently-UNMAPPED, page-aligned
    // two-page window. It sits in the gap between the x86_64 init image and the user stack, clear of
    // every traced userspace range (image / initrd / stack / oracle .bss buffers).

    /// x86_64 user page size (matches the kernel `PAGE_SIZE`).
    pub const SHARED_REGION_ORACLE_PAGE_SIZE: usize = 4096;
    /// The oracle region is exactly two pages (so the live path exercises multi-page mapping).
    pub const SHARED_REGION_ORACLE_PAGE_COUNT: usize = 2;
    pub const SHARED_REGION_ORACLE_LEN: usize =
        SHARED_REGION_ORACLE_PAGE_COUNT * SHARED_REGION_ORACLE_PAGE_SIZE;
    /// The base VA of the two-page window. It MUST land in the target's user address space, in the gap
    /// between the init image + initrd window (below) and the user heap/stack (above):
    /// - x86_64 uses 1 GiB — above the init image (0x0040_0000, a few MB) and the boot initrd window
    ///   (~0x0C00_1000), far below the multi-TB user stack.
    /// - AArch64's user address space is only the low `TTBR0_EL1` half below
    ///   `KERNEL_SPACE_BASE = 0x4000_0000` (1 GiB), so 1 GiB is NOT a user VA there (a map at it faults
    ///   `PrivilegeViolation`); the window sits at 512 MiB, above the image/initrd and below the user
    ///   stack (observed just under 1 GiB).
    /// - RISC-V places the default `brk` at `USER_BRK_DEFAULT_BASE = 0x4000_0000`, so 1 GiB is the HEAP
    ///   base there; the window sits at 512 MiB, in the image↔heap gap and below `KERNEL_SPACE_BASE`
    ///   (`0x8000_0000`).
    /// All oracle `.bss` scratch buffers live inside the init image, well below any window.
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    pub const SHARED_REGION_ORACLE_VA: usize = 0x2000_0000;
    #[cfg(not(any(target_arch = "aarch64", target_arch = "riscv64")))]
    pub const SHARED_REGION_ORACLE_VA: usize = 0x4000_0000;
    pub const SHARED_REGION_ORACLE_END: usize = SHARED_REGION_ORACLE_VA + SHARED_REGION_ORACLE_LEN;

    // ── Traced userspace ranges the window must NOT overlap (for the compile-time guards) ──
    /// init image load base (`USER_LOAD_BASE`, the per-arch user linker script).
    const ORACLE_TRACE_IMAGE_BASE: usize = 0x0040_0000;
    /// Generous upper bound on the init image (image is a few MB; 64 MB covers text+rodata+data+bss
    /// including every oracle scratch buffer).
    const ORACLE_TRACE_IMAGE_END: usize = 0x0400_0000;
    /// Boot initrd pointer window (`STARTUP_SLOT_INITRD_PTR` example value 0x0C00_1000) + a margin.
    const ORACLE_TRACE_INITRD_BASE: usize = 0x0C00_0000;
    const ORACLE_TRACE_INITRD_END: usize = 0x1000_0000;
    /// Conservative lower bound of the user heap/stack region the window stays below. x86_64 stacks
    /// live at ~0x7ffx_xxxx_xxxx; AArch64 stacks sit just below the 1 GiB `KERNEL_SPACE_BASE` (observed
    /// ~0x3fbc_0000, so a 768 MiB floor is strictly below); RISC-V places the default `brk` HEAP base
    /// at 1 GiB (`0x4000_0000`), so the floor is that base — the 512 MiB window stays strictly below.
    #[cfg(target_arch = "aarch64")]
    const ORACLE_TRACE_STACK_FLOOR: usize = 0x3000_0000;
    #[cfg(target_arch = "riscv64")]
    const ORACLE_TRACE_STACK_FLOOR: usize = 0x4000_0000;
    #[cfg(not(any(target_arch = "aarch64", target_arch = "riscv64")))]
    const ORACLE_TRACE_STACK_FLOOR: usize = 0x0000_1000_0000_0000;
    /// User VA ceiling: x86_64 canonical lower-half; AArch64 `TTBR0` user half = `KERNEL_SPACE_BASE`
    /// (0x4000_0000); RISC-V `KERNEL_SPACE_BASE` = 0x8000_0000.
    #[cfg(target_arch = "aarch64")]
    const ORACLE_TRACE_USER_VA_MAX: usize = 0x4000_0000;
    #[cfg(target_arch = "riscv64")]
    const ORACLE_TRACE_USER_VA_MAX: usize = 0x8000_0000;
    #[cfg(not(any(target_arch = "aarch64", target_arch = "riscv64")))]
    const ORACLE_TRACE_USER_VA_MAX: usize = 0x0000_8000_0000_0000;

    // Compile-time VA contract: alignment, exactly two pages, no overflow, valid user VA, and no
    // overlap with any traced range. A violation fails the build.
    const _: () = {
        assert!(SHARED_REGION_ORACLE_VA % SHARED_REGION_ORACLE_PAGE_SIZE == 0);
        assert!(SHARED_REGION_ORACLE_LEN == 2 * SHARED_REGION_ORACLE_PAGE_SIZE);
        assert!(SHARED_REGION_ORACLE_END > SHARED_REGION_ORACLE_VA); // no overflow
        assert!(SHARED_REGION_ORACLE_END <= ORACLE_TRACE_USER_VA_MAX); // valid user VA
        // No overlap with the init image.
        assert!(
            SHARED_REGION_ORACLE_VA >= ORACLE_TRACE_IMAGE_END
                || SHARED_REGION_ORACLE_END <= ORACLE_TRACE_IMAGE_BASE
        );
        // No overlap with the initrd window.
        assert!(
            SHARED_REGION_ORACLE_VA >= ORACLE_TRACE_INITRD_END
                || SHARED_REGION_ORACLE_END <= ORACLE_TRACE_INITRD_BASE
        );
        // Strictly below the user stack floor.
        assert!(SHARED_REGION_ORACLE_END <= ORACLE_TRACE_STACK_FLOOR);
    };

    /// The deterministic byte the oracle source region holds at object offset `off`. Varies with BOTH
    /// the in-page offset and the page index (`off >> 12`), so page 0 and page 1 hold distinct bytes
    /// at the same in-page offset — the pattern genuinely spans both pages. Mirrors the kernel's
    /// `shared_region_oracle_pattern_byte`; the child recomputes it to validate the mapping.
    pub const fn shared_region_oracle_pattern_byte(off: usize) -> u8 {
        (off as u8)
            .wrapping_add((off >> 12) as u8)
            .wrapping_add(0x5A)
    }

    // ── Startup-slot layout for the shared-region oracle (reuses the two FREE service-extra slots) ─
    // Slot 15 is `STARTUP_SLOT_INITRD_PTR` (occupied), so the report's 13/14/15 does NOT fit; only
    // slots 13 and 14 are free. The oracle therefore uses ONE endpoint cap carrying `SEND | RECEIVE`
    // (parent sends, forked child receives — they share init's CSpace), needing just two cap slots.
    /// Shared MemoryObject source cap (init-local, `READ | MAP`).
    pub const STARTUP_SLOT_SHARED_REGION_MEM_CAP: usize = 13; // == SERVICE_EXTRA_CAP_0
    /// Endpoint cap carrying `SEND | RECEIVE` for the oracle rendezvous.
    pub const STARTUP_SLOT_SHARED_REGION_ENDPOINT_CAP: usize = 14; // == SERVICE_EXTRA_CAP_1
    /// The slot-5 selector value that names this oracle (1 = FutexWake oracle; 2 = shared-region).
    pub const SHARED_REGION_ORACLE_SELECTOR: u64 = 2;
    /// The AArch64 slot-5 selector for the SAME direct shared-region oracle. Slots 1-5 name the
    /// AArch64 FutexWake / FutexWait-switch / FutexWait-idle / Yield / Yield-lone oracles, so the
    /// AArch64 shared-region oracle takes selector 6. The workload body is identical (it reuses the
    /// arch-neutral oracle core); only the boot-side selector differs from x86's `2`.
    pub const AARCH64_SHARED_REGION_ORACLE_SELECTOR: u64 = 6;
    /// The RISC-V slot-5 selector for the SAME direct shared-region oracle. Slots 1-6 name the RISC-V
    /// FutexWake / queue-switch / FutexWait-switch / FutexWait-idle / Yield-two / Yield-lone oracles,
    /// so the RISC-V shared-region oracle takes selector 7. The workload body is identical (it reuses
    /// the arch-neutral oracle core); only the boot-side selector differs from x86's `2` / AArch64's `6`.
    pub const RISCV_SHARED_REGION_ORACLE_SELECTOR: u64 = 7;

    /// Stage 159BC/D proof-only recv-v2 with a deliberately undersized payload
    /// buffer.
    ///
    /// This is used ONLY by the default-off `yarm.ipc_recv_proof` oracle
    /// workload to deterministically drive the kernel queued-split rollback
    /// path: when a queued cap-bearing message is drained, the kernel
    /// materializes the carried capability and THEN discovers the receiver's
    /// payload buffer is too small (`RecvV2WritebackOutcome::PayloadUndersized`),
    /// rolling the freshly-minted cap back (`IPC_RECV_V2_ROLLBACK_OK
    /// site=queued_split_undersize`). The meta pointer is fully valid — only the
    /// payload region is intentionally too small — so the fault is a clean,
    /// deterministic undersize, not an unmapped-address guess.
    ///
    /// Returns `Ok(())` if the recv unexpectedly succeeded (no rollback), or the
    /// `SyscallError` the kernel returned for the undersized writeback
    /// (`InvalidArgs` on the undersize path). NOT for production IPC.
    #[inline]
    pub unsafe fn ipc_recv_v2_proof_undersized(
        ep_cap: u64,
    ) -> core::result::Result<(), SyscallError> {
        // Deliberately tiny payload buffer: any queued message with a payload
        // larger than this drives the undersize rollback path.
        let mut payload = [0u8; 8];
        let mut meta = IpcRecvMetaV2 {
            status: u64::MAX,
            opcode: 0,
            flags: 0,
            payload_len: 0,
            cap_id: SYSCALL_NO_TRANSFER_CAP,
            recv_meta_flags: 0,
            sender_tid: 0,
        };
        let args = [
            ep_cap as usize,
            payload.as_mut_ptr() as usize,
            payload.len(),
            (&mut meta as *mut IpcRecvMetaV2) as usize,
            core::mem::size_of::<IpcRecvMetaV2>(),
            SYSCALL_RECV_MAP_INTENT_DEFAULT,
        ];
        // SAFETY: Uses architecture syscall ABI to enter kernel. The payload
        // pointer is valid and writable; only its length is deliberately small.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_IPC_RECV_NR, args) };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        // AArch64/riscv64 return the syscall result via x0 (ret0); there is no
        // separate error lane. The general `ipc_recv_v2` distinguishes a delivered
        // message from WouldBlock with the `meta.status == u64::MAX` heuristic, but
        // that heuristic is INVALID for the undersize rollback: the recv-v2
        // writeback copies the meta FIRST (status = sender_tid) and only THEN
        // detects the undersized payload and rolls back, so `meta.status` is no
        // longer `u64::MAX` even though the syscall failed. The kernel encodes the
        // failure (InvalidArgs) into x0 via `set_err` + the Stage 160C export, so
        // for this proof-only undersize recv a non-zero x0 IS the error (a
        // successful recv-v2 sets x0 = 0). Detect it directly from x0.
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret0 != 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok(())
    }

    #[inline]
    /// STORAGE-TRANSPORT1 — [`ipc_recv_with_deadline`] without its per-call log line, for a
    /// receive loop bounded by a clock deadline (`blkcache`'s correlated backend receive, which
    /// asks for the whole remaining budget in ticks, `ticks_covering_ns`). Returns the payload and the transferred-capability lane.
    ///
    /// # Safety
    /// Architecture syscall ABI entry.
    pub unsafe fn ipc_recv_timeout_quiet(
        ep_cap: u64,
        timeout_ticks: u64,
    ) -> core::result::Result<Option<Message>, SyscallError> {
        // SAFETY: delegated verbatim; one syscall sequence for both.
        unsafe { ipc_recv_v2_timeout_quiet(ep_cap, timeout_ticks) }.map(|r| r.map(|r| r.message))
    }

    #[inline]
    /// VFS-SESSION1 — [`ipc_recv_timeout_quiet`] with the whole receive record (sender TID,
    /// reply and transferred capabilities), for a coordinator that must not wait forever.
    ///
    /// # Safety
    /// Architecture syscall ABI entry.
    pub unsafe fn ipc_recv_v2_timeout_quiet(
        ep_cap: u64,
        timeout_ticks: u64,
    ) -> core::result::Result<Option<ReceivedMessage>, SyscallError> {
        let mut payload = [0u8; 2 + Message::MAX_PAYLOAD];
        let mut meta = IpcRecvMetaV2 {
            status: u64::MAX,
            opcode: 0,
            flags: 0,
            payload_len: 0,
            cap_id: SYSCALL_NO_TRANSFER_CAP,
            recv_meta_flags: 0,
            sender_tid: 0,
        };
        let args = [
            ep_cap as usize,
            payload.as_mut_ptr() as usize,
            payload.len(),
            timeout_ticks as usize,
            (&mut meta as *mut IpcRecvMetaV2) as usize,
            core::mem::size_of::<IpcRecvMetaV2>(),
        ];
        // SAFETY: architecture syscall ABI entry; the buffers outlive the call.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_IPC_RECV_TIMEOUT_NR, args) };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            let err = decode_syscall_error(ret.error);
            return if matches!(err, SyscallError::WouldBlock | SyscallError::TimedOut) {
                Ok(None)
            } else {
                Err(err)
            };
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret0 != 0 && meta.status == u64::MAX {
            let err = decode_syscall_error(ret.ret0);
            return if matches!(err, SyscallError::WouldBlock | SyscallError::TimedOut) {
                Ok(None)
            } else {
                Err(err)
            };
        }
        decode_recv_meta_v2(&meta, &payload).map(Some)
    }

    #[inline]
    pub unsafe fn ipc_recv_with_deadline(
        ep_cap: u64,
        timeout_ticks: u64,
    ) -> core::result::Result<Option<Message>, SyscallError> {
        let mut payload = [0u8; 2 + Message::MAX_PAYLOAD];
        let mut meta = IpcRecvMetaV2 {
            status: u64::MAX,
            opcode: 0,
            flags: 0,
            payload_len: 0,
            cap_id: SYSCALL_NO_TRANSFER_CAP,
            recv_meta_flags: 0,
            sender_tid: 0,
        };
        let args = [
            ep_cap as usize,
            payload.as_mut_ptr() as usize,
            payload.len(),
            timeout_ticks as usize,
            (&mut meta as *mut IpcRecvMetaV2) as usize,
            core::mem::size_of::<IpcRecvMetaV2>(),
        ];
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_IPC_RECV_TIMEOUT_NR, args) };
        crate::user_log!(
            "USER_RT_RECV_AFTER_SYSCALL x0={} x1={} x2={} x3={}",
            ret.ret0,
            ret.ret1,
            ret.ret2,
            args[3]
        );
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            let err = decode_syscall_error(ret.error);
            return if matches!(err, SyscallError::WouldBlock | SyscallError::TimedOut) {
                Ok(None)
            } else {
                Err(err)
            };
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret0 != 0 && meta.status == u64::MAX {
            let err = decode_syscall_error(ret.ret0);
            return if matches!(err, SyscallError::WouldBlock | SyscallError::TimedOut) {
                Ok(None)
            } else {
                Err(err)
            };
        }
        let len = meta.payload_len as usize;
        if len > Message::MAX_PAYLOAD {
            return Err(SyscallError::Internal);
        }
        let returned_cap = if meta.cap_id == SYSCALL_NO_TRANSFER_CAP {
            None
        } else {
            Some(meta.cap_id)
        };
        let recv_meta_flags = meta.recv_meta_flags as usize;
        let transfer_cap = if (recv_meta_flags & SYSCALL_RECV_META_TRANSFERRED_CAP) != 0 {
            returned_cap
        } else {
            None
        };
        let flags = if transfer_cap.is_some() {
            Message::FLAG_CAP_TRANSFER
        } else {
            0
        };
        let msg = Message::with_header(
            meta.sender_tid,
            meta.opcode,
            flags,
            transfer_cap,
            &payload[..len],
        )
        .map_err(|_| SyscallError::InvalidArgs)?;
        Ok(Some(msg))
    }

    /// U9-TIMER5 §3 — ONE idle-boundary cycle, from userspace's side of it.
    ///
    /// Issues a blocking `IpcRecvTimeout` on an endpoint nobody will send to, so the caller parks
    /// and — when it is the last runnable task — the CPU reaches its kernel idle boundary. The
    /// deadline then expires on a timer tick, and a later tick's idle-boundary advance is what
    /// selects this task and returns to it. Everything this function observes afterwards is
    /// therefore evidence about THAT return:
    ///
    /// * reaching the next instruction at all is the CONTINUATION — the resume reinstalled the
    ///   saved PC, not the syscall's entry;
    /// * `timed_out` is the RESULT, carried through each port's own completion lane;
    /// * `mask` is the REGISTER FILE, seeded and verified inside the one asm block so no compiler
    ///   spill can stand in for the kernel's snapshot.
    ///
    /// Returns `(timed_out, mask, checked)`. `checked` is how many callee-saved registers this
    /// port seeds, so `mask == (1 << checked) - 1` is "all intact" and `checked == 0` is "this
    /// port does not verify registers" rather than "they were wrong".
    ///
    /// A message actually arriving is reported as `timed_out == false`, never as an error: the
    /// witness's own caller decides whether that invalidates the round.
    #[inline]
    pub unsafe fn ipc_recv_timeout_expiry_checking_callee_saved(
        ep_cap: u64,
        timeout_ticks: u64,
        sentinel: u64,
    ) -> (bool, u32, u32) {
        let mut payload = [0u8; 2 + Message::MAX_PAYLOAD];
        let mut meta = IpcRecvMetaV2 {
            status: u64::MAX,
            opcode: 0,
            flags: 0,
            payload_len: 0,
            cap_id: SYSCALL_NO_TRANSFER_CAP,
            recv_meta_flags: 0,
            sender_tid: 0,
        };
        let args = [
            ep_cap as usize,
            payload.as_mut_ptr() as usize,
            payload.len(),
            timeout_ticks as usize,
            (&mut meta as *mut IpcRecvMetaV2) as usize,
            core::mem::size_of::<IpcRecvMetaV2>(),
        ];
        // SAFETY: the same argument block `ipc_recv_with_deadline` builds, through the bracketed
        // form of the same raw entry.
        let (ret, mask) = unsafe {
            crate::arch::raw_syscall_checking_callee_saved(
                SYSCALL_IPC_RECV_TIMEOUT_NR,
                args,
                sentinel,
            )
        };
        // The result lane each port actually uses, read exactly as `ipc_recv_with_deadline` reads
        // it — x86_64 carries the canonical error in its own lane, the other two export it into
        // ret0 and leave `meta.status` untouched when nothing was delivered.
        #[cfg(target_arch = "x86_64")]
        let timed_out = ret.error != 0
            && matches!(
                decode_syscall_error(ret.error),
                SyscallError::TimedOut | SyscallError::WouldBlock
            );
        #[cfg(not(target_arch = "x86_64"))]
        let timed_out = ret.ret0 != 0
            && meta.status == u64::MAX
            && matches!(
                decode_syscall_error(ret.ret0),
                SyscallError::TimedOut | SyscallError::WouldBlock
            );
        (timed_out, mask, crate::arch::CALLEE_SAVED_CHECKED)
    }

    /// U9-PAGEFAULT1 §3 — store through `addr`, read it back, and report whether the register
    /// file survived the fault the store is expected to take.
    ///
    /// `addr` must name a `u64`-sized, `u64`-aligned slot inside a demand-backed window this task
    /// owns — one `VmBrk` grew lazily, so the page has bounds but no mapping and the store faults.
    ///
    /// Returns `(read_back, preserved_mask, checked)`. `read_back == value` is the load-bearing
    /// fact: the faulting instruction RETRIED and completed with the right source operand. The
    /// mask reports how many of `checked` callee-saved sentinels came back intact; `checked` is 0
    /// on RISC-V, where no register may be named in inline asm here, and the value check stands
    /// alone.
    ///
    /// # Safety
    ///
    /// `addr` must be inside this task's own brk window and suitably aligned. A demand fault is
    /// expected; any OTHER fault at this address is a genuine terminal fault and will be reported
    /// as one.
    #[cfg(feature = "pagefault1-demand-witness")]
    pub unsafe fn touch_demand_page_checking_callee_saved(
        addr: usize,
        value: u64,
        sentinel: u64,
    ) -> (u64, u32, u32) {
        // SAFETY: forwarded to the caller, which owns the address.
        let (read_back, mask) =
            unsafe { crate::arch::touch_checking_callee_saved(addr, value, sentinel) };
        (read_back, mask, crate::arch::CALLEE_SAVED_CHECKED)
    }

    /// QEMU-BASELINE1 §3 — stay in userspace, reading the TSC, for `budget_cycles`, carrying
    /// callee-saved sentinels across the whole loop so every timer interrupt that lands in it
    /// returns into a checked register file. Returns `(gaps, elapsed_cycles, preserved_mask,
    /// checked)`, where `gaps` counts TSC jumps of at least `gap_cycles`; `None` on a port with
    /// no implementation.
    ///
    /// # Safety
    ///
    /// Touches no memory. Safe to call from any task; it only spends that task's time.
    #[cfg(feature = "timer-contract-witness")]
    pub unsafe fn spin_checking_callee_saved(
        budget_cycles: u64,
        gap_cycles: u64,
        sentinel: u64,
    ) -> Option<(u64, u64, u32, u32)> {
        // SAFETY: forwarded; the loop touches no memory.
        unsafe { crate::arch::spin_checking_callee_saved(budget_cycles, gap_cycles, sentinel) }
            .map(|(gaps, elapsed, mask)| (gaps, elapsed, mask, crate::arch::CALLEE_SAVED_CHECKED))
    }

    /// STORAGE-TRANSPORT1 (F10) — the largest request payload NR 6 carries: its frame is the
    /// 2-byte opcode plus the payload, bounded by `Message::MAX_PAYLOAD`.
    pub const IPC_CALL_MAX_PAYLOAD: usize = Message::MAX_PAYLOAD - 2;

    #[inline]
    pub(crate) fn ipc_call_prepare(
        msg: &Message,
    ) -> ([u8; 2 + Message::MAX_PAYLOAD], usize, Option<u64>, u16) {
        let payload_len = msg.len as usize;
        let frame_len = 2 + payload_len;
        let mut frame = [0u8; 2 + Message::MAX_PAYLOAD];
        frame[0..2].copy_from_slice(&msg.opcode.to_le_bytes());
        frame[2..frame_len].copy_from_slice(&msg.payload[..payload_len]);
        (
            frame,
            frame_len,
            msg.transferred_cap().map(|c| c.0),
            msg.flags,
        )
    }

    #[inline]
    pub unsafe fn ipc_call(
        ep_cap: u64,
        reply_recv_cap: u64,
        msg: &Message,
    ) -> core::result::Result<(), SyscallError> {
        // SAFETY: delegated verbatim to the transfer-ret variant — one implementation.
        unsafe { ipc_call_with_transfer_ret(ep_cap, reply_recv_cap, msg) }.map(|_ret2| ())
    }

    /// Exactly [`ipc_call`], additionally returning the transfer-cap return lane (`ret2`).
    ///
    /// Stage 199D HARD-STOP C: `ipc_call` succeeds with `ret2 = SYSCALL_NO_TRANSFER_CAP`,
    /// and an oracle needs to observe that lane to attest the successful-return ABI live.
    /// `ipc_call` delegates here, so there is exactly one syscall sequence and the
    /// behaviour of both is identical.
    ///
    /// # Safety
    /// As [`ipc_call`].
    #[inline]
    pub unsafe fn ipc_call_with_transfer_ret(
        ep_cap: u64,
        reply_recv_cap: u64,
        msg: &Message,
    ) -> core::result::Result<u64, SyscallError> {
        // Prepend the 2-byte opcode (LE) before the payload bytes so the receiver
        // can reconstruct the application-level opcode. The kernel ABI only passes
        // raw bytes; msg.opcode is not carried in return registers.
        let (frame, frame_len, _tx_cap, _msg_flags) = ipc_call_prepare(msg);
        // STORAGE-TRANSPORT1 (F10): a frame over the bound is refused here, before the kernel
        // would refuse it, so the caller sees the same `InvalidArgs` and no send happens.
        if frame_len > Message::MAX_PAYLOAD {
            return Err(SyscallError::InvalidArgs);
        }
        let args = [
            ep_cap as usize,
            frame.as_ptr() as usize,
            frame_len,
            0,
            0,
            reply_recv_cap as usize,
        ];
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_IPC_CALL_NR, args) };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        // VFS-CORRECT1B: AArch64 and RISC-V report an NR 6 error as the code in `ret0` with
        // `ret1` and `ret2` zeroed (every refusal path goes through `set_err`, and the export
        // writes zero to x1/x2, a1/a2); every success sets `ret0 = 0`. The test used to be
        // "`ret1`/`ret2` still hold the frame pointer and length", which a zeroed error frame
        // never matches, so a refused call (for instance `InvalidCapability` on the send cap)
        // was reported as sent and the caller then blocked on a reply that could never come.
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret0 != 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok(ret.ret2 as u64)
    }

    #[inline]
    pub unsafe fn spawn_process(
        image_id: u64,
        parent_pid: u64,
    ) -> core::result::Result<u64, SyscallError> {
        let args = [image_id as usize, parent_pid as usize, 0, 0, 0, 0];
        // SAFETY: Uses architecture syscall ABI to enter kernel.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_SPAWN_PROCESS_NR, args) };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret0 != 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok(ret.ret1 as u64)
    }

    #[inline]
    pub unsafe fn spawn_process_with_startup_caps(
        image_id: u64,
        parent_pid: u64,
        startup_args: &[u64; 18],
    ) -> core::result::Result<(u64, u64, u64), SyscallError> {
        let args = [
            image_id as usize,
            parent_pid as usize,
            startup_args.as_ptr() as usize,
            18usize,
            0,
            0,
        ];
        // SAFETY: Uses architecture syscall ABI; startup_args lifetime covers the call.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_SPAWN_PROCESS_NR, args) };
        decode_spawn_return(ret)
    }

    /// VFS-CORRECT1B (privileged NR 23/29 extension, ABI v13) — [`spawn_process_with_startup_caps`] that also provisions an
    /// ADMIN endpoint for the child: the child receives its RECEIVE capability in startup slot 17
    /// ([`crate::runtime::STARTUP_SLOT_SERVICE_ADMIN_RECV_EP`]); the spawner keeps the SEND
    /// capability, whose ID is the fourth value returned. The kernel writes that ID to `out` (8
    /// bytes, aligned) before it commits the spawn, so a failed write fails the spawn with
    /// nothing left behind.
    ///
    /// Returns `(child_tid, caller_cap, spawner_cap, spawner_admin_send_cap)`.
    #[inline]
    pub unsafe fn spawn_process_with_startup_caps_and_admin(
        image_id: u64,
        parent_pid: u64,
        startup_args: &[u64; 18],
    ) -> core::result::Result<(u64, u64, u64, u64), SyscallError> {
        let mut out: u64 = 0;
        let args = [
            image_id as usize,
            parent_pid as usize,
            startup_args.as_ptr() as usize,
            18usize,
            (&mut out as *mut u64) as usize,
            0,
        ];
        // SAFETY: Uses architecture syscall ABI; `startup_args` and `out` outlive the call.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_SPAWN_PROCESS_NR, args) };
        let (tid, caller, spawner) = decode_spawn_return(ret)?;
        // SAFETY: the kernel wrote `out` (or the call failed above).
        let admin = unsafe { core::ptr::read_volatile(&out) };
        Ok((tid, caller, spawner, admin))
    }

    /// VFS-CORRECT1B (privileged NR 23/29 extension, ABI v13) — the result of a capability-provisioning spawn (NR 23 with
    /// startup capabilities, NR 29): `(child_tid, caller_cap, spawner_cap)`, every capability ID
    /// full width.
    ///
    /// The kernel returns `ret0` = the spawner's own copy of the child's service SEND capability
    /// (`spawner_cap`), `ret1` = the child's TID, and `ret2` = the requester's copy (`caller_cap`):
    /// the copy delegated into `parent_pid`'s CNode when `parent_pid != 0` and the delegation
    /// succeeded, otherwise the spawner's own copy again. Either capability is 0 when the child
    /// has no service endpoint. Before VFS-CORRECT1B `ret2` packed two 32-bit IDs, which cannot hold a
    /// capability whose generation exceeds 65,535.
    ///
    /// A failed spawn has no TID: on x86_64 the error is in its own lane; on AArch64 and RISC-V
    /// the kernel writes the error code to `ret0` and zero to `ret1` and `ret2`, so `ret1 == 0`
    /// is the failure test there (a TID is never 0).
    #[inline]
    fn decode_spawn_return(
        ret: crate::arch::SyscallReturn,
    ) -> core::result::Result<(u64, u64, u64), SyscallError> {
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret1 == 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        #[cfg(not(any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64"
        )))]
        if ret.ret1 == 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok((ret.ret1 as u64, ret.ret2 as u64, ret.ret0 as u64))
    }

    /// VFS-SESSION1 (VS1-K1) — the runtime half of the kernel's undelivered-wake contract.
    #[cfg(test)]
    mod vs1_k1_recv_again_tests {
        use super::*;

        #[test]
        fn only_the_undelivered_answer_receives_again() {
            assert!(recv_again_after(SyscallError::WouldBlock));
            for other in [
                SyscallError::TimedOut,
                SyscallError::WrongObject,
                SyscallError::InvalidCapability,
                SyscallError::MissingRight,
            ] {
                assert!(
                    !recv_again_after(other),
                    "{other:?} is returned to the caller"
                );
            }
        }

        /// From source: the blocking receive loops on the undelivered answer and never hands its
        /// caller `Ok(None)` (which a reply waiter reads as "no reply" and abandons its call).
        #[test]
        fn the_blocking_receive_receives_again_and_never_answers_none() {
            let src = include_str!("lib.rs");
            let body = src
                .split("pub unsafe fn ipc_recv_v2(\n")
                .nth(1)
                .expect("ipc_recv_v2");
            let body = &body[..body.find("\n    }\n").expect("its end")];
            assert!(body.contains("loop {"));
            assert!(body.contains("Some(err) if recv_again_after(err) =>"));
            assert!(!body.contains("Ok(None)"));
        }
    }

    /// VFS-CORRECT1B — capability identities above `u32::MAX` survive every user-runtime decode.
    #[cfg(test)]
    mod vc1b_width_tests {
        use super::*;

        /// Generation 0x1_0001, slot 17: the shape `cap-gen-witness` issues live.
        const WIDE: u64 = (0x1_0001u64 << 16) | 17;

        fn meta(cap_id: u64, flags: usize) -> IpcRecvMetaV2 {
            IpcRecvMetaV2 {
                status: 0,
                opcode: 7,
                flags: 0,
                payload_len: 3,
                cap_id,
                recv_meta_flags: flags as u64,
                sender_tid: 42,
            }
        }

        #[test]
        fn vc1b_a_transferred_cap_above_u32_is_kept_whole() {
            assert!(WIDE > u64::from(u32::MAX));
            let r = decode_recv_meta_v2(&meta(WIDE, SYSCALL_RECV_META_TRANSFERRED_CAP), b"abc")
                .expect("decodes");
            assert_eq!(r.transferred_cap, Some(WIDE));
            assert_eq!(r.reply_cap, None);
            assert_eq!(r.message.transferred_cap().map(|c| c.0), Some(WIDE));
            assert_eq!(
                r.message.flags & Message::FLAG_CAP_TRANSFER,
                Message::FLAG_CAP_TRANSFER
            );
            assert_ne!(
                r.transferred_cap,
                Some(WIDE & 0xFFFF_FFFF),
                "not the truncated identity"
            );
        }

        #[test]
        fn vc1b_a_reply_cap_above_u32_is_kept_whole_and_is_not_a_transfer() {
            let r = decode_recv_meta_v2(&meta(WIDE, SYSCALL_RECV_META_REPLY_CAP), b"abc")
                .expect("decodes");
            assert_eq!(r.reply_cap, Some(WIDE));
            assert_eq!(r.transferred_cap, None);
            assert_eq!(r.message.flags & Message::FLAG_CAP_TRANSFER, 0);
        }

        #[test]
        fn vc1b_the_no_cap_sentinel_is_neither() {
            let both = SYSCALL_RECV_META_REPLY_CAP | SYSCALL_RECV_META_TRANSFERRED_CAP;
            let r =
                decode_recv_meta_v2(&meta(SYSCALL_NO_TRANSFER_CAP, both), b"abc").expect("decodes");
            assert_eq!((r.reply_cap, r.transferred_cap), (None, None));
            let r = decode_recv_meta_v2(&meta(WIDE, 0), b"abc").expect("decodes");
            assert_eq!(
                (r.reply_cap, r.transferred_cap),
                (None, None),
                "no flag, no cap"
            );
        }

        #[test]
        fn vc1b_an_oversized_payload_length_is_refused() {
            let mut m = meta(WIDE, 0);
            m.payload_len = 4;
            assert!(decode_recv_meta_v2(&m, b"abc").is_err());
        }

        #[cfg(target_arch = "x86_64")]
        #[test]
        fn vc1b_spawn_return_lanes_are_unpacked_full_width() {
            let ret = crate::arch::SyscallReturn {
                ret0: (WIDE + 1) as usize,
                ret1: 10_003,
                ret2: (WIDE + 2) as usize,
                ret3: 0,
                ret4: 0,
                ret5: 0,
                error: 0,
            };
            assert_eq!(
                decode_spawn_return(ret).unwrap(),
                (10_003, WIDE + 2, WIDE + 1)
            );
        }
    }

    /// Spawn a new process from an ELF image already loaded into a userspace buffer.
    ///
    /// The kernel copies the ELF bytes from the caller's address space into an
    /// internal staging buffer before parsing and loading them, so the caller's
    /// buffer may be reused immediately after this call returns.
    ///
    /// Returns `(child_tid, caller_cap, spawner_cap)` on success.
    #[inline]
    #[inline]
    pub unsafe fn ipc_reply(
        reply_cap: u64,
        msg: &Message,
    ) -> core::result::Result<(), SyscallError> {
        let transfer_cap = msg
            .transferred_cap()
            .map(|cap| cap.0 as usize)
            .unwrap_or(SYSCALL_NO_TRANSFER_CAP as usize);
        let args = [
            reply_cap as usize,
            msg.payload.as_ptr() as usize,
            msg.len as usize,
            0,
            0,
            transfer_cap,
        ];
        // SAFETY: Uses architecture syscall ABI to enter kernel.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_IPC_REPLY_NR, args) };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret0 != 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok(())
    }

    /// VFS-SESSION1 — [`ipc_reply`], retried while the kernel answers `WouldBlock`; the policy is
    /// [`settle_reply`] over the real kernel ([`SyscallReplyPort`]).
    ///
    /// NR 7 answers `WouldBlock` ("not now, retry") when the caller has not yet blocked on its
    /// reply endpoint — it sent its NR 6 and is about to receive — and the direct reply could not
    /// be queued for it. A server that drops that error loses the reply, and the caller waits
    /// forever. Every other error is returned at once. The single-attempt [`ipc_reply`] is kept
    /// for the kernel-semantics oracles that must make exactly the attempts they count.
    ///
    /// # Safety
    /// As [`ipc_reply`].
    pub unsafe fn ipc_reply_settled(
        reply_cap: u64,
        msg: &Message,
    ) -> core::result::Result<(), SyscallError> {
        settle_reply(&mut SyscallReplyPort, reply_cap, msg, REPLY_SETTLE_ATTEMPTS)
    }

    /// VFS-RING1 recovery — what [`settle_reply`] needs from the kernel. [`SyscallReplyPort`] is
    /// the real one; hosted tests drive the same policy with a scripted port.
    pub trait ReplyPort {
        /// One NR 7 attempt through `reply_cap` with `msg`.
        fn reply(
            &mut self,
            reply_cap: u64,
            msg: &Message,
        ) -> core::result::Result<(), SyscallError>;
        /// Whether the caller behind `reply_cap` is still waiting for it: NR 21 op 0 answers only
        /// while the reply record is available and its caller's incarnation is live.
        fn caller_live(&mut self, reply_cap: u64) -> bool;
        /// Let the caller run, so it can finish blocking (`yield_now`).
        fn pause(&mut self);
    }

    /// [`ReplyPort`] over the kernel: NR 7, NR 21 op 0 and NR 3 (yield).
    #[derive(Debug, Default, Clone, Copy)]
    pub struct SyscallReplyPort;

    impl ReplyPort for SyscallReplyPort {
        fn reply(
            &mut self,
            reply_cap: u64,
            msg: &Message,
        ) -> core::result::Result<(), SyscallError> {
            // SAFETY: the caller of `ipc_reply_settled` upholds `ipc_reply`'s contract.
            unsafe { ipc_reply(reply_cap, msg) }
        }
        fn caller_live(&mut self, reply_cap: u64) -> bool {
            ipc_caller_session(reply_cap).is_ok()
        }
        fn pause(&mut self) {
            let _ = yield_now();
        }
    }

    /// VFS-RING1 recovery — settle one reply: deliver it, or obtain a permanent answer.
    ///
    /// Only `WouldBlock` is retried. Every NR 7 path that answers it commits nothing (no claim,
    /// copy, enqueue or wake: the caller has not finished blocking), so the retry resends the same
    /// capability and the same message. The request itself is never re-executed: this runs after
    /// it. Any other answer is final and returned at once; a refusal whose caller is gone frees the
    /// dead reply capability in the kernel (VFS-SESSION1 F16), which is the existing contract.
    ///
    /// After `attempts_per_round` consecutive `WouldBlock` answers the caller is asked about:
    /// * still live — the reply is held (same capability, same message) and retried in a further
    ///   round, never dropped; `USER_RT_REPLY_HELD` reports the first held round and each round
    ///   whose count is a power of two;
    /// * gone — one last attempt takes the kernel's permanent answer, which is returned.
    ///
    /// `USER_RT_REPLY_SETTLED attempts=… ok=… err=…` is logged as before: when more than one
    /// attempt was made, or the answer is an error.
    pub fn settle_reply<P: ReplyPort>(
        port: &mut P,
        reply_cap: u64,
        msg: &Message,
        attempts_per_round: u32,
    ) -> core::result::Result<(), SyscallError> {
        let round = attempts_per_round.max(1);
        let mut attempts = 0u32;
        let mut in_round = 0u32;
        let mut held_rounds = 0u32;
        let answer = loop {
            let r = port.reply(reply_cap, msg);
            attempts = attempts.saturating_add(1);
            in_round += 1;
            match r {
                Err(SyscallError::WouldBlock) => {
                    REPLY_SETTLE_RETRIES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                    if in_round < round {
                        port.pause();
                        continue;
                    }
                    if port.caller_live(reply_cap) {
                        held_rounds = held_rounds.saturating_add(1);
                        REPLY_SETTLE_HELD_ROUNDS
                            .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                        if held_rounds.is_power_of_two() {
                            crate::user_log!(
                                "USER_RT_REPLY_HELD reply_cap={} attempts={} rounds={}",
                                reply_cap,
                                attempts,
                                held_rounds
                            );
                        }
                        in_round = 0;
                        port.pause();
                        continue;
                    }
                    let last = port.reply(reply_cap, msg);
                    attempts = attempts.saturating_add(1);
                    break last;
                }
                other => break other,
            }
        };
        if attempts > 1 || answer.is_err() {
            crate::user_log!(
                "USER_RT_REPLY_SETTLED attempts={} ok={} err={:?}",
                attempts,
                answer.is_ok() as u8,
                answer.err()
            );
        }
        answer
    }

    /// The `WouldBlock` answers [`ipc_reply_settled`] takes before it asks whether the caller is
    /// still live (one round of [`settle_reply`]).
    pub const REPLY_SETTLE_ATTEMPTS: u32 = 4096;
    /// How many `WouldBlock` answers [`settle_reply`] retried, process-wide.
    pub static REPLY_SETTLE_RETRIES: core::sync::atomic::AtomicU64 =
        core::sync::atomic::AtomicU64::new(0);
    /// How many rounds [`settle_reply`] held a reply for a live caller, process-wide.
    pub static REPLY_SETTLE_HELD_ROUNDS: core::sync::atomic::AtomicU64 =
        core::sync::atomic::AtomicU64::new(0);

    /// Read up to 4096 bytes from a named file in the boot initramfs CPIO at
    /// the given byte offset into `dst`.
    ///
    // Stage 197A removed the NR 27 `initramfs_read_chunk` / `initramfs_write_to_pm_buf`
    // byte-copy wrappers along with the kernel syscall. Late-service ELF loading is now
    // exclusively the MemoryObject zero-copy grant path (`create_initramfs_file_slice_mo`
    // NR 28 + `spawn_from_memory_object` NR 29).

    /// Phase 3A: Create a read-only MemoryObject backed by a named CPIO file slice.
    ///
    /// Only callable by SystemServer tasks (initramfs_srv).
    ///
    /// Returns `(cap_id, file_len)` on success where `cap_id` is the new MemoryObject
    /// capability and `file_len` is the exact file data length.
    ///
    /// # Safety
    /// `name` must be a valid byte slice in the caller's address space.
    #[inline]
    pub unsafe fn create_initramfs_file_slice_mo(
        name: &[u8],
        flags: u64,
    ) -> core::result::Result<(u64, u64), SyscallError> {
        let args = [
            name.as_ptr() as usize, // arg0 = name_ptr
            name.len(),             // arg1 = name_len
            flags as usize,         // arg2 = flags (reserved, must be 0)
            0,
            0,
            0,
        ];
        // SAFETY: Uses architecture syscall ABI; name lifetime covers the call.
        let ret =
            unsafe { crate::arch::raw_syscall(SYSCALL_CREATE_INITRAMFS_FILE_SLICE_MO_NR, args) };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret0 != 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        // ret1 = the MemoryObject capability (full width), ret2 = file_len (usize)
        Ok((ret.ret1 as u64, ret.ret2 as u64))
    }

    /// Phase 3A: Spawn a process from an InitramfsFileSlice MemoryObject capability.
    ///
    /// Only callable by PM (TID=3).
    ///
    /// Returns `(child_tid, caller_cap, spawner_cap)` on success.
    ///
    /// # Safety
    /// `startup_args` must be a valid array in the caller's address space.
    #[inline]
    pub unsafe fn spawn_from_memory_object(
        image_id: u64,
        mo_cap: u64,
        parent_pid: u64,
        startup_args: &[u64; 18],
    ) -> core::result::Result<(u64, u64, u64), SyscallError> {
        let args = [
            image_id as usize,              // arg0 = image_id
            mo_cap as usize,                // arg1 = mo_cap
            parent_pid as usize,            // arg2 = parent_pid
            startup_args.as_ptr() as usize, // arg3 = startup_args_ptr
            startup_args.len(),             // arg4 = startup_args_count
            0,
        ];
        // SAFETY: Uses architecture syscall ABI; startup_args lifetime covers the call.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_SPAWN_FROM_MEMORY_OBJECT_NR, args) };
        decode_spawn_return(ret)
    }

    /// STORAGE-TRANSPORT1 — [`spawn_from_memory_object`] that also provisions the child's admin
    /// endpoint (NR 29 `arg5`, as VFS-CORRECT1B's NR 23 `arg4`): the child receives the RECEIVE end
    /// in startup slot 17, the caller the SEND end. Returns `(tid, caller_cap, spawner_cap,
    /// admin_send_cap)`.
    ///
    /// # Safety
    /// As [`spawn_from_memory_object`].
    pub unsafe fn spawn_from_memory_object_with_admin(
        image_id: u64,
        mo_cap: u64,
        parent_pid: u64,
        startup_args: &[u64; 18],
    ) -> core::result::Result<(u64, u64, u64, u64), SyscallError> {
        let mut out: u64 = 0;
        let args = [
            image_id as usize,
            mo_cap as usize,
            parent_pid as usize,
            startup_args.as_ptr() as usize,
            startup_args.len(),
            (&mut out as *mut u64) as usize,
        ];
        // SAFETY: Uses architecture syscall ABI; `startup_args` and `out` outlive the call.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_SPAWN_FROM_MEMORY_OBJECT_NR, args) };
        let (tid, caller, spawner) = decode_spawn_return(ret)?;
        // SAFETY: the kernel wrote `out` (or the call failed above).
        let admin = unsafe { core::ptr::read_volatile(&out) };
        Ok((tid, caller, spawner, admin))
    }

    /// Reap a terminal faulted/exited/dead task after PM has successfully spawned
    /// a restart replacement.
    ///
    /// Only callable by PM (TID=3). This is not a generic kill syscall: the
    /// kernel rejects the caller targeting itself and rejects non-terminal
    /// Running/Runnable/Blocked tasks.
    ///
    /// # Safety
    /// The caller must only use this after it has established restart ownership
    /// for `target_tid`; the kernel enforces PM-only authority and terminal state.
    #[inline]
    pub unsafe fn reap_faulted_task(target_tid: u64) -> core::result::Result<(), SyscallError> {
        let ret = unsafe {
            crate::arch::raw_syscall(
                SYSCALL_REAP_FAULTED_TASK_NR,
                [target_tid as usize, 0, 0, 0, 0, 0],
            )
        };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret0 != 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok(())
    }

    /// FUTEX-FOUND1 — which namespace a futex word is keyed in (NR 9 / NR 10, argument slot 2).
    ///
    /// `Private`: the caller's own address space and the word's VA — for threads of one process.
    /// `Shared`: the backing MemoryObject and the word's offset in it — for processes that map one
    /// object (at any VA). A shared wait on memory no allocator-owned object backs is refused
    /// with `WrongObject`; it is never silently made private.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum FutexScope {
        Private,
        Shared,
    }

    impl FutexScope {
        /// The flag word this scope encodes (`FUTEX_FLAG_SHARED` = bit 0).
        pub const fn flags(self) -> usize {
            match self {
                Self::Private => 0,
                Self::Shared => 1,
            }
        }
    }

    /// Wait while the 32-bit word at `addr` (4-byte aligned) holds `expected` (NR 9).
    ///
    /// The KERNEL reads the word and compares it with `expected`; `Ok(false)` means it already
    /// differed and nothing parked, `Ok(true)` that the caller parked and was woken. Spurious
    /// returns are possible only as wakes of the same key, so callers re-check their condition.
    #[inline]
    pub fn futex_wait(
        addr: *const u32,
        expected: u32,
        scope: FutexScope,
    ) -> core::result::Result<bool, SyscallError> {
        // SAFETY: Uses architecture syscall ABI to enter kernel. The kernel validates
        // that `addr` names a readable current-user futex word before blocking.
        let ret = unsafe {
            crate::arch::raw_syscall(
                SYSCALL_FUTEX_WAIT_NR,
                [addr as usize, expected as usize, scope.flags(), 0, 0, 0],
            )
        };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret0 > 1 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok(ret.ret0 != 0)
    }

    /// FUTEX-ABS-BITSET1 (ABI v13) — NR 9 flag (bit 1): the wait is timed, and argument slot 3 is
    /// its ABSOLUTE deadline on `CLOCK_MONOTONIC`, in nanoseconds (the domain [`clock_gettime`]
    /// reports). Must match `kernel::boot::futex::FUTEX_FLAG_TIMED`.
    pub const FUTEX_FLAG_TIMED: usize = 1 << 1;
    /// FUTEX-ABS-BITSET1 (ABI v13) — NR 9 and NR 10 flag (bit 2): argument slot 4 is the wait's or
    /// the wake's `u32` mask, which must be nonzero. Must match `FUTEX_FLAG_BITSET`.
    pub const FUTEX_FLAG_BITSET: usize = 1 << 2;
    /// FUTEX-ABS-BITSET1 — the mask an unmasked wait or wake carries: it matches every mask.
    pub const FUTEX_BITSET_MATCH_ANY: u32 = u32::MAX;

    /// FUTEX-TIME1 — what a timed (or masked) wait returned.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum FutexTimedWait {
        /// The word did not hold `expected`: nothing parked (even if the deadline had passed).
        ValueChanged,
        /// A wake (`futex_wake`, `futex_wake_bitset` with a matching mask, the wake portion of
        /// `futex_cmp_requeue`) took this wait.
        Woken,
        /// The deadline took this wait: `CLOCK_MONOTONIC` had reached it and no wake won.
        TimedOut,
    }

    /// FUTEX-ABS-BITSET1 — THE wait primitive (NR 9 with its full v13 meaning): wait while the
    /// word at `addr` holds `expected`, until a wake whose mask shares a bit with `mask` takes it,
    /// or until `CLOCK_MONOTONIC` reaches `deadline_ns` (`None`: no deadline).
    ///
    /// The deadline is an INSTANT, not a duration: the kernel compares it with the clock directly,
    /// never converts it, and a requeue keeps it. So a caller that retries (after a spurious wake,
    /// or to re-check its condition) passes the SAME instant again and the total wait never grows.
    /// The kernel reads the word and compares it first, so a word that already differs is
    /// `ValueChanged` whatever the deadline; a matching word whose deadline has been reached is
    /// `TimedOut` without parking. Exactly one of a wake and the deadline ends a parked wait, and
    /// `Woken` is never reported for a wait the deadline ended. `mask` must be nonzero
    /// (`InvalidArgs` otherwise); [`FUTEX_BITSET_MATCH_ANY`] is an ordinary wait. Errors include
    /// `Unavailable` (a timed wait and no monotonic clock: nothing parked).
    #[inline]
    pub fn futex_wait_until(
        addr: *const u32,
        expected: u32,
        scope: FutexScope,
        deadline_ns: Option<u64>,
        mask: u32,
    ) -> core::result::Result<FutexTimedWait, SyscallError> {
        let mut flags = scope.flags();
        if deadline_ns.is_some() {
            flags |= FUTEX_FLAG_TIMED;
        }
        if mask != FUTEX_BITSET_MATCH_ANY {
            flags |= FUTEX_FLAG_BITSET;
        }
        // SAFETY: Uses architecture syscall ABI to enter kernel. The kernel validates that `addr`
        // names a readable current-user futex word before blocking.
        let ret = unsafe {
            crate::arch::raw_syscall(
                SYSCALL_FUTEX_WAIT_NR,
                [
                    addr as usize,
                    expected as usize,
                    flags,
                    deadline_ns.unwrap_or(0) as usize,
                    mask as usize,
                    0,
                ],
            )
        };
        #[cfg(target_arch = "x86_64")]
        let err = (ret.error != 0).then_some(ret.error);
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        let err = (ret.ret0 > 1).then_some(ret.ret0);
        match err.map(decode_syscall_error) {
            Some(SyscallError::TimedOut) => Ok(FutexTimedWait::TimedOut),
            Some(other) => Err(other),
            None if ret.ret0 != 0 => Ok(FutexTimedWait::Woken),
            None => Ok(FutexTimedWait::ValueChanged),
        }
    }

    /// FUTEX-ABS-BITSET1 — the `CLOCK_MONOTONIC` instant `timeout` from now, read ONCE: the
    /// deadline a relative wait (and every retry of it) passes to [`futex_wait_until`]. Saturates
    /// at `u64::MAX` (an instant no clock reaches).
    #[inline]
    pub fn monotonic_deadline_after(
        timeout: core::time::Duration,
    ) -> core::result::Result<u64, SyscallError> {
        let now = clock_gettime(CLOCK_MONOTONIC)?
            .as_ns()
            .ok_or(SyscallError::Unavailable)?;
        let ns = u64::try_from(timeout.as_nanos()).unwrap_or(u64::MAX);
        Ok(now.saturating_add(ns))
    }

    /// FUTEX-TIME1 / FUTEX-ABS-BITSET1 — a convenience: [`futex_wait`] for at most `timeout`. It
    /// reads `CLOCK_MONOTONIC` once ([`monotonic_deadline_after`]) and makes ONE absolute-deadline
    /// wait ([`futex_wait_until`]); it never retries. A caller that loops must compute the
    /// deadline once and call [`futex_wait_until`] with it, or its wait would be extended on every
    /// retry. The deadline is a LOWER bound on the wait: it ends at the first timeout-collector
    /// pass after it (each CPU's next timer tick at the latest when nothing else runs), plus
    /// scheduling latency.
    #[inline]
    pub fn futex_wait_timeout(
        addr: *const u32,
        expected: u32,
        scope: FutexScope,
        timeout: core::time::Duration,
    ) -> core::result::Result<FutexTimedWait, SyscallError> {
        let deadline = monotonic_deadline_after(timeout)?;
        futex_wait_until(
            addr,
            expected,
            scope,
            Some(deadline),
            FUTEX_BITSET_MATCH_ANY,
        )
    }

    /// FUTEX-ABS-BITSET1 — NR 10 with a mask: wake up to `count` waiters of the word at `addr`
    /// whose mask shares a bit with `mask`, oldest first among them. A non-matching waiter stays
    /// parked in place and does not count. Returns the number woken; as for [`futex_wake`], a
    /// result below `count` (even `0`) may mean the oldest matching waiter's run queue is full,
    /// not that no matching waiter is left. `mask` must be nonzero (`InvalidArgs`).
    #[inline]
    pub fn futex_wake_bitset(
        addr: *const u32,
        count: u32,
        scope: FutexScope,
        mask: u32,
    ) -> core::result::Result<u32, SyscallError> {
        if mask == 0 {
            return Err(SyscallError::InvalidArgs);
        }
        // SAFETY: Uses architecture syscall ABI. The kernel validates that `addr` names a
        // readable current-user futex word before claiming waiters.
        let ret = unsafe {
            crate::arch::raw_syscall(
                SYSCALL_FUTEX_WAKE_NR,
                [
                    addr as usize,
                    count as usize,
                    scope.flags() | FUTEX_FLAG_BITSET,
                    0,
                    mask as usize,
                    0,
                ],
            )
        };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        // AArch64/RISC-V: as for `futex_wake`, the count is in ret0 and NR 10 has no separate
        // error lane there; the one refusal a caller can cause by its arguments alone (a zero
        // mask) is answered above, before the trap.
        Ok(ret.ret0 as u32)
    }

    /// Wake up to `count` waiters of the futex word at `addr` in `scope`, oldest first (NR 10).
    /// Returns the number actually woken. The count is in `ret0` on every architecture.
    #[inline]
    pub fn futex_wake(
        addr: *const u32,
        count: u32,
        scope: FutexScope,
    ) -> core::result::Result<u32, SyscallError> {
        // SAFETY: Uses architecture syscall ABI. The kernel validates that `addr` names a
        // readable current-user futex word before claiming waiters.
        let ret = unsafe {
            crate::arch::raw_syscall(
                SYSCALL_FUTEX_WAKE_NR,
                [addr as usize, count as usize, scope.flags(), 0, 0, 0],
            )
        };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        // AArch64/RISC-V: the split/global return puts the wake COUNT in ret0 (a small
        // count, always well below any error-code range), and no separate error lane.
        Ok(ret.ret0 as u32)
    }

    /// FUTEX-REQUEUE1 — what a successful compare-and-requeue did (NR 17).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct FutexRequeueOutcome {
        /// Waiters of the source word woken (each placed exactly once).
        pub woken: u32,
        /// Waiters moved, still blocked, from the source word to the target word.
        pub requeued: u32,
        /// The wake portion stopped at a waiter it could not place (its run queue full). That
        /// waiter, and any later one the wake would have reached, is still parked on the SOURCE
        /// word: issue the call again (for instance with `wake = 0`) to move it.
        pub capacity_limited: bool,
    }

    /// Atomically, while the 32-bit word at `source` still holds `expected`: wake up to `wake`
    /// of its waiters, oldest first, then move up to `requeue` further waiters, in their order,
    /// to the word at `target`, where they wait exactly as if they had called `futex_wait` on it
    /// (behind its existing waiters). A moved waiter is not made runnable.
    ///
    /// `Err(WouldBlock)`: the source word no longer held `expected`; nothing was woken or moved.
    /// `Err(InvalidArgs)`: a misaligned address, or `target` names the same futex as `source`.
    /// A waiter that was still registering when it was moved may return from its own
    /// `futex_wait` without being woken; as always, callers re-check their condition.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn futex_cmp_requeue(
        source: *const u32,
        source_scope: FutexScope,
        target: *const u32,
        target_scope: FutexScope,
        expected: u32,
        wake: u32,
        requeue: u32,
    ) -> core::result::Result<FutexRequeueOutcome, SyscallError> {
        let mut flags = 0;
        if source_scope == FutexScope::Shared {
            flags |= FUTEX_REQUEUE_SOURCE_SHARED;
        }
        if target_scope == FutexScope::Shared {
            flags |= FUTEX_REQUEUE_TARGET_SHARED;
        }
        // SAFETY: Uses architecture syscall ABI. The kernel validates both futex words.
        let ret = unsafe {
            crate::arch::raw_syscall(
                SYSCALL_FUTEX_CMP_REQUEUE_NR,
                [
                    source as usize,
                    target as usize,
                    expected as usize,
                    wake as usize,
                    requeue as usize,
                    flags,
                ],
            )
        };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        if ret.ret2 & FUTEX_REQUEUE_STATUS_DONE == 0 {
            // AArch64 / RISC-V: an error is the code in `ret0` with `ret2` zero.
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok(FutexRequeueOutcome {
            woken: ret.ret0 as u32,
            requeued: ret.ret1 as u32,
            capacity_limited: ret.ret2 & FUTEX_REQUEUE_STATUS_CAPACITY_LIMITED != 0,
        })
    }

    /// VFS-LIFETIME1 (ABI v15) — what NR 22 released.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct CapRelinquishOutcome {
        /// Delegated children of the slot whose link now names the slot's own parent (or none).
        pub reparented: u32,
        /// The MemoryObject left the kernel registry with this release.
        pub reclaimed: bool,
    }

    /// VFS-LIFETIME1 (ABI v15) — release ONE MemoryObject capability slot this process holds
    /// (NR 22), keeping every other holder: the slot's delegated children survive, re-parented to
    /// its own delegation parent. Not a revoke (NR 4 is). `InvalidCapability` means the slot is
    /// already gone (a stale generation can never name a newer capability), which callers treat
    /// as released; `WouldBlock` means a queued transfer still derives from it — retry later;
    /// `WrongObject` means it is not a releasable MemoryObject slot.
    pub fn cap_relinquish(cap: u64) -> core::result::Result<CapRelinquishOutcome, SyscallError> {
        // SAFETY: Uses architecture syscall ABI; no user memory is passed.
        let ret = unsafe {
            crate::arch::raw_syscall(SYSCALL_CAP_RELINQUISH_NR, [cap as usize, 0, 0, 0, 0, 0])
        };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        if ret.ret2 != CAP_RELINQUISH_STATUS_DONE {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok(CapRelinquishOutcome {
            reparented: ret.ret0 as u32,
            reclaimed: ret.ret1 != 0,
        })
    }

    /// VFS-CORRECT1C (ABI v14) — the authenticated identity of the process behind `reply_cap`, a
    /// reply capability this task received with a request (NR 21 op 0). Returns
    /// `(thread_group_id, process_incarnation, caller_tid)`. The pair `(thread_group_id,
    /// process_incarnation)` is shared by every thread of the calling process and is never
    /// reused; the TID alone is neither.
    pub fn ipc_caller_session(
        reply_cap: u64,
    ) -> core::result::Result<(u64, u64, u64), SyscallError> {
        // SAFETY: Uses architecture syscall ABI; no user memory is passed.
        let ret = unsafe {
            crate::arch::raw_syscall(
                SYSCALL_IPC_CALLER_SESSION_NR,
                [0, reply_cap as usize, 0, 0, 0, 0],
            )
        };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        if ret.ret1 == 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok((ret.ret0 as u64, ret.ret1 as u64, ret.ret2 as u64))
    }

    /// VFS-CORRECT1C (ABI v14) — how many threads of the process `(thread_group_id,
    /// process_incarnation)` are still live (NR 21 op 1; `SystemServer` only). 0: it has exited.
    pub fn ipc_session_live_threads(
        thread_group_id: u64,
        process_incarnation: u64,
    ) -> core::result::Result<u64, SyscallError> {
        // SAFETY: Uses architecture syscall ABI; no user memory is passed.
        let ret = unsafe {
            crate::arch::raw_syscall(
                SYSCALL_IPC_CALLER_SESSION_NR,
                [
                    1,
                    thread_group_id as usize,
                    process_incarnation as usize,
                    0,
                    0,
                    0,
                ],
            )
        };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        if ret.ret1 == 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok(ret.ret0 as u64)
    }

    /// STORAGE-TRANSPORT1 — the kernel's scheduler tick, in nanoseconds, on this port: what one
    /// tick of an NR 1 / NR 5 `timeout_ticks` deadline means. The kernel arms such a deadline at
    /// `now_tick + timeout_ticks` and settles it on that tick boundary, so the wait it gives is
    /// anywhere in `((timeout_ticks - 1) * period, timeout_ticks * period]`. Equal to the kernel's
    /// `SCHED_TICK_PERIOD_NS` (`BOOTSTRAP_TIMER_DEADLINE_TICKS * 1e9 / TIMER_COUNTER_HZ`, per
    /// `src/arch/*/platform_layout.rs`); `scripts/check-contract-doc-enforcement.sh` checks it.
    #[cfg(not(any(target_arch = "aarch64", target_arch = "riscv64")))]
    pub const SCHED_TICK_PERIOD_NS: u64 = 800_000_000;
    /// See the x86_64 definition.
    #[cfg(target_arch = "aarch64")]
    pub const SCHED_TICK_PERIOD_NS: u64 = 50_000_000;
    /// See the x86_64 definition.
    #[cfg(target_arch = "riscv64")]
    pub const SCHED_TICK_PERIOD_NS: u64 = 10_000_000;

    /// STORAGE-TRANSPORT1 — the fewest `timeout_ticks` whose deadline cannot expire before `ns`
    /// have passed, wherever in the current tick it is armed: `ceil(ns / period) + 1`.
    #[must_use]
    pub const fn ticks_covering_ns(ns: u64) -> u64 {
        ns.div_ceil(SCHED_TICK_PERIOD_NS) + 1
    }

    /// STORAGE-TRANSPORT1 — the longest a [`ticks_covering_ns`]`(ns)` deadline can wait.
    #[must_use]
    pub const fn tick_window_max_ns(ns: u64) -> u64 {
        ticks_covering_ns(ns) * SCHED_TICK_PERIOD_NS
    }

    /// SCHED-TIME-FOUNDATION1 — read `clock` (`CLOCK_MONOTONIC` or `CLOCK_REALTIME`) with NR 18.
    ///
    /// `CLOCK_MONOTONIC` is nanoseconds since the kernel's clock origin (set on the bootstrap CPU
    /// before userspace), never decreasing, advancing while idle. `CLOCK_REALTIME` is UTC and is
    /// `Err(Unavailable)` until an authorized caller has set it: the kernel never invents an epoch.
    #[inline]
    pub fn clock_gettime(clock: usize) -> core::result::Result<Timespec, SyscallError> {
        let mut ts = Timespec::default();
        // SAFETY: Uses architecture syscall ABI; the kernel validates that `&mut ts` names 16
        // writable bytes of the caller and writes them all or nothing.
        let ret = unsafe {
            crate::arch::raw_syscall(
                SYSCALL_CLOCK_GETTIME_NR,
                [clock, &mut ts as *mut Timespec as usize, 0, 0, 0, 0],
            )
        };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        if ret.ret0 != 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok(ts)
    }

    /// VM-COPYOUT1 witness-only: one NR 18 that writes at `at`, with its raw return lanes
    /// `(ret0, error)`. Unlike [`clock_gettime`] it touches no byte of the destination itself, so
    /// what the kernel finds there is what the caller left.
    ///
    /// # Safety
    /// If `at` names writable memory of this process, those 16 bytes are overwritten.
    #[doc(hidden)]
    pub unsafe fn clock_gettime_raw(clock: usize, at: usize) -> (u64, u64) {
        // SAFETY: Uses architecture syscall ABI; the kernel validates `at`.
        let ret =
            unsafe { crate::arch::raw_syscall(SYSCALL_CLOCK_GETTIME_NR, [clock, at, 0, 0, 0, 0]) };
        (ret.ret0 as u64, ret.error as u64)
    }

    /// SCHED-TIME-FOUNDATION1 — NR 19: initialize `CLOCK_REALTIME` to `utc` (seconds and
    /// nanoseconds since the Unix epoch). Authorized control-plane callers only
    /// (`Err(MissingRight)` otherwise); the caller is the authority for the value.
    #[inline]
    pub fn clock_set_realtime(utc: Timespec) -> core::result::Result<(), SyscallError> {
        // SAFETY: Uses architecture syscall ABI; the kernel reads 16 bytes from `&utc`.
        let ret = unsafe {
            crate::arch::raw_syscall(
                SYSCALL_CLOCK_SET_REALTIME_NR,
                [&utc as *const Timespec as usize, 0, 0, 0, 0, 0],
            )
        };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        if ret.ret0 != 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok(())
    }

    /// SCHED-TIME-FOUNDATION1 — NR 20: block until `CLOCK_MONOTONIC` reaches the deadline `req`
    /// describes on `clock` — a duration by default, an absolute time with [`TIMER_ABSTIME`].
    /// `CLOCK_REALTIME` requires an initialized realtime clock (`Err(Unavailable)` otherwise); an
    /// absolute realtime deadline is converted once, at the call. `Ok(())` means the deadline has
    /// been reached — never earlier. `rem` is the POSIX remaining-time output, written only when
    /// a sleep is interrupted; the kernel has no signals, so nothing interrupts a sleep, `rem` is
    /// never written and there is no `EINTR`.
    #[inline]
    pub fn clock_nanosleep(
        clock: usize,
        flags: usize,
        req: &Timespec,
        rem: Option<&mut Timespec>,
    ) -> core::result::Result<(), SyscallError> {
        let rem = rem.map_or(0, |r| r as *mut Timespec as usize);
        // SAFETY: Uses architecture syscall ABI; the kernel reads 16 bytes from `req` and checks
        // only the alignment of `rem`.
        let ret = unsafe {
            crate::arch::raw_syscall(
                SYSCALL_CLOCK_NANOSLEEP_NR,
                [clock, flags, req as *const Timespec as usize, rem, 0, 0],
            )
        };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        if ret.ret0 != 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok(())
    }

    /// SCHED-TIME-FOUNDATION1 — sleep for the duration `req` (`clock_nanosleep` on
    /// `CLOCK_MONOTONIC`, relative).
    #[inline]
    pub fn nanosleep(
        req: &Timespec,
        rem: Option<&mut Timespec>,
    ) -> core::result::Result<(), SyscallError> {
        clock_nanosleep(CLOCK_MONOTONIC, 0, req, rem)
    }

    /// Spawn a new user thread in the caller's address space (NR 11). `entry` is the
    /// thread entry VA, `stack_top` the top of a caller-owned stack region, `tls_base`
    /// the thread TLS base (0 = none). Returns the new thread's TID.
    ///
    /// # Safety
    /// `entry` must be a valid code VA and `stack_top` the top of a writable stack region
    /// that outlives the thread; the thread never returns (it must loop or block).
    #[inline]
    pub unsafe fn spawn_thread(
        tls_base: usize,
        stack_top: usize,
        entry: usize,
    ) -> core::result::Result<u64, SyscallError> {
        // SAFETY: caller upholds the entry/stack contract; the kernel validates the parent.
        let ret = unsafe {
            crate::arch::raw_syscall(
                SYSCALL_SPAWN_THREAD_NR,
                [tls_base, stack_top, entry, 0, 0, 0],
            )
        };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret0 == 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok(ret.ret0 as u64)
    }

    #[inline]
    pub fn yield_now() -> core::result::Result<(), SyscallError> {
        // SAFETY: Uses architecture syscall ABI to enter kernel.
        let ret = unsafe { crate::arch::raw_syscall(SYSCALL_YIELD_NR, [0; 6]) };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if ret.ret0 != 0 {
            return Err(decode_syscall_error(ret.ret0));
        }
        Ok(())
    }

    /// Resize a process cnode via the control-plane syscall (NR 8).
    ///
    /// This is the userspace stub for the already-frozen `ControlPlaneSetCnodeSlots`
    /// syscall: `arg0 = target_pid`, `arg1 = slot_capacity`. It enters the kernel
    /// through the normal architecture syscall trap, exactly as any other syscall,
    /// so on x86_64 (-smp 1) it flows through `handle_trap_entry_shared` →
    /// `try_split_dispatch_into_frame` (the NR-8 split-dispatch seam).
    #[inline]
    pub fn control_plane_set_cnode_slots(
        target_pid: u64,
        slot_capacity: usize,
    ) -> core::result::Result<usize, SyscallError> {
        // SAFETY: Uses architecture syscall ABI to enter kernel. The kernel
        // validates requester rights and target pid before mutating the cnode.
        let ret = unsafe {
            crate::arch::raw_syscall(
                SYSCALL_CONTROL_PLANE_SET_CNODE_SLOTS_NR,
                [target_pid as usize, slot_capacity, 0, 0, 0, 0],
            )
        };
        #[cfg(target_arch = "x86_64")]
        if ret.error != 0 {
            return Err(decode_syscall_error(ret.error));
        }
        // ret0 == resized slot capacity on success (the kernel writes
        // set_ok(slot_capacity, target_pid, 0)).
        Ok(ret.ret0)
    }
}

/// FUTEX-REQUEUE1 — a minimal futex mutex and condition variable, enough to show the
/// compare-and-requeue broadcast. Not a pthread implementation: no attributes, no robustness, no
/// priority protocol, and (FUTEX-TIME1) only a bounded relative-timeout condition wait — no
/// absolute or clock-selected timeouts, no timed mutex lock.
pub mod futex_sync {
    //! A futex mutex and condition variable, with timed (absolute `CLOCK_MONOTONIC`) forms.
    //!
    //! FUTEX-SYNC-TIME1. Built on ABI v13's NR 9 absolute deadline, NR 10 and NR 17; no other
    //! waiter mechanism. This is not a pthread implementation: no realtime clock, no attributes,
    //! no robustness, no priority protocol, no cancellation.
    //!
    //! # Mutex protocol
    //!
    //! The word is `0` unlocked, `1` locked, `2` ([`CONTENDED`]) locked with possible waiters; the
    //! unlock of a `2` wakes one waiter. Acquisition is an `Acquire` read-modify-write of the
    //! word and the unlock a `Release` swap to `0`, so everything the previous owner wrote before
    //! its unlock happens-before everything the next owner does after its acquisition (whichever
    //! path acquired: the fast compare-exchange, a slow-path swap, or a condition waiter's
    //! reacquisition).
    //!
    //! The slow path (contended, timed or not, and every condition-variable reacquisition) only
    //! ever acquires by `swap(CONTENDED)`: an owner that came through it may have waiters parked
    //! behind it, so its unlock must wake one. It never turns `2` back into `1`.
    //!
    //! **Wake responsibility.** A timed waiter gives up only after a `swap(CONTENDED)` that found
    //! the word held by another owner. That swap leaves the word `2`, so the current owner's
    //! unlock still wakes the next parked waiter. In particular a waiter that received an
    //! unlock's only wake and then finds its deadline passed does not abandon: the word it swaps
    //! is the `0` that unlock left, so it acquires. It can lose the mutex only to a thread that
    //! took it in the meantime, and that owner's unlock (of the `2` the swap wrote) carries the
    //! wake on. No path infers "no waiters" from a wake that returned `0`.
    //!
    //! # Timed results
    //!
    //! * The deadline is an absolute `CLOCK_MONOTONIC` instant in nanoseconds (what NR 18 reads).
    //!   Every retry inside one call passes the SAME instant: a wake, a `ValueChanged` or a
    //!   spurious return never extends it.
    //! * An available mutex is acquired whatever the deadline (even one long passed): the
    //!   deadline bounds only waiting. A waiter whose deadline is observed while the mutex is free
    //!   acquires it ([`LockOutcome::Acquired`]); `TimedOut` means the deadline passed AND the
    //!   mutex was held by another owner at the last attempt.
    //! * A timeout is a lower bound, not a return-time guarantee: it is observed at the kernel's
    //!   collector (each CPU's tick at the latest), and returning also needs a CPU, and for a
    //!   condition variable the mutex.
    //! * The relative helpers (`*_timeout`) read the clock ONCE, before anything else, and
    //!   refuse a deadline that would overflow `u64` (or a duration wider than `u64`
    //!   nanoseconds) with `InvalidArgs`, and a missing clock with `Unavailable`; in both cases
    //!   nothing was attempted and nothing was released.
    //!
    //! # Seam
    //!
    //! Every operation has a `*_with(ops, …)` form taking the futex primitives as a
    //! [`FutexOps`]; the plain form is that same code over [`Syscalls`], the real NR 9 / NR 10 /
    //! NR 17 / NR 18. The seam exists so hosted tests can drive THIS implementation over a
    //! deterministic or emulated backend; it is not a second implementation.
    use crate::syscall::{
        CLOCK_MONOTONIC, FUTEX_BITSET_MATCH_ANY, FutexRequeueOutcome, FutexScope, FutexTimedWait,
        SyscallError, clock_gettime, futex_cmp_requeue, futex_wait_until, futex_wake,
    };
    use core::sync::atomic::{AtomicU32, Ordering};
    use core::time::Duration;

    const UNLOCKED: u32 = 0;
    const LOCKED: u32 = 1;
    /// Locked, and waiters may be parked on the word: the unlock must wake one.
    pub const CONTENDED: u32 = 2;

    /// The futex primitives the synchronization objects are built on.
    pub trait FutexOps {
        /// NR 9: wait while `word` holds `expected`, until a wake or `deadline_ns` (absolute
        /// `CLOCK_MONOTONIC`; `None`: untimed). The kernel compares first.
        fn wait(
            &self,
            word: &AtomicU32,
            expected: u32,
            scope: FutexScope,
            deadline_ns: Option<u64>,
        ) -> Result<FutexTimedWait, SyscallError>;
        /// NR 10: wake up to `count` waiters of `word`.
        fn wake(
            &self,
            word: &AtomicU32,
            count: u32,
            scope: FutexScope,
        ) -> Result<u32, SyscallError>;
        /// NR 17: compare `source` with `expected`, wake `wake`, move up to `requeue` to `target`.
        #[allow(clippy::too_many_arguments)]
        fn cmp_requeue(
            &self,
            source: &AtomicU32,
            source_scope: FutexScope,
            target: &AtomicU32,
            target_scope: FutexScope,
            expected: u32,
            wake: u32,
            requeue: u32,
        ) -> Result<FutexRequeueOutcome, SyscallError>;
        /// NR 18: `CLOCK_MONOTONIC`, in nanoseconds.
        fn monotonic_now(&self) -> Result<u64, SyscallError>;
    }

    /// The production [`FutexOps`]: the real system calls.
    pub struct Syscalls;

    impl FutexOps for Syscalls {
        #[inline]
        fn wait(
            &self,
            word: &AtomicU32,
            expected: u32,
            scope: FutexScope,
            deadline_ns: Option<u64>,
        ) -> Result<FutexTimedWait, SyscallError> {
            futex_wait_until(
                word.as_ptr(),
                expected,
                scope,
                deadline_ns,
                FUTEX_BITSET_MATCH_ANY,
            )
        }
        #[inline]
        fn wake(
            &self,
            word: &AtomicU32,
            count: u32,
            scope: FutexScope,
        ) -> Result<u32, SyscallError> {
            futex_wake(word.as_ptr(), count, scope)
        }
        #[inline]
        fn cmp_requeue(
            &self,
            source: &AtomicU32,
            source_scope: FutexScope,
            target: &AtomicU32,
            target_scope: FutexScope,
            expected: u32,
            wake: u32,
            requeue: u32,
        ) -> Result<FutexRequeueOutcome, SyscallError> {
            futex_cmp_requeue(
                source.as_ptr(),
                source_scope,
                target.as_ptr(),
                target_scope,
                expected,
                wake,
                requeue,
            )
        }
        #[inline]
        fn monotonic_now(&self) -> Result<u64, SyscallError> {
            clock_gettime(CLOCK_MONOTONIC)?
                .as_ns()
                .ok_or(SyscallError::Unavailable)
        }
    }

    /// The absolute deadline `timeout` from now, read once. A duration wider than `u64`
    /// nanoseconds, or a sum that overflows, is `InvalidArgs`; no clock is `Unavailable`.
    pub fn deadline_after<O: FutexOps + ?Sized>(
        ops: &O,
        timeout: Duration,
    ) -> Result<u64, SyscallError> {
        let ns = u64::try_from(timeout.as_nanos()).map_err(|_| SyscallError::InvalidArgs)?;
        ops.monotonic_now()?
            .checked_add(ns)
            .ok_or(SyscallError::InvalidArgs)
    }

    /// The outcome of a timed lock. The caller owns the mutex iff it is `Acquired`.
    #[must_use]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum LockOutcome {
        /// The caller holds the mutex.
        Acquired,
        /// The deadline passed while another owner held the mutex. Not held.
        TimedOut,
        /// A system call or the clock failed (for example `Unavailable`: no monotonic clock).
        /// Not held; nothing of the mutex was changed except that it may be marked contended.
        Failed(SyscallError),
    }

    impl LockOutcome {
        pub fn is_acquired(self) -> bool {
            self == Self::Acquired
        }
    }

    /// The outcome of one condition-variable wait. The caller holds the mutex again in EVERY
    /// case.
    #[must_use]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum WaitOutcome {
        /// A signal or broadcast ended the wait, or it returned spuriously (the sequence had
        /// already moved when the kernel compared it, or an unrelated wake): re-check the
        /// condition.
        Notified,
        /// The deadline ended the wait on the sequence, or on the mutex word it had been
        /// requeued to. The mutex was then reacquired (without a deadline).
        TimedOut,
        /// The wait failed (for example `Unavailable`, or an argument error); the mutex was
        /// reacquired.
        Failed(SyscallError),
    }

    /// The outcome of a predicate wait ([`FutexCondvar::wait_while_until`]). The caller holds
    /// the mutex again in EVERY case.
    #[must_use]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum WaitWhileOutcome {
        /// The condition no longer asked to wait (evaluated under the mutex). This wins over a
        /// timeout observed in the same round.
        Satisfied,
        /// The deadline passed and the condition, evaluated under the reacquired mutex, still
        /// asked to wait.
        TimedOut,
        /// A wait or the clock failed. The condition was not evaluated after the failure.
        Failed(SyscallError),
    }

    /// A three-state futex mutex: `0` unlocked, `1` locked, `2` locked with possible waiters.
    pub struct FutexMutex {
        word: AtomicU32,
        scope: FutexScope,
    }

    impl FutexMutex {
        pub const fn new(scope: FutexScope) -> Self {
            Self {
                word: AtomicU32::new(UNLOCKED),
                scope,
            }
        }

        pub fn word(&self) -> &AtomicU32 {
            &self.word
        }

        /// Lock, waiting as long as it takes.
        pub fn lock(&self) {
            self.lock_with(&Syscalls)
        }

        pub fn lock_with<O: FutexOps + ?Sized>(&self, ops: &O) {
            if self
                .word
                .compare_exchange(UNLOCKED, LOCKED, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return;
            }
            self.lock_contended_with(ops);
        }

        /// The slow path, and the path a woken or requeued condition waiter takes: it marks the
        /// word contended, because other waiters may be parked behind it.
        pub fn lock_contended(&self) {
            self.lock_contended_with(&Syscalls)
        }

        pub fn lock_contended_with<O: FutexOps + ?Sized>(&self, ops: &O) {
            while self.word.swap(CONTENDED, Ordering::Acquire) != UNLOCKED {
                let _ = ops.wait(&self.word, CONTENDED, self.scope, None);
            }
        }

        /// Lock, waiting at most until `deadline_ns` (absolute `CLOCK_MONOTONIC`). See the
        /// module documentation for the boundary rules.
        pub fn lock_until(&self, deadline_ns: u64) -> LockOutcome {
            self.lock_until_with(&Syscalls, deadline_ns)
        }

        pub fn lock_until_with<O: FutexOps + ?Sized>(
            &self,
            ops: &O,
            deadline_ns: u64,
        ) -> LockOutcome {
            if self
                .word
                .compare_exchange(UNLOCKED, LOCKED, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return LockOutcome::Acquired;
            }
            let mut waited = false;
            loop {
                if self.word.swap(CONTENDED, Ordering::Acquire) == UNLOCKED {
                    return LockOutcome::Acquired;
                }
                // The word is `2` and another owner holds it: its unlock wakes the next waiter,
                // so giving up from here strands nobody. After a return that was not a timeout
                // (a wake, `ValueChanged`, spurious), the same deadline bounds the retry.
                if waited {
                    match ops.monotonic_now() {
                        Ok(now) if now >= deadline_ns => return LockOutcome::TimedOut,
                        Ok(_) => {}
                        Err(e) => return LockOutcome::Failed(e),
                    }
                }
                match ops.wait(&self.word, CONTENDED, self.scope, Some(deadline_ns)) {
                    // The deadline claimed the wait (no wake was consumed). One last attempt:
                    // a mutex free at the boundary is acquired.
                    Ok(FutexTimedWait::TimedOut) => {
                        return if self.word.swap(CONTENDED, Ordering::Acquire) == UNLOCKED {
                            LockOutcome::Acquired
                        } else {
                            LockOutcome::TimedOut
                        };
                    }
                    Ok(_) => waited = true,
                    Err(e) => return LockOutcome::Failed(e),
                }
            }
        }

        /// [`Self::lock_until`] at the instant `timeout` from now, computed once.
        pub fn lock_timeout(&self, timeout: Duration) -> LockOutcome {
            self.lock_timeout_with(&Syscalls, timeout)
        }

        pub fn lock_timeout_with<O: FutexOps + ?Sized>(
            &self,
            ops: &O,
            timeout: Duration,
        ) -> LockOutcome {
            match deadline_after(ops, timeout) {
                Ok(deadline) => self.lock_until_with(ops, deadline),
                Err(e) => LockOutcome::Failed(e),
            }
        }

        /// Unlock; when the word was contended, wake one waiter. Returns how many were woken
        /// (`0` does not mean that nobody is parked).
        pub fn unlock(&self) -> u32 {
            self.unlock_with(&Syscalls)
        }

        pub fn unlock_with<O: FutexOps + ?Sized>(&self, ops: &O) -> u32 {
            if self.word.swap(UNLOCKED, Ordering::Release) == CONTENDED {
                ops.wake(&self.word, 1, self.scope).unwrap_or(0)
            } else {
                0
            }
        }
    }

    /// A condition variable over a sequence word. Waiters park on the sequence; a broadcast
    /// wakes at most one and requeues the rest onto the mutex.
    ///
    /// Every wait: the caller holds the mutex; the sequence is read while holding it; the mutex
    /// is unlocked; the wait compares the sequence with that reading (so a notification between
    /// the reading and the park is seen, as `ValueChanged`); then the mutex is reacquired
    /// through the contended path, WITHOUT a deadline, on every return path, timeout and error
    /// included. A timeout or error result is kept through that reacquisition. Preconditions
    /// (not checked): the caller holds the mutex, and one condition variable is used with one
    /// mutex.
    pub struct FutexCondvar {
        seq: AtomicU32,
        scope: FutexScope,
    }

    /// What a broadcast did, summed over its calls.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct BroadcastReport {
        pub woken: u32,
        pub requeued: u32,
        /// NR 17 calls made (more than one only after a capacity-limited wake).
        pub calls: u32,
        /// The sequence moved under the broadcast (`WouldBlock`), so it fell back to waking
        /// every waiter of the sequence.
        pub fell_back_to_wake_all: bool,
    }

    impl FutexCondvar {
        pub const fn new(scope: FutexScope) -> Self {
            Self {
                seq: AtomicU32::new(0),
                scope,
            }
        }

        pub fn seq(&self) -> &AtomicU32 {
            &self.seq
        }

        /// Wait. The caller holds `mutex`; it holds it again on return. Spurious returns are
        /// possible: re-check the predicate.
        pub fn wait(&self, mutex: &FutexMutex) {
            self.wait_with(&Syscalls, mutex)
        }

        pub fn wait_with<O: FutexOps + ?Sized>(&self, ops: &O, mutex: &FutexMutex) {
            let seen = self.seq.load(Ordering::Relaxed);
            mutex.unlock_with(ops);
            let _ = ops.wait(&self.seq, seen, self.scope, None);
            // Woken from the sequence, or from the mutex after a requeue: other waiters may be
            // parked on the mutex, so take it in the contended state.
            mutex.lock_contended_with(ops);
        }

        /// One wait, until a notification, a spurious return or `deadline_ns` (absolute
        /// `CLOCK_MONOTONIC`). The caller holds `mutex`, and holds it again on EVERY return.
        pub fn wait_until(&self, mutex: &FutexMutex, deadline_ns: u64) -> WaitOutcome {
            self.wait_until_with(&Syscalls, mutex, deadline_ns)
        }

        pub fn wait_until_with<O: FutexOps + ?Sized>(
            &self,
            ops: &O,
            mutex: &FutexMutex,
            deadline_ns: u64,
        ) -> WaitOutcome {
            let seen = self.seq.load(Ordering::Relaxed);
            mutex.unlock_with(ops);
            let result = ops.wait(&self.seq, seen, self.scope, Some(deadline_ns));
            // Mandatory, and NOT bounded by the deadline: the result is kept, and returned with
            // the mutex held. (A waiter requeued onto the mutex that times out there takes this
            // same path; the contended reacquisition keeps the unlock chain behind it.)
            mutex.lock_contended_with(ops);
            match result {
                Ok(FutexTimedWait::TimedOut) => WaitOutcome::TimedOut,
                Ok(_) => WaitOutcome::Notified,
                Err(e) => WaitOutcome::Failed(e),
            }
        }

        /// [`Self::wait_until`] at the instant `timeout` from now. The deadline is computed
        /// before the mutex is released: a failure to compute it returns with the mutex never
        /// released.
        pub fn wait_timeout(&self, mutex: &FutexMutex, timeout: Duration) -> WaitOutcome {
            self.wait_timeout_with(&Syscalls, mutex, timeout)
        }

        pub fn wait_timeout_with<O: FutexOps + ?Sized>(
            &self,
            ops: &O,
            mutex: &FutexMutex,
            timeout: Duration,
        ) -> WaitOutcome {
            match deadline_after(ops, timeout) {
                Ok(deadline) => self.wait_until_with(ops, mutex, deadline),
                Err(e) => WaitOutcome::Failed(e),
            }
        }

        /// Wait while `keep_waiting()` returns `true`, until `deadline_ns`. `keep_waiting` is
        /// evaluated only with `mutex` held: first, and after every reacquisition. A
        /// notification or spurious return is never taken as satisfaction; after one, the
        /// condition is re-checked and then the ORIGINAL deadline, so a stream of sequence
        /// changes cannot carry the wait past it. A condition that no longer asks to wait wins
        /// over a timeout observed in the same round. Returns with `mutex` held in every case.
        pub fn wait_while_until<F: FnMut() -> bool>(
            &self,
            mutex: &FutexMutex,
            deadline_ns: u64,
            keep_waiting: F,
        ) -> WaitWhileOutcome {
            self.wait_while_until_with(&Syscalls, mutex, deadline_ns, keep_waiting)
        }

        pub fn wait_while_until_with<O: FutexOps + ?Sized, F: FnMut() -> bool>(
            &self,
            ops: &O,
            mutex: &FutexMutex,
            deadline_ns: u64,
            mut keep_waiting: F,
        ) -> WaitWhileOutcome {
            if !keep_waiting() {
                return WaitWhileOutcome::Satisfied;
            }
            loop {
                match self.wait_until_with(ops, mutex, deadline_ns) {
                    WaitOutcome::Notified => {
                        if !keep_waiting() {
                            return WaitWhileOutcome::Satisfied;
                        }
                        match ops.monotonic_now() {
                            Ok(now) if now >= deadline_ns => return WaitWhileOutcome::TimedOut,
                            Ok(_) => {}
                            Err(e) => return WaitWhileOutcome::Failed(e),
                        }
                    }
                    WaitOutcome::TimedOut => {
                        return if keep_waiting() {
                            WaitWhileOutcome::TimedOut
                        } else {
                            WaitWhileOutcome::Satisfied
                        };
                    }
                    WaitOutcome::Failed(e) => return WaitWhileOutcome::Failed(e),
                }
            }
        }

        /// [`Self::wait_while_until`] at the instant `timeout` from now, computed ONCE, before
        /// the condition is first evaluated and before anything is released (a failure to compute
        /// it is returned with the mutex never released, even if the condition already holds).
        pub fn wait_while_timeout<F: FnMut() -> bool>(
            &self,
            mutex: &FutexMutex,
            timeout: Duration,
            keep_waiting: F,
        ) -> WaitWhileOutcome {
            self.wait_while_timeout_with(&Syscalls, mutex, timeout, keep_waiting)
        }

        pub fn wait_while_timeout_with<O: FutexOps + ?Sized, F: FnMut() -> bool>(
            &self,
            ops: &O,
            mutex: &FutexMutex,
            timeout: Duration,
            keep_waiting: F,
        ) -> WaitWhileOutcome {
            match deadline_after(ops, timeout) {
                Ok(deadline) => self.wait_while_until_with(ops, mutex, deadline, keep_waiting),
                Err(e) => WaitWhileOutcome::Failed(e),
            }
        }

        pub fn signal(&self) {
            self.signal_with(&Syscalls)
        }

        pub fn signal_with<O: FutexOps + ?Sized>(&self, ops: &O) {
            self.seq.fetch_add(1, Ordering::Release);
            let _ = ops.wake(&self.seq, 1, self.scope);
        }

        /// Broadcast. The caller MUST hold `mutex`. At most one waiter is made runnable; every
        /// other waiter is moved, still blocked, to the mutex word, and each later unlock wakes
        /// the next. The word is set to `CONTENDED` first, so the unlock that follows cannot skip
        /// that wake. A moved timed waiter keeps its deadline on the mutex word; if it expires
        /// there it still reacquires the mutex before returning.
        ///
        /// Why not "re-issue the wake until it returns 0": a wake that returns 0 may have stopped
        /// at a waiter with no run-queue room, which stays parked. NR 17 reports that case
        /// (`capacity_limited`) and, since FUTEX-REQUEUE-ATOMIC1, has already moved that waiter to
        /// the mutex, first, ahead of the others (moving needs no room). The retry with `wake = 0`
        /// is kept for older semantics; it normally moves nothing, and anything it does move parked
        /// after the bump and sees a spurious wake, which a condition variable allows.
        pub fn broadcast(&self, mutex: &FutexMutex) -> BroadcastReport {
            self.broadcast_with(&Syscalls, mutex)
        }

        pub fn broadcast_with<O: FutexOps + ?Sized>(
            &self,
            ops: &O,
            mutex: &FutexMutex,
        ) -> BroadcastReport {
            let seq = self.seq.fetch_add(1, Ordering::Release).wrapping_add(1);
            mutex.word.store(CONTENDED, Ordering::Relaxed);
            let mut report = BroadcastReport::default();
            let mut wake = 1;
            // Bounded: each capacity-limited round is followed by a wake-0 round, which needs no
            // run-queue room and so cannot be capacity-limited.
            for _ in 0..2 {
                report.calls += 1;
                match ops.cmp_requeue(
                    &self.seq,
                    self.scope,
                    &mutex.word,
                    mutex.scope,
                    seq,
                    wake,
                    u32::MAX,
                ) {
                    Ok(out) => {
                        report.woken += out.woken;
                        report.requeued += out.requeued;
                        if !out.capacity_limited {
                            break;
                        }
                        wake = 0;
                    }
                    Err(SyscallError::WouldBlock) => {
                        // A signal moved the sequence: every waiter that parked before it is
                        // still on the sequence. Correct, if not efficient: wake them all.
                        report.fell_back_to_wake_all = true;
                        report.woken += ops.wake(&self.seq, u32::MAX, self.scope).unwrap_or(0);
                        break;
                    }
                    Err(_) => break,
                }
            }
            report
        }
    }
}

pub mod runtime {
    use crate::capability::CapId;
    use crate::syscall::SyscallError;
    use core::sync::atomic::{AtomicU64, Ordering};

    pub const STARTUP_SLOT_TASK_ID: usize = 0;
    pub const STARTUP_SLOT_PROCESS_MANAGER_REQUEST_SEND_CAP: usize = 1;
    pub const STARTUP_SLOT_PROCESS_MANAGER_REPLY_RECV_CAP: usize = 2;
    pub const STARTUP_SLOT_SUPERVISOR_FAULT_RECV_EP: usize = 3;
    pub const STARTUP_SLOT_SUPERVISOR_CONTROL_SEND_EP: usize = 4;
    pub const STARTUP_SLOT_SUPERVISOR_CONTROL_RECV_EP: usize = 5;
    pub const STARTUP_SLOT_INIT_ALERT_SEND_EP: usize = 6;
    pub const STARTUP_SLOT_INIT_ALERT_RECV_EP: usize = 7;
    pub const STARTUP_SLOT_OPTIONAL_INIT_TID: usize = 8;
    pub const STARTUP_SLOT_OPTIONAL_SUPERVISOR_TID: usize = 9;
    pub const STARTUP_SLOT_SUPERVISOR_RESTART_WINDOW_TICKS: usize = 10;
    pub const STARTUP_SLOT_PROCESS_MANAGER_RESTART_CONTROL_SEND_CAP: usize = 11;
    pub const STARTUP_SLOT_PROCESS_MANAGER_SERVICE_RECV_EP: usize = 12;
    pub const STARTUP_SLOT_SERVICE_EXTRA_CAP_0: usize = 13;
    pub const STARTUP_SLOT_SERVICE_EXTRA_CAP_1: usize = 14;
    pub const STARTUP_SLOT_INITRD_PTR: usize = 15;
    pub const STARTUP_SLOT_INITRD_LEN: usize = 16;
    pub const STARTUP_SLOT_PM_REQUEST_RECV_CAP: usize = 17;
    /// VFS-CORRECT1B (privileged NR 23/29 extension, ABI v13): slot 17 of a SPAWNED service — the RECEIVE capability of its
    /// admin endpoint when its spawn provisioned one (NR 23 `arg4` / NR 29 `arg5`), else 0. The
    /// same slot is PM's request receive endpoint only because PM is boot-spawned, not spawned.
    pub const STARTUP_SLOT_SERVICE_ADMIN_RECV_EP: usize = 17;
    const STARTUP_SLOT_COUNT: usize = 18;

    static STARTUP_ARG_SLOTS: [AtomicU64; STARTUP_SLOT_COUNT] = [
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
    ];

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct StartupContext {
        pub task_id: u64,
        /// Optional process-manager request endpoint send capability.
        ///
        /// This remains `None` until the startup ABI wires concrete cap slots.
        pub process_manager_request_send_cap: Option<u64>,
        /// Optional process-manager reply endpoint receive capability.
        ///
        /// This remains `None` until the startup ABI wires concrete cap slots.
        pub process_manager_reply_recv_cap: Option<u64>,
        /// Optional supervisor fault receive endpoint cap.
        pub supervisor_fault_recv_ep: Option<u64>,
        /// Optional supervisor control send endpoint cap.
        pub supervisor_control_send_ep: Option<u64>,
        /// Optional supervisor control receive endpoint cap.
        pub supervisor_control_recv_ep: Option<u64>,
        /// Optional init alert send endpoint cap.
        pub init_alert_send_ep: Option<u64>,
        /// Optional init alert receive endpoint cap.
        pub init_alert_recv_ep: Option<u64>,
        /// Optional init task id conveyed during runtime handoff.
        pub init_tid: Option<u64>,
        /// Optional supervisor task id conveyed during runtime handoff.
        pub supervisor_tid: Option<u64>,
        /// Optional supervisor restart window ticks.
        pub supervisor_restart_window_ticks: Option<u64>,
        /// Optional process-manager restart-control SEND cap.
        pub process_manager_restart_control_send_cap: Option<u64>,
        /// Optional process-manager service receive endpoint cap.
        ///
        /// Passed to process_manager (TID 2) so it knows which endpoint to recv on.
        pub process_manager_service_recv_ep: Option<u64>,
        /// Optional extra service send cap 0 (slot 13).
        pub service_extra_cap_0: Option<u64>,
        /// Optional extra service send cap 1 (slot 14).
        pub service_extra_cap_1: Option<u64>,
        /// Boot initramfs pointer mapped read-only into this process's address space (slot 15).
        /// Zero/None if kernel did not provide an initrd mapping.
        pub initrd_ptr: Option<u64>,
        /// Boot initramfs length in bytes (slot 16).
        /// Zero/None if kernel did not provide an initrd mapping.
        pub initrd_len: Option<u64>,
        /// Optional process-manager inbound request receive cap (slot 17).
        ///
        /// Passed to the PM server (TID 3) so it knows which endpoint to block on.
        pub pm_request_recv_cap: Option<u64>,
        /// VFS-CORRECT1B: slot 17 read as a spawned service's admin endpoint (the same slot as
        /// `pm_request_recv_cap`; which name applies depends on whether the task was spawned).
        pub service_admin_recv_ep: Option<u64>,
    }

    impl StartupContext {
        #[inline]
        pub const fn process_manager_caps(self) -> Option<(u64, u64)> {
            match (
                self.process_manager_request_send_cap,
                self.process_manager_reply_recv_cap,
            ) {
                (Some(request_send), Some(reply_recv)) => Some((request_send, reply_recv)),
                _ => None,
            }
        }
    }

    #[inline]
    /// A startup capability slot: 0 is "no capability"; any other value is the capability ID,
    /// full width (VFS-CORRECT1B: a generation above 65,535 puts it above `u32::MAX`, which this
    /// used to discard).
    const fn cap_from_slot(raw: u64) -> Option<u64> {
        if raw == 0 { None } else { Some(raw) }
    }

    #[inline]
    const fn optional_tid_from_slot(raw: u64) -> Option<u64> {
        if raw == 0 { None } else { Some(raw) }
    }

    /// Install raw startup ABI slot values captured by runtime entry code.
    ///
    /// Slot mapping:
    /// - `STARTUP_SLOT_TASK_ID`
    /// - `STARTUP_SLOT_PROCESS_MANAGER_REQUEST_SEND_CAP`
    /// - `STARTUP_SLOT_PROCESS_MANAGER_REPLY_RECV_CAP`
    /// - `STARTUP_SLOT_SUPERVISOR_FAULT_RECV_EP`
    /// - `STARTUP_SLOT_SUPERVISOR_CONTROL_SEND_EP`
    /// - `STARTUP_SLOT_SUPERVISOR_CONTROL_RECV_EP`
    /// - `STARTUP_SLOT_INIT_ALERT_SEND_EP`
    /// - `STARTUP_SLOT_INIT_ALERT_RECV_EP`
    /// - `STARTUP_SLOT_OPTIONAL_INIT_TID`
    /// - `STARTUP_SLOT_OPTIONAL_SUPERVISOR_TID`
    /// - `STARTUP_SLOT_SUPERVISOR_RESTART_WINDOW_TICKS`
    /// - `STARTUP_SLOT_PROCESS_MANAGER_RESTART_CONTROL_SEND_CAP`
    ///
    /// Missing/unset slots should be provided as `0`.
    #[inline]
    pub fn install_startup_arg_slots(slots: [u64; STARTUP_SLOT_COUNT]) {
        let mut index = 0usize;
        while index < STARTUP_SLOT_COUNT {
            STARTUP_ARG_SLOTS[index].store(slots[index], Ordering::Relaxed);
            index += 1;
        }
    }

    /// VFS-RING1 recovery — hosted tests only: exclusive use of this process's startup slots.
    ///
    /// The slots are one process-global fixture, and the hosted test harness runs tests on
    /// parallel threads. A test that installs slots, reads them back and restores them must hold
    /// this for that WHOLE interval, or another test's install lands in between: VFS-RING1
    /// qual-1 saw `startup_process_manager_caps_require_both_slots` read `None` exactly so
    /// (another test had installed slots 1 and 2 as 0). Acquiring saves every slot; dropping the
    /// guard restores them and releases — on a panic as well, so a failing test neither poisons
    /// nor leaks the fixture. A spin flag, not a `Mutex`: this crate is `no_std`.
    #[cfg(not(target_os = "none"))]
    #[must_use = "the slots are exclusive only while the guard lives"]
    pub fn startup_slots_exclusive() -> StartupSlotsExclusive {
        while STARTUP_SLOTS_EXCLUSIVE
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        let mut saved = [0u64; STARTUP_SLOT_COUNT];
        let mut index = 0usize;
        while index < STARTUP_SLOT_COUNT {
            saved[index] = STARTUP_ARG_SLOTS[index].load(Ordering::Relaxed);
            index += 1;
        }
        StartupSlotsExclusive { saved }
    }

    #[cfg(not(target_os = "none"))]
    static STARTUP_SLOTS_EXCLUSIVE: core::sync::atomic::AtomicBool =
        core::sync::atomic::AtomicBool::new(false);

    /// See [`startup_slots_exclusive`].
    #[cfg(not(target_os = "none"))]
    pub struct StartupSlotsExclusive {
        saved: [u64; STARTUP_SLOT_COUNT],
    }

    #[cfg(not(target_os = "none"))]
    impl Drop for StartupSlotsExclusive {
        fn drop(&mut self) {
            install_startup_arg_slots(self.saved);
            STARTUP_SLOTS_EXCLUSIVE.store(false, Ordering::Release);
        }
    }

    #[inline]
    fn install_startup_args_from_abi(
        startup_task_id: u64,
        startup_proc_mgr_request_send_cap: u64,
        startup_proc_mgr_reply_recv_cap: u64,
        startup_slots_ptr: usize,
        startup_slots_len: usize,
    ) {
        // RISC-V startup-cap install attestation (riscv64 only; other arches keep
        // their existing byte-identical logs). Proves the RISC-V startup handoff
        // delivered the ABI registers before the slot block is materialized.
        #[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
        user_log!(
            "RISCV_STARTUP_CAPS_INSTALL_BEGIN task_id={} pm_send={} pm_reply={} slots_ptr=0x{:x} slots_len={}",
            startup_task_id,
            startup_proc_mgr_request_send_cap,
            startup_proc_mgr_reply_recv_cap,
            startup_slots_ptr,
            startup_slots_len
        );
        let mut slots = [
            startup_task_id,
            startup_proc_mgr_request_send_cap,
            startup_proc_mgr_reply_recv_cap,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ];
        if startup_slots_ptr != 0 && startup_slots_len >= slots.len() {
            let src = startup_slots_ptr as *const u64;
            let mut index = 0usize;
            while index < slots.len() {
                // SAFETY: bounded by `slots.len()` and guarded by non-zero pointer
                // + contract length check above.
                slots[index] = unsafe { core::ptr::read(src.add(index)) };
                index += 1;
            }
            // Slots 0-2 are authoritatively provided via registers (x0/x1/x2).
            // If the slot block left them as zero (e.g. not yet committed to user
            // virtual memory), restore the register-supplied values so the PM caps
            // are never silently lost.
            if slots[0] == 0 {
                slots[0] = startup_task_id;
            }
            if slots[1] == 0 {
                slots[1] = startup_proc_mgr_request_send_cap;
            }
            if slots[2] == 0 {
                slots[2] = startup_proc_mgr_reply_recv_cap;
            }
        }
        user_log!(
            "STARTUP_INSTALL_FINAL task_id={} pm_send={} pm_reply={} slots_len={}",
            slots[0],
            slots[1],
            slots[2],
            startup_slots_len
        );
        // A valid startup handoff always carries a non-zero task_id (the kernel
        // fills slot[0] with the allocated TID at spawn). task_id==0 means the
        // RISC-V register handoff delivered nothing usable.
        #[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
        {
            if slots[0] != 0 {
                user_log!(
                    "RISCV_STARTUP_CAPS_INSTALL_OK task_id={} pm_send={} pm_reply={} slots_len={}",
                    slots[0],
                    slots[1],
                    slots[2],
                    startup_slots_len
                );
            } else {
                user_log!(
                    "RISCV_STARTUP_CAPS_INSTALL_BAD task_id={} pm_send={} pm_reply={} slots_len={}",
                    slots[0],
                    slots[1],
                    slots[2],
                    startup_slots_len
                );
            }
        }
        install_startup_arg_slots(slots);
    }

    // AArch64 bare-metal only: a non-inlined extern "C" shim so the naked asm
    // can reach install_startup_args_from_abi via a stable bl target symbol.
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
    #[inline(never)]
    extern "C" fn aarch64_install_shim(a: u64, b: u64, c: u64, d: usize, e: usize) {
        install_startup_args_from_abi(a, b, c, d, e);
    }

    // AArch64 bare-metal: naked function that saves the user-entry fn ptr in the
    // callee-saved register x19 before calling the install shim.
    //
    // Broken pattern avoided:
    //   stp x30, x5, [sp, #-16]!       ← saves fn ptr on stack
    //   bl  install_startup_args_from_abi
    //   ldr x8, [sp, #8]               ← restores into x8 (syscall-number scratch!)
    //   blr x8
    //
    // Correct pattern used here:
    //   mov x19, x5   ← fn ptr in callee-saved x19; install preserves x19 (ABI)
    //   bl  {install}
    //   br  x19       ← branch to fn ptr; x19 guaranteed valid after bl returns
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
    #[unsafe(naked)]
    pub extern "C" fn enter_user_entrypoint(
        _startup_task_id: u64,
        _startup_proc_mgr_request_send_cap: u64,
        _startup_proc_mgr_reply_recv_cap: u64,
        _startup_slots_ptr: usize,
        _startup_slots_len: usize,
        _user_entry: extern "C" fn() -> !,
    ) -> ! {
        // x0-x4 = startup args (passed straight through to install shim)
        // x5    = user_entry fn ptr
        core::arch::naked_asm!(
            "mov x19, x5",      // save fn ptr; install preserves callee-saved x19
            "bl {install}",     // install_startup_args_from_abi(x0..x4)
            "br x19",           // jump to user entry — never returns
            install = sym aarch64_install_shim,
        )
    }

    // All other targets (hosted-dev on any arch, or bare-metal non-AArch64).
    #[cfg(not(all(not(feature = "hosted-dev"), target_arch = "aarch64")))]
    #[inline(never)]
    pub fn enter_user_entrypoint(
        startup_task_id: u64,
        startup_proc_mgr_request_send_cap: u64,
        startup_proc_mgr_reply_recv_cap: u64,
        startup_slots_ptr: usize,
        startup_slots_len: usize,
        user_entry: extern "C" fn() -> !,
    ) -> ! {
        install_startup_args_from_abi(
            startup_task_id,
            startup_proc_mgr_request_send_cap,
            startup_proc_mgr_reply_recv_cap,
            startup_slots_ptr,
            startup_slots_len,
        );
        // SAFETY: reading a function pointer from its local storage is valid.
        let entry = unsafe { core::ptr::read_volatile(&user_entry) };
        entry()
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum KernelIpcError {
        MissingRight,
        WouldBlock,
        CapabilityFull,
        EndpointFull,
        EndpointQueueFull,
        TaskTableFull,
        MemoryObjectFull,
        SchedulerFull,
        VmFull,
        InvalidCapability,
        WrongObject,
        StaleCapability,
        UserMemoryFault,
        TaskMissing,
        MemoryObjectMissing,
        VmFault,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum TrapIpcError {
        Syscall(SyscallError),
        MissingTrapFrame,
    }

    pub trait RuntimeStateAccess<State> {
        fn with_state<R, F>(&self, f: F) -> R
        where
            F: FnOnce(&mut State) -> R;
    }

    pub trait DriverControlOps {
        fn register_driver(&mut self, tid: u64) -> Result<(), KernelIpcError>;
        fn mint_irq_cap(&mut self, line: u16) -> Result<CapId, KernelIpcError>;
        fn grant_driver_irq(&mut self, tid: u64, cap: CapId) -> Result<(), KernelIpcError>;
        fn mint_dma_region_cap(
            &mut self,
            mem_cap: CapId,
            offset: usize,
            len: usize,
        ) -> Result<CapId, KernelIpcError>;
        fn grant_driver_dma(&mut self, tid: u64, cap: CapId) -> Result<(), KernelIpcError>;
        fn restart_task(&mut self, tid: u64, token: u64) -> Result<(), KernelIpcError>;
    }

    #[inline]
    pub fn startup_arg_slot(index: usize) -> Option<u64> {
        if index >= STARTUP_SLOT_COUNT {
            return None;
        }
        Some(STARTUP_ARG_SLOTS[index].load(Ordering::Relaxed))
    }

    #[inline]
    pub fn startup_context() -> StartupContext {
        // Reads runtime-provided startup ABI slots. Zero/missing values map to
        // `None` for optional endpoint caps.
        let task_id = STARTUP_ARG_SLOTS[STARTUP_SLOT_TASK_ID].load(Ordering::Relaxed);
        let process_manager_request_send_cap = cap_from_slot(
            STARTUP_ARG_SLOTS[STARTUP_SLOT_PROCESS_MANAGER_REQUEST_SEND_CAP]
                .load(Ordering::Relaxed),
        );
        let process_manager_reply_recv_cap = cap_from_slot(
            STARTUP_ARG_SLOTS[STARTUP_SLOT_PROCESS_MANAGER_REPLY_RECV_CAP].load(Ordering::Relaxed),
        );
        let supervisor_fault_recv_ep = cap_from_slot(
            STARTUP_ARG_SLOTS[STARTUP_SLOT_SUPERVISOR_FAULT_RECV_EP].load(Ordering::Relaxed),
        );
        let supervisor_control_send_ep = cap_from_slot(
            STARTUP_ARG_SLOTS[STARTUP_SLOT_SUPERVISOR_CONTROL_SEND_EP].load(Ordering::Relaxed),
        );
        let supervisor_control_recv_ep = cap_from_slot(
            STARTUP_ARG_SLOTS[STARTUP_SLOT_SUPERVISOR_CONTROL_RECV_EP].load(Ordering::Relaxed),
        );
        let init_alert_send_ep = cap_from_slot(
            STARTUP_ARG_SLOTS[STARTUP_SLOT_INIT_ALERT_SEND_EP].load(Ordering::Relaxed),
        );
        let init_alert_recv_ep = cap_from_slot(
            STARTUP_ARG_SLOTS[STARTUP_SLOT_INIT_ALERT_RECV_EP].load(Ordering::Relaxed),
        );
        let init_tid = optional_tid_from_slot(
            STARTUP_ARG_SLOTS[STARTUP_SLOT_OPTIONAL_INIT_TID].load(Ordering::Relaxed),
        );
        let supervisor_tid = optional_tid_from_slot(
            STARTUP_ARG_SLOTS[STARTUP_SLOT_OPTIONAL_SUPERVISOR_TID].load(Ordering::Relaxed),
        );
        let supervisor_restart_window_ticks = optional_tid_from_slot(
            STARTUP_ARG_SLOTS[STARTUP_SLOT_SUPERVISOR_RESTART_WINDOW_TICKS].load(Ordering::Relaxed),
        );
        let process_manager_restart_control_send_cap = cap_from_slot(
            STARTUP_ARG_SLOTS[STARTUP_SLOT_PROCESS_MANAGER_RESTART_CONTROL_SEND_CAP]
                .load(Ordering::Relaxed),
        );
        let process_manager_service_recv_ep = cap_from_slot(
            STARTUP_ARG_SLOTS[STARTUP_SLOT_PROCESS_MANAGER_SERVICE_RECV_EP].load(Ordering::Relaxed),
        );
        let service_extra_cap_0 = cap_from_slot(
            STARTUP_ARG_SLOTS[STARTUP_SLOT_SERVICE_EXTRA_CAP_0].load(Ordering::Relaxed),
        );
        let service_extra_cap_1 = cap_from_slot(
            STARTUP_ARG_SLOTS[STARTUP_SLOT_SERVICE_EXTRA_CAP_1].load(Ordering::Relaxed),
        );
        let initrd_ptr = {
            let raw = STARTUP_ARG_SLOTS[STARTUP_SLOT_INITRD_PTR].load(Ordering::Relaxed);
            if raw == 0 { None } else { Some(raw) }
        };
        let initrd_len = {
            let raw = STARTUP_ARG_SLOTS[STARTUP_SLOT_INITRD_LEN].load(Ordering::Relaxed);
            if raw == 0 { None } else { Some(raw) }
        };
        let pm_request_recv_cap = cap_from_slot(
            STARTUP_ARG_SLOTS[STARTUP_SLOT_PM_REQUEST_RECV_CAP].load(Ordering::Relaxed),
        );
        StartupContext {
            task_id,
            process_manager_request_send_cap,
            process_manager_reply_recv_cap,
            supervisor_fault_recv_ep,
            supervisor_control_send_ep,
            supervisor_control_recv_ep,
            init_alert_send_ep,
            init_alert_recv_ep,
            init_tid,
            supervisor_tid,
            supervisor_restart_window_ticks,
            process_manager_restart_control_send_cap,
            process_manager_service_recv_ep,
            service_extra_cap_0,
            service_extra_cap_1,
            initrd_ptr,
            initrd_len,
            pm_request_recv_cap,
            service_admin_recv_ep: pm_request_recv_cap,
        }
    }
}

pub mod time {
    use core::ops::{Add, Sub};

    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    pub struct TickInstant(pub u64);

    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    pub struct TickDuration(pub u64);

    impl Add<TickDuration> for TickInstant {
        type Output = TickInstant;

        fn add(self, rhs: TickDuration) -> Self::Output {
            TickInstant(self.0.wrapping_add(rhs.0))
        }
    }

    impl Sub for TickInstant {
        type Output = TickDuration;

        fn sub(self, rhs: Self) -> Self::Output {
            TickDuration(self.0.wrapping_sub(rhs.0))
        }
    }

    impl Add for TickDuration {
        type Output = TickDuration;

        fn add(self, rhs: Self) -> Self::Output {
            TickDuration(self.0.wrapping_add(rhs.0))
        }
    }

    impl TickDuration {
        #[inline]
        pub const fn has_elapsed_since(self, start: TickInstant, now: TickInstant) -> bool {
            now.0.wrapping_sub(start.0) >= self.0
        }
    }
}

pub mod task {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum TaskClass {
        App,
        Driver,
        SystemServer,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum TaskStatus {
        Runnable,
        Running,
        Blocked,
        Faulted,
        Exited(u64),
        Dead,
    }
}

pub mod vm {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Asid(pub u16);

    pub const PAGE_SIZE: usize = 4096;
}

pub mod process {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct ProcessId(pub u64);

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ProcessError {
        Malformed,
        Unsupported,
        TableFull,
        UnknownProcess,
        InvalidTransport,
        PermissionDenied,
        WouldBlock,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct WaitResult {
        pub waited_pid: ProcessId,
        pub exit_code: u64,
    }

    pub trait ProcessManagerOps {
        fn process_id_for_tid(&self, tid: u64) -> ProcessId;
        fn parent_of(&self, pid: ProcessId) -> Option<ProcessId>;
        fn allocate_process(&mut self, parent_pid: ProcessId) -> Result<ProcessId, ProcessError>;
        fn insert_synthetic_exit_for_tid(
            &mut self,
            tid: u64,
            code: u64,
        ) -> Result<(), ProcessError>;
        fn wait_exited(&mut self, pid: ProcessId) -> Result<WaitResult, ProcessError>;
        fn mark_exit(&mut self, pid: ProcessId, code: u64) -> Result<(), ProcessError>;
    }
}

/// VFS-LIFETIME1: releasing a file-grant copy (NR 22), with deferred retries.
pub mod grant_release;
pub mod vfs_client;

// FUTEX-SYNC-TIME1: the timed mutex / condition variable, over deterministic and emulated futex
// backends (the production code through its `FutexOps` seam).
#[cfg(test)]
mod futex_sync_tests;

#[cfg(test)]
mod tests {
    use crate::ipc::Message;
    use crate::runtime::{install_startup_arg_slots, startup_context, startup_slots_exclusive};
    use crate::syscall::ipc_call_prepare;

    /// STORAGE-TRANSPORT1 (F10) — the real NR 6 framing, at the largest advertised request: a
    /// full block write chunk frames to exactly `MAX_PAYLOAD`; one byte more does not fit.
    #[test]
    fn st1_ipc_call_frames_the_largest_block_request_within_the_bound() {
        use yarm_ipc_abi::block_abi::{
            BLK_OP_WRITE, BLK_WRITE_F_FIRST, BLK_WRITE_MAX_CHUNK_BYTES, BlkWriteRequest,
        };
        let request = BlkWriteRequest {
            request_id: 1,
            flags: BLK_WRITE_F_FIRST,
            device_id: 1,
            lba: 2,
            sector_offset: 0,
            data_len: BLK_WRITE_MAX_CHUNK_BYTES as u32,
            data: [0x77; BLK_WRITE_MAX_CHUNK_BYTES],
        };
        let payload = request.encode().expect("encode");
        assert_eq!(payload.len(), crate::syscall::IPC_CALL_MAX_PAYLOAD);
        let msg = Message::with_header(0, BLK_OP_WRITE, 0, None, &payload).expect("message");
        let (frame, frame_len, _, _) = ipc_call_prepare(&msg);
        assert_eq!(frame_len, Message::MAX_PAYLOAD);
        assert_eq!(&frame[0..2], &BLK_OP_WRITE.to_le_bytes());
        assert_eq!(&frame[2..frame_len], &payload[..]);
        // The bae150be chunk (32 + 96 bytes) framed to 130.
        let old = Message::with_header(0, BLK_OP_WRITE, 0, None, &[0u8; 128]).expect("message");
        assert_eq!(ipc_call_prepare(&old).1, Message::MAX_PAYLOAD + 2);
    }

    /// VFS-CORRECT1B — startup slots carry full-width capability IDs: a generation above 65,535
    /// puts an ID above `u32::MAX`, which `cap_from_slot` used to read as "no capability".
    #[test]
    fn vc1b_startup_slots_keep_capability_ids_above_u32() {
        // The install / read / restore interval is exclusive (VFS-RING1 recovery).
        let _slots = startup_slots_exclusive();
        let wide = |slot: u64| (0x1_0001u64 << 16) | slot;
        let mut slots = [0u64; 18];
        slots[0] = 42;
        slots[1] = wide(1);
        slots[2] = wide(2);
        slots[12] = wide(12);
        slots[17] = wide(17);
        install_startup_arg_slots(slots);
        let ctx = startup_context();
        assert_eq!(ctx.process_manager_caps(), Some((wide(1), wide(2))));
        assert_eq!(ctx.process_manager_service_recv_ep, Some(wide(12)));
        assert_eq!(ctx.service_admin_recv_ep, Some(wide(17)));
        assert!(wide(17) > u64::from(u32::MAX));
        slots[17] = 0;
        install_startup_arg_slots(slots);
        assert_eq!(
            startup_context().service_admin_recv_ep,
            None,
            "0 is no capability"
        );
    }

    #[test]
    fn startup_process_manager_caps_require_both_slots() {
        // The install / read / restore interval is exclusive (VFS-RING1 recovery): the guard
        // restores the slots when it drops.
        let _slots = startup_slots_exclusive();

        install_startup_arg_slots([42, 11, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(startup_context().process_manager_caps(), Some((11, 12)));

        install_startup_arg_slots([42, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(startup_context().process_manager_caps(), None);

        install_startup_arg_slots([42, 11, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(startup_context().process_manager_caps(), None);
    }

    /// VFS-RING1 recovery — **the recorded failure, reproduced deterministically.** qual-1 saw
    /// `startup_process_manager_caps_require_both_slots` read `None` at its first assertion. That
    /// is exactly the value another test's install produces when it lands between this test's
    /// install and its read: `startup_initrd_slots_decode_from_slots_15_16` installs slots 1 and 2
    /// as 0. Here the two installs run in that order on one thread (holding the guard, so no other
    /// test is affected).
    #[test]
    fn startup_slots_an_install_between_install_and_read_is_the_recorded_none() {
        let _slots = startup_slots_exclusive();
        install_startup_arg_slots([42, 11, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // The initrd test's install, landing in the window.
        install_startup_arg_slots([
            42, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xC001000, 4096, 0,
        ]);
        assert_eq!(startup_context().process_manager_caps(), None);
    }

    /// VFS-RING1 recovery — **the guard restores what it found, and excludes.** A second guard
    /// cannot be taken while the first lives (tried from another thread), and the slots read back
    /// as they were once the first is dropped.
    #[test]
    fn startup_slots_exclusive_restores_and_excludes() {
        extern crate std;
        use core::sync::atomic::{AtomicBool, Ordering};
        static SECOND_HELD: AtomicBool = AtomicBool::new(false);
        let guard = startup_slots_exclusive();
        let before = startup_context();
        install_startup_arg_slots([7, 1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let other = std::thread::spawn(|| {
            let _second = startup_slots_exclusive();
            SECOND_HELD.store(true, Ordering::SeqCst);
            startup_context().task_id
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(
            !SECOND_HELD.load(Ordering::SeqCst),
            "a second guard waits for the first"
        );
        drop(guard);
        let seen = other
            .join()
            .expect("the second guard is taken after the first drops");
        assert_eq!(seen, before.task_id, "and it finds the slots restored");
        assert!(SECOND_HELD.load(Ordering::SeqCst));
    }

    #[test]
    fn ipc_call_prepare_prefixes_opcode_and_payload() {
        let payload = [0xAA, 0xBB, 0xCC];
        let msg = Message::with_header(0, 0x1234, 0, None, &payload).unwrap();
        let (frame, frame_len, tx_cap, flags) = ipc_call_prepare(&msg);
        assert_eq!(frame_len, 5);
        assert_eq!(frame[0], 0x34);
        assert_eq!(frame[1], 0x12);
        assert_eq!(&frame[2..5], &payload);
        assert_eq!(tx_cap, None);
        assert_eq!(flags, 0);
    }

    #[test]
    fn ipc_call_prepare_preserves_cap_transfer_fields() {
        let msg =
            Message::with_header(0, 7, Message::FLAG_CAP_TRANSFER, Some(65551), &[1, 2]).unwrap();
        let (_frame, _len, tx_cap, flags) = ipc_call_prepare(&msg);
        assert_eq!(tx_cap, Some(65551));
        assert_ne!(flags & Message::FLAG_CAP_TRANSFER, 0);
    }

    #[test]
    fn startup_initrd_slots_decode_from_slots_15_16() {
        // The install / read / restore interval is exclusive (VFS-RING1 recovery): the guard
        // restores the slots when it drops.
        let _slots = startup_slots_exclusive();

        install_startup_arg_slots([
            42, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xC001000, // slot 15 = initrd_ptr
            4096,      // slot 16 = initrd_len
            0,
        ]);
        let ctx = startup_context();
        assert_eq!(ctx.initrd_ptr, Some(0xC001000u64));
        assert_eq!(ctx.initrd_len, Some(4096u64));

        install_startup_arg_slots([42, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let ctx2 = startup_context();
        assert_eq!(ctx2.initrd_ptr, None);
        assert_eq!(ctx2.initrd_len, None);
    }
}
/// VFS-PERF1 — `log_if!` with the switch off evaluates nothing it was given.
#[cfg(test)]
mod log_if_tests {
    use core::sync::atomic::{AtomicU32, Ordering::SeqCst};

    static EVALUATED: AtomicU32 = AtomicU32::new(0);
    static FORMATTED: AtomicU32 = AtomicU32::new(0);

    fn argument() -> u32 {
        EVALUATED.fetch_add(1, SeqCst);
        7
    }

    struct Counted;
    impl core::fmt::Display for Counted {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            FORMATTED.fetch_add(1, SeqCst);
            f.write_str("counted")
        }
    }

    const OFF: bool = false;
    const ON: bool = true;

    #[test]
    fn a_disabled_trace_neither_evaluates_nor_formats_its_arguments() {
        let before = EVALUATED.load(SeqCst);
        crate::log_if!(OFF, "VFS_X a={} b={}", argument(), argument());
        assert_eq!(
            EVALUATED.load(SeqCst),
            before,
            "an argument was evaluated with the trace off"
        );
        crate::log_if!(ON, "VFS_X a={}", argument());
        assert_eq!(
            EVALUATED.load(SeqCst),
            before + 1,
            "the enabled trace evaluates its argument"
        );
    }

    #[test]
    fn a_disabled_trace_never_reaches_the_formatter() {
        // Formatting happens inside `user_log!`; with the switch off the call is a dead branch,
        // so a `Display` implementation (or the formatter at all) is never entered. The enabled
        // case is checked through `format_args!` + `core::fmt::write`, what `debug_log` does on
        // a target.
        crate::log_if!(OFF, "VFS_X v={}", Counted);
        assert_eq!(FORMATTED.load(SeqCst), 0);
        let mut s = alloc_free::Sink(0);
        let _ = core::fmt::write(&mut s, format_args!("VFS_X v={}", Counted));
        assert_eq!(FORMATTED.load(SeqCst), 1);
    }

    mod alloc_free {
        pub struct Sink(pub usize);
        impl core::fmt::Write for Sink {
            fn write_str(&mut self, s: &str) -> core::fmt::Result {
                self.0 += s.len();
                Ok(())
            }
        }
    }
}

/// BUILD-GATES1 §4 WITNESS (default-off; not production policy): evaluates to `$tid`. When the
/// CALLING crate is built with its `u9rx4-reuse-witness` feature, it first yields 4096 times so
/// that other callers of PM take and release the shared reply-record slot before the caller's own
/// call, which then runs on a REUSED record. A macro, appended here, because it adds no code and
/// moves no line anywhere when the feature is off: the feature-off build is byte-identical.
/// `scripts/qemu-aarch64-u9rx4-reuse-witness-smoke.sh` grades whether reuse happened.
#[macro_export]
macro_rules! u9rx4_reuse_witness_give_way {
    ($tid:expr) => {{
        #[cfg(feature = "u9rx4-reuse-witness")]
        {
            let mut yields = 0u32;
            while yields < 4096 {
                if $crate::syscall::yield_now().is_err() {
                    break;
                }
                yields += 1;
            }
            $crate::user_log!("U9RX4_REUSE_WITNESS_YIELDED yields={}", yields);
        }
        $tid
    }};
}
