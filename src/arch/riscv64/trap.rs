// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

use crate::arch::trap::{FaultAccess, FaultInfo, TrapEvent};
use crate::kernel::boot::{FaultBookkeepingMode, KernelState, TrapHandleError};
use crate::kernel::scheduler::{CpuId, MAX_CPUS};
use crate::kernel::trapframe::TrapFrame;
use crate::kernel::vm::VirtAddr;
// Stage 199D-WA3A-R2-SEAL (item E): every dispatch-mark consumer in this file matches all five
// outcomes explicitly; `RefusedTorn` reaches `dispatch_torn_fatal` and never returns.
use crate::runtime::{DispatchMarkOutcome as Mark, dispatch_torn_fatal};
use core::sync::atomic::{AtomicUsize, Ordering};

const INTERRUPT_BIT: usize = 1usize << (usize::BITS as usize - 1);
const SCAUSE_EXCEPTION_MASK: usize = !INTERRUPT_BIT;

const EXC_ILLEGAL_INSTRUCTION: usize = 2;
const EXC_USER_ECALL: usize = 8;
/// U9-PAGEFAULT1 — RV privileged spec, `scause` 12. An instruction FETCH that faulted, which is a
/// page fault exactly as loads (13) and stores (15) are.
///
/// It was absent from this decoder, so an instruction page fault reached `TrapEvent::Unknown` and
/// was reported as an unrecognized trap rather than entering the PageFault family at all — a gap
/// upstream of every routing decision, and one neither other port has (x86_64 reports it through
/// error-code bit 4, AArch64 through `ESR_EC_IABT_*`).
const EXC_INSTRUCTION_PAGE_FAULT: usize = 12;
const EXC_LOAD_PAGE_FAULT: usize = 13;
const EXC_STORE_PAGE_FAULT: usize = 15;

const IRQ_SUPERVISOR_TIMER: usize = 5;
const IRQ_SUPERVISOR_EXTERNAL: usize = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Riscv64TrapContext {
    pub scause: usize,
    pub stval: usize,
    /// BL2-a — the trapping instruction's address (`sepc`), as the entry owner read it.
    ///
    /// An illegal-instruction exception's `stval` holds the instruction BITS (or zero), not its
    /// address, so the fault address a user-instruction fault reports must come from here. Zero
    /// where no instruction trapped (the constructors below, used for interrupts and tests).
    pub epc: usize,
    /// U9-IRQ-FINAL §1 — the PLIC claim this trap read, once, at its entry owner.
    ///
    /// `None` means no claim was attempted, which is the right answer for every trap that is not
    /// a supervisor external interrupt. It is deliberately a CARRIED value rather than something
    /// a decoder can produce: reading the claim register dequeues a source and marks it in
    /// flight, and `decode_trap_context` runs several times per trap.
    pub external_claim: Option<crate::arch::external_irq_claim::PlicClaim>,
    /// QEMU-SMP3 — the supervisor software interrupt this trap's entry owner consumed (SSIP
    /// cleared, then the mailbox swapped), once. `None` for every other trap. Carried for the same
    /// reason as the claim: the consumption is destructive and the decoder runs several times.
    pub software_interrupt: Option<crate::arch::riscv64::ipi::IpiArrival>,
    /// BL4a — this trap's entry owner accepted it at this CPU's ARMED IDLE BOUNDARY: an S-origin
    /// interrupt whose acceptance predicate required the per-CPU latch that only an idle arrival
    /// (`reestablish_idle_boundary`) arms. It is the authentication the timer route's queued-work
    /// settlement needs, carried in with the trap because an S-origin timer constructs its user
    /// return rather than redirecting a kernel frame the bridge could authenticate afterwards.
    /// `false` for every U-origin trap.
    pub idle_boundary: bool,
}

impl Riscv64TrapContext {
    /// A trap that is neither a supervisor external nor a software interrupt, so nothing was
    /// claimed or consumed, and that was not taken at the idle boundary.
    pub fn exception(scause: usize, stval: usize) -> Self {
        Self {
            scause,
            stval,
            epc: 0,
            external_claim: None,
            software_interrupt: None,
            idle_boundary: false,
        }
    }

    /// BL4a — the S-origin supervisor TIMER accepted at the armed idle boundary.
    pub fn idle_boundary_timer(scause: usize, stval: usize) -> Self {
        Self {
            idle_boundary: true,
            ..Self::exception(scause, stval)
        }
    }
}

/// Stage 197B: why the RISC-V trap wrapper decided to enter the kernel idle terminal. Idle is a
/// FIRST-CLASS SUCCESS outcome (not an error and not an `Err(Internal)` sentinel), tagged with an
/// explicit provenance so a genuine internal failure can never be mistaken for intentional idle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiscvIdleReason {
    /// The default-on FutexWait queue-advancing drain found no runnable incoming task while the
    /// outgoing caller stays `Blocked(Futex)` — the retired-class post-lock idle outcome.
    FutexWaitNoIncoming,
    /// Stage 198A1/198B: a canonical BLOCKING IPC syscall (IpcRecv / IpcCall / IpcSend) blocked the
    /// caller and dispatched away leaving no runnable task. The provenance is AUTHORITATIVE —
    /// published by the arch-neutral blocking seam (`BLOCKED_SYSCALL_IDLE_PROVENANCE`, with the
    /// exact blocking class recorded separately) and consumed here — so idle is a POSITIVE outcome
    /// of a real blocking operation, never inferred from `current == None` + zero-runnable state
    /// alone. (Generalized from the recv-only `BlockedRecvNoRunnable`, since the producer covers all
    /// three blocking IPC syscalls, not recv alone.)
    BlockedIpcNoRunnable,
    /// Stage 200D-0D1: an accepted `ExitCurrentTask` removed the last runnable task. Distinct
    /// from `BlockedIpcNoRunnable` because nothing is blocked — the task is gone — so the
    /// blocking-seam provenance token that branch requires is legitimately absent.
    ExitCurrentTaskNoRunnable,
    /// U9-DISPATCH-CPU1 §2: a post-lock queue-advancing drain ended with NOTHING current because
    /// its selection REFUSED — a stale/offline authority, a queue-neutral mark refusal, or every
    /// runnable candidate refusing the mark.
    ///
    /// Deliberately distinct from all three above, because none of them is true here: the caller
    /// is not blocked, it is not gone, and the runqueue is not necessarily empty. Idling is the
    /// correct SETTLEMENT rather than a claim about the workload — `current` is empty, so there is
    /// nothing to `sret` to — and it is recoverable, because the periodic timer re-dispatches this
    /// CPU. Keeping it separate is what stops a refusal being read later as a real blocking or
    /// exiting outcome; the genuine `Idle` selections keep their own reasons above.
    QueueAdvanceNoIncoming,
    /// U9-RECV-BLOCK2 §2 — a RECOGNIZED receive cleared `current` and could not put the entering
    /// incarnation back, so this trap has no frame to `sret` through.
    ///
    /// Distinct from all four above because none of them describes it: the caller is not blocked
    /// (its block was fully unwound), it is not gone, and no selection refused — nothing was ever
    /// selected. The bridge has already discharged the settlement's obligations before producing
    /// it: the entering incarnation's completed continuation is captured and published, or the
    /// task was already owned by a dispatcher. Idling is therefore the correct landing and is
    /// recoverable — the periodic timer re-dispatches this CPU.
    BlockUnsettled,
}

/// Stage 197B: the explicit, typed result of the RISC-V shared trap-entry wrapper. It replaces the
/// former `Err(Internal)`-shaped idle sentinel: intentional idle is `EnterKernelIdle` (a success),
/// while a genuine internal failure stays on the `Err` channel of
/// `Result<RiscvTrapEntryOutcome, TrapHandleError>` and can never be read as idle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiscvTrapEntryOutcome {
    /// Same-task syscall return (DebugLog / FutexWake split, a normal handled syscall, or a
    /// FutexWait/Yield that did not switch): the trap `sret`s back to the caller.
    ReturnToCurrent,
    /// A post-lock switch drain (FutexWait switch / Yield switch) armed an incoming task's frame +
    /// SATP; the trap `sret`s into the incoming task.
    ReturnToIncoming,
    /// Intentional kernel idle — enter the WFI idle terminal with a typed provenance.
    EnterKernelIdle { reason: RiscvIdleReason },
}

static LAST_RESTORED_TLS_BASE: [AtomicUsize; MAX_CPUS] = [const { AtomicUsize::new(0) }; MAX_CPUS];

pub fn last_restored_tls_base(cpu: CpuId) -> Option<usize> {
    let idx = cpu.0 as usize;
    if idx >= MAX_CPUS {
        return None;
    }
    let value = LAST_RESTORED_TLS_BASE[idx].load(Ordering::Relaxed);
    (value != 0).then_some(value)
}

fn restore_arch_thread_state(
    kernel: &mut KernelState,
    cpu: CpuId,
    frame: Option<&mut TrapFrame>,
) -> Result<(), TrapHandleError> {
    let Some(frame) = frame else {
        return Ok(());
    };
    let tls = kernel
        .resume_current_thread_with_frame(frame)
        .map_err(crate::kernel::syscall::SyscallError::from)
        .map_err(TrapHandleError::Syscall)?;
    // ── Canonical 199E-R2: this seam consumes NO async-preemption tag ────────────────────────
    //
    // It used to. 199E-R1D classified the resume here, keyed on `kernel.current_tid()`, on the
    // reasoning that this is "the point where the exact `{tid, asid, generation}` incarnation is
    // reachable". That reasoning is wrong on the route that matters: this restore runs INSIDE
    // the broad lock, strictly BEFORE the post-lock dispatch publishes the resume identity, so
    // on every switching trap `current` is still the OUTGOING task — the very task the tag
    // belongs to and which is NOT being resumed. Consuming it here therefore spent the
    // preempted task's one authorization on somebody else's write-back and left the real resume
    // with nothing, so the preempted task was reinstalled with its own stale `ecall` arguments
    // over a live computation.
    //
    // Measured live before the repair: 407 tags published, 407 consumed at this seam, 0 of 187
    // switching write-backs authorized, and in 100% of those write-backs the consumed tag named
    // the entering task rather than the resumed one.
    //
    // The single consumer now sits AT each write-back boundary — the main bridge and the
    // S-mode-idle timer dispatch — keyed on the incoming identity that boundary has itself
    // resolved. See `crate::kernel::task::classify_and_take_async_resume`. There is no
    // `KernelState` method that can consume a tag for `current_tid()`, so this shape cannot come
    // back by accident.
    // Stage 200C2C2 — BLOCKED-SYSCALL COMPLETION boundary (RISC-V).
    //
    // Like AArch64, a blocked recv on this port is NEVER re-entered: the boot bridge
    // pre-advances `sepc` by +4 before `handle_trap_entry`, so the TCB captures `sepc+4` and a
    // resumed caller `sret`s to the instruction after its `ecall`. A remotely completed caller
    // therefore cannot receive its result by "returning" from the handler — it consumes the
    // exact parked completion HERE.
    //
    // Placement is deliberate: this runs AFTER `resume_current_thread_with_frame` (whose
    // `apply_user_context` reloads the saved `user_gprs` — the very write that would otherwise
    // clobber a result lane, cf. the Stage 163L a0-zeroing note below), so the canonical result
    // is written LAST and cannot be overwritten by the restored pre-block snapshot. `sepc`,
    // `sstatus`, `satp`/ASID, `sp` and `tp`/TLS are all left exactly as restored — the ecall
    // return address was advanced once, at block time.
    // U6 §8 — the BLOCKED-SEND completion boundary (production-live, no feature gate).
    //
    // Same placement and same reasoning as the reply-timeout boundary below: it runs AFTER
    // `resume_current_thread_with_frame`, whose `apply_user_context` reloads the pre-block
    // `user_gprs` — the very write that would otherwise clobber the result lane — so the
    // canonical result is written LAST. `sepc` is untouched: the bridge pre-advanced it past
    // the `ecall` before `handle_trap_entry`, so a woken sender never re-executes its `ecall`
    // and the parked completion is the only thing that can supply its result.
    if let Some(current_tid) = kernel.current_tid()
        && let Some(done) = kernel.take_resume_completion(current_tid)
    {
        // RISC-V convention, matching the reply-timeout consumer below: write BOTH lanes so the
        // result survives either resume route (post-switch resume reads a0 directly; a same-task
        // return re-derives a0 from the frame's ERROR lane). A SUCCESS completion clears the
        // error lane instead of setting it, so the export cannot turn a success into an error.
        // FUTEX-TIME1: a timed-FutexWait completion rides here too; `success_ret0` /
        // `result_register` give its `1` for a won wake (a send's success is `0`).
        if done.result == 0 {
            frame.set_ok(done.success_ret0(), 0, 0);
        } else {
            frame.set_err(done.result as usize);
        }
        frame.set_user_gpr(10, done.result_register());
        frame.set_user_gpr(11, 0);
        crate::yarm_log!(
            "RISCV_BLOCKED_SEND_COMPLETION_DELIVERED tid={} class={} result={} blocked_generation={} sepc=0x{:016x} final_a0={} final_a1={} result=ok",
            current_tid,
            done.syscall_class.slug(),
            done.result,
            done.blocked_generation,
            frame.saved_pc() as u64,
            frame.user_gpr(10),
            frame.user_gpr(11)
        );
        // Canonical 199E-R2 — the write-back must install this RESULT lane, not the startup
        // argument lane. Published only after the exact completion was consumed and the canonical
        // result is actually encoded in the frame this `sret` will use.
        crate::kernel::boot::riscv_syscall_continuation_publish(cpu.0 as usize);
    }
    #[cfg(feature = "ipc-reply-timeout-oracle-core")]
    if let Some(current_tid) = kernel.current_tid() {
        if let Some(done) = kernel.take_blocked_syscall_completion(current_tid) {
            // RISC-V syscall-error convention. The result is written to BOTH lanes so it survives
            // either resume route:
            //   * post-switch resume — nothing runs after this, so a0 (`user_gprs[10]`) is what
            //     userspace sees; a1 is cleared so a stale success lane cannot be read as payload;
            //   * same-task return — the `EXC_USER_ECALL` export below re-derives a0 from the
            //     frame's ERROR lane (`if let Some(err) = f.error_code()`), which would otherwise
            //     overwrite the GPR write. Setting `set_err` makes that export carry the canonical
            //     code instead of clobbering it.
            frame.set_err(done.result as usize);
            frame.set_user_gpr(10, done.result as usize);
            frame.set_user_gpr(11, 0);
            // Delivery-authoritative: emitted only AFTER the canonical result is encoded into the
            // outgoing frame's established error lanes, and reporting those FINAL lane values.
            crate::yarm_log!(
                "RISCV_BLOCKED_SYSCALL_COMPLETION_DELIVERED tid={} class={:?} result=TimedOut code={} blocked_generation={} sepc=0x{:016x} final_a0={} final_a1={} result=ok",
                current_tid,
                done.syscall_class,
                done.result,
                done.blocked_generation,
                frame.saved_pc() as u64,
                frame.user_gpr(10),
                frame.user_gpr(11)
            );
            // Canonical 199E-R2 — the write-back must install this RESULT lane, not the
            // startup argument lane.
            crate::kernel::boot::riscv_syscall_continuation_publish(cpu.0 as usize);
            // Retirement is authorized ONLY here — after the exact completion was consumed and
            // the canonical result encoded into a valid `sret` frame.
            crate::kernel::boot::maybe_emit_reply_timeout_class_retired();
        }
    }
    let idx = cpu.0 as usize;
    if idx < MAX_CPUS {
        LAST_RESTORED_TLS_BASE[idx].store(tls.unwrap_or(0), Ordering::Relaxed);
    }
    Ok(())
}

/// U3 (canonical 203C) — the shared EXACT-TOKEN resume transaction for the three RISC-V
/// post-lock switch drains (queue-switch foundation, FutexWait switch-success, Yield
/// switch-success). It is the RISC-V analogue of AArch64's `direct_dispatch_resume_incoming`
/// and replaces the broad `with_cpu` re-acquire each of those drains used to perform.
///
/// Every step names the incoming task by the mark TOKEN's exact incarnation — the `{tid, asid}`
/// pair this transaction actually marked — never by the bare numeric TID and never by re-reading
/// `current`. If the TCB was replaced by a different incarnation that reused the TID, each step
/// refuses and this returns `None`, so the caller rolls back with its exact dequeued authority
/// and diverges: the replacement's address space is never activated and its context is never
/// copied into the frame.
///
/// Ordering matches the in-lock `restore_arch_thread_state` path this replaces:
///   1. real ASID activation (map kernel-shared → page-table root → `satp`, whose write issues
///      the `sfence.vma`), performed inside `direct_dispatch_activate_asid_split`;
///   2. the exact saved `UserRegisterContext` applied to the frame — RISC-V performs NO
///      AArch64-style x0..x5 argument mirror, matching `apply_current_thread_to_frame`;
///   3. under `ipc-reply-timeout-oracle-core`, the exact parked completion consumed LAST so the
///      canonical result cannot be clobbered by the restored pre-block snapshot, encoding the
///      same RISC-V lanes (`set_err`, a0, a1) and emitting the same delivery marker;
///   4. the TLS-restore take recorded in `LAST_RESTORED_TLS_BASE`, as before. `tp`/TLS itself is
///      left exactly as restored by the saved context — there is no separate TLS lane write.
///
/// Returns the activated ASID so each caller can emit its own class-specific SATP marker, or
/// `None` on any exact-identity refusal — in which case the frame carries no partial success and
/// the caller must NOT report FRAME_OK / SRET_ARMED.
fn direct_dispatch_resume_incoming(
    shared: &crate::runtime::SharedKernel,
    token: crate::runtime::DispatchMarkToken,
    frame: &mut TrapFrame,
) -> Option<u16> {
    let incoming = token.tid();
    let cpu = token.cpu();
    let asid = shared.direct_dispatch_activate_asid_split(token)?;
    let (context, tls) = shared.direct_dispatch_restore_context_split(token)?;
    frame.apply_user_context(context);
    // QEMU-SMP3-SEAL §2 — name the continuation just applied, as the x86_64 and AArch64 exact-token
    // resumes do: the token is the selection, and `asid` is the address space activated above.
    frame.bind_resume_owner(crate::runtime::FpuHomeOwner {
        tid: incoming,
        asid: crate::kernel::vm::Asid(asid),
    });
    // Canonical 199E-R2 — this drain consumes NO async-preemption tag either.
    //
    // Its 199E-R1D form did, through an exact-token seam, and that half was identity-correct.
    // It is still removed, because two consumers for one authorization is the ambiguity the
    // repair exists to end: whichever ran first spent the tag, and the write-back that actually
    // chooses the ABI lanes saw the outcome of a race rather than a decision. The bridge's
    // write-back — which runs after this drain returns, on the same trap — is the ONE consumer,
    // and it resolves the same incoming identity this transaction marked.
    #[cfg(feature = "ipc-reply-timeout-oracle-core")]
    if let Some(done) = shared.direct_dispatch_take_completion_split(token) {
        frame.set_err(done.result as usize);
        frame.set_user_gpr(10, done.result as usize);
        frame.set_user_gpr(11, 0);
        crate::yarm_log!(
            "RISCV_BLOCKED_SYSCALL_COMPLETION_DELIVERED tid={} class={:?} result=TimedOut code={} blocked_generation={} sepc=0x{:016x} final_a0={} final_a1={} result=ok",
            incoming,
            done.syscall_class,
            done.result,
            done.blocked_generation,
            frame.saved_pc() as u64,
            frame.user_gpr(10),
            frame.user_gpr(11)
        );
        // Canonical 199E-R2 — same publication as the in-lock consumers, so the bridge's
        // write-back installs this result lane whichever route delivered it.
        crate::kernel::boot::riscv_syscall_continuation_publish(cpu.0 as usize);
        crate::kernel::boot::maybe_emit_reply_timeout_class_retired();
    }
    // U9-IPC-RESIDUAL3 §3 — the BLOCKED-SEND completion boundary on THIS drain, which is the one
    // a parked sender actually resumes through.
    //
    // U6 §8 wired this consumer into the x86_64 and AArch64 resume boundaries and into RISC-V's
    // IN-LOCK `restore_arch_thread_state`. The RISC-V exact-token drain — the post-lock route the
    // D2-send deferral runs, and therefore the route every committed park takes — was never given
    // it. So the completion was published (`U6_SEND_COMPLETION_PUBLISHED ... result=0`) and then
    // never consumed: `apply_user_context` above reinstalls the sender's PRE-BLOCK register file,
    // whose `a0` still carries the `WouldBlock` the frame held when it parked, and the write-back
    // — with no continuation tag published — takes the STARTUP arm and installs the argument
    // mirror over it. Live on the full-queue witness: all twelve parks committed and completed,
    // and all twelve callers read a failure for a message the receiver had already taken
    // (`calls_ok=8 calls_failed=12`, the eight being the enqueues that never parked).
    //
    // Same owner as the other two ports (`direct_dispatch_take_send_completion_split`: class
    // `IpcSend`, identity exact on `{tid, asid, blocked_send_generation}` from the mark token, so
    // a replacement incarnation's completion is neither taken nor applied), and the same RISC-V
    // lane convention the in-lock consumer uses — BOTH the result lane and the a0/a1 mirror, then
    // the 199E-R2 continuation tag, because the write-back chooses the ABI block from that tag and
    // from nothing else.
    //
    // Placed after `apply_user_context` for the reason that placement has everywhere else on this
    // port: the restored pre-block snapshot must not be able to overwrite the canonical result.
    // `sepc` is untouched — the bridge advanced it past the `ecall` once, at block time.
    if let Some(done) = shared.direct_dispatch_take_send_completion_split(token) {
        // FUTEX-TIME1: a timed-FutexWait completion rides here too; `success_ret0` /
        // `result_register` give its `1` for a won wake (a send's success is `0`).
        if done.result == 0 {
            frame.set_ok(done.success_ret0(), 0, 0);
        } else {
            frame.set_err(done.result as usize);
        }
        frame.set_user_gpr(10, done.result_register());
        frame.set_user_gpr(11, 0);
        crate::yarm_log!(
            "RISCV_BLOCKED_SEND_COMPLETION_DELIVERED tid={} class={} result={} blocked_generation={} sepc=0x{:016x} final_a0={} final_a1={} origin=post_lock_drain result=ok",
            incoming,
            done.syscall_class.slug(),
            done.result,
            done.blocked_generation,
            frame.saved_pc() as u64,
            frame.user_gpr(10),
            frame.user_gpr(11)
        );
        crate::kernel::boot::riscv_syscall_continuation_publish(cpu.0 as usize);
    }
    let _ = incoming;
    let idx = cpu.0 as usize;
    if idx < MAX_CPUS {
        LAST_RESTORED_TLS_BASE[idx].store(tls.unwrap_or(0), Ordering::Relaxed);
    }
    Some(asid)
}

/// U3 — the truthful terminal for a post-lock switch drain whose EXACT-token resume refused.
/// This is NOT a torn dispatch (`dispatch_torn_fatal` would record a false reason): the mark
/// succeeded and the dequeue is real, but the incoming task's identity, address space or saved
/// context no longer matches the incarnation this transaction marked. The exact dequeued
/// authority — and only that; a `ContinuedCurrent` mark never yields one — is rolled back, then
/// we diverge. Returning through the outgoing task's frame, `ReturnToCurrent` or idle is
/// forbidden: the address space may already have been switched.
fn dispatch_resume_refused_fatal(
    shared: &crate::runtime::SharedKernel,
    token: crate::runtime::DispatchMarkToken,
    cpu: CpuId,
    incoming: u64,
    site: &str,
) -> ! {
    if let Some(authority) = token.into_dequeued_authority() {
        let _ = shared.direct_dispatch_rollback_split(authority);
    }
    panic!(
        "{site}: exact-token resume refused for incoming tid={incoming} on cpu={} — \
         dispatch rolled back; refusing to return through another task's frame",
        cpu.0
    );
}

/// QEMU-SMP3 — settle a blocking-class deferral whose outgoing task was already woken by the
/// other hart.
///
/// The in-lock phase committed the block and cleared `current`; between that commit and this
/// drain, the other hart's production wake (a reply, a send, a futex wake) made the outgoing
/// task `Runnable` and queued it here. The class re-verify then fails, and "clear the deferral"
/// alone is not a settlement: nothing is current, so returning to "current" would `sret`
/// through the woken task's saved frame while the scheduler holds it on the run queue. With one
/// dispatching hart this window could not open; with two it does.
///
/// QEMU-SMP3-SEAL §2 — the decision is the SHARED policy
/// ([`crate::runtime::SharedKernel::settle_overtaken_deferral_split`]) the x86_64/AArch64 bridge
/// already applies, so the three ports cannot disagree about when a return is owed:
///
/// * `current` installed — this port used to answer `ReturnToCurrent` on the bare fact that
///   something was current, without asking whether the frame held THAT task's continuation. It
///   is now admitted only through the frame's own owner: the in-lock restore
///   (`apply_current_thread_to_frame`) binds `resume_owner` to exactly the `{tid, asid}` whose
///   context and parked completion it put in the frame, and
///   `with_current_fpu_home_split(Owner(..))` checks that the installed current is that
///   incarnation, current nowhere else and resumable. A frame no restore owned (`None`), or one
///   owned by another task or another address space, is contradictory and fails closed.
/// * `current` clear — the queue advance is still owed, discharged by the SAME acquire the idle
///   advance uses over this port's shared step, and resumed through the exact-token transaction.
///
/// Every non-resuming outcome is the typed idle terminal. No idle provenance is published: the
/// outgoing task is no longer blocked, so there is none to give.
fn settle_overtaken_deferral(
    shared: &crate::runtime::SharedKernel,
    trap_path: &crate::arch::trap_entry::TrapPathWindow,
    cpu: CpuId,
    frame: &mut TrapFrame,
    site: &'static str,
) -> RiscvTrapEntryOutcome {
    use crate::runtime::OvertakenSettlement as S;
    let settlement = shared.settle_overtaken_deferral_split(
        trap_path.authority(),
        frame.resume_owner(),
        site,
        |k, a| k.yield_dispatch_step_mut(a),
    );
    match settlement {
        S::ReturnToInstalled { owner } => {
            crate::yarm_log!(
                "RISCV_OVERTAKEN_DEFERRAL_SETTLED site={} cpu={} incoming={} asid={} reason=current_installed settlement=return_to_current",
                site,
                cpu.0,
                owner.tid,
                owner.asid.0
            );
            RiscvTrapEntryOutcome::ReturnToCurrent
        }
        S::Switch(token) => {
            let inc = token.tid();
            let Some(asid) = direct_dispatch_resume_incoming(shared, token, frame) else {
                dispatch_resume_refused_fatal(shared, token, cpu, inc, site);
            };
            crate::yarm_log!(
                "RISCV_OVERTAKEN_DEFERRAL_SETTLED site={} cpu={} incoming={} asid={} settlement=switch",
                site,
                cpu.0,
                inc,
                asid
            );
            RiscvTrapEntryOutcome::ReturnToIncoming
        }
        S::Idle { reason } => {
            crate::yarm_log!(
                "RISCV_OVERTAKEN_DEFERRAL_SETTLED site={} cpu={} incoming=none reason={} settlement=kernel_idle",
                site,
                cpu.0,
                reason
            );
            RiscvTrapEntryOutcome::EnterKernelIdle {
                reason: RiscvIdleReason::QueueAdvanceNoIncoming,
            }
        }
        S::Torn { tid } => {
            trap_path.retire();
            dispatch_torn_fatal(cpu, tid, site);
        }
        S::Unauthenticated(refusal) => {
            crate::yarm_log!(
                "RISCV_OVERTAKEN_DEFERRAL_UNAUTHENTICATED site={} cpu={} tid={} reason={} action=fatal",
                site,
                cpu.0,
                refusal.tid(),
                refusal.reason()
            );
            trap_path.retire();
            panic!(
                "{site}: installed current on cpu={} does not own the frame's continuation ({}) — \
                 refusing to return through it",
                cpu.0,
                refusal.reason()
            );
        }
    }
}

pub fn decode_trap_context(context: Riscv64TrapContext) -> TrapEvent {
    let is_interrupt = (context.scause & INTERRUPT_BIT) != 0;
    let code = context.scause & SCAUSE_EXCEPTION_MASK;

    if is_interrupt {
        return match code {
            IRQ_SUPERVISOR_TIMER => TrapEvent::TimerInterrupt,
            // U9-IRQ-FINAL §1 — the identity comes from the CARRIED claim, never from `stval`
            // (architecturally 0 for an interrupt) and never from a claim read here: this
            // decoder runs several times per trap and a claim read is destructive.
            //
            // Only a claimed source that fits the route table's line width names a line. Every
            // other case — no claim attempted, nothing pending, an unreachable controller, or a
            // source too wide to be a line — has no source to name, and naming one would be a
            // fabrication. Those answer `Unknown`, which is exactly what they are.
            //
            // This arm is unreachable for dispatch in production: the RISC-V bridge settles the
            // whole external family from `context.external_claim` BEFORE any decode-driven arm
            // runs, and `the_riscv_bridge_settles_every_external_claim_before_any_decode` pins
            // that. It is written to be correct rather than convenient anyway, because a decoder
            // that fabricates an identity is how this port got here.
            IRQ_SUPERVISOR_EXTERNAL => match context.external_claim {
                Some(crate::arch::external_irq_claim::PlicClaim::Claimed { source, .. }) => {
                    match u16::try_from(source) {
                        Ok(line) => TrapEvent::ExternalInterrupt(line),
                        Err(_) => TrapEvent::Unknown {
                            arch_code: context.scause as u64,
                        },
                    }
                }
                _ => TrapEvent::Unknown {
                    arch_code: context.scause as u64,
                },
            },
            _ => TrapEvent::Unknown {
                arch_code: context.scause as u64,
            },
        };
    }

    match code {
        EXC_USER_ECALL => TrapEvent::Syscall,
        // U9-PAGEFAULT1 — the instruction-fetch fault, with `Execute` access.
        //
        // SAFE WITH RESPECT TO PRIVILEGE ORIGIN, and not because this decoder checks: the RISC-V
        // bridge screens `sstatus.SPP` far upstream. `riscv_trap_entry`'s `if !from_u` arm admits
        // exactly ONE supervisor trap — the audited kernel-idle boundary timer — and sends
        // everything else to `riscv_trap_halt("trap_from_s_mode")`. So every exception that
        // reaches this `match` was taken from U-mode, and decoding a fetch fault here cannot turn
        // a kernel exception into a recoverable user fault. `u9pf1_riscv_ingress` pins that screen
        // as the reason, so relaxing it fails a guard rather than silently widening this decode.
        EXC_INSTRUCTION_PAGE_FAULT => TrapEvent::PageFault(FaultInfo::user(
            VirtAddr(context.stval as u64),
            FaultAccess::Execute,
        )),
        EXC_LOAD_PAGE_FAULT => TrapEvent::PageFault(FaultInfo::user(
            VirtAddr(context.stval as u64),
            FaultAccess::Read,
        )),
        EXC_STORE_PAGE_FAULT => TrapEvent::PageFault(FaultInfo::user(
            VirtAddr(context.stval as u64),
            FaultAccess::Write,
        )),
        // BL2-a — a user instruction the CPU refused: the task's fault, at the instruction's own
        // address (`epc`; `stval` holds its bits). Safe with respect to privilege origin for the
        // same reason as the page faults above: only U-origin exceptions reach this decode. It
        // used to fall to `Unknown`, whose production policy panics the kernel; the shared
        // bridge now settles it through the terminal user-fault owners, as x86_64's ring-3 `#GP`.
        EXC_ILLEGAL_INSTRUCTION => TrapEvent::UserInstructionFault(FaultInfo::user(
            VirtAddr(context.epc as u64),
            FaultAccess::Execute,
        )),
        _ => TrapEvent::Unknown {
            arch_code: context.scause as u64,
        },
    }
}

/// U9-IRQ-FINAL §2 — **one claim, one settlement.** Turns the claim this trap read into the
/// result the bridge returns, and names the reason the broad dispatcher was skipped.
///
/// All three claim states settle; none of them falls back. They are kept apart because they are
/// different facts and a shared marker would hide which one happened:
///
/// * `Unavailable` — no claim was attempted, so nothing is in flight and nothing is completed.
///   On QEMU virt this is the standing answer: the PLIC window sits below RAM and no user ASID
///   maps it, so the claim register cannot be read from the address space the trap was taken in.
/// * `NoPending` — the controller had nothing for this context. Nothing is in flight, so again
///   nothing may be completed; completing here would be a write nobody claimed.
/// * `Claimed` — a source is in flight. It goes to the SAME delivery policy x86_64 and AArch64
///   use, and the bridge owner completes it exactly once against the context it came from,
///   including when the line is unbound and when notification delivery fails.
///
/// KTHREAD1-ACCEPTANCE §2: also the settlement for a claim the kernel-thread vector's entry owner
/// read (`arch::riscv64::kthread`), so that origin reaches the same route and the same one
/// completion owner.
#[cfg_attr(feature = "hosted-dev", allow(dead_code))]
pub(crate) fn settle_riscv_external_claim(
    shared: &crate::runtime::SharedKernel,
    cpu: CpuId,
    claim: crate::arch::external_irq_claim::PlicClaim,
) -> (Result<(), TrapHandleError>, &'static str) {
    use crate::arch::external_irq_claim::PlicClaim as C;
    match claim {
        C::Unavailable { reason } => {
            crate::yarm_log!(
                "IRQFINAL_RISCV_CLAIM_UNAVAILABLE cpu={} reason={} completed=0 broad_lock=0",
                cpu.0,
                reason.marker()
            );
            (Ok(()), "irq_claim_unavailable")
        }
        C::NoPending { context } => {
            crate::yarm_log!(
                "IRQFINAL_RISCV_NO_PENDING_CLAIM cpu={} context={} completed=0 broad_lock=0",
                cpu.0,
                context.context_index
            );
            (Ok(()), "irq_no_pending_claim")
        }
        C::Claimed { source, context } => {
            crate::yarm_log!(
                "IRQFINAL_RISCV_CLAIMED cpu={} source={} context={} broad_lock=0",
                cpu.0,
                source,
                context.context_index
            );
            // QEMU-IRQ1 §3 — the witness fixture drains the device for THIS claim's source, before
            // delivery and before the completion below, so a level-triggered line has dropped by
            // the time the controller is told the claim is done. It reads nothing about the claim
            // but its identity, and it neither delivers nor completes.
            #[cfg(all(
                feature = "riscv-uart-irq-witness",
                not(feature = "hosted-dev"),
                target_arch = "riscv64"
            ))]
            crate::arch::riscv64::uart_irq_witness::drain_before_delivery(
                source,
                context.context_index,
            );
            let completion = crate::arch::hal_adapters::InterruptCompletion::PlicClaim {
                source,
                base: context.base,
                context_index: context.context_index,
            };
            // The bridge owner performs the completion — this function never writes one, which
            // is what keeps "one completion owner, no second write in the route or tail" a
            // structural fact rather than a convention.
            let settled = crate::kernel::syscall_split::settle_external_interrupt_at_bridge(
                shared, cpu, source, completion,
            );
            (settled.unwrap_or(Ok(())), "irq_delivered")
        }
    }
}

pub fn handle_trap_entry(
    kernel: &mut KernelState,
    cpu: CpuId,
    context: Riscv64TrapContext,
    frame: Option<&mut TrapFrame>,
) -> Result<(), TrapHandleError> {
    handle_trap_entry_with_fault_bookkeeping_mode(
        kernel,
        cpu,
        context,
        frame,
        FaultBookkeepingMode::RecordInHandleTrapEvent,
    )
}

pub(crate) fn handle_trap_entry_with_fault_bookkeeping_mode(
    kernel: &mut KernelState,
    cpu: CpuId,
    context: Riscv64TrapContext,
    mut frame: Option<&mut TrapFrame>,
    fault_bookkeeping_mode: FaultBookkeepingMode,
) -> Result<(), TrapHandleError> {
    let _ = kernel.set_current_cpu(cpu);
    // Stage 196A: `GLOBAL_LOCK_DROP_TRAP_PATH_ACTIVE[cpu]` is now OWNED by the RISC-V shared
    // trap wrapper (`handle_riscv_trap_entry_shared`): it sets the flag TRUE before this
    // broad-lock (`with_cpu`) phase and clears it AFTER, then runs `drain_dispatch_post_work`.
    // Because a real post-`with_cpu` drainer now exists, the blocked-waiter delivery producers
    // (`produce_blocked_waiter_{plain,ordinary_cap,reply_cap}_delivery`) may legitimately take
    // the DEFERRED snapshot path — the drainer completes the wake after the guard drops, exactly
    // as on x86_64/AArch64. The prior force-false (which forced the LEGACY inline wake because
    // RISC-V had no drainer) is therefore RETIRED here; the wrapper owns the flag lifecycle.
    // NOTE: the standalone `handle_trap_entry` entry (tests) leaves the flag at its default
    // (false), so unit tests still take the inline wake path — no drainer runs there.
    let _ = kernel.process_cross_cpu_work_for_cpu(cpu);
    // ── Canonical 199E-R1D: the ASYNCHRONOUS-PREEMPTION snapshot ─────────────────────────
    //
    // A timer interrupt is the only trap on this port that can arrive at an arbitrary user
    // instruction boundary, and the only one whose handler can deschedule the interrupted task
    // (`Trap::TimerInterrupt` calls `yield_current` on quantum expiry). Every other RISC-V trap
    // is a synchronous `ecall` or a fault, where the register file is either the syscall ABI or
    // about to be replaced by a fault outcome.
    //
    // Until this stage nothing captured that register file. `Trap::Syscall` snapshots via
    // `sync_current_thread_from_frame`; the timer arm never did, so a preempted task's TCB still
    // held whatever its LAST ECALL stored, and a switch away and back resumed it at that ecall's
    // saved PC with that ecall's return lane — measured live as a caller re-running its receive
    // continuation 75 times. x86_64 avoids this with an unconditional entering-task snapshot in
    // its own trap entry; this is the same SEMANTICS, expressed in this port's own terms rather
    // than by copying its frame layout.
    //
    // Placement is load-bearing and is the earliest correct point: strictly BEFORE
    // `handle_trap_event_*`, which is what ticks the scheduler and can yield. Snapshotting after
    // it would race the very switch the snapshot exists to survive.
    //
    // Scoped to a U-ORIGIN timer interrupt. An S-mode timer taken at the audited kernel-idle
    // boundary interrupted no user context — `current` is the idle identity there — and
    // `snapshot_async_preempted_current` additionally refuses tid 0, so that path publishes
    // nothing by both construction and check.
    if matches!(decode_trap_context(context), TrapEvent::TimerInterrupt)
        && let Some(f) = frame.as_deref()
    {
        let _ = kernel.snapshot_async_preempted_current(f);
    }
    // ── Canonical 199E-R1F: the fail-closed terminal for an UNSUPPORTED user instruction ──
    //
    // Userspace is built soft-float and every U-mode return forces `sstatus.FS`/`VS` Off, so a
    // floating-point or vector instruction raises an illegal-instruction trap instead of
    // executing against register state nothing saves. This is where that trap lands.
    //
    // Without this arm it decoded to `TrapEvent::Unknown`, whose freestanding policy
    // (`STRICT_UNKNOWN_TRAPS`) panics the whole kernel for one task's bad instruction — and
    // whose hosted policy returns `Ok`, which would resume the same instruction forever. Neither
    // is the right answer for a user fault, and "resume the task" is the outcome the policy
    // exists to make impossible.
    //
    // The existing per-task user-fault policy is: emit the fault report, honour `FaultPolicy`,
    // block the victim, mark it `Faulted`, dispatch a replacement. That is reused verbatim, so
    // no second way for a task to die is introduced, and the downstream restore below resumes
    // the REPLACEMENT exactly as it does after a user-unhandled page fault.
    //
    // Only U-mode reaches here: an S-mode trap either takes the audited timer fast path or halts
    // in the bridge, well before this point.
    let user_illegal_instruction = (context.scause & SCAUSE_EXCEPTION_MASK)
        == EXC_ILLEGAL_INSTRUCTION
        && (context.scause & INTERRUPT_BIT) == 0;
    if user_illegal_instruction {
        let pc =
            crate::kernel::vm::VirtAddr(frame.as_deref().map(|f| f.saved_pc() as u64).unwrap_or(0));
        kernel
            .fault_current_task_unsupported_instruction(pc)
            .map_err(crate::kernel::syscall::SyscallError::from)
            .map_err(TrapHandleError::Syscall)?;
    } else {
        kernel.handle_trap_event_with_fault_bookkeeping_mode(
            decode_trap_context(context),
            frame.as_deref_mut(),
            fault_bookkeeping_mode,
        )?;
    }
    // Stage 196D (QUEUE-SWITCH FOUNDATION BYPASS): if the in-lock Yield handler recorded a
    // one-shot foundation switch deferral (it published + re-enqueued the outgoing task and
    // cleared `current`), the canonical in-lock restore below has NO current task to restore
    // and would either error (→ spurious idle/halt) or restore stale state. Skip ONLY the
    // in-lock restore + ret-lane export and return cleanly from the bounded `with_cpu` phase;
    // the wrapper's post-lock switch drain performs the authoritative dispatch + SATP/sfence +
    // frame restore for the INCOMING task. This bypass requires an ACTUAL pending deferral
    // (no generic "skip restore" flag) and is inert for every normal syscall.
    let cpu_idx = cpu.0 as usize;
    if crate::kernel::boot::riscv_queue_switch_foundation_is_deferred(cpu_idx) {
        crate::yarm_log!(
            "RISCV_QUEUE_SWITCH_FOUNDATION_HANDLER_RETURN_OK cpu={}",
            cpu.0
        );
        return Ok(());
    }
    // Stage 196E (FUTEXWAIT RETIREMENT BYPASS): the same return-path bypass for a real FutexWait
    // deferral. The in-lock `futex_wait_current` published `Blocked(Futex)` + cleared `current`
    // and declined the in-lock dispatch, so the canonical restore below has NO current task and
    // would restore stale state. Skip it and return cleanly; the wrapper's post-lock FutexWait
    // drain performs the authoritative dispatch + real SATP/sfence.vma + frame restore for the
    // INCOMING task. This bypass is NARROW: it requires an ACTUAL pending FutexWait deferral (no
    // generic "skip restore" flag), is independent of the 196D foundation bypass above, and is
    // inert for normal syscalls and for legacy FutexWait (oracle off/ineligible ⇒ no deferral).
    if crate::kernel::boot::futex_wait_dispatch_is_deferred(cpu_idx) {
        let outgoing = crate::kernel::boot::futex_wait_dispatch_outgoing(cpu_idx).unwrap_or(0);
        crate::yarm_log!(
            "RISCV_FUTEX_WAIT_HANDLER_BYPASS_BEGIN cpu={} outgoing={}",
            cpu.0,
            outgoing
        );
        crate::yarm_log!("RISCV_FUTEX_WAIT_HANDLER_BYPASS_DONE cpu={}", cpu.0);
        return Ok(());
    }
    // Stage 196G (YIELD RETIREMENT BYPASS): the same return-path bypass for a real Yield deferral.
    // The in-lock `yield_current` set the caller Runnable, RE-ENQUEUED it exactly once, and cleared
    // `current`, so the canonical restore below has NO current task and would restore stale state.
    // Skip it and return cleanly; the wrapper's post-lock Yield drain performs the authoritative
    // queue-advancing dispatch + real SATP/sfence.vma + frame restore for the INCOMING task
    // (another task, or the re-enqueued caller itself when alone — always an incoming, never idle).
    // NARROW: requires an ACTUAL pending Yield deferral (no generic skip flag), independent of the
    // FutexWait + 196D foundation bypasses above, and inert for normal syscalls + legacy Yield.
    if crate::kernel::boot::yield_dispatch_is_deferred(cpu_idx) {
        let outgoing = crate::kernel::boot::yield_dispatch_outgoing(cpu_idx).unwrap_or(0);
        crate::yarm_log!(
            "RISCV_YIELD_HANDLER_BYPASS_BEGIN cpu={} outgoing={}",
            cpu.0,
            outgoing
        );
        crate::yarm_log!("RISCV_YIELD_HANDLER_BYPASS_DONE cpu={}", cpu.0);
        return Ok(());
    }
    // U4 (D2 IN-LOCK BYPASSES): the fifth and sixth members of the 196D/196E/196G family, and
    // exactly as narrow. The in-lock `block_current_on_{receive,send}_with_deadline` published
    // the waiter, marked the caller `Blocked(Endpoint{Receive,Send})` and cleared `current`, so
    // the canonical restore below has NO current task and would either error (→ spurious
    // idle/halt) or restore stale state. Skip ONLY the in-lock restore + ret-lane export and
    // return cleanly; the wrapper's post-lock D2 drain performs the authoritative dispatch, the
    // real SATP/sfence.vma and the frame restore for the INCOMING task.
    //
    // Each requires an ACTUAL pending deferral OF ITS OWN CLASS — there is no generic "skip
    // restore" flag — and both are inert for every other syscall and for an ineligible blocking
    // recv/send (no drainer, or multiple dispatching CPUs ⇒ no deferral ⇒ in-lock fallback).
    if crate::kernel::boot::d2_recv_dispatch_is_deferred(cpu_idx) {
        let outgoing = crate::kernel::boot::d2_recv_dispatch_outgoing(cpu_idx).unwrap_or(0);
        crate::yarm_log!(
            "RISCV_D2_RECV_HANDLER_BYPASS_BEGIN cpu={} outgoing={}",
            cpu.0,
            outgoing
        );
        crate::yarm_log!("RISCV_D2_RECV_HANDLER_BYPASS_DONE cpu={}", cpu.0);
        return Ok(());
    }
    if crate::kernel::boot::d2_send_dispatch_is_deferred(cpu_idx) {
        let outgoing = crate::kernel::boot::d2_send_dispatch_outgoing(cpu_idx).unwrap_or(0);
        crate::yarm_log!(
            "RISCV_D2_SEND_HANDLER_BYPASS_BEGIN cpu={} outgoing={}",
            cpu.0,
            outgoing
        );
        crate::yarm_log!("RISCV_D2_SEND_HANDLER_BYPASS_DONE cpu={}", cpu.0);
        return Ok(());
    }
    // ── Stage 200D-0D1 (EXITCURRENTTASK IN-LOCK BYPASS) ────────────────────────────────
    //
    // The fourth member of the 196D/196E/196G bypass family, and deliberately the NARROWEST.
    // The source audit showed RISC-V does NOT need what AArch64 needed: there is no in-lock
    // idle divergence here (idle is a typed `EnterKernelIdle` produced in Phase 3), and the
    // canonical restore below reads the CURRENT task — which `exit_task` has already switched
    // to the replacement — so it restores the RIGHT task's context, not the exiting one's.
    //
    // What must be suppressed is the block AFTER the restore: for `EXC_USER_ECALL` it writes
    // `ret0`/`ret1` into `user_gpr(10)`/`(11)`. Those are the accepted NR16's own return values,
    // and NR16 must never publish a result. Letting it run would write a result on behalf of a
    // task that no longer exists into the frame the replacement is about to be resumed from.
    // (The bridge's `task_switched` write-back happens to overwrite a0..a5 from `arg[]`
    // afterwards, so this is latent rather than observed — which is exactly why it is fixed
    // here rather than left to depend on a downstream overwrite.)
    //
    // The no-replacement case additionally skips the restore: with `current == None` the
    // canonical restore would fail and propagate `Err`, turning an ordinary idle outcome into a
    // fatal trap. Phase 3 produces the typed idle instead.
    //
    // Requires an ACTUAL pending disposition (no generic skip flag) and is inert for every
    // other syscall on every other path.
    if crate::kernel::boot::post_lock_trap_disposition_pending(cpu_idx) {
        let replacement = kernel.current_tid().filter(|t| *t != 0);
        crate::yarm_log!(
            "EXIT_TASK_INLOCK_BYPASS_ARMED arch=riscv64 cpu={} replacement={} inlock_result_export=0 broad_lock=1 result=ok",
            cpu.0,
            replacement.unwrap_or(0)
        );
        if replacement.is_none() {
            // Idle outcome: restore NOTHING. Phase 3 names the outcome and returns typed idle.
            return Ok(());
        }
        // Replacement outcome: apply the REPLACEMENT's saved context (the canonical restore
        // sources `current`, which is already the replacement), then return WITHOUT the ecall
        // result export.
        restore_arch_thread_state(kernel, cpu, frame.as_deref_mut())?;
        return Ok(());
    }
    // Stage 163L: restore FIRST so apply_user_context (called inside
    // resume_current_thread_with_frame) does not zero a0 (user_gprs[10])
    // from the pre-syscall TCB snapshot before we can export ret0 below.
    restore_arch_thread_state(kernel, cpu, frame.as_deref_mut())?;
    // RISC-V ecall does not advance SEPC automatically, but the boot bridge
    // (yarm_riscv64_trap_bridge) pre-advances tframe.saved_pc by +4 before
    // calling handle_trap_entry so that sync_current_thread_from_frame captures
    // sepc+4 into the TCB.  Stage 163L's restore reloads that sepc+4; adding
    // another +4 here would double-advance to sepc+8 (Stage 163M regression fix).
    // Export ret0→a0 and ret1→a1 (or error→a0) so userspace sees the correct
    // syscall return value — apply_user_context zeroed a0 from the pre-syscall
    // TCB snapshot.
    if context.scause == EXC_USER_ECALL {
        if let Some(f) = frame.as_deref_mut() {
            if crate::kernel::boot::ipc_recv_proof_sender_wake_active() {
                let tid = kernel.current_tid().unwrap_or(0);
                crate::yarm_log!(
                    "RISCV_FORK_PARENT_RET_BEFORE_RETURN tid={} ret0={} a0={} err={}",
                    tid,
                    f.ret0(),
                    f.user_gpr(10),
                    f.error
                );
            }
            if let Some(err) = f.error_code() {
                f.set_user_gpr(10, err);
            } else {
                f.set_user_gpr(10, f.ret0());
                f.set_user_gpr(11, f.ret1());
            }
            if crate::kernel::boot::ipc_recv_proof_sender_wake_active() {
                let tid = kernel.current_tid().unwrap_or(0);
                let nr = f.syscall_num();
                crate::yarm_log!(
                    "NONX86_SYSCALL_RETURN_LANE_SET arch=riscv64 tid={} nr={} ret0={} err={}",
                    tid,
                    nr,
                    f.ret0(),
                    f.error
                );
                crate::yarm_log!(
                    "RISCV_TRAP_RETURN_FRAME tid={} a0={} a1={} a2={} err={}",
                    tid,
                    f.user_gpr(10),
                    f.user_gpr(11),
                    f.user_gpr(12),
                    f.error
                );
            }
        }
    }
    Ok(())
}

// ── Stage 196A: RISC-V shared trap-entry wrapper + post-lock drain foundation ──
//
// One-shot latch for the structural wrapper markers (BEGIN / GLOBAL_LOCK_* /
// POST_LOCK_DRAIN_* / DONE). RISC-V traps fire thousands of times per boot
// (every syscall round-trip + every deferred timer/IRQ audit), so the markers
// are emitted exactly once (first trap) to prove the shared-path structure
// without flooding the boot log. The active-flag lifecycle itself runs on
// EVERY trap (see `handle_riscv_trap_entry_shared`); only the log lines are
// latched.
static RISCV_SHARED_TRAP_MARKERS_LOGGED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

// Stage 196B: one-shot latch for the DebugLog (NR 15) split-dispatch markers
// (RISCV_SPLIT_ABI_IMPORT_OK / YARM_LOCK_SPLIT_DISPATCH / RISCV_SPLIT_FINALIZE_OK).
// The split dispatch itself runs on EVERY DebugLog; only the log lines are latched
// so the thousands of boot-time DebugLog calls do not flood the log.
static RISCV_DEBUGLOG_SPLIT_MARKERS_LOGGED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

// Stage 196C: same one-shot latch for the FutexWake (NR 10) split-dispatch markers.
static RISCV_FUTEXWAKE_SPLIT_MARKERS_LOGGED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

// Stage 197B: one-shot latch for the default-off NEGATIVE oracle (forced genuine internal error).
static RISCV_TYPED_OUTCOME_INTERNAL_ERROR_ORACLE_FIRED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

// Stage 196A post-lock-drain FOUNDATION oracle state (default-off; armed by
// `yarm.riscv64_post_lock_foundation_oracle=1`).
//   - DONE_FLAG: one-shot guard so the oracle publishes/consumes exactly once.
//   - TOKEN: the per-CPU post-work token published during the broad-lock phase
//     (holds the requesting tid, +1 biased so 0 always means "empty").
static RISCV_POST_LOCK_FOUNDATION_ORACLE_DONE_FLAG: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
static RISCV_POST_LOCK_FOUNDATION_ORACLE_TOKEN: [core::sync::atomic::AtomicU64; MAX_CPUS] =
    [const { core::sync::atomic::AtomicU64::new(0) }; MAX_CPUS];

/// U9-CLOSURE-ACCEPTANCE §2 — publish the foundation-oracle token for the task that ENTERED.
///
/// `entering` is the identity captured before the split dispatch. `None` — the oracle is not
/// armed, or the slot was empty — publishes nothing: a token is never fabricated from an empty
/// slot, which is exactly what the unconditional publish below the dispatch did.
fn riscv_foundation_oracle_publish(cpu: CpuId, entering: Option<u64>) {
    use core::sync::atomic::Ordering;
    let cpu_idx = cpu.0 as usize;
    let Some(tid) = entering else { return };
    if cpu_idx >= MAX_CPUS {
        return;
    }
    RISCV_POST_LOCK_FOUNDATION_ORACLE_TOKEN[cpu_idx].store(tid.wrapping_add(1), Ordering::Release);
    crate::yarm_log!(
        "RISCV_POST_LOCK_FOUNDATION_ORACLE_PUBLISH_OK cpu={} tid={}",
        cpu.0,
        tid
    );
}

/// The foundation-oracle drain: consume the token and ask whether the task it names is still
/// this CPU's current once the trap's work is done. Reads the rank-1 current slot only; mutates
/// nothing but the token and the one-shot flag. An empty token is not a result.
fn riscv_foundation_oracle_drain(shared: &crate::runtime::SharedKernel, cpu: CpuId) {
    use core::sync::atomic::Ordering;
    let cpu_idx = cpu.0 as usize;
    if cpu_idx >= MAX_CPUS {
        return;
    }
    let token = RISCV_POST_LOCK_FOUNDATION_ORACLE_TOKEN[cpu_idx].swap(0, Ordering::AcqRel);
    if token != 0 {
        let published_tid = token.wrapping_sub(1);
        let current_after = shared.current_tid_split_read(cpu);
        crate::yarm_log!(
            "RISCV_POST_LOCK_FOUNDATION_ORACLE_LOCK_DROPPED_OK cpu={}",
            cpu.0
        );
        crate::yarm_log!(
            "RISCV_POST_LOCK_FOUNDATION_ORACLE_DRAIN_OK cpu={} tid={}",
            cpu.0,
            published_tid
        );
        // Same-task return: the oracle syscall neither blocks nor switches, so
        // the trap will `sret` back to the publishing task (current == token).
        if current_after == Some(published_tid) {
            crate::yarm_log!(
                "RISCV_POST_LOCK_FOUNDATION_ORACLE_USER_RETURN_OK tid={}",
                published_tid
            );
            crate::yarm_log!("RISCV_POST_LOCK_FOUNDATION_ORACLE_DONE result=ok");
        } else {
            crate::yarm_log!(
                "RISCV_POST_LOCK_FOUNDATION_ORACLE_DONE result=task_switched current={:?}",
                current_after
            );
        }
        RISCV_POST_LOCK_FOUNDATION_ORACLE_DONE_FLAG.store(true, Ordering::Release);
    }
}

/// A split route answered `Complete(_)`: the trap returns to the task that entered, which is the
/// population the oracle was built to observe. The route's own work — the "handler" — is already
/// done, so this is the publish and its drain, in that order, on this trap.
fn riscv_foundation_oracle_returning_trap(
    shared: &crate::runtime::SharedKernel,
    cpu: CpuId,
    entering: Option<u64>,
) {
    if entering.is_none() {
        return;
    }
    riscv_foundation_oracle_publish(cpu, entering);
    riscv_foundation_oracle_drain(shared, cpu);
}

/// Stage 196A: the RISC-V shared trap-entry wrapper — the contract-equivalent
/// of the x86_64/AArch64 `handle_trap_entry_shared`, but purpose-built for the
/// RISC-V trap bridge and enabling **zero** retirement classes.
///
/// Phases (mirroring `arch/trap_entry.rs::handle_trap_entry_shared`):
///   1. **Pre-lock phase** — the split dispatcher services exactly ONE class,
///      DebugLog (NR 15, Stage 196B), off the global lock and returns early
///      (skipping the broad-lock phase entirely). EVERY other RISC-V syscall is
///      declined here (its nr never reaches `try_split_dispatch_into_frame`) and
///      falls through to the unchanged broad-lock handler exactly once — so no
///      other retirement class is enabled.
///   2. **Broad-lock phase** — `GLOBAL_LOCK_DROP_TRAP_PATH_ACTIVE[cpu]` is set
///      TRUE (the RISC-V path now OWNS the flag, replacing the retired
///      force-false), then the UNCHANGED canonical trap handler runs inside a
///      single bounded `shared.with_cpu` callback. No raw `&mut KernelState`
///      escapes this callback; there is no nested broad lock.
///   3. **Post-lock phase** — the outer `SpinLock<KernelState>` guard is dropped,
///      the flag is cleared, and `drain_dispatch_post_work` runs any blocked-
///      waiter delivery the broad-lock phase stashed (the real post-`with_cpu`
///      drainer that lets the deferred-snapshot producers wake receivers off the
///      broad borrow). The default-off foundation oracle then proves genuine
///      post-lock-drain ordering with a real lock-dropped re-acquire.
///
/// The bridge performs the RISC-V-specific frame write-back + SATP activation +
/// `sret` AFTER this returns; this wrapper does not touch the trap frame's
/// register lanes beyond what the canonical handler already does.
/// U9-TERMINAL-FINAL §5 — the RISC-V driver of the shared per-class settlement.
///
/// The policy is `arch::trap_entry::settle_unowned_trap`, which is where the canonical answer
/// for each event class — value AND channel — is derived. This function exists because the
/// deleted `with_cpu` did TWO things, and only one of them was the broad borrow. Both are
/// preserved here explicitly rather than lost with it:
///
///  * **the CPU admission and binding.** `with_cpu(cpu, f)` is `lock` + `set_current_cpu(cpu)?`
///    + `f`, and `set_current_cpu` is `validate_online_cpu` + `sched.current_cpu = cpu`. An
///    offline or out-of-range index refused the whole phase, the closure never ran, and this
///    bridge propagated the `KernelError` as a fatal `TrapHandleError::Syscall`. That refusal
///    was never about the lock, and `SharedKernel::bind_current_cpu_split` is the existing
///    rank-1 owner of exactly those two steps — introduced by U3/203C for precisely this
///    substitution and already architecture-neutral. It is composed, not reimplemented, and it
///    is checked BEFORE the settlement so an invalid CPU still refuses first.
///  * **the frame.** The broad arm passed `Some(&mut *frame)` so the canonical handler could
///    write the caller's return lanes; the `Syscall` settlement needs it for that same reason.
fn settle_unowned_trap_at_riscv_bridge(
    shared: &crate::runtime::SharedKernel,
    cpu: CpuId,
    context: Riscv64TrapContext,
    frame: &mut TrapFrame,
) -> Result<(), TrapHandleError> {
    let event = decode_trap_context(context);
    if let Err(err) = shared.bind_current_cpu_split(cpu) {
        crate::yarm_log!(
            "TRAP_UNOWNED cpu={} event={:?} reason=cpu_not_admitted broad_lock=0",
            cpu.0,
            event.trap()
        );
        // The SAME conversion the deleted `.map_err(|err| TrapHandleError::Syscall(err.into()))`
        // applied to `with_cpu`'s refusal, so the fatal class is unchanged.
        return Err(TrapHandleError::Syscall(err.into()));
    }
    crate::arch::trap_entry::settle_unowned_trap(cpu, event, Some(frame))
}

pub fn handle_riscv_trap_entry_shared(
    shared: &crate::runtime::SharedKernel,
    cpu: CpuId,
    context: Riscv64TrapContext,
    frame: &mut TrapFrame,
) -> Result<RiscvTrapEntryOutcome, TrapHandleError> {
    use core::sync::atomic::Ordering;
    let cpu_idx = cpu.0 as usize;
    // SCHED-LOCK1 witness only: a kernel entry by a just-installed task is its first observed
    // execution (no lock taken; observation only).
    #[cfg(feature = "sched-lock1-witness")]
    crate::kernel::schedlock1_witness::trap_entered(shared, cpu, &context);
    let is_syscall = matches!(decode_trap_context(context), TrapEvent::Syscall);

    // U9-QA §2: open the trap-path-active window BEFORE the pre-lock split dispatch, not just
    // around the broad phase. FutexWait's pre-lock route asks `queue_advance_admit_split` whether
    // a drainer will run, and until the window is open the truthful answer here was "no" — so the
    // route was refused `NoTrapDrainer` on this architecture regardless of anything else.
    //
    // `TrapPathWindow` is the SAME owner the shared x86_64/AArch64 entry uses: one flag lifecycle
    // in the tree, not one per bridge. Its `Drop` closes the window on every path that RETURNS —
    // including the split block's early returns below, which previously left the flag untouched
    // because it had not yet been set — and the explicit `settle` before the post-lock drains
    // closes it ahead of the diverging idle/fatal landings, which never unwind.
    let trap_path = crate::arch::trap_entry::TrapPathWindow::establish(cpu);
    let mut queue_advance_committed = false;
    // U9-TIMER2 §2: this trap owes an authoritative queue advance with NO outgoing task. Kept as
    // a local rather than a per-CPU cell precisely because there is no identity to carry: the
    // obligation begins and ends inside this one trap, so nothing can outlive it or be mistaken
    // for another class's deferral.
    let mut timer_idle_queue_advance = false;
    // U9-PAGEFAULT1 §2b: a recovered COW fault is NOT a queue advance and NOT post-work. It is a
    // handled trap that changed no scheduler state, so it carries its own flag and its own skip
    // reason — the same separation the shared bridge makes, for the same reason: reusing either
    // of the others would tell an observer something false about what happened.
    let mut cow_recovered = false;
    let mut cow_result: Option<Result<(), TrapHandleError>> = None;
    // U9-PAGEFAULT1 §2c: the DEMAND route's own pair. Separate from the COW route's for the
    // reason every other disposition here is separate — a borrowed reason tells an observer
    // something false about what happened.
    let mut demand_recovered = false;
    let mut demand_result: Option<Result<(), TrapHandleError>> = None;
    // U9-PAGEFAULT2 §3: the TERMINAL route's result, carried here as the shared bridge carries
    // it. No `_recovered` companion: the terminal route already owns `queue_advance_committed`.
    let mut terminal_result: Option<Result<(), TrapHandleError>> = None;
    // U9-IRQ-UNKNOWN1 §2/§3, U9-IRQ-FINAL §1/§2/§3 — the EXTERNAL INTERRUPT and UNKNOWN routes.
    //
    // The interrupt route no longer refuses on this port. IRQ1 wired it and then declined every
    // arrival because `decode_trap_context` supplied `stval`, which is architecturally 0 for a
    // supervisor external interrupt and is not a controller claim. IRQ-FINAL supplies the
    // identity the delivery owner needed: `yarm_riscv64_trap_bridge` reads the PLIC claim ONCE,
    // at the entry boundary, and carries it in `Riscv64TrapContext::external_claim`.
    //
    // Every one of the claim's three states settles here, before the terminal acquisition. The
    // family branches on the CARRIED claim, never on a re-decode, which is also what keeps an
    // external interrupt out of the Unknown arm below regardless of what the decoder makes of a
    // trap it cannot name.
    let mut irq_handled = false;
    let mut irq_result: Option<Result<(), TrapHandleError>> = None;
    // U9-IRQ-FINAL §3 — the Unknown route's own pair. It is not the IRQ route's: an unknown trap
    // delivered nothing and completed nothing, and borrowing the interrupt arm's reason would
    // tell an observer a device interrupt arrived.
    let mut unknown_handled = false;
    let mut unknown_result: Option<Result<(), TrapHandleError>> = None;
    // QEMU-SMP3 — the reschedule IPI's own pair. It is neither the IRQ route's (nothing was
    // claimed, delivered or completed) nor the Unknown route's (the cause is recognized).
    let mut ipi_handled = false;
    // At the armed idle boundary it owes the SAME idle queue advance the timer's queued-work
    // settlement owes, discharged by the same drain below under its own marker family.
    let mut ipi_idle_queue_advance = false;
    if let Some(arrival) = context.software_interrupt {
        // The entry owner already cleared SSIP and consumed the mailbox; there is no device, no
        // delivery policy and no completion behind it. Anywhere but the idle boundary the CPU
        // returns to what it interrupted: the running task keeps running and the committed
        // enqueue is picked up at this CPU's next scheduling point.
        ipi_handled = true;
        if arrival.at_idle_boundary() {
            ipi_idle_queue_advance = true;
        }
        // RT-SCHED1A (SC-PRI-13): an arrival OFF the idle boundary interrupted a running user task
        // (an S-mode trap is admitted here only at the idle boundary; a running kernel thread takes
        // its own vectors). Under the RT profile it is a scheduling point: the owner re-checks
        // priority and, when it must, commits the SAME transaction the timer's preempting tick
        // does — so it is settled exactly as that arm below is, including the asynchronous
        // preemption snapshot that carries the interrupted register file (no syscall in flight)
        // into the outgoing TCB, and the existing Yield drain installs the next task.
        let mut rt_preempted = false;
        if !ipi_idle_queue_advance
            && let crate::kernel::syscall_split::RtReschedSettlement::Committed { outgoing } =
                crate::kernel::syscall_split::settle_rt_reschedule(
                    shared,
                    cpu,
                    crate::kernel::syscall_split::RT_CAUSE_IPI,
                )
        {
            let restorable = frame.capture_user_context().is_restorable();
            let tagged = restorable && shared.snapshot_async_preempted_split(outgoing, frame);
            crate::yarm_log!(
                "RT_PREEMPT_ASYNC_TAGGED cpu={} outgoing={} tagged={} restorable={}",
                cpu.0,
                outgoing,
                u8::from(tagged),
                u8::from(restorable)
            );
            queue_advance_committed = true;
            rt_preempted = true;
        }
        crate::yarm_log!(
            "RISCV_IPI_SETTLED cpu={} sources=0x{:x} settlement={}",
            cpu.0,
            arrival.sources,
            if ipi_idle_queue_advance {
                "idle_advance_owed"
            } else if rt_preempted {
                "rt_preempt_committed"
            } else {
                "return_to_interrupted"
            }
        );
    }
    if !ipi_handled {
        match context.external_claim {
            Some(claim) => {
                let (result, reason) = settle_riscv_external_claim(shared, cpu, claim);
                // ALWAYS handled. There is no arm left that hands a recognized external
                // interrupt to the broad dispatcher, so the broad arm's own
                // `TrapEvent::ExternalInterrupt` route — which would `route_external_irq` and
                // then write a SECOND completion — is unreachable on this port.
                irq_handled = true;
                irq_result = Some(result);
                crate::yarm_log!(
                    "QUEUE_ADVANCE_BROAD_DISPATCH_SKIPPED cpu={} reason={}",
                    cpu.0,
                    reason
                );
            }
            None => {
                if let TrapEvent::Unknown { arch_code } = decode_trap_context(context) {
                    // U9-IRQ-UNKNOWN1 §3 — production diverges here, and a panic never unwinds
                    // back to `TrapPathWindow::drop`, so the window is retired and settled first.
                    // Both are idempotent.
                    if crate::kernel::boot::strict_unknown_traps() {
                        trap_path.retire();
                        trap_path.settle();
                    }
                    match crate::kernel::syscall_split::try_split_unknown_trap_dispatch(
                        cpu,
                        Some(arch_code),
                    ) {
                        crate::kernel::syscall_split::SplitDispatchDisposition::Complete(
                            result,
                        ) => {
                            unknown_handled = true;
                            unknown_result = Some(result);
                            crate::yarm_log!(
                                "QUEUE_ADVANCE_BROAD_DISPATCH_SKIPPED cpu={} reason={}",
                                cpu.0,
                                "unknown_settled"
                            );
                        }
                        other => {
                            crate::yarm_log!(
                                "IRQ1_UNKNOWN_UNEXPECTED_DISPOSITION cpu={} value={:?}",
                                cpu.0,
                                other
                            );
                            debug_assert!(false, "the Unknown route diverges or settles");
                        }
                    }
                }
            }
        }
    }
    // U9-TM §2: the pre-lock TIMER route, refusing before any claim, tick or mutation when a
    // proof knob is armed or when this tick would preempt.
    let mut post_work_committed = false;
    {
        let is_timer = matches!(decode_trap_context(context), TrapEvent::TimerInterrupt);
        match crate::kernel::syscall_split::try_split_timer_dispatch_at_boundary(
            shared,
            cpu,
            is_timer,
            context.idle_boundary,
        ) {
            crate::kernel::syscall_split::SplitDispatchDisposition::PostWorkCommitted {
                ..
            } => {
                post_work_committed = true;
            }
            crate::kernel::syscall_split::SplitDispatchDisposition::NotHandled => {}
            crate::kernel::syscall_split::SplitDispatchDisposition::QueueAdvanceCommitted => {
                // U9-TIMER1: the PREEMPTING tick, converted. Same contract as the shared bridge —
                // one tick, ack, re-arm and the NR 0 deferral — so the broad dispatcher is skipped
                // and the existing post-lock Yield drain performs the switch.
                //
                // THE ASYNC-PREEMPTION SNAPSHOT, and why the converted route has to take it.
                //
                // RISC-V names three mutually exclusive resume conventions (199E-R1D), and the
                // third one is this stage's: FRESH/STARTUP takes `a0..a5` from the argument
                // mirror; SYSCALL CONTINUATION takes the result lane; ASYNCHRONOUSLY PREEMPTED
                // restores the integer register file verbatim and must NOT touch the mirror. The
                // boundary reads that state from an EXPLICIT tag — `riscv_async_resume_take` — and
                // never infers it.
                //
                // The tag is published by `snapshot_async_preempted_current`, which this bridge
                // calls INSIDE the broad handler, at what its own comment calls the earliest
                // correct point: strictly before the scheduler tick that can yield. The converted
                // preempting timer runs entirely BEFORE that lock is taken, so on this route the
                // broad snapshot never fires. Without a tag the write-back takes the STARTUP arm
                // and installs the argument mirror — for a timer frame, all zeros — over a live
                // computation, and forces `a7 = 0`.
                //
                // Measured on the RISC-V exit oracle, where the production quantum is 10
                // interrupts and the preempting branch is therefore live at the DEFAULT cadence:
                // the process manager was preempted mid-startup, resumed through the startup arm,
                // and never re-entered its receive loop; init stalled forever waiting for a spawn
                // reply. A plain `capture_outgoing_user_context_split` here is not the repair and
                // is actively worse — it overwrites the syscall-argument lane the ordinary resume
                // arms treat as authoritative, which is the defect 199E-R1D's mirror preservation
                // exists to prevent.
                //
                // So this calls the SAME owner the broad path calls, through its rank-2 split
                // twin, keyed on the exact identity the deferral names rather than on `current`,
                // which the transaction has already cleared.
                //
                // The frame is the right one for an INTERRUPT: `advance` is `4` only for
                // `EXC_USER_ECALL`, so `saved_pc` is the interrupted instruction, and all 31 GPRs
                // were mirrored on entry.
                //
                // Gated on the frame actually carrying a user context. The S-mode-origin timer
                // path (`riscv_s_mode_timer_trap`) builds a `TrapFrame::zeroed()` with only
                // `saved_pc` set — it has no register file to save — and is reached only with
                // `current` already cleared, so the transaction declines `NoCurrent` there and no
                // snapshot is owed. `is_restorable` is the existing predicate for exactly this
                // property, so a zeroed frame can never authorize a verbatim restore.
                let outgoing = crate::kernel::boot::yield_dispatch_outgoing(cpu_idx);
                let restorable = frame.capture_user_context().is_restorable();
                let tagged = match (outgoing, restorable) {
                    (Some(tid), true) => shared.snapshot_async_preempted_split(tid, frame),
                    _ => false,
                };
                crate::yarm_log!(
                    "TIMER_SPLIT_PREEMPT_ASYNC_TAGGED cpu={} outgoing={} tagged={} restorable={}",
                    cpu.0,
                    outgoing.unwrap_or(u64::MAX),
                    u8::from(tagged),
                    u8::from(restorable)
                );
                queue_advance_committed = true;
                crate::yarm_log!(
                    "QUEUE_ADVANCE_BROAD_DISPATCH_SKIPPED cpu={} reason=timer_preempt_committed",
                    cpu.0
                );
            }
            crate::kernel::syscall_split::SplitDispatchDisposition::TimerIdleQueueAdvance => {
                // U9-TIMER2 §2: the IDLE-BOUNDARY tick with queued work. The route ticked once,
                // acked and re-armed, and it published NOTHING — there is no outgoing task, so no
                // deferral cell is set and no drain of another class is activated.
                //
                // What is owed is one authoritative queue advance, and this bridge performs it
                // below, after the broad guard is out of the picture. The broad dispatcher is
                // skipped for the ordinary reason: entering it would tick a SECOND time.
                //
                // NO async-preemption snapshot is taken or owed here, and that is the whole
                // difference from the committed-preempt arm above. That arm preserves an outgoing
                // task's register file; this arm HAS no outgoing task. The frame it holds is the
                // S-mode timer entry's `TrapFrame::zeroed()` — `is_restorable()` is false for it
                // by construction — and snapshotting it against any identity would publish a
                // zeroed register file as some task's saved context.
                timer_idle_queue_advance = true;
                queue_advance_committed = true;
                crate::yarm_log!(
                    "QUEUE_ADVANCE_BROAD_DISPATCH_SKIPPED cpu={} reason=timer_idle_advance_committed",
                    cpu.0
                );
            }
            other => {
                crate::yarm_log!(
                    "TIMER_SPLIT_UNEXPECTED_DISPOSITION cpu={} value={:?}",
                    cpu.0,
                    other
                );
                debug_assert!(
                    false,
                    "the timer route yields NotHandled, PostWorkCommitted or QueueAdvanceCommitted"
                );
            }
        }
    }

    // ── U9-PAGEFAULT1 §2b — the pre-lock PAGE FAULT seam, on the bridge that had none ────────
    //
    // §1's second finding: this bridge decoded `PageFault` and went straight to the broad
    // acquisition, so every page fault of every class on this port took it. That was not a
    // refusal that falls back — there was nothing to refuse, because the routes were never
    // consulted. The shared x86_64/AArch64 bridge has consulted them since U9-COW1/U9-FT4.
    //
    // This block is the SAME two dispatch entry points in the SAME order the shared bridge and
    // the broad arm both use — COW for writes first, then terminal — with the same dispositions
    // handled the same way. It introduces no fault policy of its own: which classes are admitted
    // remains `page_fault_route_for`'s answer alone, and that matrix is unchanged by this block.
    // On a port whose matrix rows are still `Broad` this is therefore a strict no-op that makes
    // the ROUTES reachable, which is the prerequisite for admitting anything here at all.
    //
    // RETURN BEHAVIOUR, which is the part architecture-neutrality actually turns on. A recovered
    // COW fault must retry the faulting instruction. On this bridge `sepc` is pre-advanced by 4
    // for `ecall` ONLY — `is_syscall` gates that advance — so a page-fault trap reaches here with
    // `saved_pc` still naming the faulting instruction, and returning `ReturnToCurrent` resumes
    // it. Nothing in this block writes a syscall result lane: a fault has no `a0` to fill, and
    // `frame.syscall_num()` is not consulted.
    {
        let pf = match decode_trap_context(context) {
            TrapEvent::PageFault(f) => Some(f),
            _ => None,
        };
        if pf.is_some() && !cow_recovered {
            match crate::kernel::syscall_split::try_split_cow_page_fault_dispatch(shared, cpu, pf) {
                crate::kernel::syscall_split::SplitDispatchDisposition::NotHandled => {}
                crate::kernel::syscall_split::SplitDispatchDisposition::Complete(result) => {
                    // Success, or a post-allocation failure that rolled its allocation back
                    // exactly. Either way the broad COW handler must NOT run again for this
                    // fault, and the result is carried exactly as the broad arm would have
                    // returned it.
                    cow_recovered = true;
                    cow_result = Some(result);
                }
                other => {
                    crate::yarm_log!(
                        "VM_COW_UNEXPECTED_DISPOSITION cpu={} value={:?}",
                        cpu.0,
                        other
                    );
                    debug_assert!(
                        false,
                        "the COW PageFault route yields NotHandled or Complete"
                    );
                }
            }
        }
        // U9-PAGEFAULT1 §2c: the DEMAND route, between COW and terminal — the broad arm's own
        // order.
        //
        // It carries its OWN flag and its OWN skip reason rather than reusing the COW route's.
        // The two outcomes are structurally identical — a handled trap that changed no scheduler
        // state, whose task resumes at the same instruction — and that is exactly why borrowing
        // would be wrong: an observer reading `reason=cow_recovered` for a demand fault would be
        // told a private copy was made when none was.
        if pf.is_some() && !cow_recovered && !demand_recovered {
            match crate::kernel::syscall_split::try_split_demand_page_fault_dispatch(
                shared, cpu, pf,
            ) {
                crate::kernel::syscall_split::SplitDispatchDisposition::NotHandled => {}
                crate::kernel::syscall_split::SplitDispatchDisposition::Complete(result) => {
                    demand_recovered = true;
                    demand_result = Some(result);
                }
                other => {
                    crate::yarm_log!(
                        "PF1_DEMAND_UNEXPECTED_DISPOSITION cpu={} value={:?}",
                        cpu.0,
                        other
                    );
                    debug_assert!(
                        false,
                        "the demand PageFault route yields NotHandled or Complete"
                    );
                }
            }
        }
        if pf.is_some() && !cow_recovered && !demand_recovered {
            match crate::kernel::syscall_split::try_split_terminal_page_fault_dispatch(
                shared,
                cpu,
                pf,
                Some(&*frame),
                // U9-PAGEFAULT2 §3: THIS trap's authority — the same value this bridge hands the
                // FutexWait drain below, which is what consumes the route's deferral.
                trap_path.authority(),
            ) {
                crate::kernel::syscall_split::SplitDispatchDisposition::NotHandled => {}
                crate::kernel::syscall_split::SplitDispatchDisposition::QueueAdvanceCommitted => {
                    // The route holds a RESERVED `futex_wait_dispatch` deferral, which is the
                    // cell this bridge's own FutexWait drain consumes below — the same drain,
                    // the same exact-token resume convention. `QueueAdvanceCommitted` without a
                    // reservation was the FT3 defect, and the route still returns it only with
                    // one.
                    crate::yarm_log!(
                        "QUEUE_ADVANCE_BROAD_DISPATCH_SKIPPED cpu={} reason=terminal_fault_committed",
                        cpu.0
                    );
                    queue_advance_committed = true;
                }
                crate::kernel::syscall_split::SplitDispatchDisposition::Complete(result) => {
                    // The broad emitter must not run again, so the fault is finished here either
                    // way. U9-PAGEFAULT2 §3 — and the RESULT is carried, as it is on the shared
                    // bridge: the route now settles its own pre-mutation refusals, and the broad
                    // arm's answer to an absent or unknown fault victim is
                    // `Err(TrapHandleError::Syscall(TaskMissing))`, which this entry turns into a
                    // fatal halt. Swallowing it would silently resume a task the kernel could
                    // not identify.
                    terminal_result = Some(result);
                    queue_advance_committed = true;
                }
                other => {
                    crate::yarm_log!(
                        "TERMINAL_FAULT_UNEXPECTED_DISPOSITION cpu={} value={:?}",
                        cpu.0,
                        other
                    );
                    debug_assert!(
                        false,
                        "the terminal PageFault route yields NotHandled, QueueAdvanceCommitted or Complete"
                    );
                }
            }
        }
        // BL2-a — a USER instruction the CPU refused (an illegal instruction in U-mode). The
        // task's fault, settled by the same terminal owners, with the same disposition handling
        // and the same reserved deferral as the terminal page fault above: a committed transition
        // skips the broad dispatcher and is drained by this bridge's FutexWait drain below; a
        // `Complete` carries its result through `terminal_result`. Mutually exclusive with the
        // page-fault routes by decode. It used to decode as `Unknown`, whose production policy
        // halts the kernel.
        if let TrapEvent::UserInstructionFault(fault) = decode_trap_context(context) {
            match crate::kernel::syscall_split::try_split_user_instruction_fault_dispatch(
                shared,
                cpu,
                Some(fault),
                Some(&*frame),
                trap_path.authority(),
            ) {
                crate::kernel::syscall_split::SplitDispatchDisposition::NotHandled => {}
                crate::kernel::syscall_split::SplitDispatchDisposition::QueueAdvanceCommitted => {
                    crate::yarm_log!(
                        "QUEUE_ADVANCE_BROAD_DISPATCH_SKIPPED cpu={} reason=user_instruction_fault_committed",
                        cpu.0
                    );
                    queue_advance_committed = true;
                }
                crate::kernel::syscall_split::SplitDispatchDisposition::Complete(result) => {
                    terminal_result = Some(result);
                    queue_advance_committed = true;
                }
                other => {
                    crate::yarm_log!(
                        "USER_INSTRUCTION_FAULT_UNEXPECTED_DISPOSITION cpu={} value={:?}",
                        cpu.0,
                        other
                    );
                    debug_assert!(
                        false,
                        "the user instruction-fault route yields NotHandled, QueueAdvanceCommitted or Complete"
                    );
                }
            }
        }
    }

    // ── Phase 1: pre-lock split dispatch — DebugLog (NR 15) ONLY ──
    // Stage 196B/196C: RISC-V enables exactly TWO split-dispatch retirement classes,
    // DebugLog (NR 15) and FutexWake (NR 10). The RISC-V trap bridge has ALREADY
    // imported the syscall ABI into the portable frame (a7→nr, a0..a5→args), so the
    // split ABI is present; we gate the split dispatcher to those two NRs explicitly
    // here so that the shared `try_split_dispatch_into_frame` (which also knows
    // IpcRecv / VmBrk / ControlPlaneSetCnodeSlots) can NEVER
    // service any other class on RISC-V. Both classes are serviced off the global
    // lock and return EARLY (skipping the broad-lock phase + the active flag
    // entirely): DebugLog is a pure read, and FutexWake only mutates waiter/run-queue
    // state without switching the CALLER (it stays `current`). Neither needs a
    // post-lock drain, so the RISC-V bridge's existing same-task ecall write-back
    // (sepc+4 once, sstatus preserved, a0 result lane from `set_ok`) finalizes them.
    // Every other syscall falls through to the unchanged broad-lock handler once.
    let nr = frame.syscall_num();
    // Stage 199A2C2 / Stage 199D (RISC-V readiness blocker 1): admit IpcCall (NR 6) + IpcReply
    // (NR 7) into the shared split dispatcher through the CANONICAL admission predicate, so the
    // off-lock request/reply gates run on RISC-V. The RISC-V bridge has already imported a7→nr +
    // a0..a5→args into the portable frame, so all six arguments are present. With admission
    // closed, NR6/NR7 are NOT split-eligible and fall through UNCHANGED to the broad-lock handler
    // (a normal boot is byte-identical). A handled NR6/NR7 finalizes via the SAME same-task ecall
    // write-back as DebugLog/FutexWake (sepc+4 once, sstatus preserved, a0 result lane from
    // `set_ok`) → `ReturnToCurrent`.
    //
    // This asks `ipccall_direct_admission_enabled()`, NOT `ipccall_direct_proof_enabled()`. The
    // two are equal on RISC-V *today* — admission is `production || proof` and production is
    // `cfg!(target_arch = "x86_64")`, so on RISC-V it is `false || proof` — which is exactly why
    // the swap is behaviour-preserving. What it buys is the future: while this asked the proof
    // gate directly, flipping the RISC-V production predicate would have been a SILENT NO-OP,
    // because `nr` would never reach `try_split_dispatch_into_frame`. Every one of the three
    // questions — ABI import (unconditional on this bridge), whitelist admission (here) and
    // direct-handler reachability (`syscall_split::try_split_dispatch_into_frame`) — now flows
    // through the one canonical helper.
    let is_ipc_direct = (nr == crate::kernel::syscall::SYSCALL_IPC_CALL_NR
        || nr == crate::kernel::syscall::SYSCALL_IPC_REPLY_NR)
        && crate::kernel::boot::ipccall_direct_admission_enabled();
    // U9-QA §2: FutexWait (NR 9) joins the RISC-V split classifier. It is the one SWITCHING class
    // admitted here, and it is admitted because this architecture has the apply convention it
    // needs: `direct_dispatch_resume_incoming` — SATP activation with the `sfence.vma` inside
    // `write_satp`, the exact saved user context applied to the live frame, the exact parked
    // completion consumed — which the Stage 196E FutexWait drain below already drives, live, off
    // the broad lock. What was missing was never the restore; it was that admission asked the
    // STASH convention's preconditions of a caller that stashes nothing.
    // Stage 199G-B §2: IpcRecvTimeout (NR 5) joins the RISC-V whitelist. This is the gate the
    // directive names — the shared route is architecture-neutral, but on RISC-V it is reachable
    // only for an NR listed here, so without this line NR 5 would keep its terminal broad edge on
    // this architecture no matter what the route admits. What the class needs from RISC-V it has:
    // the homologous D2-recv drain below (`d2_recv_reverify_blocked`,
    // `d2_recv_dispatch_step_mut`, `direct_dispatch_resume_incoming`), live since U4. NR 2 is
    // deliberately NOT added — that is a separate class with its own witness, and §2 says not to
    // disturb its admission.
    // 199G-C4 §1: IpcSend (NR 1) joins the RISC-V whitelist. The route is
    // architecture-neutral, but on RISC-V it is reachable only for an NR listed here, so
    // without this line NR 1 would keep its terminal broad edge on this architecture no matter
    // what the route admits. What the class needs from RISC-V it has: the post-work drain below
    // (which owns the delivery executors and the U6 blocking-send commit) and the homologous
    // D2-SEND drain after it, both live since U4/U6. And `sepc` is pre-advanced by the bridge
    // before this point, so a parked sender's captured context already names the instruction
    // after its `ecall`.
    let split_eligible = is_syscall
        && (nr == crate::kernel::syscall::SYSCALL_DEBUG_LOG_NR
            || nr == crate::kernel::syscall::SYSCALL_FUTEX_WAKE_NR
            // FUTEX-REQUEUE1: FutexCmpRequeue (NR 17), split from birth (non-switching, NR 10's
            // shape). Absent here it would take the terminal broad edge on this port.
            || nr == crate::kernel::syscall::SYSCALL_FUTEX_CMP_REQUEUE_NR
            // SCHED-TIME-FOUNDATION1 B: ClockGetTime / ClockSetRealtime (NR 18 / 19), split from
            // birth (non-switching, NR 10's shape).
            || nr == crate::kernel::syscall::SYSCALL_CLOCK_GETTIME_NR
            || nr == crate::kernel::syscall::SYSCALL_CLOCK_SET_REALTIME_NR
            // VFS-CORRECT1C: IpcCallerSession (NR 21), split from birth (non-switching, NR 18's
            // shape). Absent here it would be settled as an unassigned number on this port.
            || nr == crate::kernel::syscall::SYSCALL_IPC_CALLER_SESSION_NR
            // VFS-LIFETIME1: CapRelinquish (NR 22), split from birth (non-switching, NR 21's
            // shape). Absent here it would be settled as an unassigned number on this port.
            || nr == crate::kernel::syscall::SYSCALL_CAP_RELINQUISH_NR
            || nr == crate::kernel::syscall::SYSCALL_FUTEX_WAIT_NR
            // SCHED-TIME-FOUNDATION1 C: ClockNanosleep (NR 20), the FutexWait family's second
            // switching member (same park tail, same deferral).
            || nr == crate::kernel::syscall::SYSCALL_CLOCK_NANOSLEEP_NR
            || nr == crate::kernel::syscall::SYSCALL_IPC_RECV_TIMEOUT_NR
            // U9-RECV-FINAL §1: IpcRecv (NR 2). It was the ONE recognized IPC syscall this
            // whitelist still excluded, and the exclusion was the single largest residual in the
            // receive family: with NR 2 absent, every `IpcRecv` on this port — the queued
            // deliveries as much as the blocking ones — went to the terminal broad dispatcher,
            // while the same traps were served pre-lock on the other two.
            //
            // It was never structural. The blocking route's own gate said so — "RISC-V is
            // excluded for want of a live witness, not for a structural reason: its D2-recv drain
            // is the same shape" — and NR 5, which shares that route step for step, has been
            // admitted here all along. §4 supplies the witness the exclusion was waiting on.
            //
            // The shape is the one this port already runs for the other switching classes: a
            // parked receive answers `QueueAdvanceCommitted`, the existing D2-recv drain performs
            // the advance, and the bridge's own capture carries the advanced `sepc` into the
            // outgoing TCB.
            || nr == crate::kernel::syscall::SYSCALL_IPC_RECV_NR
            || nr == crate::kernel::syscall::SYSCALL_IPC_SEND_NR
            // U9-MO2 §4: CreateInitramfsFileSliceMo (NR 28). Same reason as the classes above
            // — the route is architecture-neutral but reachable here only for a listed NR. It
            // neither blocks nor switches, so it finalizes through the same same-task ecall
            // writeback DebugLog uses (sepc+4 once, sstatus preserved, a0 from `set_ok`).
            || nr == crate::kernel::syscall::SYSCALL_CREATE_INITRAMFS_FILE_SLICE_MO_NR
            // U9-SPAWN1 SP-2: SpawnThread (NR 11). Same reason as the classes above — the route
            // is architecture-neutral but reachable here only for a listed NR. It neither blocks
            // nor switches, so it finalizes through the same same-task ecall writeback DebugLog
            // uses (sepc+4 once, sstatus preserved, a0 from `set_ok`).
            || nr == crate::kernel::syscall::SYSCALL_SPAWN_THREAD_NR
            // U9-SPAWN-TXN3 §4: SpawnProcess (NR 23) and SpawnFromMemoryObject (NR 29), the last
            // two live production classes with a terminal broad edge. Same reason as the classes
            // above — the routes are architecture-neutral but reachable here only for a listed
            // NR. Neither blocks nor switches: each runs the one generic spawn transaction and
            // returns the child TID plus the packed capability word in the caller's own frame,
            // so both finalize through the same same-task ecall writeback DebugLog uses
            // (sepc+4 once, sstatus preserved, a0/a1 from `set_ok`). The child is enqueued,
            // never dispatched, so the caller is still current when this trap returns.
            || nr == crate::kernel::syscall::SYSCALL_SPAWN_PROCESS_NR
            || nr == crate::kernel::syscall::SYSCALL_SPAWN_FROM_MEMORY_OBJECT_NR
            // U9-FORK1 §4: Fork (NR 12). Same shape as the two spawn classes — it neither blocks
            // nor switches, finalizes through the same same-task ecall writeback (sepc+4 once,
            // sstatus preserved, a0 from `set_ok`), and enqueues the child rather than
            // dispatching it, so the caller is still current when this trap returns.
            || nr == crate::kernel::syscall::SYSCALL_FORK_NR
            // U9-REAP1 §4: ReapFaultedTask (NR 31). Same shape as the classes above — it neither
            // blocks nor switches (the target was released by the scheduler at fault time, long
            // before this call), so it finalizes through the same same-task ecall writeback
            // (sepc+4 once, sstatus preserved, a0 from `set_ok`) and the calling PM is still
            // current when this trap returns.
            || nr == crate::kernel::syscall::SYSCALL_REAP_FAULTED_TASK_NR
            // U9-EXIT1 §5: ExitCurrentTask (NR 16). Unlike every other class on this list it is
            // SWITCHING and never returns: it finalizes no frame, advances no sepc and writes no
            // a0, because the task it belonged to is gone. Its queue advance is the existing
            // deferral + drain, exactly as FutexWait's is.
            || nr == crate::kernel::syscall::SYSCALL_EXIT_CURRENT_TASK_NR
            // U9-RESIDUAL1 §3: Yield (NR 0). Same reason as every class above — the route is
            // architecture-neutral but reachable here only for a listed NR, and without this line
            // NR 0 would keep its terminal broad edge on this architecture no matter what the route
            // admits. Its absence was measured, not assumed: three qualifying RISC-V boots showed
            // `YIELD_SPLIT_COMMITTED = 0` AND `YIELD_SPLIT_REFUSED = 0` — the route was not
            // declining, it was never being reached.
            //
            // It is SWITCHING, like NR 16 and NR 9: it finalizes the caller's own frame (a0 = 0
            // from `set_ok`, with `sepc` already pre-advanced by this bridge) and then hands the
            // CPU to the post-lock Yield drain, which performs the authoritative queue-advancing
            // dispatch, the SATP activation and the incoming frame restore. That drain
            // (`RISCV_YIELD_DISPATCH_*`, Stage 196G) has been live and default-on here since it
            // landed, so what the class needs from this architecture it demonstrably has.
            //
            // Unlike NR 16, the caller IS resumed later, so its frame must be finalized — which is
            // the same requirement FutexWait has, and it is met the same way.
            || nr == crate::kernel::syscall::SYSCALL_YIELD_NR
            // U9-VM-ENTRY1: VmMap (NR 3), VmAnonMap (NR 13) and VmBrk (NR 14). Same reason as
            // every class above — the routes are architecture-neutral but reachable here only for
            // a listed NR, and their absence was not a decline: NR 14's Stage 114 shrink route has
            // existed since then and could never once have run on this architecture, because this
            // list is what decides whether `try_split_dispatch_into_frame` is called at all.
            //
            // All three are NON-SWITCHING: they map, unmap or move a break and return to the same
            // caller, so each finalizes through the same same-task ecall writeback DebugLog uses
            // (sepc+4 once, sstatus preserved, a0/a1 from `set_ok`). None blocks, none yields,
            // none changes address space, and no queue is advanced.
            || nr == crate::kernel::syscall::SYSCALL_VM_MAP_NR
            || nr == crate::kernel::syscall::SYSCALL_VM_ANON_MAP_NR
            || nr == crate::kernel::syscall::SYSCALL_VM_BRK_NR
            // U9-XFER1 §3: NR 4 `TransferRelease`, on the same terms. It is NON-SWITCHING —
            // it unmaps a range, revokes a capability and returns to the same caller — so it
            // finalizes through the same same-task ecall writeback the three above it use.
            || nr == crate::kernel::syscall::SYSCALL_TRANSFER_RELEASE_NR
            // U9-XFER2 §3: NR 30 `RecvSharedV3`, on the same terms. It is NON-SWITCHING for
            // the receiver — it may wake a blocked SENDER, but the caller itself returns
            // normally — so it finalizes through the same same-task ecall writeback.
            || nr == crate::kernel::syscall::SYSCALL_RECV_SHARED_V3_NR
            // U9-TERMINAL-FINAL §3: ControlPlaneSetCnodeSlots (NR 8) — the LAST class missing
            // from this list, and the one that produced the only measured terminal-acquisition
            // arrival in the whole programme (`TERMINAL_BROAD_DISPATCH_ENTER cpu=0
            // event=Syscall nr=8`, RISC-V core smoke).
            //
            // The arrival was NOT the argument refusal U9-TERMINAL-FINAL §1 settled. It was this
            // omission: with NR 8 absent from this whitelist the shared dispatcher was never
            // called for it on this port, so every NR 8 — valid or not — went to the terminal
            // broad dispatcher while x86_64 served the same trap pre-lock. That is the same
            // shape U9-RECV-FINAL §1 found for NR 2 and U9-MO2 §4 for NR 28.
            //
            // Nothing about the class needs anything this port lacks. NR 8 is the ORIGINAL split
            // class (Stage 28) and it is the simplest one on the list: a pure rank-4 capability
            // resize that neither blocks, switches, defers nor reads user memory. It finalizes
            // through the same same-task ecall writeback DebugLog uses (sepc+4 once, sstatus
            // preserved, a0/a1 from `set_ok`), and the caller is still current when the trap
            // returns.
            || nr == crate::kernel::syscall::SYSCALL_CONTROL_PLANE_SET_CNODE_SLOTS_NR
            || is_ipc_direct);

    // ── U9-CLOSURE-ACCEPTANCE §2 — the foundation oracle's arming, and the task that ENTERED ──
    //
    // The oracle's contract is publish → post-lock drain → return to the SAME task. Until
    // U9-TERMINAL-FINAL §3 the publish sat inside the broad `with_cpu` closure, which only ran for
    // a syscall trap that NO split route had committed — the non-committed fall-through — so the
    // one-shot always fired on a trap that returned to its caller (PM's NR 8 on the delivered
    // workload: `PUBLISH_OK tid=3 → DRAIN_OK tid=3 → USER_RETURN_OK tid=3`, strict green at
    // `e44c9b7b`).
    //
    // §3 moved the publish below the split dispatch without carrying that prerequisite with it.
    // With NR 8 now served pre-lock, the first trap to reach the publish was an NR 5 blocking
    // receive that had ALREADY committed a queue advance and cleared `current`, so it published
    // `unwrap_or(0)` of an empty slot and the drain reported `task_switched`.
    //
    // So the identity is captured HERE, before any route can change it, and published only on
    // the two dispositions that return to the task that entered: a split route's `Complete(_)`
    // and the non-committed fall-through. A committed disposition does not publish; the one-shot
    // stays armed for the next syscall, exactly as it did when those traps never reached the
    // closure. An empty slot publishes nothing — a token is never fabricated.
    let oracle_arm = is_syscall
        && crate::kernel::boot::riscv_post_lock_foundation_oracle_enabled()
        && !RISCV_POST_LOCK_FOUNDATION_ORACLE_DONE_FLAG.load(Ordering::Acquire);
    let oracle_entering = if oracle_arm && cpu_idx < MAX_CPUS {
        shared.current_tid_split_read(cpu)
    } else {
        None
    };

    if split_eligible {
        // Per-class one-shot latch so BOTH DebugLog + FutexWake markers appear once (without
        // flooding). NR6/NR7 emit their arch-tagged retirement markers from the drain (kernel), not
        // here, so they never touch the DebugLog/FutexWake latches.
        let log_split = if nr == crate::kernel::syscall::SYSCALL_DEBUG_LOG_NR {
            !RISCV_DEBUGLOG_SPLIT_MARKERS_LOGGED.swap(true, Ordering::Relaxed)
        } else if nr == crate::kernel::syscall::SYSCALL_FUTEX_WAKE_NR {
            !RISCV_FUTEXWAKE_SPLIT_MARKERS_LOGGED.swap(true, Ordering::Relaxed)
        } else if nr == crate::kernel::syscall::SYSCALL_SPAWN_PROCESS_NR
            || nr == crate::kernel::syscall::SYSCALL_SPAWN_FROM_MEMORY_OBJECT_NR
            || nr == crate::kernel::syscall::SYSCALL_FORK_NR
            // U9-REAP1 §4/§6: NR 31 joins the per-invocation list for the same reason. §6 asserts
            // that split NR 31 equals the successful-reap count, which a one-shot latch could not
            // express: after the first reap the marker would stop, and three working reaps would
            // look identical to one.
            || nr == crate::kernel::syscall::SYSCALL_REAP_FAULTED_TASK_NR
        {
            // U9-SPAWN-TXN3 §4/§6: NOT latched, deliberately.
            //
            // Both spawn classes finalize through `Complete`, and on this architecture that
            // disposition's marker was emitted only under the two one-shot latches above — so a
            // spawn route that ran perfectly left NO evidence, and the terminal-edge count could
            // not be measured here at all. (That is what made an earlier reading of this pass
            // look like a routing failure on RISC-V when the routes were in fact working: the
            // oracle was blind, not the path.)
            //
            // Per-invocation is what §6 needs — it asserts `split=3` for NR 23 and `split=5` for
            // NR 29 — and the volume is exactly those eight lines per boot.
            true
        } else {
            false
        };
        if log_split {
            crate::yarm_log!("RISCV_SPLIT_ABI_IMPORT_OK nr={}", nr);
        }
        let disposition =
            crate::kernel::syscall_split::try_split_dispatch_into_frame(shared, cpu, frame);
        // U9-QA §2: the COMMITTED disposition. The pre-lock route published `Blocked(Futex)` and
        // cleared `current`, so this trap may neither enter the broad dispatcher (which would
        // re-execute FutexWait against an already-blocked task and advance the queue a second
        // time) nor `sret` through the parked caller's own frame.
        //
        // It falls through instead, to the SAME Stage 196E FutexWait drain that has settled the
        // in-lock deferral since it landed. That drain consumes the one existing deferral, runs the
        // one authoritative selection step, and applies the exact-token resume — so `Switch`
        // becomes `ReturnToIncoming`, a declined selection becomes `ReturnToCurrent`, and an empty
        // run queue becomes the unchanged RISC-V S-mode WFI idle settlement. No RISC-V-specific
        // scheduler, no second stash and no second drain is introduced.
        //
        // The outgoing user context is captured HERE, before the drain overwrites the live frame
        // with the incoming task's, and keyed on the identity the deferral itself carries.
        //
        // Stage 199G-B §2: the identity is read from whichever deferral the route actually
        // published, not from FutexWait's alone. A blocking receive publishes the D2-RECV
        // deferral, so asking only `futex_wait_dispatch_outgoing` returned `None` and captured
        // NOTHING — leaving the parked receiver's saved context still describing the trapping
        // `ecall` rather than the instruction after it, so the later exact-token resume re-entered
        // at the wrong pc and took an instruction page fault (`arch_code=0xc`). The two deferrals
        // are mutually exclusive within one trap (each route reserves its own before publishing),
        // so taking the first live one is unambiguous. `d2_recv_dispatch_outgoing` is the SAME
        // accessor this bridge's D2-recv drain reads below; no new state is introduced.
        if matches!(
            disposition,
            crate::kernel::syscall_split::SplitDispatchDisposition::QueueAdvanceCommitted
        ) {
            //
            // U9-RESIDUAL1 §3: the Yield deferral joins the chain, and it had to. This bridge does
            // NOT call `finalize_split_handled_syscall` — RISC-V pre-advances `sepc` before this
            // point, so THIS CAPTURE is the only thing that carries the advanced pc into the
            // outgoing task's TCB. With NR 0 published on a deferral no accessor here read,
            // `outgoing` was `None`, `captured=0`, and the yielding caller's saved context still
            // named its own `ecall`; the drain's exact-token resume then re-entered at that `ecall`
            // and the task yielded again, forever. Live: three yields and the boot made no further
            // progress.
            //
            // That is the third time this exact chain has been the defect — FutexWait alone missed
            // the blocking receive (199G-B §2) and the blocking send (199D-DW2) the same way — and
            // it is why the shared x86_64/AArch64 bridge survives the same omission while this one
            // does not: there `finalize_split_handled_syscall` commits the advanced PC separately,
            // so the capture is the register file only. That bridge is deliberately left unchanged;
            // its Yield path is proven live over 4096 yields per boot on both architectures.
            let futex_wait_outgoing = crate::kernel::boot::futex_wait_dispatch_outgoing(cpu_idx);
            let outgoing = futex_wait_outgoing
                .or_else(|| crate::kernel::boot::d2_recv_dispatch_outgoing(cpu_idx))
                .or_else(|| crate::kernel::boot::yield_dispatch_outgoing(cpu_idx));
            // U9-EXIT1 §3: never save the exiting frame. This capture exists so a task that will
            // be RESUMED restarts at the right pc; an exiting task is never resumed, so capturing
            // would at best be pointless and at worst record a corpse's registers into a TCB a
            // later reap still reads.
            let exiting = crate::kernel::boot::exit_queue_advance_pending(cpu_idx)
                .is_some_and(|(et, _)| Some(et) == outgoing);
            // RISCV-PARK-RET1 — the route's `set_ok` reached only the frame's result FIELDS, which
            // become `a0..a2` only when a trap returns through its own frame. This caller will be
            // resumed later from the context captured below, and every resume arm reads the result
            // from that context's register and argument lanes — which still held the syscall's own
            // arguments, so a parked `FutexWait` resumed with its futex address in `a0` and the
            // user runtime read it as an error. For a class whose result is final at the park
            // (FutexWait, Yield) the result is committed into those lanes HERE, before the capture
            // that carries it; a blocking receive's result belongs to its later completion.
            let committed = crate::kernel::boot::riscv_commit_final_park_result(cpu_idx, frame);
            let captured = if exiting {
                false
            } else {
                outgoing
                    .map(|t| {
                        // VM-COPYOUT3: a delivery made into this receive before the capture keeps
                        // its result.
                        if futex_wait_outgoing.is_none()
                            && crate::kernel::boot::d2_recv_dispatch_outgoing(cpu_idx) == Some(t)
                        {
                            shared.capture_outgoing_recv_user_context_split(t, frame)
                        } else {
                            shared.capture_outgoing_user_context_split(t, frame)
                        }
                    })
                    .unwrap_or(false)
            };
            // AP-SCHED1 §4 — a RECEIVE's park capture must not erase a completion already
            // published for that receive. The waiter is visible to other CPUs from its
            // publication, before this capture; with two dispatching CPUs a remote completion
            // (a timeout, a server death, an undelivered wake's `WouldBlock`) can land in between
            // and be overwritten by the live frame's syscall arguments — measured live, a receiver
            // resuming with its capability number as the result. Only at THIS capture does a
            // record of the current receive generation necessarily belong to this receive, so the
            // re-application is scoped to it.
            if captured
                && futex_wait_outgoing.is_none()
                && let Some(t) = outgoing
                && crate::kernel::boot::d2_recv_dispatch_outgoing(cpu_idx) == Some(t)
            {
                shared.reapply_parked_recv_completion_split(t);
            }
            crate::yarm_log!(
                "YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr={} cpu={} result=queue_advance_committed outgoing={} captured={} committed={} a0={}",
                nr,
                cpu.0,
                outgoing.unwrap_or(u64::MAX),
                u8::from(captured),
                u8::from(committed),
                frame.user_gpr(10)
            );
            crate::yarm_log!(
                "QUEUE_ADVANCE_BROAD_DISPATCH_SKIPPED cpu={} reason=publication_committed",
                cpu.0
            );
            queue_advance_committed = true;
        }
        // 199G-C4 §2 — the POST-WORK committed disposition, the RISC-V cell of the same
        // control flow the shared bridge runs: skip the broad dispatcher exactly once and fall
        // through — no early return — to the post-work drain below, which owns both the
        // delivery executors and the U6 blocking-send commit.
        //
        // `finalize_syscall` is the route's own answer. RISC-V's ret lanes are written by the
        // canonical return path rather than by an explicit finalize call, so a completed send
        // needs nothing extra here; a PARKED sender needs the opposite — no result written on
        // its behalf — and gets it, because this arm writes none either way.
        // U9-RECV-BLOCK2 §2 — THE UNSETTLED RECEIVE, settled by this bridge.
        //
        // Its predecessor jumped from the syscall body into `riscv_trap_halt`, which skipped the
        // typed idle this port's landing is built on and left the dispatch window open. Here the
        // obligations are discharged in order and the landing is the typed `EnterKernelIdle` the
        // bridge already owns — the same one `riscv_trap_halt` is reached THROUGH.
        if let crate::kernel::syscall_split::SplitDispatchDisposition::BlockUnsettled(unsettled) =
            disposition
        {
            let entering = unsettled.entering;
            let outcome = unsettled.outcome;
            let identity = crate::runtime::SplitReturnIdentity {
                tid: entering.tid,
                asid: entering.asid,
            };
            // (1) THE CONTINUATION, first, and only where nothing can dispatch the task while it
            // is being written. The frame already carries this receive's canonical answer, and
            // `sepc` is the one THIS BRIDGE pre-advanced past the `ecall` before
            // `handle_trap_entry` — so capturing it verbatim preserves a COMPLETED syscall, and
            // no `+4` or `-4` is introduced here or anywhere else.
            let captured = outcome.may_capture_continuation()
                && shared.split_return_commit_context_split(identity, frame.capture_user_context());
            // (2) PUBLICATION, strictly after the capture.
            let published = captured && shared.enqueue_task_split(cpu, entering.tid).is_ok();
            crate::yarm_log!(
                "IPC_RECV_SPLIT_UNSETTLED_BRIDGE cpu={} tid={} asid={} outcome={} captured={} published={} dispatcher_owns={}",
                cpu.0,
                entering.tid,
                entering.asid.0,
                outcome.slug(),
                u8::from(captured),
                u8::from(published),
                u8::from(outcome.dispatcher_already_owns_task())
            );
            // (3) Idling is a settlement only when SOMETHING will run this task again. An
            // `Unpublished` task whose capture or publication failed is reachable by nothing, and
            // this port's own contract for that state is the canonical error path, never a silent
            // idle — the same rule `RISCV_BLOCKED_IDLE_NO_PROVENANCE` enforces one level down.
            // THIS CPU'S SLOT MUST BE CLEAR before the typed idle is licensed — the same check
            // the shared bridge makes, and the same one this port's own idle arm enforces one
            // level down as `RISCV_TYPED_IDLE_INVARIANT_VIOLATION`. Making it here names the
            // settlement that produced the state rather than reporting it as an anonymous
            // invariant break.
            let slot = shared.current_tid_split_read(cpu);
            let slot_clear = matches!(slot, None | Some(0)) || slot == Some(entering.tid);
            if !(outcome.dispatcher_already_owns_task() || published) || !slot_clear {
                crate::yarm_log!(
                    "IPC_RECV_SPLIT_UNSETTLED_FATAL cpu={} tid={} outcome={} slot={:?} reason={}",
                    cpu.0,
                    entering.tid,
                    outcome.slug(),
                    slot,
                    if slot_clear {
                        "task_reachable_by_nothing"
                    } else {
                        "current_slot_holds_another_task"
                    }
                );
                // The ESTABLISHED architecture-neutral terminal for exactly this class of
                // state — `DISPATCH_TORN_FATAL … reason=scheduler_task_table_disagree` — and that
                // is what this is: the task table says `Runnable` while the scheduler holds it
                // nowhere at all.
                crate::runtime::dispatch_torn_fatal(cpu, entering.tid, "ipc_recv_unsettled");
            }
            crate::yarm_log!(
                "QUEUE_ADVANCE_BROAD_DISPATCH_SKIPPED cpu={} reason=recv_unsettled",
                cpu.0
            );
            return Ok(RiscvTrapEntryOutcome::EnterKernelIdle {
                reason: RiscvIdleReason::BlockUnsettled,
            });
        }
        if let crate::kernel::syscall_split::SplitDispatchDisposition::PostWorkCommitted {
            finalize_syscall,
        } = disposition
        {
            crate::yarm_log!(
                "YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr={} cpu={} result=post_work_committed finalized={}",
                nr,
                cpu.0,
                u8::from(finalize_syscall)
            );
            crate::yarm_log!(
                "QUEUE_ADVANCE_BROAD_DISPATCH_SKIPPED cpu={} reason=post_work_committed",
                cpu.0
            );
            post_work_committed = true;
        }
        if let crate::kernel::syscall_split::SplitDispatchDisposition::Complete(result) =
            disposition
        {
            match result {
                Ok(()) => {
                    // The class helper already wrote the success lanes via `set_ok`
                    // and emitted its arch-tagged GLOBAL_LOCK_RETIRE_CLASS_{BEGIN,DONE}
                    // (and, for FutexWake, FUTEX_WAKE_SPLIT_{BEGIN,DONE}) markers. Skip
                    // the broad-lock phase: the active flag is NOT set, so no drain is
                    // owed and nothing is left true across the sret.
                    if log_split {
                        crate::yarm_log!(
                            "YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr={} cpu={} result=ok",
                            nr,
                            cpu.0
                        );
                        crate::yarm_log!("RISCV_SPLIT_FINALIZE_OK nr={} result=ok", nr);
                    }
                    riscv_drain_split_complete_post_work(shared, cpu, frame, nr)?;
                    riscv_foundation_oracle_returning_trap(shared, cpu, oracle_entering);
                    return Ok(RiscvTrapEntryOutcome::ReturnToCurrent);
                }
                Err(TrapHandleError::Syscall(e)) => {
                    // A normal syscall error produced on the split path is encoded
                    // into the frame and returned to userspace (parity with the
                    // global-lock path); the split path stashed no switch plan.
                    frame.set_err(e.code());
                    if log_split {
                        crate::yarm_log!(
                            "YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr={} cpu={} result=handled_err code={}",
                            nr,
                            cpu.0,
                            e.code()
                        );
                        crate::yarm_log!("RISCV_SPLIT_FINALIZE_OK nr={} result=handled_err", nr);
                    }
                    riscv_drain_split_complete_post_work(shared, cpu, frame, nr)?;
                    riscv_foundation_oracle_returning_trap(shared, cpu, oracle_entering);
                    return Ok(RiscvTrapEntryOutcome::ReturnToCurrent);
                }
                // A genuine kernel-side failure (e.g. MissingTrapFrame) — propagate.
                Err(other) => return Err(other),
            }
        }
        // The helper declined (`NotHandled`: unavailable requester, or a FutexWake
        // validation miss that the global-lock path must encode canonically) —
        // fall through to the unchanged broad-lock handler exactly once.
    }

    // ── Stage 197B NEGATIVE oracle (default-off) ──
    // Force a GENUINE internal trap-handling error on the FIRST syscall from a LIVE current task.
    // The current task is provably live here (a user syscall trap; `current != 0`), so this is
    // NOT an idle condition. The bridge must take the fatal `RISCV_TRAP_HANDLE_FAILED` path — it
    // must NEVER read this `Err` as a FutexWait typed-idle success. This proves the error/idle
    // separation directly.
    if is_syscall && crate::kernel::boot::riscv_typed_outcome_internal_error_oracle_enabled() {
        let cur = shared.current_tid_authoritative(cpu).unwrap_or(0);
        if cur != 0
            && !RISCV_TYPED_OUTCOME_INTERNAL_ERROR_ORACLE_FIRED.swap(true, Ordering::Relaxed)
        {
            crate::yarm_log!(
                "RISCV_TYPED_OUTCOME_INTERNAL_ERROR_ORACLE_BEGIN cpu={} current={}",
                cpu.0,
                cur
            );
            return Err(TrapHandleError::Syscall(
                crate::kernel::syscall::SyscallError::Internal,
            ));
        }
    }

    // One-shot latch for the structural markers. Consumed HERE (after the DebugLog
    // early-return), so a split-DebugLog trap — which never reaches the broad-lock
    // phase — does NOT swallow the latch; the markers fire on the first trap that
    // actually runs the broad-lock phase (a timer/IRQ or non-DebugLog syscall).
    let log_structural = !RISCV_SHARED_TRAP_MARKERS_LOGGED.swap(true, Ordering::Relaxed);
    if log_structural {
        crate::yarm_log!("RISCV_SHARED_TRAP_ENTRY_BEGIN cpu={}", cpu.0);
    }

    // ── Phase 2: run the canonical handler in-lock ──
    // The active flag was set by `TrapPathWindow::establish` above — earlier than this point, so
    // the pre-lock split route sees it too — and the blocked-waiter producers still observe a real
    // drainer will run (deferred-snapshot path). The window is closed after the broad phase, below.
    if log_structural {
        crate::yarm_log!("RISCV_GLOBAL_LOCK_DROP_ACTIVE_SET cpu={}", cpu.0);
    }

    // ── U9-TERMINAL-FINAL §3 — THE FOUNDATION-ORACLE PUBLISH, on its own prerequisites ───────
    //
    // It used to sit INSIDE the `with_cpu` closure below, which made a default-off diagnostic a
    // reason for the terminal acquisition to exist: deleting the acquisition would have deleted
    // the publish with it, and the drain further down would have found an empty token on every
    // boot with the knob armed.
    //
    // Nothing about the token changes. The prerequisites are the ones it always had and they are
    // all decidable here: a SYSCALL trap (`is_syscall`), the knob armed, the one-shot not yet
    // fired, a valid CPU index, and a post-lock drain downstream — which is this same function,
    // unconditionally, a few hundred lines below.
    //
    // The IDENTITY is preserved exactly, including the +1 bias that makes 0 mean "nothing
    // published". The `current_tid` read is the same read: the closure's
    // `with_cpu(cpu, |k| k.current_tid())` set `current_cpu = cpu` and resolved
    // `scheduler.current_tid_on(current_cpu)` under the scheduler lock, and
    // `current_tid_split_read(cpu)` resolves `scheduler.current_tid_on(cpu)` under that same
    // rank-1 lock — the drain's own comment already says so, because the drain has read it this
    // way since 196D.
    //
    // It publishes BEFORE the handler rather than during it, which is what the drain's
    // `current_after` comparison has always assumed: the token names the task that ENTERED, and
    // the comparison asks whether that task is still current once the trap's work is done.
    //
    // U9-CLOSURE-ACCEPTANCE §2: and ONLY on the non-committed fall-through — the population the
    // closure it came from ever ran for — with the identity captured before the split dispatch.
    // See `oracle_entering` above for why the unconditional form published an empty slot.
    let non_committed_fall_through = !(queue_advance_committed
        || post_work_committed
        || cow_recovered
        || demand_recovered
        || irq_handled
        || unknown_handled
        || ipi_handled);
    if non_committed_fall_through {
        riscv_foundation_oracle_publish(cpu, oracle_entering);
    }

    // U9-QA §2: the broad dispatcher is entered ONLY when nothing was published. After a
    // committed publication the caller is already `Blocked(Futex)` and current on no CPU, so the
    // canonical handler would re-execute FutexWait against it and `dispatch_next_task` would
    // advance the queue a second time for one publication. The gate is the DISPOSITION, never an
    // inspection of any stash.
    //
    // U9-TERMINAL-FINAL §5 — this used to be `Result<Result<(), TrapHandleError>, _>`, because
    // the `else` arm was `with_cpu(…).map_err(…)`: the OUTER channel carried `with_cpu`'s own
    // admission refusal and the INNER one carried the canonical handler's result. The `?` below
    // consumes one level, so the inner result — the handler's, and every split route's on the
    // other arm — was DISCARDED, in flat contradiction of both comments that sit on it ("the
    // rolled-back failure's error otherwise — so every `?` site below behaves identically", and
    // "an Err here takes the fatal `RISCV_TRAP_HANDLE_FAILED` bridge path").
    //
    // That is the invisible-escape shape §4 asks to be followed through callers rather than
    // counted: no `None` and no discarded value is written anywhere on the line. It could not
    // survive this section, because with the acquisition gone the inner channel is the ONLY
    // channel the settlement has — leaving it would have been manufacturing closure rather than
    // earning it. It is now ONE level, so the `?` propagates what the comments always claimed.
    let inner_result: Result<(), TrapHandleError> = if queue_advance_committed
        || post_work_committed
        || cow_recovered
        || demand_recovered
        || irq_handled
        || unknown_handled
        || ipi_handled
    {
        // U9-PAGEFAULT1 §2b: a recovered COW fault carries the SAME result the broad arm would
        // have returned — `Ok(())` on success, the rolled-back failure's error otherwise — so
        // every `?` site below behaves identically whichever owner handled the fault.
        // U9-PAGEFAULT2 §3: the terminal route joins the other two. At most one of the three
        // can be set — each route is gated out by the flags the earlier ones raise — so the
        // order expresses a precedence that cannot arise, and the value is simply whichever
        // route handled the fault.
        irq_result
            .or(unknown_result)
            .or(terminal_result)
            .or(demand_result)
            .or(cow_result)
            .unwrap_or(Ok(()))
    } else {
        // ══ U9-TERMINAL-FINAL §5 — THE RISC-V TERMINAL BROAD ACQUISITION IS GONE ═══════════
        //
        // What stood here was `shared.with_cpu(cpu, |kernel| handle_trap_entry_…)` — the last
        // broad `&mut KernelState` acquisition on this port, entered by any trap no split route
        // had settled. It is replaced by the SAME per-class settlement the shared x86_64 +
        // AArch64 bridge uses (`arch::trap_entry::settle_unowned_trap`): one policy, two
        // drivers, exactly as `drain_dispatch_post_work` has had since U6 §4.
        //
        // # Why there is nothing left for it to receive, ON THIS PORT
        //
        // The route set differs from the shared bridge's, so the reasoning is re-derived here
        // rather than inherited:
        //
        // | class | owner | why it cannot arrive here unsettled |
        // |---|---|---|
        // | `Syscall`, eligible NR | `try_split_dispatch_into_frame` under `split_eligible` | `Complete(_)` **returns from this function** above — `Ok` and a `SyscallError` both `sret` to the caller with its lanes written; a genuine kernel failure propagates. The route's own tail answers `InvalidNumber` rather than `NotHandled`. |
        // | `Syscall`, INELIGIBLE NR | this settlement | the one arm that is reachable in principle. `split_eligible` is a whitelist of the 20 assigned numbers plus the direct-IPC pair, so a RETIRED or UNASSIGNED number never consults the dispatcher at all and lands here — where it gets the canonical `InvalidNumber` written into its own frame and returns to userspace, precisely as the broad arm's `dispatch_syscall` + `set_err` did. |
        // | `PageFault` | COW → demand → TERMINAL | the first two continue in-family by design; the terminal route is last and total, including its four structural arms. |
        // | `TimerInterrupt` | `try_split_timer_dispatch` | every `TimerSettlement` maps to a flag-setting disposition; its only `NotHandled` is "this event is not a timer". |
        // | `ExternalInterrupt` | the U9-IRQ-FINAL §1 entry-boundary claim | this port claims the line ONCE at entry and settles it there; the decoded event carries the line, so the route's only decline is unconstructible here. |
        // | `Unknown` | `try_split_unknown_trap_dispatch` | answers `Complete` always — strict builds diverge, hosted builds settle. |
        //
        // The six flags are not deleted and their reasons are not collapsed: reaching this point
        // with none set is still a distinguishable state, settled PER CLASS so the marker names
        // which owner failed to settle its own class.
        settle_unowned_trap_at_riscv_bridge(shared, cpu, context, frame)
    };

    if log_structural {
        crate::yarm_log!("RISCV_GLOBAL_LOCK_PHASE_DONE cpu={}", cpu.0);
    }
    // Close the window now that the broad borrow has dropped; the drains below complete any
    // stashed blocked-waiter delivery and the committed FutexWait advance. This is the SINGLE
    // explicit settlement, placed here because the drains contain diverging idle/fatal landings
    // that never unwind — every other exit returns and is closed by `TrapPathWindow::drop`.
    trap_path.settle();
    if log_structural {
        crate::yarm_log!("RISCV_GLOBAL_LOCK_DROP_ACTIVE_CLEAR cpu={}", cpu.0);
    }

    // Stage 197B / 198A1: a GENUINE internal failure ALWAYS stays on the `Err` channel — it can
    // never be read as idle. Stage 198A1 removes the former state-inferred terminal-idle
    // reclassification on this Err path (it inferred intentional idle from `current == None` + zero
    // runnable, which is now forbidden): intentional idle is produced ONLY from explicit typed
    // provenance (FutexWaitNoIncoming on the FutexWait drain, BlockedIpcNoRunnable on the Ok tail).
    // An Err here takes the fatal `RISCV_TRAP_HANDLE_FAILED` bridge path regardless of `current`.
    inner_result?;

    // `switched` becomes true iff a post-lock switch drain (FutexWait switch / Yield switch) armed
    // an incoming task; it selects `ReturnToIncoming` vs `ReturnToCurrent` at the single tail
    // return below. It NEVER selects idle — idle is produced only by the explicit typed branches.
    let mut switched = false;

    // ── Phase 3: post-lock drain (broad guard released) ──
    if log_structural {
        crate::yarm_log!("RISCV_POST_LOCK_DRAIN_BEGIN cpu={}", cpu.0);
    }
    // The real post-`with_cpu` dispatch-return drainer: executes any blocked-
    // waiter delivery the broad-lock phase stashed. Inert on traps that stash
    // nothing (the common case). This is the mechanism that makes the RISC-V
    // deferred-snapshot wake path complete AFTER the broad borrow drops.
    // U6 §4: the RISC-V wrapper applies the same typed disposition as the shared x86_64 +
    // AArch64 wrapper — one channel, one drain, two drivers.
    let post_work_disposition = shared.drain_dispatch_post_work(cpu, Some(&mut *frame))?;
    match post_work_disposition {
        crate::kernel::dispatch_post_work::DispatchPostWorkDisposition::NoCallerAction => {}
        crate::kernel::dispatch_post_work::DispatchPostWorkDisposition::ImmediateReturn {
            error,
        } => {
            // Refused with nothing mutated: the caller is still current and still owns this
            // frame, whose error lane the drain already encoded. Return to it directly.
            crate::yarm_log!(
                "U6_BLOCKING_SEND_IMMEDIATE_RETURN cpu={} err={:?} result=ok",
                cpu.0,
                error
            );
            return Ok(RiscvTrapEntryOutcome::ReturnToCurrent);
        }
        crate::kernel::dispatch_post_work::DispatchPostWorkDisposition::SenderCommittedBlocked {
            tid,
        } => {
            // Parked. Write no syscall result; the D2-send drain below performs the
            // queue-advancing dispatch the transaction armed.
            //
            // U9-IPC-RESIDUAL3 §3 — SAVE THE PARKED SENDER'S CONTEXT, and why this bridge is the
            // only one that has to do it here.
            //
            // The broad `handle_trap(Trap::Syscall, ..)` arm opens with
            // `sync_current_thread_from_frame`, and the shared x86_64/AArch64 entry captures the
            // entering task unconditionally before it dispatches (199D-DW2). A park that commits on
            // the SPLIT route skips the first, and this bridge never had the second — so on RISC-V
            // the parked caller's TCB kept whatever context an earlier trap had left in it, and the
            // exact-token resume re-entered at that stale pc. Live on the full-queue witness: the
            // whole park chain committed and completed correctly and the caller faulted the moment
            // it was resumed (`unknown trap event arch_code=0xc`, an instruction page fault).
            //
            // That is the FOURTH time this chain has been the defect on this port — FutexWait
            // (199G-B §2), the blocking receive, the blocking send, and NR 0's yield
            // (U9-RESIDUAL1 §3) — and for the same structural reason each time: RISC-V pre-advances
            // `sepc` before the dispatch, so a capture is the only thing that carries the advanced
            // pc into the outgoing TCB, whereas the shared bridge commits it separately in
            // `finalize_split_handled_syscall` and needs the capture for the register file alone.
            //
            // Placed HERE rather than beside the `PostWorkCommitted` disposition above because the
            // park is not committed until this drain runs it: `execute_blocking_send_commit` is
            // what publishes the block and arms the D2-send deferral, and it is what reports
            // `SenderCommittedBlocked`. Before the drain there is only a stashed proposal, which
            // `ImmediateReturn` may still refuse with the caller still current. The frame is still
            // the caller's — a parked sender is given no result by the drain — and `tid` is the
            // identity the transaction itself committed, not an ambient `current` lookup, which the
            // block has already cleared.
            //
            // This is a syscall continuation, so the ordinary result-lane resume applies and
            // `capture_user_context` is the right owner; the asynchronous-preemption tag belongs to
            // the timer route and is deliberately not published here.
            let captured = tid != 0 && shared.capture_outgoing_user_context_split(tid, frame);
            crate::yarm_log!(
                "U6_BLOCKING_SEND_WRAPPER_BLOCKED arch=riscv64 cpu={} tid={} captured={} result=ok",
                cpu.0,
                tid,
                u8::from(captured)
            );
        }
    }

    // U7 (canonical 199E) — THE PRODUCTION IPC-TIMEOUT ENTRY, RISC-V cell.
    //
    // With the broad `SpinLock<KernelState>` from Phase 2's `with_cpu` genuinely released, scan
    // both OFF-LOCK-retired timeout classes and settle each through its own off-lock
    // transaction. This is the SAME arch-neutral seam the x86_64/AArch64 cell drives — only the
    // call site and the monotonic clock differ. `now` comes from the RISC-V `time` CSR (the
    // scheduler tick does not advance reliably under a user workload on this port), the SAME
    // clock domain the deadline is armed in. Ordinary receive-timeout deadlines stay on the
    // in-lock scan. Ungated: U7 removed the oracle feature cfg and the runtime selector that
    // used to decide whether production processed these classes off the broad lock.
    shared.run_due_ipc_timeout_work(cpu);
    // FUTEX-TIME1 — THE production futex-timeout entry, right after the IPC pipeline and before
    // the idle-boundary queue advance below, for the same reason that pipeline sits here: a
    // timeout that readies a task while this CPU is parked must be dispatchable by THIS trap. On
    // the clock owner it runs on every timer interrupt, idle included, which is what bounds a
    // due waiter's retry. Free (one atomic load) when no timed wait exists.
    let _ = shared.run_due_futex_timeouts(cpu);

    // Stage 200D-2A: the SERVER-DEATH post-lock drain, ungated (production behaviour on
    // every build). RISC-V drives its own post-lock area, so the drain is wired here for
    // the same reason the collector above is — one driver per port.
    let _ = shared.drain_server_death_post_work(cpu);

    // Foundation-oracle DRAIN — consume the token published in-lock and re-read the
    // current task. Reads only the scheduler's per-CPU current slot; performs no mutation.
    //
    // U3 (canonical 203C): this drain no longer re-acquires the broad lock. Its source
    // position is what proves the outer guard is gone — Phase 2's `with_cpu(cpu, …)`
    // closure has already returned above, so there is no broad `&mut KernelState` alive
    // here, and `cpu` is explicit and authoritative at this boundary. The current task is
    // now read through the authoritative rank-1 scheduler seam instead.
    //
    // The read is the same read: `with_cpu(cpu, |k| k.current_tid())` set `current_cpu =
    // cpu` and then resolved `scheduler.current_tid_on(current_cpu)` under the scheduler
    // lock; `current_tid_split_read(cpu)` resolves `scheduler.current_tid_on(cpu)` under
    // that same rank-1 lock, without the broad guard and without re-setting `current_cpu`
    // (Phase 2 already set it to this `cpu`). Any preceding post-lock dispatch, timeout or
    // server-death work above is visible because the split read happens at the same program
    // boundary and serializes on the scheduler domain. `None` stays `None` — an offline or
    // unknown CPU yields `None` exactly as the old `.ok().flatten()` did, and there is
    // deliberately NO broad-lock fallback if the read declines.
    if oracle_arm {
        riscv_foundation_oracle_drain(shared, cpu);
    }

    // ── U9-TIMER2 §2: the IDLE-BOUNDARY TIMER queue-advance drain ──────────────────────
    //
    // The route ticked once, acked and re-armed for a preempting tick that found NO current task
    // and a non-empty run queue. It published nothing, because there is nothing to publish: this
    // CPU was parked at its kernel-idle boundary, so no task was preempted, none was captured and
    // none was re-enqueued. What is owed is ONE authoritative queue advance.
    //
    // It is the same shape as the four drains below it, with the outgoing half removed rather
    // than faked:
    //
    // * the RE-VERIFY is `yield_reverify_ready`, which asks the rank-1 seam the only question
    //   available here — is `current` still clear? The sibling drains re-verify an outgoing
    //   identity instead; there is none to re-verify, and inventing one (tid 0, or the identity
    //   some other class's deferral happens to hold) would make this drain's rollback and its
    //   idle settlement be about a task that never participated in this trap;
    // * the SELECTION and the MARK are `queue_advance_acquire_incoming_split` over the shared
    //   `yield_dispatch_step_mut` step — the same one owner every other drain here selects
    //   through, so no second dequeue or mark policy comes into existence;
    // * the RESUME is `direct_dispatch_resume_incoming`, the same exact-token transaction the
    //   FutexWait, Yield-foundation and D2 drains use: `map_kernel_shared_into_asid` + root +
    //   `write_satp` (whose write issues the `sfence.vma`), then the exact saved context, the TLS
    //   take and any parked completion.
    //
    // THE SETTLEMENT COMES FROM THE SELECTION, never from the count that got us here. That count
    // was read before the tick and is an observation; between it and this dequeue a wake can
    // arrive, the last entry can be taken, or every entry can turn out to be unmarkable.
    // `DispatchAcquire` distinguishes all of those and this matches them exhaustively, so an
    // empty queue and a queue whose candidates were all REJECTED never share a settlement name —
    // and a rejection leaves every entry on the run queue, in order, because nothing was dequeued.
    //
    // The landing is this bridge's own. A resumed task is `ReturnToIncoming`, which the S-mode
    // timer entry completes by clearing `SPP`, sanitizing `sstatus`, writing the frame back
    // through its startup / syscall-continuation / async-preemption convention and activating the
    // resumed ASID. Every non-resuming outcome is the typed `EnterKernelIdle`, which returns this
    // CPU to the `wfi` it came from.
    // QEMU-SMP3 — the reschedule IPI's idle advance is discharged by THIS drain: the same
    // re-verify, selection, exact-token resume and landing. The two triggers are exclusive (one
    // trap is one interrupt), and `idle_advance_log!` gives each its own marker family, so a
    // timer-driven advance reads exactly as before and an IPI-driven one never borrows its name.
    let ipi_trigger = ipi_idle_queue_advance && !timer_idle_queue_advance;
    macro_rules! idle_advance_log {
        ($timer:literal, $ipi:literal $(, $arg:expr)* $(,)?) => {
            if ipi_trigger {
                crate::yarm_log!($ipi $(, $arg)*)
            } else {
                crate::yarm_log!($timer $(, $arg)*)
            }
        };
    }
    if timer_idle_queue_advance || ipi_idle_queue_advance {
        idle_advance_log!(
            "TIMER_IDLE_ADVANCE_DRAIN_BEGIN cpu={}",
            "IPI_IDLE_ADVANCE_DRAIN_BEGIN cpu={}",
            cpu.0
        );
        // The broad guard is released, so this re-acquires the rank-1 seam freely.
        let reverify_ok = shared.yield_reverify_ready(cpu);
        idle_advance_log!(
            "TIMER_IDLE_ADVANCE_LOCK_DROPPED_OK cpu={} current_clear={}",
            "IPI_IDLE_ADVANCE_LOCK_DROPPED_OK cpu={} current_clear={}",
            cpu.0,
            u8::from(reverify_ok)
        );
        if !reverify_ok {
            // Something installed a current on this CPU inside this trap. Nothing is owed and
            // nothing was mutated here; the established tail resumes whoever that is.
            idle_advance_log!(
                "TIMER_IDLE_ADVANCE_SETTLED cpu={} incoming=none reason=current_installed settlement=return_to_current",
                "IPI_IDLE_ADVANCE_SETTLED cpu={} incoming=none reason=current_installed settlement=return_to_current",
                cpu.0
            );
            return Ok(RiscvTrapEntryOutcome::ReturnToCurrent);
        }
        let acquired = shared.queue_advance_acquire_incoming_split(
            trap_path.authority(),
            "timer_idle_queue_advance",
            |k, a| k.yield_dispatch_step_mut(a),
        );
        if let crate::runtime::DispatchAcquire::Torn { tid } = acquired {
            trap_path.retire();
            dispatch_torn_fatal(cpu, tid, "timer_idle_queue_advance");
        }
        match acquired.token() {
            Some(token) => {
                let inc = token.tid();
                idle_advance_log!(
                    "TIMER_IDLE_ADVANCE_DEQUEUE_OK cpu={} incoming={}",
                    "IPI_IDLE_ADVANCE_DEQUEUE_OK cpu={} incoming={}",
                    cpu.0,
                    inc
                );
                idle_advance_log!(
                    "TIMER_IDLE_ADVANCE_CURRENT_SET_OK cpu={} incoming={}",
                    "IPI_IDLE_ADVANCE_CURRENT_SET_OK cpu={} incoming={}",
                    cpu.0,
                    inc
                );
                idle_advance_log!(
                    "TIMER_IDLE_ADVANCE_RUNNING_OK incoming={}",
                    "IPI_IDLE_ADVANCE_RUNNING_OK incoming={}",
                    inc
                );
                let Some(asid) = direct_dispatch_resume_incoming(shared, token, &mut *frame) else {
                    // Refused AFTER the scheduler was mutated. The token's own narrowed authority
                    // rolls the dequeue back exactly — a `ContinuedCurrent` mark yields none and
                    // none is fabricated — and then this diverges rather than `sret`-ing through a
                    // frame that belongs to nobody.
                    dispatch_resume_refused_fatal(
                        shared,
                        token,
                        cpu,
                        inc,
                        "timer_idle_queue_advance",
                    );
                };
                // The broad arm counts a context switch here, through
                // `note_context_switch_if_task_changed(None, tid)`. The outgoing side is `None`,
                // so the comparison is always unequal and the count always happens; this owes it
                // for the same reason it owes the yield count.
                shared.count_context_switch_split_mut();
                idle_advance_log!(
                    "TIMER_IDLE_ADVANCE_SATP_OK incoming={} asid={}",
                    "IPI_IDLE_ADVANCE_SATP_OK incoming={} asid={}",
                    inc,
                    asid
                );
                idle_advance_log!(
                    "TIMER_IDLE_ADVANCE_SFENCE_OK incoming={}",
                    "IPI_IDLE_ADVANCE_SFENCE_OK incoming={}",
                    inc
                );
                idle_advance_log!(
                    "TIMER_IDLE_ADVANCE_FRAME_OK incoming={}",
                    "IPI_IDLE_ADVANCE_FRAME_OK incoming={}",
                    inc
                );
                idle_advance_log!(
                    "TIMER_IDLE_ADVANCE_SRET_ARMED incoming={}",
                    "IPI_IDLE_ADVANCE_SRET_ARMED incoming={}",
                    inc
                );
                idle_advance_log!(
                    "TIMER_IDLE_ADVANCE_DRAIN_DONE cpu={} incoming={} result=ok",
                    "IPI_IDLE_ADVANCE_DRAIN_DONE cpu={} incoming={} result=ok",
                    cpu.0,
                    inc
                );
                // QEMU-SMP3 §4: the idle dispatch and which trigger drove it, recorded once the
                // resume is committed.
                #[cfg(feature = "riscv64-smp3-witness")]
                crate::arch::riscv64::smp3_witness::note_idle_dispatch(cpu, inc, ipi_trigger);
                return Ok(RiscvTrapEntryOutcome::ReturnToIncoming);
            }
            None => {
                // Every non-resuming outcome, each under its OWN reason. `Idle` means the queue
                // really is empty — the observation that reached this drain has simply been
                // overtaken. `NoneAcceptable` means it is NOT empty and every entry was examined
                // and refused; those entries are still queued, in order. `Contended` means an
                // accepted candidate stopped being markable and its dequeue was already undone
                // exactly. The two authority refusals mutated nothing at all.
                idle_advance_log!(
                    "TIMER_IDLE_ADVANCE_SETTLED cpu={} incoming=none reason={} settlement=kernel_idle",
                    "IPI_IDLE_ADVANCE_SETTLED cpu={} incoming=none reason={} settlement=kernel_idle",
                    cpu.0,
                    acquired.marker()
                );
                return Ok(RiscvTrapEntryOutcome::EnterKernelIdle {
                    reason: RiscvIdleReason::QueueAdvanceNoIncoming,
                });
            }
        }
    }

    // ── Stage 196D: queue-advancing context-switch FOUNDATION drain ──
    // If the in-lock Yield handler recorded a one-shot foundation switch deferral (published +
    // re-enqueued the outgoing task, cleared `current`), perform the authoritative post-lock
    // switch to the INCOMING task now that the broad guard is released: dequeue B (rank-1
    // scheduler seam), set B current, mark B Running (rank-2 task seam), then a brief `with_cpu`
    // re-acquire does the REAL RISC-V arch restore — construct + write B's SATP (with the
    // `sfence.vma` inside `write_satp`) and restore B's saved frame (sepc/sstatus/GPRs) into the
    // trap frame. The bridge then `sret`s into B. NO x86 CR3 / AArch64 TTBR0 logic is used.
    if cpu_idx < MAX_CPUS && crate::kernel::boot::riscv_queue_switch_foundation_is_deferred(cpu_idx)
    {
        crate::yarm_log!("RISCV_QUEUE_SWITCH_FOUNDATION_DRAIN_BEGIN cpu={}", cpu.0);
        let outgoing = crate::kernel::boot::riscv_queue_switch_foundation_outgoing(cpu_idx);
        // Lock-dropped proof: `yield_reverify_ready` re-acquires the scheduler seam through the
        // SharedKernel (only possible because the broad `with_cpu` guard was released above — a
        // still-held guard would deadlock). It also confirms `current` is still cleared.
        let reverify_ok = shared.yield_reverify_ready(cpu);
        crate::yarm_log!(
            "RISCV_QUEUE_SWITCH_FOUNDATION_LOCK_DROPPED_OK cpu={}",
            cpu.0
        );
        if reverify_ok {
            // Queue-advancing dequeue of the FIFO head (the incoming task B).
            let acquired = shared.queue_advance_acquire_incoming_split(
                trap_path.authority(),
                "riscv_queue_switch_foundation_dispatch",
                |k, a| k.yield_dispatch_step_mut(a),
            );
            // U9-DISPATCH-CPU1 §2 — the settlement, replacing U9-YIELD2 §3's clear-cell +
            // `ReturnToCurrent`. That was insufficient, and `RefusedRolledBack` is why: undoing
            // the incoming dequeue puts that task BACK on the runqueue and leaves NOTHING
            // current, so "return to current" returned through a frame belonging to a task that
            // was simultaneously queued. The obligation is to end this trap with a task running
            // or with a genuinely idle CPU.
            //
            // A REFUSAL is settled HERE, with its own reason and its own idle provenance. The
            // GENUINE `Idle` selection is left to the established idle tail below, unchanged — so
            // a refusal never wears idle's name, and idle never loses its own.
            if let crate::runtime::DispatchAcquire::Torn { tid } = acquired {
                trap_path.retire();
                dispatch_torn_fatal(cpu, tid, "riscv_queue_switch_foundation_dispatch");
            }
            if !matches!(acquired, crate::runtime::DispatchAcquire::Idle)
                && acquired.token().is_none()
            {
                crate::kernel::boot::riscv_queue_switch_foundation_clear(cpu_idx);
                crate::yarm_log!(
                    "RISCV_QUEUE_SWITCH_FOUNDATION_SETTLED cpu={} incoming=none reason={} settlement=kernel_idle",
                    cpu.0,
                    acquired.marker()
                );
                return Ok(RiscvTrapEntryOutcome::EnterKernelIdle {
                    reason: RiscvIdleReason::QueueAdvanceNoIncoming,
                });
            }
            if let Some(token) = acquired.token() {
                let inc = token.tid();

                crate::yarm_log!(
                    "RISCV_QUEUE_SWITCH_FOUNDATION_DEQUEUE_OK cpu={} incoming={}",
                    cpu.0,
                    inc
                );
                crate::yarm_log!(
                    "RISCV_QUEUE_SWITCH_FOUNDATION_CURRENT_SET_OK cpu={} incoming={}",
                    cpu.0,
                    inc
                );
                // U9-DISPATCH-CPU1 §2: the exact `Runnable → Running` mark now runs inside
                // `queue_advance_acquire_incoming_split`, which owns all five WA3A outcomes and
                // hands back only the two this drain can act on — a resumable token, or a
                // settlement. The transition itself, its provenance and its exact inverse are
                // unchanged; what moved is where they are matched.
                //

                crate::yarm_log!("RISCV_QUEUE_SWITCH_FOUNDATION_RUNNING_OK incoming={}", inc);
                // U3 (canonical 203C): the EXACT-TOKEN resume transaction — real
                // `map_kernel_shared_into_asid` + page-table root + `write_satp` (which issues
                // the `sfence.vma`) inside the rank-2 activation seam, then the exact saved
                // context, the TLS take and any parked completion. No broad `with_cpu`
                // re-acquire and no broad-lock fallback: an exact-identity refusal rolls the
                // dequeue back and diverges rather than resuming another task's frame.
                let Some(asid) = direct_dispatch_resume_incoming(shared, token, &mut *frame) else {
                    crate::kernel::boot::riscv_queue_switch_foundation_clear(cpu_idx);
                    dispatch_resume_refused_fatal(
                        shared,
                        token,
                        cpu,
                        inc,
                        "riscv_queue_switch_foundation_dispatch",
                    );
                };
                crate::yarm_log!(
                    "RISCV_QUEUE_SWITCH_FOUNDATION_SATP_OK incoming={} asid={}",
                    inc,
                    asid
                );
                crate::yarm_log!("RISCV_QUEUE_SWITCH_FOUNDATION_SFENCE_OK incoming={}", inc);
                crate::kernel::boot::riscv_queue_switch_foundation_clear(cpu_idx);
                crate::yarm_log!("RISCV_QUEUE_SWITCH_FOUNDATION_FRAME_OK incoming={}", inc);
                crate::yarm_log!("RISCV_QUEUE_SWITCH_FOUNDATION_SRET_ARMED incoming={}", inc);
                crate::yarm_log!("RISCV_QUEUE_SWITCH_FOUNDATION_DRAIN_DONE result=ok");
            } else {
                // No incoming task: this is a genuine FAILURE (the oracle guarantees B exists).
                // Do NOT fabricate an idle task or a success marker.
                crate::kernel::boot::riscv_queue_switch_foundation_clear(cpu_idx);
                crate::yarm_log!(
                    "RISCV_QUEUE_SWITCH_FOUNDATION_FAIL reason=no_incoming cpu={} outgoing={:?}",
                    cpu.0,
                    outgoing
                );
            }
        } else {
            // An in-lock fallback superseded the deferral (current no longer cleared) — decline.
            crate::kernel::boot::riscv_queue_switch_foundation_clear(cpu_idx);
            crate::yarm_log!(
                "RISCV_QUEUE_SWITCH_FOUNDATION_FAIL reason=state_changed cpu={}",
                cpu.0
            );
        }
    }

    // ── U4: queue-advancing D2 SEND drain (blocking IpcSend) ──────────────────────
    //
    // The RISC-V homologue of the shared x86_64/AArch64 D2 send drain. The in-lock
    // `block_current_on_send_with_deadline` published the waiter, marked the caller
    // `Blocked(EndpointSend)`, cleared `current` and declined the in-lock dispatch. Now that the
    // broad guard is released we re-verify the outgoing caller is STILL blocked in that exact
    // class (rank-2 task seam), perform the ONE authoritative queue-advancing dequeue (rank-1
    // scheduler seam), carry the complete `CpuDispatch` into the exact rank-2 mark transition,
    // and resume the marked incarnation through the EXISTING RISC-V exact-token transaction —
    // real `map_kernel_shared_into_asid` + page-table root + `write_satp` (whose write issues the
    // `sfence.vma`), then the exact saved context, the TLS take and any parked completion. No
    // scheduler policy, address-space or register-restore implementation is duplicated: this is
    // the same `direct_dispatch_resume_incoming` the FutexWait/Yield drains use.
    //
    // The deferral is cleared exactly once on every path. An exact-identity refusal rolls the
    // dequeue back through the token's own authority and diverges rather than `sret`-ing through
    // another task's frame. `RefusedTorn` is fatal and never returns.
    if cpu_idx < MAX_CPUS && crate::kernel::boot::d2_send_dispatch_is_deferred(cpu_idx) {
        crate::yarm_log!("D2_SEND_GENUINE_GLOBAL_DROPPED cpu={}", cpu.0);
        crate::yarm_log!("GLOBAL_LOCK_RETIRE_CLASS_BEGIN arch=riscv64 class=IpcSendBlocking");
        let outgoing = crate::kernel::boot::d2_send_dispatch_outgoing(cpu_idx);
        let reverify_ok = outgoing
            .map(|t| shared.d2_send_reverify_blocked(t))
            .unwrap_or(false);
        if reverify_ok {
            if let Some(out) = outgoing {
                crate::yarm_log!("D2_SEND_GENUINE_DISPATCH_REVERIFY_OK tid={}", out);
            }
            crate::yarm_log!("D2_SEND_GENUINE_DISPATCH_ENTER cpu={}", cpu.0);
            #[cfg(feature = "riscv64-d2-settle-witness")]
            crate::arch::riscv64::d2_settle_witness::before_drain(
                shared,
                cpu,
                crate::arch::riscv64::d2_settle_witness::CLASS_SEND,
                outgoing,
            );
            let dispatch = shared.d2_send_dispatch_step_mut(trap_path.authority());
            // All five WA3A outcomes matched explicitly, each with its own evidence.
            // KTHREAD1-ACCEPTANCE §3: a CLEAN idle publishes the blocked send's return provenance
            // (as the receive drain does); a refusal is settled below, never by the tail.
            let mut clean_idle = false;
            let mut refused: Option<&'static str> = None;
            let marked = match shared.d6_genuine_mark_running_via_task_seam(dispatch) {
                Mark::Marked(token) => Some(token),
                Mark::Idle => {
                    crate::yarm_log!(
                        "D2_SEND_GENUINE_DISPATCH_DECLINED cpu={} reason=idle",
                        cpu.0
                    );
                    clean_idle = true;
                    None
                }
                Mark::RefusedRolledBack => {
                    crate::yarm_log!(
                        "D2_SEND_GENUINE_DISPATCH_DECLINED cpu={} reason=refused_dequeue_undone",
                        cpu.0
                    );
                    refused = Some("refused_dequeue_undone");
                    None
                }
                Mark::RefusedNoSchedulerChange => {
                    crate::yarm_log!(
                        "D2_SEND_GENUINE_DISPATCH_DECLINED cpu={} reason=refused_scheduler_untouched",
                        cpu.0
                    );
                    refused = Some("refused_scheduler_untouched");
                    None
                }
                Mark::RefusedTorn => dispatch_torn_fatal(
                    cpu,
                    dispatch.tid().map(|t| t.0).unwrap_or(u64::MAX),
                    "riscv_d2_send_dispatch",
                ),
            };
            // KTHREAD1-ACCEPTANCE §3 (finding F1): a refusal leaves NOTHING current — the in-lock
            // block cleared it and the refused entry stays queued or was put back — so the tail's
            // `ReturnToCurrent` would `sret` through the blocked sender's stale frame. It settles
            // here exactly as the acquire-based drains settle the same refusal: typed kernel idle,
            // whose next tick advances the queue again. The deferral is cleared first.
            if let Some(reason) = refused {
                crate::kernel::boot::d2_send_dispatch_clear(cpu_idx);
                crate::yarm_log!(
                    "D2_SEND_GENUINE_DISPATCH_SETTLED cpu={} incoming=none reason={} settlement=kernel_idle",
                    cpu.0,
                    reason
                );
                return Ok(RiscvTrapEntryOutcome::EnterKernelIdle {
                    reason: RiscvIdleReason::QueueAdvanceNoIncoming,
                });
            }
            if let Some(token) = marked {
                let inc = token.tid();
                let Some(asid) = direct_dispatch_resume_incoming(shared, token, &mut *frame) else {
                    crate::kernel::boot::d2_send_dispatch_clear(cpu_idx);
                    dispatch_resume_refused_fatal(
                        shared,
                        token,
                        cpu,
                        inc,
                        "riscv_d2_send_dispatch",
                    );
                };
                crate::kernel::boot::d2_send_dispatch_clear(cpu_idx);
                let n = crate::kernel::boot::D2_SEND_DISPATCH_COUNT
                    .fetch_add(1, core::sync::atomic::Ordering::Relaxed)
                    + 1;
                crate::yarm_log!(
                    "D2_SEND_GENUINE_DISPATCH_DONE result=switch cpu={} incoming={} count={}",
                    cpu.0,
                    inc,
                    n
                );
                crate::yarm_log!(
                    "GLOBAL_LOCK_RETIRE_CLASS_DONE arch=riscv64 class=IpcSendBlocking result=ok asid={}",
                    asid
                );
                // An incoming task was dispatched and its frame/SATP armed → the tail return is
                // the typed ReturnToIncoming, never idle and never an error.
                switched = true;
            } else {
                // Typed SUCCESSFUL idle: the outgoing caller stays blocked in its class,
                // `current` stays clear, no frame is restored and no `sret` is attempted. The
                // wrapper's existing terminal-idle handling produces the typed idle outcome.
                //
                // KTHREAD1-ACCEPTANCE §3: it needs this drain's provenance to do so. The send
                // bypass returns before the arch-neutral classification that publishes it, so
                // without this a blocked send with nothing runnable met the tail's defensive
                // error. Same preconditions as the receive drain's publication: exact identity
                // re-verified, the block committed, a clean idle, exactly once, no lock held.
                if clean_idle {
                    if let Some(out) = outgoing {
                        crate::kernel::boot::blocked_syscall_idle_provenance_set(
                            cpu_idx,
                            out,
                            crate::kernel::boot::BlockingSyscallClass::IpcSend,
                        );
                        crate::yarm_log!(
                            "D2_SEND_GENUINE_IDLE_PROVENANCE_PUBLISHED cpu={} tid={} class=IpcSend",
                            cpu.0,
                            out
                        );
                    }
                }
                crate::kernel::boot::d2_send_dispatch_clear(cpu_idx);
                crate::yarm_log!("D2_SEND_GENUINE_DISPATCH_DONE result=idle cpu={}", cpu.0);
            }
        } else {
            crate::yarm_log!(
                "D2_SEND_GENUINE_FALLBACK reason=state_changed cpu={}",
                cpu.0
            );
            crate::kernel::boot::d2_send_dispatch_clear(cpu_idx);
            // QEMU-SMP3: the other hart released the sender after the block committed; the queue
            // advance is still owed (see `settle_overtaken_deferral`).
            match settle_overtaken_deferral(
                shared,
                &trap_path,
                cpu,
                frame,
                "riscv_d2_send_overtaken",
            ) {
                RiscvTrapEntryOutcome::ReturnToIncoming => switched = true,
                RiscvTrapEntryOutcome::ReturnToCurrent => {}
                idle => return Ok(idle),
            }
        }
    }

    // ── U4: queue-advancing D2 RECV drain (blocking IpcReceive) ──────────────────────
    //
    // The RISC-V homologue of the shared x86_64/AArch64 D2 recv drain. The in-lock
    // `block_current_on_receive_with_deadline` published the waiter, marked the caller
    // `Blocked(EndpointReceive)`, cleared `current` and declined the in-lock dispatch. Now that the
    // broad guard is released we re-verify the outgoing caller is STILL blocked in that exact
    // class (rank-2 task seam), perform the ONE authoritative queue-advancing dequeue (rank-1
    // scheduler seam), carry the complete `CpuDispatch` into the exact rank-2 mark transition,
    // and resume the marked incarnation through the EXISTING RISC-V exact-token transaction —
    // real `map_kernel_shared_into_asid` + page-table root + `write_satp` (whose write issues the
    // `sfence.vma`), then the exact saved context, the TLS take and any parked completion. No
    // scheduler policy, address-space or register-restore implementation is duplicated: this is
    // the same `direct_dispatch_resume_incoming` the FutexWait/Yield drains use.
    //
    // The deferral is cleared exactly once on every path. An exact-identity refusal rolls the
    // dequeue back through the token's own authority and diverges rather than `sret`-ing through
    // another task's frame. `RefusedTorn` is fatal and never returns.
    if cpu_idx < MAX_CPUS && crate::kernel::boot::d2_recv_dispatch_is_deferred(cpu_idx) {
        crate::yarm_log!("D2_RECV_GENUINE_GLOBAL_DROPPED cpu={}", cpu.0);
        crate::yarm_log!("GLOBAL_LOCK_RETIRE_CLASS_BEGIN arch=riscv64 class=IpcReceiveBlocking");
        let outgoing = crate::kernel::boot::d2_recv_dispatch_outgoing(cpu_idx);
        let reverify_ok = outgoing
            .map(|t| shared.d2_recv_reverify_blocked(t))
            .unwrap_or(false);
        if reverify_ok {
            if let Some(out) = outgoing {
                crate::yarm_log!("D2_RECV_GENUINE_DISPATCH_REVERIFY_OK tid={}", out);
            }
            crate::yarm_log!("D2_RECV_GENUINE_DISPATCH_ENTER cpu={}", cpu.0);
            #[cfg(feature = "riscv64-d2-settle-witness")]
            crate::arch::riscv64::d2_settle_witness::before_drain(
                shared,
                cpu,
                crate::arch::riscv64::d2_settle_witness::CLASS_RECV,
                outgoing,
            );
            let dispatch = shared.d2_recv_dispatch_step_mut(trap_path.authority());
            // All five WA3A outcomes matched explicitly, each with its own evidence.
            // 199E-R1(A): only a CLEAN idle outcome may publish return provenance. The two
            // refusal outcomes below also produce `None`, and they are errors — they must
            // publish nothing.
            let mut clean_idle = false;
            let mut refused: Option<&'static str> = None;
            let marked = match shared.d6_genuine_mark_running_via_task_seam(dispatch) {
                Mark::Marked(token) => Some(token),
                Mark::Idle => {
                    crate::yarm_log!(
                        "D2_RECV_GENUINE_DISPATCH_DECLINED cpu={} reason=idle",
                        cpu.0
                    );
                    clean_idle = true;
                    None
                }
                Mark::RefusedRolledBack => {
                    crate::yarm_log!(
                        "D2_RECV_GENUINE_DISPATCH_DECLINED cpu={} reason=refused_dequeue_undone",
                        cpu.0
                    );
                    refused = Some("refused_dequeue_undone");
                    None
                }
                Mark::RefusedNoSchedulerChange => {
                    crate::yarm_log!(
                        "D2_RECV_GENUINE_DISPATCH_DECLINED cpu={} reason=refused_scheduler_untouched",
                        cpu.0
                    );
                    refused = Some("refused_scheduler_untouched");
                    None
                }
                Mark::RefusedTorn => dispatch_torn_fatal(
                    cpu,
                    dispatch.tid().map(|t| t.0).unwrap_or(u64::MAX),
                    "riscv_d2_recv_dispatch",
                ),
            };
            // KTHREAD1-ACCEPTANCE §3 (finding F1): as the send drain above — a refusal leaves
            // nothing current, so it settles here as typed kernel idle and never reaches the
            // tail's `ReturnToCurrent` (the blocked receiver's stale frame). It publishes no
            // provenance: that is the clean idle's alone.
            if let Some(reason) = refused {
                crate::kernel::boot::d2_recv_dispatch_clear(cpu_idx);
                crate::yarm_log!(
                    "D2_RECV_GENUINE_DISPATCH_SETTLED cpu={} incoming=none reason={} settlement=kernel_idle",
                    cpu.0,
                    reason
                );
                return Ok(RiscvTrapEntryOutcome::EnterKernelIdle {
                    reason: RiscvIdleReason::QueueAdvanceNoIncoming,
                });
            }
            if let Some(token) = marked {
                let inc = token.tid();
                let Some(asid) = direct_dispatch_resume_incoming(shared, token, &mut *frame) else {
                    crate::kernel::boot::d2_recv_dispatch_clear(cpu_idx);
                    dispatch_resume_refused_fatal(
                        shared,
                        token,
                        cpu,
                        inc,
                        "riscv_d2_recv_dispatch",
                    );
                };
                crate::kernel::boot::d2_recv_dispatch_clear(cpu_idx);
                let n = crate::kernel::boot::D2_RECV_DISPATCH_COUNT
                    .fetch_add(1, core::sync::atomic::Ordering::Relaxed)
                    + 1;
                crate::yarm_log!(
                    "D2_RECV_GENUINE_DISPATCH_DONE result=switch cpu={} incoming={} count={}",
                    cpu.0,
                    inc,
                    n
                );
                crate::yarm_log!(
                    "GLOBAL_LOCK_RETIRE_CLASS_DONE arch=riscv64 class=IpcReceiveBlocking result=ok asid={}",
                    asid
                );
                // An incoming task was dispatched and its frame/SATP armed → the tail return is
                // the typed ReturnToIncoming, never idle and never an error.
                switched = true;
            } else {
                // Typed SUCCESSFUL idle: the outgoing caller stays blocked in its class,
                // `current` stays clear, no frame is restored and no `sret` is attempted. The
                // wrapper's existing terminal-idle handling produces the typed idle outcome.
                //
                // ── 199E-R1(A): publish the blocked-syscall return provenance HERE ────────────
                //
                // This is the authoritative D2 completion point, and it is the point the U4
                // handler bypass diverted control away from. A genuine blocking receive normally
                // publishes provenance from the arch-neutral syscall-return classification in
                // `syscall.rs`; the D2 in-lock bypass returns before that classification runs, so
                // for a deferred receive the token was never published and the wrapper's
                // terminal-idle handling — which the comment above says produces the typed idle
                // outcome — found none and took the defensive error path instead. That was
                // unreachable until RISC-V could leave terminal idle at all.
                //
                // Every precondition the token asserts is already established right here, which
                // is why this is the correct seam rather than the timer handler or the return
                // path:
                //   * EXACT identity and generation — `d2_recv_reverify_blocked(out)` gated this
                //     whole branch, so `out` is still the same blocked incarnation and not a
                //     replacement that reused the tid;
                //   * the receive's block is COMMITTED — the in-lock phase published the waiter,
                //     marked the caller `Blocked(EndpointReceive)` and cleared `current`;
                //   * the outcome is a CLEAN idle (`Mark::Idle`), never a refusal or a torn
                //     dispatch — those arms leave `clean_idle` false and publish nothing;
                //   * it can only run for an ACTUAL pending D2 receive deferral, so a
                //     nonblocking or immediately-satisfied receive reaches nothing here;
                //   * exactly once — the deferral is cleared on every path and this branch runs
                //     once per deferral;
                //   * outside incompatible locks — the broad guard was dropped before this drain
                //     (`D2_RECV_GENUINE_GLOBAL_DROPPED` above).
                if clean_idle {
                    if let Some(out) = outgoing {
                        crate::kernel::boot::blocked_syscall_idle_provenance_set(
                            cpu_idx,
                            out,
                            crate::kernel::boot::BlockingSyscallClass::IpcRecv,
                        );
                        crate::yarm_log!(
                            "D2_RECV_GENUINE_IDLE_PROVENANCE_PUBLISHED cpu={} tid={} class=IpcRecv",
                            cpu.0,
                            out
                        );
                    }
                }
                crate::kernel::boot::d2_recv_dispatch_clear(cpu_idx);
                crate::yarm_log!("D2_RECV_GENUINE_DISPATCH_DONE result=idle cpu={}", cpu.0);
            }
        } else {
            crate::yarm_log!(
                "D2_RECV_GENUINE_FALLBACK reason=state_changed cpu={}",
                cpu.0
            );
            crate::kernel::boot::d2_recv_dispatch_clear(cpu_idx);
            // QEMU-SMP3: the other hart woke the receiver after the block committed; the queue
            // advance is still owed (see `settle_overtaken_deferral`).
            match settle_overtaken_deferral(
                shared,
                &trap_path,
                cpu,
                frame,
                "riscv_d2_recv_overtaken",
            ) {
                RiscvTrapEntryOutcome::ReturnToIncoming => switched = true,
                RiscvTrapEntryOutcome::ReturnToCurrent => {}
                idle => return Ok(idle),
            }
        }
    }

    // ── Stage 196E: queue-advancing FUTEXWAIT RETIREMENT drain ──
    // If the in-lock `futex_wait_current` recorded a one-shot FutexWait dispatch deferral
    // (published `Blocked(Futex)` + cleared `current`, declined the in-lock dispatch), perform
    // the authoritative post-lock switch to the INCOMING task now that the broad guard is
    // released: re-verify the outgoing waiter is STILL `Blocked(Futex)` (rank-2 task seam),
    // dequeue B (rank-1 scheduler seam), set B current, mark B Running (rank-2), then a brief
    // `with_cpu` re-acquire does the REAL RISC-V arch restore — construct + write B's SATP (with
    // the `sfence.vma` inside `write_satp`) and restore B's saved frame. This REUSES the 196D
    // switch machinery (write_satp / cr3_for_asid / restore_arch_thread_state); it does NOT
    // duplicate the SATP or frame-restore implementations. The bridge then `sret`s into B. This
    // is the FIRST genuine off-global-lock RISC-V syscall retirement that context-switches the
    // blocking caller. NO x86 CR3 / AArch64 TTBR0 logic is used.
    if cpu_idx < MAX_CPUS && crate::kernel::boot::futex_wait_dispatch_is_deferred(cpu_idx) {
        crate::yarm_log!("RISCV_FUTEX_WAIT_DISPATCH_DRAIN_BEGIN cpu={}", cpu.0);
        crate::yarm_log!("GLOBAL_LOCK_RETIRE_CLASS_BEGIN arch=riscv64 class=FutexWait");
        let outgoing = crate::kernel::boot::futex_wait_dispatch_outgoing(cpu_idx);
        // Lock-dropped proof: `futex_wait_reverify_blocked` re-acquires the rank-2 task seam
        // through the SharedKernel (only possible because the broad `with_cpu` guard was released
        // above — a still-held guard would deadlock) AND confirms the waiter is still
        // `Blocked(Futex)` (guards against a FutexWake race before dispatch).
        let reverify_ok = outgoing
            // U9-EXIT1 §3: the third admitted outgoing state, verified by its own predicate.
            .map(|t| {
                shared.futex_wait_reverify_blocked(t)
                    // U9-PAGEFAULT1 §2: the terminally-faulted state, admitted here as it has
                    // been in the AArch64 drain since U9-FT4 and by the SAME exact predicate.
                    // A FutexWait caller is `Blocked(Futex)`, a terminally faulted task is
                    // `Faulted`; both mean the outgoing task is off the CPU and a queue advance
                    // is owed, so they share THIS drain rather than growing a second one.
                    || shared.terminal_fault_reverify_faulted(t)
                    || crate::kernel::boot::exit_queue_advance_pending(cpu_idx)
                        .is_some_and(|(et, _)| et == t && shared.exit_reverify_ok(t))
            })
            .unwrap_or(false);
        crate::yarm_log!("RISCV_FUTEX_WAIT_DISPATCH_LOCK_DROPPED_OK cpu={}", cpu.0);
        if reverify_ok {
            if let Some(out) = outgoing {
                crate::yarm_log!("RISCV_FUTEX_WAIT_DISPATCH_REVERIFY_OK tid={}", out);
            }
            // Queue-advancing dequeue of the FIFO head (the incoming task B).
            let acquired = shared.queue_advance_acquire_incoming_split(
                trap_path.authority(),
                "riscv_futex_wait_dispatch",
                |k, a| k.futex_wait_dispatch_step_mut(a),
            );
            // U9-DISPATCH-CPU1 §2 — the settlement, replacing U9-YIELD2 §3's clear-cell +
            // `ReturnToCurrent`. That was insufficient, and `RefusedRolledBack` is why: undoing
            // the incoming dequeue puts that task BACK on the runqueue and leaves NOTHING
            // current, so "return to current" returned through a frame belonging to a task that
            // was simultaneously queued. The obligation is to end this trap with a task running
            // or with a genuinely idle CPU.
            //
            // A REFUSAL is settled HERE, with its own reason and its own idle provenance. The
            // GENUINE `Idle` selection is left to the established idle tail below, unchanged — so
            // a refusal never wears idle's name, and idle never loses its own.
            if let crate::runtime::DispatchAcquire::Torn { tid } = acquired {
                trap_path.retire();
                dispatch_torn_fatal(cpu, tid, "riscv_futex_wait_dispatch");
            }
            if !matches!(acquired, crate::runtime::DispatchAcquire::Idle)
                && acquired.token().is_none()
            {
                crate::kernel::boot::futex_wait_dispatch_clear(cpu_idx);
                crate::yarm_log!(
                    "RISCV_FUTEX_WAIT_DISPATCH_SETTLED cpu={} incoming=none reason={} settlement=kernel_idle",
                    cpu.0,
                    acquired.marker()
                );
                return Ok(RiscvTrapEntryOutcome::EnterKernelIdle {
                    reason: RiscvIdleReason::QueueAdvanceNoIncoming,
                });
            }
            if let Some(token) = acquired.token() {
                let inc = token.tid();

                crate::yarm_log!(
                    "RISCV_FUTEX_WAIT_DISPATCH_DEQUEUE_OK cpu={} incoming={}",
                    cpu.0,
                    inc
                );
                crate::yarm_log!(
                    "RISCV_FUTEX_WAIT_DISPATCH_CURRENT_SET_OK cpu={} incoming={}",
                    cpu.0,
                    inc
                );
                // U9-DISPATCH-CPU1 §2: the exact `Runnable → Running` mark now runs inside
                // `queue_advance_acquire_incoming_split`, which owns all five WA3A outcomes and
                // hands back only the two this drain can act on — a resumable token, or a
                // settlement. The transition itself, its provenance and its exact inverse are
                // unchanged; what moved is where they are matched.

                crate::yarm_log!("RISCV_FUTEX_WAIT_DISPATCH_RUNNING_OK incoming={}", inc);
                // U3 (canonical 203C): the EXACT-TOKEN resume transaction — real
                // `map_kernel_shared_into_asid` + page-table root + `write_satp` (which issues
                // the `sfence.vma`) inside the rank-2 activation seam, then the exact saved
                // context, the TLS take and any parked completion. No broad `with_cpu`
                // re-acquire and no broad-lock fallback: an exact-identity refusal rolls the
                // dequeue back and diverges rather than resuming another task's frame.
                let Some(asid) = direct_dispatch_resume_incoming(shared, token, &mut *frame) else {
                    crate::kernel::boot::futex_wait_dispatch_clear(cpu_idx);
                    dispatch_resume_refused_fatal(
                        shared,
                        token,
                        cpu,
                        inc,
                        "riscv_futex_wait_dispatch",
                    );
                };
                crate::yarm_log!(
                    "RISCV_FUTEX_WAIT_DISPATCH_SATP_OK incoming={} asid={}",
                    inc,
                    asid
                );
                crate::yarm_log!("RISCV_FUTEX_WAIT_DISPATCH_SFENCE_OK incoming={}", inc);
                crate::kernel::boot::futex_wait_dispatch_clear(cpu_idx);
                crate::yarm_log!("RISCV_FUTEX_WAIT_DISPATCH_FRAME_OK incoming={}", inc);
                crate::yarm_log!("RISCV_FUTEX_WAIT_DISPATCH_SRET_ARMED incoming={}", inc);
                crate::yarm_log!("RISCV_FUTEX_WAIT_DISPATCH_DONE result=ok");
                crate::yarm_log!(
                    "GLOBAL_LOCK_RETIRE_CLASS_DONE arch=riscv64 class=FutexWait result=ok"
                );
                // Stage 197B: an incoming task was dispatched + its frame/SATP armed → the tail
                // return is the typed ReturnToIncoming (NOT idle, NOT an error).
                switched = true;
            } else {
                // Stage 196F POST-LOCK IDLE OUTCOME: no runnable incoming task. This is a
                // SUCCESSFUL idle (not a failure): the outgoing caller stays `Blocked(Futex)`
                // (reverify_ok proved it above), `current` stays None, the deferral is cleared,
                // and the BSP enters the REAL RISC-V idle loop — via the bridge's EXISTING proven
                // idle policy — AFTER the broad lock is released. No frame is restored, no incoming
                // is fabricated, and no `sret` is attempted.
                crate::yarm_log!("RISCV_FUTEX_WAIT_DISPATCH_NO_INCOMING cpu={}", cpu.0);
                crate::yarm_log!("RISCV_FUTEX_WAIT_POST_LOCK_IDLE_BEGIN cpu={}", cpu.0);
                // U3 (canonical 203C): confirm `current` is None/idle through the authoritative
                // rank-1 scheduler seam. This is NOT a broad re-acquisition any more.
                //
                // What proves the broad guard is gone is the source position: Phase 2's
                // `with_cpu(cpu, …)` closure has already returned above, so no broad
                // `&mut KernelState` is alive here, and `cpu` is explicit and authoritative.
                //
                // Exact behavioral parity with the deleted `with_cpu` read. That read set
                // `current_cpu = cpu` (already this `cpu`, set by Phase 2) and evaluated
                // `matches!(kernel.current_tid(), None | Some(0))`, where `current_tid()`
                // resolves `scheduler.current_tid_on(current_cpu)` under the scheduler lock;
                // `current_tid_split_read(cpu)` resolves `scheduler.current_tid_on(cpu)` under
                // that same rank-1 lock. So: `None` → true, `Some(0)` → true, `Some(nonzero)`
                // → false, unchanged. The old `.unwrap_or(true)` covered a `with_cpu`
                // validation failure (invalid/offline CPU); the split read yields `None` in
                // exactly that case, which the `None` arm already maps to true. No broad-lock
                // fallback is added if the read declines.
                let current_none = matches!(shared.current_tid_split_read(cpu), None | Some(0));
                crate::yarm_log!(
                    "RISCV_FUTEX_WAIT_POST_LOCK_IDLE_LOCK_DROPPED_OK cpu={}",
                    cpu.0
                );
                crate::kernel::boot::futex_wait_dispatch_clear(cpu_idx);
                crate::yarm_log!("RISCV_FUTEX_WAIT_DISPATCH_DONE result=idle");
                crate::yarm_log!(
                    "GLOBAL_LOCK_RETIRE_CLASS_DONE arch=riscv64 class=FutexWait result=ok"
                );
                // Narrowly-gated idle-oracle attestation (default-off workload knob).
                // `outgoing_blocked=1` because reverify_ok proved the caller is still
                // `Blocked(Futex)`; `current_none` from the rank-1 seam read above.
                // `lock_dropped=1` is retained for smoke/contract compatibility, and since U3 it
                // attests that execution REACHED this post-broad-lock boundary — the outer
                // `with_cpu` closure returned — NOT that a fresh broad re-acquisition succeeded.
                // The retirement evidence is the census deletion plus this oracle actually
                // running; the marker field alone is not evidence.
                if crate::kernel::boot::riscv_futex_wait_idle_oracle_enabled() {
                    crate::yarm_log!(
                        "RISCV_FUTEX_WAIT_IDLE_ORACLE_DONE result=ok lock_dropped=1 current_none={} outgoing_blocked=1",
                        current_none as u32
                    );
                }
                crate::yarm_log!("RISCV_FUTEX_WAIT_POST_LOCK_IDLE_ENTERED cpu={}", cpu.0);
                // Stage 197B: return the EXPLICIT typed idle outcome (a SUCCESS), NOT an
                // `Err(Internal)` sentinel. The bridge matches `EnterKernelIdle`, asserts the
                // `current == None|Some(0)` invariant, emits RISCV_TYPED_IDLE_OUTCOME +
                // RISCV_KERNEL_IDLE_WAITING_FOR_IO, runs the timer/PLIC idle-safe-point init, and
                // enters `riscv_trap_halt` (wfi) — the SAME idle terminal, now typed. No stale
                // frame is restored and no `sret` is armed; the active flag was already cleared.
                return Ok(RiscvTrapEntryOutcome::EnterKernelIdle {
                    reason: RiscvIdleReason::FutexWaitNoIncoming,
                });
            }
        } else {
            // A split FutexWake flipped the outgoing waiter to Runnable before the drain ran —
            // do NOT stale-dispatch it away, do NOT double-enqueue, do NOT lose it, do NOT emit
            // retirement success. Clear the deferral and decline (unreachable in the controlled
            // single-dispatcher oracle: nothing runs between the in-lock publish and this drain).
            crate::kernel::boot::futex_wait_dispatch_clear(cpu_idx);
            crate::yarm_log!(
                "RISCV_FUTEX_WAIT_DISPATCH_DEFERRED reason=state_changed cpu={}",
                cpu.0
            );
            // QEMU-SMP3: the other hart's FutexWake overtook the drain; the queue advance is
            // still owed (see `settle_overtaken_deferral`).
            match settle_overtaken_deferral(
                shared,
                &trap_path,
                cpu,
                frame,
                "riscv_futex_wait_overtaken",
            ) {
                RiscvTrapEntryOutcome::ReturnToIncoming => switched = true,
                RiscvTrapEntryOutcome::ReturnToCurrent => {}
                idle => return Ok(idle),
            }
        }
    }

    // ── Stage 196G: queue-advancing YIELD RETIREMENT drain (DEFAULT-ON) ──
    // If the in-lock `yield_current` recorded a Yield deferral (set the caller Runnable,
    // re-enqueued it exactly once, cleared `current`, declined the in-lock dispatch), perform the
    // authoritative post-lock switch now that the broad guard is released: reverify `current` is
    // still cleared (lock-dropped proof), dequeue the FIFO head (another task, or the re-enqueued
    // caller itself when alone), set it current, mark it Running, then a brief `with_cpu` re-acquire
    // does the REAL RISC-V arch restore — construct + write the incoming SATP (`sfence.vma` inside
    // `write_satp`) and restore the incoming saved frame. The bridge then `sret`s into it. Reuses
    // the 196D–196F switch machinery; NO x86 CR3 / AArch64 TTBR0 logic. A published Yield ALWAYS
    // has an incoming (the re-enqueued caller) — there is NO idle outcome, and no-incoming is a real
    // invariant FAILURE (never idle, never `Err(Internal)`, never a fabricated task).
    if cpu_idx < MAX_CPUS && crate::kernel::boot::yield_dispatch_is_deferred(cpu_idx) {
        crate::yarm_log!("RISCV_YIELD_DISPATCH_DRAIN_BEGIN cpu={}", cpu.0);
        crate::yarm_log!("GLOBAL_LOCK_RETIRE_CLASS_BEGIN arch=riscv64 class=Yield");
        let outgoing = crate::kernel::boot::yield_dispatch_outgoing(cpu_idx);
        // Lock-dropped proof: `yield_reverify_ready` re-acquires the scheduler seam through the
        // SharedKernel (only possible because the broad `with_cpu` guard was released above — a
        // still-held guard would deadlock) AND confirms `current` is still cleared (the caller is
        // Runnable + queued exactly once).
        let reverify_ok = shared.yield_reverify_ready(cpu);
        crate::yarm_log!("RISCV_YIELD_DISPATCH_LOCK_DROPPED_OK cpu={}", cpu.0);
        if reverify_ok {
            if let Some(out) = outgoing {
                crate::yarm_log!("RISCV_YIELD_DISPATCH_REVERIFY_OK outgoing={}", out);
            }
            // Queue-advancing dequeue of the FIFO head.
            let acquired = shared.queue_advance_acquire_incoming_split(
                trap_path.authority(),
                "riscv_yield_dispatch",
                |k, a| k.yield_dispatch_step_mut(a),
            );
            // U9-DISPATCH-CPU1 §2 — the settlement, replacing U9-YIELD2 §3's clear-cell +
            // `ReturnToCurrent`. That was insufficient, and `RefusedRolledBack` is why: undoing
            // the incoming dequeue puts that task BACK on the runqueue and leaves NOTHING
            // current, so "return to current" returned through a frame belonging to a task that
            // was simultaneously queued. The obligation is to end this trap with a task running
            // or with a genuinely idle CPU.
            //
            // A REFUSAL is settled HERE, with its own reason and its own idle provenance. The
            // GENUINE `Idle` selection is left to the established idle tail below, unchanged — so
            // a refusal never wears idle's name, and idle never loses its own.
            if let crate::runtime::DispatchAcquire::Torn { tid } = acquired {
                trap_path.retire();
                dispatch_torn_fatal(cpu, tid, "riscv_yield_dispatch");
            }
            if !matches!(acquired, crate::runtime::DispatchAcquire::Idle)
                && acquired.token().is_none()
            {
                crate::kernel::boot::yield_dispatch_clear(cpu_idx);
                crate::yarm_log!(
                    "RISCV_YIELD_DISPATCH_SETTLED cpu={} incoming=none reason={} settlement=kernel_idle",
                    cpu.0,
                    acquired.marker()
                );
                return Ok(RiscvTrapEntryOutcome::EnterKernelIdle {
                    reason: RiscvIdleReason::QueueAdvanceNoIncoming,
                });
            }
            if let Some(token) = acquired.token() {
                let inc = token.tid();

                crate::yarm_log!(
                    "RISCV_YIELD_DISPATCH_DEQUEUE_OK cpu={} incoming={}",
                    cpu.0,
                    inc
                );
                crate::yarm_log!(
                    "RISCV_YIELD_DISPATCH_CURRENT_SET_OK cpu={} incoming={}",
                    cpu.0,
                    inc
                );
                // U9-DISPATCH-CPU1 §2: the exact `Runnable → Running` mark now runs inside
                // `queue_advance_acquire_incoming_split`, which owns all five WA3A outcomes and
                // hands back only the two this drain can act on — a resumable token, or a
                // settlement. The transition itself, its provenance and its exact inverse are
                // unchanged; what moved is where they are matched.

                crate::yarm_log!("RISCV_YIELD_DISPATCH_RUNNING_OK incoming={}", inc);
                // U3 (canonical 203C): the EXACT-TOKEN resume transaction — real
                // `map_kernel_shared_into_asid` + page-table root + `write_satp` (which issues
                // the `sfence.vma`) inside the rank-2 activation seam, then the exact saved
                // context, the TLS take and any parked completion. No broad `with_cpu`
                // re-acquire and no broad-lock fallback: an exact-identity refusal rolls the
                // dequeue back and diverges rather than resuming another task's frame.
                let Some(asid) = direct_dispatch_resume_incoming(shared, token, &mut *frame) else {
                    crate::kernel::boot::yield_dispatch_clear(cpu_idx);
                    dispatch_resume_refused_fatal(shared, token, cpu, inc, "riscv_yield_dispatch");
                };
                crate::yarm_log!(
                    "RISCV_YIELD_DISPATCH_SATP_OK incoming={} asid={}",
                    inc,
                    asid
                );
                crate::yarm_log!("RISCV_YIELD_DISPATCH_SFENCE_OK incoming={}", inc);
                crate::kernel::boot::yield_dispatch_clear(cpu_idx);
                crate::yarm_log!("RISCV_YIELD_DISPATCH_FRAME_OK incoming={}", inc);
                crate::yarm_log!("RISCV_YIELD_DISPATCH_SRET_ARMED incoming={}", inc);
                crate::yarm_log!("RISCV_YIELD_DISPATCH_DONE result=ok");
                crate::yarm_log!(
                    "GLOBAL_LOCK_RETIRE_CLASS_DONE arch=riscv64 class=Yield result=ok"
                );
                // Stage 197B: Yield always dispatched an incoming (the re-enqueued caller or
                // another task) → typed ReturnToIncoming. Yield NEVER produces an idle outcome.
                switched = true;
            } else {
                // A published Yield deferral MUST have an incoming (the re-enqueued caller is
                // always a candidate). No incoming is a genuine invariant FAILURE — NOT idle, NOT a
                // success, NO `Err(Internal)` sentinel, NO fabricated task. Clear the deferral and
                // emit the failure marker (unreachable in practice; the smoke rejects it).
                crate::kernel::boot::yield_dispatch_clear(cpu_idx);
                crate::yarm_log!(
                    "RISCV_YIELD_DISPATCH_FAIL reason=no_incoming cpu={} outgoing={:?}",
                    cpu.0,
                    outgoing
                );
            }
        } else {
            // An in-lock fallback superseded the deferral (current no longer cleared) — do NOT
            // double-dispatch. Clear and decline (unreachable single-CPU + IRQ-off).
            crate::kernel::boot::yield_dispatch_clear(cpu_idx);
            crate::yarm_log!(
                "RISCV_YIELD_DISPATCH_DEFERRED reason=state_changed cpu={}",
                cpu.0
            );
        }
    }

    if log_structural {
        crate::yarm_log!("RISCV_POST_LOCK_DRAIN_DONE cpu={} result=ok", cpu.0);
        crate::yarm_log!("RISCV_SHARED_TRAP_ENTRY_DONE cpu={}", cpu.0);
    }

    // ── Stage 200D-0D1: the RISC-V `CurrentTaskExited` consumer ─────────────────────────
    //
    // THE single RISC-V production call to `take_post_lock_trap_disposition`. Its position is
    // the contract, and every clause is a property of THIS line rather than of a comment:
    //
    //   after broad-lock release — Phase 2's `with_cpu` returned far above; the brief
    //                              re-acquire below is only possible BECAUSE the guard dropped
    //                              (a still-held guard would deadlock), so reaching the
    //                              validation at all is the proof.
    //   after every drain        — `drain_dispatch_post_work`, the reply-timeout collector +
    //                              drain, `drain_server_death_post_work`, the foundation
    //                              oracle, and the 196D/196E/196G switch drains have all run.
    //   before frame application — the bridge applies `tframe` to the hardware frame only
    //                              after this wrapper returns.
    //   before `sret`            — likewise; `sret` is the bridge's, several statements later.
    //
    // It must also precede the Stage 198A1 terminal-idle block below: that block treats
    // `current == None` WITHOUT blocking-seam provenance as a defect and takes the fatal `Err`
    // path. An accepted exit legitimately produces `current == None` with no provenance (nothing
    // blocked — the task is gone), so the exit outcome is decided here, before that check can
    // misread it.
    //
    // The consumer performs NO teardown, NO enqueue, NO PeerDeath or Timeout claim, NO result
    // publication, NO `publish_riscv_user_return`, NO userspace copy and NO second scheduler
    // path. It validates the exact `{tid, asid, cpu}` incarnation, attests the outcome, and
    // selects between the replacement the in-lock bypass already restored and the established
    // typed idle terminal.
    if let crate::kernel::boot::PostLockTrapDisposition::CurrentTaskExited { tid, asid } =
        crate::kernel::boot::take_post_lock_trap_disposition(cpu_idx)
    {
        crate::yarm_log!(
            "EXIT_TASK_BROAD_LOCK_RELEASED arch=riscv64 tid={} asid={} cpu={} broad_lock=0 holder=none result=ok",
            tid,
            asid.0,
            cpu.0
        );
        crate::yarm_log!(
            "EXIT_TASK_POST_LOCK_DRAIN_DONE arch=riscv64 cpu={} broad_lock=0 drains=all result=ok",
            cpu.0
        );
        crate::yarm_log!(
            "EXIT_TASK_DISPOSITION_CONSUMED arch=riscv64 tid={} asid={} cpu={} broad_lock=0 result=ok",
            tid,
            asid.0,
            cpu.0
        );
        // Lock-dropped proof + identity read in ONE coherent split transaction.
        //
        // U3 (canonical 203C): this was a brief broad `with_cpu` re-acquire. It is now
        // `post_lock_exit_validation_split`, which takes the SAME four read-only facts under
        // the rank-1 scheduler lock with the rank-2 task lock NESTED inside it — canonical
        // ascending rank order, one snapshot that cannot tear between the scheduler read and
        // the task read. Every clause the consumer decides on below is unchanged: full
        // `{tid, asid}` incarnation validation, an absent TCB meaning identity-safe AND
        // terminal, absence from EVERY CPU's runqueue rather than this CPU's alone, and the
        // identical `KernelError` for an invalid/offline CPU.
        //
        // The lock-dropped proof is undiminished: acquiring EITHER domain lock here is only
        // possible because the Phase-2 broad guard was released far above — the broad
        // `SpinLock<KernelState>` contains both domains, so a still-held guard would deadlock
        // exactly as it would have against the old `with_cpu`.
        let crate::runtime::PostLockExitValidation {
            current,
            identity_ok,
            terminal,
            in_runqueue,
        } = shared
            .post_lock_exit_validation_split(cpu, tid, asid)
            .map_err(|err| TrapHandleError::Syscall(err.into()))?;
        if current == Some(tid) {
            crate::yarm_log!(
                "EXIT_TASK_EXITING_STILL_CURRENT arch=riscv64 tid={} cpu={} result=fail",
                tid,
                cpu.0
            );
            return Err(TrapHandleError::Syscall(
                crate::kernel::syscall::SyscallError::Internal,
            ));
        }
        if !identity_ok || !terminal || in_runqueue {
            crate::yarm_log!(
                "EXIT_TASK_WRONG_IDENTITY arch=riscv64 tid={} asid={} identity_ok={} terminal={} in_runqueue={} result=fail",
                tid,
                asid.0,
                u32::from(identity_ok),
                u32::from(terminal),
                u32::from(in_runqueue)
            );
            return Err(TrapHandleError::Syscall(
                crate::kernel::syscall::SyscallError::Internal,
            ));
        }
        crate::yarm_log!(
            "EXIT_TASK_EXITING_NOT_CURRENT arch=riscv64 tid={} asid={} cpu={} broad_lock=0 result=ok",
            tid,
            asid.0,
            cpu.0
        );
        crate::yarm_log!(
            "EXIT_TASK_ABSENCE_VALIDATED arch=riscv64 tid={} asid={} current=0 runqueue=0 restore_owner=0 frame_source=0 identity=tid_asid broad_lock=0 result=ok",
            tid,
            asid.0
        );
        // sret / trap-depth ownership (Stage 200D-0D1 audit): RISC-V has NO software
        // trap-dispatch depth counter on this path — x86_64's `TRAP_DISPATCH_DEPTH` has no
        // RISC-V analogue, and the bridge owns the single `sret`. The correct number of
        // consumer-side clears is therefore ZERO, and none is made here.
        crate::yarm_log!(
            "EXIT_TASK_SRET_OWNER arch=riscv64 cpu={} owner=trap_bridge software_depth_clears=0 broad_lock=0 result=ok",
            cpu.0
        );
        match current {
            Some(next) if next != 0 => {
                if next == tid {
                    crate::yarm_log!(
                        "EXIT_TASK_RESELECTED_EXITING_TASK arch=riscv64 tid={} cpu={} result=fail",
                        tid,
                        cpu.0
                    );
                    return Err(TrapHandleError::Syscall(
                        crate::kernel::syscall::SyscallError::Internal,
                    ));
                }
                crate::yarm_log!(
                    "EXIT_TASK_RESTORE_OWNER arch=riscv64 owner=replacement exiting_tid={} next_tid={} cpu={} broad_lock=0 result=ok",
                    tid,
                    next,
                    cpu.0
                );
                // The replacement's saved sepc/sstatus/GPRs were applied to `tframe` by the
                // in-lock bypass (which sourced `current`, already the replacement). Nothing is
                // re-applied here: a second restore would be a duplicate frame authority.
                crate::yarm_log!(
                    "EXIT_TASK_RESTORE_DONE arch=riscv64 owner=replacement next_tid={} cpu={} frame_source=replacement_tcb result=ok",
                    next,
                    cpu.0
                );
                // Typed outcome: the resumed task differs from the trap's entering task, so the
                // bridge's `task_switched` write-back sources the replacement's saved context.
                switched = true;
            }
            _ => {
                crate::yarm_log!(
                    "EXIT_TASK_RESTORE_OWNER arch=riscv64 owner=idle exiting_tid={} cpu={} broad_lock=0 result=ok",
                    tid,
                    cpu.0
                );
                // No replacement: no frame was restored by the bypass and none is armed here.
                // Return the ESTABLISHED typed idle terminal — the same `riscv_trap_halt` (wfi)
                // path FutexWait-no-incoming and the terminal all-blocked case already use, with
                // its own provenance so a live log can tell which class idled. No second idle
                // loop is introduced, and no `sret` is attempted.
                return Ok(RiscvTrapEntryOutcome::EnterKernelIdle {
                    reason: RiscvIdleReason::ExitCurrentTaskNoRunnable,
                });
            }
        }
    }

    // Stage 198A1: blocking-syscall TERMINAL-IDLE on the Ok path, from AUTHORITATIVE PROVENANCE —
    // NOT from scheduler state alone. A canonical blocking syscall (IpcRecv / IpcCall / IpcSend)
    // that blocks the last runnable task succeeds (`Ok`) while clearing `current`; the arch-neutral
    // blocking seam published `BLOCKED_SYSCALL_IDLE_PROVENANCE` for the tid it blocked. We CONSUME
    // that token here (always, so it never leaks to the next trap) and combine it with the terminal
    // scheduler state:
    //   * provenance present + terminal (current None|Some(0) AND zero runnable) → typed
    //     `EnterKernelIdle { BlockedIpcNoRunnable }`. Without this the bridge would `sret` a stale
    //     frame as tid 0 and hot-spin re-entering the blocked recv (an `IPC_RECV_ENTER tid=0` loop).
    //   * terminal state WITHOUT provenance → a BUG (spurious `current == None`): emit a defensive
    //     marker and take the canonical `Err` path (RISCV_TRAP_HANDLE_FAILED). NEVER silent idle.
    //   * not terminal → the provenance (if any) is simply consumed; fall through to the same-task /
    //     incoming tail return. A plain IpcSend SENDER keeps `current` non-zero → ReturnToCurrent.
    // FutexWait no-incoming produced its own typed idle earlier and never reaches here; Yield either
    // switches (`switched=true`) or keeps `current` and never idles.
    if !switched {
        let provenance = crate::kernel::boot::blocked_syscall_idle_provenance_take(cpu_idx);
        // U3 (canonical 203C): the broad re-acquire is retired. `terminal_idle_on_cpu_split`
        // answers the identical predicate — `matches!(current, None | Some(0)) && runnable == 0`
        // — inside ONE rank-1 acquisition that validates and binds `cpu` exactly as `with_cpu`
        // did, so the two reads can no longer tear. A refused CPU returns the same `Err` class
        // and `.unwrap_or(false)` reports the same `false`.
        let terminal_idle = shared.terminal_idle_on_cpu_split(cpu).unwrap_or(false);
        match (provenance, terminal_idle) {
            (Some((blocked_tid, class)), true) => {
                crate::yarm_log!(
                    "RISCV_BLOCKED_IPC_IDLE_PROVENANCE_OK tid={} class={}",
                    blocked_tid,
                    class.as_str()
                );
                return Ok(RiscvTrapEntryOutcome::EnterKernelIdle {
                    reason: RiscvIdleReason::BlockedIpcNoRunnable,
                });
            }
            (None, true) if is_syscall => {
                // DEFENSIVE: terminal-idle scheduler state with NO authoritative blocking-syscall
                // provenance must NEVER be read as intentional idle — it is a bug (a non-blocking
                // syscall left `current == None`). Take the canonical error path.
                //
                // 199E-R1: this guard is about SYSCALLS, as its own contract above says
                // ("a canonical blocking syscall (IpcRecv / IpcCall / IpcSend) that blocks the
                // last runnable task"). A supervisor TIMER INTERRUPT taken while the system is
                // already at terminal idle legitimately observes exactly this state — no
                // provenance, no current, nothing runnable — because it interrupted the idle loop
                // rather than completing a syscall. Applying the syscall guard to it would turn
                // every idle tick into `Err(Internal)`, so the trap class is now part of the
                // predicate. A non-syscall trap falls through to the ordinary tail return below,
                // which reports `ReturnToCurrent` with `current == None`; the S-mode timer path
                // reads that as "still idle" and resumes the `wfi`.
                crate::yarm_log!(
                    "RISCV_BLOCKED_IDLE_NO_PROVENANCE cpu={} current_none=1 runnable=0 result=defensive_err",
                    cpu.0
                );
                return Err(TrapHandleError::Syscall(
                    crate::kernel::syscall::SyscallError::Internal,
                ));
            }
            (Some((blocked_tid, class)), false) => {
                // QEMU-SMP3: the block committed and this CPU found nothing to run, and THEN the
                // other hart's wake made work runnable here (possibly the blocked task itself)
                // before this terminal check. Not terminal any more — but if nothing is current,
                // "return to current" would `sret` through the blocked task's stale frame. The
                // queue advance is still owed; `settle_overtaken_deferral` discharges it, and
                // returns `ReturnToCurrent` only when a current really is installed.
                crate::yarm_log!(
                    "RISCV_BLOCKED_IPC_IDLE_OVERTAKEN tid={} class={} cpu={}",
                    blocked_tid,
                    class.as_str(),
                    cpu.0
                );
                match settle_overtaken_deferral(
                    shared,
                    &trap_path,
                    cpu,
                    frame,
                    "riscv_blocked_ipc_overtaken",
                ) {
                    RiscvTrapEntryOutcome::ReturnToIncoming => switched = true,
                    RiscvTrapEntryOutcome::ReturnToCurrent => {}
                    idle => return Ok(idle),
                }
            }
            _ => {}
        }
    }

    // Stage 197B: the sole non-idle tail return. The broad-lock handler succeeded (`Ok` above);
    // a switch drain either armed an incoming task (`switched` → ReturnToIncoming) or the caller
    // returns same-task (ReturnToCurrent). This is NEVER an idle outcome — idle is produced only
    // by the explicit typed idle branches (FutexWait no-incoming / terminal all-blocked).
    Ok(if switched {
        RiscvTrapEntryOutcome::ReturnToIncoming
    } else {
        RiscvTrapEntryOutcome::ReturnToCurrent
    })
}

/// Stage 196A (Part 5): RISC-V post-switch architecture-restore FOUNDATION.
///
/// This is the RISC-V analogue of x86_64 `restore_arch_thread_state` /
/// AArch64 `restore_arch_thread_state_post_switch`: it restores the incoming
/// task's user register context into the trap frame. On RISC-V a future
/// queue-advancing drain (FutexWait / Yield / D2, all still deferred) would call
/// this AFTER the authoritative out-of-lock dispatch selects an incoming task,
/// under a brief `with_cpu` re-acquire, to complete the switch. It is NOT wired
/// on any live RISC-V path in this foundation stage (no retirement class is
/// enabled), so `arch/trap_entry.rs::post_switch_restore_arch_thread_state`
/// only delegates here for its documented contract; the SATP/`sfence.vma`
/// activation for such a switch is performed by the trap bridge today
/// (`map_kernel_shared_into_asid` + `write_satp` on the resumed task's asid,
/// carrying the required ordering). Replacing the prior silent `Ok(())` no-op
/// with this documented, exercisable API is the Part 5 deliverable: a future
/// switch drain uses the incoming task's SATP/ASID (bridge activation) together
/// with the sepc/sstatus/GPR restore performed here via
/// `resume_current_thread_with_frame`.
pub fn restore_arch_thread_state_post_switch(
    kernel: &mut KernelState,
    cpu: CpuId,
    frame: Option<&mut TrapFrame>,
) -> Result<(), TrapHandleError> {
    // The register-context restore is identical to the same-task path: reload the
    // incoming task's user GPRs / sepc (saved_pc) / sstatus-derived state and TLS
    // base into the trap frame. The SATP/ASID activation that MUST precede the
    // `sret` for a genuine cross-task switch is the caller's responsibility (the
    // bridge does it today); this function owns only the frame-side restore.
    restore_arch_thread_state(kernel, cpu, frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arch::trap::Trap;

    #[test]
    fn decode_user_ecall_to_syscall() {
        let event = decode_trap_context(Riscv64TrapContext::exception(EXC_USER_ECALL, 0));
        assert_eq!(event.trap(), Trap::Syscall);
    }

    #[test]
    fn trap_entry_sets_cpu_and_handles_timer() {
        use crate::kernel::boot::Bootstrap;

        let mut state = crate::std::boxed::Box::new(Bootstrap::init().expect("init"));
        state.bring_up_cpu(CpuId(1)).expect("cpu1");

        handle_trap_entry(
            &mut state,
            CpuId(1),
            Riscv64TrapContext::exception(INTERRUPT_BIT | IRQ_SUPERVISOR_TIMER, 0),
            None,
        )
        .expect("timer");

        assert_eq!(state.current_cpu(), CpuId(1));
    }

    #[test]
    fn decode_unknown_scause_maps_to_unknown_event() {
        let event = decode_trap_context(Riscv64TrapContext::exception(INTERRUPT_BIT | 0x3f, 0));
        assert_eq!(event.trap(), Trap::Unknown);
    }

    #[test]
    fn trap_entry_restores_tls_for_resumed_thread() {
        use crate::kernel::boot::{Bootstrap, UserImageSpec};
        use crate::kernel::task::TaskClass;

        let mut state = crate::std::boxed::Box::new(Bootstrap::init().expect("init"));
        let (asid, _aspace_cap) = state.create_user_address_space().expect("asid");
        state
            .reserve_and_spawn_user_task_from_image_for_test(UserImageSpec {
                tid: 50,
                entry: 0x4000,
                asid: Some(asid),
                class: TaskClass::App,
                startup_args: UserImageSpec::DEFAULT_STARTUP_ARGS,
                ..Default::default()
            })
            .expect("leader");
        let tid = state
            .spawn_user_thread(50, 0xCAFE_0000, 0x8100_0000, 0x4010)
            .expect("thread");
        state.yield_current().expect("switch");
        assert_eq!(state.current_tid(), Some(tid));

        let mut frame = TrapFrame::new(0, [0; 6]);
        handle_trap_entry(
            &mut state,
            CpuId(1),
            Riscv64TrapContext::exception(INTERRUPT_BIT | IRQ_SUPERVISOR_TIMER, 0),
            Some(&mut frame),
        )
        .expect("trap");
        assert_eq!(last_restored_tls_base(CpuId(1)), Some(0xCAFE_0000));
    }

    #[test]
    fn tls_restore_slots_are_isolated_per_cpu() {
        use crate::kernel::boot::{Bootstrap, UserImageSpec};
        use crate::kernel::task::TaskClass;

        let mut state = crate::std::boxed::Box::new(Bootstrap::init().expect("init"));
        state.bring_up_cpu(CpuId(1)).expect("cpu1");
        let (asid, _aspace_cap) = state.create_user_address_space().expect("asid");
        state
            .reserve_and_spawn_user_task_from_image_for_test(UserImageSpec {
                tid: 60,
                entry: 0x4000,
                asid: Some(asid),
                class: TaskClass::App,
                startup_args: UserImageSpec::DEFAULT_STARTUP_ARGS,
                ..Default::default()
            })
            .expect("leader");
        let tid_a = state
            .spawn_user_thread(60, 0xAAA0_0000, 0x8200_0000, 0x4010)
            .expect("thread a");
        state.set_current_cpu(CpuId(1)).expect("switch cpu1");
        let _ = state.dispatch_next_task().expect("dispatch a");
        assert_eq!(state.current_tid(), Some(tid_a));
        let mut frame_a = TrapFrame::new(0, [0; 6]);
        handle_trap_entry(
            &mut state,
            CpuId(1),
            Riscv64TrapContext::exception(INTERRUPT_BIT | IRQ_SUPERVISOR_TIMER, 0),
            Some(&mut frame_a),
        )
        .expect("trap a");

        state
            .set_thread_tls_base(0, 0xBBB0_0000)
            .expect("set tls boot");
        state.set_current_cpu(CpuId(0)).expect("switch cpu0");
        let mut frame_b = TrapFrame::new(0, [0; 6]);
        handle_trap_entry(
            &mut state,
            CpuId(0),
            Riscv64TrapContext::exception(INTERRUPT_BIT | IRQ_SUPERVISOR_TIMER, 0),
            Some(&mut frame_b),
        )
        .expect("trap b");

        assert_eq!(last_restored_tls_base(CpuId(1)), Some(0xAAA0_0000));
        assert_eq!(last_restored_tls_base(CpuId(0)), Some(0xBBB0_0000));
    }
}

/// VFS-LIFETIME1 — a split route that COMPLETES the caller's syscall may still have stashed a
/// blocked-waiter delivery: NR 7's direct reply with a capability is produced by the route and
/// executed by `drain_dispatch_post_work`. The shared x86_64 + AArch64 bridge falls through to
/// that drain before the caller returns ("no early return"); these two arms returned first, so
/// the receiver's capability was minted only by a LATER trap on this CPU, after the replier's
/// next syscall had already run. Live: initramfs's NR 22 released the source of a grant whose
/// delivery to VFS was still stashed, and the delayed delivery then failed to materialize. Drained
/// here, the delivery completes inside the trap that produced it, as on the other two ports. An
/// empty stash (every other split syscall) costs one load and changes nothing. It is the SAME
/// channel the post-lock phase drains — the wrapper's second drain POINT, not a second channel: a
/// split `Complete` never sets the active flag and never reaches the post-lock phase.
fn riscv_drain_split_complete_post_work(
    shared: &crate::runtime::SharedKernel,
    cpu: CpuId,
    frame: &mut TrapFrame,
    nr: usize,
) -> Result<(), TrapHandleError> {
    let cpu_idx = cpu.0 as usize;
    // SAFETY: local-CPU trap path, interrupts disabled — the stash's own access discipline.
    if cpu_idx >= MAX_CPUS
        || !unsafe { crate::kernel::boot::DISPATCH_POST_WORK_STASH[cpu_idx].is_occupied() }
    {
        return Ok(());
    }
    let disposition = shared.drain_dispatch_post_work(cpu, Some(&mut *frame))?;
    crate::yarm_log!(
        "RISCV_SPLIT_COMPLETE_POST_WORK_DRAINED nr={} cpu={} disposition={}",
        nr,
        cpu.0,
        match disposition {
            crate::kernel::dispatch_post_work::DispatchPostWorkDisposition::NoCallerAction =>
                "no_caller_action",
            _ => "unexpected",
        }
    );
    Ok(())
}
