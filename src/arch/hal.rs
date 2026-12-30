// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

use crate::kernel::scheduler::CpuId;
use crate::kernel::trap::TrapEvent;
use crate::kernel::vm::Asid;

/// Thin machine-adaptation boundary for YARM kernel core.
///
/// The kernel core should only rely on these primitive operations:
/// - address-space switch
/// - interrupt acknowledge/delivery handoff
/// - timer programming
pub trait Hal {
    type TrapContext;

    /// Activate `asid` on `cpu`.
    ///
    /// Stage 199D takes `cpu` explicitly: an active address space is **CPU-local** hardware
    /// state (TTBR0_EL1 / CR3 are per-core registers), so the record of what is active must be
    /// keyed by CPU. Passing it in is what stops one core's activation from being recorded as,
    /// or overwritten by, another's.
    fn switch_address_space(&mut self, cpu: CpuId, asid: Asid);
    fn acknowledge_interrupt(&mut self, cpu: CpuId, irq_line: u16);
    fn complete_external_interrupt(&mut self, irq_line: u16);
    fn program_timer_deadline(&mut self, cpu: CpuId, ticks_from_now: u64);
    fn decode_trap_event(&self, context: &Self::TrapContext) -> TrapEvent;
}

/// Stage 199D — the AUTHORITATIVE, **per-CPU** record of which address space is activated.
///
/// This used to be a plain `Option<Asid>` field inside `SelectedIsaHal`, which lives inside
/// `KernelState` and is therefore reachable only under the broad lock. AArch64 blocker 3 needs
/// the incoming task's ASID/TTBR0 activated from the post-lock dispatch drain, where the broad
/// lock is deliberately not held — and writing the record there would be a `KernelState`
/// mutation.
///
/// Moving the record to a lock-free cell keeps ONE authority rather than creating a second:
/// [`SelectedIsaHal::active_asid_on`] READS this table, so an activation performed off-lock and
/// one performed under the broad lock are observed identically by every existing consumer.
///
/// It is **keyed by CPU**. `TTBR0_EL1` and `CR3` are per-core registers, so "the active address
/// space" is not a global fact: a single cell would let one core's activation silently
/// overwrite another's, and a consumer on CPU 0 could read CPU 1's ASID and compute the wrong
/// page-table root from it. The single-dispatcher slice makes that unobservable today, but the
/// record must not encode that assumption — the wake-only APs already run their own trap paths.
///
/// `u32::MAX` is the "nothing activated yet on this CPU" sentinel (`Asid` is a `u16`).
static ACTIVE_ASID: [core::sync::atomic::AtomicU32; crate::kernel::scheduler::MAX_CPUS] =
    [const { core::sync::atomic::AtomicU32::new(u32::MAX) }; crate::kernel::scheduler::MAX_CPUS];

/// Record an address-space activation on `cpu`. Called by every activation path, on and off
/// lock. Out-of-range CPU indices are ignored rather than aliasing another CPU's slot.
pub(crate) fn note_address_space_activated(cpu: CpuId, asid: Asid) {
    let idx = cpu.0 as usize;
    if idx < crate::kernel::scheduler::MAX_CPUS {
        ACTIVE_ASID[idx].store(asid.0 as u32, core::sync::atomic::Ordering::Release);
    }
}

/// AP-SCHED4 §B — x86_64: is `asid`'s root loaded on `cpu` right now, with `cpu`'s record naming
/// `asid`? Both, or the answer is no. Every path that changes the record loads CR3 first
/// (activation, the kernel-root transition), so a record that names `asid` while the hardware
/// holds `asid`'s CR3 has named it continuously since that CR3's last load — and that load
/// flushed the PCID. `cpu` must be the executing CPU.
///
/// VM-COPYOUT3: unless an invalidation of `asid` that named `cpu` was not acknowledged since. Then
/// the root's last load is no fence, and the caller loads it again.
///
/// VM-COPYOUT3A: nor while a private copy is installed and its invalidation has not ended
/// ([`PrivateCopyInstall`]). The flag above is set only when the wait for the answers has failed.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
pub(crate) fn x86_user_root_resident(cpu: CpuId, asid: Asid) -> bool {
    active_address_space(cpu) == Some(asid)
        && !private_copy_under_way()
        && !take_unacknowledged(cpu)
        && crate::arch::x86_64::page_table::cr3_for_asid(asid)
            .is_some_and(|cr3| cr3 == crate::arch::x86_64::page_table::read_hw_cr3())
}

/// VM-COPYOUT3 — the CPUs that an invalidation named and that did not acknowledge it, each until it
/// next loads a user root for that reason.
///
/// A request may never have reached such a CPU (x86_64: its mailbox stayed busy) or may have been
/// written over by the next one after the wait for it ran out. An activation is its other fence,
/// and on x86_64 the resident-root rule would skip exactly that. Nothing here waits, and no
/// request is repeated.
static UNACKNOWLEDGED: [core::sync::atomic::AtomicBool; crate::kernel::scheduler::MAX_CPUS] =
    [const { core::sync::atomic::AtomicBool::new(false) }; crate::kernel::scheduler::MAX_CPUS];

/// An invalidation that named `targets` ended without every acknowledgement. The new mapping is in
/// the page table already, so a root loaded after this store cannot bring the old one back.
pub(crate) fn note_unacknowledged(targets: u64) {
    for (cpu, slot) in UNACKNOWLEDGED.iter().enumerate() {
        if targets & (1u64 << cpu) != 0 {
            slot.store(true, core::sync::atomic::Ordering::Release);
        }
    }
}

/// Whether `cpu` still owes that fence. The caller gives it: it loads a user root before it returns
/// to user mode.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub(crate) fn take_unacknowledged(cpu: CpuId) -> bool {
    UNACKNOWLEDGED.get(cpu.0 as usize).is_some_and(|slot| {
        slot.load(core::sync::atomic::Ordering::Acquire)
            && slot.swap(false, core::sync::atomic::Ordering::AcqRel)
    })
}

/// The part of [`x86_user_root_resident`] that a hosted build has: may `cpu` run a thread of
/// `asid` without loading its root?
#[cfg(test)]
pub(crate) fn may_keep_root(cpu: CpuId, asid: Asid) -> bool {
    active_address_space(cpu) == Some(asid)
        && !private_copy_under_way()
        && !take_unacknowledged(cpu)
}

/// VM-COPYOUT3A — private copies between their install and the end of their invalidation, on all
/// CPUs together.
///
/// In that time the page is writable for everyone who looks at the page table, and another CPU can
/// still translate it to the page it replaced. A second writer delivers into the new page and wakes
/// a receiver on such a CPU: x86_64 would skip the load of a root that is there already, and the
/// receiver would read the old page. Its request may not have been sent yet, or waits for a mailbox.
static PRIVATE_COPIES_UNDER_WAY: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

/// One such copy. It begins before the hold that installs, so whoever sees the new page under that
/// lock and wakes a thread for it is behind the count; and it ends after `note_unacknowledged`.
pub(crate) struct PrivateCopyInstall(());

impl PrivateCopyInstall {
    pub(crate) fn begin() -> Self {
        PRIVATE_COPIES_UNDER_WAY.fetch_add(1, core::sync::atomic::Ordering::AcqRel);
        Self(())
    }
}

impl Drop for PrivateCopyInstall {
    fn drop(&mut self) {
        PRIVATE_COPIES_UNDER_WAY.fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
    }
}

/// Asked before the flag: a copy that ended without an answer sets the flag first.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
fn private_copy_under_way() -> bool {
    PRIVATE_COPIES_UNDER_WAY.load(core::sync::atomic::Ordering::Acquire) != 0
}

/// The address space currently activated on `cpu`, or `None` if none has been.
pub(crate) fn active_address_space(cpu: CpuId) -> Option<Asid> {
    let idx = cpu.0 as usize;
    if idx >= crate::kernel::scheduler::MAX_CPUS {
        return None;
    }
    match ACTIVE_ASID[idx].load(core::sync::atomic::Ordering::Acquire) {
        u32::MAX => None,
        raw => Some(Asid(raw as u16)),
    }
}

/// VM-INVALIDATION1 — every CPU whose last recorded activation is `asid`: the CPUs on which
/// that address space's page-table root may still be LOADED, whether or not any task of it is
/// current there. A CPU that ran the space and then went idle keeps its root (no port switches
/// roots on idle entry), so this is the fact a teardown must consult before it frees the root.
///
/// Each activation path records AFTER its root load, so a recorded CPU over-approximates — a CPU
/// still switching away keeps its old record until the new root is live.
pub(crate) fn address_space_loaded_bitmap(asid: Asid) -> u64 {
    let mut bitmap = 0u64;
    for (cpu, slot) in ACTIVE_ASID.iter().enumerate() {
        if slot.load(core::sync::atomic::Ordering::Acquire) == asid.0 as u32 {
            bitmap |= 1u64 << cpu;
        }
    }
    bitmap
}

/// AP-SCHED1 §3 — `cpu` has LEFT every user address space: its hardware now translates through the
/// kernel's own space, which holds no user root at all. Called only after that change is complete
/// (the root write AND the invalidation that retires every earlier tenant's translations), so a
/// teardown that reads this record and sees nothing loaded may free the old root.
///
/// The record is never cleared on its own: clearing it while a user root is still loaded would
/// let a teardown free a root this CPU still translates through. [`leave_user_root`] is the one
/// caller, and it clears only behind the hardware change — on the configurations that transition
/// (RISC-V, AArch64 since AP-SCHED3, x86_64 since AP-SCHED4, and the hosted model).
#[cfg(any(
    feature = "hosted-dev",
    target_arch = "riscv64",
    target_arch = "aarch64",
    target_arch = "x86_64"
))]
fn note_user_root_released(cpu: CpuId) {
    let idx = cpu.0 as usize;
    if idx < crate::kernel::scheduler::MAX_CPUS {
        ACTIVE_ASID[idx].store(u32::MAX, core::sync::atomic::Ordering::Release);
    }
}

/// AP-SCHED1 §3 — THE architecture-owned transition from a user root to the kernel's own address
/// space, for an idle arrival and for a self-exit before it becomes observable.
///
/// * RISC-V: the kernel space is Bare translation (`satp = 0`) — the space the boot hart runs
///   before its first user entry and every secondary runs from bring-up. It has no page tables,
///   so a teardown can free nothing it walks. `csrw satp, zero` then `sfence.vma zero, zero`
///   retires every translation of the space being left, and only then is the record released.
///   Every resume to U-mode rewrites `satp` (and fences), so leaving the user root anywhere in
///   kernel context is safe even when the task later resumes.
/// * AArch64 (AP-SCHED3 §C): the kernel space is the bootstrap identity root (`TTBR0_EL1` with
///   ASID 0, which no user space is ever given), the root every CPU ran on before its first user
///   entry. `msr ttbr0_el1` then `isb`: from the `isb` on, no translation of the departing space
///   is started on this CPU, and only then is the record released. The departing space's cached
///   entries are retired by the teardown's own broadcast `tlbi aside1is; dsb ish`, which runs
///   before any root is freed (`vm::arch_unregister_asid`), so this transition needs no TLBI of its
///   own; every resume rewrites `TTBR0_EL1` through `activate_asid`.
/// * x86_64 (AP-SCHED4): CR3 becomes the kernel's own root (the boot root, PCID 0, the no-flush
///   bit clear, so the load also flushes PCID 0's non-global entries) and only then is the record
///   released. No CR3 load composes the no-flush bit (VM-INVALIDATION1), so the next load of a
///   departed root's PCID — its own resume, or a reuse after teardown — flushes that PCID's
///   entries; every resume re-activates its root through `activate_asid`.
/// * hosted: models the selected configuration's record protocol (no hardware to switch).
///
/// Returns `true` when the CPU left its user root.
pub(crate) fn leave_user_root(cpu: CpuId) -> bool {
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
    {
        // AP-SCHED1 witness: which root this CPU is leaving (observation only).
        #[cfg(feature = "riscv64-apsched-witness")]
        let leaving = active_address_space(cpu);
        crate::arch::riscv64::page_table::enter_bare_kernel_space();
        note_user_root_released(cpu);
        #[cfg(feature = "riscv64-apsched-witness")]
        crate::kernel::apsched_witness::note_root_left(cpu, leaving);
        true
    }
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
    {
        // AP-SCHED3 witness: which root this CPU is leaving (observation only).
        #[cfg(feature = "aarch64-apsched-witness")]
        let leaving = active_address_space(cpu);
        if !crate::arch::aarch64::page_table::enter_kernel_root() {
            return false;
        }
        note_user_root_released(cpu);
        #[cfg(feature = "aarch64-apsched-witness")]
        crate::kernel::apsched_witness::note_root_left(cpu, leaving);
        true
    }
    // AP-SCHED4 §B: x86_64 — CR3 becomes the kernel's own root (the boot root: no user mapping,
    // PCID 0, no-flush bit clear), and only then is the activation record released.
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
    {
        #[cfg(feature = "x86-apsched-witness")]
        let leaving = active_address_space(cpu);
        if !crate::arch::x86_64::descriptor_tables::enter_kernel_root() {
            return false;
        }
        note_user_root_released(cpu);
        #[cfg(feature = "x86-apsched-witness")]
        crate::kernel::apsched_witness::note_root_left(cpu, leaving);
        true
    }
    #[cfg(feature = "hosted-dev")]
    {
        note_user_root_released(cpu);
        true
    }
}

/// AP-SCHED1 — the REMOTE half of an enqueue already COMMITTED on `target`'s run queue: when the
/// CPU executing this is not `target`, interrupt `target` so it looks at its queue. Called by every
/// production enqueue owner after its rank-1 commit, with no domain lock held.
///
/// * RISC-V: the executing CPU is derived from the trap stack this code runs on (the trap bridge's
///   own authority, `riscv_executing_cpu`), and the reschedule IPI is the existing publication-
///   before-notification owner, which refuses (sending nothing) a target that is not a published
///   IPI target — a wake-only CPU, or one not yet admitted.
/// * AArch64 (AP-SCHED3 §C): the executing CPU is its own `TPIDR_EL1` logical id, and the
///   reschedule SGI is the existing QEMU-SMP2 owner (`smp::send_reschedule_sgi`): `dsb ishst`
///   publishes the committed enqueue before the `GICD_SGIR` write, and a target that never
///   published its interface bit — a wake-only CPU, one not yet admitted, or one whose admission
///   failed and withdrew it — is refused, writing nothing.
/// * x86_64: nothing here — its user tasks run on the boot CPU only; its existing remote senders
///   (the NR 6 / NR 7 direct drains, under the diagnostic knob) are unchanged.
/// * hosted: counted per target, so the suite can prove every enqueue owner reaches this.
pub(crate) fn notify_enqueued(target: CpuId) {
    // SCHED-LOCK1 witness (default-off): the notification, as the production owner makes it.
    #[cfg(all(
        feature = "sched-lock1-witness",
        not(feature = "hosted-dev"),
        any(
            target_arch = "riscv64",
            target_arch = "aarch64",
            target_arch = "x86_64"
        )
    ))]
    crate::kernel::schedlock1_witness::notify(target);
    // RT-SCHED1A (SC-PRI-13): under the RT profile a LOCAL enqueue is announced too, by raising
    // this CPU's own reschedule interrupt. Interrupts are masked here (every caller is a trap, a
    // kernel thread's masked section or the dispatcher), so it stays pending until this CPU next
    // leaves masked kernel code — returning to its task, or reaching a kernel thread's unmasked
    // body — which is exactly its next legal scheduling point; the arrival re-checks priority
    // there (`syscall_split::settle_rt_reschedule`, `KThreadCtx::sched_point`). Several pending
    // raises coalesce into one arrival. GP raises nothing locally, exactly as before.
    let rt_local = crate::kernel::scheduler::rt_profile_active();
    let _ = rt_local;
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
    {
        let me = crate::arch::riscv64::boot::riscv_executing_cpu();
        if me != target {
            let _ = crate::arch::riscv64::ipi::send_reschedule(me, target);
        } else if rt_local {
            crate::arch::riscv64::ipi::raise_local_reschedule(me);
        }
    }
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
    {
        let me = CpuId(crate::arch::aarch64::this_cpu_index() as u8);
        if me != target {
            let _ = crate::arch::aarch64::smp::send_reschedule_sgi(me, target);
        } else if rt_local {
            let _ = crate::arch::aarch64::smp::raise_local_reschedule_sgi(me);
        }
    }
    // AP-SCHED4 §B: x86_64 — the executing CPU is its own APIC ID through the map, and the
    // reschedule IPI is the 0xF1 owner (`smp::send_reschedule_ipi`), which refuses (sending
    // nothing) a target that has not admitted itself to production dispatch.
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
    {
        let me = crate::arch::x86_64::descriptor_tables::current_cpu_id();
        if me != target {
            let _ = crate::arch::x86_64::smp::send_reschedule_ipi(me, target);
        } else if rt_local {
            crate::arch::x86_64::smp::raise_local_reschedule_ipi(me);
        }
    }
    #[cfg(feature = "hosted-dev")]
    {
        if let Some(n) = NOTIFIED.get(target.0 as usize) {
            n.fetch_add(1, core::sync::atomic::Ordering::AcqRel);
        }
    }
}

/// AP-SCHED1 — does [`notify_enqueued`] announce a remote enqueue on this build? Where it does, an
/// owner may place a task on another CPU and rely on that CPU being told; where it does not, the
/// owners that pin to the current CPU for exactly that reason (the fork child) keep doing so.
/// AP-SCHED4 §B: x86_64 announces too.
pub(crate) const REMOTE_ENQUEUE_NOTIFIED: bool = cfg!(all(
    not(feature = "hosted-dev"),
    any(
        target_arch = "riscv64",
        target_arch = "aarch64",
        target_arch = "x86_64"
    )
));

/// Hosted: how many committed enqueues were announced to each target CPU.
#[cfg(feature = "hosted-dev")]
static NOTIFIED: [core::sync::atomic::AtomicU64; crate::kernel::scheduler::MAX_CPUS] =
    [const { core::sync::atomic::AtomicU64::new(0) }; crate::kernel::scheduler::MAX_CPUS];

/// Hosted: the announcement count for `cpu` (see [`notify_enqueued`]).
#[cfg(feature = "hosted-dev")]
#[allow(dead_code)]
pub(crate) fn enqueues_notified(cpu: CpuId) -> u64 {
    NOTIFIED
        .get(cpu.0 as usize)
        .map_or(0, |n| n.load(core::sync::atomic::Ordering::Acquire))
}

/// Clear one CPU's activation record. Test-support and boot-reset only.
// Reachable from the tests below and from a boot reset; a plain hosted `lib` build compiles no
// route to it, exactly like the sibling `*_from_raw` domain projectors.
#[allow(dead_code)]
pub(crate) fn reset_active_address_space(cpu: CpuId) {
    let idx = cpu.0 as usize;
    if idx < crate::kernel::scheduler::MAX_CPUS {
        ACTIVE_ASID[idx].store(u32::MAX, core::sync::atomic::Ordering::Release);
    }
}

/// Clear every CPU's activation record. Test-support and boot-reset only.
#[allow(dead_code)]
pub(crate) fn reset_all_active_address_spaces() {
    for slot in ACTIVE_ASID.iter() {
        slot.store(u32::MAX, core::sync::atomic::Ordering::Release);
    }
}

#[derive(Debug, Default)]
pub struct SelectedIsaHal {
    _private: (),
}

impl SelectedIsaHal {
    /// The address space currently activated on `cpu`.
    ///
    /// Reads the single authoritative per-CPU record, so a switch performed by the off-lock
    /// AArch64 dispatch drain is visible here exactly as an in-lock switch is.
    pub fn active_asid_on(&self, cpu: CpuId) -> Option<Asid> {
        active_address_space(cpu)
    }
}

impl Hal for SelectedIsaHal {
    type TrapContext = crate::arch::hal_adapters::AdapterTrapContext;

    fn switch_address_space(&mut self, cpu: CpuId, asid: Asid) {
        if crate::arch::hal_adapters::switch_address_space(asid) {
            note_address_space_activated(cpu, asid);
        }
    }

    fn acknowledge_interrupt(&mut self, _cpu: CpuId, irq_line: u16) {
        crate::arch::hal_adapters::acknowledge_interrupt(_cpu, irq_line);
    }

    fn complete_external_interrupt(&mut self, irq_line: u16) {
        crate::arch::hal_adapters::complete_external_interrupt(irq_line);
    }

    fn program_timer_deadline(&mut self, cpu: CpuId, ticks_from_now: u64) {
        crate::arch::hal_adapters::program_timer_deadline(cpu, ticks_from_now);
    }

    fn decode_trap_event(&self, context: &Self::TrapContext) -> TrapEvent {
        crate::arch::hal_adapters::decode_trap_event(*context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::trap::{FaultAccess, FaultInfo};
    use crate::kernel::vm::VirtAddr;

    #[derive(Debug, Clone, Copy)]
    struct RiscvTrapContext {
        scause: usize,
        stval: usize,
    }

    #[derive(Debug, Default)]
    struct MockRiscvHal {
        last_asid: Option<(CpuId, Asid)>,
        last_irq: Option<(CpuId, u16)>,
        last_completed_irq: Option<u16>,
        last_timer: Option<(CpuId, u64)>,
    }

    impl Hal for MockRiscvHal {
        type TrapContext = RiscvTrapContext;

        fn switch_address_space(&mut self, cpu: CpuId, asid: Asid) {
            self.last_asid = Some((cpu, asid));
        }

        fn acknowledge_interrupt(&mut self, cpu: CpuId, irq_line: u16) {
            self.last_irq = Some((cpu, irq_line));
        }

        fn complete_external_interrupt(&mut self, irq_line: u16) {
            self.last_completed_irq = Some(irq_line);
        }

        fn program_timer_deadline(&mut self, cpu: CpuId, ticks_from_now: u64) {
            self.last_timer = Some((cpu, ticks_from_now));
        }

        fn decode_trap_event(&self, context: &Self::TrapContext) -> TrapEvent {
            if context.scause == 8 {
                TrapEvent::Syscall
            } else {
                TrapEvent::PageFault(FaultInfo::user(
                    VirtAddr(context.stval as u64),
                    FaultAccess::Write,
                ))
            }
        }
    }

    #[derive(Debug, Clone, Copy)]
    struct X86TrapContext {
        vector: u8,
        fault_addr: usize,
    }

    #[derive(Debug, Default)]
    struct MockX86Hal {
        last_asid: Option<(CpuId, Asid)>,
        last_irq: Option<(CpuId, u16)>,
        last_completed_irq: Option<u16>,
        last_timer: Option<(CpuId, u64)>,
    }

    impl Hal for MockX86Hal {
        type TrapContext = X86TrapContext;

        fn switch_address_space(&mut self, cpu: CpuId, asid: Asid) {
            self.last_asid = Some((cpu, asid));
        }

        fn acknowledge_interrupt(&mut self, cpu: CpuId, irq_line: u16) {
            self.last_irq = Some((cpu, irq_line));
        }

        fn complete_external_interrupt(&mut self, irq_line: u16) {
            self.last_completed_irq = Some(irq_line);
        }

        fn program_timer_deadline(&mut self, cpu: CpuId, ticks_from_now: u64) {
            self.last_timer = Some((cpu, ticks_from_now));
        }

        fn decode_trap_event(&self, context: &Self::TrapContext) -> TrapEvent {
            if context.vector == 0x80 {
                TrapEvent::Syscall
            } else {
                TrapEvent::PageFault(FaultInfo::user(
                    VirtAddr(context.fault_addr as u64),
                    FaultAccess::Read,
                ))
            }
        }
    }

    #[derive(Debug, Clone, Copy)]
    struct Aarch64TrapContext {
        esr: u32,
        far: u64,
    }

    #[derive(Debug, Default)]
    struct MockAarch64Hal {
        last_asid: Option<(CpuId, Asid)>,
        last_irq: Option<(CpuId, u16)>,
        last_completed_irq: Option<u16>,
        last_timer: Option<(CpuId, u64)>,
    }

    impl Hal for MockAarch64Hal {
        type TrapContext = Aarch64TrapContext;

        fn switch_address_space(&mut self, cpu: CpuId, asid: Asid) {
            self.last_asid = Some((cpu, asid));
        }

        fn acknowledge_interrupt(&mut self, cpu: CpuId, irq_line: u16) {
            self.last_irq = Some((cpu, irq_line));
        }

        fn complete_external_interrupt(&mut self, irq_line: u16) {
            self.last_completed_irq = Some(irq_line);
        }

        fn program_timer_deadline(&mut self, cpu: CpuId, ticks_from_now: u64) {
            self.last_timer = Some((cpu, ticks_from_now));
        }

        fn decode_trap_event(&self, context: &Self::TrapContext) -> TrapEvent {
            if context.esr == 0x15 {
                TrapEvent::Syscall
            } else {
                TrapEvent::PageFault(FaultInfo::user(VirtAddr(context.far), FaultAccess::Read))
            }
        }
    }

    #[test]
    fn hal_contract_is_isa_agnostic_for_riscv_like_impl() {
        let mut hal = MockRiscvHal::default();
        hal.switch_address_space(CpuId(0), Asid(3));
        hal.acknowledge_interrupt(CpuId(0), 9);
        hal.complete_external_interrupt(9);
        hal.program_timer_deadline(CpuId(0), 100);

        let trap = hal.decode_trap_event(&RiscvTrapContext {
            scause: 8,
            stval: 0,
        });
        assert_eq!(trap, TrapEvent::Syscall);
        assert_eq!(hal.last_asid, Some((CpuId(0), Asid(3))));
        assert_eq!(hal.last_irq, Some((CpuId(0), 9)));
        assert_eq!(hal.last_completed_irq, Some(9));
        assert_eq!(hal.last_timer, Some((CpuId(0), 100)));
    }

    #[test]
    fn hal_contract_is_isa_agnostic_for_x86_like_impl() {
        let mut hal = MockX86Hal::default();
        hal.switch_address_space(CpuId(1), Asid(7));
        hal.acknowledge_interrupt(CpuId(1), 33);
        hal.complete_external_interrupt(33);
        hal.program_timer_deadline(CpuId(1), 250);

        let trap = hal.decode_trap_event(&X86TrapContext {
            vector: 14,
            fault_addr: 0xDEAD_0000,
        });
        assert_eq!(
            trap,
            TrapEvent::PageFault(FaultInfo::user(VirtAddr(0xDEAD_0000), FaultAccess::Read))
        );
        assert_eq!(hal.last_asid, Some((CpuId(1), Asid(7))));
        assert_eq!(hal.last_irq, Some((CpuId(1), 33)));
        assert_eq!(hal.last_completed_irq, Some(33));
        assert_eq!(hal.last_timer, Some((CpuId(1), 250)));
    }

    #[test]
    fn hal_contract_is_isa_agnostic_for_aarch64_like_impl() {
        let mut hal = MockAarch64Hal::default();
        hal.switch_address_space(CpuId(2), Asid(9));
        hal.acknowledge_interrupt(CpuId(2), 41);
        hal.complete_external_interrupt(41);
        hal.program_timer_deadline(CpuId(2), 500);

        let trap = hal.decode_trap_event(&Aarch64TrapContext {
            esr: 0x24,
            far: 0xABCD_1000,
        });
        assert_eq!(
            trap,
            TrapEvent::PageFault(FaultInfo::user(VirtAddr(0xABCD_1000), FaultAccess::Read))
        );
        assert_eq!(hal.last_asid, Some((CpuId(2), Asid(9))));
        assert_eq!(hal.last_irq, Some((CpuId(2), 41)));
        assert_eq!(hal.last_completed_irq, Some(41));
        assert_eq!(hal.last_timer, Some((CpuId(2), 500)));
    }

    #[test]
    fn selected_isa_hal_tracks_last_switched_asid() {
        reset_all_active_address_spaces();
        let mut hal = SelectedIsaHal::default();
        assert_eq!(hal.active_asid_on(CpuId(0)), None, "nothing activated yet");
        hal.switch_address_space(CpuId(0), Asid(42));
        assert_eq!(hal.active_asid_on(CpuId(0)), Some(Asid(42)));
        reset_all_active_address_spaces();
    }

    /// Stage 199D: the activation record is authoritative, not a per-HAL cache. An activation
    /// recorded by the off-lock AArch64 dispatch drain — which holds no `KernelState` and so
    /// has no HAL instance to write into — is observed by an ordinary in-lock read exactly as
    /// an in-lock switch would be. One record, both paths.
    #[test]
    fn off_lock_activation_is_visible_through_the_hal_accessor() {
        reset_all_active_address_spaces();
        let hal = SelectedIsaHal::default();
        note_address_space_activated(CpuId(0), Asid(17));
        assert_eq!(hal.active_asid_on(CpuId(0)), Some(Asid(17)));
        // A second HAL instance agrees — there is no per-instance cache to go stale.
        assert_eq!(
            SelectedIsaHal::default().active_asid_on(CpuId(0)),
            Some(Asid(17))
        );
        reset_all_active_address_spaces();
        assert_eq!(hal.active_asid_on(CpuId(0)), None);
    }

    /// **The activation record is CPU-local.** `TTBR0_EL1` / `CR3` are per-core registers, so
    /// two CPUs may legitimately have different address spaces activated at the same instant.
    /// A single global cell would let the second activation overwrite the first and make a
    /// consumer on CPU 0 read CPU 1's ASID — the defect this table exists to prevent.
    #[test]
    fn two_cpus_hold_independent_active_address_spaces() {
        reset_all_active_address_spaces();
        let mut hal = SelectedIsaHal::default();
        hal.switch_address_space(CpuId(0), Asid(11));
        hal.switch_address_space(CpuId(1), Asid(22));
        assert_eq!(hal.active_asid_on(CpuId(0)), Some(Asid(11)));
        assert_eq!(hal.active_asid_on(CpuId(1)), Some(Asid(22)));

        // Re-activating on CPU 1 leaves CPU 0 completely untouched.
        hal.switch_address_space(CpuId(1), Asid(33));
        assert_eq!(hal.active_asid_on(CpuId(0)), Some(Asid(11)));
        assert_eq!(hal.active_asid_on(CpuId(1)), Some(Asid(33)));

        // Clearing one CPU does not clear the other.
        reset_active_address_space(CpuId(1));
        assert_eq!(hal.active_asid_on(CpuId(0)), Some(Asid(11)));
        assert_eq!(hal.active_asid_on(CpuId(1)), None);

        // Every other CPU is independently unset.
        for cpu in 2..crate::kernel::scheduler::MAX_CPUS {
            assert_eq!(hal.active_asid_on(CpuId(cpu as u8)), None);
        }
        reset_all_active_address_spaces();
    }

    /// An out-of-range CPU index aliases no slot: it records nothing and reads `None`.
    #[test]
    fn an_out_of_range_cpu_aliases_no_slot() {
        reset_all_active_address_spaces();
        let out = CpuId(crate::kernel::scheduler::MAX_CPUS as u8);
        note_address_space_activated(out, Asid(99));
        assert_eq!(active_address_space(out), None);
        for cpu in 0..crate::kernel::scheduler::MAX_CPUS {
            assert_eq!(
                active_address_space(CpuId(cpu as u8)),
                None,
                "an out-of-range activation must not land in any real slot"
            );
        }
    }
}
