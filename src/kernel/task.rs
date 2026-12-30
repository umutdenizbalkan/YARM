// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

use super::capabilities::CapId;
use super::ipc::ThreadId;
use super::scheduler::CpuId;
use super::vm::{Asid, VirtAddr};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RestartToken(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ThreadGroupId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitReason {
    EndpointReceive(CapId),
    EndpointSend(CapId),
    /// FUTEX-FOUND1: the exact wait cycle — the waiter table's record slot and its incarnation.
    /// The record holds the key; the TCB and the record agree iff the tokens are equal.
    Futex(crate::kernel::boot::futex::FutexWaitToken),
    Join(ThreadId),
    Poll,
}

/// Which receive ABI a blocked receiver's completion must be written back in.
///
/// **This is an INTERNAL model, not a syscall ABI.** Both variants describe receives whose
/// register-level contract already exists and is unchanged; the variant only tells the one
/// completion owner which of the two writeback shapes the parked caller is owed.
///
/// Stage 199G-B §A adds `LegacyTimeout`. Before it, this enum had a single variant and
/// `BlockedRecvState` was stored on exactly one path — `handle_ipc_recv`'s recv-v2 arm — so a
/// blocked NR 5 receiver had NO completion record at all. That was sound only because every NR 5
/// victim stayed inside its live trap frame: `ipc_recv_until_deadline` returns in place and the
/// still-running handler writes the result from locals. A receiver that LEAVES its frame — which
/// is what a pre-lock route does — has no such handler to return to, so without a record it would
/// resume on whatever its frame last held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvAbiVariant {
    /// NR 2 with a metadata buffer: the 40-byte `encode_recv_v2_meta` struct is written to
    /// `meta_user_ptr`, and `ret0` is 0 because every field travels in the struct.
    RecvV2,
    /// NR 5 (`ipc_recv_timeout`), and the legacy NR 2 shape it shares: payload only, **no
    /// metadata write**, `ret0` carries the sender TID. `meta_user_ptr` / `meta_user_len` are
    /// not part of this variant's contract and are stored as 0.
    ///
    /// The empty outcomes are the two `handle_ipc_recv_result_with_empty_error` writes and
    /// nothing else: `err = TimedOut` (deadline won) or `err = WouldBlock` (non-blocking probe),
    /// with the transfer-cap return lane cleared.
    LegacyTimeout,
}

impl RecvAbiVariant {
    /// Whether this variant owes the receiver a recv-v2 metadata struct.
    ///
    /// The single question every writeback-shape decision asks, so no site re-derives it by
    /// comparing variants itself.
    #[must_use]
    pub const fn writes_recv_v2_meta(self) -> bool {
        matches!(self, Self::RecvV2)
    }

    /// Stable slug for markers/telemetry.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::RecvV2 => "recv_v2",
            Self::LegacyTimeout => "legacy_timeout",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockedRecvState {
    pub recv_cap: CapId,
    pub payload_user_ptr: usize,
    pub payload_user_len: usize,
    pub meta_user_ptr: usize,
    pub meta_user_len: usize,
    pub recv_abi: RecvAbiVariant,
}

impl BlockedRecvState {
    /// Stage 199G-B §A — the NR 5 / legacy blocked-receive completion contract.
    ///
    /// Constructed where the caller still holds its live trap frame, so the payload destination
    /// it names is the one the caller actually passed. `meta_user_ptr`/`meta_user_len` are 0 by
    /// construction: `RecvAbiVariant::LegacyTimeout` writes no metadata, and storing a pointer
    /// this variant will never honour would be a lie a later reader could act on.
    #[must_use]
    pub const fn legacy_timeout(
        recv_cap: CapId,
        payload_user_ptr: usize,
        payload_user_len: usize,
    ) -> Self {
        Self {
            recv_cap,
            payload_user_ptr,
            payload_user_len,
            meta_user_ptr: 0,
            meta_user_len: 0,
            recv_abi: RecvAbiVariant::LegacyTimeout,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskClass {
    App,
    Driver,
    SystemServer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultPolicy {
    KillTask,
    NotifyAndContinue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Runnable,
    /// Stage 199D-WA3B: a one-shot **spawn reservation**, not a live task.
    ///
    /// Bootstrap must own a task's CNode, class and kernel-side provisioning BEFORE the spawn
    /// runs, because the boot capability grants need a destination CNode. Historically that
    /// pre-registration produced an ordinary `Runnable` TCB, which is exactly what let
    /// `spawn_user_task_from_image` overwrite an arbitrary existing task.
    ///
    /// A `Reserved` task is deliberately none of the live states: it is not `Runnable`, so no
    /// dispatch transition accepts it; it is not `Blocked(_)`, so no wake, timeout or waiter
    /// path names it; and it is refused by `enqueue`, so it can never reach a run queue. It
    /// leaves this state exactly once, through the typed spawn commit.
    Reserved,
    /// Set only by `KernelState::dispatch_next_task()` / yield scheduling paths.
    /// Do not assign directly outside scheduler-mediated transitions.
    Running,
    Blocked(WaitReason),
    Faulted,
    Exited(u64),
    Dead,
}

/// Stage 199D-WA3B: which half of the one-shot spawn protocol a reservation is in.
///
/// `ReservedUnstarted` is the resting state a reservation is created in and restored to if a
/// spawn fails. `Spawning` is held only across a single `spawn_user_task_from_image` call, so a
/// second consume of the same token cannot find a `ReservedUnstarted` reservation to claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnPhase {
    /// Reserved and idle: provisioned, not started, consumable exactly once.
    ReservedUnstarted,
    /// Claimed by an in-flight spawn. Not consumable.
    Spawning,
}

/// Stage 199D-WA3B: the authoritative reservation record carried by a `Reserved` TCB.
///
/// `generation` is drawn from a monotonic kernel counter, never from the TID, so a token minted
/// for an earlier occupant of numeric TID `T` cannot authorize a later occupant of `T`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpawnReservation {
    pub(crate) generation: u64,
    pub(crate) class: TaskClass,
    pub(crate) process_pid: u64,
    pub(crate) phase: SpawnPhase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadDetachState {
    Joinable,
    Detached,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserRegisterContext {
    pub instruction_ptr: VirtAddr,
    pub stack_ptr: VirtAddr,
    pub user_gprs: [usize; 32],
    /// QEMU-CONTEXT1 §2 — the saved user status word (x86_64 RFLAGS / AArch64 SPSR), `0` for a
    /// continuation that never ran. See `TrapFrame::user_status`.
    pub user_status: usize,
    pub arg0: usize,
    pub arg1: usize,
    pub arg2: usize,
    pub arg3: usize,
    pub arg4: usize,
    pub arg5: usize,
}

impl Default for UserRegisterContext {
    fn default() -> Self {
        Self {
            instruction_ptr: VirtAddr(0),
            stack_ptr: VirtAddr(0),
            user_gprs: [0; 32],
            user_status: 0,
            arg0: 0,
            arg1: 0,
            arg2: 0,
            arg3: 0,
            arg4: 0,
            arg5: 0,
        }
    }
}

/// 203C-XFR — the ONE classification of a userspace continuation's shape.
///
/// The x86_64 return path has always had two conventions and has always chosen between them
/// here, in `write_task_gprs_to_saved_regs`: a task whose whole GPR file is zero and whose
/// `arg0` carries the non-zero task id written at spawn has never run, so its startup ABI is
/// delivered through the System V argument registers; anything else is a resumed task whose
/// saved GPR snapshot is restored verbatim.
///
/// Before 203C-XFR that decision lived only in the arch writeback, which runs AFTER the queue
/// advance has already dequeued the task and made it current — far too late for admission to
/// use. Lifting the predicate here, onto the value both sides already hold, is what lets the
/// queue-advance admission ask the SAME question the apply will answer, instead of the
/// kernel-thread `switch_frames` question (`kernel_context.initialized`) it used to ask and
/// which no production user task has ever satisfied.
impl UserRegisterContext {
    /// True when this continuation is a never-run task's seeded startup snapshot.
    ///
    /// Byte-identical to the `is_new_task` predicate the x86_64 saved-register writeback
    /// computes; both now call this, so admission and apply cannot disagree about which
    /// convention a task gets.
    #[must_use]
    pub fn is_first_resume_shape(&self) -> bool {
        self.user_gprs.iter().all(|&g| g == 0) && self.arg0 != 0
    }

    /// U9-A64-COW2 §2 — whether this context's ARGUMENT lanes may be copied over the user
    /// registers on resume.
    ///
    /// A resume path that mirrors `arg0..arg5` into `x0..x5` (AArch64) is writing over live user
    /// state, so it may only do so when the argument lanes are the authoritative copy. Exactly two
    /// shapes qualify:
    ///
    /// 1. a FIRST RESUME, where `user_gprs` are all zero and the startup ABI is in the argument
    ///    lanes — [`Self::is_first_resume_shape`];
    /// 2. a JUST-ENCODED BLOCKED COMPLETION, whose result the encoder writes into the argument
    ///    lanes precisely so the mirror delivers it.
    ///
    /// Everything else is an ordinary resume — most importantly a page-fault return, whose
    /// faulting instruction is about to be retried with its live registers. A fault frame's
    /// argument lanes are never imported from the GPRs (only `import_syscall_abi_from_user_gprs`
    /// does that, and only for a syscall), so mirroring there writes zeros over six live
    /// registers. That was the U9-A64-COW2 defect: x0 entered a handled COW fault holding a
    /// format-string pointer and left holding zero.
    #[must_use]
    pub fn argument_lanes_are_authoritative(&self, completion_encoded: bool) -> bool {
        completion_encoded || self.is_first_resume_shape()
    }

    /// True when this continuation can actually be returned through.
    ///
    /// `flush_trap_context_to_iret_frame` leaves the hardware frame's `rip`/`rsp` UNTOUCHED
    /// when either is zero — which for a selected incoming task would mean `iretq`ing through
    /// whatever frame the outgoing task left behind. That is the concrete hazard admission has
    /// to exclude, so it is stated as a property of the continuation rather than inferred from
    /// an unrelated bit.
    #[must_use]
    pub fn is_restorable(&self) -> bool {
        self.instruction_ptr.0 != 0 && self.stack_ptr.0 != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RobustFutexState {
    pub head: usize,
    pub len: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RestartState {
    pub token: Option<RestartToken>,
}

#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchSwitchContext {
    words: [usize; 8],
    fxsave: [u8; 512],
}

impl Default for ArchSwitchContext {
    fn default() -> Self {
        Self {
            words: [0; 8],
            fxsave: [0; 512],
        }
    }
}

impl ArchSwitchContext {
    pub const WORDS: usize = 8;
    pub const FXSAVE_BYTES: usize = 512;
    const STACK_PTR_IDX: usize = 0;
    const INSTRUCTION_PTR_IDX: usize = 1;

    pub const fn stack_ptr(self) -> usize {
        self.words[Self::STACK_PTR_IDX]
    }

    pub fn set_stack_ptr(&mut self, value: usize) {
        self.words[Self::STACK_PTR_IDX] = value;
    }

    pub const fn instruction_ptr(self) -> usize {
        self.words[Self::INSTRUCTION_PTR_IDX]
    }

    pub fn set_instruction_ptr(&mut self, value: usize) {
        self.words[Self::INSTRUCTION_PTR_IDX] = value;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KernelExecutionContext {
    pub stack_base: Option<VirtAddr>,
    pub stack_top: Option<VirtAddr>,
    pub frame: ArchSwitchContext,
    pub initialized: bool,
    pub owns_stack: bool,
    /// U9-D6-FINAL §1 — **the authority that makes a saved `&mut frame` pointer authenticable.**
    ///
    /// A `DispatchSwitchPlan` stores a raw pointer into `frame`, derived under rank 2 and
    /// dereferenced later with the lock released. That the TCB array is fixed-size proves the
    /// ADDRESS survives; it proves nothing about who occupies the slot. `{slot, tid, asid}` is
    /// not enough either, because a slot can be reused by a replacement that reproduces all
    /// three.
    ///
    /// This field is STAMPED from `KernelState::spawn_reservation_generation` every time
    /// `initialize_thread_kernel_switch_frame` publishes a context — which is exactly the
    /// operation any replacement must perform before the builder will take a pointer from it,
    /// since the builder requires `initialized`. So a plan that records the stamp it read can
    /// tell "the same context I pointed at" from "a context that was re-published in the same
    /// storage", which is the one distinction the raw pointer cannot make for itself.
    ///
    /// **It is deliberately not a per-context counter.** A counter living in this struct is
    /// destroyed with the TCB and starts again at zero in the replacement, so a reap-and-respawn
    /// into the same slot reproduces the same stamp along with the same `{slot, tid, asid}` and
    /// the same frame address. `spawn_reservation_generation` is the tree's existing authority
    /// for exactly this hazard — its rule is that no two reservations ever receive the same
    /// value — so a stamp taken from it is unique for the life of the boot no matter what is
    /// recycled. Stamps are taken with the counter's own protocol (`issued = *g; *g += 1`), so
    /// the first one issued is `0`, which is also the unstamped default. That collision is inert:
    /// `initialized` is checked alongside the stamp, an unstamped context is never `initialized`,
    /// and the builder refuses to take a pointer from one.
    pub switch_generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadControlBlock {
    pub tid: ThreadId,
    pub thread_group_id: ThreadGroupId,
    pub status: TaskStatus,
    pub asid: Option<Asid>,
    pub tls_ptr: Option<VirtAddr>,
    pub user_entry: Option<VirtAddr>,
    pub user_stack_top: Option<VirtAddr>,
    pub user_context: UserRegisterContext,
    /// QEMU-CONTEXT1 §2 — this task's user FP/SIMD and control state whenever it is not running
    /// (see `kernel::user_fpu` for the capture/commit/load/restore contract and ownership rules).
    pub user_fpu: crate::kernel::user_fpu::UserFpuState,
    pub detach_state: ThreadDetachState,
    /// `None` means fallback to kernel/class policy in `KernelState`.
    pub fault_policy_override: Option<FaultPolicy>,
    pub restart: RestartState,
    pub kernel_context: KernelExecutionContext,
    /// If set, scheduler enqueues this task only on the selected CPU.
    ///
    /// SCHED-LOCK2A: this is the incarnation's HOME. It is written once, at the first placement
    /// (`task_enqueue::bind_home_locked` / `fix_home_locked`, under rank 2), and from then on
    /// only this CPU may reserve, commit or restore the incarnation's placement
    /// (`task_enqueue::admit_home_locked`).
    pub cpu_affinity: Option<CpuId>,
    /// SCHED-LOCK2A — this incarnation's placement identity: unique for the life of the kernel,
    /// assigned when the TCB is constructed and never rewritten. A TID (even with the same ASID:
    /// sibling threads share it) can be reused by a later incarnation; this cannot, so a
    /// placement planned under rank 2 and committed after the lock was dropped is bound to the
    /// incarnation it was planned for.
    pub incarnation: u64,
    /// VFS-CORRECT1C — the identity of the PROCESS this thread belongs to: the `incarnation` of the
    /// thread that created the process (an image spawn or a fork), copied unchanged into every
    /// thread `SpawnThread` adds to it. Like `incarnation` it is never reused, so
    /// `(thread_group_id, process_incarnation)` names one process for the life of the kernel even
    /// though both numeric TIDs and thread-group ids are reused. Servers learn it only through
    /// NR 21 (`IpcCallerSession`), bound to a live reply capability.
    pub process_incarnation: u64,
    /// RT-SCHED1A — the scheduling priority CONFIGURED for this exact incarnation
    /// (`task_enqueue::configure_priority_locked`), any of the 32 levels. `None` keeps the
    /// general-purpose class rule (`task_enqueue::priority_for_class`). Read by every enqueue plan
    /// through `task_enqueue::priority_of_locked`, so each placement — on the incarnation's home,
    /// the only CPU that may place it (SCHED-LOCK2A) — carries it.
    pub sched_priority: Option<crate::kernel::scheduler::TaskPriority>,
    /// RT-SCHED1A — set at this incarnation's FIRST placement (`task_enqueue::bind_home_locked`
    /// / `fix_home_locked`). From then on its priority is fixed (SC-PRI-10: a property of the
    /// context, fixed at configuration, never changed at run time): configuration is refused.
    pub sched_priority_sealed: bool,
    /// RT-SCHED1B — the scheduling-context budget CONFIGURED for this exact incarnation
    /// (`task_enqueue::configure_budget_locked`), validated `0 < B <= T`. Sealed with the
    /// priority. On a budgeted CPU the commit of its first placement binds it to a context on its
    /// home (`task_enqueue::commit_enqueue_on_cpu_locked`); `None` takes the default template
    /// (`sched_budget::BudgetParams::DEFAULT`, accounted and never exhausted by execution alone).
    pub sched_budget: Option<crate::kernel::sched_budget::BudgetParams>,
    /// Absolute scheduler tick at which an IPC wait should timeout.
    pub ipc_timeout_deadline: Option<u64>,
    /// Set when a blocked IPC wait is resumed due to timeout expiry.
    pub ipc_timeout_fired: bool,
    /// Saved userspace recv buffers for blocked recv-v2 completion.
    pub blocked_recv_state: Option<BlockedRecvState>,
    /// VM-COPYOUT3 — the wait generation of the receive a delivery has claimed. The claim is of
    /// this block only: a later block has another generation, so a claim nobody took back cannot
    /// be mistaken for one of that block. A receive without `blocked_recv_state` is not a claimed
    /// one for that: a register-only NR 2 never has any.
    pub claimed_recv_generation: Option<u64>,
    /// VM-COPYOUT3A — a message is queued beside this blocked receive and its thread found no place
    /// in its run queue. Of this block only, by its wait generation.
    pub queued_wake_owed: Option<crate::kernel::boot::queued_wake::OwedQueuedWake>,
    /// Stage 200C1 — the EXACT Stage 200B deadline-token handle for a reply-receive
    /// timeout. This REFERENCES the token in the single deadline-registration store
    /// from the existing per-TCB timeout "queue" (it is NOT a second queue, and NOT a
    /// terminal-result authority). `None` for ordinary (non-reply) recv timeouts,
    /// which keep their existing plain-deadline behavior unchanged. Dormant in
    /// production this stage (no live path registers it yet).
    pub reply_timeout_token: Option<crate::kernel::deadline_token::DeadlineTokenHandle>,
    /// Canonical 199E — the CLOCK DOMAIN the `reply_timeout_token` registration above was armed
    /// in. Written once by the single registration seam
    /// (`KernelState::register_reply_receive_deadline`) together with the token and the deadline,
    /// and never rewritten while that registration is live, so the timeout collector judges each
    /// record against its OWN clock instead of a selector-global one. Meaningless (and ignored)
    /// when `reply_timeout_token` is `None`: the ordinary-receive and blocking-send classes are
    /// scheduler-tick-only and never consult it.
    pub reply_timeout_clock: crate::kernel::deadline_token::ReplyDeadlineClock,
    /// Stage 200D — the BOUNDED, generation-bearing REVERSE link from this task (as the
    /// authorized replier) to the reply record it must answer.
    ///
    /// Teardown needs to find the records a dying server owed a reply to. Scanning every
    /// reply record on every task exit is O(MAX_REPLY_CAPS) of unrelated work and would
    /// make the death path's cost depend on unrelated IPC traffic, so the link is stored
    /// HERE — directly on the exact server TCB — and read by index at exit.
    ///
    /// Capacity is deliberately ONE. That is the honest current contract: this kernel
    /// does not support queued `IpcCall` or multiple simultaneous call/reply pairs, so a
    /// live server incarnation owes at most one outstanding reply. A second registration
    /// while one is live FAILS (it never silently overwrites), and the caller rolls the
    /// whole reply-record publication back before the request becomes externally visible.
    /// It is a fixed-size `Option`, so registration allocates nothing and is safe to run
    /// under the ranked lifecycle/IPC locks.
    pub server_reply_link: Option<ServerReplyLink>,
    /// Stage 200C1 — a monotonic per-task blocked-receive generation. Captured into
    /// the reply-timeout token identity at registration and revalidated at timeout
    /// completion, so a caller that unblocked and re-blocked (a new recv) advances
    /// this and a stale timeout completion is refused. Bumped when a fresh blocked
    /// recv is published.
    pub blocked_recv_generation: u64,
    /// 203C-XFR — the one-shot latch on this incarnation's SEEDED STARTUP SNAPSHOT.
    ///
    /// A never-run task's `user_context` is not a saved continuation; it is a startup snapshot
    /// written once at spawn. Returning through it twice would re-enter the task's entry point
    /// with its startup ABI a second time, silently restarting a task that was already running.
    /// The queue-advance apply therefore CONSUMES the snapshot when it selects the first-resume
    /// convention, and the classifier refuses that convention once this is set — so the same
    /// startup state can be used exactly once.
    ///
    /// It is deliberately not "has ever run": a resumed task is admitted on the strength of its
    /// saved continuation, which this says nothing about.
    pub first_resume_consumed: bool,
    /// U6 §2 — a monotonic per-task blocked-SEND generation, the send-side sibling of
    /// [`Self::blocked_recv_generation`] and deliberately a SEPARATE coordinate.
    ///
    /// Reusing `blocked_recv_generation` for sends would conflate two independent block
    /// cycles: a task that blocks in `ipc_send`, is woken, then blocks in `ipc_recv` would
    /// advance one shared counter, so a send completion published for the FIRST cycle could
    /// still match the receive cycle's identity (or be spuriously refused). The two classes
    /// therefore carry their own counters, and
    /// [`BlockedSyscallCompletion::blocked_generation`] is validated against the counter that
    /// belongs to its own [`BlockedSyscallClass`].
    ///
    /// Advanced by `checked_add` at the send-block commit — never `wrapping_add`. An exhausted
    /// counter REFUSES the commit rather than wrapping into a value that an ancient parked
    /// completion could match. At u64 width that is unreachable in practice; refusing is what
    /// makes the identity a proof rather than a probability.
    pub blocked_send_generation: u64,
    /// FUTEX-TIME1 — a monotonic per-task TIMED-futex-wait generation, the futex sibling of
    /// [`Self::blocked_send_generation`] and deliberately a separate coordinate: advanced by
    /// `checked_add` inside the compare-and-register hold that publishes a timed wait cycle, and
    /// carried by the [`BlockedSyscallClass::FutexWait`] completion its terminal claim parks, so a
    /// completion can only ever be consumed by the cycle it was published for.
    pub futex_wait_generation: u64,
    /// Stage 200C2C1B — a generation-bearing PENDING COMPLETION for a blocked syscall that
    /// was completed remotely (off-lock) while its caller was descheduled.
    ///
    /// On architectures whose blocked syscalls resume by SAVED-FRAME return (the AArch64
    /// port: the SVC's `ELR_EL1` already points past the instruction, so the handler is
    /// NEVER re-entered), a remote completion cannot deliver its result by "returning" from
    /// the handler — there is no second handler entry. It instead parks the outcome HERE,
    /// and the resume boundary consumes it exactly once while encoding the canonical
    /// syscall result into the resumed frame. One producer (the completion transaction),
    /// one consumer (the resume boundary); a stale generation or a replacement `{tid, asid}`
    /// incarnation is refused, so a NEW receive can never observe an OLD result and no
    /// completion is observed twice.
    pub pending_syscall_completion: Option<BlockedSyscallCompletion>,
    /// Canonical 199E-R1D — set exactly when this task's saved [`Self::user_context`] holds an
    /// ASYNCHRONOUSLY PREEMPTED register file rather than a syscall/startup lane convention.
    ///
    /// This is the explicit resume-state tag: the resume path reads it to decide whether to
    /// restore `a0..a7` verbatim or to install the startup/result lanes, and consumes it in the
    /// same step so one snapshot can never be applied twice. `None` means the ordinary lane
    /// conventions apply, exactly as before this stage. See [`AsyncPreemptedContext`].
    pub async_preempted: Option<AsyncPreemptedContext>,
    /// Canonical 199E-R1D — a monotonic per-task PREEMPTION generation, the async sibling of
    /// [`Self::blocked_recv_generation`] and [`Self::blocked_send_generation`] and deliberately
    /// a separate coordinate from both: a preemption is not a block, and conflating them would
    /// let a stale block completion match a preemption cycle or vice versa.
    ///
    /// Advanced by `checked_add` at each snapshot — never `wrapping_add`. An exhausted counter
    /// REFUSES the snapshot rather than wrapping into a value an ancient tag could match; at
    /// u64 width that is unreachable in practice, and refusing is what makes the identity a
    /// proof rather than a probability.
    pub async_preempt_generation: u64,
    /// Stage 199D-WA3B: the one-shot spawn reservation this TCB carries, if it is one.
    ///
    /// `Some` exactly when `status == TaskStatus::Reserved`. Cleared by the typed live commit,
    /// so a spawned task carries no residual reservation authority.
    pub(crate) spawn_reservation: Option<SpawnReservation>,
}

/// Stage 200D — a generation-bearing reverse link from an authorized replier to the reply
/// record it owes. Stored on the replier's own TCB (see `ThreadControlBlock::server_reply_link`).
///
/// Both the SERVER identity and the RECORD identity are generation-bearing, and both are
/// re-checked at use. A restarted task that reuses the numeric TID always carries a different
/// ASID, so it can neither inherit an old link's authority nor have its own link cancelled by a
/// stale numeric-TID sweep; a reply-record slot that was reclaimed and reused advances its
/// generation, so a link left behind by an earlier occupant refers to nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerReplyLink {
    /// The authorized replier's numeric thread id. Never authorizes on its own.
    pub server_tid: u64,
    /// The replier INCARNATION. Together with `server_tid` this is the authority key.
    pub server_asid: crate::kernel::vm::Asid,
    /// Slot index in the single reply-record store.
    pub reply_record_index: usize,
    /// The slot's generation at registration — what makes a reused slot detectable.
    pub reply_record_generation: u64,
}

impl ServerReplyLink {
    /// `true` when this link still describes the given server incarnation.
    #[must_use]
    pub fn matches_server(&self, tid: u64, asid: crate::kernel::vm::Asid) -> bool {
        self.server_tid == tid && self.server_asid == asid
    }

    /// `true` when this link still describes the given record incarnation.
    #[must_use]
    pub fn matches_record(&self, index: usize, generation: u64) -> bool {
        self.reply_record_index == index && self.reply_record_generation == generation
    }
}

/// Stage 200C2C1B — which blocked syscall class a [`BlockedSyscallCompletion`] completes.
/// Arch-neutral: RISC-V (whose port shares the saved-frame resume shape) can consume the
/// same mechanism later; only AArch64 is wired in this stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockedSyscallClass {
    /// A blocked `ipc_recv` / `ipc_recv_with_deadline` (recv-v2) receive.
    IpcRecv,
    /// U6 §2 — a blocked `ipc_send` / `ipc_send_with_deadline`.
    ///
    /// Unlike `IpcRecv`, this class is PRODUCTION-LIVE on every port and is not gated by any
    /// proof/oracle feature: U6 makes the blocking-send commit itself off-lock, and a blocked
    /// sender's saved frame carries `WouldBlock` from the producer, so without a published
    /// completion a woken sender would return `WouldBlock` for a message the receiver has
    /// already consumed — a duplicate delivery if the caller retried. The completion is the
    /// only thing that makes the woken sender's result true.
    IpcSend,
    /// FUTEX-TIME1 — a TIMED `FutexWait` (NR 9 with `FUTEX_FLAG_TIMED`). Production-live on every
    /// port, like `IpcSend`: a timed wait cannot know its result when it parks, so its parked frame
    /// carries a fail-closed provisional and the terminal claim — a wake or the timeout — parks the
    /// real one here. Validated against `futex_wait_generation`.
    FutexWait,
    /// SCHED-TIME-FOUNDATION1 C — a `ClockNanosleep` (NR 20) cycle. Like a timed `FutexWait` its
    /// parked frame carries a fail-closed provisional, and its one terminal owner (the deadline)
    /// parks the result here: success, `ret0 = 0`. It shares the futex waiter table, so it is
    /// validated against the same `futex_wait_generation`, and it is consumed by every boundary
    /// that consumes a `FutexWait` completion (one blocked cycle at a time: never both).
    Sleep,
}

impl BlockedSyscallClass {
    /// Stable slug for markers/telemetry.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::IpcRecv => "ipc_recv",
            Self::IpcSend => "ipc_send",
            Self::FutexWait => "futex_wait",
            Self::Sleep => "sleep",
        }
    }
}

impl BlockedSyscallCompletion {
    /// FUTEX-TIME1 — the `ret0` a SUCCESSFUL completion of this class returns (`result == 0`):
    /// `1` for a timed `FutexWait` that a wake won (`Ok(true)`), `0` for a send. An error
    /// completion returns `result` in the error lane on every class.
    #[must_use]
    pub const fn success_ret0(&self) -> usize {
        match self.syscall_class {
            BlockedSyscallClass::FutexWait => 1,
            BlockedSyscallClass::IpcRecv
            | BlockedSyscallClass::IpcSend
            | BlockedSyscallClass::Sleep => 0,
        }
    }

    /// FUTEX-TIME1 — the value the result register (`a0` / `x0` / `rax`) holds after this
    /// completion is encoded: `success_ret0()` on success, the error code otherwise.
    #[must_use]
    pub const fn result_register(&self) -> usize {
        if self.result == 0 {
            self.success_ret0()
        } else {
            self.result as usize
        }
    }

    /// FUTEX-TIME1 — whether the resume boundary that consumes a parked `IpcSend` completion also
    /// consumes this one: the two classes whose result is parked for the resume on EVERY port.
    #[must_use]
    pub const fn consumed_with_send(&self) -> bool {
        matches!(
            self.syscall_class,
            BlockedSyscallClass::IpcSend
                | BlockedSyscallClass::FutexWait
                | BlockedSyscallClass::Sleep
        )
    }
}

/// Stage 200C2C1B — the exact, generation-bearing outcome of a remotely completed blocked
/// syscall. Carries full identity so consumption is unambiguous: the consumer must match
/// the EXACT `{tid, asid}` incarnation AND the `blocked_generation` captured when the
/// caller blocked. Purely internal — this is NOT a public ABI type and adds no syscall.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockedSyscallCompletion {
    /// Which blocked syscall class this completes.
    pub syscall_class: BlockedSyscallClass,
    /// The canonical syscall error code to encode on resume (e.g. `TimedOut`).
    pub result: u64,
    /// The exact caller thread id.
    pub tid: u64,
    /// The exact caller address-space id (a replacement incarnation differs).
    pub asid: Asid,
    /// The block generation captured when the caller blocked; a caller that unblocked and
    /// re-blocked advances this, so a stale completion is refused. Which counter it is
    /// compared against is decided by [`Self::syscall_class`] — see
    /// [`BlockedSyscallCompletion::matches_tcb`].
    pub blocked_generation: u64,
}

/// Canonical 199E-R1D — the TYPED resume state for a user context that was interrupted
/// ASYNCHRONOUSLY, i.e. by a timer interrupt at an arbitrary instruction boundary rather than
/// at a syscall.
///
/// # Why a third resume state exists
///
/// RISC-V previously had exactly two ways to resume a task, and both are *lane* conventions
/// rather than register-file restores:
///
///   * **Fresh/startup** — `a0..a5` carry the startup ABI, `a7` is zeroed. The task has never
///     run, so its `user_gprs` are all zero and mirroring them would clobber the arguments.
///   * **Syscall / blocked-syscall continuation** — `a0`/`a1` carry the syscall result lane,
///     published into both `user_gprs` and the `arg` mirror by `publish_riscv_user_return`.
///
/// Both install `a0..a5` from the argument mirror and force `a7 = 0`, which is correct for a
/// task resuming *from a syscall boundary*, where those registers are either the ABI arguments
/// or dead. It is corruption for a task preempted mid-computation: `a0..a7` are ordinary live
/// registers there, and `a7` in particular is an argument register the RISC-V ABI does not
/// preserve across anything.
///
/// Asynchronous preemption is therefore its OWN state, tagged explicitly. Nothing infers it
/// from zero registers, a PC value, a bare TID or incidental scheduler state — the tag is
/// published by the snapshot and consumed by the resume, exactly once each.
///
/// # Identity
///
/// Modelled on [`BlockedSyscallCompletion`]: a snapshot is only ever restored into the exact
/// `{tid, asid, generation}` incarnation it was taken from. A replacement task that reused the
/// numeric TID always carries a different ASID, and a task preempted twice advances its own
/// generation, so a stale tag can neither resurrect an older register file nor be consumed
/// twice. On any mismatch the resume FAILS CLOSED — it must never fall back to the startup
/// argument rewrite, because that would install a startup ABI over a running computation.
///
/// # Scope: integer registers only
///
/// This state carries the integer register file (`user_gprs`), `sepc` and `sp`, which is the
/// complete architecturally live user state **for every binary this port builds**. RISC-V user
/// targets declare the `lp64d` hard-float ABI and `sstatus.FS` is observed Dirty, so the
/// hardware permits user floating-point; no build in the tree contains a single FP instruction
/// or f-register reference, so no FP state can be live to lose. That is a real latent
/// dependency rather than a closed one — see `riscv64_async_preemption` guard
/// `no_user_floating_point_state_can_be_live`, which fails the moment it stops being true.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AsyncPreemptedContext {
    /// The exact preempted thread id.
    pub tid: u64,
    /// The exact preempted address-space id (a replacement incarnation differs).
    pub asid: Asid,
    /// The preemption generation captured when the snapshot was published. A task preempted
    /// again advances this, so a stale tag cannot restore an older register file.
    pub preempt_generation: u64,
}

impl AsyncPreemptedContext {
    /// The SINGLE source of truth for "is this snapshot still exactly this task's, for the
    /// preemption it was published for?". All three coordinates must agree.
    #[must_use]
    pub fn matches_tcb(&self, tcb: &ThreadControlBlock) -> bool {
        self.tid == tcb.tid.0
            && tcb.asid == Some(self.asid)
            && self.preempt_generation == tcb.async_preempt_generation
    }
}

/// Canonical 199E-R2 — the write-back convention ONE resume boundary must use.
///
/// A resume boundary has exactly three conventions available and they are mutually exclusive.
/// Naming them as a type is what stops a boundary from silently defaulting to the startup lane
/// when it could not establish the async one — the defect this stage repairs, where an
/// asynchronously preempted task was resumed with its own `ecall` arguments reinstalled over a
/// live computation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AsyncResumeClass {
    /// No async tag names this incoming identity. The boundary's existing conventions apply:
    /// a syscall/D2 continuation gets its result lane, a fresh task gets the startup lane.
    Ordinary,
    /// Exactly one valid tag was consumed for this exact incarnation. The boundary MUST restore
    /// the full integer register file verbatim and MUST NOT touch the argument mirror.
    AsyncPreempted,
    /// A tag existed but could not be honoured. It has been cleared so it cannot be retried,
    /// and the boundary falls back to its ordinary conventions. The reason is a stable slug for
    /// the live marker.
    Refused(&'static str),
}

impl AsyncResumeClass {
    /// `true` only for the one class that authorizes a verbatim register-file restore.
    #[must_use]
    pub(crate) fn restores_verbatim(self) -> bool {
        matches!(self, Self::AsyncPreempted)
    }
}

/// Canonical 199E-R2 — THE incoming-identity consumer of an async-preemption tag.
///
/// This is the single implementation both RISC-V resume boundaries reach: the main trap bridge's
/// register write-back and the S-mode-idle timer dispatch. Each gets to it through its own
/// accessor (`SharedKernel::take_async_preempt_for_incoming_split` off the broad lock,
/// `KernelState::take_async_preempt_for_incoming` for the hosted probes), so the two boundaries
/// can never disagree about what `a0..a7` mean.
///
/// # Why the INCOMING identity, and nowhere else
///
/// The tag belongs to the task that was interrupted in U-mode, and it must stay attached to that
/// exact `{tid, asid, preempt_generation}` until that same task is selected as the task being
/// resumed. The previous design consumed it wherever `kernel.current_tid()` happened to be
/// readable — inside the in-lock restore, which on the post-lock dispatch route still names the
/// OUTGOING task. Measured live: 407 tags published, 407 consumed at that seam, and 0 of 187
/// switching write-backs ever saw one, because in every single case the consumed tag named the
/// outgoing task and never the resumed one. The preempted task's authorization was therefore
/// spent without effect and its next ordinary resume reinstalled the stale argument mirror over
/// a live computation.
///
/// So the identity is resolved HERE, at the boundary that actually performs the write-back, from
/// the resume TID and the ASID that boundary is about to activate.
///
/// # Fail-closed
///
/// Every refusal clears the tag and returns [`AsyncResumeClass::Refused`], never
/// [`AsyncResumeClass::Ordinary`] — a caller that cannot tell "there was nothing" from "there was
/// something I could not verify" would silently apply the startup rewrite to a preempted task,
/// which is the whole defect. Refusals are:
///
/// * `unresolved_incoming_asid` — the boundary could not name the incarnation it is resuming
///   into, so no tag can be validated against it;
/// * `identity_mismatch` — the tag, the TCB and the boundary's own resolved ASID do not all
///   agree (a replacement incarnation that reused the numeric TID);
/// * `stale_generation` — the tag names a superseded preemption cycle;
/// * `no_saved_context` — the task carries a tag but no saved instruction pointer, so the
///   context the tag promises does not exist;
/// * `continuation_coexists` — the task holds BOTH an async tag and a parked syscall
///   completion. Those states are mutually exclusive by construction (a tag is published only
///   for a RUNNING task, a completion only for a BLOCKED one), so observing both means the
///   record is ambiguous and neither may silently win.
///
///   QEMU-SMP3 §4: "by construction" holds only for a completion the resume boundary CONSUMES,
///   because consuming it is what ends its life when the blocked task resumes. See
///   [`resume_boundary_consumes`]: RISC-V and x86_64 install a receive's result into the saved
///   context at publication and never consume the `IpcRecv` record, which stays parked as residue
///   after the task has resumed, run past that result and been preempted. Counting it here
///   refused every later preemption of such a task and resumed it through the startup argument
///   lane instead, zeroing `a0..a3` of a live computation — measured on the supervisor (tid 2)
///   in every base boot, and on the QEMU-SMP3 witness's own client. That record is not a
///   continuation on those ports, so only a class the boundary consumes can coexist.
pub(crate) fn classify_and_take_async_resume(
    tcbs: &mut [Option<ThreadControlBlock>],
    incoming_tid: u64,
    incoming_asid: Option<Asid>,
) -> AsyncResumeClass {
    let Some(tcb) = tcbs
        .iter_mut()
        .flatten()
        .find(|tcb| tcb.tid.0 == incoming_tid)
    else {
        return AsyncResumeClass::Ordinary;
    };
    // No tag is the ordinary, overwhelmingly common case, and it is decided BEFORE the identity
    // checks so a boundary that resumes an untagged task with an unresolved ASID is not told a
    // refusal happened when nothing was ever at stake.
    let Some(tag) = tcb.async_preempted else {
        return AsyncResumeClass::Ordinary;
    };
    let Some(expected) = incoming_asid else {
        tcb.async_preempted = None;
        return AsyncResumeClass::Refused("unresolved_incoming_asid");
    };
    // Three-way agreement: the boundary's own resolved incarnation, the TCB's, and the tag's.
    // Checking the boundary's separately is what makes this a resume-identity check rather than
    // a self-consistency check the TCB would always pass.
    if tcb.asid != Some(expected) || tag.asid != expected {
        tcb.async_preempted = None;
        return AsyncResumeClass::Refused("identity_mismatch");
    }
    if !tag.matches_tcb(tcb) {
        tcb.async_preempted = None;
        return AsyncResumeClass::Refused("stale_generation");
    }
    if tcb.user_context.instruction_ptr.0 == 0 {
        tcb.async_preempted = None;
        return AsyncResumeClass::Refused("no_saved_context");
    }
    if tcb
        .pending_syscall_completion
        .is_some_and(|done| resume_boundary_consumes(done.syscall_class))
    {
        tcb.async_preempted = None;
        return AsyncResumeClass::Refused("continuation_coexists");
    }
    tcb.async_preempted = None;
    AsyncResumeClass::AsyncPreempted
}

/// QEMU-SMP3 §4 — does this port's resume boundary CONSUME a parked completion of `class`?
///
/// Exactly the classes [`take_thread_restore_facts`] takes: `IpcSend` everywhere, `IpcRecv` only
/// where [`ThreadRestoreFacts::recv_completion`] is compiled (AArch64, and the reply-timeout oracle
/// build). Only a consumed record is a continuation that could compete with an async tag; one the
/// port never consumes has already been encoded into the saved context at publication.
pub(crate) const fn resume_boundary_consumes(class: BlockedSyscallClass) -> bool {
    match class {
        BlockedSyscallClass::IpcSend => true,
        // FUTEX-TIME1: a timed FutexWait's result is consumed by the same boundaries, everywhere.
        BlockedSyscallClass::FutexWait => true,
        // SCHED-TIME-FOUNDATION1 C: a sleep's result is consumed exactly where a timed wait's is.
        BlockedSyscallClass::Sleep => true,
        BlockedSyscallClass::IpcRecv => {
            cfg!(any(
                feature = "ipc-reply-timeout-oracle-core",
                target_arch = "aarch64"
            ))
        }
    }
}

/// Canonical 199E-R2 — CANCEL a staged snapshot without consuming it as an authorization.
///
/// A snapshot is staged at trap entry, before the scheduler has decided anything. When the trap
/// then returns to the SAME task through the original hardware frame, no register write-back
/// happens at all and the snapshot describes an instant the task has already run past. Leaving
/// the tag in place would let a much later resume restore that stale register file, so the
/// boundary cancels it exactly there.
///
/// Returns `true` when a tag was actually cleared, so the caller can emit a bounded live marker
/// and so repeated no-switch ticks are observably not accumulating snapshots.
pub(crate) fn cancel_async_resume(tcbs: &mut [Option<ThreadControlBlock>], tid: u64) -> bool {
    tcbs.iter_mut()
        .flatten()
        .find(|tcb| tcb.tid.0 == tid)
        .is_some_and(|tcb| tcb.async_preempted.take().is_some())
}

/// Canonical 199E-R1D — PUBLISH an asynchronous-preemption snapshot for `tid`.
///
/// The one implementation both snapshot owners reach: `KernelState::snapshot_async_preempted_current`
/// (broad, keyed on `current_tid()`) and `SharedKernel::snapshot_async_preempted_split` (rank 2,
/// keyed on an identity the caller authenticated). U9-TIMER1 needed the second: the RISC-V bridge
/// takes its snapshot INSIDE the broad handler, strictly before the scheduler tick that can
/// yield, and the converted preempting timer runs entirely before that lock is taken — so on the
/// converted route nothing published a tag, and the resume fell back to the STARTUP argument lane
/// over a live computation. Extracting rather than adding a second copy is what keeps the two
/// boundaries unable to disagree about what `a0..a7` mean.
///
/// Ordering is the whole safety argument and it is enforced here rather than by the caller: the
/// context is written FIRST and the tag published LAST, so a tag can never be observed pointing at
/// a half-written register file.
///
/// **The syscall-argument mirror is PRESERVED, not overwritten.** `UserRegisterContext` carries
/// two mirrors: `user_gprs` (the raw register file, which the asynchronous resume reads) and
/// `arg0..arg5` (the decoded syscall lane, which the ORDINARY resume arms — fresh startup and
/// syscall/D2 continuation — treat as authoritative for `a0..a5`). Capturing a timer frame
/// wholesale writes both, and an interrupted task's mid-computation `a0` would then be installed
/// as a syscall result by any later ordinary resume.
///
/// Returns `false` and publishes NOTHING for the idle/kernel identity (tid 0), for a task with no
/// TCB or no ASID — the exact-incarnation check the tag depends on cannot be formed without one —
/// or when the preemption counter is exhausted. Every refusal is fail-closed: the previous tag, if
/// any, is left untouched and no partial state is written.
pub(crate) fn publish_async_preempt_snapshot(
    tcbs: &mut [Option<ThreadControlBlock>],
    tid: u64,
    captured: UserRegisterContext,
) -> bool {
    // tid 0 is the idle/kernel identity: it never returns to U-mode through a saved user
    // context, so there is nothing to preserve and a tag would be meaningless.
    if tid == 0 {
        return false;
    }
    let Some(tcb) = tcbs.iter_mut().flatten().find(|tcb| tcb.tid.0 == tid) else {
        return false;
    };
    let Some(asid) = tcb.asid else {
        return false;
    };
    // `checked_add`: an exhausted counter refuses rather than wrapping into a value an ancient
    // tag could match.
    let Some(next_generation) = tcb.async_preempt_generation.checked_add(1) else {
        return false;
    };
    let preserved_syscall_lane = (
        tcb.user_context.arg0,
        tcb.user_context.arg1,
        tcb.user_context.arg2,
        tcb.user_context.arg3,
        tcb.user_context.arg4,
        tcb.user_context.arg5,
    );
    tcb.user_context = captured;
    tcb.user_context.arg0 = preserved_syscall_lane.0;
    tcb.user_context.arg1 = preserved_syscall_lane.1;
    tcb.user_context.arg2 = preserved_syscall_lane.2;
    tcb.user_context.arg3 = preserved_syscall_lane.3;
    tcb.user_context.arg4 = preserved_syscall_lane.4;
    tcb.user_context.arg5 = preserved_syscall_lane.5;
    tcb.async_preempt_generation = next_generation;
    // … tag LAST, so it can never name a half-written register file.
    tcb.async_preempted = Some(AsyncPreemptedContext {
        tid,
        asid,
        preempt_generation: next_generation,
    });
    true
}

/// U3 (canonical 203C) — THE rank-2 read of one incarnation's saved user context together with
/// its pending TLS-restore request.
///
/// Both storages live in the task domain, so taking them in ONE acquisition is what stops the
/// context and the TLS request from straddling a lock boundary. Extracted so the token-keyed
/// post-lock dispatch seam and the identity-keyed post-exit restore transaction share one
/// implementation rather than each carrying its own copy of the take.
///
/// `expect_asid` is the caller's own resolved incarnation:
///
/// * `Some(asid)` — the TCB's ASID must still equal it, so a replacement incarnation that reused
///   the numeric TID reads as absent rather than having ITS context copied out;
/// * `None` — resolve by TID alone, which is what an in-lock caller that already read
///   `current_tid()` under the same guard needs.
///
/// Returns `None` when no such incarnation exists (nothing is taken). The TLS request is taken at
/// most once: the slot is emptied here, exactly as `take_tls_restore_request` empties it.
/// AP-SCHED4 §B — the TLS lane one resume applies, from the thread's recorded base and whether a
/// restore request was pending (the request is consumed either way).
///
/// x86_64 keeps NO FS base in the saved user context: GS.base is the kernel's per-CPU record in
/// every ring and FSGSBASE is off, so ring 3 cannot change its FS base, and the trap path never
/// saves it. The recorded base IS the thread's TLS there, and EVERY resume installs it: a resume
/// that installed nothing would run the thread on the FS base of whichever thread this CPU ran
/// last (or 0). On the other ports the TLS register travels with the saved context (RISC-V `tp`
/// is a GPR; AArch64 saves `TPIDR_EL0`), and only a pending request — spawn, fork — installs the
/// recorded base.
pub(crate) const fn resume_tls_lane(recorded: Option<usize>, pending: bool) -> Option<usize> {
    if pending || cfg!(target_arch = "x86_64") {
        recorded
    } else {
        None
    }
}

pub(crate) fn read_user_context_and_take_tls(
    tcbs: &[Option<ThreadControlBlock>],
    tls_pending: &mut [Option<ThreadId>],
    tid: u64,
    expect_asid: Option<Asid>,
) -> Option<(UserRegisterContext, Option<usize>)> {
    if tid == 0 {
        return None;
    }
    let tcb = tcbs
        .iter()
        .flatten()
        .find(|t| t.tid.0 == tid && expect_asid.is_none_or(|a| t.asid == Some(a)))?;
    let context = tcb.user_context;
    let tls_base = tcb.tls_ptr.map(|ptr| ptr.0 as usize);
    let pending = tls_pending
        .iter()
        .position(|slot| slot.is_some_and(|pending_tid| pending_tid.0 == tid));
    if let Some(idx) = pending {
        tls_pending[idx] = None;
    }
    let tls = resume_tls_lane(tls_base, pending.is_some());
    Some((context, tls))
}

/// U6 §2 / U3 (canonical 203C) — THE class-scoped consume of one incarnation's parked
/// blocked-syscall completion.
///
/// Extracted verbatim from `KernelState::take_blocked_syscall_completion_of_class` so the in-lock
/// resume boundary and the off-lock post-exit restore transaction cannot drift apart: the class is
/// checked FIRST and a non-matching entry is left parked, the entry is TAKEN either way within the
/// requested class (a stale one must never linger to be seen by a later block), it is RETURNED only
/// on an exact `{tid, asid, generation}` match, and an exact take clears the residue belonging to
/// that completion alone.
///
/// `expect_asid` has the same meaning as in [`read_user_context_and_take_tls`]: `None` resolves by
/// TID alone (the in-lock caller), `Some(asid)` additionally requires the exact incarnation, so a
/// replacement task's parked completion is neither taken nor consumed.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn take_blocked_syscall_completion_for(
    tcbs: &mut [Option<ThreadControlBlock>],
    tid: u64,
    expect_asid: Option<Asid>,
    class: BlockedSyscallClass,
) -> Option<BlockedSyscallCompletion> {
    let tcb = tcbs
        .iter_mut()
        .flatten()
        .find(|t| t.tid.0 == tid && expect_asid.is_none_or(|a| t.asid == Some(a)))?;
    let pending = tcb.pending_syscall_completion?;
    // Not this consumer's class: leave it parked for the consumer that owns it.
    if pending.syscall_class != class {
        return None;
    }
    // Exact identity: same incarnation AND the class's own generation at block time.
    let exact = pending.matches_tcb(tcb);
    // Take it either way — a stale entry must not linger to be seen by a later block.
    tcb.pending_syscall_completion = None;
    if !exact {
        return None;
    }
    // Clear the residue that belongs to THIS completion only (the deadline + token were already
    // retired by the completion transaction; this drops the consumed flag).
    tcb.ipc_timeout_fired = false;
    tcb.blocked_recv_state = None;
    tcb.claimed_recv_generation = None;
    Some(pending)
}

/// U3 (canonical 203C) — every task-owned fact ONE resume boundary needs, taken coherently under
/// the rank-2 task lock and carried out of it by value.
///
/// This is the split-domain equivalent of the reads and takes the in-lock AArch64 restore performs
/// while holding the broad lock. Separating the facts from the frame writes is what lets the
/// writes happen with every domain lock released, while the writer itself stays singular: both the
/// in-lock and the post-exit boundary build this and hand it to the same frame writer.
///
/// Every field is an observation or a CONSUMPTION of ONE incarnation at ONE instant. The two
/// completion fields are takes: once built, this value is the only remaining copy, so the boundary
/// that holds it must encode it or lose it.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ThreadRestoreFacts {
    /// The exact incarnation these facts belong to.
    pub(crate) tid: u64,
    /// QEMU-SMP1-ACCEPTANCE §1 — the address space of the TCB `context` was read from, in the
    /// same acquisition: with `tid`, the owner of the continuation these facts restore.
    pub(crate) asid: Option<Asid>,
    /// The saved user register context to apply to the frame.
    pub(crate) context: UserRegisterContext,
    /// The TLS base to place in the TLS lane, `None` when no restore was pending.
    pub(crate) tls: Option<usize>,
    /// The consumed `IpcSend` completion, if one was parked and exact.
    pub(crate) send_completion: Option<BlockedSyscallCompletion>,
    /// The consumed `IpcRecv` completion, if one was parked and exact.
    ///
    /// 199E-A64RC: taken whenever the oracle feature is on (as before) OR the build is AArch64
    /// (new, and the point of this change). The producer parks this record on every build, but
    /// only AArch64 needs to consume it: x86_64 and RISC-V install an equivalent saved result at
    /// publication time, so for them the take is a pure side effect — it clears the record,
    /// `ipc_timeout_fired` and `blocked_recv_state`. Widening it to those ports unconditionally
    /// changed their server-death sequencing, so the scope is exactly AArch64 plus the pre-existing
    /// feature build and nothing else.
    #[cfg(any(feature = "ipc-reply-timeout-oracle-core", target_arch = "aarch64"))]
    pub(crate) recv_completion: Option<BlockedSyscallCompletion>,
}

/// U3 (canonical 203C) — build [`ThreadRestoreFacts`] for `tid` from ONE rank-2 acquisition.
///
/// The order of the takes is the in-lock boundary's order, fact for fact: context and TLS first,
/// then the `IpcSend` completion, then (where compiled) the `IpcRecv` one. None of the takes reads
/// the frame, so performing them all before any frame write is behaviour-preserving.
///
/// `None` means there is no such incarnation and NOTHING was taken.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn take_thread_restore_facts(
    tcbs: &mut [Option<ThreadControlBlock>],
    tls_pending: &mut [Option<ThreadId>],
    tid: u64,
    expect_asid: Option<Asid>,
) -> Option<ThreadRestoreFacts> {
    let (context, tls) = read_user_context_and_take_tls(tcbs, tls_pending, tid, expect_asid)?;
    // The TCB the context came from, resolved by the same predicate under the same guard.
    let asid = tcbs
        .iter()
        .flatten()
        .find(|t| t.tid.0 == tid && expect_asid.is_none_or(|a| t.asid == Some(a)))
        .and_then(|t| t.asid);
    // FUTEX-TIME1: the timed-FutexWait completion travels in the same field — the two classes
    // are consumed by the same boundaries, never coexist (one blocked cycle at a time), and are
    // encoded by the class's own `result_register`.
    let send_completion =
        take_blocked_syscall_completion_for(tcbs, tid, expect_asid, BlockedSyscallClass::IpcSend);
    let send_completion = send_completion
        .or_else(|| {
            take_blocked_syscall_completion_for(
                tcbs,
                tid,
                expect_asid,
                BlockedSyscallClass::FutexWait,
            )
        })
        .or_else(|| {
            take_blocked_syscall_completion_for(tcbs, tid, expect_asid, BlockedSyscallClass::Sleep)
        });
    #[cfg(any(feature = "ipc-reply-timeout-oracle-core", target_arch = "aarch64"))]
    let recv_completion =
        take_blocked_syscall_completion_for(tcbs, tid, expect_asid, BlockedSyscallClass::IpcRecv);
    Some(ThreadRestoreFacts {
        tid,
        asid,
        context,
        tls,
        send_completion,
        #[cfg(any(feature = "ipc-reply-timeout-oracle-core", target_arch = "aarch64"))]
        recv_completion,
    })
}

impl BlockedSyscallCompletion {
    /// U6 §2 — the SINGLE source of truth for "is this parked completion still exactly this
    /// task's, for the cycle it was published for?".
    ///
    /// Three coordinates must all agree, and the third is CLASS-DISPATCHED: a completion
    /// published for a blocked send is validated against `blocked_send_generation`, one
    /// published for a blocked receive against `blocked_recv_generation`. Comparing a send
    /// completion against the receive counter (or vice versa) is exactly the conflation the
    /// separate counters exist to prevent, so the choice is made here rather than at each
    /// consumer.
    #[must_use]
    pub fn matches_tcb(&self, tcb: &ThreadControlBlock) -> bool {
        let live_generation = match self.syscall_class {
            BlockedSyscallClass::IpcRecv => tcb.blocked_recv_generation,
            BlockedSyscallClass::IpcSend => tcb.blocked_send_generation,
            BlockedSyscallClass::FutexWait | BlockedSyscallClass::Sleep => {
                tcb.futex_wait_generation
            }
        };
        self.tid == tcb.tid.0
            && tcb.asid == Some(self.asid)
            && live_generation == self.blocked_generation
    }
}

/// SCHED-LOCK2A — the next incarnation stamp. Starts at 1: 0 is the "no incarnation" of TID 0
/// (the idle/supervisor sentinel, which has no TCB) and of anonymous reservations.
static NEXT_INCARNATION: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

fn next_incarnation() -> u64 {
    NEXT_INCARNATION.fetch_add(1, core::sync::atomic::Ordering::Relaxed)
}

impl ThreadControlBlock {
    /// Stage 200C2C2C-R2A — the CANONICAL publication of a completed blocked syscall's user-visible
    /// return registers into this task's saved continuation (RISC-V).
    ///
    /// ## Why two stores exist
    ///
    /// [`UserRegisterContext`] keeps two mirrors of the same userspace state: `user_gprs` (the raw
    /// register file) and `arg0..arg5` (the decoded syscall-argument lanes). They are populated
    /// together by `TrapFrame::capture_user_context` (frame → TCB) and restored together by
    /// `TrapFrame::apply_user_context` (TCB → frame), so on entry they agree. They are NOT
    /// redundant: the argument lanes are what the RISC-V syscall ABI import/restore path treats as
    /// authoritative for a resumed continuation, which is why publishing a completed result into
    /// only ONE of them lets the resume reconstruct `a0` from the other, stale mirror. That is
    /// exactly the proven defect: a timed-out receive published `a0 = 9` into the register mirror
    /// while the argument mirror still held the original endpoint capability, and userspace
    /// observed `a0 = 65540` — its own stale argument — instead of the result.
    ///
    /// This helper owns that mirror synchronization so no completion path has to know about it.
    /// It performs no user-memory copy, takes no lock, and must be called BEFORE the task is
    /// enqueued (the result must already be visible when the scheduler can dispatch it).
    ///
    /// `error` is the canonical `SyscallError` code (`0` = success). Only the RISC-V result lanes
    /// (`a0`/`a1` and their argument mirrors) are touched; every other saved register, `sepc`,
    /// `sstatus`, `satp`, `sp` and `tp` are left exactly as the continuation saved them.
    #[cfg(target_arch = "riscv64")]
    pub fn publish_riscv_user_return(&mut self, ret0: usize, ret1: usize, error: usize) {
        // RISC-V syscall ABI: a0 carries the error code when non-zero, otherwise ret0; a1 carries
        // ret1. `a0` is `user_gprs[10]`, `a1` is `user_gprs[11]`.
        let a0 = if error != 0 { error } else { ret0 };
        let a1 = if error != 0 { 0 } else { ret1 };
        self.user_context.user_gprs[10] = a0;
        self.user_context.user_gprs[11] = a1;
        // The argument-lane mirror MUST be published in the same operation, or the resume can
        // reconstruct a stale `a0` from it (the proven defect above).
        self.user_context.arg0 = a0;
        self.user_context.arg1 = a1;
    }

    /// Hosted mirror of [`Self::publish_riscv_user_return`] so the publication contract is
    /// testable on any host. Same lane semantics; compiled when not targeting RISC-V.
    #[cfg(not(target_arch = "riscv64"))]
    pub fn publish_riscv_user_return(&mut self, ret0: usize, ret1: usize, error: usize) {
        let a0 = if error != 0 { error } else { ret0 };
        let a1 = if error != 0 { 0 } else { ret1 };
        self.user_context.user_gprs[10] = a0;
        self.user_context.user_gprs[11] = a1;
        self.user_context.arg0 = a0;
        self.user_context.arg1 = a1;
    }

    pub fn new(tid: ThreadId, asid: Option<Asid>) -> Self {
        let incarnation = next_incarnation();
        Self {
            incarnation,
            process_incarnation: incarnation,
            sched_priority: None,
            sched_priority_sealed: false,
            sched_budget: None,
            tid,
            thread_group_id: ThreadGroupId(tid.0),
            status: TaskStatus::Runnable,
            asid,
            tls_ptr: None,
            user_entry: None,
            user_stack_top: None,
            user_context: UserRegisterContext::default(),
            user_fpu: crate::kernel::user_fpu::UserFpuState::initial(),
            detach_state: ThreadDetachState::Joinable,
            fault_policy_override: None,
            restart: RestartState::default(),
            kernel_context: KernelExecutionContext::default(),
            cpu_affinity: None,
            ipc_timeout_deadline: None,
            ipc_timeout_fired: false,
            blocked_recv_state: None,
            claimed_recv_generation: None,
            queued_wake_owed: None,
            reply_timeout_token: None,
            reply_timeout_clock: crate::kernel::deadline_token::ReplyDeadlineClock::ProductionTick,
            server_reply_link: None,
            blocked_recv_generation: 0,
            first_resume_consumed: false,
            blocked_send_generation: 0,
            futex_wait_generation: 0,
            pending_syscall_completion: None,
            async_preempted: None,
            async_preempt_generation: 0,
            spawn_reservation: None,
        }
    }

    /// Stage 199D-WA3B: a NON-LIVE spawn reservation.
    ///
    /// Deliberately a separate constructor from [`Self::new`]: ordinary registration must not
    /// silently acquire spawn-reservation semantics, and a reservation must not silently be an
    /// ordinary live task. The only difference is the status and the reservation record — every
    /// other field is the same default, so the pre-spawn provisioning bootstrap needs
    /// (CNode/process association, class, kernel stack and kernel context) works unchanged.
    pub fn reserved(tid: ThreadId, reservation: SpawnReservation) -> Self {
        let mut tcb = Self::new(tid, None);
        tcb.status = TaskStatus::Reserved;
        // Stage 199D-WA3B PROCESS IDENTITY: `task_cnode` resolves a task's CNode through
        // `thread_group_id`, so the reserved TCB must carry the OWNING PROCESS identity from the
        // moment it exists — otherwise the pre-spawn capability grants this whole protocol exists
        // to preserve would resolve to the wrong CNode. Storing `process_pid` in the reservation
        // record alone would leave the two inconsistent.
        tcb.thread_group_id = ThreadGroupId(reservation.process_pid);
        tcb.spawn_reservation = Some(reservation);
        tcb
    }

    /// Stage 199D-WA3B: is this TCB a non-live spawn reservation?
    ///
    /// The single predicate every scheduler / wake / waiter path uses, so "reserved" cannot come
    /// to mean two different things in two different places.
    pub fn is_spawn_reservation(&self) -> bool {
        matches!(self.status, TaskStatus::Reserved)
    }
}

/// VFS-CORRECT1C — does a thread in `status` still count toward its process's session (NR 21
/// op 1)? Exited, dead, faulted and bare-reservation threads do not.
pub(crate) const fn session_thread_is_live(status: TaskStatus) -> bool {
    !matches!(
        status,
        TaskStatus::Exited(_) | TaskStatus::Dead | TaskStatus::Faulted | TaskStatus::Reserved
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_status_variants_construct() {
        let _ = TaskStatus::Runnable;
        let _ = TaskStatus::Running;
        let _ = TaskStatus::Blocked(WaitReason::Poll);
        let _ = TaskStatus::Blocked(WaitReason::Futex(
            crate::kernel::boot::futex::FutexWaitToken {
                slot: 0,
                generation: 0,
            },
        ));
        let _ = TaskStatus::Blocked(WaitReason::Join(ThreadId(7)));
        let _ = TaskStatus::Faulted;
        let _ = TaskStatus::Exited(0);
        let _ = TaskStatus::Dead;
    }

    #[test]
    fn tcb_constructor_uses_typed_fields() {
        let mut tcb = ThreadControlBlock::new(ThreadId(7), Some(Asid(1)));
        tcb.tls_ptr = Some(VirtAddr(0xDEAD_BEEF));
        tcb.user_entry = Some(VirtAddr(0x4000));
        tcb.user_stack_top = Some(VirtAddr(0x8000));
        tcb.user_context = UserRegisterContext {
            instruction_ptr: VirtAddr(0x4000),
            stack_ptr: VirtAddr(0x8000),
            user_gprs: [0; 32],
            user_status: 0,
            arg0: 1,
            arg1: 2,
            arg2: 3,
            arg3: 4,
            arg4: 5,
            arg5: 6,
        };
        tcb.fault_policy_override = Some(FaultPolicy::KillTask);
        tcb.restart = RestartState {
            token: Some(RestartToken(9)),
        };
        tcb.kernel_context.stack_base = Some(VirtAddr(0x9000));
        tcb.kernel_context.stack_top = Some(VirtAddr(0xA000));
        tcb.kernel_context.frame.set_stack_ptr(0x9FF0);
        tcb.kernel_context.frame.set_instruction_ptr(0x1234);
        tcb.kernel_context.initialized = true;
        tcb.kernel_context.owns_stack = true;

        assert_eq!(tcb.tid, ThreadId(7));
        assert_eq!(tcb.restart.token, Some(RestartToken(9)));
        assert_eq!(tcb.thread_group_id, ThreadGroupId(7));
        assert_eq!(tcb.tls_ptr, Some(VirtAddr(0xDEAD_BEEF)));
        assert_eq!(tcb.user_context.instruction_ptr, VirtAddr(0x4000));
        assert_eq!(tcb.detach_state, ThreadDetachState::Joinable);
        assert_eq!(tcb.status, TaskStatus::Runnable);
        assert_eq!(tcb.kernel_context.stack_top, Some(VirtAddr(0xA000)));
        assert_eq!(tcb.kernel_context.frame.stack_ptr(), 0x9FF0);
        assert_eq!(tcb.kernel_context.frame.instruction_ptr(), 0x1234);
        assert!(tcb.kernel_context.initialized);
        assert!(tcb.kernel_context.owns_stack);
    }

    // ── 199E-A64RC — the blocked-completion take, now production-live on AArch64 ──────────────
    //
    // These exercise the arch-neutral decision the AArch64 resume boundaries depend on. Before
    // 199E-A64RC only the `IpcSend` class reached it in a default build; the `IpcRecv` consumer
    // was compiled behind `ipc-reply-timeout-oracle-core`, so production parked a completion the
    // AArch64 return path could never apply and the argument mirror handed the receive's own
    // arguments back to userspace as a result.

    fn parked(
        tid: u64,
        asid: u16,
        class: BlockedSyscallClass,
        generation: u64,
        result: u64,
    ) -> ThreadControlBlock {
        let mut tcb = ThreadControlBlock::new(ThreadId(tid), Some(Asid(asid)));
        tcb.blocked_recv_generation = generation;
        tcb.blocked_send_generation = generation;
        tcb.pending_syscall_completion = Some(BlockedSyscallCompletion {
            syscall_class: class,
            result,
            tid,
            asid: Asid(asid),
            blocked_generation: generation,
        });
        tcb
    }

    #[test]
    fn a64rc_recv_completion_is_returned_once_and_only_once() {
        let mut tcbs = [Some(parked(2, 1, BlockedSyscallClass::IpcRecv, 4, 5))];
        let first = take_blocked_syscall_completion_for(
            &mut tcbs,
            2,
            Some(Asid(1)),
            BlockedSyscallClass::IpcRecv,
        );
        assert_eq!(
            first.map(|c| c.result),
            Some(5),
            "the exact completion is returned"
        );
        // There is one slot and it was emptied, so a second resume can never re-apply it.
        let second = take_blocked_syscall_completion_for(
            &mut tcbs,
            2,
            Some(Asid(1)),
            BlockedSyscallClass::IpcRecv,
        );
        assert!(second.is_none(), "consumed exactly once");
    }

    #[test]
    fn a64rc_a_replacement_incarnation_never_sees_the_completion() {
        // Wrong ASID: a replacement that reused the numeric TID is a DIFFERENT incarnation, so
        // the lookup itself refuses and the entry stays parked for the task it actually belongs
        // to. Nothing of another incarnation's result can reach this resume.
        let mut tcbs = [Some(parked(2, 1, BlockedSyscallClass::IpcRecv, 4, 5))];
        let got = take_blocked_syscall_completion_for(
            &mut tcbs,
            2,
            Some(Asid(9)),
            BlockedSyscallClass::IpcRecv,
        );
        assert!(got.is_none(), "a mismatched incarnation is refused");
        assert!(
            tcbs[0]
                .as_ref()
                .expect("tcb")
                .pending_syscall_completion
                .is_some(),
            "the entry stays parked — it belongs to the real incarnation, not this lookup"
        );
    }

    #[test]
    fn a64rc_a_stale_generation_is_taken_and_refused_never_applied() {
        // Same incarnation, but the task blocked AGAIN since publication, so the parked result
        // describes an earlier block. It must not be applied — and it must not linger either, or
        // the next block would trip over it.
        let mut tcbs = [Some(parked(2, 1, BlockedSyscallClass::IpcRecv, 4, 5))];
        tcbs[0].as_mut().expect("tcb").blocked_recv_generation = 7;
        let got = take_blocked_syscall_completion_for(
            &mut tcbs,
            2,
            Some(Asid(1)),
            BlockedSyscallClass::IpcRecv,
        );
        assert!(
            got.is_none(),
            "a stale generation is refused, not downgraded"
        );
        assert!(
            tcbs[0]
                .as_ref()
                .expect("tcb")
                .pending_syscall_completion
                .is_none(),
            "a refused stale entry is still taken, never left to linger"
        );
    }

    #[test]
    fn a64rc_the_two_classes_never_consume_each_other() {
        // Both AArch64 boundaries run the send take and the recv take back to back. A parked
        // entry of one class must be invisible to the other's take, or whichever ran first would
        // discard the other's completion.
        let mut tcbs = [Some(parked(2, 1, BlockedSyscallClass::IpcRecv, 4, 5))];
        let wrong = take_blocked_syscall_completion_for(
            &mut tcbs,
            2,
            Some(Asid(1)),
            BlockedSyscallClass::IpcSend,
        );
        assert!(wrong.is_none(), "the send take does not see a recv entry");
        let right = take_blocked_syscall_completion_for(
            &mut tcbs,
            2,
            Some(Asid(1)),
            BlockedSyscallClass::IpcRecv,
        );
        assert_eq!(
            right.map(|c| c.result),
            Some(5),
            "the recv entry survived the other class's take"
        );
    }

    #[test]
    fn a64rc_absent_completion_leaves_the_argument_mirror_alone() {
        // No parked entry: the take reports nothing, so the resume boundary falls through to the
        // legitimate argument/startup mirror rather than encoding a fabricated result.
        let mut tcbs = [Some(ThreadControlBlock::new(ThreadId(2), Some(Asid(1))))];
        for class in [BlockedSyscallClass::IpcRecv, BlockedSyscallClass::IpcSend] {
            assert!(
                take_blocked_syscall_completion_for(&mut tcbs, 2, Some(Asid(1)), class).is_none()
            );
        }
    }

    #[test]
    fn tcb_constructor_preserves_large_tid_for_thread_group() {
        let tid = ThreadId(70_000);
        let tcb = ThreadControlBlock::new(tid, None);

        assert_eq!(tcb.thread_group_id, ThreadGroupId(70_000));
    }
}
