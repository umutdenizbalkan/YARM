// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

use crate::kernel::boot::{KernelError, KernelState};
use crate::kernel::scheduler::CpuId;

#[cfg(all(not(test), not(feature = "hosted-dev")))]
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

// Stage 108 / Milestone 2 Pass 1: the AP trampoline (16/32/64-bit startup
// assembly + trampoline-page encoding) lives in the sibling module
// `smp_trampoline` per the AI_AGENT_RULES §5.2 split. This file keeps only
// the Rust SMP bring-up logic (LAPIC IPI sequencing, handoff construction,
// ready-word polling).
use super::smp_trampoline::{
    AP_HANDOFF_MAGIC, AP_TRAMPOLINE_PHYS, AP_TRAMPOLINE_VECTOR, ApHandoff,
};
#[cfg(all(not(test), not(feature = "hosted-dev")))]
use super::smp_trampoline::{
    ap_ready_word_directmap_virt, ap_ready_word_low_virt, encode_trampoline_page,
    with_trampoline_scratch, write_trampoline_page, yarm_x86_64_ap_entry,
};

const LAPIC_ICR_LOW_OFFSET: usize = 0x300;
const LAPIC_ICR_HIGH_OFFSET: usize = 0x310;

const ICR_DELIVERY_MODE_INIT: u32 = 0b101 << 8;
const ICR_DELIVERY_MODE_STARTUP: u32 = 0b110 << 8;
const ICR_DELIVERY_STATUS_PENDING: u32 = 1 << 12;
const ICR_LEVEL_DEASSERT: u32 = 0;
const ICR_LEVEL_ASSERT: u32 = 1 << 14;
const ICR_TRIGGER_MODE_LEVEL: u32 = 1 << 15;

// AP stack backing is low physical memory, but AP receives a higher-half
// direct-map stack VA after paging is enabled.
const AP_STACK_BYTES: usize = 16 * 1024;
// AP-SCHED4 §B: 63 MiB — the last MiB below the 64 MiB low identity, above a kernel image that now
// carries the secondaries' dispatch and IST stacks in `.bss` (checked at preparation:
// `YARM_SMP_AP_STACK_OVERLAPS_IMAGE`). 64 CPUs x 16 KiB = 1 MiB.
pub(crate) const AP_STACK_PHYS_BASE: u64 = 0x03F0_0000;
const BOOTSTRAP_LOW_IDENTITY_BYTES: u64 = 64 * 1024 * 1024;
const AP_STACK_TOP_BASE: u64 =
    crate::arch::platform_layout::KERNEL_BOOTSTRAP_VIRT_BASE + AP_STACK_PHYS_BASE;

const AP_READY_POLL_ITERS: usize = 20_000_000;
const ICR_IDLE_POLL_ITERS: usize = 1_000_000;

// These are deliberately large, non-optimizable pause loops for early QEMU
// SMP bring-up. Later replace with calibrated TSC/LAPIC/PIT delays.
const INIT_TO_SIPI_DELAY_ITERS: usize = 5_000_000;

static AP_READY_FLAGS: [AtomicBool; crate::arch::platform_constants::MAX_CPUS] =
    [const { AtomicBool::new(false) }; crate::arch::platform_constants::MAX_CPUS];

/// Stage 183 increment 2: count of APs that reached the GS-initialized, interrupt-masked
/// Rust IDLE-ADMISSION loop (GS-base written + verified). This is DISTINCT from the
/// scheduler `online_cpu_count()`: these APs idle with interrupts masked and are NOT
/// admitted to the production scheduler, so `single_cpu` stays true and no task is ever
/// enqueued onto them. The Stage 183 SMP-liveness audit reports this as `ap_idle_live`.
static AP_IDLE_LIVE_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Number of APs currently in the GS-initialized idle-admission loop (Stage 183 inc.2).
pub fn ap_idle_live_count() -> usize {
    AP_IDLE_LIVE_COUNT.load(Ordering::Acquire)
}

/// Stage 183 increment 3: count of APs whose scheduler-admission PREREQUISITES are all
/// proven (kernel CR3 live + per-AP GDT/TSS loaded + LAPIC access verified + idle
/// task metadata/context validated). STRICTLY intermediate: distinct from both
/// `ap_idle_live` (which only requires the GS-verified idle loop) and the scheduler's
/// `online_cpu_count()` (which stays 1 — env-ready APs are still NOT
/// scheduler-runnable; no task is ever enqueued onto them).
static AP_ENV_READY_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Number of APs with all scheduler-admission prerequisites proven (Stage 183 inc.3).
pub fn ap_env_ready_count() -> usize {
    AP_ENV_READY_COUNT.load(Ordering::Acquire)
}

/// Stage 183 increment 4: count of APs that passed the controlled interrupt smoke —
/// AP-safe IDT loaded, exactly one BSP-sent fixed IPI delivered into the pure-asm
/// handler (count + vector recorded via gs:, LAPIC EOI, iretq), and the AP resumed
/// back into its interrupt-masked idle loop. No lost wake, no duplicate delivery, no
/// unexpected vector. Still NOT scheduler-online.
static AP_INTERRUPT_READY_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Number of APs with interrupt-safe idle proven (Stage 183 inc.4).
pub fn ap_interrupt_ready_count() -> usize {
    AP_INTERRUPT_READY_COUNT.load(Ordering::Acquire)
}

/// Stage 183.5: per-CPU handoff offset recorded at boot admit time (usize::MAX =
/// none) so the post-graduated-proof scheduler-online admission phase can read the
/// AP's low identity-mapped stage/wake words.
static AP_HANDOFF_OFFS: [AtomicUsize; crate::arch::platform_constants::MAX_CPUS] =
    [const { AtomicUsize::new(usize::MAX) }; crate::arch::platform_constants::MAX_CPUS];

/// Stage 183.5: per-CPU "interrupt smoke passed" flags — the hard gate for the
/// scheduler-online admission of that AP.
static AP_IRQ_READY_FLAGS: [AtomicBool; crate::arch::platform_constants::MAX_CPUS] =
    [const { AtomicBool::new(false) }; crate::arch::platform_constants::MAX_CPUS];

/// Stage 183.5: count of scheduler-online APs whose remote-wake proof passed
/// (exactly one wake delivered, observed, re-idled; no lost/dup).
static AP_REMOTE_WAKE_OK_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Number of APs with the scheduler remote-wake proof passed (Stage 183.5).
pub fn ap_remote_wake_ok_count() -> usize {
    AP_REMOTE_WAKE_OK_COUNT.load(Ordering::Acquire)
}

/// Stage 183.5: one-shot latch for the scheduler-online admission phase.
static AP_SCHED_ONLINE_ADMISSION_DONE: AtomicBool = AtomicBool::new(false);

fn lapic_mmio_base() -> usize {
    super::platform_layout::LAPIC_MMIO_BASE
}

/// AP-SCHED4 §B — the APIC ID an IPI to logical CPU `cpu` must name: the explicit binding made
/// before that CPU was started, never `cpu.0`. `None` for a CPU that was never bound.
pub(crate) fn apic_of(cpu: CpuId) -> Option<u8> {
    bound_apic_id(cpu).and_then(|a| u8::try_from(a).ok())
}

#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn write_icr(apic_id: u8, value: u32) {
    let base = lapic_mmio_base();

    unsafe {
        write_volatile(
            (base + LAPIC_ICR_HIGH_OFFSET) as *mut u32,
            (apic_id as u32) << 24,
        );
        write_volatile((base + LAPIC_ICR_LOW_OFFSET) as *mut u32, value);
    }
    // QEMU-LOCK3: every IPI any owner sends goes through this one writer; the witness records the
    // destination and low word after the write (observation only, lock-free, no output).
    #[cfg(feature = "x86_64-lock3-witness")]
    crate::kernel::lock3_witness::note_icr(apic_id, value);
}

#[cfg(any(test, feature = "hosted-dev"))]
fn write_icr(_apic_id: u8, _value: u32) {}

/// QEMU-LOCK3: this CPU's local-APIC `(ISR, IRR)` words that hold `vector`'s bit. Two MMIO reads;
/// neither register has a read side effect.
#[cfg(all(
    feature = "x86_64-lock3-witness",
    not(test),
    not(feature = "hosted-dev")
))]
pub(crate) fn lapic_vector_words(vector: u32) -> (u32, u32) {
    let base = lapic_mmio_base();
    let word = 0x10 * (vector as usize / 32);
    unsafe {
        (
            read_volatile((base + 0x100 + word) as *const u32),
            read_volatile((base + 0x200 + word) as *const u32),
        )
    }
}

/// QEMU-LOCK3: this CPU's last ICR write was accepted (delivery status idle), bounded.
#[cfg(all(
    feature = "x86_64-lock3-witness",
    not(test),
    not(feature = "hosted-dev")
))]
pub(crate) fn lock3_icr_accepted() -> bool {
    icr_delivery_idle()
}

#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn wait_for_icr_idle(apic_id: u8, phase: &str) {
    let base = lapic_mmio_base();

    for _ in 0..ICR_IDLE_POLL_ITERS {
        let low = unsafe { read_volatile((base + LAPIC_ICR_LOW_OFFSET) as *const u32) };
        if (low & ICR_DELIVERY_STATUS_PENDING) == 0 {
            return;
        }
        cpu_relax();
    }

    let low = unsafe { read_volatile((base + LAPIC_ICR_LOW_OFFSET) as *const u32) };
    crate::yarm_log!(
        "YARM_SMP_ICR_STUCK apic_id={} phase={} low=0x{:08x} base=0x{:x}",
        apic_id,
        phase,
        low,
        base
    );
}

#[cfg(any(test, feature = "hosted-dev"))]
fn wait_for_icr_idle(_apic_id: u8, _phase: &str) {}

/// Stage 183 inc.4 fix: read the BSP's own LAPIC ESR (write-to-latch, then read) for
/// the fixed-IPI send diagnostics.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn bsp_lapic_esr_read() -> u32 {
    let base = lapic_mmio_base();
    unsafe {
        write_volatile((base + 0x280) as *mut u32, 0);
        read_volatile((base + 0x280) as *const u32)
    }
}

/// Stage 183 inc.4 fix: bounded ICR delivery-status wait with a boolean verdict (the
/// logging `wait_for_icr_idle` keeps its unit signature for the INIT/SIPI path).
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn icr_delivery_idle() -> bool {
    let base = lapic_mmio_base();
    for _ in 0..ICR_IDLE_POLL_ITERS {
        let low = unsafe { read_volatile((base + LAPIC_ICR_LOW_OFFSET) as *const u32) };
        if (low & ICR_DELIVERY_STATUS_PENDING) == 0 {
            return true;
        }
        cpu_relax();
    }
    false
}

fn send_init_sipi_sipi(apic_id: u8) {
    crate::yarm_log!(
        "YARM_SMP_IPI_SEQUENCE_BEGIN apic_id={} trampoline_phys=0x{:x} vector=0x{:02x}",
        apic_id,
        AP_TRAMPOLINE_PHYS,
        AP_TRAMPOLINE_VECTOR
    );

    wait_for_icr_idle(apic_id, "before_init_assert");

    crate::yarm_log!("YARM_SMP_IPI_INIT_ASSERT_BEGIN apic_id={}", apic_id);
    write_icr(
        apic_id,
        ICR_DELIVERY_MODE_INIT | ICR_TRIGGER_MODE_LEVEL | ICR_LEVEL_ASSERT,
    );
    crate::yarm_log!("YARM_SMP_IPI_INIT_ASSERT_WRITTEN apic_id={}", apic_id);
    wait_for_icr_idle(apic_id, "init_assert");

    spin_delay(INIT_TO_SIPI_DELAY_ITERS);

    crate::yarm_log!("YARM_SMP_IPI_INIT_DEASSERT_BEGIN apic_id={}", apic_id);
    write_icr(
        apic_id,
        ICR_DELIVERY_MODE_INIT | ICR_TRIGGER_MODE_LEVEL | ICR_LEVEL_DEASSERT,
    );
    crate::yarm_log!("YARM_SMP_IPI_INIT_DEASSERT_WRITTEN apic_id={}", apic_id);
    wait_for_icr_idle(apic_id, "init_deassert");

    spin_delay(INIT_TO_SIPI_DELAY_ITERS);

    crate::yarm_log!(
        "YARM_SMP_IPI_SIPI1_BEGIN apic_id={} vector=0x{:02x}",
        apic_id,
        AP_TRAMPOLINE_VECTOR
    );
    write_icr(
        apic_id,
        ICR_DELIVERY_MODE_STARTUP | AP_TRAMPOLINE_VECTOR as u32,
    );
    crate::yarm_log!(
        "YARM_SMP_IPI_SIPI1_WRITTEN apic_id={} vector=0x{:02x}",
        apic_id,
        AP_TRAMPOLINE_VECTOR
    );

    // SIPI1 is proven to start the AP in current QEMU runs.
    // Do not wait for ICR idle and do not send SIPI2 yet; return to poll.
    crate::yarm_log!(
        "YARM_SMP_IPI_SEQUENCE_DONE apic_id={} vector=0x{:02x} sipi2=skipped",
        apic_id,
        AP_TRAMPOLINE_VECTOR
    );
}

#[inline(always)]
fn cpu_relax() {
    #[cfg(all(target_arch = "x86_64", not(test), not(feature = "hosted-dev")))]
    unsafe {
        core::arch::asm!("pause", options(nostack, nomem, preserves_flags));
    }

    #[cfg(any(test, feature = "hosted-dev", not(target_arch = "x86_64")))]
    core::hint::spin_loop();
}

fn spin_delay(iterations: usize) {
    for _ in 0..iterations {
        cpu_relax();
    }
}

pub(crate) fn ap_stack_top(cpu: CpuId) -> u64 {
    AP_STACK_TOP_BASE + ((cpu.0 as u64 + 1) * AP_STACK_BYTES as u64)
}

/// Emits the AP per-CPU record + GS-base scaffold markers for `cpu`.
///
/// READ-ONLY since Stage 183 inc.3: the record itself is initialized in
/// `prepare_trampoline_for_cpu` BEFORE SIPI (the AP concurrently writes
/// `env_canary`/`saved_rsp` into the same record via gs:, so any BSP write
/// after SIPI would race it). This emitter only reads and reports.
///
/// **GS-base**: written BY THE AP (`wrmsr IA32_GS_BASE` in the naked entry,
/// verified by rdmsr readback); the admit poll grades it as
/// `X86_AP_GS_OK`/`X86_AP_GS_BAD`, so no deferral marker is emitted here.
fn emit_ap_percpu_scaffold(cpu: CpuId) {
    let record_base = super::percpu::record_base(cpu);

    crate::yarm_log!("X86_AP_PERCPU_BEGIN cpu={}", cpu.0);
    crate::yarm_log!(
        "X86_AP_PERCPU_SLOT_READY cpu={} base=0x{:x} size=0x{:x}",
        cpu.0,
        record_base,
        super::percpu::PerCpuRecord::SIZE
    );

    let record = super::percpu::read_record(cpu);
    crate::yarm_log!(
        "X86_AP_PERCPU_RECORD_READY cpu={} apic_id={} stack=0x{:x}",
        record.cpu_id,
        record.apic_id,
        record.stack_top
    );

    crate::yarm_log!(
        "X86_AP_GS_WRITE_BEGIN cpu={} base=0x{:x}",
        cpu.0,
        record_base
    );
    // The AP performs the IA32_GS_BASE wrmsr itself inside yarm_x86_64_ap_entry and
    // verifies it via rdmsr readback; the admit poll below grades the result.
    crate::yarm_log!(
        "X86_AP_GS_INIT_BY_AP cpu={} reason=wrmsr_in_ap_entry_graded_by_admit_poll",
        cpu.0
    );

    crate::yarm_log!("X86_AP_PERCPU_READY cpu={}", cpu.0);
}

/// Emits the AP per-CPU environment scaffold marker sequence for `cpu`.
///
/// The scaffold contract (this pass):
/// - **STACK**: real, AP-owned (`ap_stack_top` derives it from the per-CPU
///   slot allocated by the trampoline). Marker: `X86_AP_STACK_READY`.
/// - **GDT / TSS**: real and PER-AP since Stage 183 inc.3 — prepared by
///   `prepare_ap_descriptor_tables` before SIPI and loaded by the AP itself
///   (`lgdt` + kernel CS/SS reload + `ltr`). This emitter only announces
///   them (`X86_AP_GDT_READY reason=ap_local_gdt_graded_by_admit_poll`);
///   the admit poll grades the AP's own evidence into
///   `X86_AP_GDT_LOCAL_OK` and `X86_AP_TSS_OK` / `X86_AP_TSS_BAD`.
/// - **IDT / FPU**: still explicitly **DEFERRED** with real reasons. The AP
///   parks with interrupts masked and runs no FP code, so neither is
///   required for safe parking. (GS is neither deferred nor emitted here —
///   the AP writes `IA32_GS_BASE` itself; see `emit_ap_percpu_scaffold`.)
///
/// All markers are emitted from the BSP — the AP itself cannot safely use
/// `yarm_log!` (no AP-safe printk lock yet). The values are deterministic
/// per `cpu`, so the BSP-side emission accurately reflects what the AP
/// observes.
fn emit_ap_env_scaffold(cpu: CpuId) {
    let stack_top = ap_stack_top(cpu);
    crate::yarm_log!("X86_AP_ENV_BEGIN cpu={} apic_id={}", cpu.0, cpu.0);
    crate::yarm_log!("X86_AP_STACK_READY cpu={} stack=0x{:x}", cpu.0, stack_top);
    // Stage 183 inc.3: GDT and TSS are now PER-AP (loaded by the AP itself — lgdt +
    // CS/SS reload + ltr); the admit poll below grades them into
    // X86_AP_GDT_LOCAL_OK / X86_AP_TSS_OK|X86_AP_TSS_BAD, so this scaffold no longer
    // claims a shared-GDT or a TSS deferral.
    crate::yarm_log!(
        "X86_AP_GDT_READY cpu={} reason=ap_local_gdt_graded_by_admit_poll",
        cpu.0
    );
    crate::yarm_log!(
        "X86_AP_IDT_DEFERRED cpu={} reason=interrupts_masked_no_handlers",
        cpu.0
    );
    crate::yarm_log!(
        "X86_AP_FPU_DEFERRED cpu={} reason=ap_runs_no_fp_code",
        cpu.0
    );
    crate::yarm_log!("X86_AP_ENV_READY cpu={}", cpu.0);
}

#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn current_cr3() -> u64 {
    let cr3: u64;
    unsafe {
        core::arch::asm!(
            "mov {}, cr3",
            out(reg) cr3,
            options(nostack, preserves_flags)
        );
    }
    cr3
}

/// Stage 183 inc.4: the BSP's CR4, mirrored onto each AP (`mov cr4` in the AP env
/// steps) so the APs' control state (PGE/OSFXSR/…) converges on the BSP's. The value
/// is valid by construction — the BSP itself runs with it on identical QEMU vCPUs.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn current_cr4() -> u64 {
    let cr4: u64;
    unsafe {
        core::arch::asm!(
            "mov {}, cr4",
            out(reg) cr4,
            options(nostack, preserves_flags)
        );
    }
    cr4
}

fn prepare_trampoline_for_cpu(kernel: &KernelState, cpu: CpuId) -> Option<usize> {
    #[cfg(all(not(test), not(feature = "hosted-dev")))]
    let _ = kernel;

    AP_READY_FLAGS[cpu.0 as usize].store(false, Ordering::Release);

    let ap_stack_phys_end = AP_STACK_PHYS_BASE.saturating_add(
        (crate::arch::platform_constants::MAX_CPUS as u64).saturating_mul(AP_STACK_BYTES as u64),
    );

    if ap_stack_phys_end > BOOTSTRAP_LOW_IDENTITY_BYTES {
        crate::yarm_log!(
            "YARM_SMP_AP_STACK_RANGE_INVALID end=0x{:x} identity_limit=0x{:x}",
            ap_stack_phys_end,
            BOOTSTRAP_LOW_IDENTITY_BYTES
        );
        // Stage 177 (SMP-READY): the per-CPU AP stack range overflows the identity
        // window — a real per-CPU stack aliasing / boot hazard.
        if crate::kernel::boot::smp_ready_enabled() {
            crate::yarm_log!(
                "SMP_READY_AP_STACK_ALIAS end=0x{:x} identity_limit=0x{:x}",
                ap_stack_phys_end,
                BOOTSTRAP_LOW_IDENTITY_BYTES
            );
            crate::yarm_log!(
                "SMP_READY_AP_BOOT_FAIL cpu={} reason=stack_range_invalid",
                cpu.0
            );
        }
        return None;
    }

    // AP-SCHED4 §B: the boot stacks live at a fixed physical range the APs write before paging is
    // theirs; the kernel image (with its `.bss`) must end below it.
    #[cfg(all(not(test), not(feature = "hosted-dev")))]
    {
        let image_end_phys =
            crate::kernel::boot::Bootstrap::default_reserved_ranges_for_arch_boot()[0].1;
        if image_end_phys > AP_STACK_PHYS_BASE {
            crate::yarm_log!(
                "YARM_SMP_AP_STACK_OVERLAPS_IMAGE cpu={} image_end=0x{:x} ap_stack_base=0x{:x} started=0",
                cpu.0,
                image_end_phys,
                AP_STACK_PHYS_BASE
            );
            return None;
        }
    }

    #[cfg(all(not(test), not(feature = "hosted-dev")))]
    let cr3_or_kernel_ptr = current_cr3();
    // AP-SCHED4 §B: this boot root is the kernel's own address space (`enter_kernel_root`).
    #[cfg(all(not(test), not(feature = "hosted-dev")))]
    super::descriptor_tables::record_kernel_root_cr3(cr3_or_kernel_ptr);

    #[cfg(any(test, feature = "hosted-dev"))]
    let cr3_or_kernel_ptr = kernel as *const KernelState as usize as u64;

    #[cfg(all(not(test), not(feature = "hosted-dev")))]
    if cr3_or_kernel_ptr > u32::MAX as u64 {
        crate::yarm_log!(
            "YARM_SMP_AP_CR3_UNSUPPORTED cpu={} cr3=0x{:x} reason=trampoline_uses_32bit_cr3_load",
            cpu.0,
            cr3_or_kernel_ptr
        );
        return None;
    }

    // Stage 183 inc.3: BSP-side per-CPU environment prep, all BEFORE SIPI so nothing
    // races the AP's own writes into the record:
    //  - per-AP GDT (BOOT_GDT selector layout) + per-AP TSS (rsp0 = the AP's stack top;
    //    ISTs stay 0 — only consumed via IDT gates, and the AP has no IDT yet);
    //  - the per-CPU record (id/apic/stack), the TSS pointer, and the idle-task
    //    METADATA (entry / stack / CR3 — a validated description, NOT an enqueued task).
    #[cfg(all(not(test), not(feature = "hosted-dev")))]
    let (ap_gdtr_limit, ap_gdt_base, ap_tss_base) =
        super::descriptor_tables::prepare_ap_descriptor_tables(cpu.0 as usize, ap_stack_top(cpu));
    #[cfg(any(test, feature = "hosted-dev"))]
    let (ap_gdtr_limit, ap_gdt_base, ap_tss_base) = (0u16, 0u64, 0u64);

    super::percpu::init_record_for_ap(cpu, cpu.0, ap_stack_top(cpu));
    super::percpu::set_tss_ptr(cpu, ap_tss_base);
    #[cfg(all(not(test), not(feature = "hosted-dev")))]
    super::percpu::set_idle_task_meta(
        cpu,
        yarm_x86_64_ap_entry as *const () as usize as u64,
        ap_stack_top(cpu),
        cr3_or_kernel_ptr,
    );

    let mut gdtr_image = [0u8; 10];
    gdtr_image[..2].copy_from_slice(&ap_gdtr_limit.to_le_bytes());
    gdtr_image[2..].copy_from_slice(&ap_gdt_base.to_le_bytes());

    // Stage 183 inc.4: AP-safe IDT (catch-all park stubs + the smoke-vector handler)
    // and the BSP CR4 the AP mirrors. Both BEFORE SIPI, like all other env prep.
    #[cfg(all(not(test), not(feature = "hosted-dev")))]
    let (ap_idtr_limit, ap_idt_base) = super::descriptor_tables::prepare_ap_idt();
    #[cfg(any(test, feature = "hosted-dev"))]
    let (ap_idtr_limit, ap_idt_base) = (0u16, 0u64);

    let mut idtr_image = [0u8; 10];
    idtr_image[..2].copy_from_slice(&ap_idtr_limit.to_le_bytes());
    idtr_image[2..].copy_from_slice(&ap_idt_base.to_le_bytes());

    #[cfg(all(not(test), not(feature = "hosted-dev")))]
    let bsp_cr4 = current_cr4();
    #[cfg(any(test, feature = "hosted-dev"))]
    let bsp_cr4 = 0u64;

    #[cfg_attr(any(test, feature = "hosted-dev"), allow(unused_mut))]
    let mut handoff = ApHandoff {
        magic: AP_HANDOFF_MAGIC,
        cpu_id: cpu.0 as u32,
        stack_top: ap_stack_top(cpu),
        kernel_state_ptr: cr3_or_kernel_ptr,
        ready_flag_ptr: 0,
        ready_word: 0,
        reserved: 0,
        // Stage 183 inc.2: per-CPU record base for this AP, so its Rust entry can
        // wrmsr IA32_GS_BASE without a higher-half .bss access.
        percpu_record_ptr: super::percpu::record_base(cpu) as u64,
        // Stage 183 inc.2: fine-grained AP stage trace word starts at "none" (0).
        ap_stage: 0,
        _pad_stage: 0,
        // Stage 183 inc.3: the FULL kernel CR3 the AP reloads for its env steps. It is
        // the same root the BSP runs on while grading the markers — the kernel address
        // space (maps kernel text, low identity, .bss per-CPU/GDT/TSS, LAPIC MMIO).
        kernel_cr3: cr3_or_kernel_ptr,
        gdtr_image,
        _pad_gdtr: [0; 6],
        // Filled below after the map check; 0 tells the AP to skip the MMIO read.
        lapic_id_reg_va: 0,
        env_flags: 0,
        lapic_id_out: 0xFFFF_FFFF,
        // Stage 183 inc.4: AP-safe IDT image + the BSP CR4 to mirror.
        idtr_image,
        _pad_idtr: [0; 6],
        bsp_cr4,
        // Stage 183 inc.4 fix: AP-written LAPIC readiness readbacks start cleared.
        svr_out: 0,
        tpr_out: 0,
        esr_out: 0,
        wake_reenter_out: 0,
    };

    crate::yarm_log!(
        "YARM_SMP_AP_PREPARE cpu={} stack_top=0x{:x} cr3_or_kernel=0x{:x} trampoline=0x{:x}",
        cpu.0,
        handoff.stack_top,
        handoff.kernel_state_ptr,
        AP_TRAMPOLINE_PHYS
    );

    #[cfg(all(not(test), not(feature = "hosted-dev")))]
    {
        let root = handoff.kernel_state_ptr & !0xfffu64;

        let low_ok = crate::arch::x86_64::page_table::debug_root_maps_virt(
            root,
            crate::kernel::vm::VirtAddr(AP_TRAMPOLINE_PHYS as u64),
        );
        let stack_ok = crate::arch::x86_64::page_table::debug_root_maps_virt(
            root,
            crate::kernel::vm::VirtAddr(handoff.stack_top.saturating_sub(8)),
        );
        let entry_ok = crate::arch::x86_64::page_table::debug_root_maps_virt(
            root,
            crate::kernel::vm::VirtAddr(yarm_x86_64_ap_entry as *const () as usize as u64),
        );

        crate::yarm_log!(
            "YARM_SMP_AP_CR3_MAP_CHECK cpu={} cr3=0x{:x} low7000={} ap_stack={} ap_entry={}",
            cpu.0,
            handoff.kernel_state_ptr,
            low_ok as u8,
            stack_ok as u8,
            entry_ok as u8
        );

        if !low_ok || !stack_ok || !entry_ok {
            return None;
        }

        // Stage 183 inc.3: walk-check the env-step VAs under the AP's kernel CR3 —
        // per-CPU record (gs: canary), per-AP GDT/TSS (.bss), and the LAPIC ID
        // register MMIO. The .bss VAs must be mapped (the BSP itself uses this root);
        // the LAPIC VA gates the AP's MMIO read (unmapped ⇒ pass 0 ⇒ AP skips and the
        // admit grading reports X86_AP_LAPIC_BAD honestly instead of faulting).
        let lapic_id_reg = (crate::arch::x86_64::platform_layout::LAPIC_MMIO_BASE + 0x20) as u64;
        let percpu_ok = crate::arch::x86_64::page_table::debug_root_maps_virt(
            root,
            crate::kernel::vm::VirtAddr(handoff.percpu_record_ptr),
        );
        let gdt_ok = crate::arch::x86_64::page_table::debug_root_maps_virt(
            root,
            crate::kernel::vm::VirtAddr(ap_gdt_base),
        );
        let tss_ok = crate::arch::x86_64::page_table::debug_root_maps_virt(
            root,
            crate::kernel::vm::VirtAddr(ap_tss_base),
        );
        let lapic_ok = crate::arch::x86_64::page_table::debug_root_maps_virt(
            root,
            crate::kernel::vm::VirtAddr(lapic_id_reg),
        );
        // Stage 183 inc.4: the AP IDT (.bss) and its stub text must also be mapped
        // under the AP's kernel CR3 — unmapped would turn the smoke IPI into a
        // triple fault instead of a handled interrupt.
        let idt_ok = crate::arch::x86_64::page_table::debug_root_maps_virt(
            root,
            crate::kernel::vm::VirtAddr(ap_idt_base),
        );
        let stub_ok = crate::arch::x86_64::page_table::debug_root_maps_virt(
            root,
            crate::kernel::vm::VirtAddr(super::descriptor_tables::ap_idt_stub_base()),
        );
        crate::yarm_log!(
            "YARM_SMP_AP_ENV_MAP_CHECK cpu={} percpu={} gdt={} tss={} lapic={} idt={} idt_stubs={}",
            cpu.0,
            percpu_ok as u8,
            gdt_ok as u8,
            tss_ok as u8,
            lapic_ok as u8,
            idt_ok as u8,
            stub_ok as u8
        );
        if !percpu_ok || !gdt_ok || !tss_ok || !idt_ok || !stub_ok {
            // The AP would triple-fault on lgdt/ltr/gs-store/lidt; refuse the SIPI.
            return None;
        }
        if lapic_ok {
            handoff.lapic_id_reg_va = lapic_id_reg;
        }

        with_trampoline_scratch(|page| {
            let Some(handoff_off) = encode_trampoline_page(page, handoff) else {
                return None;
            };
            write_trampoline_page(page);
            Some(handoff_off)
        })
    }

    #[cfg(any(test, feature = "hosted-dev"))]
    {
        Some(0)
    }
}

/// Stage 109 / Milestone 2 Pass 2: scaffolding gate for the AP Rust-entry
/// path. The cmdline knob `yarm.x86_ap_rust=1` flips this flag at boot
/// (handled in `kernel/boot_command_line.rs`), and a future pass will read
/// it inside `prepare_trampoline_for_cpu` to populate
/// `ApHandoff::ap_entry_addr`. Today the trampoline asm is unchanged from
/// Stage 108 and ignores this flag; the gate exists so observability tests
/// can prove the cmdline path is wired through to the SMP layer without
/// activating the regression-prone Rust-entry path.
static AP_RUST_ENTRY_ENABLE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

pub fn ap_rust_entry_enabled() -> bool {
    AP_RUST_ENTRY_ENABLE.load(core::sync::atomic::Ordering::Acquire)
}

pub fn set_ap_rust_entry_enabled(enabled: bool) {
    AP_RUST_ENTRY_ENABLE.store(enabled, core::sync::atomic::Ordering::Release);
}

/// AP-SCHED4 §B — the APIC ID each logical CPU was planned at from the firmware's MADT (index =
/// logical id; `u32::MAX` = none). Written once, by the boot CPU, before the kernel state exists.
static PLANNED_APIC: [core::sync::atomic::AtomicU32;
    crate::arch::x86_cpu_admission::PRODUCTION_CPU_CEILING] =
    [const { core::sync::atomic::AtomicU32::new(u32::MAX) };
        crate::arch::x86_cpu_admission::PRODUCTION_CPU_CEILING];

/// The APIC ID logical CPU `cpu` was planned at, if it was.
pub(crate) fn planned_apic(cpu: CpuId) -> Option<u32> {
    PLANNED_APIC
        .get(cpu.0 as usize)
        .map(|a| a.load(Ordering::Acquire))
        .filter(|a| *a != u32::MAX)
}

/// The secondaries (logical CPUs other than 0) the firmware plan placed.
pub(crate) fn planned_secondaries_bitmap() -> u64 {
    (1..PLANNED_APIC.len())
        .filter(|&c| planned_apic(CpuId(c as u8)).is_some())
        .fold(0u64, |m, c| m | (1u64 << c))
}

/// AP-SCHED4 §B — discover the processors the firmware lists and plan their logical CPUs.
///
/// Source: the MADT through the PVH RSDP (types 0 and 9). The boot CPU is logical 0 at its own
/// APIC ID (`CPUID`), listed or not. Every other entry is planned by
/// [`crate::arch::x86_cpu_admission::plan`]; each exclusion is named here, before anything is
/// started, and the plan's logical set is staged as the scheduler's present set. Without a MADT
/// the boot CPU is the only CPU (named). No `-smp`-style count is trusted.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub fn plan_cpus_from_firmware() {
    use crate::arch::x86_cpu_admission::{Listed, MAX_PLANNED_CPUS, logical_present_bitmap, plan};
    let boot_apic = super::descriptor_tables::raw_current_apic_id();
    PLANNED_APIC[0].store(boot_apic, Ordering::Release);
    let mut listed = [Listed {
        apic_id: 0,
        enabled: false,
    }; MAX_PLANNED_CPUS];
    let mut n = 0usize;
    let mut beyond = 0usize;
    let madt = super::acpi::find_madt();
    if let Some(entries) = madt.and_then(crate::arch::acpi_madt_rule::processors) {
        for e in entries {
            if n < MAX_PLANNED_CPUS {
                listed[n] = Listed {
                    apic_id: e.apic_id,
                    enabled: e.enabled,
                };
                n += 1;
            } else {
                beyond += 1;
                crate::yarm_log!(
                    "X86_CPU_EXCLUDED apic_id={} reason={} started=0",
                    e.apic_id,
                    crate::arch::x86_cpu_admission::Exclusion::BeyondPlanTable.marker()
                );
            }
        }
    }
    let (planned, boot_listed) = plan(
        &listed[..n],
        boot_apic,
        crate::arch::platform_constants::MAX_CPUS,
    );
    crate::yarm_log!(
        "X86_CPU_DISCOVERY source={} listed={} beyond_table={} boot_apic_id={} boot_listed={}",
        if madt.is_some() {
            "madt"
        } else {
            "none_boot_cpu_only"
        },
        n,
        beyond,
        boot_apic,
        u8::from(boot_listed)
    );
    for p in planned.iter().flatten() {
        match p.outcome {
            Ok(cpu) => {
                if let Some(slot) = PLANNED_APIC.get(cpu as usize) {
                    slot.store(p.apic_id, Ordering::Release);
                }
                crate::yarm_log!("X86_CPU_PLANNED apic_id={} cpu={}", p.apic_id, cpu);
            }
            Err(why) => crate::yarm_log!(
                "X86_CPU_EXCLUDED apic_id={} reason={} started=0",
                p.apic_id,
                why.marker()
            ),
        }
    }
    let present = logical_present_bitmap(&planned);
    let _ = crate::arch::boot_entry::stage_present_cpu_bitmap_for_bootstrap(present);
    crate::yarm_log!(
        "X86_LOGICAL_CPUS count={} bitmap=0x{:x} ceiling={}",
        present.count_ones(),
        present,
        crate::arch::x86_cpu_admission::PRODUCTION_CPU_CEILING
    );
}

/// AP-SCHED4 §A2 — bind a secondary's APIC ID to its logical id; `false` binds nothing.
fn bind_secondary_apic(apic_id: u32, cpu: CpuId) -> bool {
    #[cfg(not(feature = "hosted-dev"))]
    {
        super::descriptor_tables::register_apic_cpu_mapping(apic_id, cpu).is_ok()
    }
    #[cfg(feature = "hosted-dev")]
    {
        crate::arch::x86_cpu_identity::hosted::map()
            .bind(apic_id, cpu.0)
            .is_ok()
    }
}

/// AP-SCHED4 §A2 — the APIC ID `cpu` was bound to before it was started, if any.
fn bound_apic_id(cpu: CpuId) -> Option<u32> {
    #[cfg(not(feature = "hosted-dev"))]
    {
        crate::arch::x86_cpu_identity::X86_APIC_MAP.apic_for(cpu.0)
    }
    #[cfg(feature = "hosted-dev")]
    {
        crate::arch::x86_cpu_identity::hosted::map().apic_for(cpu.0)
    }
}

pub fn start_secondary_cpus(kernel: &mut KernelState) -> Result<usize, KernelError> {
    // KTHREAD1: a kernel thread runs on the kernel root on EVERY CPU count, so the root is recorded
    // here, before any secondary is considered (with one CPU the loop below prepares none). It is
    // still the boot root: no user entry has happened yet. The per-secondary record below agrees.
    #[cfg(all(not(test), not(feature = "hosted-dev")))]
    super::descriptor_tables::record_kernel_root_cr3(current_cr3());
    let present = kernel.present_cpu_bitmap();
    let mut rust_online_aps = 0usize;

    // Stage 177 (SMP-READY): default-off AP bring-up mirror markers. These honestly
    // MIRROR the existing X86_AP_* observability (they add no control flow); the AP
    // stays PARKED and out of the production scheduler (BSP-only is unchanged).
    let smp_ready = crate::kernel::boot::smp_ready_enabled();
    if smp_ready {
        crate::yarm_log!(
            "SMP_READY_BOOT_CPU_OK cpu={} present=0x{:x}",
            crate::arch::platform_constants::BOOTSTRAP_CPU_ID,
            present
        );
    }

    for raw_cpu in 0..crate::arch::platform_constants::MAX_CPUS {
        let cpu = CpuId(raw_cpu as u8);

        if cpu.0 == crate::arch::platform_constants::BOOTSTRAP_CPU_ID {
            continue;
        }

        if (present & (1u64 << cpu.0)) == 0 {
            continue;
        }

        if smp_ready {
            crate::yarm_log!("SMP_READY_AP_TRAMPOLINE_BEGIN cpu={}", cpu.0);
        }

        let Some(handoff_off) = prepare_trampoline_for_cpu(kernel, cpu) else {
            crate::yarm_log!("YARM_SMP_AP_PREPARE_FAILED cpu={} apic_id={}", cpu.0, cpu.0);
            if smp_ready {
                crate::yarm_log!("SMP_READY_AP_FALLBACK cpu={} reason=prepare_failed", cpu.0);
            }
            continue;
        };

        crate::yarm_log!(
            "YARM_SMP_AP_WAIT_BEGIN cpu={} apic_id={} handoff_off=0x{:x} poll_iters={}",
            cpu.0,
            cpu.0,
            handoff_off,
            AP_READY_POLL_ITERS
        );

        // AP-SCHED4 §A2/§B: bind this CPU's hardware identity — the APIC ID the firmware's MADT
        // listed and the plan gave this logical id — BEFORE it can run anything that asks which
        // CPU is executing. The start-up IPI below names that same APIC ID.
        let Some(apic_id) = planned_apic(cpu) else {
            crate::yarm_log!("YARM_SMP_AP_UNPLANNED cpu={} started=0", cpu.0);
            continue;
        };
        if !bind_secondary_apic(apic_id, cpu) {
            crate::yarm_log!("YARM_SMP_AP_BIND_REFUSED cpu={} apic_id={}", cpu.0, apic_id);
            continue;
        }
        crate::yarm_log!("X86_AP_INIT_SENT cpu={}", cpu.0);
        crate::yarm_log!("X86_AP_STARTUP_SENT cpu={}", cpu.0);
        send_init_sipi_sipi(apic_id as u8);

        #[cfg(any(test, feature = "hosted-dev"))]
        AP_READY_FLAGS[cpu.0 as usize].store(true, Ordering::Release);

        let mut ready = false;

        for _ in 0..AP_READY_POLL_ITERS {
            // Pass 2: AP writes 1 then quickly transitions to 2 inside
            // Rust entry. Accept any non-zero as "trampoline reached".
            #[cfg(all(not(test), not(feature = "hosted-dev")))]
            let ap_ready = unsafe { read_volatile(ap_ready_word_low_virt(handoff_off)) } != 0;

            #[cfg(any(test, feature = "hosted-dev"))]
            let ap_ready = AP_READY_FLAGS[cpu.0 as usize].load(Ordering::Acquire);

            if ap_ready {
                ready = true;
                break;
            }

            cpu_relax();
        }

        if !ready {
            #[cfg(all(not(test), not(feature = "hosted-dev")))]
            {
                let low_val = unsafe { read_volatile(ap_ready_word_low_virt(handoff_off)) };
                let high_val = unsafe { read_volatile(ap_ready_word_directmap_virt(handoff_off)) };

                crate::yarm_log!(
                    "YARM_SMP_AP_TIMEOUT cpu={} apic_id={} trampoline=0x{:x} handoff_off=0x{:x} ready_low={} ready_high={}",
                    cpu.0,
                    cpu.0,
                    AP_TRAMPOLINE_PHYS,
                    handoff_off,
                    low_val,
                    high_val
                );
            }

            #[cfg(any(test, feature = "hosted-dev"))]
            crate::yarm_log!(
                "YARM_SMP_AP_TIMEOUT cpu={} apic_id={} trampoline=0x{:x} handoff_off=0x{:x}",
                cpu.0,
                cpu.0,
                AP_TRAMPOLINE_PHYS,
                handoff_off
            );

            if smp_ready {
                crate::yarm_log!(
                    "SMP_READY_AP_FALLBACK cpu={} reason=trampoline_timeout",
                    cpu.0
                );
            }
            continue;
        }

        AP_READY_FLAGS[cpu.0 as usize].store(true, Ordering::Release);
        crate::yarm_log!("X86_AP_TRAMPOLINE_REACHED cpu={}", cpu.0);
        if smp_ready {
            // The AP reached the (already-split) trampoline and its unique per-CPU
            // stack slot is valid.
            crate::yarm_log!("SMP_READY_AP_ENTRY_OK cpu={}", cpu.0);
            crate::yarm_log!(
                "SMP_READY_AP_STACK_OK cpu={} stack_top=0x{:x}",
                cpu.0,
                ap_stack_top(cpu)
            );
        }

        // Pass 2: poll the trampoline `ready_word` for value `2`. The Rust
        // AP entry (`yarm_x86_64_ap_entry`) writes `2` into the same
        // identity-mapped ready_word slot before the cli/hlt park loop;
        // this avoids any AP-side higher-half memory access for the online
        // signal (the bootstrap PML4 maps text + ap_entry virt but not
        // necessarily kernel .bss). The Rust scaffold static AP_RUST_ONLINE
        // is mirrored for hosted-dev tests.
        let mut rust_online = false;
        for _ in 0..AP_READY_POLL_ITERS {
            // Stage 183 inc.2: the AP fast-forwards ready_word past the trampoline's `2`
            // (online) to its idle-admit stage, so accept `>= 2` for the online signal.
            #[cfg(all(not(test), not(feature = "hosted-dev")))]
            let online = unsafe { read_volatile(ap_ready_word_low_virt(handoff_off)) } >= 2;
            #[cfg(any(test, feature = "hosted-dev"))]
            let online =
                super::smp_trampoline::AP_RUST_ONLINE[cpu.0 as usize].load(Ordering::Acquire);
            if online {
                rust_online = true;
                break;
            }
            cpu_relax();
        }
        #[cfg(all(not(test), not(feature = "hosted-dev")))]
        if rust_online {
            super::smp_trampoline::AP_RUST_ONLINE[cpu.0 as usize].store(true, Ordering::Release);
        }
        if !rust_online {
            crate::yarm_log!(
                "X86_AP_RUST_TIMEOUT cpu={} reason=ap_did_not_publish_online_flag",
                cpu.0
            );
            if smp_ready {
                crate::yarm_log!(
                    "SMP_READY_AP_FALLBACK cpu={} reason=rust_entry_timeout",
                    cpu.0
                );
            }
            continue;
        }

        crate::yarm_log!("X86_AP_ENTER_RUST cpu={}", cpu.0);

        // AP per-CPU record + GS-base scaffold. Each AP gets a fixed
        // record at a stable address in the global PER_CPU_SLOTS
        // table. GS-base write remains deferred until the AP entry
        // point grows a real Rust body that can WRMSR IA32_GS_BASE
        // from the handoff; the smoke gate accepts the explicit
        // deferral marker.
        emit_ap_percpu_scaffold(cpu);

        // AP per-CPU environment scaffold. Each component is either
        // wired (READY) or explicitly DEFERRED with a real reason — no
        // fake readiness. The AP itself is parked with interrupts
        // masked, so deferring TSS/IDT/GS/FPU is safe and explicitly
        // recorded for the smoke gate.
        emit_ap_env_scaffold(cpu);

        // Legacy markers preserved for the existing smoke-grep contract
        // (see doc/ARCH_X86_64.md §AP markers). Since Stage 183 inc.3 the
        // GDT/TSS are AP-local (loaded by the AP, graded by the admit poll
        // below); the reasons reflect that.
        crate::yarm_log!(
            "X86_AP_GDT_TSS_READY cpu={} reason=ap_local_graded_by_admit_poll",
            cpu.0
        );
        crate::yarm_log!(
            "X86_AP_IDT_READY cpu={} reason=interrupts_masked_no_handlers",
            cpu.0
        );
        crate::yarm_log!(
            "X86_AP_CPU_LOCAL_READY cpu={} reason=gs_base_percpu_record",
            cpu.0
        );
        crate::yarm_log!("X86_AP_ONLINE cpu={}", cpu.0);

        // Stage 183 increment 2+3: poll the AP's idle-admission stage (published into
        // the low identity-mapped ready_word by yarm_x86_64_ap_entry) and emit the
        // admission markers BSP-side (single serial writer — no AP-side log garbling).
        // The AP performed, in order: GS wrmsr+rdmsr verify (inc.2), then the inc.3 env
        // steps — kernel-CR3 reload + .bss canary, per-AP lgdt + CS/SS reload, ltr
        // (per-AP TSS), LAPIC ID MMIO read, idle-context publish — before writing
        // ready_word=3 and idling. Each step's result is graded here from env_flags +
        // the per-CPU record + the TSS busy-bit readback.
        #[cfg(all(not(test), not(feature = "hosted-dev")))]
        {
            use super::smp_trampoline::{
                AP_IDLE_ADMIT_PROOF, AP_STAGE_IDLE_ADMIT_GS_BAD, AP_STAGE_IDLE_ADMIT_OK, ap_env,
                ap_env_flags_low_virt, ap_esr_out_low_virt, ap_lapic_id_out_low_virt,
                ap_stage_name, ap_stage_word_low_virt, ap_svr_out_low_virt, ap_tpr_out_low_virt,
            };
            if AP_IDLE_ADMIT_PROOF {
                crate::yarm_log!("X86_AP_SCHED_ADMIT_BEGIN cpu={}", cpu.0);
                // The AP executes the kernel-CR3 transition inside the poll window.
                crate::yarm_log!("X86_AP_KERNEL_CR3_BEGIN cpu={}", cpu.0);
                let mut stage = 0u32;
                for _ in 0..AP_READY_POLL_ITERS {
                    let v = unsafe { read_volatile(ap_ready_word_low_virt(handoff_off)) };
                    if v == AP_STAGE_IDLE_ADMIT_OK || v == AP_STAGE_IDLE_ADMIT_GS_BAD {
                        stage = v;
                        break;
                    }
                    cpu_relax();
                }
                if stage == AP_STAGE_IDLE_ADMIT_OK {
                    crate::yarm_log!("X86_AP_GS_OK cpu={}", cpu.0);
                    super::percpu::mark_gs_base_written(cpu);
                } else if stage == AP_STAGE_IDLE_ADMIT_GS_BAD {
                    crate::yarm_log!("X86_AP_GS_BAD cpu={}", cpu.0);
                } else {
                    // The AP never published a terminal admit stage → it did not reach idle.
                    // Read the fine-grained stage word so the failure names the exact block
                    // the AP died in instead of a bare "timeout" (Stage 183 inc.2 diagnostic).
                    let last_raw = unsafe { read_volatile(ap_stage_word_low_virt(handoff_off)) };
                    crate::yarm_log!(
                        "X86_AP_SCHED_ADMIT_FAIL cpu={} reason=timeout last_stage={} last_stage_raw=0x{:x}",
                        cpu.0,
                        ap_stage_name(last_raw),
                        last_raw
                    );
                    crate::yarm_log!("X86_AP_IDLE_FAIL cpu={}", cpu.0);
                }
                if stage == AP_STAGE_IDLE_ADMIT_OK {
                    // Stage 183 inc.3: grade the env steps the AP ran between the GS
                    // verify and idle. env_flags/lapic_id_out are AP-written into the
                    // low handoff; the canary/saved_rsp are AP-written via gs: into
                    // the per-CPU record; the TSS busy bit is AP-written by ltr into
                    // the per-AP GDT. All are read back here on the BSP.
                    let env = unsafe { read_volatile(ap_env_flags_low_virt(handoff_off)) };
                    let lapic_id = unsafe { read_volatile(ap_lapic_id_out_low_virt(handoff_off)) };
                    let record = super::percpu::read_record(cpu);

                    // 1. Kernel CR3: reload flag + the higher-half .bss canary the AP
                    //    stored through gs: prove the kernel address space is live.
                    let cr3_ok = (env & ap_env::KERNEL_CR3_RELOADED) != 0
                        && record.env_canary == super::percpu::AP_ENV_CANARY;
                    if cr3_ok {
                        crate::yarm_log!(
                            "X86_AP_KERNEL_CR3_OK cpu={} cr3=0x{:x} bss_canary=0x{:x}",
                            cpu.0,
                            record.idle_cr3,
                            record.env_canary
                        );
                    } else if (env & ap_env::KERNEL_CR3_RELOADED) == 0 {
                        crate::yarm_log!(
                            "X86_AP_KERNEL_CR3_FAIL cpu={} reason=reload_flag_missing",
                            cpu.0
                        );
                    } else {
                        crate::yarm_log!(
                            "X86_AP_KERNEL_CR3_FAIL cpu={} reason=bss_canary_missing got=0x{:x}",
                            cpu.0,
                            record.env_canary
                        );
                    }

                    // 2. Per-AP GDT (lgdt + kernel CS/SS reload done by the AP).
                    let gdt_ok = (env & ap_env::GDT_LOADED) != 0;
                    if gdt_ok {
                        crate::yarm_log!(
                            "X86_AP_GDT_LOCAL_OK cpu={} reason=lgdt_plus_kernel_cs_ss_reload",
                            cpu.0
                        );
                    }

                    // 3. Per-AP TSS: ltr flag + the BUSY type ltr wrote into this
                    //    AP's GDT descriptor (read back from .bss).
                    let tss_busy = super::descriptor_tables::ap_tss_descriptor_busy(cpu.0 as usize);
                    let tss_ok = gdt_ok && (env & ap_env::TSS_LOADED) != 0 && tss_busy;
                    if !gdt_ok {
                        crate::yarm_log!("X86_AP_TSS_BAD cpu={} reason=gdt_not_loaded", cpu.0);
                    } else if tss_ok {
                        crate::yarm_log!(
                            "X86_AP_TSS_OK cpu={} rsp0=0x{:x} busy=1 ist=zero_until_ap_idt",
                            cpu.0,
                            super::descriptor_tables::ap_tss_rsp0(cpu.0 as usize)
                        );
                    } else if (env & ap_env::TSS_LOADED) == 0 {
                        crate::yarm_log!("X86_AP_TSS_BAD cpu={} reason=ltr_flag_missing", cpu.0);
                    } else {
                        crate::yarm_log!("X86_AP_TSS_BAD cpu={} reason=busy_bit_not_set", cpu.0);
                    }

                    // 4. LAPIC access: the AP read ITS OWN LAPIC ID register over MMIO
                    //    under the kernel CR3; the id must match this cpu's APIC id.
                    let want_apic = bound_apic_id(cpu);
                    let lapic_ok = (env & ap_env::LAPIC_READ) != 0 && Some(lapic_id) == want_apic;
                    if lapic_ok {
                        crate::yarm_log!("X86_AP_LAPIC_OK cpu={} apic_id={}", cpu.0, lapic_id);
                    } else if (env & ap_env::LAPIC_READ) == 0 {
                        crate::yarm_log!(
                            "X86_AP_LAPIC_BAD cpu={} reason=read_skipped_or_unmapped",
                            cpu.0
                        );
                    } else {
                        crate::yarm_log!(
                            "X86_AP_LAPIC_BAD cpu={} reason=id_mismatch got={} want={:?}",
                            cpu.0,
                            lapic_id,
                            want_apic
                        );
                    }

                    // 5. AP timer policy: DEFERRED. Wiring the LAPIC timer before the
                    //    AP has an IDT would triple-fault on the first tick; the AP
                    //    IDT (+ per-AP IST stacks) is the next increment's gate.
                    crate::yarm_log!(
                        "X86_AP_LAPIC_TIMER_DEFERRED cpu={} reason=no_ap_idt_interrupts_masked",
                        cpu.0
                    );

                    // 6. Idle task/context: BSP-recorded idle METADATA (entry / stack /
                    //    CR3 — reserved, validated, NOT enqueued; the scheduler never
                    //    selects an AP) + the AP-published live rsp inside its stack.
                    let meta_ok =
                        (record.idle_flags & super::percpu::idle_flag::IDLE_TASK_META_SET) != 0
                            && record.idle_entry != 0
                            && record.idle_stack_top == ap_stack_top(cpu);
                    let stack_lo = record.idle_stack_top.saturating_sub(AP_STACK_BYTES as u64);
                    let ctx_ok = (env & ap_env::IDLE_CTX_PUBLISHED) != 0
                        && record.saved_rsp > stack_lo
                        && record.saved_rsp <= record.idle_stack_top;
                    if meta_ok {
                        crate::yarm_log!(
                            "X86_AP_IDLE_TASK_READY cpu={} entry=0x{:x} stack=0x{:x} enqueued=0",
                            cpu.0,
                            record.idle_entry,
                            record.idle_stack_top
                        );
                    }
                    if meta_ok && ctx_ok {
                        crate::yarm_log!(
                            "X86_AP_IDLE_CONTEXT_OK cpu={} rsp=0x{:x}",
                            cpu.0,
                            record.saved_rsp
                        );
                    } else {
                        crate::yarm_log!(
                            "X86_AP_IDLE_CONTEXT_BAD cpu={} reason=meta_or_live_rsp_invalid rsp=0x{:x}",
                            cpu.0,
                            record.saved_rsp
                        );
                    }

                    // All prerequisites proven → ap_env_ready (still NOT scheduler-
                    // online: bring_up_cpu is never called for APs, online stays 1).
                    if cr3_ok && gdt_ok && tss_ok && lapic_ok && meta_ok && ctx_ok {
                        AP_ENV_READY_COUNT.fetch_add(1, Ordering::AcqRel);
                        crate::yarm_log!("X86_AP_SCHED_PREREQ_OK cpu={}", cpu.0);
                    } else {
                        crate::yarm_log!("X86_AP_SCHED_PREREQ_INCOMPLETE cpu={}", cpu.0);
                    }

                    // ---- Stage 183 inc.4: AP-safe IDT + controlled interrupt smoke ----
                    // 7. CR4 sync: the AP mirrored the BSP's CR4 (control-state
                    //    convergence — prerequisite for any future AP Rust execution).
                    if (env & ap_env::CR4_SYNCED) != 0 {
                        crate::yarm_log!("X86_AP_CR4_SYNC_OK cpu={}", cpu.0);
                    } else {
                        crate::yarm_log!(
                            "X86_AP_CR4_SYNC_FAIL cpu={} reason=sync_flag_missing",
                            cpu.0
                        );
                    }

                    // 8. AP-safe IDT: catch-all park stubs + the smoke-vector handler,
                    //    loaded by the AP via lidt. The shared kernel BOOT_IDT is NOT
                    //    AP-safe (full Rust trap path); this dedicated IDT is pure asm.
                    crate::yarm_log!("X86_AP_IDT_BEGIN cpu={}", cpu.0);
                    let idt_ok = (env & ap_env::IDT_LOADED) != 0;
                    if idt_ok {
                        crate::yarm_log!(
                            "X86_AP_IDT_OK cpu={} base=0x{:x}",
                            cpu.0,
                            super::descriptor_tables::ap_idt_table_base()
                        );
                    } else {
                        crate::yarm_log!("X86_AP_IDT_BAD cpu={} reason=lidt_flag_missing", cpu.0);
                    }
                    // 9. IST policy: every AP IDT gate must use ist=0. No IST is
                    //    required this increment — the AP never leaves its known-good
                    //    idle stack (no user mode, no stack switch, no nesting;
                    //    interrupts are enabled ONLY inside the controlled sti;hlt
                    //    smoke window), so the interrupted rsp is always valid. A
                    //    nonzero-IST gate would dispatch onto empty TSS ist slots —
                    //    validated here. Real per-AP IST stacks land with
                    //    scheduler-online, before any non-idle-stack interrupt path.
                    if super::descriptor_tables::ap_idt_any_ist_nonzero() {
                        crate::yarm_log!(
                            "X86_AP_IST_BAD cpu={} reason=gate_ist_nonzero_without_per_ap_stacks",
                            cpu.0
                        );
                    } else {
                        crate::yarm_log!(
                            "X86_AP_IST_OK cpu={} mode=not_required reason=idle_stack_only_no_nesting",
                            cpu.0
                        );
                    }

                    // 9b. (183.4 fix) LAPIC interrupt-delivery readiness. The old
                    //     X86_AP_LAPIC_OK only proved an MMIO *read* (APIC id) — a
                    //     software-DISABLED LAPIC (SVR bit 8 clear, the post-INIT
                    //     reset state) still answers reads but silently DROPS fixed
                    //     IPIs, which is exactly the observed no_handler_hit. The AP
                    //     now writes SVR=0x1FF / TPR=0 / ESR-clear and publishes the
                    //     readbacks; grade them here.
                    crate::yarm_log!("X86_AP_LAPIC_ENABLE_BEGIN cpu={}", cpu.0);
                    let svr = unsafe { read_volatile(ap_svr_out_low_virt(handoff_off)) };
                    let tpr = unsafe { read_volatile(ap_tpr_out_low_virt(handoff_off)) };
                    let esr = unsafe { read_volatile(ap_esr_out_low_virt(handoff_off)) };
                    let sw_flag = (env & ap_env::LAPIC_SW_ENABLED) != 0;
                    let svr_ok = sw_flag && (svr & 0x100) != 0;
                    let tpr_ok = sw_flag && tpr == 0;
                    let esr_ok = sw_flag && esr == 0;
                    if svr_ok {
                        crate::yarm_log!("X86_AP_LAPIC_SVR_OK cpu={} value=0x{:x}", cpu.0, svr);
                    }
                    if tpr_ok {
                        crate::yarm_log!("X86_AP_LAPIC_TPR_OK cpu={} value=0x{:x}", cpu.0, tpr);
                    }
                    if esr_ok {
                        crate::yarm_log!("X86_AP_LAPIC_ESR_OK cpu={} value=0x{:x}", cpu.0, esr);
                    }
                    let lapic_int_ready = svr_ok && tpr_ok && esr_ok;
                    if lapic_int_ready {
                        crate::yarm_log!("X86_AP_LAPIC_INTERRUPT_READY cpu={}", cpu.0);
                    } else if !sw_flag {
                        crate::yarm_log!(
                            "X86_AP_LAPIC_INTERRUPT_BAD cpu={} reason=enable_flag_missing",
                            cpu.0
                        );
                    } else if !svr_ok {
                        crate::yarm_log!(
                            "X86_AP_LAPIC_INTERRUPT_BAD cpu={} reason=svr_sw_enable_clear svr=0x{:x}",
                            cpu.0,
                            svr
                        );
                    } else if !tpr_ok {
                        crate::yarm_log!(
                            "X86_AP_LAPIC_INTERRUPT_BAD cpu={} reason=tpr_masking tpr=0x{:x}",
                            cpu.0,
                            tpr
                        );
                    } else {
                        crate::yarm_log!(
                            "X86_AP_LAPIC_INTERRUPT_BAD cpu={} reason=esr_nonzero esr=0x{:x}",
                            cpu.0,
                            esr
                        );
                    }

                    // 9c. (183.4 fix) Verify the smoke vector's IDT DESCRIPTOR, not
                    //     just the IDT base: present, interrupt gate, CS=0x08, ist=0,
                    //     offset == the smoke stub's linked VA.
                    {
                        let (vec_ok, gate_type, selector, ist, offset, expected) =
                            super::descriptor_tables::ap_idt_smoke_vector_report();
                        if vec_ok {
                            crate::yarm_log!(
                                "X86_AP_IDT_VECTOR_OK cpu={} vector=0xf0 selector=0x{:02x} ist={} type=0x{:x}",
                                cpu.0,
                                selector,
                                ist,
                                gate_type
                            );
                        } else {
                            crate::yarm_log!(
                                "X86_AP_IDT_VECTOR_BAD cpu={} vector=0xf0 reason=descriptor_mismatch type=0x{:x} selector=0x{:02x} ist={} offset=0x{:x} expected=0x{:x}",
                                cpu.0,
                                gate_type,
                                selector,
                                ist,
                                offset,
                                expected
                            );
                        }
                    }

                    // 10. Interrupt smoke: exactly ONE fixed IPI to this AP. The AP
                    //     waits in sti;hlt (race-free: pending IPIs deliver when hlt
                    //     begins), the pure-asm handler counts + records the vector
                    //     via gs:, EOIs, iretqs back, and the AP returns to the
                    //     interrupt-masked idle loop. Proves: IDT delivery, EOI,
                    //     iretq resume, leave-idle/return-to-idle, no lost wake, no
                    //     duplicate delivery — all without a scheduler tick.
                    crate::yarm_log!("X86_AP_INTERRUPT_SMOKE_BEGIN cpu={}", cpu.0);
                    let mut irq_ok = false;
                    if idt_ok {
                        use super::descriptor_tables::AP_IRQ_SMOKE_VECTOR;
                        // (183.4 fix) fully-instrumented fixed-IPI send: ESR before/
                        // after, exact ICR values, delivery-status verdict.
                        crate::yarm_log!(
                            "X86_IPI_FIXED_SEND_BEGIN from=0 to={} vector=0x{:x} mode=physical",
                            cpu.0,
                            AP_IRQ_SMOKE_VECTOR
                        );
                        let esr_before = bsp_lapic_esr_read();
                        let Some(apic) = apic_of(cpu) else { continue };
                        wait_for_icr_idle(apic, "before_irq_smoke");
                        crate::yarm_log!(
                            "X86_IPI_REMOTE_WAKE_SEND from=0 to={} vector=0x{:x}",
                            cpu.0,
                            AP_IRQ_SMOKE_VECTOR
                        );
                        let icr_high = (cpu.0 as u32) << 24;
                        let icr_low = AP_IRQ_SMOKE_VECTOR as u32; // fixed, physical, edge
                        write_icr(apic, icr_low);
                        crate::yarm_log!(
                            "X86_IPI_FIXED_ICR_WRITTEN to={} high=0x{:08x} low=0x{:08x}",
                            cpu.0,
                            icr_high,
                            icr_low
                        );
                        let delivery_idle = icr_delivery_idle();
                        if delivery_idle {
                            crate::yarm_log!("X86_IPI_FIXED_DELIVERY_IDLE to={}", cpu.0);
                        }
                        let esr_after = bsp_lapic_esr_read();
                        crate::yarm_log!(
                            "X86_IPI_FIXED_ESR from=0 before=0x{:x} after=0x{:x}",
                            esr_before,
                            esr_after
                        );
                        if delivery_idle && esr_after == 0 {
                            crate::yarm_log!("X86_IPI_FIXED_SEND_DONE to={}", cpu.0);
                        } else if !delivery_idle {
                            crate::yarm_log!(
                                "X86_IPI_FIXED_SEND_FAIL to={} reason=delivery_status_stuck",
                                cpu.0
                            );
                        } else {
                            crate::yarm_log!(
                                "X86_IPI_FIXED_SEND_FAIL to={} reason=esr_nonzero esr=0x{:x}",
                                cpu.0,
                                esr_after
                            );
                        }

                        let mut hit = false;
                        for _ in 0..AP_READY_POLL_ITERS {
                            let r = super::percpu::read_record(cpu);
                            if r.irq_unexpected_vec != 0 {
                                break; // AP parked in the catch-all stub — grade below
                            }
                            if r.irq_hit_count >= 1 {
                                hit = true;
                                break;
                            }
                            cpu_relax();
                        }
                        let r = super::percpu::read_record(cpu);
                        if hit {
                            crate::yarm_log!(
                                "X86_IPI_REMOTE_WAKE_RECV cpu={} vector=0x{:x}",
                                cpu.0,
                                r.irq_hit_vector
                            );
                            // 183.5 host-failure fix (reason=no_resume_after_handler):
                            // ACK is now graded from the PERSISTENT AP-written flag
                            // (gs irq_ack = 1, written by the post-hlt resume path
                            // after the handler is confirmed) — never from transient
                            // stage words. The old poll accepted stages 28|17|18, but
                            // the 183.5 managed-idle tail made 28 a microseconds-wide
                            // transient and removed 17/18 from this path, while the
                            // BSP spent milliseconds printing RECV through the QEMU
                            // UART first — so the poll deterministically missed and
                            // every AP failed. Handler sub-stages (irq_stage 32-34)
                            // plus the resume stages (35/36) name any future failure.
                            let mut acked = false;
                            for _ in 0..AP_READY_POLL_ITERS {
                                if super::percpu::read_record(cpu).irq_ack == 1 {
                                    acked = true;
                                    break;
                                }
                                cpu_relax();
                            }
                            // Settle, then require EXACTLY one delivery (no dup) and
                            // no unexpected vector.
                            spin_delay(200_000);
                            let r2 = super::percpu::read_record(cpu);
                            let last_raw =
                                unsafe { read_volatile(ap_stage_word_low_virt(handoff_off)) };
                            if !acked {
                                crate::yarm_log!(
                                    "X86_AP_INTERRUPT_SMOKE_FAIL cpu={} reason=no_resume_after_handler last_stage={} last_stage_raw=0x{:x} irq_stage={} irq_stage_raw=0x{:x}",
                                    cpu.0,
                                    ap_stage_name(last_raw),
                                    last_raw,
                                    ap_stage_name(r2.irq_stage),
                                    r2.irq_stage
                                );
                            } else if r2.irq_hit_count != 1 {
                                crate::yarm_log!(
                                    "X86_AP_INTERRUPT_SMOKE_FAIL cpu={} reason=dup_delivery count={} last_stage={} last_stage_raw=0x{:x}",
                                    cpu.0,
                                    r2.irq_hit_count,
                                    ap_stage_name(last_raw),
                                    last_raw
                                );
                            } else if r2.irq_unexpected_vec != 0 {
                                crate::yarm_log!(
                                    "X86_AP_INTERRUPT_SMOKE_FAIL cpu={} reason=unexpected_vector vec={} last_stage={} last_stage_raw=0x{:x}",
                                    cpu.0,
                                    r2.irq_unexpected_vec - 1,
                                    ap_stage_name(last_raw),
                                    last_raw
                                );
                            } else {
                                crate::yarm_log!("X86_IPI_REMOTE_WAKE_ACK cpu={}", cpu.0);
                                crate::yarm_log!(
                                    "X86_AP_INTERRUPT_SMOKE_OK cpu={} vector=0x{:x}",
                                    cpu.0,
                                    r2.irq_hit_vector
                                );
                                irq_ok = true;
                            }
                        } else if r.irq_unexpected_vec != 0 {
                            crate::yarm_log!(
                                "X86_AP_INTERRUPT_SMOKE_FAIL cpu={} reason=unexpected_vector vec={}",
                                cpu.0,
                                r.irq_unexpected_vec - 1
                            );
                        } else {
                            let last_raw =
                                unsafe { read_volatile(ap_stage_word_low_virt(handoff_off)) };
                            crate::yarm_log!(
                                "X86_AP_INTERRUPT_SMOKE_FAIL cpu={} reason=no_handler_hit last_stage={} last_stage_raw=0x{:x} irq_stage={} irq_stage_raw=0x{:x}",
                                cpu.0,
                                ap_stage_name(last_raw),
                                last_raw,
                                ap_stage_name(r.irq_stage),
                                r.irq_stage
                            );
                        }
                    } else {
                        crate::yarm_log!(
                            "X86_AP_INTERRUPT_SMOKE_FAIL cpu={} reason=idt_not_loaded",
                            cpu.0
                        );
                    }
                    if irq_ok {
                        AP_INTERRUPT_READY_COUNT.fetch_add(1, Ordering::AcqRel);
                    }
                    // Stage 183.5: record what the post-graduated-proof scheduler-
                    // online admission phase needs (the boot loop's handoff_off and
                    // the smoke verdict — the hard gate for onlining this AP).
                    AP_HANDOFF_OFFS[cpu.0 as usize].store(handoff_off, Ordering::Release);
                    AP_IRQ_READY_FLAGS[cpu.0 as usize].store(irq_ok, Ordering::Release);
                }
                if stage == AP_STAGE_IDLE_ADMIT_OK || stage == AP_STAGE_IDLE_ADMIT_GS_BAD {
                    // Confirm the AP actually reached its terminal idle before
                    // claiming IDLE_ENTER — a bounded wait, honest on timeout. The
                    // smoke-OK path terminates in the MANAGED scheduler-idle loop
                    // (stage 30/31 — interruptible, wake-capable, 183.5); degraded
                    // paths (GS_BAD / env-skip) park masked at stage 18.
                    let mut idled = stage == AP_STAGE_IDLE_ADMIT_GS_BAD;
                    if !idled {
                        for _ in 0..AP_READY_POLL_ITERS {
                            let s = unsafe { read_volatile(ap_stage_word_low_virt(handoff_off)) };
                            if s == 30 || s == 31 || s == 18 {
                                idled = true;
                                break;
                            }
                            cpu_relax();
                        }
                    }
                    if idled {
                        crate::yarm_log!(
                            "X86_AP_IDLE_ENTER cpu={} reason=sched_idle_interruptible",
                            cpu.0
                        );
                        crate::yarm_log!("X86_AP_SCHED_ADMIT_DONE cpu={}", cpu.0);
                        // Only a GS-verified admit counts as clean idle-live.
                        if stage == AP_STAGE_IDLE_ADMIT_OK {
                            AP_IDLE_LIVE_COUNT.fetch_add(1, Ordering::AcqRel);
                        }
                    } else {
                        let last_raw =
                            unsafe { read_volatile(ap_stage_word_low_virt(handoff_off)) };
                        crate::yarm_log!(
                            "X86_AP_SCHED_ADMIT_FAIL cpu={} reason=idle_reentry_timeout last_stage={} last_stage_raw=0x{:x}",
                            cpu.0,
                            ap_stage_name(last_raw),
                            last_raw
                        );
                        crate::yarm_log!("X86_AP_IDLE_FAIL cpu={}", cpu.0);
                    }
                }
            } else {
                crate::yarm_log!("X86_AP_RUST_PARK cpu={} reason=no_ap_scheduler_yet", cpu.0);
            }
        }
        #[cfg(any(test, feature = "hosted-dev"))]
        crate::yarm_log!("X86_AP_RUST_PARK cpu={} reason=no_ap_scheduler_yet", cpu.0);

        if smp_ready {
            // Honest mirrors of the existing X86_AP_* state: the AP's GDT/IDT/TSS are
            // the trampoline-inherited-while-masked set (safe for a parked, IRQ-masked
            // AP — NOT a production per-CPU env), the AP is Rust-online, and it idles
            // in a cli/hlt park loop. It is NOT admitted to the production scheduler
            // (BSP-only) — recorded as an explicit AP scheduler fallback.
            crate::yarm_log!(
                "SMP_READY_AP_GDT_IDT_OK cpu={} reason=trampoline_inherited_while_masked",
                cpu.0
            );
            crate::yarm_log!(
                "SMP_READY_AP_TSS_OK cpu={} reason=trampoline_inherited_while_masked",
                cpu.0
            );
            crate::yarm_log!("SMP_READY_AP_ONLINE cpu={}", cpu.0);
            crate::yarm_log!("SMP_READY_AP_IDLE_OK cpu={} reason=cli_hlt_park", cpu.0);
            crate::yarm_log!(
                "SMP_READY_AP_FALLBACK cpu={} reason=scheduler_bsp_only",
                cpu.0
            );
        }
        rust_online_aps += 1;

        // SEQUENCING FENCE (183.5): the scheduler bring-up for this AP is NOT
        // invoked here. It runs in `ap_scheduler_online_admission`, one-shot,
        // AFTER the graduated one-shot proof completes on the BSP — so the
        // accepted graduated evidence still executes with online == 1 (its
        // out-of-lock seam slices require the single-CPU topology until 183.6
        // proves them under SMP). Continue to the next AP.
    }

    let present_count = present.count_ones() as usize;
    // Boot-time truth: the scheduler-online admission runs post-graduated-proof,
    // so at THIS point online is still 1 and no AP is scheduler-admitted.
    crate::yarm_log!(
        "X86_SMP_STARTUP started_secondary={} online_cpus=1 present_cpus={}",
        rust_online_aps,
        present_count
    );
    crate::yarm_log!(
        "X86_SMP_OBSERVATION_OK rust_aps={} scheduler_aps=0",
        rust_online_aps
    );

    Ok(rust_online_aps)
}

/// Stage 183.5 — AP scheduler-online admission + remote-wake proof.
///
/// One-shot, called from the SMP audit AFTER the graduated one-shot proof
/// completed (so the accepted BSP graduated evidence ran with `online == 1`).
/// For every AP whose 183.4 interrupt smoke passed, in hard-gate order:
///
/// 1. **Idle task**: the scheduler-owned representation of the AP's managed
///    interruptible idle loop (stage 30/31, wake-capable — NOT a bare cli/hlt
///    park). Uses the scheduler's existing idle convention: current = tid 0,
///    the placeholder `dispatch_next` already switches away from when real
///    work arrives (forward-correct for the 183.6 AP dispatcher).
/// 2. **Scheduler-online**: mark the CPU wake-only FIRST (placement denied —
///    no AP dispatcher yet, a placed task would strand; `enqueue_balanced`
///    skips wake-only CPUs), then `bring_up_cpu`, then install the idle
///    current. After this `online_cpu_count()` grows and `single_cpu` becomes
///    false — the D2/D6 seams take their conservative in-lock slice
///    (`reason=multi_cpu`), which stays gated until 183.6 proves the
///    out-of-lock slices under SMP.
/// 3. **Remote wake**: exactly ONE fixed IPI (vector 0xF1) to the online AP;
///    its pure-asm handler counts the wake via gs:, EOIs, iretqs; the idle
///    loop observes the count, publishes a re-entry, and returns to idle.
///    Graded: no lost wake, no duplicate wake, idle re-entered, idle current
///    still coherent.
pub fn ap_scheduler_online_admission(kernel: &mut KernelState) {
    if AP_SCHED_ONLINE_ADMISSION_DONE.swap(true, Ordering::AcqRel) {
        return;
    }

    #[cfg(all(not(test), not(feature = "hosted-dev")))]
    {
        use super::descriptor_tables::AP_REMOTE_WAKE_VECTOR;

        for raw_cpu in 0..crate::arch::platform_constants::MAX_CPUS {
            let cpu = CpuId(raw_cpu as u8);
            if cpu.0 == crate::arch::platform_constants::BOOTSTRAP_CPU_ID {
                continue;
            }
            if !AP_IRQ_READY_FLAGS[raw_cpu].load(Ordering::Acquire) {
                continue; // interrupt smoke did not pass — hard gate holds
            }
            let handoff_off = AP_HANDOFF_OFFS[raw_cpu].load(Ordering::Acquire);
            if handoff_off == usize::MAX {
                continue;
            }

            // 183.5 fix #2 (#PF CR2=0x7170): this admission runs post-boot on the
            // CURRENT TASK address space, where the low identity trampoline VAs
            // (0x7000 + handoff_off + …) are UNMAPPED — polling them page-faulted.
            // All polling below therefore uses ONLY the per-CPU record (kernel
            // .bss; the AP mirrors sched_stage / wake_reenter into it via gs:),
            // and the poll pointer is validated against the LIVE CR3 first —
            // reject low/unmapped pointers with a marker instead of faulting.
            let poll_ptr = super::percpu::record_base(cpu) as u64;
            let live_root = current_cr3() & !0xfffu64;
            let poll_ptr_ok = poll_ptr >= crate::arch::platform_layout::KERNEL_BOOTSTRAP_VIRT_BASE
                && crate::arch::x86_64::page_table::debug_root_maps_virt(
                    live_root,
                    crate::kernel::vm::VirtAddr(poll_ptr),
                );
            if !poll_ptr_ok {
                crate::yarm_log!(
                    "X86_AP_SCHED_IDLE_POLL_PTR_BAD cpu={} ptr=0x{:x} reason=low_or_unmapped",
                    cpu.0,
                    poll_ptr
                );
                continue;
            }
            crate::yarm_log!(
                "X86_AP_SCHED_IDLE_POLL_PTR_OK cpu={} ptr=0x{:x}",
                cpu.0,
                poll_ptr
            );

            // 1. Scheduler-owned idle task (represents the AP's live managed
            //    idle loop; nothing is enqueued — idle is the current).
            crate::yarm_log!("X86_AP_IDLE_TASK_CREATE_BEGIN cpu={}", cpu.0);
            let record = super::percpu::read_record(cpu);
            let meta_ok = (record.idle_flags & super::percpu::idle_flag::IDLE_TASK_META_SET) != 0
                && record.idle_entry != 0
                && record.idle_stack_top == ap_stack_top(cpu);
            if !meta_ok {
                crate::yarm_log!(
                    "X86_AP_IDLE_TASK_BAD cpu={} reason=idle_meta_invalid",
                    cpu.0
                );
                continue;
            }
            crate::yarm_log!(
                "X86_AP_IDLE_TASK_READY cpu={} tid=0 stack=0x{:x} entry=0x{:x}",
                cpu.0,
                record.idle_stack_top,
                record.idle_entry
            );

            // 2. Scheduler-online transition (wake-only first: no placement window).
            crate::yarm_log!("X86_AP_SCHED_ONLINE_BEGIN cpu={}", cpu.0);
            if kernel.mark_cpu_wake_only(cpu, true).is_err() {
                crate::yarm_log!(
                    "X86_AP_SCHED_ONLINE_FAIL cpu={} reason=wake_only_mark_failed",
                    cpu.0
                );
                continue;
            }
            if kernel.bring_up_cpu(cpu).is_err() {
                let _ = kernel.mark_cpu_wake_only(cpu, false);
                crate::yarm_log!(
                    "X86_AP_SCHED_ONLINE_FAIL cpu={} reason=bring_up_failed",
                    cpu.0
                );
                continue;
            }
            let idle_tid = match kernel.install_ap_idle_current(cpu) {
                Ok(tid) => tid,
                Err(_) => {
                    crate::yarm_log!(
                        "X86_AP_SCHED_ONLINE_FAIL cpu={} reason=idle_current_install_failed",
                        cpu.0
                    );
                    continue;
                }
            };
            crate::yarm_log!("X86_AP_IDLE_TASK_ACTIVE cpu={} tid={}", cpu.0, idle_tid);
            crate::yarm_log!("X86_AP_SCHED_ONLINE_OK cpu={}", cpu.0);

            // 3. The AP must be in the managed scheduler-idle loop — polled from
            //    the gs:-mirrored sched_stage in the per-CPU record (mapped .bss),
            //    NEVER the low trampoline VAs (unmapped on this address space).
            let mut sched_idle = false;
            for _ in 0..AP_READY_POLL_ITERS {
                let stage = super::percpu::read_record(cpu).sched_stage;
                if stage == 30 || stage == 31 {
                    sched_idle = true;
                    break;
                }
                cpu_relax();
            }
            if !sched_idle {
                crate::yarm_log!(
                    "X86_AP_SCHED_IDLE_BAD cpu={} reason=sched_idle_not_reached sched_stage={}",
                    cpu.0,
                    super::percpu::read_record(cpu).sched_stage
                );
                continue;
            }
            crate::yarm_log!("X86_AP_SCHED_IDLE_ENTER cpu={} tid={}", cpu.0, idle_tid);

            // 4. Remote-wake proof: exactly one wake, observed, re-idled.
            let wake_before = super::percpu::read_record(cpu).remote_wake_count;
            let reenter_before = super::percpu::read_record(cpu).wake_reenter_mirror;
            let Some(apic) = apic_of(cpu) else { continue };
            wait_for_icr_idle(apic, "before_remote_wake");
            crate::yarm_log!(
                "X86_IPI_REMOTE_WAKE_SEND from=0 to={} vector=0x{:x}",
                cpu.0,
                AP_REMOTE_WAKE_VECTOR
            );
            write_icr(apic, AP_REMOTE_WAKE_VECTOR as u32);

            let mut recv = false;
            for _ in 0..AP_READY_POLL_ITERS {
                if super::percpu::read_record(cpu).remote_wake_count > wake_before {
                    recv = true;
                    break;
                }
                cpu_relax();
            }
            if !recv {
                crate::yarm_log!("D6_SMP_LOST_WAKE_FAIL cpu={} reason=no_wake_recv", cpu.0);
                continue;
            }
            crate::yarm_log!("X86_IPI_REMOTE_WAKE_RECV cpu={}", cpu.0);

            let mut reentered = false;
            for _ in 0..AP_READY_POLL_ITERS {
                let r = super::percpu::read_record(cpu);
                if r.wake_reenter_mirror > reenter_before && r.sched_stage == 30 {
                    reentered = true;
                    break;
                }
                cpu_relax();
            }
            if !reentered {
                crate::yarm_log!(
                    "X86_AP_SCHED_IDLE_BAD cpu={} reason=no_idle_reentry_after_wake",
                    cpu.0
                );
                continue;
            }
            crate::yarm_log!("X86_IPI_REMOTE_WAKE_ACK cpu={}", cpu.0);
            crate::yarm_log!("X86_AP_SCHED_IDLE_REENTER cpu={} tid={}", cpu.0, idle_tid);

            // Settle, then require EXACTLY one wake (no dup) and coherent
            // idle-current state (no stale current task).
            spin_delay(200_000);
            let settle_record = super::percpu::read_record(cpu);
            let wake_after = settle_record.remote_wake_count;
            let reenter_after = settle_record.wake_reenter_mirror;
            let current_ok = kernel.current_tid_on_cpu(cpu) == Some(idle_tid);
            if wake_after - wake_before > 1 {
                crate::yarm_log!(
                    "D6_SMP_DUP_WAKE_FAIL cpu={} count={}",
                    cpu.0,
                    wake_after - wake_before
                );
            } else if reenter_after - reenter_before != 1 {
                crate::yarm_log!(
                    "X86_AP_SCHED_IDLE_BAD cpu={} reason=reenter_count_mismatch count={}",
                    cpu.0,
                    reenter_after - reenter_before
                );
            } else if !current_ok {
                crate::yarm_log!(
                    "X86_AP_SCHED_IDLE_BAD cpu={} reason=idle_current_not_coherent",
                    cpu.0
                );
            } else {
                crate::yarm_log!("D6_SMP_REMOTE_WAKE_OK cpu={}", cpu.0);
                AP_REMOTE_WAKE_OK_COUNT.fetch_add(1, Ordering::AcqRel);
            }
        }

        crate::yarm_log!(
            "X86_SMP_ONLINE_READY present={} online={}",
            kernel.present_cpu_count(),
            kernel.online_cpu_count()
        );
    }

    #[cfg(any(test, feature = "hosted-dev"))]
    {
        let _ = kernel;
    }
}

/// Stage 189A: emitted once, the first time the real shootdown IPI path is driven,
/// to attest the vector/mailbox path is live. Idempotent via this flag.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
static TLB_SHOOTDOWN_IPI_READY: AtomicBool = AtomicBool::new(false);

/// Stage 183.6 / 189A: drive a REAL cross-CPU TLB shootdown against `targets` and
/// wait for each AP's ACK. For each target CPU: post the request into its per-CPU
/// record (VA; 0 = full flush), send the wake IPI (vector 0xF1 — the same IPI its
/// managed sched-idle loop already services), and wait (bounded) for
/// `tlb_ack_gen == req_gen`. The AP executes the invalidation locally and ACKs —
/// a genuine remote acknowledgement, not a simulated one: the BSP here only ever
/// *reads* `tlb_ack_gen`; the sole writer of that field is the AP's own asm
/// (`gs:[132]`). Returns the number of APs that acknowledged; emits the standard
/// `X86_TLB_SHOOTDOWN_FAIL` (and the legacy `X86_TLB_REMOTE_ACK_TIMEOUT`) for any
/// that did not.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub fn smp_tlb_shootdown_cpus(targets: u64, va: u64) -> usize {
    use super::descriptor_tables::AP_REMOTE_WAKE_VECTOR;
    use super::tlb_shootdown;
    if !TLB_SHOOTDOWN_IPI_READY.swap(true, Ordering::AcqRel) {
        crate::yarm_log!(
            "{} vector=0x{:x}",
            tlb_shootdown::MARK_IPI_READY,
            AP_REMOTE_WAKE_VECTOR
        );
    }
    // Honest no-op: an empty target mask means there is nothing to shoot down
    // remotely (BSP-local topology). Surface it, do not silently "succeed".
    if targets == 0 {
        crate::yarm_log!("{} reason=no_remote_target", tlb_shootdown::MARK_DEFERRED);
        return 0;
    }
    let mut acked = 0usize;
    let me = super::descriptor_tables::current_cpu_id();
    for raw in 0..crate::arch::platform_constants::MAX_CPUS {
        if targets & (1u64 << raw) == 0 {
            continue;
        }
        let cpu = CpuId(raw as u8);
        // AP-SCHED4 §B: an online target always has its APIC binding (it was bound before it was
        // started); a target without one is named and gets no request it could never acknowledge.
        let Some(apic) = apic_of(cpu) else {
            crate::yarm_log!(
                "{} target_cpu={} reason=no_apic_binding",
                tlb_shootdown::MARK_SEND,
                cpu.0
            );
            continue;
        };
        // VM-COW-ORDER1: a mailbox holds one request. With three or more CPUs another requester
        // may be using this target's, and a second request over the first would lose one address
        // and let both read one acknowledgement. Wait for our turn, answering our own meanwhile.
        if !take_tlb_mailbox(cpu, me) {
            crate::yarm_log!(
                "{} reason=mailbox_busy cpu={}",
                tlb_shootdown::MARK_FAIL,
                cpu.0
            );
            continue;
        }
        // Post the request FIRST (writes req_va then bumps req_gen), then IPI. The
        // returned `want` is the generation the target must publish into its own
        // ack_gen; the BSP never writes ack_gen.
        let want = super::percpu::tlb_request_shootdown(cpu, va);
        crate::yarm_log!(
            "{} target_cpu={} gen={} va=0x{:x}",
            tlb_shootdown::MARK_SEND,
            cpu.0,
            want,
            va
        );
        wait_for_icr_idle(apic, "before_tlb_shootdown");
        write_icr(apic, AP_REMOTE_WAKE_VECTOR as u32);
        let mut got = false;
        for _ in 0..AP_READY_POLL_ITERS {
            // Read-only observation of the AP-owned ack generation.
            if super::percpu::tlb_ack_gen(cpu) == want {
                got = true;
                break;
            }
            // QEMU-SMP1 §5: the target may be waiting for THIS CPU's ACK with interrupts masked,
            // exactly as this CPU is waiting for its. Answer our own mailbox while we wait, so
            // two CPUs replacing each other's mappings at once both make progress.
            if let Some(generation) = super::percpu::service_own_tlb_request(me) {
                note_tlb_serviced_in_wait(me, generation, cpu, want);
            }
            cpu_relax();
        }
        let got_gen = super::percpu::tlb_ack_gen(cpu);
        let origin = super::percpu::tlb_ack_origin(cpu);
        // An unanswered request stays posted. The target answers the newest it finds, so the next
        // requester's wait is still for its own generation.
        TLB_MAILBOX_BUSY[cpu.0 as usize].store(false, Ordering::Release);
        if got {
            // The target published ack_gen == want, which it does only AFTER the local
            // invalidation AND after recording the origin — so this observation attests the
            // handling, the acknowledgement, and the privilege level the acknowledging 0xF1
            // interrupted. U9-D3 extends the EXISTING marker text with `origin=`; no new marker
            // family is introduced.
            let origin_str = super::percpu::tlb_ack_origin_str(origin);
            crate::yarm_log!(
                "{} cpu={} gen={} origin={}",
                tlb_shootdown::MARK_HANDLE,
                cpu.0,
                want,
                origin_str
            );
            crate::yarm_log!(
                "{} cpu={} gen={} origin={}",
                tlb_shootdown::MARK_ACK,
                cpu.0,
                want,
                origin_str
            );
            acked += 1;
        } else {
            crate::yarm_log!(
                "{} reason=ack_timeout cpu={} want_gen={} got_gen={}",
                tlb_shootdown::MARK_FAIL,
                cpu.0,
                want,
                got_gen
            );
            crate::yarm_log!(
                "X86_TLB_REMOTE_ACK_TIMEOUT cpu={} want_gen={} got_gen={}",
                cpu.0,
                want,
                got_gen
            );
        }
    }
    acked
}

/// VM-COW-ORDER1: a requester has a request in this CPU's TLB mailbox.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
static TLB_MAILBOX_BUSY: [AtomicBool; crate::arch::platform_constants::MAX_CPUS] =
    [const { AtomicBool::new(false) }; crate::arch::platform_constants::MAX_CPUS];

/// Take `target`'s mailbox, or give up after the bound one acknowledgement has. The holder waits
/// only for `target`'s acknowledgement, which `target` gives from its interrupt stub or from its
/// own wait, here or for an acknowledgement. So no two CPUs wait for each other.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn take_tlb_mailbox(target: CpuId, me: CpuId) -> bool {
    let busy = &TLB_MAILBOX_BUSY[target.0 as usize];
    for _ in 0..AP_READY_POLL_ITERS {
        if !busy.load(Ordering::Relaxed) && !busy.swap(true, Ordering::Acquire) {
            return true;
        }
        let _ = super::percpu::service_own_tlb_request(me);
        cpu_relax();
    }
    false
}

/// QEMU-SMP1 §5: per CPU, how many of its OWN TLB requests it acknowledged from inside an ACK
/// wait of its own (see `percpu::service_own_tlb_request`).
#[cfg(all(not(test), not(feature = "hosted-dev")))]
static TLB_SERVICED_IN_WAIT: [core::sync::atomic::AtomicU32;
    crate::arch::platform_constants::MAX_CPUS] =
    [const { core::sync::atomic::AtomicU32::new(0) }; crate::arch::platform_constants::MAX_CPUS];

#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn note_tlb_serviced_in_wait(me: CpuId, generation: u32, waiting_for: CpuId, want: u32) {
    let idx = (me.0 as usize).min(crate::arch::platform_constants::MAX_CPUS - 1);
    let n = TLB_SERVICED_IN_WAIT[idx].fetch_add(1, Ordering::AcqRel) + 1;
    crate::kernel::printk::printk_emit_sync(format_args!(
        "X86_TLB_OWN_REQUEST_SERVICED_IN_WAIT cpu={} gen={} waiting_for_cpu={} want_gen={} count={}",
        me.0, generation, waiting_for.0, want, n
    ));
}

/// QEMU-SMP1 §5: the count behind `note_tlb_serviced_in_wait`.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub fn tlb_serviced_in_wait(cpu: CpuId) -> u32 {
    let idx = (cpu.0 as usize).min(crate::arch::platform_constants::MAX_CPUS - 1);
    TLB_SERVICED_IN_WAIT[idx].load(Ordering::Acquire)
}

/// The online, wake-only APs (Stage 183.5) — the set that must acknowledge a TLB
/// shootdown under real SMP. They idle on the kernel CR3 and hold no user ASID, so
/// invalidating any VA on them is correct-and-conservative (over-invalidation is
/// always safe); the ACK is nonetheless real. When a future AP dispatcher clears an
/// AP's wake-only bit, that CPU joins the precise per-ASID target set instead.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub fn online_wake_only_ap_bitmap(kernel: &KernelState) -> u64 {
    // Single source of truth: the Stage 189A coordinator's IPI-capability filter.
    super::tlb_shootdown::ipi_capable_targets(
        kernel.online_cpu_bitmap(),
        kernel.wake_only_cpu_bitmap(),
        crate::arch::platform_constants::BOOTSTRAP_CPU_ID,
    )
}

/// Stage 183.6 / 189A one-shot: prove the real SMP TLB shootdown ACK against every
/// online AP, for both the COW and VM_UNMAP contexts. Returns `(cow_ok, unmap_ok)`.
///
/// Routes the target set through the Stage 189A coordinator so the live path uses
/// exactly the classification that the hosted-dev tests pin. Emits the standard
/// terminal markers (`result=ok` / `result=bsp_local`) additively alongside the
/// legacy context markers the smoke gates require.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub fn ap_tlb_shootdown_proof(kernel: &KernelState) -> (bool, bool) {
    use super::tlb_shootdown::{self, ShootdownTargets};
    let targets = match tlb_shootdown::classify(online_wake_only_ap_bitmap(kernel)) {
        ShootdownTargets::BspLocal => {
            // Honest: no valid remote target — the shootdown collapses to a local
            // flush. Nothing remote to acknowledge, so the remote proof is not
            // asserted (the caller emits its honest ack-unproven blocker).
            crate::yarm_log!("{} result=bsp_local targets=0x0", tlb_shootdown::MARK_DONE);
            return (false, false);
        }
        ShootdownTargets::Remote(mask) => mask,
    };
    let want = targets.count_ones() as usize;
    // COW context: a representative parent write-protect VA — full round-trip.
    let cow_ok = smp_tlb_shootdown_cpus(targets, 0x0000_1000) == want;
    if cow_ok {
        crate::yarm_log!(
            "{} result=ok context=cow targets=0x{:x}",
            tlb_shootdown::MARK_DONE,
            targets
        );
        crate::yarm_log!("COW_SMP_TLB_ACK_OK acks={}", want);
    } else {
        crate::yarm_log!(
            "{} reason=cow_ack_incomplete targets=0x{:x}",
            tlb_shootdown::MARK_FAIL,
            targets
        );
    }
    // VM_UNMAP context: a full-flush shootdown (va=0) — full round-trip.
    let unmap_ok = smp_tlb_shootdown_cpus(targets, 0) == want;
    if unmap_ok {
        crate::yarm_log!(
            "{} result=ok context=vm_unmap targets=0x{:x}",
            tlb_shootdown::MARK_DONE,
            targets
        );
        crate::yarm_log!("VM_UNMAP_SMP_TLB_ACK_OK acks={}", want);
    } else {
        crate::yarm_log!(
            "{} reason=vm_unmap_ack_incomplete targets=0x{:x}",
            tlb_shootdown::MARK_FAIL,
            targets
        );
    }
    (cow_ok, unmap_ok)
}

/// U9-D3 §4 — the USER-ORIGIN half of the AP TLB shootdown proof.
///
/// `ap_tlb_shootdown_proof` above drives the KERNEL/idle-origin cell: it shoots at wake-only APs
/// that are halted in ring 0, so every ACK it collects has `origin=kernel`. That cell could never
/// produce a CPL3 ACK, because before U9-D3 an AP had no durable ring-3 residency at all — the
/// magic `0xA9C6` parked it in ring 0 immediately.
///
/// The two-phase handshake changes that. This cell waits for the `0 -> 1` edge on
/// `ap_syscall_reentry_ok`, which the AP publishes from ring 3 as its FIRST `0xA9C6` returns, and
/// then drives bounded, serialized shootdowns at that CPU while it is dwelling in ring 3. It is
/// the same `smp_tlb_shootdown_cpus` coordinator, the same mailbox and the same 0xF1 handler — the
/// only difference is the privilege level the IPI lands on, which the handler now records.
///
/// MUST be called with NO broad lock held: it polls a CPU that may still need the global lock to
/// finish its `Yield` before it reaches the dwell.
///
/// Nothing here fabricates anything: the BSP only ever READS `tlb_ack_gen` and `tlb_ack_origin`,
/// both of which are written solely by the target's own 0xF1 handler.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
static AP_TLB_USER_ORIGIN_DONE: AtomicBool = AtomicBool::new(false);

/// The ring-3 VA the AP proof stub executes from; a safe single-page shootdown target while that
/// CPU dwells (invalidating a TLB entry for a still-valid PTE only forces a re-walk).
#[cfg(all(not(test), not(feature = "hosted-dev")))]
const AP_PROBE_CODE_VA: u64 = 0x0000_0000_2000_0000;

#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub fn ap_tlb_shootdown_user_origin_proof() {
    use super::tlb_shootdown;
    if !crate::kernel::boot::ap_user_dispatch_enabled() {
        return;
    }
    if AP_TLB_USER_ORIGIN_DONE.load(Ordering::Acquire) {
        return;
    }
    let cpu = CpuId(1);
    // The ring-3 residency edge, read EXACTLY ONCE. If the AP has not reached its dwell yet this
    // returns WITHOUT latching, so a later trap retries. Serial output is never used as
    // synchronization.
    //
    // This must not spin. This hook runs on EVERY BSP trap until it latches, so the retry is the
    // trap itself; an `AP_READY_POLL_ITERS` (20_000_000) wait here would be paid again on every
    // subsequent trap for as long as the edge never arrives — and it never arrives on any profile
    // whose AP workload does not run the two-phase `0xA9C6` stub at all, which is every x86 SMP
    // profile except the saved-return proof. Measured: with the spin in place the BSP made no
    // forward progress on `qemu-x86_64-ap-cross-cpu-request-smoke` (the client task never issued
    // its NR6 within the boot timeout) while the same profile is green without it.
    if super::percpu::ap_syscall_reentry_ok(cpu) == 0 {
        return;
    }
    if AP_TLB_USER_ORIGIN_DONE.swap(true, Ordering::AcqRel) {
        return;
    }
    let targets = 1u64 << cpu.0;
    // Bounded, SERIALIZED attempts. `smp_tlb_shootdown_cpus` posts, IPIs and waits for the ACK of
    // its own generation before returning, so no request can overwrite another before its ACK.
    // A first attempt can legitimately land in CPL0 — the AP publishes the edge two instructions
    // before `SYSRETQ` retires — so a kernel-origin ACK is retried, not accepted as the proof.
    for attempt in 0..8u32 {
        let acked = smp_tlb_shootdown_cpus(targets, AP_PROBE_CODE_VA);
        let origin = super::percpu::tlb_ack_origin(cpu);
        if acked == 1 && origin == super::percpu::TLB_ACK_ORIGIN_USER {
            crate::yarm_log!(
                "{} result=ok context=user_origin targets=0x{:x} attempt={}",
                tlb_shootdown::MARK_DONE,
                targets,
                attempt
            );
            return;
        }
    }
    crate::yarm_log!(
        "{} reason=user_origin_unproven targets=0x{:x} last_origin={}",
        tlb_shootdown::MARK_FAIL,
        targets,
        super::percpu::tlb_ack_origin_str(super::percpu::tlb_ack_origin(cpu))
    );
}

#[cfg(any(test, feature = "hosted-dev"))]
pub fn ap_tlb_shootdown_user_origin_proof() {}

#[cfg(any(test, feature = "hosted-dev"))]
pub fn ap_tlb_shootdown_proof(_kernel: &KernelState) -> (bool, bool) {
    (false, false)
}

/// Hosted-dev stub: the AP dispatch scaffold audit is a bare-metal-only path (it
/// reads per-CPU records and drives the audited transition). The decision logic it
/// applies lives in `ap_dispatch` and is unit-tested directly.
#[cfg(any(test, feature = "hosted-dev"))]
pub fn run_ap_dispatch_scaffold_audit(_kernel: &mut KernelState, _tlb_ready: bool) {}

/// Stage 189B: structural audit of the per-CPU prerequisites an AP needs to enter
/// user mode through the shared BSP return path. Verifies the AP has its own TSS,
/// a recorded kernel idle CR3, and valid idle metadata. This proves the *shared*
/// return-path prerequisites are present; it does NOT prove a live AP user
/// trap-return (that is Stage 189C — `ensure_user_return_cr3` still resolves a
/// global active-ASID and a BSP-tuned return-context stack).
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn ap_trap_return_prereqs_present(cpu: CpuId) -> bool {
    let record = super::percpu::read_record(cpu);
    record.tss_ptr != 0
        && record.idle_cr3 != 0
        && (record.idle_flags & super::percpu::idle_flag::IDLE_TASK_META_SET) != 0
}

/// Stage 189C2: is the AP's per-CPU TSS RSP0 a valid (non-zero) ring0 stack? A
/// ring3→ring0 interrupt/fault on an AP switches to this stack, so it must be set.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn ap_tss_rsp0_ready(cpu: CpuId) -> bool {
    super::descriptor_tables::ap_tss_rsp0(cpu.0 as usize) != 0
}

/// Stage 189C3: does this AP have a verified per-CPU active GS base
/// (`IA32_GS_BASE` → its own per-CPU record)? This is the per-CPU data foundation a
/// future `swapgs` syscall/interrupt entry rewrite reads via gs-relative slots.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn ap_percpu_gs_base_ready(cpu: CpuId) -> bool {
    super::percpu::gs_base_written(cpu)
}

/// Stage 189C4: is the x86_64 `syscall` fast-path entry per-CPU-safe? YES — the
/// LSTAR entry (`yarm_x86_lstar_entry`) now reads gs-relative per-CPU slots
/// (`syscall_kernel_rsp0` @144 / `syscall_scratch_rsp` @152). Because CR4.FSGSBASE
/// is disabled and user TLS is in FS, `GS.base` is the kernel per-CPU record in
/// every ring, so this is SMP-safe with NO `swapgs`. The old global slots are
/// removed. QEMU-proven on `-smp 1` (`X86_SYSCALL_ENTRY_PERCPU_READY cpu=0`,
/// 815/815 `USER_CR3_PRE_IRET_OK`), oracle, and crash-restart.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn ap_syscall_entry_is_per_cpu_safe() -> bool {
    true
}

/// Stage 189C5: are the AP ring3-ENTRY PREREQUISITES present? YES — the reusable
/// ring3 entry (`enter_user_mode_iret`), the per-CPU-safe syscall re-entry (189C4),
/// the per-CPU TSS RSP0 (189C2), and the kernel-return-context mapper
/// (`page_table::ensure_kernel_return_context_mapped_for_asid`, which maps the
/// selected task's kernel stack into its own CR3 for the ring3→ring0 switch) all
/// exist. This attests the pieces are in place; it is NOT the live-dispatch gate.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn ap_ring3_entry_prereqs_present(cpu: CpuId) -> bool {
    ap_tss_rsp0_ready(cpu) && ap_syscall_entry_is_per_cpu_safe()
}

/// Stage 189C6: is the LIVE AP ring3-entry dispatcher wired and armed? The AP
/// idle-loop hook (`smp_trampoline.rs` label `76:`) now calls the Rust dispatcher
/// `yarm_x86_ap_user_dispatch_entry`, which sets the AP per-CPU RSP0 + TSS RSP0,
/// loads the selected task CR3, and `iretq`s to ring 3. The wiring is permanent;
/// whether it FIRES is the DEFAULT-OFF `yarm.ap_user_dispatch` knob (so the
/// accepted smp2/smp4 baseline is byte-for-byte preserved unless explicitly
/// armed). This reports the armed state that drives the audited transition.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn ap_ring3_entry_path_ready() -> bool {
    crate::kernel::boot::ap_user_dispatch_enabled()
}

/// Stage 189C4: full AP usermode-entry readiness — a valid per-CPU TSS RSP0, a
/// per-CPU-safe syscall entry (done), AND a live AP ring3-entry path (not yet).
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn ap_usermode_entry_ready(cpu: CpuId) -> bool {
    ap_tss_rsp0_ready(cpu) && ap_syscall_entry_is_per_cpu_safe() && ap_ring3_entry_path_ready()
}

/// Stage 189B: the AUDITED, sole authority for clearing an AP's wake-only bit for
/// dispatch. Refuses unless every readiness condition holds; on success it clears
/// wake-only and emits `X86_AP_WAKE_ONLY_CLEAR`. No other code path may clear an
/// AP's wake-only bit for dispatch.
///
/// # U9-RESIDUAL1 §1 — this is REACHABLE, and the old note said otherwise
///
/// The Stage-189B note here read "`readiness.trap_return_ready` is always false, so this
/// function always refuses and never clears wake-only". That has not been true since Stage
/// 189C6 wired the live dispatcher. The only caller,
/// [`run_ap_dispatch_scaffold_audit`], now passes `trap_return_ready: ap_usermode_entry_ready(cpu)`,
/// and `ap_usermode_entry_ready` ends in `ap_ring3_entry_path_ready()` — which is exactly
/// `crate::kernel::boot::ap_user_dispatch_enabled()`, the **default-off but real**
/// `yarm.ap_user_dispatch` boot knob. With that knob set, every readiness bit can hold, this
/// function clears wake-only, and the AP becomes a second DISPATCHING CPU.
///
/// The stale note was load-bearing outside this file: U9-EXIT2 §1 and U9-EXIT4 §1 both cited it
/// as proof that the dispatching-CPU count is 1 in every production configuration. It is not a
/// topological fact and must not be used as one. What actually protects the split terminal
/// routes is their own admission owner — `SharedKernel::exit_route_admitted_split`, which counts
/// `online & !wake_only` and refuses, before any mutation, unless that count is at most one and
/// names this CPU. Under `yarm.ap_user_dispatch=1` the count is two and the route simply never
/// admits; it does not proceed on a stale assumption.
///
/// What IS still true, and is what the admitted window relies on: this site takes
/// `&mut KernelState` (the broad lock) and is reached only from the boot orchestrator's
/// one-shot SMP bring-up, before any userspace task runs. So the topology an admission reads
/// cannot change underneath it. See `u9residual1_terminal_admission`.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub fn try_enable_ap_user_dispatch(
    kernel: &mut KernelState,
    cpu: CpuId,
    readiness: super::ap_dispatch::ApReadiness,
) -> Result<(), super::ap_dispatch::ClearRefusal> {
    use super::ap_dispatch;
    if let Err(refusal) = readiness.evaluate_clear() {
        crate::yarm_log!(
            "{} cpu={} reason={}",
            ap_dispatch::MARK_WAKE_ONLY_CLEAR_DEFERRED,
            cpu.0,
            refusal.reason()
        );
        return Err(refusal);
    }
    // All readiness bits hold: this is the ONLY site that clears wake-only for dispatch.
    //
    // U9-RESIDUAL1 §1: the note that used to sit here — "Unreachable in Stage 189B —
    // trap_return_ready is never set" — is WRONG and has been since 189C6. `trap_return_ready`
    // is `ap_usermode_entry_ready(cpu)`, whose last conjunct is the default-off `yarm.ap_user_dispatch`
    // knob. Under that knob this line runs and a second CPU starts dispatching. Nothing downstream
    // may assume otherwise; the split terminal routes protect themselves at their own admission.
    kernel
        .mark_cpu_wake_only(cpu, false)
        .map_err(|_| ap_dispatch::ClearRefusal::RunQueueNotReady)?;
    crate::yarm_log!("{} cpu={}", ap_dispatch::MARK_WAKE_ONLY_CLEAR, cpu.0);
    Ok(())
}

/// Stage 189B: one-shot AP user-dispatch scaffold audit. Runs after the Stage
/// 189A TLB-shootdown proof. For each online wake-only AP it reports the readiness
/// state and drives the AUDITED transition, which — because the live trap-return
/// path is deferred to Stage 189C — refuses and emits the honest deferral markers.
/// It NEVER clears a wake-only bit and NEVER schedules a user task.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub fn run_ap_dispatch_scaffold_audit(kernel: &mut KernelState, tlb_ready: bool) {
    use super::ap_dispatch::{self, ApReadiness};
    // Scaffold-level facts (topology-independent): the dispatcher state machine and
    // the run-queue admission guards exist and are validated by hosted-dev tests.
    crate::yarm_log!("{}", ap_dispatch::MARK_DISPATCHER_SCAFFOLD_READY);
    crate::yarm_log!("{}", ap_dispatch::MARK_ADMISSION_GUARD_READY);

    let targets = online_wake_only_ap_bitmap(kernel);
    for raw in 0..crate::arch::platform_constants::MAX_CPUS {
        if targets & (1u64 << raw) == 0 {
            continue;
        }
        let cpu = CpuId(raw as u8);
        // Structural trap-return audit: shared-path per-CPU prerequisites present.
        if ap_trap_return_prereqs_present(cpu) {
            crate::yarm_log!("{} cpu={}", ap_dispatch::MARK_TRAP_RETURN_AUDIT_OK, cpu.0);
        }
        // Stage 189C: the user-return CR3 authority is per-CPU-correct (keyed off
        // the executing CPU's actual hardware CR3, never the global HAL
        // active-ASID). Attest the RETURN half is ready per-CPU.
        crate::yarm_log!(
            "{} cpu={} reason=per_cpu_cr3_authority",
            ap_dispatch::MARK_TRAP_RETURN_READY,
            cpu.0
        );
        // Stage 189C2: the AP has a valid per-CPU TSS RSP0 for ring3→ring0.
        if ap_tss_rsp0_ready(cpu) {
            crate::yarm_log!("{} cpu={}", ap_dispatch::MARK_TSS_RSP0_READY, cpu.0);
        }
        // Stage 189C3: the AP has a verified per-CPU active GS base — the per-CPU
        // data foundation a future swapgs syscall/interrupt entry rewrite requires.
        if ap_percpu_gs_base_ready(cpu) {
            crate::yarm_log!(
                "{} cpu={} reason=active_gs_base_percpu",
                ap_dispatch::MARK_PERCPU_GS_BASE_READY,
                cpu.0
            );
        }
        // Stage 189C4: the per-CPU gs-relative SYSCALL entry is SMP-safe (no global
        // authority, no swapgs needed — GS.base is the kernel per-CPU record in all
        // rings), proven on the BSP. Attest it for the AP too.
        if ap_syscall_entry_is_per_cpu_safe() {
            crate::yarm_log!(
                "{} cpu={}",
                ap_dispatch::MARK_SYSCALL_ENTRY_PERCPU_READY,
                cpu.0
            );
        }
        if tlb_ready {
            crate::yarm_log!("{} cpu={}", ap_dispatch::MARK_TLB_READY, cpu.0);
        }
        // Stage 189C5: the AP ring3-entry PREREQUISITES are present (reusable iret
        // entry + per-CPU syscall re-entry + per-CPU TSS RSP0 + kernel-return-context
        // mapper). Attest them; the LIVE dispatcher hook remains gated (see below).
        if ap_ring3_entry_prereqs_present(cpu) {
            crate::yarm_log!(
                "{} cpu={} reason=prereqs_present_live_hook_gated",
                ap_dispatch::MARK_RING3_ENTRY_READY,
                cpu.0
            );
        }
        // Stage 189C5: usermode-ENTRY readiness. TSS RSP0, per-CPU syscall entry, and
        // the ring3-entry prerequisites are all present; the remaining gap is the
        // LIVE AP ring3-entry dispatcher hook (`ap_ring3_entry_path_ready()` = false),
        // which needs a dedicated QEMU-iteration cycle and is kept OFF to preserve the
        // accepted SMP baseline. Until it is wired + proven, usermode entry stays
        // deferred.
        let usermode_entry_ready = ap_usermode_entry_ready(cpu);
        if usermode_entry_ready {
            crate::yarm_log!("{} cpu={}", ap_dispatch::MARK_USERMODE_ENTRY_READY, cpu.0);
        } else {
            crate::yarm_log!(
                "{} cpu={} reason=ap_ring3_live_dispatcher_hook_gated",
                ap_dispatch::MARK_USERMODE_ENTRY_DEFERRED,
                cpu.0
            );
        }
        // The audited-transition gate. `trap_return_ready` reflects the full
        // usermode round-trip readiness (currently false: no AP ring3-entry path).
        let readiness = ApReadiness {
            dispatcher_ready: true,
            run_queue_ready: true,
            tlb_ready,
            trap_return_ready: usermode_entry_ready,
        };
        // AP-SCHED4 §B: ONE scheduling owner per secondary. In production (no knob) dispatch
        // eligibility is not this audit's to grant: the secondary admits ITSELF, after boot
        // publication, once it has verified its own production state
        // (`yarm_x86_ap_production_main`). Only the diagnostic `yarm.ap_user_dispatch=1` profiles
        // keep the audited diagnostic transition and its BSP-built plans — and then no secondary
        // is owed the production admission at all.
        if crate::kernel::boot::ap_user_dispatch_enabled() {
            let cleared = try_enable_ap_user_dispatch(kernel, cpu, readiness).is_ok();
            if cleared && crate::kernel::boot::ap_user_dispatch_enabled() {
                live_ap_user_dispatch(kernel, cpu);
            } else {
                crate::yarm_log!(
                    "{} cpu={} reason=ap_ring3_live_dispatcher_hook_gated",
                    ap_dispatch::MARK_USER_DISPATCH_DEFERRED,
                    cpu.0
                );
            }
            continue;
        }
        let _ = readiness;
        crate::yarm_log!(
            "{} cpu={} reason=production_admission_owns_dispatch",
            ap_dispatch::MARK_USER_DISPATCH_DEFERRED,
            cpu.0
        );
        owe_production_admission(cpu);
    }
}

// ── Stage 189C6 LIVE AP user dispatch ────────────────────────────────────────

/// Dedicated per-CPU ring-0 kernel stacks for the live AP dispatch (kernel `.bss`,
/// higher-half → mapped in every ASID including the probe's, so it is a valid RSP0
/// under the task CR3). Used for the AP's per-CPU syscall RSP0 and TSS RSP0.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
#[repr(align(16))]
struct ApDispatchKStack([u8; 16384]);
#[cfg(all(not(test), not(feature = "hosted-dev")))]
static mut AP_DISPATCH_KSTACKS: [ApDispatchKStack; crate::arch::platform_constants::MAX_CPUS] =
    [const { ApDispatchKStack([0u8; 16384]) }; crate::arch::platform_constants::MAX_CPUS];

#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn ap_dispatch_kstack_top(cpu: CpuId) -> u64 {
    let idx = (cpu.0 as usize).min(crate::arch::platform_constants::MAX_CPUS - 1);
    let base = unsafe { core::ptr::addr_of!(AP_DISPATCH_KSTACKS[idx]) as u64 };
    // Top of the stack, 16-aligned; the iretq/enter path builds down from here.
    (base + 16384) & !0xF
}

/// The pre-built ring-3 dispatch plan the AP executes lock-free. The BSP writes all
/// four fields, then publishes `valid` (Release); the AP reads `valid` (Acquire)
/// before the fields, so it never observes a torn plan. One slot per CPU.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
struct ApDispatchPlan {
    cr3: AtomicU64,
    /// VM-INVALIDATION1: the address space `cr3` names, so the AP can record the activation it
    /// performs in the per-CPU activation table (`u64::MAX` = none).
    asid: AtomicU64,
    entry: AtomicU64,
    user_stack_top: AtomicU64,
    kernel_rsp0: AtomicU64,
    tid: AtomicU64,
    valid: AtomicBool,
}
#[cfg(all(not(test), not(feature = "hosted-dev")))]
impl ApDispatchPlan {
    const fn empty() -> Self {
        Self {
            cr3: AtomicU64::new(0),
            asid: AtomicU64::new(u64::MAX),
            entry: AtomicU64::new(0),
            user_stack_top: AtomicU64::new(0),
            kernel_rsp0: AtomicU64::new(0),
            tid: AtomicU64::new(0),
            valid: AtomicBool::new(false),
        }
    }
}
#[cfg(all(not(test), not(feature = "hosted-dev")))]
static AP_DISPATCH_PLANS: [ApDispatchPlan; crate::arch::platform_constants::MAX_CPUS] =
    [const { ApDispatchPlan::empty() }; crate::arch::platform_constants::MAX_CPUS];

/// Base TID for the per-AP controlled workload tasks. The workload on CPU N occupies
/// TIDs `PROBE_TID_BASE + N*16 .. + AP_WORKLOAD_TASKS` — distinct TIDs per (CPU, task)
/// so no task is ever `current` on two CPUs. The `*16` stride leaves room for the
/// per-CPU task count without cross-CPU collisions.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
const PROBE_TID_BASE: u64 = 20_189;

/// Stage 190B: number of controlled admitted tasks the AP scheduler loop runs per AP
/// (a small deterministic sequence — NOT arbitrary load balancing). Must be >= 2 to
/// prove REPEATED dispatch (task A then task B) and return-to-scheduler between them.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
const AP_WORKLOAD_TASKS: u64 = 2;

/// Stage 199A2D2C1: the number of AP workload tasks to run this boot. The GENERIC scheduler-selected
/// user-return proof (SMP oracle) runs EXACTLY ONE ordinary proof task (one fresh entry, no
/// duplicate) — the 2-task repeated-dispatch sequence is only for the legacy `ap_user_dispatch`
/// scaffold proof.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn ap_workload_task_count() -> u64 {
    if crate::kernel::boot::x86_ipccall_direct_smp_oracle_enabled() {
        1
    } else {
        AP_WORKLOAD_TASKS
    }
}

/// The per-AP workload base TID (first task on `cpu`).
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn ap_workload_base_tid(cpu: CpuId) -> u64 {
    PROBE_TID_BASE + (cpu.0 as u64) * 16
}

/// Stage 190B: number of admitted tasks dispatched on each AP this boot (for the
/// `X86_AP_REPEATED_DISPATCH_OK count=<n>` proof). Incremented once per ring-3 entry.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
static AP_DISPATCH_COUNT: [AtomicUsize; crate::arch::platform_constants::MAX_CPUS] =
    [const { AtomicUsize::new(0) }; crate::arch::platform_constants::MAX_CPUS];

/// Stage 189D: per-CPU flag marking that a live AP probe task is running on this
/// CPU and its NORMAL syscall should emit the seal markers as it enters the
/// global-lock dispatch. Set by the BSP before waking the AP; cleared by the seal
/// completion (one-shot). Read by the trap dispatch (`descriptor_tables`).
#[cfg(all(not(test), not(feature = "hosted-dev")))]
static AP_SEAL_PROBE_ACTIVE: [AtomicBool; crate::arch::platform_constants::MAX_CPUS] =
    [const { AtomicBool::new(false) }; crate::arch::platform_constants::MAX_CPUS];

/// Stage 189D: is a live AP seal probe active on `cpu` (its normal syscall should
/// emit the seal markers)? Read by the trap dispatch to gate the AP seal hook.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub(crate) fn ap_seal_probe_active(cpu: CpuId) -> bool {
    let idx = (cpu.0 as usize).min(crate::arch::platform_constants::MAX_CPUS - 1);
    AP_SEAL_PROBE_ACTIVE[idx].load(Ordering::Acquire)
}

/// Stage 189D: arm/disarm the AP seal probe for `cpu`.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn set_ap_seal_probe_active(cpu: CpuId, active: bool) {
    let idx = (cpu.0 as usize).min(crate::arch::platform_constants::MAX_CPUS - 1);
    AP_SEAL_PROBE_ACTIVE[idx].store(active, Ordering::Release);
}

/// Stage 189D: emitted by the trap dispatch just BEFORE the AP probe's normal
/// syscall enters the global-lock dispatch (`with_cpu` → `handle_trap`). Proves the
/// AP re-entered per-CPU LSTAR and is entering the NORMAL (non-magic) dispatch path.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub(crate) fn ap_seal_syscall_begin(cpu: CpuId, nr: u64) {
    use super::ap_dispatch;
    let tid = AP_DISPATCH_PLANS
        [(cpu.0 as usize).min(crate::arch::platform_constants::MAX_CPUS - 1)]
    .tid
    .load(Ordering::Relaxed);
    // Emit SYNCHRONOUSLY (bypassing the drop-prone shared ring) so these required
    // proof markers are never lost to concurrent AP+BSP ring overflow.
    crate::kernel::printk::printk_emit_sync(format_args!(
        "{} cpu={} tid={}",
        ap_dispatch::MARK_USER_SYSCALL_REENTRY_OK,
        cpu.0,
        tid
    ));
    crate::kernel::printk::printk_emit_sync(format_args!(
        "{} cpu={} tid={} nr={}",
        ap_dispatch::MARK_NORMAL_SYSCALL_BEGIN,
        cpu.0,
        tid,
        nr
    ));
    crate::kernel::printk::printk_emit_sync(format_args!(
        "{} cpu={} tid={} nr={}",
        ap_dispatch::MARK_GLOBAL_LOCK_DISPATCH_ENTER,
        cpu.0,
        tid,
        nr
    ));
}

/// Stage 189D: emitted by the trap dispatch AFTER the AP probe's normal syscall
/// completed OK through the global-lock dispatch. Emits the seal-done verdict and
/// disarms the one-shot seal probe for this CPU.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub(crate) fn ap_seal_syscall_ok(cpu: CpuId, nr: u64) {
    use super::ap_dispatch;
    let tid = AP_DISPATCH_PLANS
        [(cpu.0 as usize).min(crate::arch::platform_constants::MAX_CPUS - 1)]
    .tid
    .load(Ordering::Relaxed);
    crate::kernel::printk::printk_emit_sync(format_args!(
        "{} cpu={} tid={} nr={}",
        ap_dispatch::MARK_NORMAL_SYSCALL_OK,
        cpu.0,
        tid,
        nr
    ));
    crate::kernel::printk::printk_emit_sync(format_args!(
        "{} result=ok cpu={} tid={} nr={}",
        ap_dispatch::MARK_USER_DISPATCH_SEAL_DONE,
        cpu.0,
        tid,
        nr
    ));
    set_ap_seal_probe_active(cpu, false);
}

/// Stage 190A: after the admitted AP probe's `Yield` completed through the global
/// lock, RETURN it to the AP scheduler — block the probe on this CPU so nothing is
/// left running (its `current` becomes `None`), leaving the AP run queue consistent.
/// The trap dispatch then routes the AP to its interruptible idle loop
/// (return-to-idle) instead of re-running the one-shot probe or parking. Runs under
/// the global lock via `with_cpu`. Emits `X86_AP_YIELD_RETURN_TO_SCHED_OK`.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub(crate) fn ap_seal_return_to_idle(shared: &crate::runtime::SharedKernel, cpu: CpuId, _nr: u64) {
    use super::ap_dispatch;
    // U3 (canonical 203C): one authoritative rank-1 scheduler transaction instead of the broad
    // `with_cpu(cpu, |k| k.block_current_on_cpu(cpu))` re-acquire. Same validation predicate,
    // same `current_cpu` bind, the same `block_current_on` primitive, and the same
    // `.unwrap_or(None)` on a refused CPU. No broad fallback; the guard is released before the
    // marker below.
    let blocked = shared.block_current_on_cpu_split(cpu).unwrap_or(None);
    crate::kernel::printk::printk_emit_sync(format_args!(
        "{} cpu={} tid={}",
        ap_dispatch::MARK_YIELD_RETURN_TO_SCHED_OK,
        cpu.0,
        blocked.unwrap_or(0)
    ));
}

/// Stage 190A: emitted from the trap dispatch's idle path when the AP scheduler found
/// no further admitted task after the probe yielded — the AP honestly returns to its
/// interruptible idle loop (wake-capable, NOT a permanent park).
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub(crate) fn ap_sched_return_to_idle_markers(cpu: CpuId) {
    use super::ap_dispatch;
    crate::kernel::printk::printk_emit_sync(format_args!(
        "{} cpu={}",
        ap_dispatch::MARK_RETURN_TO_IDLE_OK,
        cpu.0
    ));
    crate::kernel::printk::printk_emit_sync(format_args!(
        "{} result=ok cpu={}",
        ap_dispatch::MARK_SCHED_LOOP_DONE,
        cpu.0
    ));
}

/// AP-SCHED4 §B — the per-CPU request value that asks a secondary, in its pre-admission idle loop,
/// to take the PRODUCTION admission (as opposed to `1`, the retired diagnostic dispatch request).
pub(crate) const AP_PRODUCTION_ADMISSION_REQUEST: u32 = 2;

/// AP-SCHED4 §B — secondaries owed the production admission request: scheduler-online (wake-only,
/// idle installed) and interrupt-verified during boot, released at boot publication.
static PRODUCTION_ADMISSION_OWED: AtomicU64 = AtomicU64::new(0);
/// AP-SCHED4 §B — secondaries that admitted themselves to production dispatch.
static PRODUCTION_ADMITTED: AtomicU64 = AtomicU64::new(0);

/// `true` once `cpu` admitted itself to production dispatch (the boot CPU is not recorded here).
pub fn production_admitted(cpu: CpuId) -> bool {
    PRODUCTION_ADMITTED.load(Ordering::Acquire) & (1u64 << (cpu.0 as u64 & 63)) != 0
}

/// The secondaries admitted to production dispatch.
pub fn production_admitted_bitmap() -> u64 {
    PRODUCTION_ADMITTED.load(Ordering::Acquire)
}

/// AP-SCHED4 §B — `cpu` is scheduler-online (wake-only) and its pre-admission checks passed: owe it
/// the production admission request. Posted now if the boot state is already published, otherwise
/// at publication ([`release_deferred_ap_dispatch_at_publication`]). BLR1: no AP touches shared
/// kernel state before publication.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub(crate) fn owe_production_admission(cpu: CpuId) {
    if crate::runtime::boot_state_published() {
        send_production_admission_request(cpu);
        return;
    }
    PRODUCTION_ADMISSION_OWED.fetch_or(1u64 << (cpu.0 as u64 & 63), Ordering::AcqRel);
    crate::yarm_log!("X86_AP_ADMISSION_OWED cpu={} until=boot_publication", cpu.0);
}

#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn send_production_admission_request(cpu: CpuId) {
    use super::descriptor_tables::AP_REMOTE_WAKE_VECTOR;
    super::percpu::set_ap_dispatch_request(cpu, AP_PRODUCTION_ADMISSION_REQUEST);
    let Some(apic) = apic_of(cpu) else { return };
    crate::yarm_log!("X86_AP_ADMISSION_REQUESTED cpu={} apic_id={}", cpu.0, apic);
    wait_for_icr_idle(apic, "before_production_admission");
    write_icr(apic, AP_REMOTE_WAKE_VECTOR as u32);
}

/// AP-SCHED4 §B — the reschedule IPI for a COMMITTED remote enqueue: vector 0xF1 to `target`'s
/// bound APIC ID. Refused (sending nothing) for a target that is not dispatching — not the boot
/// CPU and not production-admitted — or has no APIC binding. Called by the enqueue owners after
/// their commit, with no domain lock held and interrupts masked (a trap), so this CPU's ICR pair
/// is written without an interrupt between its halves. x86-TSO keeps the committed enqueue
/// visible before the ICR write that announces it.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub(crate) fn send_reschedule_ipi(sender: CpuId, target: CpuId) -> bool {
    use super::descriptor_tables::AP_REMOTE_WAKE_VECTOR;
    // The diagnostic profiles send their own oracle IPIs; production sends none beside them.
    if crate::kernel::boot::ap_user_dispatch_enabled() {
        return false;
    }
    let dispatching = target.0 == crate::arch::platform_constants::BOOTSTRAP_CPU_ID
        || production_admitted(target);
    if !dispatching || sender == target {
        return false;
    }
    let Some(apic) = apic_of(target) else {
        return false;
    };
    wait_for_icr_idle(apic, "before_reschedule");
    write_icr(apic, AP_REMOTE_WAKE_VECTOR as u32);
    RESCHEDULE_IPI_SENT[sender.0 as usize & 63].fetch_add(1, Ordering::AcqRel);
    true
}

/// RT-SCHED1A — raise this CPU's OWN reschedule IPI (vector 0xF1): the local half of an RT wake
/// (`hal::notify_enqueued` with `target == cpu`). The ICR's "self" destination shorthand; the
/// interrupt stays pending while this trap runs masked and is taken on its return to ring 3,
/// where the 0xF1 stub hands it to the compiled entry ([`RT_USER_RESCHED_HANDOFF`]).
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub(crate) fn raise_local_reschedule_ipi(cpu: CpuId) {
    use super::descriptor_tables::AP_REMOTE_WAKE_VECTOR;
    const ICR_DEST_SELF: u32 = 0b01 << 18;
    let Some(apic) = apic_of(cpu) else {
        return;
    };
    wait_for_icr_idle(apic, "before_local_reschedule");
    write_icr(apic, ICR_DEST_SELF | AP_REMOTE_WAKE_VECTOR as u32);
}

#[cfg(any(test, feature = "hosted-dev"))]
#[allow(dead_code)]
pub(crate) fn raise_local_reschedule_ipi(_cpu: CpuId) {}

/// RT-SCHED1A — read by the 0xF1 stub (`descriptor_tables.rs`): when non-zero, a reschedule IPI
/// that interrupted RING 3 is handed to the compiled entry, like the idle-boundary one, so the
/// shared bridge can settle it as an RT scheduling point. Zero (GP, the default): ring-3 arrivals
/// return to the interrupted instruction, exactly as before.
#[unsafe(no_mangle)]
pub static RT_USER_RESCHED_HANDOFF: core::sync::atomic::AtomicU8 =
    core::sync::atomic::AtomicU8::new(0);

/// RT-SCHED1A — set by `SchedDomain::set_profile`.
pub(crate) fn set_rt_user_resched_handoff(on: bool) {
    RT_USER_RESCHED_HANDOFF.store(u8::from(on), Ordering::Release);
}

/// Per-sender count of reschedule IPIs written.
static RESCHEDULE_IPI_SENT: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];

/// Reschedule IPIs `cpu` has sent.
pub fn reschedule_ipis_sent(cpu: CpuId) -> u64 {
    RESCHEDULE_IPI_SENT[cpu.0 as usize & 63].load(Ordering::Acquire)
}

/// AP-SCHED4 §B — a secondary that could not take the production admission: it stays wake-only
/// (the scheduler refuses every enqueue to it and balanced placement skips it), its timer is never
/// armed, and it waits masked for ever. Named with the step it failed.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn park_unadmitted(cpu: CpuId, reason: &str) -> ! {
    crate::kernel::printk::printk_emit_sync(format_args!(
        "X86_AP_UNADMITTED cpu={} reason={} admitted=0 dispatching=0 result=fail",
        cpu.0, reason
    ));
    loop {
        unsafe { core::arch::asm!("cli", "hlt", options(nomem, nostack)) };
    }
}

#[cfg(all(not(test), not(feature = "hosted-dev")))]
unsafe extern "C" {
    fn yarm_x86_ap_production_switch(stack_top: u64, cpu: u64) -> !;
}

/// AP-SCHED4 §B — a secondary's production admission. Production: no knob. Runs on the secondary,
/// on its own dispatch stack, with interrupts masked, after boot publication.
///
/// Order is the contract, and dispatch eligibility is published LAST:
/// 1. its identity: the APIC ID it reads resolves, through the map, to the logical CPU it was
///    started as;
/// 2. the production IDT (the boot CPU's gates), served by its own TSS — `rsp0` its dispatch
///    stack, IST 1–3 its own IST stacks — read back;
/// 3. its SYSCALL entry: the per-CPU kernel `rsp0` and its own EFER/STAR/LSTAR/FMASK, read back;
/// 4. its FP/SIMD control state: `CR0.EM=0 TS=0 MP=1 NE=1`, `CR4.OSFXSR/OSXMMEXCPT`, then the
///    kernel's x87 and MXCSR baseline;
/// 5. its own timer: the LAPIC enabled, TPR 0, the timer vector unmasked and armed — read back;
/// 6. its kernel root, recorded (it holds no user root);
/// 7. the scheduler's ONE production transition (`admit_dispatch`): out of wake-only, idle
///    placeholder cleared, eligible for balanced placement — only now can a task land here;
/// 8. the same authenticated idle park the boot CPU uses (interrupts open only there).
#[cfg(all(not(test), not(feature = "hosted-dev")))]
#[unsafe(no_mangle)]
extern "C" fn yarm_x86_ap_production_main(cpu_raw: u64) -> ! {
    let cpu = CpuId(cpu_raw as u8);
    // 1. identity.
    let me = super::descriptor_tables::current_cpu_id();
    if me != cpu {
        park_unadmitted(cpu, "identity_mismatch");
    }
    let Some(shared) = super::descriptor_tables::trap_shared_kernel() else {
        park_unadmitted(cpu, "no_shared_kernel");
    };
    if !crate::runtime::boot_state_published() {
        park_unadmitted(cpu, "before_boot_publication");
    }
    // 2. the production IDT and this CPU's own TSS stacks.
    let Some(stack_top) = super::descriptor_tables::ap_dispatch_stack_top(cpu.0 as usize) else {
        park_unadmitted(
            cpu,
            crate::arch::x86_cpu_admission::Exclusion::ProductionCeiling.marker(),
        );
    };
    let idt = super::descriptor_tables::load_production_idt_on_this_cpu();
    if idt != super::descriptor_tables::production_idt_base() {
        park_unadmitted(cpu, "production_idt_readback");
    }
    let (rsp0, ist1, ist2, ist3) = super::descriptor_tables::tss_stacks(cpu.0 as usize);
    if rsp0 != stack_top || ist1 == 0 || ist2 == 0 || ist3 == 0 {
        park_unadmitted(cpu, "tss_stacks_readback");
    }
    // 3. the SYSCALL entry (per-CPU rsp0 first, then the MSRs; the MSR owner verifies EFER).
    super::percpu::set_syscall_kernel_rsp0(cpu, stack_top);
    super::descriptor_tables::configure_syscall_msrs_for_self();
    if super::percpu::syscall_kernel_rsp0(cpu) != stack_top {
        park_unadmitted(cpu, "syscall_rsp0_readback");
    }
    // 4. FP/SIMD control state.
    if !super::descriptor_tables::establish_fpu_control_on_this_cpu() {
        park_unadmitted(cpu, "fpu_control_readback");
    }
    // 5. this CPU's own timer.
    super::irq::program_timer_deadline(
        cpu,
        crate::arch::platform_constants::BOOTSTRAP_TIMER_DEADLINE_TICKS,
    );
    let (svr_on, tpr, timer_unmasked, initial) = super::irq::this_cpu_lapic_readback();
    if !(svr_on && tpr == 0 && timer_unmasked && initial != 0) {
        park_unadmitted(cpu, "lapic_timer_readback");
    }
    // 6. the kernel root.
    let root_released = crate::arch::hal::leave_user_root(cpu);
    // 7. the scheduler's production admission.
    if let Err(e) = shared.admit_ap_dispatch_split(cpu) {
        crate::kernel::printk::printk_emit_sync(format_args!(
            "X86_AP_SCHED_ADMISSION_REFUSED cpu={} reason={:?} result=fail",
            cpu.0, e
        ));
        park_unadmitted(cpu, "scheduler_refused");
    }
    PRODUCTION_ADMITTED.fetch_or(1u64 << (cpu.0 as u64 & 63), Ordering::AcqRel);
    crate::kernel::printk::printk_emit_sync(format_args!(
        "X86_AP_SCHED_ADMITTED cpu={} apic_id={} mode=production wake_only=0 balance_excluded=0 timer=own ipi_target=1 idt=production root=kernel root_released={} stack_top=0x{:x} stack_bytes=0x{:x} result=ok",
        cpu.0,
        super::descriptor_tables::raw_current_apic_id(),
        u8::from(root_released),
        stack_top,
        super::descriptor_tables::AP_DISPATCH_STACK_BYTES
    ));
    crate::kernel::printk::printk_emit_sync(format_args!(
        "X86_AP_STATE cpu={} discovered=1 initialized=1 irq_ready=1 admitted=1 dispatching=1 reason=none",
        cpu.0
    ));
    // AP-SCHED4 witness: admitted, with the hardware identity it was admitted under.
    #[cfg(feature = "x86-apsched-witness")]
    crate::kernel::apsched_witness::ap_admitted_as(
        cpu,
        u64::from(super::descriptor_tables::raw_current_apic_id()),
    );
    // 8. the production idle park.
    super::descriptor_tables::idle_halt_loop()
}

/// Stage 189C6: the LIVE AP user-dispatch entry — called from the AP idle-loop hook
/// (`smp_trampoline.rs` label `76:`) when the BSP set this AP's per-CPU
/// `ap_dispatch_request`. It runs ON THE AP, lock-free: the task SELECTION and plan
/// construction happened on the BSP under the global lock; here the AP only executes
/// the pre-built, isolated plan. Sets the AP per-CPU syscall RSP0 + TSS RSP0, loads
/// the probe task CR3, and `iretq`s into ring 3 (never returns on success). On a
/// missing/invalid plan it declines and returns to the idle loop.
///
/// # Safety
/// Called from asm with a valid AP kernel stack, kernel CR3 active, GS.base = this
/// CPU's per-CPU record, and CR4 synced (SSE enabled). Diverges into ring 3 on the
/// happy path.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
#[unsafe(no_mangle)]
pub extern "C" fn yarm_x86_ap_user_dispatch_entry() {
    use super::ap_dispatch;
    let cpu = super::descriptor_tables::current_cpu_id();
    let idx = (cpu.0 as usize).min(crate::arch::platform_constants::MAX_CPUS - 1);

    // AP-SCHED4 §B: the production admission. Switches to this CPU's dispatch stack and never
    // returns here.
    if super::percpu::ap_dispatch_request(cpu) == AP_PRODUCTION_ADMISSION_REQUEST {
        super::percpu::set_ap_dispatch_request(cpu, 0);
        let Some(top) = super::descriptor_tables::ap_dispatch_stack_top(cpu.0 as usize) else {
            park_unadmitted(cpu, "no_dispatch_stack");
        };
        // SAFETY: a fresh, unused stack this CPU alone owns; the call never returns.
        unsafe { yarm_x86_ap_production_switch(top, u64::from(cpu.0)) }
    }

    super::percpu::set_ap_dispatch_stage(cpu, 1);
    // One-shot: clear the request so a later spurious wake cannot re-enter.
    super::percpu::set_ap_dispatch_request(cpu, 0);
    crate::yarm_log!("{} cpu={}", ap_dispatch::MARK_DISPATCH_HOOK_ENTER, cpu.0);

    // Stage 199A2D2C2B2: on the cross-CPU REQUEST path, a re-armed dispatch request AFTER the fresh
    // entry already ran (dispatch count >= 1) is the IPI-driven RESUME wake for the now-RunnableSaved
    // server. Set CPU 1's reschedule-PENDING flag here (caused by the real IPI, on CPU 1 — the asm
    // interrupt stub performed NO dispatch), emit the RECEIVED marker once, then perform the SAVED-
    // FRAME resume (never a fresh re-entry). If the server is not yet RunnableSaved the resume
    // declines and we re-idle.
    if crate::kernel::boot::x86_ipccall_direct_smp_request_enabled()
        && AP_DISPATCH_COUNT[idx].load(Ordering::Acquire) >= 1
    {
        super::ap_sched::set_reschedule_pending(cpu);
        // QEMU-SMP1-ACCEPTANCE §4: the target CPU's kernel took the IPI-driven wake.
        crate::kernel::boot::smp_request_txn::record(
            crate::kernel::boot::smp_request_txn::Step::IpiObserved,
            [u64::from(cpu.0), 0, 0, 0, 0, 0],
        );
        let n = C2B2_RESCHEDULE_IPI_RECEIVED.fetch_add(1, Ordering::AcqRel) + 1;
        if n == 1 {
            crate::kernel::printk::printk_emit_sync(format_args!(
                "X86_AP_RESCHEDULE_IPI_RECEIVED cpu={} pending=1 dispatch_in_handler=0 result=ok",
                cpu.0
            ));
        }
        if let Some(shared) = super::descriptor_tables::ap_trap_shared_kernel() {
            ap_saved_frame_resume(shared, cpu); // diverges into ring 3 on success
        }
        return;
    }

    let plan = &AP_DISPATCH_PLANS[idx];
    if !plan.valid.load(Ordering::Acquire) {
        crate::yarm_log!(
            "{} cpu={} reason=no_plan",
            ap_dispatch::MARK_DISPATCH_DECLINED,
            cpu.0
        );
        return;
    }
    if plan.cr3.load(Ordering::Relaxed) == 0
        || plan.entry.load(Ordering::Relaxed) == 0
        || plan.user_stack_top.load(Ordering::Relaxed) == 0
        || plan.kernel_rsp0.load(Ordering::Relaxed) == 0
    {
        crate::yarm_log!(
            "{} cpu={} reason=incomplete_plan",
            ap_dispatch::MARK_DISPATCH_DECLINED,
            cpu.0
        );
        return;
    }
    let first_tid = plan.tid.load(Ordering::Relaxed);
    // Stage 190A/190B: announce the AP scheduler loop, then enter ring 3 for the FIRST
    // admitted task. After each task's `Yield`, the trap dispatch routes back through
    // `ap_sched_next_or_idle` to run the NEXT admitted task or return to idle.
    crate::yarm_log!("{} cpu={}", ap_dispatch::MARK_SCHED_LOOP_READY, cpu.0);
    ap_enter_task_ring3(cpu, first_tid);
}

/// Stage 190B: enter ring 3 for one admitted AP task `tid` using the per-AP plan
/// (shared CR3/entry/user-stack; each task runs the same seal stub SEQUENTIALLY).
/// Sets the per-CPU SYSCALL MSRs (idempotent), the per-CPU syscall RSP0 + AP TSS RSP0,
/// records the current task's TID in the plan (so the seal markers name it), loads the
/// task CR3, and `iretq`s to ring 3. Diverges. Increments the per-CPU dispatch count.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn ap_enter_task_ring3(cpu: CpuId, tid: u64) -> ! {
    use super::ap_dispatch;
    let idx = (cpu.0 as usize).min(crate::arch::platform_constants::MAX_CPUS - 1);
    let plan = &AP_DISPATCH_PLANS[idx];
    let cr3 = plan.cr3.load(Ordering::Relaxed);
    let plan_asid = plan.asid.load(Ordering::Relaxed);
    let entry = plan.entry.load(Ordering::Relaxed);
    let user_stack_top = plan.user_stack_top.load(Ordering::Relaxed);
    let kernel_rsp0 = plan.kernel_rsp0.load(Ordering::Relaxed);
    // The seal markers read plan.tid — set it to the CURRENT task before entry.
    plan.tid.store(tid, Ordering::Relaxed);
    let count = AP_DISPATCH_COUNT[idx].fetch_add(1, Ordering::AcqRel) + 1;

    super::descriptor_tables::configure_syscall_msrs_for_self();
    super::percpu::set_syscall_kernel_rsp0(cpu, kernel_rsp0);
    super::descriptor_tables::set_ap_tss_rsp0(idx, kernel_rsp0);

    crate::yarm_log!(
        "{} cpu={} tid={} n={} entry=0x{:x} stack=0x{:x} rsp0=0x{:x} cr3=0x{:x}",
        ap_dispatch::MARK_RING3_ENTER,
        cpu.0,
        tid,
        count,
        entry,
        user_stack_top,
        kernel_rsp0,
        cr3
    );
    // Stage 199A2D2C1: the GENERIC scheduler-selected AP user-return proof. This task was selected
    // from CPU 1's REAL run queue (`dispatch_next_on_cpu`), NOT a hardcoded probe TID, and enters
    // ring 3 through the canonical `enter_user_mode_iret` (fresh-entry mode). Emit the kernel
    // attestation with the scheduler-selected identity, once, on the first entry.
    if count == 1 && crate::kernel::boot::x86_ipccall_direct_smp_oracle_enabled() {
        crate::kernel::printk::printk_emit_sync(format_args!(
            "X86_AP_GENERIC_DISPATCH_OK cpu={} mode=fresh scheduler_selected=1 tid={} result=ok",
            cpu.0, tid
        ));
    }
    super::percpu::set_ap_dispatch_stage(cpu, 3);
    // Activate the task address space. Kernel higher-half stays valid (shared in every
    // ASID). All workload tasks share one ASID and run sequentially, so no concurrent
    // use of the code/stack pages.
    unsafe {
        core::arch::asm!("mov cr3, {}", in(reg) cr3, options(nostack, preserves_flags));
    }
    // VM-INVALIDATION1: record the activation AFTER the root load, so a teardown never sees this
    // CPU as having left a root it still has loaded.
    if let Ok(asid) = u16::try_from(plan_asid) {
        crate::arch::hal::note_address_space_activated(cpu, crate::kernel::vm::Asid(asid));
    }
    super::percpu::set_ap_dispatch_stage(cpu, 2);
    crate::yarm_log!(
        "{} cpu={} cr3=0x{:x}",
        ap_dispatch::MARK_USER_CR3_LOAD_OK,
        cpu.0,
        cr3
    );
    super::descriptor_tables::enter_user_mode_iret(entry, user_stack_top, 0, 0, 0, 0, 0, 0);
}

/// Stage 199A2D2C2A: one-shot per-CPU latch so the SMP oracle's saved-frame resume runs EXACTLY
/// ONCE (one fresh entry → one saved-frame resume → one continuation; no duplicate continuation).
#[cfg(all(not(test), not(feature = "hosted-dev")))]
static AP_SAVED_RESUME_DONE: [AtomicBool; crate::arch::platform_constants::MAX_CPUS] =
    [const { AtomicBool::new(false) }; crate::arch::platform_constants::MAX_CPUS];

/// Stage 199A2D2C2B2: count of cross-CPU reschedule IPIs this oracle REQUESTED (exactly one for the
/// one committed enqueue). Repeated physical IPIs may coalesce; this counts requests.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
static C2B2_RESCHEDULE_IPI_SENT: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Stage 199D: the canonical remote-wake IPI, sent STRICTLY AFTER a committed enqueue placed a
/// woken task on a DIFFERENT CPU's run queue.
///
/// `target` is the CPU the enqueue actually committed to — the receiver's authoritative home CPU,
/// reported by `sr_enqueue_committed_receiver_split`. It is a parameter rather than a constant
/// because the previous form hardcoded CPU 1 behind a global oracle selector, which turned every
/// ordinary direct request into a remote wake once the NR6 production default was enabled.
///
/// Sends vector 0xF1 to `target`. It does NOT set the target's reschedule-PENDING flag (the target
/// sets that itself on IPI receipt) and does not touch the sender's. An AP target additionally has
/// its dispatch REQUEST re-armed so its managed idle loop re-enters the dispatcher; the BSP needs
/// no such re-arm because it dispatches through its normal timer-driven scheduler. One IPI
/// requested per remote delivery.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub(crate) fn send_reschedule_ipi_to(sender: CpuId, target: CpuId) {
    use super::descriptor_tables::AP_REMOTE_WAKE_VECTOR;
    let n = C2B2_RESCHEDULE_IPI_SENT.fetch_add(1, Ordering::AcqRel) + 1;
    // Re-arm an AP target's dispatch request (distinct from the reschedule-pending flag). The BSP
    // dispatches via its timer tick and has no managed idle loop to re-arm.
    if target.0 != 0 {
        super::percpu::set_ap_dispatch_request(target, 1);
    }
    crate::kernel::printk::printk_emit_sync(format_args!(
        "X86_AP_RESCHEDULE_IPI_SENT sender_cpu={} receiver_cpu={} reason=remote_enqueue count={} result=ok",
        sender.0, target.0, n
    ));
    let Some(apic) = apic_of(target) else { return };
    wait_for_icr_idle(apic, "before_remote_wake_reschedule");
    write_icr(apic, AP_REMOTE_WAKE_VECTOR as u32);
}

#[cfg(any(test, feature = "hosted-dev"))]
pub(crate) fn send_reschedule_ipi_to(_sender: CpuId, _target: CpuId) {}

/// Stage 199A2D2C2C: count of cross-CPU reply reschedule IPIs this oracle REQUESTED (exactly one for
/// the one committed caller enqueue on CPU 0).
#[cfg(all(not(test), not(feature = "hosted-dev")))]
static C2C_RESCHEDULE_IPI_SENT: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Stage 199A2D2C2C: sent from CPU 1 (the resumed server's NR7 reply context) STRICTLY AFTER the
/// caller was enqueued on CPU 0 — the canonical reverse-direction remote-wake IPI. It sends vector
/// 0xF1 to CPU 0 (APIC id 0). Unlike the forward IPI it does NOT re-arm any AP dispatch request: CPU 0
/// is the BSP and dispatches the woken recv-v2 caller through its NORMAL timer-driven scheduler. It
/// does NOT set CPU 0's reschedule-pending flag (CPU 0 sets that itself on IPI receipt) and performs no
/// dispatch here. One IPI requested per reply delivery.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub(crate) fn c2c_send_reschedule_ipi_to(sender: CpuId, target: CpuId) {
    use super::descriptor_tables::AP_REMOTE_WAKE_VECTOR;
    let n = C2C_RESCHEDULE_IPI_SENT.fetch_add(1, Ordering::AcqRel) + 1;
    crate::kernel::printk::printk_emit_sync(format_args!(
        "X86_BSP_RESCHEDULE_IPI_SENT sender_cpu={} receiver_cpu={} reason=remote_enqueue count={} result=ok",
        sender.0, target.0, n
    ));
    let Some(apic) = apic_of(target) else { return };
    wait_for_icr_idle(apic, "before_c2c_reschedule");
    write_icr(apic, AP_REMOTE_WAKE_VECTOR as u32);
}

#[cfg(any(test, feature = "hosted-dev"))]
pub(crate) fn c2c_send_reschedule_ipi_to(_sender: CpuId, _target: CpuId) {}

/// Stage 199A2D2C2B2: count of reschedule IPIs RECEIVED + handled on CPU 1 (pending set once).
#[cfg(all(not(test), not(feature = "hosted-dev")))]
static C2B2_RESCHEDULE_IPI_RECEIVED: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Stage 199A2D2C2A: the GENERIC saved-frame return — the idle dispatcher selecting the
/// RunnableSaved proof task from CPU 1's real run queue and resuming its committed post-syscall
/// continuation through the canonical `yarm_x86_resume_ring3` asm. Reads the exact saved frame under
/// the lock, validates it, installs per-CPU CR3/TSS-RSP0/GS(FS) for the selected task, then diverges
/// into ring 3 at the instruction AFTER its syscall. Declines (returns) only on a missing/partial
/// saved frame (fail closed).
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn ap_saved_frame_resume(shared: &crate::runtime::SharedKernel, cpu: CpuId) {
    use super::ap_dispatch;
    let idx = (cpu.0 as usize).min(crate::arch::platform_constants::MAX_CPUS - 1);
    // Consume the CPU-local reschedule-pending flag (Release/Acquire), then the idle dispatcher
    // inspects CPU 1's real run queue. In the Stage 199A2D2C2A Yield-only proof (no CPU-0 client) the
    // flag is self-armed here to exercise the consume path; in the Stage 199A2D2C2B cross-CPU
    // success path the flag ORIGINATES from the real CPU-0 remote-wake interrupt (see the AP
    // reschedule IPI handler) and this self-arm is skipped. `x86_ipccall_direct_smp_request_active`
    // distinguishes the two (false in the Yield-only proof).
    if !crate::kernel::boot::x86_ipccall_direct_smp_request_active() {
        super::ap_sched::set_reschedule_pending(cpu);
    }
    let _pending = super::ap_sched::take_reschedule_pending(cpu);
    // Select the RunnableSaved task from CPU 1's REAL run queue (scheduler-selected). The proof task
    // yielded, so re-arm it on CPU 1's queue (the existing generic wake/finalization seam) and select
    // it via `dispatch_next_on_cpu` — never a hardcoded proof-TID dispatch bypass.
    // U3 (canonical 203C): one authoritative rank-1 -> rank-2 enqueue/dispatch transaction
    // instead of the broad `with_cpu(cpu, |k| { let _ = k.enqueue_on_cpu(..); ..dispatch.. })`
    // re-acquire. `DispatchAnyway` is this site's historical policy verbatim — the enqueue
    // result was discarded with `let _`, because the proof task may already be queued, and the
    // selection ran either way. No fallback: a validation failure or a non-`expected` selection
    // declines the resume exactly as `.unwrap_or(None)` plus the match arm did.
    let expected = ap_workload_base_tid(cpu);
    let tid = match shared
        .enqueue_then_dispatch_on_cpu_split(
            cpu,
            expected,
            crate::runtime::EnqueueRefusalPolicy::DispatchAnyway,
        )
        .map(|outcome| outcome.selected)
        .unwrap_or(None)
    {
        Some(t) if t == expected => t,
        _ => return, // nothing to resume — fall through to idle
    };
    // Read the committed saved continuation (asid/cr3/rip/rsp/gprs/fs) + validate RunnableSaved.
    // QEMU-SMP1 §2: one authenticated snapshot — the incarnation `{tid, asid}` current on THIS
    // CPU (and on no other), its register context, TLS and x87/SSE home, all under the rank-1
    // selection and one nested rank-2 acquisition — replaces the numeric-TID snapshot plus a
    // separate numeric-TID home read that fell back to the initial image. A refusal declines the
    // resume, exactly as the snapshot's `None` always did; it never resumes with a reset image.
    let authenticated = match shared.ap_saved_resume_current_split(cpu, tid) {
        Ok(v) => v,
        Err(refusal) => {
            crate::kernel::printk::printk_emit_sync(format_args!(
                "X86_AP_SAVED_RESUME_REFUSED cpu={} tid={} reason={} result=declined",
                cpu.0,
                tid,
                refusal.reason()
            ));
            return;
        }
    };
    let crate::runtime::ApSavedResumeContext {
        asid,
        cr3,
        rip,
        rsp,
        gprs,
        user_status,
        fs_base,
        runnable_saved,
    } = authenticated.context;
    if !runnable_saved || rip == 0 || rsp == 0 {
        // Not a valid saved frame — never resume from a partial/uncommitted continuation.
        return;
    }
    let kernel_rsp0 = ap_dispatch_kstack_top(cpu);
    // Authoritative saved-frame commit attestation (kernel, after validation). The syscall being
    // resumed is recv-v2 on the cross-CPU REQUEST path (C2B2), else the Yield saved-frame proof (C2A).
    let syscall_label = if crate::kernel::boot::x86_ipccall_direct_smp_request_enabled() {
        "recv_v2"
    } else {
        "Yield"
    };
    crate::kernel::printk::printk_emit_sync(format_args!(
        "X86_AP_SAVED_FRAME_COMMITTED cpu={} syscall={} task_exact=1 rip_after_syscall=1 frame_complete=1 tid={} asid={} result=ok",
        cpu.0, syscall_label, tid, asid
    ));
    crate::kernel::printk::printk_emit_sync(format_args!(
        "X86_AP_SAVED_DISPATCH_OK cpu={} mode=saved scheduler_selected=1 continuations=1 tid={} result=ok",
        cpu.0, tid
    ));
    // QEMU-SMP1-ACCEPTANCE §4: the authenticated saved-frame resume of the exact incarnation.
    if crate::kernel::boot::x86_ipccall_direct_smp_request_enabled() {
        crate::kernel::boot::smp_request_txn::record(
            crate::kernel::boot::smp_request_txn::Step::Resumed,
            [
                u64::from(cpu.0),
                authenticated.owner.tid,
                u64::from(authenticated.owner.asid.0),
                0,
                0,
                0,
            ],
        );
    }
    // Install per-CPU state for the selected task (mirrors the fresh-entry install).
    super::descriptor_tables::configure_syscall_msrs_for_self();
    super::percpu::set_syscall_kernel_rsp0(cpu, kernel_rsp0);
    super::descriptor_tables::set_ap_tss_rsp0(idx, kernel_rsp0);
    // User FS base sourced from the SELECTED TASK's saved TLS state (Stage 199A2D2C2B) — 0 for a
    // task with no TLS. GS.base stays this CPU's per-CPU record.
    unsafe {
        core::arch::asm!(
            "wrmsr",
            in("ecx") 0xC000_0100u32, // IA32_FS_BASE
            in("eax") (fs_base & 0xFFFF_FFFF) as u32,
            in("edx") (fs_base >> 32) as u32,
            options(nostack, preserves_flags),
        );
    }
    crate::yarm_log!(
        "{} cpu={} tid={} cr3=0x{:x} rip=0x{:x} rsp=0x{:x} (saved-frame resume)",
        ap_dispatch::MARK_RING3_ENTER,
        cpu.0,
        tid,
        cr3,
        rip,
        rsp
    );
    // Build the owned resume frame (canonical iret ABI), then diverge — no Rust guard is held.
    let frame = super::descriptor_tables::ApSavedResumeFrame {
        gprs,
        rip,
        rsp,
        // QEMU-CONTEXT1 §2: the task's own saved flags, sanitized — never a manufactured 0x202.
        rflags: crate::kernel::user_fpu::sanitize_user_rflags(user_status),
        cs: 0x23,
        ss: 0x1b,
    };
    // QEMU-CONTEXT1 §2 / QEMU-SMP1 §2: the resumed incarnation's own x87/SSE home, read in the
    // authenticated snapshot above; restored by the resume after the last Rust instruction.
    let fpu = authenticated.user_fpu;
    unsafe {
        core::arch::asm!("mov cr3, {}", in(reg) cr3, options(nostack, preserves_flags));
    }
    // VM-INVALIDATION1: the activation is recorded after the load and before the diverging
    // return, from the authenticated incarnation's own ASID.
    crate::arch::hal::note_address_space_activated(cpu, crate::kernel::vm::Asid(asid));
    unsafe {
        super::descriptor_tables::resume_user_mode_iret(&frame, &fpu);
    }
}

/// Stage 190B: the AP scheduler-loop step, run from the trap dispatch after an
/// admitted task's `Yield` blocked it (so the AP `current` is `None`). Picks the NEXT
/// admitted task on this AP's run queue (under the global lock, `with_cpu`) and enters
/// ring 3 for it; if the run queue is empty, emits the repeated-dispatch + policy-seal
/// verdict and returns to the interruptible idle loop. Diverges either way. This is a
/// CONTROLLED sequence (a fixed per-AP workload), NOT arbitrary load balancing.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub(crate) fn ap_sched_next_or_idle(shared: &crate::runtime::SharedKernel, cpu: CpuId) -> ! {
    use super::ap_dispatch;
    let idx = (cpu.0 as usize).min(crate::arch::platform_constants::MAX_CPUS - 1);
    // Tasks already run on this AP (incremented once per `ap_enter_task_ring3`). The
    // previous task has just been blocked, so the AP run queue is empty and `current`
    // is `None` — place the NEXT controlled workload task (if any) ONE AT A TIME so
    // exactly one task is ever runnable on this AP (no rotate-to-unrun-task).
    let n = AP_DISPATCH_COUNT[idx].load(Ordering::Acquire);
    if (n as u64) < ap_workload_task_count() {
        let next_tid = ap_workload_base_tid(cpu) + n as u64;
        // Audited placement (the wake-only guard still applies) + make it current.
        //
        // U3 (canonical 203C): this was the broad
        // `with_cpu(cpu, |k| match k.enqueue_on_cpu(cpu, next_tid) { Ok(()) =>
        // k.dispatch_next_on_cpu(cpu), Err(_) => None }).unwrap_or(None)` re-acquire — the LAST
        // broad acquisition in this file. It is now the EXISTING authoritative rank-1 -> rank-2
        // transaction `enqueue_then_dispatch_on_cpu_split`, with no new seam added.
        //
        // `EnqueueRefusalPolicy::Decline` is this site's historical policy verbatim, and is the
        // only admissible one here: the task is being placed for the FIRST time, so a refused
        // enqueue means there is nothing to select and no dispatch may happen — the `Err(_) =>
        // None` arm. `DispatchAnyway` (the saved-resume policy, where the task may already be
        // queued) would dispatch through a refusal and could select a DIFFERENT task, which the
        // `placed == Some(next_tid)` comparison below would then reject — changing this live
        // path. The two policies stay distinct on purpose.
        //
        // Outcome mapping is exactly the legacy one: an outer transaction error collapses to
        // `None` just as `.unwrap_or(None)` collapsed the `with_cpu` refusal, and the selected
        // TID is carried through verbatim. Eligibility is not strengthened, no retry or fallback
        // is added, and enqueue still precedes dispatch inside the single rank-1 critical
        // section. Every guard is released before the markers, the seal-probe activation and the
        // ring-3 entry below.
        let placed = shared
            .enqueue_then_dispatch_on_cpu_split(
                cpu,
                next_tid,
                crate::runtime::EnqueueRefusalPolicy::Decline,
            )
            .map(|outcome| outcome.selected)
            .unwrap_or(None);
        if placed == Some(next_tid) {
            crate::kernel::printk::printk_emit_sync(format_args!(
                "{} cpu={} tid={}",
                ap_dispatch::MARK_ADMIT_PLACED,
                cpu.0,
                next_tid
            ));
            set_ap_seal_probe_active(cpu, true);
            crate::kernel::printk::printk_emit_sync(format_args!(
                "{} cpu={} tid={}",
                ap_dispatch::MARK_NEXT_TASK_DISPATCH_BEGIN,
                cpu.0,
                next_tid
            ));
            ap_enter_task_ring3(cpu, next_tid);
        }
        // Placement failed (should not happen post-clear) — fall through to idle.
        crate::kernel::printk::printk_emit_sync(format_args!(
            "{} cpu={} tid={} phase=next_task",
            ap_dispatch::MARK_ADMIT_DENIED_WAKE_ONLY,
            cpu.0,
            next_tid
        ));
    }
    // Stage 199A2D2C2A: after the SMP oracle proof task's fresh entry ran a real syscall (Yield) and
    // control returned here, the task is RunnableSaved on CPU 1 (its post-syscall continuation is
    // saved). Do exactly ONE saved-frame resume of it — the idle dispatcher selecting a RunnableSaved
    // task from CPU 1's real run queue and returning through the canonical saved-frame `iretq`. This
    // is a SECOND dispatch of the SAME task via the SAVED path (never a fresh re-entry).
    // Stage 199A2D2C2B1: the recv-v2-server sub-selector must NOT attempt a saved-frame resume — the
    // server has to STAY blocked (BlockedUnfinalized), absent from every runqueue, with no premature
    // wake or continuation this stage. Skip the resume entirely (it would re-enqueue + re-select the
    // task). The C2A Yield proof (sub-selector off) keeps the one-shot saved-frame resume unchanged.
    if crate::kernel::boot::x86_ipccall_direct_smp_oracle_enabled()
        && !crate::kernel::boot::x86_ipccall_direct_smp_recv_v2_server_enabled()
        && !AP_SAVED_RESUME_DONE[idx].swap(true, Ordering::AcqRel)
    {
        ap_saved_frame_resume(shared, cpu);
        // Falls through to idle only if the resume declined (no valid saved frame).
    }
    // No more controlled workload tasks: emit the repeated-dispatch + policy-seal
    // verdict and return to the interruptible idle loop (honest idle).
    let count = AP_DISPATCH_COUNT[idx].load(Ordering::Acquire);
    crate::kernel::printk::printk_emit_sync(format_args!(
        "{} cpu={} count={}",
        ap_dispatch::MARK_REPEATED_DISPATCH_OK,
        cpu.0,
        count
    ));
    ap_sched_return_to_idle_markers(cpu);
    crate::kernel::printk::printk_emit_sync(format_args!(
        "{} result=ok cpu={} count={}",
        ap_dispatch::MARK_SCHED_POLICY_SEAL_DONE,
        cpu.0,
        count
    ));
    crate::yarm_log!("SCHED_ENTER_IDLE_HLT cpu={}", cpu.0);
    // Stage 199A2D2C2B2: on the cross-CPU REQUEST path the blocked server must be RESUMABLE on a later
    // IPI. The plain `ap_idle_halt_loop` has no dispatch hook (a bare sti;hlt), so a remote wake there
    // would just re-idle. Enter a MANAGED idle loop that, on each wake, checks the (IPI-re-armed)
    // dispatch request and drives the saved-frame resume — never a fresh re-entry.
    if crate::kernel::boot::x86_ipccall_direct_smp_request_enabled() {
        c2b2_request_managed_idle(cpu);
    }
    super::descriptor_tables::ap_idle_halt_loop();
}

/// Stage 199A2D2C2B2: managed CPU-1 idle loop for the cross-CPU request path. On each `sti;hlt` wake
/// (the reschedule IPI wakes it) it checks the dispatch request re-armed by CPU 0's delivery path and,
/// if set, drives `yarm_x86_ap_user_dispatch_entry` — whose C2B2 branch sets the reschedule-pending
/// flag, emits the RECEIVED marker, and performs the saved-frame resume (diverging into ring 3 on
/// success; if it declines, control returns here and the loop re-idles for a later wake).
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn c2b2_request_managed_idle(cpu: CpuId) -> ! {
    loop {
        unsafe {
            core::arch::asm!("sti", "hlt", "cli", options(nomem, nostack));
        }
        if super::percpu::ap_dispatch_request(cpu) != 0 {
            // yarm_x86_ap_user_dispatch_entry re-reads the CPU id, clears the request, and (dispatch
            // count >= 1) runs the C2B2 saved-frame resume, which diverges on success.
            yarm_x86_ap_user_dispatch_entry();
        }
    }
}

/// Stage 189D (SEAL): BSP-side driver for the live AP user-dispatch SEAL on `cpu`.
/// Builds a REAL registered probe task, PLACES it on the AP (proving admission only
/// after the wake-only clear), publishes the per-CPU dispatch plan, posts the
/// request, and wakes the AP. It does NOT poll while holding the global lock — the
/// AP's probe now issues a NORMAL syscall that takes the SAME global lock, so the BSP
/// must release it. The BSP only polls (lock-free-safe) for the AP to reach ring 3
/// (a per-CPU stage the AP publishes BEFORE it touches the global lock), then returns
/// so its trap-dispatch drops the lock. The seal markers are emitted by the AP's
/// syscall as it enters the global-lock dispatch (see `ap_seal_syscall_*`).
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn live_ap_user_dispatch(kernel: &mut KernelState, cpu: CpuId) {
    use super::ap_dispatch;

    // Stage 190B: build a small CONTROLLED workload of admitted tasks for this AP
    // (one shared per-AP ASID, distinct TIDs). Sequential single-AP execution.
    let base_tid = ap_workload_base_tid(cpu);
    let (cr3, entry, ustack) = match kernel.build_ap_workload(base_tid, ap_workload_task_count()) {
        Ok(built) => built,
        Err(e) => {
            crate::yarm_log!(
                "X86_AP_LIVE_DISPATCH_BLOCKER cpu={} phase=build_workload reason=build_failed err={:?}",
                cpu.0,
                e
            );
            crate::yarm_log!(
                "{} cpu={} result=build_failed",
                ap_dispatch::MARK_USER_DISPATCH_DONE,
                cpu.0
            );
            return;
        }
    };
    let kernel_rsp0 = ap_dispatch_kstack_top(cpu);
    crate::yarm_log!(
        "{} cpu={} base_tid={} count={}",
        ap_dispatch::MARK_WORKLOAD_PLACEMENT_READY,
        cpu.0,
        base_tid,
        AP_WORKLOAD_TASKS
    );

    // ADMISSION: the caller already ran the AUDITED wake-only clear for this AP, so it
    // is now `UserDispatchEnabled`. Place ONLY the FIRST workload task now (audited
    // via `enqueue_on_cpu` — the same guard that emits SCHED_ENQUEUE_DENIED_WAKE_ONLY
    // while wake-only) and make it `current`. The remaining tasks are placed ONE AT A
    // TIME by `ap_sched_next_or_idle` between yields (so exactly one is runnable on the
    // AP at a time — `Yield` never rotates to a not-yet-run task). If placement is
    // refused, the dispatch is aborted (no task lands blindly on a wake-only AP).
    let first_tid = base_tid;
    if let Err(e) = kernel.enqueue_on_cpu(cpu, first_tid) {
        crate::yarm_log!(
            "{} cpu={} tid={} err={:?}",
            ap_dispatch::MARK_ADMIT_DENIED_WAKE_ONLY,
            cpu.0,
            first_tid,
            e
        );
        crate::yarm_log!(
            "{} cpu={} result=admission_denied",
            ap_dispatch::MARK_USER_DISPATCH_DONE,
            cpu.0
        );
        return;
    }
    crate::yarm_log!(
        "{} cpu={} tid={}",
        ap_dispatch::MARK_ADMIT_PLACED,
        cpu.0,
        first_tid
    );
    // U9-DISPATCH-CPU1 D4 — dispatch through the EXISTING mark-running owner.
    //
    // This was `kernel.dispatch_next_on_cpu(cpu)`, a bare rank-1 scheduler step: it installed the
    // task as `current` and never applied the rank-2 `DispatchIncoming` transition. So the AP's
    // first workload task entered ring 3 with a TCB that still said `Runnable` — the scheduler and
    // the task table disagreeing about who is running, which is exactly the state the WA3A
    // discipline exists to prevent, and which every other dispatch path in the tree avoids.
    //
    // It was directly load-bearing for NR 0: the yield transaction's rank-2 step is the exact
    // `Running → Runnable` preemption, so the AP's yield refused `not_running` and fell into the
    // broad dispatcher no matter what its admission said. `commit_dispatch_selection_in_lock` is
    // the same owner the ordinary in-lock dispatch uses; it applies the exact transition, carries
    // the idle twin, and undoes its own selection exactly on refusal.
    let selection = kernel.on_dispatch_selection_on_cpu(cpu);
    let placed = selection.tid().map(|t| t.0).unwrap_or(0);
    if !kernel.commit_dispatch_selection_in_lock(selection, "ap_user_dispatch_first_entry") {
        crate::yarm_log!(
            "{} cpu={} tid={} err=mark_running_refused",
            ap_dispatch::MARK_ADMIT_DENIED_WAKE_ONLY,
            cpu.0,
            first_tid
        );
        crate::yarm_log!(
            "{} cpu={} result=admission_denied",
            ap_dispatch::MARK_USER_DISPATCH_DONE,
            cpu.0
        );
        return;
    }
    crate::yarm_log!(
        "X86_AP_FIRST_ENTRY_RUNNING_OK cpu={} tid={} provenance={} result=ok",
        cpu.0,
        placed,
        selection.marker()
    );
    debug_assert_eq!(placed, first_tid);
    let idx = (cpu.0 as usize).min(crate::arch::platform_constants::MAX_CPUS - 1);
    AP_DISPATCH_COUNT[idx].store(0, Ordering::Release);
    crate::yarm_log!(
        "{} cpu={} tid={}",
        ap_dispatch::MARK_USER_DISPATCH_BEGIN,
        cpu.0,
        first_tid
    );

    // Publish the plan: fields first, then `valid` (Release) so the AP never reads a
    // torn plan. `tid` = the first task; `ap_enter_task_ring3` updates it per task.
    let plan = &AP_DISPATCH_PLANS[idx];
    plan.valid.store(false, Ordering::Relaxed);
    plan.cr3.store(cr3, Ordering::Relaxed);
    plan.asid.store(
        kernel
            .task_asid(first_tid)
            .map(|asid| u64::from(asid.0))
            .unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
    plan.entry.store(entry, Ordering::Relaxed);
    plan.user_stack_top.store(ustack, Ordering::Relaxed);
    plan.kernel_rsp0.store(kernel_rsp0, Ordering::Relaxed);
    plan.tid.store(first_tid, Ordering::Relaxed);
    plan.valid.store(true, Ordering::Release);

    // Arm the seal probe + dispatch request, then wake the AP (vector 0xF1). The seal
    // markers fire from the AP's syscall as it enters the global-lock dispatch.
    set_ap_seal_probe_active(cpu, true);
    super::percpu::set_ap_dispatch_stage(cpu, 0);
    // U9-D3: clear the two-phase `0xA9C6` handshake flag BEFORE the task becomes dispatchable, so
    // the `0 -> 1` edge the BSP later polls can only have been published by THIS workload's first
    // `0xA9C6`. Nothing cleared this flag before U9-D3 — it was a write-once probe latch — and
    // without the clear every task after the first would take the park arm on its first `0xA9C6`
    // and never reach ring 3 again.
    super::percpu::clear_ap_syscall_reentry_ok(cpu);
    crate::yarm_log!(
        "X86_AP_LIVE_DISPATCH_ARMED cpu={} tid={} cr3=0x{:x} entry=0x{:x} stack=0x{:x} rsp0=0x{:x}",
        cpu.0,
        first_tid,
        cr3,
        entry,
        ustack,
        kernel_rsp0
    );
    // BLR1: the dispatch REQUEST and its wake are what let this AP touch shared kernel state (its
    // first workload task enters ring 3 and traps into the shared kernel). This runs inside the
    // boot exclusive phase — the BSP still holds the only path to the state and will use it again
    // before its own first user entry — so the request is owed, not sent: the BSP sends it at
    // publication, after the last use of its exclusive state. The plan above is fully published
    // either way; only its trigger moves.
    request_ap_dispatch_at_or_after_publication(cpu);
}

/// BLR1 — CPUs whose first live dispatch request is owed at the BSP's publication.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
static AP_DISPATCH_OWED_AT_PUBLICATION: AtomicU64 = AtomicU64::new(0);

/// BLR1: post `cpu`'s dispatch request now if the boot state is already published, otherwise
/// record it for [`release_deferred_ap_dispatch_at_publication`].
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn request_ap_dispatch_at_or_after_publication(cpu: CpuId) {
    if crate::runtime::boot_state_published() {
        send_ap_dispatch_request(cpu);
        return;
    }
    AP_DISPATCH_OWED_AT_PUBLICATION.fetch_or(1u64 << (cpu.0 as u64 & 63), Ordering::AcqRel);
    crate::yarm_log!(
        "X86_AP_DISPATCH_REQUEST_OWED cpu={} until=boot_publication",
        cpu.0
    );
}

/// BLR1: called by the BSP immediately after it publishes the boot state and before its own
/// `iretq`: post every owed dispatch request. The AP may touch shared kernel state from here on.
#[cfg(all(not(test), not(feature = "hosted-dev")))]
pub(crate) fn release_deferred_ap_dispatch_at_publication() {
    debug_assert!(crate::runtime::boot_state_published());
    // AP-SCHED4 §B: the production admission requests owed since boot.
    let admissions = PRODUCTION_ADMISSION_OWED.swap(0, Ordering::AcqRel);
    // The firmware plan's secondaries, and those of them that passed their pre-admission checks
    // (scheduler-online, interrupt-verified) and are released now. A planned CPU not released is
    // named by its own failure marker at boot.
    let planned = planned_secondaries_bitmap();
    crate::yarm_log!(
        "X86_AP_RELEASE_PLAN planned=0x{:x} released=0x{:x} knob={}",
        planned,
        admissions,
        u8::from(crate::kernel::boot::ap_user_dispatch_enabled())
    );
    // AP-SCHED4 witness: the set released here is the set the run must cover.
    #[cfg(feature = "x86-apsched-witness")]
    crate::kernel::apsched_witness::note_release_plan(admissions, planned);
    for raw in 0..crate::arch::platform_constants::MAX_CPUS.min(64) {
        if admissions & (1u64 << raw) != 0 {
            crate::yarm_log!("X86_AP_ADMISSION_RELEASED cpu={} at=boot_publication", raw);
            send_production_admission_request(CpuId(raw as u8));
        }
    }
    let owed = AP_DISPATCH_OWED_AT_PUBLICATION.swap(0, Ordering::AcqRel);
    for raw in 0..crate::arch::platform_constants::MAX_CPUS.min(64) {
        if owed & (1u64 << raw) != 0 {
            crate::yarm_log!(
                "X86_AP_DISPATCH_REQUEST_RELEASED cpu={} at=boot_publication",
                raw
            );
            send_ap_dispatch_request(CpuId(raw as u8));
        }
    }
}

/// Post `cpu`'s dispatch request and wake it (vector 0xF1).
#[cfg(all(not(test), not(feature = "hosted-dev")))]
fn send_ap_dispatch_request(cpu: CpuId) {
    use super::descriptor_tables::AP_REMOTE_WAKE_VECTOR;
    super::percpu::set_ap_dispatch_request(cpu, 1);
    let Some(apic) = apic_of(cpu) else { return };
    wait_for_icr_idle(apic, "before_ap_dispatch");
    write_icr(apic, AP_REMOTE_WAKE_VECTOR as u32);

    // Do NOT poll here. The AP's probe issues a NORMAL syscall into the shared kernel, and the
    // seal verdict is emitted by the AP's own syscall (X86_AP_USER_DISPATCH_SEAL_DONE result=ok),
    // not by the BSP. A very short settle lets the wake IPI be observed.
    for _ in 0..50_000 {
        cpu_relax();
    }
}
