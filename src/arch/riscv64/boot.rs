// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
use core::arch::global_asm;

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
global_asm!(
    r#"
    .section .bss.bootstack,"aw",@nobits
    .align 16
boot_stack_riscv64:
    // 16 MiB boot stack, matching x86_64 and AArch64. The previous 16 KiB was
    // grossly undersized: `Bootstrap::init()` returns `KernelState` (~5 KiB)
    // by value, and the init chain holds several `KernelState`-sized copies on
    // the stack simultaneously (the `init()` return slot, the
    // `init_with_capacity_profile` `*state` temporary, the `init_boxed`
    // `MaybeUninit<KernelState>` temporary, and the caller's `kernel` binding),
    // plus the deep run_kernel_boot call chain and core::fmt machinery. With
    // only 16 KiB this overflowed the boot stack downward, corrupting a saved
    // return address so a later `ret` jumped to ~-2 and faulted with an
    // instruction access fault at sepc=0xfffffffffffffffe. x86_64/AArch64 never
    // hit this because their boot stacks are 16 MiB. Lives in .bss (NOLOAD),
    // so it costs RAM only, not image size.
    .skip 0x01000000
boot_stack_riscv64_end:

    .section .text.boot,"ax",@progbits
    .weak _start
    .type _start,@function
_start:
    // OpenSBI enters the boot hart in S-mode with a0=hartid and a1=FDT
    // pointer. Preserve BOTH across early setup: a0/a1 are the only handoff
    // the firmware gives us. We stash them in callee-saved s0/s1 (this is the
    // root of the call tree, so nothing else owns these yet).
    la sp, boot_stack_riscv64_end
    mv s0, a0                       // s0 = hartid (OpenSBI a0)
    mv s1, a1                       // s1 = DTB physical pointer (OpenSBI a1)

    // Install an early S-mode trap vector (direct mode) BEFORE running any
    // kernel code. Until the kernel installs its real trap handler, any
    // early fault (e.g. during bootstrap) must land in a deterministic
    // diagnostic park instead of silently re-entering the payload entry and
    // spinning forever. stvec must be 4-byte aligned; the label below is.
    la t0, yarm_riscv64_early_trap_vector
    csrw stvec, t0

    // Boot-hart selection: per the SBI spec, OpenSBI's generic firmware
    // (used by QEMU virt) releases exactly ONE hart to the kernel entry
    // point (Domain0 Next Address). Every other hart never reaches this
    // code at all -- it stays parked *inside OpenSBI itself*
    // (sbi_hsm_hart_wait), awaiting an explicit HSM hart_start call. So
    // whichever hart executes `_start` IS the boot hart, unconditionally
    // and regardless of its hart-id; there is no cold-boot race to
    // resolve here. (A prior "first arrival wins" atomic-swap-based CAS
    // guard solved a race that cannot occur under this guarantee, and
    // additionally required the `Zaamo` extension, which is not enabled
    // for this target -- it silently failed to assemble for every real
    // riscv64gc build.) Record the OpenSBI hart-id unconditionally so the
    // Rust side can read it later (park-secondaries, topology marker).
    la t2, RISCV64_BOOT_HART_ID
    sd s0, (t2)

    // Hand the firmware registers to the Rust primary entry, which emits
    // the early boot markers and then calls the common kernel entry.
    mv a0, s0                       // a0 = hartid
    mv a1, s1                       // a1 = DTB pointer
    call yarm_riscv64_primary_entry // -> ! (does not return)
1:
    wfi
    j 1b

    // Early S-mode trap vector (direct mode). Runs before the kernel installs
    // its own handler. Re-establishes a known-good stack (the faulting sp may
    // be corrupt), reads the trap CSRs, reports them once, and parks. This
    // converts any pre-kernel fault into a single deterministic diagnostic
    // instead of an invisible reset loop.
    .align 4
    .global yarm_riscv64_early_trap_vector
    .type yarm_riscv64_early_trap_vector,@function
yarm_riscv64_early_trap_vector:
    la sp, boot_stack_riscv64_end
    csrr a0, scause
    csrr a1, sepc
    csrr a2, stval
    call yarm_riscv64_early_trap_report // -> ! (does not return)
3:
    wfi
    j 3b

    .global yarm_riscv64_secondary_entry
    .type yarm_riscv64_secondary_entry,@function
yarm_riscv64_secondary_entry:
    // Per the SBI HSM spec, a hart started via sbi_hart_start() begins here
    // with a0 = hartid and a1 = the opaque value. YARM passes a pointer to
    // SecondaryHartHandoff as the opaque value, so the handoff is in a1 (NOT
    // a0). Do not enter _start/yarm_kernel_main.
    beqz a1, 2f
    ld sp, 8(a1)            // stack_top lives at offset 8 of the handoff
    andi sp, sp, -16
    la t0, 3f
    csrw stvec, t0
    li t1, 2
    csrc sstatus, t1
    mv a0, a1              // yarm_riscv64_secondary_boot(handoff_ptr)
    call yarm_riscv64_secondary_boot
2:
    wfi
    j 2b
3:
    wfi
    j 3b
    "#
);

/// Boot-hart id captured from OpenSBI's `a0` on the boot hart's first
/// entry into `_start`. Lives in `.bss`; the asm path writes this once
/// before calling `yarm_riscv64_primary_entry`.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
#[unsafe(no_mangle)]
static mut RISCV64_BOOT_HART_ID: u64 = 0;

/// Returns the captured OpenSBI boot-hart id. Valid after the asm prologue
/// of `_start` has run; before that returns 0.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
pub fn boot_hart_id() -> usize {
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(RISCV64_BOOT_HART_ID)) as usize }
}

#[cfg(any(feature = "hosted-dev", not(target_arch = "riscv64")))]
pub fn boot_hart_id() -> usize {
    0
}

/// Captured DTB slice for late consumers (PLIC discovery, future
/// interrupt-source enumeration). Set once from `prepare_arch_boot` after
/// the FDT magic + size checks pass. Lives in `.bss` so a missing
/// `save_dtb_for_late_consumers` call simply yields `None`.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static CAPTURED_DTB_PTR: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static CAPTURED_DTB_LEN: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn save_dtb_for_late_consumers(dtb: &'static [u8]) {
    CAPTURED_DTB_PTR.store(dtb.as_ptr() as usize, core::sync::atomic::Ordering::Release);
    CAPTURED_DTB_LEN.store(dtb.len(), core::sync::atomic::Ordering::Release);
}

/// Returns the captured DTB slice, if one was saved during
/// `prepare_arch_boot`. Late consumers (e.g. PLIC discovery from the
/// idle-safe point) read this to walk the FDT a second time without
/// re-resolving the OpenSBI handoff pointer.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
pub fn captured_dtb() -> Option<&'static [u8]> {
    let ptr = CAPTURED_DTB_PTR.load(core::sync::atomic::Ordering::Acquire);
    let len = CAPTURED_DTB_LEN.load(core::sync::atomic::Ordering::Acquire);
    if ptr == 0 || len == 0 {
        return None;
    }
    Some(unsafe { core::slice::from_raw_parts(ptr as *const u8, len) })
}

#[cfg(any(feature = "hosted-dev", not(target_arch = "riscv64")))]
pub fn captured_dtb() -> Option<&'static [u8]> {
    None
}

/// UART line-lock to serialize multi-hart `console_putchar` SBI output.
///
/// `early_sbi_marker` writes one byte at a time via legacy SBI; concurrent
/// emitters from boot hart + HSM-started secondaries interleave bytes and
/// produce garbled markers. The lock is taken per-line and released after
/// the trailing CRLF, so a hart that wins the lock writes a complete line
/// atomically (from the reader's perspective). Lives in `.bss`, so it is
/// safe to use before any allocator/bootstrap step.
/// Early, allocation-free, lock-free marker writer for the RISC-V boot path.
///
/// Writes a formatted line straight to the SBI legacy console (a single
/// `console_putchar` ecall per byte). Unlike `yarm_log!`, this touches no
/// kernel statics, ring buffers, or locks, so it is safe on any hart at the
/// very earliest boot stage — before BSS use, allocator init, or kernel
/// bootstrap, and from the early trap vector where the kernel state may be
/// unusable. Lines longer than the fixed scratch buffer are truncated.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
struct EarlySbiLine {
    buf: [u8; 160],
    len: usize,
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
impl core::fmt::Write for EarlySbiLine {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &byte in s.as_bytes() {
            if self.len >= self.buf.len() {
                break;
            }
            self.buf[self.len] = byte;
            self.len += 1;
        }
        Ok(())
    }
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
pub(crate) fn early_sbi_marker(args: core::fmt::Arguments<'_>) {
    use core::fmt::Write;
    let mut line = EarlySbiLine {
        buf: [0; 160],
        len: 0,
    };
    let _ = line.write_fmt(args);
    let text = core::str::from_utf8(&line.buf[..line.len]).unwrap_or("RISCV_EARLY_MARKER_UTF8_ERR");
    // QEMU-IRQ1 §2 — the line lock is held with this hart's S-mode interrupts MASKED.
    //
    // The kernel-idle boundary enables `sstatus.SIE` before `riscv_trap_halt` prints its own
    // marker, so that print is interruptible. An accepted S-mode interrupt (the idle timer, or the
    // witness build's idle-origin external interrupt) landing while this lock is held would reach
    // the handler's own marker and spin on the lock forever — a live hang the UART witness
    // produced on its first idle-origin item, and one the timer was exposed to by the same window.
    // Masking across the hold makes the print atomic with respect to this hart's interrupts; a
    // pending interrupt is taken as soon as the previous `SIE` is restored.
    let irq_state = crate::arch::riscv64::irq::irq_save();
    // The per-line console lock is `console::write_line`'s own (AP-SCHED1: one lock for every
    // writer, so an early marker and a log line cannot interleave either).
    crate::arch::riscv64::console::write_line(text);
    crate::arch::riscv64::irq::irq_restore(irq_state);
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
macro_rules! early_marker {
    ($($arg:tt)*) => {
        $crate::arch::riscv64::boot::early_sbi_marker(core::format_args!($($arg)*))
    };
}

// The common kernel entry, defined in the `kernel_boot` binary and linked in.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
unsafe extern "C" {
    fn yarm_kernel_main(start_info_ptr: usize) -> !;
}

// Kernel image bounds from the linker script (riscv64-yarm-none.ld), used to
// reserve the firmware window below the kernel during RAM staging.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
unsafe extern "C" {
    static __kernel_start: u8;
    static __kernel_end: u8;
}

/// Rust primary (boot-hart) entry, tail-called from `_start` with the
/// preserved OpenSBI handoff registers. Emits the early boot markers, then
/// hands `dtb_ptr` to the common kernel entry exactly as the previous
/// `mv a0, a1; call yarm_kernel_main` did.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
#[unsafe(no_mangle)]
extern "C" fn yarm_riscv64_primary_entry(hart_id: usize, dtb_ptr: usize) -> ! {
    early_marker!("RISCV_BOOT_ENTRY hart={} dtb=0x{:x}", hart_id, dtb_ptr);
    early_marker!("RISCV_BOOT_HART_SELECTED hart={}", hart_id);
    // Confirm the asm-captured OpenSBI hart-id matches what's now in `a0`.
    // The slot was written unconditionally from `_start`; this breadcrumb
    // proves the captured value matches the live one so any future asm
    // refactor cannot silently drift the boot-hart id.
    early_marker!("RISCV_BOOT_HART_ID_STORED hart={}", boot_hart_id());
    // Park every non-bootstrap hart in a safe Rust loop BEFORE the boot hart
    // touches BSS, the allocator, cmdline capture, or kernel bootstrap.
    park_secondary_harts_early();
    early_marker!("RISCV_DTB_PTR value=0x{:x}", dtb_ptr);
    unsafe { yarm_kernel_main(dtb_ptr) }
}

/// Current kernel-bootstrap step breadcrumb, published by
/// [`riscv64_set_bootstrap_step`] and read by the early trap reporter so a
/// fault during `Bootstrap::init` can be attributed to a named step even
/// though the boot hart has no kernel logging context yet. We store a
/// `&'static str` as (ptr,len) in two atomics; the strings are static, so the
/// pointer stays valid for the whole boot.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static BOOTSTRAP_STEP_PTR: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static BOOTSTRAP_STEP_LEN: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

/// Records the current bootstrap step and emits a `RISCV_BOOTSTRAP_BEFORE_*`
/// breadcrumb. Called from the (arch-agnostic) kernel bootstrap via the
/// `arch::boot_entry::bootstrap_step` facade; a no-op on other arches.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
pub fn riscv64_set_bootstrap_step(name: &'static str) {
    use core::sync::atomic::Ordering;
    BOOTSTRAP_STEP_PTR.store(name.as_ptr() as usize, Ordering::Relaxed);
    BOOTSTRAP_STEP_LEN.store(name.len(), Ordering::Relaxed);
    early_marker!("RISCV_BOOTSTRAP_BEFORE_{}", name);
}

/// Returns the current bootstrap step name, if any (used by the trap reporter).
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn current_bootstrap_step() -> Option<&'static str> {
    use core::sync::atomic::Ordering;
    let ptr = BOOTSTRAP_STEP_PTR.load(Ordering::Relaxed);
    let len = BOOTSTRAP_STEP_LEN.load(Ordering::Relaxed);
    if ptr == 0 || len == 0 || len > 64 {
        return None;
    }
    let bytes = unsafe { core::slice::from_raw_parts(ptr as *const u8, len) };
    core::str::from_utf8(bytes).ok()
}

/// Early trap reporter, tail-called from the early S-mode trap vector. Reports
/// the trap CSRs once (plus the named bootstrap step, if known) and parks,
/// converting any pre-kernel fault into a single deterministic diagnostic
/// instead of an invisible payload-reset loop.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
#[unsafe(no_mangle)]
extern "C" fn yarm_riscv64_early_trap_report(scause: usize, sepc: usize, stval: usize) -> ! {
    early_marker!(
        "RISCV_EARLY_TRAP scause=0x{:x} sepc=0x{:x} stval=0x{:x}",
        scause,
        sepc,
        stval
    );
    if let Some(step) = current_bootstrap_step() {
        early_marker!("RISCV_BOOTSTRAP_TRAP_STEP name={}", step);
    }
    loop {
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack, preserves_flags));
        }
    }
}

// ── RISC-V S-mode -> U-mode entry + S-mode trap vector ─────────────────────
//
// `yarm_riscv64_enter_user` performs the real `sret` into U-mode. It loads the
// per-task `satp` (a user page table that also carries the kernel-shared
// gigapage so the kernel/trap-vector keep executing across the switch), sets
// `sscratch` to a kernel trap stack, installs the S-mode trap vector, programs
// `sstatus` for U-mode (SPP=0, SPIE=0 — interrupts stay masked in user), loads
// the user GPRs/sp/sepc, and `sret`s.
//
// `yarm_riscv64_trap_vector` is the S-mode trap entry. On entry sp is the user
// sp; we swap it with the kernel trap stack stored in sscratch, then push a
// full `RiscvTrapFrame` (all 31 GPRs except x0, plus user_sp/sepc/sstatus/
// scause/stval). The frame pointer is passed to the Rust bridge which builds
// the generic TrapFrame, dispatches via the existing handle_trap_entry path,
// then writes return values into the frame. The asm tail
// `yarm_riscv64_trap_return` restores all GPRs from the frame, rewrites
// sscratch with the (possibly updated) user sp, and `sret`s.
//
// Frame offsets (in bytes) - 38 u64 slots = 304 bytes, 16-byte aligned:
//   0..=7   user x1 (ra)
//   8..=15  user x2 (sp at trap entry, BEFORE sscratch swap)
//   16..=23 user x3 (gp)
//   ...
//   240..   user x31
//   248..   sepc
//   256..   sstatus
//   264..   scause
//   272..   stval
//   280..   reserved
//   288..   reserved
//   296..   reserved
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
core::arch::global_asm!(
    r#"
    .section .text, "ax", @progbits

    .global yarm_riscv64_enter_user
    .type yarm_riscv64_enter_user, @function
yarm_riscv64_enter_user:
    // a0 = *const RiscvEnterUserCtx (kernel addr, mapped by gigapage)
    mv t0, a0
    ld t1, 24(t0)              // kernel_sp
    csrw sscratch, t1
    la t2, yarm_riscv64_trap_vector
    csrw stvec, t2
    ld t3, 8(t0)              // sepc (user entry)
    csrw sepc, t3
    // sstatus: clear SPP (bit 8) -> return to U-mode after sret; clear SPIE
    // (bit 5) so interrupts stay disabled in U-mode (we have no timer/IRQ
    // path yet); set SUM (bit 18) so the kernel can still touch U-pages from
    // S-mode for trap bookkeeping if/when we resume there.
    //
    // 199E-R1F: FS (bits 14:13) and VS (bits 10:9) are cleared here too, so the FIRST
    // instruction any user task ever executes already runs with the floating-point and vector
    // units Off. OpenSBI hands us FS=Dirty, and inheriting it is exactly the accident this
    // policy removes — there is no FP/vector save area, so permitting that state at all would
    // make asynchronous preemption silently lose it. 0x6720 = SPP|SPIE|FS|VS; the arithmetic
    // is pinned against `user_status::USER_RETURN_CLEAR_MASK | SSTATUS_SPIE` by
    // `the_first_entry_masks_match_the_constants`, and the literal by a structural guard.
    li t5, 0x6720             // SPP | SPIE | FS | VS
    csrc sstatus, t5
    li t5, 0x40000            // SUM
    csrs sstatus, t5
    // user GPRs
    ld a0, 32(t0)
    ld a1, 40(t0)
    ld a2, 48(t0)
    ld a3, 56(t0)
    ld a4, 64(t0)
    ld a5, 72(t0)
    ld tp, 80(t0)
    ld sp, 16(t0)            // user sp
    ld t1, 0(t0)             // satp
    csrw satp, t1
    sfence.vma x0, x0
    sret

    .align 4
    .global yarm_riscv64_trap_vector
    .type yarm_riscv64_trap_vector, @function
yarm_riscv64_trap_vector:
    // Entered on a trap. sp is the user sp; swap in the kernel trap stack.
    csrrw sp, sscratch, sp     // sp = kernel trap stack; sscratch = user sp
    // Reserve 304 bytes (38 * 8) for the RiscvTrapFrame, 16-byte aligned.
    addi sp, sp, -304
    // Save GPRs x1, x3..x31 at their natural offsets (x0 omitted).
    sd x1,   0(sp)             // ra
    // x2 (user sp) is in sscratch right now; we'll write it later.
    sd x3,  16(sp)             // gp
    sd x4,  24(sp)             // tp
    sd x5,  32(sp)             // t0
    sd x6,  40(sp)             // t1
    sd x7,  48(sp)             // t2
    sd x8,  56(sp)             // s0/fp
    sd x9,  64(sp)             // s1
    sd x10, 72(sp)             // a0
    sd x11, 80(sp)             // a1
    sd x12, 88(sp)             // a2
    sd x13, 96(sp)             // a3
    sd x14, 104(sp)            // a4
    sd x15, 112(sp)            // a5
    sd x16, 120(sp)            // a6
    sd x17, 128(sp)            // a7  (syscall number)
    sd x18, 136(sp)            // s2
    sd x19, 144(sp)            // s3
    sd x20, 152(sp)            // s4
    sd x21, 160(sp)            // s5
    sd x22, 168(sp)            // s6
    sd x23, 176(sp)            // s7
    sd x24, 184(sp)            // s8
    sd x25, 192(sp)            // s9
    sd x26, 200(sp)            // s10
    sd x27, 208(sp)            // s11
    sd x28, 216(sp)            // t3
    sd x29, 224(sp)            // t4
    sd x30, 232(sp)            // t5
    sd x31, 240(sp)            // t6
    // Save user x2 (sp) — currently in sscratch.
    csrr t0, sscratch
    sd t0, 8(sp)
    // Capture CSRs into the frame.
    csrr t0, sepc
    sd t0, 248(sp)
    csrr t0, sstatus
    sd t0, 256(sp)
    csrr t0, scause
    sd t0, 264(sp)
    csrr t0, stval
    sd t0, 272(sp)
    // Re-point sscratch at the kernel trap stack top so a nested trap (if any)
    // does not corrupt this frame. The top is the *original* trap stack top,
    // which equals (sp + 304) at this point.
    addi t0, sp, 304
    csrw sscratch, t0
    // Call the Rust bridge with a0 = pointer to the saved frame.
    mv a0, sp
    call yarm_riscv64_trap_bridge
    // Fall through to the restore/sret tail.

    .global yarm_riscv64_trap_return
    .type yarm_riscv64_trap_return, @function
yarm_riscv64_trap_return:
    // a0 = *const RiscvTrapFrame (== sp on the fall-through path).
    // Restore CSRs first.
    ld t0, 248(a0)
    csrw sepc, t0
    ld t0, 256(a0)
    csrw sstatus, t0
    // 199E-R1(B) — restore `sscratch` to the CANONICAL per-hart trap-stack top (a1), never to a
    // value derived from this trap's own stack position.
    //
    // The old sequence wrote the saved sp into `sscratch` and then obtained sp with
    // `csrrw sp, sscratch, sp`. That swap is what leaked: at that instruction sp is the BRIDGE's
    // stack pointer (this tail is reached by a `call`, not by falling through), so the swap left
    // `sscratch` holding the bridge's sp — one frame BELOW the frame base. Entry is
    // sscratch-idempotent (`addi t0, sp, 304` restores exactly what was swapped in), so the next
    // trap started 304 + |bridge frame| bytes lower, and the trap stack descended monotonically,
    // one frame per trap, until it would run off the bottom.
    //
    // Writing a1 fixes it at the source: every successful return leaves the next entry starting
    // from the same fixed address. sp is loaded directly from the frame's saved x2 below, so the
    // interrupted sp still round-trips exactly and no register semantics change.
    csrw sscratch, a1
    // Restore GPRs from the frame.
    ld x1,   0(a0)
    ld x3,  16(a0)
    ld x4,  24(a0)
    ld x5,  32(a0)
    ld x6,  40(a0)
    ld x7,  48(a0)
    ld x8,  56(a0)
    ld x9,  64(a0)
    // x10 (a0) restored last so we can keep using the pointer.
    ld x11, 80(a0)
    ld x12, 88(a0)
    ld x13, 96(a0)
    ld x14, 104(a0)
    ld x15, 112(a0)
    ld x16, 120(a0)
    ld x17, 128(a0)
    ld x18, 136(a0)
    ld x19, 144(a0)
    ld x20, 152(a0)
    ld x21, 160(a0)
    ld x22, 168(a0)
    ld x23, 176(a0)
    ld x24, 184(a0)
    ld x25, 192(a0)
    ld x26, 200(a0)
    ld x27, 208(a0)
    ld x28, 216(a0)
    ld x29, 224(a0)
    ld x30, 232(a0)
    ld x31, 240(a0)
    // Restore the interrupted sp directly from the frame's saved x2, then a0 last (the frame
    // pointer is still needed for that load).
    ld sp,   8(a0)
    ld a0,  72(a0)
    sret

    // 199E-R1 — dedicated S-mode supervisor-timer return tail.
    //
    // Differs from the generic tail in exactly one way, and it is the whole point: `sscratch` is
    // reset to the TRUE trap-stack top (passed in a1) rather than to the saved sp. The generic
    // tail leaves `sscratch` holding the bridge's sp at call time, which drifts one bridge frame
    // lower on every trap; inheriting that would walk each successive S-mode timer frame further
    // down the stack. Re-pointing it at the fixed top makes every accepted timer interrupt land
    // its frame at the same address, indefinitely.
    //
    // sp is restored from the frame's saved x2, i.e. the interrupted kernel sp, so the `wfi`
    // loop resumes on its own stack. `sstatus` is restored unchanged, so SPP stays Supervisor
    // and `sret` restores SIE from SPIE.
    .global yarm_riscv64_s_mode_timer_return
    .type yarm_riscv64_s_mode_timer_return, @function
yarm_riscv64_s_mode_timer_return:
    // a0 = *const RiscvTrapFrame, a1 = trap stack top for the next S-mode entry.
    ld t0, 248(a0)
    csrw sepc, t0
    ld t0, 256(a0)
    csrw sstatus, t0
    csrw sscratch, a1
    ld x1,   0(a0)
    ld x3,  16(a0)
    ld x4,  24(a0)
    ld x5,  32(a0)
    ld x6,  40(a0)
    ld x7,  48(a0)
    ld x8,  56(a0)
    ld x9,  64(a0)
    ld x11, 80(a0)
    ld x12, 88(a0)
    ld x13, 96(a0)
    ld x14, 104(a0)
    ld x15, 112(a0)
    ld x16, 120(a0)
    ld x17, 128(a0)
    ld x18, 136(a0)
    ld x19, 144(a0)
    ld x20, 152(a0)
    ld x21, 160(a0)
    ld x22, 168(a0)
    ld x23, 176(a0)
    ld x24, 184(a0)
    ld x25, 192(a0)
    ld x26, 200(a0)
    ld x27, 208(a0)
    ld x28, 216(a0)
    ld x29, 224(a0)
    ld x30, 232(a0)
    ld x31, 240(a0)
    // Restore the interrupted kernel sp from the frame's saved x2, then a0 last.
    ld sp,   8(a0)
    ld a0,  72(a0)
    sret
"#
);

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
#[repr(C, align(16))]
pub(crate) struct RiscvTrapFrame {
    pub(crate) regs: [u64; 31],     // x1..x31 (x0 omitted) at offsets 0..=240
    pub(crate) sepc: u64,           // 248
    pub(crate) sstatus: u64,        // 256
    pub(crate) scause: u64,         // 264
    pub(crate) stval: u64,          // 272
    pub(crate) _reserved: [u64; 3], // 280, 288, 296
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
impl RiscvTrapFrame {
    // Register-index helpers (xN -> regs[N-1]).
    pub(crate) const RA: usize = 0; // x1
    pub(crate) const SP: usize = 1; // x2
    pub(crate) const GP: usize = 2; // x3
    pub(crate) const TP: usize = 3; // x4
    pub(crate) const A0: usize = 9; // x10
    pub(crate) const A1: usize = 10; // x11
    pub(crate) const A2: usize = 11; // x12
    pub(crate) const A3: usize = 12; // x13
    pub(crate) const A4: usize = 13; // x14
    pub(crate) const A5: usize = 14; // x15
    pub(crate) const A7: usize = 16; // x17
    pub(crate) const S2: usize = 17; // x18 (callee-saved; banks fork return child_tid)
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
#[repr(C)]
struct RiscvEnterUserCtx {
    satp: u64,      // 0
    sepc: u64,      // 8
    user_sp: u64,   // 16
    kernel_sp: u64, // 24
    a0: u64,        // 32
    a1: u64,        // 40
    a2: u64,        // 48
    a3: u64,        // 56
    a4: u64,        // 64
    a5: u64,        // 72
    tp: u64,        // 80
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
unsafe extern "C" {
    fn yarm_riscv64_enter_user(ctx: *const RiscvEnterUserCtx) -> !;
    /// 199E-R1(B): `stack_top` is the CANONICAL per-hart trap-stack top this return must leave in
    /// `sscratch`, so the next trap on this hart starts from a fixed address instead of one frame
    /// lower each time.
    fn yarm_riscv64_trap_return(frame: *const RiscvTrapFrame, stack_top: u64) -> !;
    /// 199E-R1 dedicated S-mode supervisor-timer return: restores the interrupted kernel
    /// context and re-points `sscratch` at `stack_top` for the next accepted interrupt.
    fn yarm_riscv64_s_mode_timer_return(frame: *const RiscvTrapFrame, stack_top: u64) -> !;
    static yarm_riscv64_trap_vector: u8;
}

/// Trap-time `SharedKernel` pointer, installed by `run_with_prepared_kernel`
/// after `Bootstrap::init_shared_static` has constructed the boot-owned
/// `SharedKernel` in `.bss` (BOOTSTRAP_SHARED_KERNEL). The Rust trap bridge
/// loads this to dispatch through the Stage 196A RISC-V shared wrapper
/// (`handle_riscv_trap_entry_shared`), which owns the bounded `with_cpu`
/// broad-lock phase and the post-lock drain — the direct-call raw
/// `&'static mut KernelState` path is retired. Null until installed; once set
/// the pointer outlives all traps because BOOTSTRAP_SHARED_KERNEL lives in
/// .bss (inside the kernel-shared Sv39 gigapage) for the life of the kernel.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static RISCV_TRAP_SHARED_KERNEL_PTR: core::sync::atomic::AtomicPtr<crate::runtime::SharedKernel> =
    core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
pub(crate) fn install_riscv_trap_shared_kernel(shared: &'static crate::runtime::SharedKernel) {
    RISCV_TRAP_SHARED_KERNEL_PTR.store(
        shared as *const _ as *mut _,
        core::sync::atomic::Ordering::SeqCst,
    );
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
pub(crate) fn trap_shared_kernel_riscv() -> Option<&'static crate::runtime::SharedKernel> {
    let ptr = RISCV_TRAP_SHARED_KERNEL_PTR.load(core::sync::atomic::Ordering::SeqCst);
    if ptr.is_null() {
        None
    } else {
        // SAFETY: the pointer was installed from a `&'static SharedKernel`
        // (BOOTSTRAP_SHARED_KERNEL, .bss) and is never mutated after install,
        // so re-forming a shared reference is sound.
        Some(unsafe { &*(ptr as *const crate::runtime::SharedKernel) })
    }
}

/// Set once we have observed at least one successful round-trip
/// (handle -> restore -> sret -> RISCV_USER_RESUMED). After that the
/// RISCV_LIVEEEEEEE marker is emitted and further round-trips drop to a
/// concise "RISCV_SYSCALL_ROUNDTRIP_OK" so the log stays readable.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static RISCV_FIRST_ROUNDTRIP_LOGGED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

// Stage 196A: the S-mode trap runs the ENTIRE syscall dispatch on this dedicated
// trap stack (the trap vector swaps sp←sscratch = `riscv_trap_stack_top`). The
// deepest RISC-V dispatch chain (IPC cap-transfer / SpawnV5 / fork, with large
// on-stack `no_std` temporaries) uses well over 256 KiB — the former **16 KiB**
// stack was a PRE-EXISTING latent overflow: deep traps had been silently
// clobbering whatever `.bss` sat below the stack, tolerated only because the
// corrupted bytes happened to land on benign/padding statics. Stage 196A's new
// default-off oracle flag landed in that blast radius and made the overflow
// visible as a non-deterministic false→true flip (which vanished at ≥1 MiB but
// not at 256 KiB — bounding the deepest dispatch between 256 KiB and 1 MiB).
// Size the trap stack at 2 MiB for solid headroom over the observed worst case.
// It lives in `.bss` (NOLOAD, inside the kernel-shared gigapage), so it costs
// RAM only — not image size — and the 16 MiB boot stack dwarfs it.
//
// TODO(riscv-trap-stack-debt): 2 MiB is an **emergency correctness size**, not a
// measured bound. Before RISC-V SMP scaling (a per-hart trap stack of this size
// multiplies RAM cost), future work MUST: (1) measure the true maximum trap-time
// stack depth (e.g. a stack-canary/watermark pass over the deepest dispatch
// chains); (2) shrink the large on-stack `no_std` temporaries in the deepest
// paths (IPC cap-transfer / SpawnV5 / fork) so the trap stack can be reduced;
// (3) only then lower this size to the measured worst case + margin. Do NOT
// reduce it before that measurement — the 16 KiB overflow was silent.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
const RISCV_TRAP_STACK_SIZE: usize = 2 * 1024 * 1024;
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
#[repr(align(16))]
struct RiscvTrapStack([u8; RISCV_TRAP_STACK_SIZE]);
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static mut RISCV_TRAP_STACK: RiscvTrapStack = RiscvTrapStack([0; RISCV_TRAP_STACK_SIZE]);

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn riscv_trap_stack_top() -> u64 {
    let base = core::ptr::addr_of!(RISCV_TRAP_STACK) as u64;
    (base + (RISCV_TRAP_STACK_SIZE as u64)) & !0xf
}

/// The CANONICAL trap-stack top of logical CPU `cpu` — the value its idle boundary installs into
/// `sscratch`. QEMU-SMP3: per CPU, because a dispatching secondary parks at its own boundary on
/// its own stack; `None` for a CPU with no published trap stack, which then arms nothing.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
pub(crate) fn riscv_trap_stack_top_for_cpu(cpu: usize) -> Option<u64> {
    use core::sync::atomic::Ordering;
    if cpu == crate::arch::platform_constants::BOOTSTRAP_CPU_ID as usize {
        return Some(riscv_trap_stack_top());
    }
    for slot in 0..QEMU_VIRT_HSM_SECONDARY_HART_LIMIT {
        if RISCV64_SECONDARY_CPU_IDS[slot].load(Ordering::Acquire) == cpu {
            let top = RISCV64_SECONDARY_TRAP_STACK_TOPS[slot].load(Ordering::Acquire);
            return (top != 0).then_some((top as u64) & !0xf);
        }
    }
    None
}

/// KTHREAD1 — the logical CPU whose CANONICAL trap-stack top is `top`, or `None` when `top` is no
/// CPU's canonical top. The kernel-thread trap handler reads `sscratch` (left at this hart's top by
/// every return path) and requires an exact match, so the hardware's answer is checked, not assumed.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
pub(crate) fn riscv_cpu_of_canonical_trap_stack_top(
    top: usize,
) -> Option<crate::kernel::scheduler::CpuId> {
    use core::sync::atomic::Ordering;
    if top as u64 == riscv_trap_stack_top() {
        return Some(crate::kernel::scheduler::CpuId(
            crate::arch::platform_constants::BOOTSTRAP_CPU_ID,
        ));
    }
    for slot in 0..QEMU_VIRT_HSM_SECONDARY_HART_LIMIT {
        let t = RISCV64_SECONDARY_TRAP_STACK_TOPS[slot].load(Ordering::Acquire);
        let cpu = RISCV64_SECONDARY_CPU_IDS[slot].load(Ordering::Acquire);
        if t != 0 && (t & !0xf) == top && cpu != usize::MAX && cpu <= u8::MAX as usize {
            return Some(crate::kernel::scheduler::CpuId(cpu as u8));
        }
    }
    None
}

/// KTHREAD1 — a trap on a kernel thread that is not a serviced interrupt is kernel-fatal.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
pub(crate) fn kthread_fatal_halt() -> ! {
    riscv_trap_halt("kthread_fault")
}

/// KTHREAD1 — the CPU running the kernel thread whose stack holds `sp`, when that thread is the one
/// resident on its home CPU. `None` for any other stack.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn kthread_executing_cpu(sp: usize) -> Option<crate::kernel::scheduler::CpuId> {
    let pool = &trap_shared_kernel_riscv()?.kthreads;
    let slot = pool.slot_of_stack_addr(sp)?;
    (0..crate::kernel::scheduler::MAX_CPUS)
        .map(|c| crate::kernel::scheduler::CpuId(c as u8))
        .find(|&c| pool.resident_on(c).is_some_and(|id| id.slot() == slot))
}

/// QEMU-SMP3 witness — the logical CPU executing this kernel code, from `sscratch`. On every trap
/// entry the vector leaves `sscratch` at the trapping hart's canonical trap-stack top, and a
/// released secondary set it to its own before its first trap, so the region lookup names the
/// hart; before the boot hart's first user entry it resolves to CPU 0, the only hart running then.
#[cfg(all(
    feature = "riscv64-smp3-witness",
    not(feature = "hosted-dev"),
    target_arch = "riscv64"
))]
pub(crate) fn riscv_current_logical_cpu() -> crate::kernel::scheduler::CpuId {
    let top: usize;
    unsafe {
        core::arch::asm!("csrr {0}, sscratch", out(reg) top, options(nostack, nomem, preserves_flags));
    }
    riscv_logical_cpu_for_trap_frame(top.wrapping_sub(16))
}

/// AP-SCHED1 — the logical CPU executing this code, from the stack it runs on. Every kernel path
/// after boot runs on its hart's own trap stack (the vector switches to it on entry), and the
/// bridge already derives the trapping CPU the same way from its frame; a stack outside every
/// secondary region is the boot hart's.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
pub(crate) fn riscv_executing_cpu() -> crate::kernel::scheduler::CpuId {
    use core::sync::atomic::Ordering;
    let sp: usize;
    unsafe {
        core::arch::asm!("mv {0}, sp", out(reg) sp, options(nostack, nomem, preserves_flags));
    }
    // KTHREAD1: a kernel thread runs on its own stack, which is in no trap-stack region — the
    // region lookup below would name the boot CPU for it. Its CPU is the one whose residency
    // record names that stack's slot.
    if let Some(cpu) = kthread_executing_cpu(sp) {
        return cpu;
    }
    let on_trap_stack = riscv_logical_cpu_for_trap_frame(sp);
    if on_trap_stack.0 != crate::arch::platform_constants::BOOTSTRAP_CPU_ID {
        return on_trap_stack;
    }
    // A released secondary runs its admission on its BOOT stack, before its first trap. The boot
    // stacks are indexed by logical CPU (AP-SCHED3 §A), so the CPU is the stack's own index.
    for cpu in 1..=crate::arch::riscv_hart_admission::SECONDARY_STACK_SLOTS {
        let Some(top) = secondary_boot_stack_top_for_cpu(cpu) else {
            continue;
        };
        if sp < top && sp >= top - RISCV64_SECONDARY_BOOT_STACK_BYTES {
            // Only a CPU some hart actually claimed runs on its stack.
            let claimed = (0..QEMU_VIRT_HSM_SECONDARY_HART_LIMIT)
                .any(|slot| RISCV64_SECONDARY_CPU_IDS[slot].load(Ordering::Acquire) == cpu);
            if claimed {
                return crate::kernel::scheduler::CpuId(cpu as u8);
            }
        }
    }
    on_trap_stack
}

/// QEMU-SMP3 — the hart id of logical CPU `cpu`: the boot hart for CPU 0, otherwise the slot (=
/// hart id) whose validated, claimed mapping names `cpu`. A scheduler index is never assumed to be
/// a hart id.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
pub(crate) fn hart_id_of_logical_cpu(cpu: usize) -> Option<usize> {
    use core::sync::atomic::Ordering;
    if cpu == crate::arch::platform_constants::BOOTSTRAP_CPU_ID as usize {
        return Some(boot_hart_id());
    }
    (0..QEMU_VIRT_HSM_SECONDARY_HART_LIMIT)
        .find(|&slot| RISCV64_SECONDARY_CPU_IDS[slot].load(Ordering::Acquire) == cpu)
}

#[cfg(any(feature = "hosted-dev", not(target_arch = "riscv64")))]
pub(crate) fn hart_id_of_logical_cpu(_cpu: usize) -> Option<usize> {
    None
}

/// The published trap-stack region `(base, top)` of secondary `slot`, or `None` when unclaimed.
/// QEMU-SMP3: the region size is published with the top, because the dispatching secondary's
/// trap stack is not the 4 KiB slot stack.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn secondary_trap_stack_region(slot: usize) -> Option<(usize, usize)> {
    use core::sync::atomic::Ordering;
    let top = RISCV64_SECONDARY_TRAP_STACK_TOPS[slot].load(Ordering::Acquire);
    if top == 0 {
        return None;
    }
    let size = RISCV64_SECONDARY_TRAP_STACK_SIZES[slot].load(Ordering::Acquire);
    Some((top.saturating_sub(size), top))
}

/// 199E-R1(B) — the CANONICAL trap-stack top for whichever hart owns `frame_ptr`.
///
/// Every trap frame is allocated on the trapping hart's own trap stack, so the frame's address
/// names the hart. This resolves it with the SAME region matching `riscv_logical_cpu_for_trap_frame`
/// uses, which is what keeps per-hart stack ownership from aliasing: a secondary's return restores
/// ITS top, never the boot hart's. A frame outside every published secondary region belongs to the
/// boot hart, exactly as that function concludes.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn riscv_canonical_trap_stack_top_for_frame(frame_ptr: usize) -> u64 {
    for slot in 0..QEMU_VIRT_HSM_SECONDARY_HART_LIMIT {
        let Some((base, top)) = secondary_trap_stack_region(slot) else {
            continue;
        };
        if frame_ptr >= base && frame_ptr < top {
            return (top as u64) & !0xf;
        }
    }
    riscv_trap_stack_top()
}

/// S-mode trap bridge. Builds a generic `TrapFrame` from the saved RISC-V
/// register frame, dispatches through the existing
/// `crate::arch::riscv64::trap::handle_trap_entry` Rust path (which decodes
/// the trap event, advances sepc by +4 on user ecalls, runs the syscall
/// dispatcher, and reapplies the resumed thread's `UserRegisterContext`),
/// writes the syscall return values back into the saved frame, then tail-calls
/// the asm restore/sret tail. The bridge is `-> !` because the asm tail does
/// not return.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
#[unsafe(no_mangle)]
extern "C" fn yarm_riscv64_trap_bridge(frame_ptr: *mut RiscvTrapFrame) -> ! {
    const EXC_USER_ECALL: usize = 8;
    let frame = unsafe { &mut *frame_ptr };
    let scause = frame.scause as usize;
    let sepc = frame.sepc as usize;
    let stval = frame.stval as usize;
    let sstatus = frame.sstatus as usize;
    let user_sp = frame.regs[RiscvTrapFrame::SP] as usize;
    let from_u = (sstatus >> 8) & 1 == 0;
    let first_trap = !RISCV_FIRST_ROUNDTRIP_LOGGED.load(core::sync::atomic::Ordering::Acquire);
    if first_trap {
        early_marker!(
            "RISCV_TRAP_ENTER scause=0x{:x} sepc=0x{:x} stval=0x{:x} sstatus=0x{:x} spp={} from_u={} user_sp=0x{:x}",
            scause,
            sepc,
            stval,
            sstatus,
            (sstatus >> 8) & 1,
            from_u as u8,
            user_sp
        );
        early_marker!(
            "RISCV_FIRST_USER_TRAP scause=0x{:x} sepc=0x{:x} stval=0x{:x}",
            scause,
            sepc,
            stval
        );
    }

    // Stage 196A: the bridge no longer holds a persistent raw `&'static mut
    // KernelState`. It borrows the boot-owned `SharedKernel` and performs every
    // kernel interaction through its domain owners; no whole-state reference exists (BLR1).
    // BLR1: and never before the boot state is published.
    crate::runtime::refuse_shared_entry_during_boot_exclusive("riscv64_trap_bridge");
    let Some(shared) = trap_shared_kernel_riscv() else {
        early_marker!("RISCV_TRAP_HANDLE_FAILED reason=no_trap_shared_kernel");
        riscv_trap_halt("no_trap_shared_kernel");
    };
    // Stage 199D link 7: DERIVE the trapping CPU from the frame pointer rather than assuming the
    // bootstrap hart. Every trap frame is allocated on the trapping hart's own trap stack (the
    // vector's first act is `csrrw sp, sscratch, sp`), so matching the frame against the
    // published per-hart trap-stack regions names the hart authoritatively. A frame outside every
    // secondary region is the boot hart's, which reproduces the previous constant exactly.
    //
    // The d82ef8de narrow-snapshot proof rested on "the bridge always passes BOOTSTRAP_CPU_ID on
    // a BSP-only architecture". That premise is NOT silently deleted — it is replaced by a
    // per-hart one: `current_tid_split_read(cpu)` and `with_cpu(cpu, ..)` both resolve to
    // `current_tid_on(cpu)` for whatever `cpu` is derived here, and only the boot hart can reach
    // this bridge while the secondaries park with every interrupt admission disabled and never
    // enter userspace. See `stage199d_riscv_secondary_trap_ready`.
    let cpu = riscv_logical_cpu_for_trap_frame(frame_ptr as usize);
    // QEMU-SMP3 witness: every supervisor entry on this hart, from either origin.
    #[cfg(feature = "riscv64-smp3-witness")]
    crate::arch::riscv64::smp3_witness::note_supervisor_entry(cpu);
    // 199E-R1(B): the same frame pointer names the hart whose trap-stack top this return
    // must restore, so the next trap on THIS hart starts from its own fixed address.
    let canonical_top = riscv_canonical_trap_stack_top_for_frame(frame_ptr as usize);
    // Stage 199D (RISC-V readiness blocker 2): the ENTERING identity comes from the rank-1
    // scheduler seam, not the broad lock. `with_cpu(cpu, |k| k.current_tid())` resolves to
    // `current_tid_on(current_cpu)` AFTER `set_current_cpu(cpu)` rebinds it, so on this bridge —
    // which always passes `BOOTSTRAP_CPU_ID` on a BSP-only architecture — it is the same
    // `current_tid_on(cpu)` this seam reads directly. The rebind it also performed is idempotent
    // here for the same reason (see `riscv_current_cpu_binding_is_invariant`), so dropping the
    // broad acquisition drops no state change. Taken at the SAME program boundary as before.
    let entering_tid = shared.current_tid_split_read(cpu).unwrap_or(0);
    // 199E-R1(A): record the SECOND accepted origin, naming the task that was interrupted.
    //
    // A supervisor timer interrupt taken while U-mode was running enters the ordinary bridge and
    // reaches the same arch-neutral `Trap::TimerInterrupt` arm — and therefore the same single
    // re-arm point — as one taken from the audited S-mode idle boundary. Recording it here, where
    // the trapping identity is already resolved, is what lets a live log show BOTH that the timer
    // is periodic across both origins and that each U-origin interrupt returned to the SAME user
    // client rather than landing somewhere else. Bounded emission; no new marker family.
    if from_u && crate::arch::riscv64::timer::is_user_origin_timer_trap(scause) {
        crate::arch::riscv64::timer::record_user_origin_timer_irq(entering_tid);
    }
    // Canonical 199E-R1D: no decision may be inherited across traps. A resume decision published
    // on a trap that then diverged (fatal halt, kernel idle) must not authorize a verbatim
    // restore on the NEXT one, so every trap starts from a cleared flag. This is a clear, not a
    // take: it consumes no authorization and can never be mistaken for one.
    crate::kernel::boot::riscv_async_resume_clear(cpu.0 as usize);
    // Canonical 199E-R2: the syscall-continuation decision is cleared on exactly the same terms
    // and at exactly the same point. The two decisions are mutually exclusive at a write-back,
    // so letting either survive a diverged trap would let the next one pick the wrong one of the
    // three conventions.
    crate::kernel::boot::riscv_syscall_continuation_clear(cpu.0 as usize);

    // ── Phase: SAVE_DONE ────────────────────────────────────────────────
    if first_trap {
        early_marker!(
            "RISCV_TRAP_SAVE_BEGIN tid={} scause=0x{:x} sepc=0x{:x} stval=0x{:x}",
            entering_tid,
            scause,
            sepc,
            stval
        );
        early_marker!(
            "RISCV_TRAP_SAVE_DONE tid={} scause=0x{:x} sepc=0x{:x} stval=0x{:x}",
            entering_tid,
            scause,
            sepc,
            stval
        );
    }

    if !from_u {
        // ── 199E-R1: the ONE accepted S-mode trap ────────────────────────────────────────────
        //
        // A supervisor timer interrupt taken from the audited kernel-idle boundary is the only
        // S-mode entry this bridge admits. The predicate is mechanical — interrupt bit set,
        // supervisor-timer cause, `sstatus.SPP` = Supervisor, and the boundary latch armed by
        // `arm_one_shot_timer_and_enable` immediately before it enabled `sstatus.SIE`. Anything
        // else falls through to the fail-closed halt below, exactly as before.
        //
        // The interrupted context is `riscv_trap_halt`'s `wfi` loop, which is `-> !` and keeps
        // nothing live across the `wfi`. That is what makes it sound to run this handler on the
        // same trap stack: the outer frame it overlays is already dead.
        // QEMU-SMP3: the latch is THIS CPU's — a secondary parks at its own boundary, and one
        // hart's arrival there says nothing about where another hart is.
        if crate::arch::riscv64::timer::is_accepted_s_mode_timer_trap(
            scause,
            sstatus,
            crate::arch::riscv64::timer::s_mode_timer_boundary_armed(cpu.0 as usize),
        ) {
            return riscv_s_mode_timer_trap(shared, cpu, frame, sepc, sstatus);
        }
        // ── QEMU-SMP3: the reschedule IPI taken at the same armed idle boundary ─────────────
        //
        // A supervisor SOFTWARE interrupt: interrupt bit, code 1, SPP = Supervisor and this CPU's
        // latch armed — the timer's predicate with the software cause. It is never a claim: the
        // firmware raised `sip.SSIP` on this hart and the entry owner below clears it.
        if crate::arch::riscv64::ipi::is_accepted_s_mode_software_trap(
            scause,
            sstatus,
            crate::arch::riscv64::timer::s_mode_timer_boundary_armed(cpu.0 as usize),
        ) {
            riscv_s_mode_software_trap(shared, cpu, frame, sepc);
        }
        // ── QEMU-IRQ1 §2: the SECOND accepted S-mode trap, witness builds only ──────────────
        //
        // A supervisor EXTERNAL interrupt taken at the same audited kernel-idle boundary, and only
        // once the witness owner has enabled a source. The predicate requires the interrupt bit,
        // so no supervisor exception can ever pass it; it requires SPP = Supervisor and the armed
        // idle latch, exactly as the timer's does. Everything else still falls through to the
        // fail-closed halt below.
        #[cfg(feature = "riscv-uart-irq-witness")]
        if crate::arch::riscv64::plic::is_accepted_s_mode_external_trap(
            scause,
            sstatus,
            crate::arch::riscv64::timer::s_mode_timer_boundary_armed(cpu.0 as usize),
            crate::arch::riscv64::uart_irq_witness::external_admission_armed(),
        ) {
            riscv_s_mode_external_trap(shared, cpu, frame, sepc);
        }
        // The trap was taken from S-mode — kernel fault. We have no fallback
        // path; report and halt with the named step so the user sees the
        // exact failure point rather than a silent loop.
        early_marker!(
            "RISCV_TRAP_UNHANDLED scause=0x{:x} sepc=0x{:x} stval=0x{:x} sstatus=0x{:x} reason=trap_from_s_mode",
            scause,
            sepc,
            stval,
            sstatus
        );
        riscv_trap_halt("trap_from_s_mode");
    }

    // Build the generic TrapFrame from the saved register file.
    let mut tframe = crate::kernel::trapframe::TrapFrame::zeroed();
    // For ecall we pre-advance saved_pc by 4 so the TCB snapshot taken inside
    // `sync_current_thread_from_frame` captures sepc+4 as the post-ecall PC.
    // This is the sole PC-advance for RISC-V ecalls: handle_trap_entry (Stage
    // 163L+) does NOT add its own +4 because restore_arch_thread_state reloads
    // saved_pc from the TCB (sepc+4), and a redundant +4 would double-advance
    // to sepc+8 causing an instruction page fault (Stage 163M regression fix).
    // Without this pre-advance the blocked task's TCB would hold the raw ecall
    // address, causing an infinite ecall loop on resume.
    let advance = if scause == EXC_USER_ECALL { 4 } else { 0 };
    tframe.set_saved_pc(sepc + advance);
    tframe.set_saved_sp(user_sp);
    // user_gprs[i] mirrors xN where i = N (slot 0 = x0 = 0).
    tframe.set_user_gpr(0, 0); // x0
    for n in 1..32usize {
        tframe.set_user_gpr(n, frame.regs[n - 1] as usize);
    }
    // RISC-V Linux-style syscall ABI: a7 = syscall number, a0..a5 = args.
    if scause == EXC_USER_ECALL {
        tframe.set_syscall_num(frame.regs[RiscvTrapFrame::A7] as usize);
        tframe.set_arg(0, frame.regs[RiscvTrapFrame::A0] as usize);
        tframe.set_arg(1, frame.regs[RiscvTrapFrame::A1] as usize);
        tframe.set_arg(2, frame.regs[RiscvTrapFrame::A2] as usize);
        tframe.set_arg(3, frame.regs[RiscvTrapFrame::A3] as usize);
        tframe.set_arg(4, frame.regs[RiscvTrapFrame::A4] as usize);
        tframe.set_arg(5, frame.regs[RiscvTrapFrame::A5] as usize);
        if first_trap {
            early_marker!("RISCV_FIRST_USER_SYSCALL nr={}", tframe.syscall_num());
            early_marker!(
                "RISCV_SYSCALL_DECODE nr={} a0=0x{:x} a1=0x{:x} a2=0x{:x} a3=0x{:x} a4=0x{:x} a5=0x{:x}",
                tframe.syscall_num(),
                tframe.arg(0),
                tframe.arg(1),
                tframe.arg(2),
                tframe.arg(3),
                tframe.arg(4),
                tframe.arg(5)
            );
            early_marker!(
                "RISCV_TRAP_HANDLE_BEGIN tid={} nr={}",
                entering_tid,
                tframe.syscall_num()
            );
        }
    }

    // For ecall the pre-advanced PC (sepc+4) is snapshotted into the TCB by
    // `sync_current_thread_from_frame`. Stage 163L's restore_arch_thread_state
    // reloads that sepc+4 into tframe.saved_pc; handle_trap_entry does NOT apply
    // its own +4 (Stage 163M fix), so the net resumed PC is sepc+4 exactly once.
    // ── U9-IRQ-FINAL §1 — THE claim, read once, here ──────────────────────────────────────
    //
    // This is the trap's entry owner and the only place a claim may be taken. Reading the PLIC
    // claim/complete register DEQUEUES the highest-priority pending source for this context and
    // marks it in flight until the matching completion is written, so it must happen exactly
    // once per trap — which rules out `decode_trap_context`, called several times below.
    //
    // Three restrictions are preserved rather than widened:
    //
    // * PRIVILEGE. This point is past the `if !from_u` block, which admits exactly one S-mode
    //   trap (the audited kernel-idle timer, which returns above) and halts on everything else.
    //   A claim is therefore only ever read for a trap taken from U-mode, exactly as before.
    // * CAUSE. Only a supervisor external interrupt claims. Every other trap carries `None`, and
    //   a `None` claim is what keeps the whole external family out of the Unknown arm.
    // * REACHABILITY. `claim_external_interrupt_once` refuses when the controller is not
    //   configured or when its claim register is not mapped under the address space this trap
    //   was taken in. On QEMU virt the latter is the standing answer — the PLIC window sits
    //   below RAM and no user ASID maps it — and reading anyway would raise a supervisor load
    //   fault that lands in `riscv_trap_halt("trap_from_s_mode")`.
    //
    // No source is enabled, no priority is written and no driver is introduced by any of this.
    const IRQ_SUPERVISOR_EXTERNAL_CAUSE: usize = 9;
    const SCAUSE_INTERRUPT_BIT: usize = 1usize << 63;
    let is_external_interrupt = (scause & SCAUSE_INTERRUPT_BIT) != 0
        && (scause & !SCAUSE_INTERRUPT_BIT) == IRQ_SUPERVISOR_EXTERNAL_CAUSE;
    let external_claim = if is_external_interrupt {
        let claim = crate::arch::external_irq_claim::claim_external_interrupt_once();
        early_marker!(
            "RISCV_EXTIRQ_CLAIM_READ tid={} outcome={} claims=1",
            entering_tid,
            claim.marker()
        );
        #[cfg(feature = "riscv-uart-irq-witness")]
        if claim.in_flight().is_some() {
            crate::arch::riscv64::uart_irq_witness::note_claim_origin(false, sepc, entering_tid);
        }
        Some(claim)
    } else {
        None
    };
    // ── QEMU-SMP3 — THE software-interrupt consumption, taken once, here ────────────────────
    //
    // The U-origin twin of the idle-boundary route: this trap's entry owner clears `sip.SSIP`
    // and THEN swaps this CPU's mailbox, exactly once, and carries what it consumed. The
    // interrupted task keeps running (the wrapper settles it `return_to_interrupted`); the woken
    // work is on this CPU's run queue for its next scheduling point.
    let software_interrupt = if crate::arch::riscv64::ipi::is_software_interrupt(scause) {
        let arrival = crate::arch::riscv64::ipi::take_arrival(
            cpu,
            crate::arch::riscv64::ipi::ArrivalOrigin::User,
        );
        // AP-scheduling witness: a reschedule IPI taken from user mode (outside the idle
        // boundary), so a wake that lost the race to the idle CPU's own timer is told apart from
        // one whose IPI never came.
        #[cfg(feature = "riscv64-apsched-witness")]
        if arrival.sources != 0 {
            crate::kernel::apsched_witness::note_sgi_elsewhere(cpu, 1);
        }
        #[cfg(feature = "riscv64-smp3-witness")]
        crate::arch::riscv64::smp3_witness::note_arrival(
            cpu,
            arrival,
            sepc,
            entering_tid,
            sstatus as u64,
        );
        Some(arrival)
    } else {
        None
    };
    let ctx = crate::arch::riscv64::trap::Riscv64TrapContext {
        scause,
        stval,
        epc: sepc,
        external_claim,
        software_interrupt,
        // BL4a: a U-origin trap interrupted a running task, not the idle boundary.
        idle_boundary: false,
    };
    // Stage 196A: route through the RISC-V shared trap-entry wrapper. It owns the
    // `GLOBAL_LOCK_DROP_TRAP_PATH_ACTIVE` flag lifecycle, runs the UNCHANGED
    // canonical handler inside a bounded `with_cpu` broad-lock phase, and drains
    // post-lock work after the guard drops. The split dispatcher declines every
    // RISC-V syscall (zero retirement classes enabled in this foundation stage).
    let handle_result =
        crate::arch::riscv64::trap::handle_riscv_trap_entry_shared(shared, cpu, ctx, &mut tframe);

    // Stage 197B: match the EXPLICIT typed trap-entry outcome. Intentional idle is a first-class
    // SUCCESS variant (`EnterKernelIdle`) tagged with a typed reason — it is no longer inferred
    // from an `Err(Internal)` + `current == None` sentinel. A genuine failure stays on the `Err`
    // channel and can NEVER be read as idle: it always takes the fatal `RISCV_TRAP_HANDLE_FAILED`
    // path regardless of `current`.
    use crate::arch::riscv64::trap::{RiscvIdleReason, RiscvTrapEntryOutcome};
    match handle_result {
        // Same-task return or an incoming-task switch: fall through to the normal register
        // write-back + `sret` path below (which re-derives the resumed task from `current`).
        Ok(RiscvTrapEntryOutcome::ReturnToCurrent)
        | Ok(RiscvTrapEntryOutcome::ReturnToIncoming) => {}
        // Intentional kernel idle (FutexWait no-incoming, or the terminal all-blocked idle).
        Ok(RiscvTrapEntryOutcome::EnterKernelIdle { reason }) => {
            // INVARIANT (not the control-flow discriminator): the typed idle outcome already
            // decided we idle; `current == None|Some(0)` must hold. A live current here is a bug —
            // treat it as a fatal invariant violation, NEVER as idle-into-a-live-task.
            let cur = shared.current_tid_split_read(cpu).unwrap_or(0);
            if cur != 0 {
                early_marker!(
                    "RISCV_TYPED_IDLE_INVARIANT_VIOLATION reason={:?} current={}",
                    reason,
                    cur
                );
                riscv_trap_halt("typed_idle_invariant_violation");
            }
            let reason_str = match reason {
                RiscvIdleReason::FutexWaitNoIncoming => "FutexWaitNoIncoming",
                RiscvIdleReason::BlockedIpcNoRunnable => "BlockedIpcNoRunnable",
                // Stage 200D-0D1: an accepted ExitCurrentTask left no runnable task.
                RiscvIdleReason::ExitCurrentTaskNoRunnable => "ExitCurrentTaskNoRunnable",
                // U9-DISPATCH-CPU1 §2: a queue-advancing drain's selection REFUSED, so nothing is
                // current. Reported under its own name so it can never be read as one of the three
                // workload outcomes above — and it passes the `current == None|Some(0)` invariant
                // immediately above by construction, because every refusal that reaches here left
                // the current slot exactly as the publisher cleared it.
                RiscvIdleReason::QueueAdvanceNoIncoming => "QueueAdvanceNoIncoming",
                // U9-RECV-BLOCK2 §2: a recognized receive cleared `current` and could not put the
                // entering incarnation back. It reaches here only after the bridge discharged the
                // settlement's obligations — the completed continuation captured and published,
                // or the task already owned by a dispatcher — so it likewise passes the
                // `current == None|Some(0)` invariant above by construction.
                RiscvIdleReason::BlockUnsettled => "BlockUnsettled",
            };
            crate::yarm_log!("RISCV_TYPED_IDLE_OUTCOME result=ok reason={}", reason_str);
            // U9-DISPATCH-CPU1 D3 — the attribution has to match the reason.
            //
            // `RISCV_KERNEL_IDLE_WAITING_FOR_IO reason=no_runnable_task all_services_blocked` was
            // printed for EVERY typed idle outcome. For the three workload reasons it is true: the
            // caller blocked, or exited, and nothing was runnable. For a queue-advance refusal it
            // is false twice over — the runqueue may hold runnable work and nothing is waiting on
            // I/O — so that line is not emitted for it. What is emitted instead names the actual
            // state, including how much runnable work is still queued here, so a log never claims
            // an idle system when the CPU simply could not take any of the work in front of it.
            match reason {
                RiscvIdleReason::QueueAdvanceNoIncoming => {
                    // U9-DISPATCH-CPU2 §1: read through the rank-1 SCHEDULER seam, not the broad
                    // `SharedKernel::with`. The number and its meaning are unchanged; the
                    // acquisition is not a whole-KernelState lock taken for a log line.
                    let queued = shared.runnable_count_on_cpu_split_read(cpu);
                    crate::yarm_log!(
                        "RISCV_KERNEL_IDLE_QUEUE_ADVANCE_REFUSED cpu={} runnable_queued={} recovery=next_dispatch_on_this_cpu",
                        cpu.0,
                        queued
                    );
                }
                _ => {
                    crate::yarm_log!(
                        "RISCV_KERNEL_IDLE_WAITING_FOR_IO reason=no_runnable_task all_services_blocked"
                    );
                }
            }
            // Safe point per the timer/PLIC bring-up contract: real S-mode trap vector +
            // kernel-state pointer are installed; the service chain has reached stable idle. Both
            // init paths default to deferred and never enable STIE / external-IRQ delivery until
            // explicitly audited. No frame is restored and no `sret` is armed for idle.
            // The PLIC's discovery belongs to the boot hart (its S-mode context); a secondary's
            // idle arrival does not run it.
            if cpu.0 == crate::arch::platform_constants::BOOTSTRAP_CPU_ID {
                let _ = crate::arch::riscv64::plic::init_plic_after_idle_safe_point();
            }
            // Canonical 199E: the timer is already armed (at the boot safe point, before any user
            // task ran), so this boundary no longer arms it. What it owns is the S-ORIGIN
            // admission contract: re-point `sscratch` at the trap-stack top, arm the boundary
            // latch, and enable `sstatus.SIE` — every arrival, because hardware clears `SIE` on
            // each trap entry and without this the idle `wfi` would loop masked and never take
            // the pending timer. Same single audited boundary as before; a strict no-op if the
            // boot arm deferred (no SBI TIME, or not the boot hart).
            // AP-SCHED1 §3: an idle CPU holds no user root. The task that brought it here
            // blocked or exited; keeping its root loaded would make that process's reap, from
            // any CPU, quarantine the whole space. Leave it for the kernel's own (Bare) space
            // first — the resume that ends this idle reloads whichever root it needs.
            crate::arch::hal::leave_user_root(cpu);
            // QEMU-SMP3: per CPU — this CPU's own trap-stack top, latch and unmask request.
            crate::arch::riscv64::timer::reestablish_idle_boundary(cpu.0 as usize);
            // QEMU-IRQ1 witness (AP-SCHED2 §1): an idle ARRIVAL with nothing runnable is an IDLE
            // window — the fixture's gate may let an idle item's byte raise its line here, so it
            // lands on the `wfi` below (fixture synchronization only).
            #[cfg(feature = "riscv-uart-irq-witness")]
            crate::arch::riscv64::uart_irq_witness::gate_at_idle(shared, cpu);
            // KTHREAD1-ACCEPTANCE §3 fixture: record and withdraw (observation only).
            #[cfg(feature = "riscv64-d2-settle-witness")]
            crate::arch::riscv64::d2_settle_witness::at_idle(shared, cpu);
            riscv_idle_halt(cpu, "kernel_idle_awaiting_io");
        }
        // Genuine internal trap-handling failure — NEVER idle, regardless of `current`.
        Err(err) => {
            early_marker!(
                "RISCV_TRAP_HANDLE_FAILED reason=handle_trap_entry_err err={:?}",
                err
            );
            riscv_trap_halt("handle_trap_entry_err");
        }
    }

    if first_trap && scause == EXC_USER_ECALL {
        early_marker!(
            "RISCV_TRAP_HANDLE_DONE status=ok ret0=0x{:x} ret1=0x{:x} ret2=0x{:x} err=0x{:x}",
            tframe.ret0(),
            tframe.ret1(),
            tframe.ret2(),
            tframe.error_code().unwrap_or(0)
        );
    }

    // Write back: handle_trap_entry has already applied the resumed thread's
    // UserRegisterContext to the frame (PC/SP/args/user_gprs). Resolve task
    // switch first so we know whether to source registers from the syscall
    // return path (same task) or from the resumed task's saved
    // `UserRegisterContext.args` (different task; first-run on fresh spawn or
    // resume after IPC block).
    // Stage 199D (RISC-V readiness blocker 2): the RESUME identity comes from the same rank-1
    // seam as the entering snapshot, at the SAME program boundary as before — immediately after
    // the trap-entry wrapper returns and before any register write-back. A HANDLED Phase-1
    // direct transaction therefore returns to userspace without re-entering the broad lock.
    // `unwrap_or(entering_tid)` is unchanged: a missing current still resolves to the entering
    // task, so a stale identity never names some OTHER task.
    let resume_tid = shared.current_tid_split_read(cpu).unwrap_or(entering_tid);
    let task_switched = resume_tid != entering_tid;
    if crate::kernel::boot::ipc_recv_proof_sender_wake_active() {
        crate::yarm_log!(
            "RISCV_FORK_PARENT_A0_EXPORT entering_tid={} resume_tid={} task_switched={} scause={:#x}",
            entering_tid,
            resume_tid,
            task_switched,
            scause
        );
    }

    // ── Canonical 199E-R2: the ONE async-resume decision, taken at the write-back ────────────
    //
    // The identity is resolved HERE, from the same two split reads this write-back already
    // trusts for everything else it does: `resume_tid` above, and the ASID it is about to
    // install into `satp` below. Hoisting the ASID read to this point is what lets the
    // classifier check the tag against the incarnation this boundary is actually entering,
    // rather than against whatever the TCB happens to say about itself.
    //
    // Two outcomes and no third:
    //
    // * SWITCHED — the resumed task is a different one, so its tag (if any) is consumed for its
    //   exact `{tid, asid, preempt_generation}`. A tag that cannot be verified is REFUSED and
    //   cleared, never silently downgraded to the startup rewrite.
    // * NOT SWITCHED — this trap returns to the same task through the ORIGINAL hardware frame,
    //   so no register write-back happens at all and any snapshot staged by this very trap
    //   describes an instant the task runs straight past. It is CANCELLED here. Without this,
    //   repeated no-switch ticks would leave a stale snapshot able to authorize a verbatim
    //   restore of a register file the task abandoned long ago.
    let resume_asid = match shared.task_asid_for_tid_split_read(resume_tid) {
        0 => None,
        raw => Some(crate::kernel::vm::Asid(raw as u16)),
    };
    let async_class = if task_switched {
        shared.take_async_preempt_for_incoming_split(resume_tid, resume_asid)
    } else {
        if shared.cancel_async_preempt_for_split(entering_tid) {
            crate::arch::riscv64::timer::note_async_snapshot_cancelled(entering_tid);
        }
        crate::kernel::task::AsyncResumeClass::Ordinary
    };
    // The decision is published ONLY after a successful consumption, so the write-back below can
    // never observe an authorization that no tag paid for.
    match async_class {
        crate::kernel::task::AsyncResumeClass::AsyncPreempted => {
            crate::kernel::boot::riscv_async_resume_publish(cpu.0 as usize);
        }
        crate::kernel::task::AsyncResumeClass::Refused(reason) => {
            crate::arch::riscv64::timer::note_async_resume_refused(resume_tid, reason);
        }
        crate::kernel::task::AsyncResumeClass::Ordinary => {}
    }

    if task_switched || scause == EXC_USER_ECALL {
        // PC/SP come from the (possibly task-switched) generic frame.
        frame.sepc = tframe.saved_pc() as u64;
        frame.regs[RiscvTrapFrame::SP] = tframe.saved_sp() as u64;

        // Mirror non-SP, non-ABI integer GPRs from the generic frame so non-ABI
        // registers are restored from the resumed task's saved context. SP comes
        // from `saved_sp` (above) and the A0..A5/A7 lanes are written below
        // depending on switch/syscall semantics — including them in this mirror
        // would clobber the canonical SP with the fresh-spawn user_gprs[2]==0 and
        // overwrite the ABI args/returns with stale user_gpr values.
        for n in 1..32usize {
            let i = n - 1;
            if i == RiscvTrapFrame::SP
                || i == RiscvTrapFrame::A0
                || i == RiscvTrapFrame::A1
                || i == RiscvTrapFrame::A2
                || i == RiscvTrapFrame::A3
                || i == RiscvTrapFrame::A4
                || i == RiscvTrapFrame::A5
                || i == RiscvTrapFrame::A7
            {
                continue;
            }
            frame.regs[i] = tframe.user_gpr(n) as usize as u64;
        }

        // ── Canonical 199E-R1D: the THIRD resume state ───────────────────────────────────
        //
        // A task resumed here is in exactly one of three states, and until this stage only two
        // of them existed:
        //
        //   1. FRESH/STARTUP — never run; `a0..a5` carry the startup ABI from the argument
        //      mirror and `a7` comes from its register file, which is all zero (that is also why
        //      `user_gprs` must not be mirrored over the arguments). The same arm resumes an
        //      untagged syscall continuation, whose `a7` is its syscall number (RISCV-ECALL-A7-RET1).
        //   2. SYSCALL / BLOCKED-SYSCALL CONTINUATION — resuming past its own `ecall`; `a0`/`a1`
        //      carry the result lane, published into both mirrors by the completion consumers.
        //   3. ASYNCHRONOUSLY PREEMPTED — interrupted by a timer at an arbitrary instruction.
        //      `a0..a7` are ORDINARY LIVE REGISTERS, not an ABI lane. Installing the startup
        //      arguments over them, or forcing `a7 = 0`, corrupts a running computation; that is
        //      precisely the defect measured live as a caller re-running its receive
        //      continuation 75 times.
        //
        // The state is read from an EXPLICIT tag, never inferred. `riscv_async_resume_take`
        // returns true only when a resume boundary consumed an async-preemption tag whose exact
        // `{tid, asid, generation}` incarnation matched, and taking it here means one snapshot
        // authorizes exactly one verbatim restore. No zero register, PC value, bare TID or
        // incidental scheduler state participates in the decision.
        let async_resume = crate::kernel::boot::riscv_async_resume_take(cpu.0 as usize);
        // Canonical 199E-R2 — the SECOND explicit decision, and the sibling of the one above.
        // A completion consumer that ran earlier in this trap has already encoded the caller's
        // canonical result into `tframe`'s result lanes; taking the decision here is what stops
        // the startup arm from overwriting it on a SWITCHED resume, exactly as the S-mode-idle
        // dispatch now does. Neither decision is inferred from register contents.
        let continuation = crate::kernel::boot::riscv_syscall_continuation_take(cpu.0 as usize);
        if task_switched && async_resume {
            // State 3. Restore the COMPLETE integer register file: the mirror loop above already
            // wrote every non-ABI register, so all that remains is the ABI block it deliberately
            // skips. `a0..a5` and `a7` come from the saved register file itself — never from the
            // argument mirror, and never from a hard-coded zero.
            //
            // `sepc` and `sp` were written from the saved context above and are the exact
            // interrupted instruction and stack; `sstatus` is untouched, so SPP/SPIE keep the
            // values the trap saved and `sret` returns to U-mode with interrupts restored.
            // `sscratch` is re-pointed at the canonical per-hart trap-stack top by the return
            // tail, so the repaired non-drift invariant is retained unchanged.
            frame.regs[RiscvTrapFrame::A0] = tframe.user_gpr(10) as u64;
            frame.regs[RiscvTrapFrame::A1] = tframe.user_gpr(11) as u64;
            frame.regs[RiscvTrapFrame::A2] = tframe.user_gpr(12) as u64;
            frame.regs[RiscvTrapFrame::A3] = tframe.user_gpr(13) as u64;
            frame.regs[RiscvTrapFrame::A4] = tframe.user_gpr(14) as u64;
            frame.regs[RiscvTrapFrame::A5] = tframe.user_gpr(15) as u64;
            frame.regs[RiscvTrapFrame::A7] = tframe.user_gpr(17) as u64;
            crate::yarm_log!(
                "RISCV_ASYNC_PREEMPT_RESUME tid={} entering={} sepc=0x{:016x} sp=0x{:016x} a0={} a7={} startup_rewrite=0 result=ok",
                resume_tid,
                entering_tid,
                frame.sepc,
                frame.regs[RiscvTrapFrame::SP],
                frame.regs[RiscvTrapFrame::A0],
                frame.regs[RiscvTrapFrame::A7]
            );
        } else if task_switched && continuation {
            // Convention (2) on the SWITCHED route: install the canonical result lane the
            // completion consumer encoded, not the startup ABI. Same lanes as the same-task
            // continuation arm below, so a caller's result does not depend on which of the two
            // routes happened to wake it.
            if let Some(err) = tframe.error_code() {
                frame.regs[RiscvTrapFrame::A0] = err as u64;
                frame.regs[RiscvTrapFrame::A1] = 0;
                frame.regs[RiscvTrapFrame::A2] = 0;
            } else {
                frame.regs[RiscvTrapFrame::A0] = tframe.ret0() as u64;
                frame.regs[RiscvTrapFrame::A1] = tframe.ret1() as u64;
                frame.regs[RiscvTrapFrame::A2] = tframe.ret2() as u64;
            }
            // RISCV-ECALL-A7-RET1: `a3..a5` and `a7` are INPUTS of the caller's `ecall` (the user
            // runtime declares them `in(..)`), so they resume as the caller left them — from the
            // saved register file, which no completion writes. The error is in `a0`.
            frame.regs[RiscvTrapFrame::A3] = tframe.user_gpr(13) as u64;
            frame.regs[RiscvTrapFrame::A4] = tframe.user_gpr(14) as u64;
            frame.regs[RiscvTrapFrame::A5] = tframe.user_gpr(15) as u64;
            frame.regs[RiscvTrapFrame::A7] = tframe.user_gpr(17) as u64;
            crate::yarm_log!(
                "RISCV_SYSCALL_CONTINUATION_RESUME tid={} origin=bridge sepc=0x{:016x} a0={} a1={} startup_rewrite=0 result=ok",
                resume_tid,
                frame.sepc,
                frame.regs[RiscvTrapFrame::A0],
                frame.regs[RiscvTrapFrame::A1]
            );
        } else if task_switched {
            // First instruction the resumed task will execute consumes the YARM
            // startup ABI in a0..a5. UserRegisterContext stores those in
            // `args[0..5]` (apply_user_context copied them into `tframe.args`).
            // The freshly-spawned task's `user_gprs` are still all-zero, so
            // mirroring those would clobber the startup args — write args[]
            // directly into a0..a5. Correctness of these stores no longer relies
            // on the RISCV_STARTUP_ARGS log below (which is now pure
            // observability): the trap-return tail reads the frame back through a
            // pointer DERIVED FROM this same `&mut frame` (see the resume site), so
            // LLVM models the extern read as observing these stores and cannot
            // dead-strip them.
            //
            // RISCV_STARTUP_ARGS is a required startup-cap attestation marker for
            // each task resumed via this write-back path. It is NO LONGER
            // load-bearing for correctness (the provenance fix at the resume site
            // is) — it is retained purely for boot observability.
            crate::yarm_log!(
                "RISCV_STARTUP_ARGS tid={} entering={} a0={} a1={} a2={} a3={} a4={} a5={}",
                resume_tid,
                entering_tid,
                tframe.arg(0),
                tframe.arg(1),
                tframe.arg(2),
                tframe.arg(3),
                tframe.arg(4),
                tframe.arg(5)
            );
            frame.regs[RiscvTrapFrame::A0] = tframe.arg(0) as u64;
            frame.regs[RiscvTrapFrame::A1] = tframe.arg(1) as u64;
            frame.regs[RiscvTrapFrame::A2] = tframe.arg(2) as u64;
            frame.regs[RiscvTrapFrame::A3] = tframe.arg(3) as u64;
            frame.regs[RiscvTrapFrame::A4] = tframe.arg(4) as u64;
            frame.regs[RiscvTrapFrame::A5] = tframe.arg(5) as u64;
            // RISCV-ECALL-A7-RET1: `a7` from the saved register file. This arm resumes a FRESH
            // task — whose context is built with `user_gprs: [0; 32]`, so `a7 = 0` as before — and
            // also every untagged syscall continuation (a parked FutexWait or Yield, a receive a
            // remote completion published, a fork child), whose `ecall` declares `a7` an input:
            // it must come back as the syscall number the caller issued, not zero.
            frame.regs[RiscvTrapFrame::A7] = tframe.user_gpr(17) as u64;
        } else {
            // Same task continuing past its own ecall: YARM ABI returns
            // a0=ret0 (or the error), a1=ret1, a2=ret2; a3..a5, a7 are preserved inputs.
            //
            // KTHREAD1: a drain on this trap re-selected the trap's own task and applied its saved
            // continuation (only the exact-token resume names a frame's owner, and this frame was
            // built fresh for this trap). Unless a completion consumer already encoded the result,
            // return what the completion published into those lanes, not the provisional return.
            if !continuation && tframe.resume_owner().is_some_and(|o| o.tid == resume_tid) {
                tframe.adopt_restored_riscv_syscall_returns();
                crate::yarm_log!(
                    "RISCV_PARK_SELF_RESUME cpu={} tid={} a0={} result=ok",
                    cpu.0,
                    resume_tid,
                    tframe.ret0()
                );
            }
            if let Some(err) = tframe.error_code() {
                frame.regs[RiscvTrapFrame::A0] = err as u64;
                frame.regs[RiscvTrapFrame::A1] = 0;
                frame.regs[RiscvTrapFrame::A2] = 0;
            } else {
                if crate::kernel::boot::ipc_recv_proof_sender_wake_active() {
                    crate::yarm_log!(
                        "RISCV_TCB_A0_SAVE_AFTER_EXPORT tid={} ret0={} ret1={} err={}",
                        resume_tid,
                        tframe.ret0(),
                        tframe.ret1(),
                        tframe.error
                    );
                }
                frame.regs[RiscvTrapFrame::A0] = tframe.ret0() as u64;
                frame.regs[RiscvTrapFrame::A1] = tframe.ret1() as u64;
                frame.regs[RiscvTrapFrame::A2] = tframe.ret2() as u64;
            }
            // RISCV-ECALL-A7-RET1: a3, a4, a5, a7 keep their user-side values from the saved
            // frame at trap time — the user runtime's `ecall` declares them INPUTS (`in(..)`), so
            // the compiler may read them after it. The results are `a0..a2` only (the error, when
            // there is one, in `a0`). The asm save preserved them and the mirror loop skipped them.
            frame.regs[RiscvTrapFrame::A3] = tframe.user_gpr(13) as u64;
            frame.regs[RiscvTrapFrame::A4] = tframe.user_gpr(14) as u64;
            frame.regs[RiscvTrapFrame::A5] = tframe.user_gpr(15) as u64;
            frame.regs[RiscvTrapFrame::A7] = tframe.user_gpr(17) as u64;
        }
        #[cfg(feature = "riscv-ecall-witness")]
        crate::arch::riscv64::ecall_witness::note_resume(
            "bridge",
            crate::arch::riscv64::ecall_witness::arm(task_switched, async_resume, continuation),
            resume_tid,
            frame,
        );
    } else {
        // Stage 163P: same-task NON-SYSCALL trap (e.g. COW/demand page fault).
        //
        // The hardware-saved `frame` (regs[], sepc, SP — captured by the ASM
        // trap entry exactly as the CPU trapped) IS the precise live state to
        // resume. We deliberately leave the ENTIRE frame untouched here.
        //
        // Crucially we must NOT mirror the generic `tframe` over it. Inside
        // handle_trap_entry, `restore_arch_thread_state` → `apply_user_context`
        // reloaded `tframe.user_gprs`/`args` from the TCB's user_context, which
        // was last synced at the previous *syscall* entry
        // (`sync_current_thread_from_frame`, only on the Syscall arm — page
        // faults never re-sync). That snapshot predates every register write
        // userspace made AFTER returning from that syscall. The fork return is
        // the fatal case: the parent's `ecall` returns child_tid in a0, the
        // very next userspace instruction does `mv s2, a0` to bank child_tid in
        // a callee-saved register, and the FIRST stack store after that is the
        // COW write that faults here (scause=0xf). Mirroring the stale snapshot
        // would reset s2 (and t0-t6/s0-s11/ra) to their pre-fork values —
        // overwriting child_tid in s2 with whatever s2 held before the fork
        // (observed: a stale format-string text address ~0x4073d9), which
        // userspace then stores as the fork return. Preserving the hardware
        // frame re-executes the faulting instruction with the exact registers
        // the CPU trapped on, so the COW copy is transparent to userspace.
        //
        // This is a general RISC-V correctness fix (any callee-saved/temp reg
        // mutated since the last syscall must survive a fault), not a proof
        // special-case.
        if crate::kernel::boot::ipc_recv_proof_sender_wake_active() {
            crate::yarm_log!(
                "RISCV_NON_SYSCALL_TRAP_FRAME_SAVE tid={} scause={:#x} sepc={:#x}",
                resume_tid,
                scause,
                frame.sepc
            );
            crate::yarm_log!(
                "RISCV_PAGE_FAULT_PRESERVE_GPRS tid={} a0={:#x} a1={:#x} s2={:#x} sp={:#x}",
                resume_tid,
                frame.regs[RiscvTrapFrame::A0],
                frame.regs[RiscvTrapFrame::A1],
                frame.regs[RiscvTrapFrame::S2],
                frame.regs[RiscvTrapFrame::SP]
            );
            crate::yarm_log!(
                "RISCV_POST_FAULT_TRAP_RETURN tid={} a0={:#x} s2={:#x}",
                resume_tid,
                frame.regs[RiscvTrapFrame::A0],
                frame.regs[RiscvTrapFrame::S2]
            );
            if frame.regs[RiscvTrapFrame::A0] != 0 {
                crate::yarm_log!(
                    "RISCV_FORK_PARENT_A0_PRESERVED_AFTER_FAULT tid={} a0={:#x}",
                    resume_tid,
                    frame.regs[RiscvTrapFrame::A0]
                );
            }
        }
    }

    // The active satp may have changed if dispatch_next_task picked a
    // different task — switch_address_space currently defers on RISC-V
    // (see hal_adapters.rs) so the satp installed at enter-user is still
    // live. Activate the new task's satp here explicitly so the sret lands
    // in the right user page table. The asid lookup is a bounded read through
    // the shared kernel (Stage 196A: no persistent raw `&mut KernelState`).
    // Stage 199D (RISC-V readiness blocker 2): the asid comes from the rank-2 task seam, keyed
    // on the EXACT resume TID, with the activation + `sfence.vma` ordering below unchanged.
    //
    // FAIL-CLOSED TRANSLATION. `task_asid_for_tid_split_read` returns a raw `u64` and reports
    // "no such TID" and "TID has no address space" alike as `0`; the broad-lock read it replaces
    // returned `None` for both, and `None` means *leave the installed SATP alone*. `0` is
    // unambiguous as an absence because the ASID allocator never hands out `Asid(0)`
    // (`kernel::vm`: "ASID 0 must never be allocated"). Mapping it back to `None` is what keeps a
    // stale or missing resume identity from installing address space 0 — activating SOME task's
    // page table instead of declining is precisely the failure this translation exists to
    // prevent, and `cr3_for_asid` would otherwise materialise a root for it.
    //
    // Canonical 199E-R2: the read itself is hoisted to the async-resume decision above — the
    // same resolved incarnation now names both the page table this `sret` lands in and the tag
    // the write-back was allowed to consume, so those two can never disagree.
    if let Some(asid) = resume_asid {
        // Make sure the kernel-shared gigapage is present in the resumed
        // task's page table. Idempotent for asids that already have it.
        let _ = crate::arch::riscv64::page_table::map_kernel_shared_into_asid(asid);
        if let Some(satp) = crate::arch::riscv64::page_table::cr3_for_asid(asid) {
            crate::arch::riscv64::page_table::write_satp(satp);
            // VM-INVALIDATION1: record the activation after the root load.
            crate::arch::hal::note_address_space_activated(cpu, asid);
        }
    }

    let pc_final = frame.sepc;
    let sp_final = frame.regs[RiscvTrapFrame::SP];
    if first_trap {
        early_marker!("RISCV_TRAP_RESTORE_BEGIN tid={}", resume_tid);
        early_marker!(
            "RISCV_TRAP_RETURN_SRET tid={} pc=0x{:x} sp=0x{:x}",
            resume_tid,
            pc_final,
            sp_final
        );
        if RISCV_FIRST_ROUNDTRIP_LOGGED
            .compare_exchange(
                false,
                true,
                core::sync::atomic::Ordering::AcqRel,
                core::sync::atomic::Ordering::Acquire,
            )
            .is_ok()
        {
            // Per the task brief: emit this banner when the round-trip is
            // about to perform a real sret back to U-mode.
            crate::arch::riscv64::console::write_line("RISCV_LIVEEEEEEE");
            early_marker!("RISCV_SYSCALL_ROUNDTRIP_OK nr={}", tframe.syscall_num());
            early_marker!("RISCV_USER_RESUMED tid={} pc=0x{:x}", resume_tid, pc_final);
        }
    }

    // Resume through a pointer DERIVED FROM the live `&mut frame`, NOT the raw
    // `frame_ptr` argument. This is load-bearing for correctness, not cosmetic:
    // every register write-back above (PC/SP, mirrored GPRs, and the fresh-task
    // ABI lanes A0..A5) is performed through `frame`, a `&mut *frame_ptr` whose
    // `noalias` provenance lets LLVM assume no access through an *unrelated*
    // pointer observes those stores. Handing the extern `yarm_riscv64_trap_return`
    // the raw `frame_ptr` (a separate provenance) is exactly such an unrelated
    // access, so LLVM dead-stripped the A0..A5 stores and fresh tasks resumed with
    // a0..a5 = 0 (PM booted with zero startup caps → PM_NO_RECV_CAP, stalling the
    // whole RISC-V service chain). Reborrowing the pointer from `frame` keeps a
    // single provenance chain (`frame_ptr → &mut frame → *const derived here`), so
    // the extern read is modeled as observing the write-back and the stores
    // survive optimization on their own — independent of any logging.
    // 199E-R1F — the LAST thing that happens before `sret`, and the only shape this kernel
    // returns to userspace with. This tail is reached exclusively for U-origin traps: an S-mode
    // trap either takes the audited timer fast path or halts, long before here. Sanitizing the
    // frame rather than the CSR is what makes it total — the return tail restores `sstatus`
    // straight out of the frame, so every user-return route that ends here (fresh spawn,
    // syscall continuation, D2/blocked continuation, and the 199E-R1D asynchronous-preemption
    // restore alike) is covered by this one call and none of them can opt out.
    //
    // In particular the saved value is whatever hardware stashed at trap entry, which on this
    // platform carries FS=Dirty inherited from OpenSBI. Restoring it verbatim — as this path
    // did until now — is precisely how a Dirty FS would escape back to U-mode.
    frame.sstatus = crate::arch::riscv64::user_status::sanitize_user_sstatus(frame.sstatus);
    // QEMU-IRQ1 witness (AP-SCHED2 §1): a return into the receiver is a user item's window — the
    // fixture's gate may let the item's byte raise its line now, so the interrupt is taken on the
    // receiver's first U-mode instruction (fixture synchronization only).
    #[cfg(feature = "riscv-uart-irq-witness")]
    crate::arch::riscv64::uart_irq_witness::gate_at_user_return(resume_tid);
    let frame_resume: *const RiscvTrapFrame = frame;
    unsafe { yarm_riscv64_trap_return(frame_resume, canonical_top) }
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
/// 199E-R1 — the dedicated S-mode supervisor-timer fast path.
///
/// Entered only from the audited kernel-idle boundary, with the acceptance predicate already
/// checked by [`crate::arch::riscv64::timer::is_accepted_s_mode_timer_trap`]. Ordering mirrors
/// the delivered AArch64 path: drive the tick ONCE through the arch-neutral pipeline, then
/// acknowledge-and-re-arm ONCE, then return.
///
/// The tick reuses `handle_riscv_trap_entry_shared` — the SAME wrapper the user path uses — so
/// this adds no broad-lock acquisition site and no second timeout drain: `decode_trap_context`
/// already maps the supervisor-timer cause to `TrapEvent::TimerInterrupt`, which is the
/// arch-neutral `Trap::TimerInterrupt` arm that advances the shared scheduler counter once and
/// runs the existing timeout collector/drain.
///
/// Two outcomes, and only two:
/// * still idle — return to the interrupted `wfi`, leaving `SPP` as it was so `sret` re-enters
///   S-mode and `SIE` is restored from `SPIE`;
/// * a task became runnable (typically because a reply deadline expired and woke its caller) —
///   clear `SPP` so the same `sret` enters U-mode, and hand the frame to the normal write-back
///   path. Without this the woken task would be stranded: the idle loop dispatches nothing.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn riscv_s_mode_timer_trap(
    shared: &'static crate::runtime::SharedKernel,
    cpu: crate::kernel::scheduler::CpuId,
    frame: &mut RiscvTrapFrame,
    sepc: usize,
    sstatus: usize,
) -> ! {
    use crate::arch::riscv64::trap::handle_riscv_trap_entry_shared;

    let tick = crate::arch::riscv64::timer::record_timer_tick();
    early_marker!(
        "RISCV_S_MODE_TIMER_ACCEPTED tick={} origin=supervisor sepc=0x{:x} spp=1 boundary=armed",
        tick,
        sepc
    );

    // ONE tick through the arch-neutral pipeline. `frame`/`tframe` carries no user syscall: the
    // timer arm reads none of the syscall lanes.
    let mut tframe = crate::kernel::trapframe::TrapFrame::zeroed();
    tframe.set_saved_pc(sepc);
    // U9-IRQ-FINAL §1 — the audited S-mode timer boundary is, by its own admission predicate, a
    // supervisor TIMER interrupt. It is not an external interrupt and claims nothing.
    // BL4a — and it was accepted through the armed idle latch, which the context now carries so the
    // timer route may commit the idle advance on a non-preempting tick too.
    let ctx = crate::arch::riscv64::trap::Riscv64TrapContext::idle_boundary_timer(
        frame.scause as usize,
        frame.stval as usize,
    );
    let outcome = handle_riscv_trap_entry_shared(shared, cpu, ctx, &mut tframe);

    // NO S-mode-local re-arm. The re-arm is owned by the ONE common point — the arch-neutral
    // `Trap::TimerInterrupt` arm's tail, which calls `program_timer_deadline` and which the
    // dispatch above has already passed through. Re-arming again here would be a second SBI
    // `set_timer` for a single accepted interrupt and would break the strict 1:1 relationship
    // that holds for the U-mode origin. SBI `set_timer` both clears the pending timer condition
    // and programs the next deadline, so that one call is also the whole completion — there is no
    // separate end-of-interrupt on RISC-V.
    early_marker!(
        "RISCV_S_MODE_TIMER_REARMED tick={} rearms={}",
        tick,
        crate::arch::riscv64::timer::rearm_count()
    );
    let _ = sstatus;
    riscv_s_mode_idle_landing(
        shared,
        cpu,
        frame,
        &tframe,
        outcome,
        SModeIdleTrigger::Timer { tick },
    )
}

/// QEMU-SMP3 — which accepted idle-boundary interrupt a landing is settling. Only the markers
/// differ; the landing is one implementation.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
#[derive(Clone, Copy)]
enum SModeIdleTrigger {
    Timer { tick: u64 },
    Ipi { sources: u64 },
}

/// The ONE landing of an interrupt accepted at the armed kernel-idle boundary — the periodic
/// timer's (199E-R1) and, QEMU-SMP3, the reschedule IPI's. Factored out of the timer path
/// unchanged, so the second trigger reuses the resume conventions, the address-space activation
/// and the canonical `sscratch` rather than growing a copy of them.
///
/// Two outcomes, and only two:
/// * a task became current during the trap — clear `SPP`, sanitize `sstatus`, write the frame
///   back through exactly one of the three resume conventions, activate the resumed ASID and
///   `sret` to U-mode;
/// * still idle — return to the interrupted `wfi` with `SPP` and `SIE`-from-`SPIE` as saved, and
///   `sscratch` at THIS hart's canonical top (the boot hart's top here would hand a secondary's
///   next trap the boot hart's stack).
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn riscv_s_mode_idle_landing(
    shared: &'static crate::runtime::SharedKernel,
    cpu: crate::kernel::scheduler::CpuId,
    frame: &mut RiscvTrapFrame,
    tframe: &crate::kernel::trapframe::TrapFrame,
    outcome: Result<
        crate::arch::riscv64::trap::RiscvTrapEntryOutcome,
        crate::kernel::boot::TrapHandleError,
    >,
    trigger: SModeIdleTrigger,
) -> ! {
    use crate::arch::riscv64::trap::RiscvTrapEntryOutcome;

    let resume_tid = shared.current_tid_split_read(cpu).unwrap_or(0);
    match outcome {
        Ok(RiscvTrapEntryOutcome::ReturnToCurrent)
        | Ok(RiscvTrapEntryOutcome::ReturnToIncoming)
            if resume_tid != 0 =>
        {
            // A task is runnable again. Leave the idle lifecycle: clear SPP so `sret` targets
            // U-mode, and populate the frame from the resumed task's saved context.
            // AP-SCHED1: this CPU leaves idle to run `resume_tid`; an AP's own period resumes.
            crate::arch::riscv64::timer::unpark_ap_timer(cpu.0 as usize);
            #[cfg(feature = "riscv64-apsched-witness")]
            crate::kernel::apsched_witness::note_idle_dispatch(
                shared,
                cpu,
                resume_tid,
                matches!(trigger, SModeIdleTrigger::Ipi { .. }),
            );
            match trigger {
                SModeIdleTrigger::Timer { tick } => early_marker!(
                    "RISCV_S_MODE_TIMER_DISPATCH tick={} resume_tid={}",
                    tick,
                    resume_tid
                ),
                SModeIdleTrigger::Ipi { sources } => early_marker!(
                    "RISCV_S_MODE_IPI_DISPATCH cpu={} sources=0x{:x} resume_tid={}",
                    cpu.0,
                    sources,
                    resume_tid
                ),
            }
            // 199E-R1F: leaving the idle lifecycle for U-mode goes through the SAME sanitizer
            // as every other user return — SPP cleared, FS and VS forced Off — and only then
            // adds this path's own approved bit, SPIE, so the resumed task runs with interrupts
            // enabled. Hand-clearing SPP alone (what this line did) would have let the idle
            // frame's inherited FS=Dirty reach userspace by a second, divergent route.
            const SPIE_BIT: u64 = 1 << 5;
            frame.sstatus =
                crate::arch::riscv64::user_status::sanitize_user_sstatus(frame.sstatus) | SPIE_BIT;
            // Same write-back the main bridge performs for a task switch: PC/SP from the
            // resumed thread's saved context, non-ABI GPRs mirrored, and the startup ABI lanes
            // taken from `args` (a freshly-resumed task's `user_gprs` would clobber them).
            frame.sepc = tframe.saved_pc() as u64;
            frame.regs[RiscvTrapFrame::SP] = tframe.saved_sp() as u64;
            for n in 1..32usize {
                let i = n - 1;
                if i == RiscvTrapFrame::SP
                    || i == RiscvTrapFrame::A0
                    || i == RiscvTrapFrame::A1
                    || i == RiscvTrapFrame::A2
                    || i == RiscvTrapFrame::A3
                    || i == RiscvTrapFrame::A4
                    || i == RiscvTrapFrame::A5
                    || i == RiscvTrapFrame::A7
                {
                    continue;
                }
                frame.regs[i] = tframe.user_gpr(n) as u64;
            }
            // ── Canonical 199E-R2: the SAME incoming-identity consumer as the main bridge ────
            //
            // This dispatch leaves terminal idle, so the task it resumes is very often one that
            // was asynchronously preempted before the system went idle — that is exactly the
            // shape the live failure took, a mid-computation task woken by an expiring receive
            // deadline and handed its own `ecall` arguments back.
            //
            // It resolves the incoming identity the same way the bridge does (the resume TID
            // from the rank-1 seam, its ASID from the rank-2 seam) and calls the same
            // `take_async_preempt_for_incoming_split`. The two write-backs cannot disagree about
            // what `a0..a7` mean, because there is only one decision procedure.
            //
            // There is no cancel branch here: this arm runs only when a task is being resumed,
            // and the idle identity that was interrupted (tid 0) never carries a snapshot —
            // `snapshot_async_preempted_current` refuses it by construction.
            let resume_asid = match shared.task_asid_for_tid_split_read(resume_tid) {
                0 => None,
                raw => Some(crate::kernel::vm::Asid(raw as u16)),
            };
            match shared.take_async_preempt_for_incoming_split(resume_tid, resume_asid) {
                crate::kernel::task::AsyncResumeClass::AsyncPreempted => {
                    crate::kernel::boot::riscv_async_resume_publish(cpu.0 as usize);
                }
                crate::kernel::task::AsyncResumeClass::Refused(reason) => {
                    crate::arch::riscv64::timer::note_async_resume_refused(resume_tid, reason);
                }
                crate::kernel::task::AsyncResumeClass::Ordinary => {}
            }
            // Canonical 199E-R2 — exactly ONE of three conventions, chosen from explicit
            // decisions and never inferred from register contents:
            //
            //   1. AsyncPreempted           — restore the full integer register file verbatim;
            //   2. syscall/D2 continuation  — install the canonical RESULT lane a completion
            //                                 consumer already encoded into this trap's frame;
            //   3. fresh/startup            — install the startup ABI from the argument mirror.
            //
            // (2) was missing here, and its absence is a measured live defect and not a
            // theoretical one: a caller woken from terminal idle by its own expiring reply
            // deadline had `RISCV_BLOCKED_SYSCALL_COMPLETION_DELIVERED ... final_a0=9` written
            // into its frame and then had `a0` overwritten with `tframe.arg(0)` — its own stale
            // endpoint capability — by the startup arm below, faulting at `addr=0x20006`.
            let continuation = crate::kernel::boot::riscv_syscall_continuation_take(cpu.0 as usize);
            #[cfg(feature = "riscv-ecall-witness")]
            let witness_async = crate::kernel::boot::riscv_async_resume_peek(cpu.0 as usize);
            if crate::kernel::boot::riscv_async_resume_take(cpu.0 as usize) {
                frame.regs[RiscvTrapFrame::A0] = tframe.user_gpr(10) as u64;
                frame.regs[RiscvTrapFrame::A1] = tframe.user_gpr(11) as u64;
                frame.regs[RiscvTrapFrame::A2] = tframe.user_gpr(12) as u64;
                frame.regs[RiscvTrapFrame::A3] = tframe.user_gpr(13) as u64;
                frame.regs[RiscvTrapFrame::A4] = tframe.user_gpr(14) as u64;
                frame.regs[RiscvTrapFrame::A5] = tframe.user_gpr(15) as u64;
                frame.regs[RiscvTrapFrame::A7] = tframe.user_gpr(17) as u64;
                crate::yarm_log!(
                    "RISCV_ASYNC_PREEMPT_RESUME tid={} entering=0 sepc=0x{:016x} sp=0x{:016x} a0={} a7={} startup_rewrite=0 origin=s_mode_idle result=ok",
                    resume_tid,
                    frame.sepc,
                    frame.regs[RiscvTrapFrame::SP],
                    frame.regs[RiscvTrapFrame::A0],
                    frame.regs[RiscvTrapFrame::A7]
                );
            } else if continuation {
                // Convention (2): a completion consumer already encoded the canonical result
                // into `tframe` during this trap. Install exactly the lanes the main bridge's
                // own continuation arm installs — a0 from the error lane when the completion
                // failed, otherwise the return lane — and leave a3/a4/a5/a7 as the saved register
                // file holds them, which is the same treatment the bridge gives them.
                if let Some(err) = tframe.error_code() {
                    frame.regs[RiscvTrapFrame::A0] = err as u64;
                    frame.regs[RiscvTrapFrame::A1] = 0;
                    frame.regs[RiscvTrapFrame::A2] = 0;
                } else {
                    frame.regs[RiscvTrapFrame::A0] = tframe.ret0() as u64;
                    frame.regs[RiscvTrapFrame::A1] = tframe.ret1() as u64;
                    frame.regs[RiscvTrapFrame::A2] = tframe.ret2() as u64;
                }
                // RISCV-ECALL-A7-RET1: the caller's `ecall` inputs, as the bridge's arm installs.
                frame.regs[RiscvTrapFrame::A3] = tframe.user_gpr(13) as u64;
                frame.regs[RiscvTrapFrame::A4] = tframe.user_gpr(14) as u64;
                frame.regs[RiscvTrapFrame::A5] = tframe.user_gpr(15) as u64;
                frame.regs[RiscvTrapFrame::A7] = tframe.user_gpr(17) as u64;
                crate::yarm_log!(
                    "RISCV_SYSCALL_CONTINUATION_RESUME tid={} origin=s_mode_idle sepc=0x{:016x} a0={} a1={} startup_rewrite=0 result=ok",
                    resume_tid,
                    frame.sepc,
                    frame.regs[RiscvTrapFrame::A0],
                    frame.regs[RiscvTrapFrame::A1]
                );
            } else {
                frame.regs[RiscvTrapFrame::A0] = tframe.arg(0) as u64;
                frame.regs[RiscvTrapFrame::A1] = tframe.arg(1) as u64;
                frame.regs[RiscvTrapFrame::A2] = tframe.arg(2) as u64;
                frame.regs[RiscvTrapFrame::A3] = tframe.arg(3) as u64;
                frame.regs[RiscvTrapFrame::A4] = tframe.arg(4) as u64;
                frame.regs[RiscvTrapFrame::A5] = tframe.arg(5) as u64;
                // RISCV-ECALL-A7-RET1: as the bridge's switched arm (`0` for a fresh task).
                frame.regs[RiscvTrapFrame::A7] = tframe.user_gpr(17) as u64;
            }
            #[cfg(feature = "riscv-ecall-witness")]
            crate::arch::riscv64::ecall_witness::note_resume(
                "idle",
                crate::arch::riscv64::ecall_witness::arm(true, witness_async, continuation),
                resume_tid,
                frame,
            );
            // ── Canonical 199E-R2: ACTIVATE the resumed task's address space ────────────
            //
            // This dispatch `sret`s straight to U-mode from here — it never reaches the main
            // bridge's tail — so it owns the SATP switch for the task it resumes. Without it the
            // task returns to userspace under whatever page table the previous one left
            // installed, because `switch_address_space` defers on RISC-V and the in-lock restore
            // therefore installs nothing (see the bridge's own activation, which exists for the
            // same reason).
            //
            // Latent until now: before the admission gate was retired this dispatch resumed
            // nothing in a default build. Measured once it did — a caller woken from terminal
            // idle by its own expiring reply deadline read its stack through the wrong address
            // space and faulted at `addr=0x20006` with a garbage pointer, AFTER its canonical
            // `TimedOut` had been delivered correctly.
            //
            // Same two steps, same order, as the bridge: map the kernel-shared gigapage into the
            // resumed ASID (idempotent), then write `satp`, whose write issues the `sfence.vma`.
            // Absence of an ASID skips activation entirely rather than installing address space 0.
            if let Some(asid) = resume_asid {
                let _ = crate::arch::riscv64::page_table::map_kernel_shared_into_asid(asid);
                if let Some(satp) = crate::arch::riscv64::page_table::cr3_for_asid(asid) {
                    crate::arch::riscv64::page_table::write_satp(satp);
                    // VM-INVALIDATION1: record the activation after the root load.
                    crate::arch::hal::note_address_space_activated(cpu, asid);
                }
            }
            let frame_resume: *const RiscvTrapFrame = frame;
            unsafe {
                yarm_riscv64_trap_return(
                    frame_resume,
                    riscv_canonical_trap_stack_top_for_frame(frame as *const _ as usize),
                )
            }
        }
        Err(err) => {
            // A genuine trap-handling failure is NEVER swallowed into idle, exactly as on the
            // user path: report and halt with the named step.
            match trigger {
                SModeIdleTrigger::Timer { .. } => {
                    early_marker!(
                        "RISCV_TRAP_HANDLE_FAILED reason=s_mode_timer_handle_err err={:?}",
                        err
                    );
                    riscv_trap_halt("s_mode_timer_handle_err");
                }
                SModeIdleTrigger::Ipi { .. } => {
                    early_marker!(
                        "RISCV_TRAP_HANDLE_FAILED reason=s_mode_ipi_handle_err err={:?}",
                        err
                    );
                    riscv_trap_halt("s_mode_ipi_handle_err");
                }
            }
        }
        Ok(_) => {
            // Still idle: return to the interrupted `wfi`. `sstatus` is restored unchanged, so
            // SPP stays Supervisor and SIE is restored from SPIE — the idle loop resumes
            // interruptible, ready for the next tick.
            match trigger {
                // BL4a: the queue depth this settlement leaves behind. Returning to `wfi` with a
                // runnable task queued is the stranded-task state — observation only, through the
                // rank-1 scheduler seam the drain itself asks.
                SModeIdleTrigger::Timer { tick } => early_marker!(
                    "RISCV_S_MODE_TIMER_RESUME_IDLE tick={} runnable={}",
                    tick,
                    shared.runnable_count_on_cpu_split_read(cpu)
                ),
                SModeIdleTrigger::Ipi { sources } => early_marker!(
                    "RISCV_S_MODE_IPI_RESUME_IDLE cpu={} sources=0x{:x}",
                    cpu.0,
                    sources
                ),
            }
            // QEMU-IRQ1 witness (AP-SCHED2 §1): a still-idle TIMER return is the other IDLE
            // window (fixture synchronization only).
            #[cfg(feature = "riscv-uart-irq-witness")]
            if matches!(trigger, SModeIdleTrigger::Timer { .. }) {
                crate::arch::riscv64::uart_irq_witness::gate_at_idle(shared, cpu);
            }
            // KTHREAD1-ACCEPTANCE §3 fixture: record and withdraw (observation only).
            #[cfg(feature = "riscv64-d2-settle-witness")]
            crate::arch::riscv64::d2_settle_witness::at_idle(shared, cpu);
            // QEMU-SMP3 witness: back into the idle wait (observation only).
            #[cfg(feature = "riscv64-smp3-witness")]
            crate::arch::riscv64::smp3_witness::note_idle_reached(cpu.0 as usize);
            // QEMU-IRQ1 witness (AP-SCHED2 §1): commit an armed idle gate as the LAST act before
            // the `sret` into the `wfi` loop — nothing is printed after it.
            #[cfg(feature = "riscv-uart-irq-witness")]
            crate::arch::riscv64::uart_irq_witness::commit_idle_gate();
            unsafe {
                yarm_riscv64_s_mode_timer_return(
                    frame as *const RiscvTrapFrame,
                    riscv_canonical_trap_stack_top_for_frame(frame as *const _ as usize),
                )
            }
        }
    }
}

/// QEMU-SMP3 — the reschedule IPI taken at this CPU's armed idle boundary.
///
/// Entered only from the bridge's S-mode screen, with
/// [`crate::arch::riscv64::ipi::is_accepted_s_mode_software_trap`] satisfied: the hart was in the
/// stack-free `wfi` loop, so the frame this handler overlays is dead — the timer path's argument.
///
/// This is the origin's ENTRY OWNER: `sip.SSIP` is cleared and the mailbox consumed here, once.
/// The trap then goes through `handle_riscv_trap_entry_shared`, which owes the idle queue advance
/// (the same drain the timer's queued-work settlement uses), and lands through the SAME
/// [`riscv_s_mode_idle_landing`]. No tick is taken and nothing is re-armed: this is not a timer.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn riscv_s_mode_software_trap(
    shared: &'static crate::runtime::SharedKernel,
    cpu: crate::kernel::scheduler::CpuId,
    frame: &mut RiscvTrapFrame,
    sepc: usize,
) -> ! {
    use crate::arch::riscv64::trap::handle_riscv_trap_entry_shared;

    let arrival = crate::arch::riscv64::ipi::take_arrival(
        cpu,
        crate::arch::riscv64::ipi::ArrivalOrigin::Idle,
    );
    #[cfg(feature = "riscv64-smp3-witness")]
    crate::arch::riscv64::smp3_witness::note_arrival(cpu, arrival, sepc, 0, frame.sstatus);
    #[cfg(feature = "riscv64-apsched-witness")]
    crate::kernel::apsched_witness::note_idle_ipi(cpu, arrival.sources);
    early_marker!(
        "RISCV_S_MODE_IPI_ACCEPTED cpu={} sources=0x{:x} origin=supervisor sepc=0x{:x} spp=1 boundary=armed",
        cpu.0,
        arrival.sources,
        sepc
    );
    let mut tframe = crate::kernel::trapframe::TrapFrame::zeroed();
    tframe.set_saved_pc(sepc);
    let ctx = crate::arch::riscv64::trap::Riscv64TrapContext {
        scause: frame.scause as usize,
        stval: frame.stval as usize,
        epc: sepc,
        external_claim: None,
        software_interrupt: Some(arrival),
        // BL4a: accepted through this CPU's armed idle latch (`is_accepted_s_mode_software_trap`).
        idle_boundary: true,
    };
    let outcome = handle_riscv_trap_entry_shared(shared, cpu, ctx, &mut tframe);
    riscv_s_mode_idle_landing(
        shared,
        cpu,
        frame,
        &tframe,
        outcome,
        SModeIdleTrigger::Ipi {
            sources: arrival.sources,
        },
    )
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn riscv_trap_halt(reason: &'static str) -> ! {
    early_marker!("RISCV_TRAP_HALTED reason={}", reason);
    // A fatal halt waits MASKED. QEMU-SMP3: structurally now — the idle arrival no longer comes
    // through here, so no halt can consume another hart's (or its own) unmask request.
    crate::arch::riscv64::timer::halt_wait_loop()
}

/// The IDLE arrival's halt: the same marker, then THIS CPU's idle wait, which sets `SIE` inside the
/// stack-free `wfi` loop only if `reestablish_idle_boundary(cpu)` requested it a moment ago.
///
/// QEMU-IRQ1 §2 — the marker is written with `SIE` still clear. QEMU-SMP3 — the request is per
/// CPU: with one process-wide request a second hart's fatal halt could consume this hart's unmask
/// (leaving it idle and deaf) or this hart could consume another's.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn riscv_idle_halt(cpu: crate::kernel::scheduler::CpuId, reason: &'static str) -> ! {
    early_marker!("RISCV_TRAP_HALTED reason={}", reason);
    // QEMU-IRQ1 witness (AP-SCHED2 §1): commit an armed idle gate as the last act before the wait
    // unmasks — after the marker, which is the slow part.
    #[cfg(feature = "riscv-uart-irq-witness")]
    crate::arch::riscv64::uart_irq_witness::commit_idle_gate();
    crate::arch::riscv64::timer::idle_wait_loop(cpu.0 as usize)
}

/// QEMU-IRQ1 §2 — the idle-origin supervisor EXTERNAL interrupt, witness builds only.
///
/// Entered only from the bridge's S-mode screen, with
/// [`crate::arch::riscv64::plic::is_accepted_s_mode_external_trap`] already satisfied: the hart
/// was parked in `riscv_trap_halt`'s `wfi` loop, which keeps nothing live across the `wfi`, so the
/// frame this handler overlays on the trap stack is already dead — the same argument the timer
/// fast path rests on.
///
/// This is this origin's ENTRY OWNER, so the claim is read here, once, and carried. It then goes
/// through `handle_riscv_trap_entry_shared` — the same wrapper, and so the same settlement
/// (`settle_riscv_external_claim` → route → notification → completion), as a U-origin interrupt.
///
/// An external interrupt only ENQUEUES: the route never dispatches and publishes no placement.
/// So the only outcome is "still idle", and the hart returns to its `wfi` with `SPP` and `SPIE`
/// restored from the frame. A task the delivery made runnable is dispatched by the next idle
/// tick's queue advance — progress is bounded by one tick, not stranded. A resumable current
/// task here would mean the boundary was not idle, and is refused fail-closed rather than
/// resumed through a context this path did not authenticate.
#[cfg(all(
    feature = "riscv-uart-irq-witness",
    not(feature = "hosted-dev"),
    target_arch = "riscv64"
))]
fn riscv_s_mode_external_trap(
    shared: &'static crate::runtime::SharedKernel,
    cpu: crate::kernel::scheduler::CpuId,
    frame: &mut RiscvTrapFrame,
    sepc: usize,
) -> ! {
    use crate::arch::riscv64::trap::{RiscvTrapEntryOutcome, handle_riscv_trap_entry_shared};

    // THE claim for this origin, read once, here.
    let claim = crate::arch::external_irq_claim::claim_external_interrupt_once();
    early_marker!(
        "RISCV_EXTIRQ_CLAIM_READ tid=0 outcome={} claims=1 origin=idle",
        claim.marker()
    );
    if claim.in_flight().is_some() {
        crate::arch::riscv64::uart_irq_witness::note_claim_origin(true, sepc, 0);
    }
    let mut tframe = crate::kernel::trapframe::TrapFrame::zeroed();
    tframe.set_saved_pc(sepc);
    let ctx = crate::arch::riscv64::trap::Riscv64TrapContext {
        scause: frame.scause as usize,
        stval: frame.stval as usize,
        epc: sepc,
        external_claim: Some(claim),
        // QEMU-SMP3: an external interrupt carries no software-interrupt arrival.
        software_interrupt: None,
        // BL4a: accepted through this CPU's armed idle latch (`is_accepted_s_mode_external_trap`).
        idle_boundary: true,
    };
    let outcome = handle_riscv_trap_entry_shared(shared, cpu, ctx, &mut tframe);
    let resume_tid = shared.current_tid_split_read(cpu).unwrap_or(0);
    match outcome {
        Err(err) => {
            early_marker!(
                "RISCV_TRAP_HANDLE_FAILED reason=s_mode_extirq_handle_err err={:?}",
                err
            );
            riscv_trap_halt("s_mode_extirq_handle_err");
        }
        Ok(RiscvTrapEntryOutcome::ReturnToCurrent)
        | Ok(RiscvTrapEntryOutcome::ReturnToIncoming)
            if resume_tid != 0 =>
        {
            early_marker!(
                "RISCV_S_MODE_EXTIRQ_UNEXPECTED_RESUME resume_tid={} reason=idle_boundary_not_idle",
                resume_tid
            );
            riscv_trap_halt("s_mode_extirq_unexpected_resume");
        }
        Ok(_) => {
            early_marker!("RISCV_S_MODE_EXTIRQ_RESUME_IDLE sepc=0x{:x}", sepc);
            #[cfg(feature = "riscv64-smp3-witness")]
            crate::arch::riscv64::smp3_witness::note_idle_reached(cpu.0 as usize);
            unsafe {
                yarm_riscv64_s_mode_timer_return(
                    frame as *const RiscvTrapFrame,
                    riscv_canonical_trap_stack_top_for_frame(frame as *const _ as usize),
                )
            }
        }
    }
}

/// Proves the kernel keeps executing after a `satp` switch into a user page
/// table: installs `satp`, runs real kernel code (the marker path touches
/// kernel .rodata/.data/.bss in the gigapage), then restores the prior `satp`.
/// If the gigapage were wrong this would fault into the early trap vector
/// (also gigapage-mapped) rather than dying silently.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn riscv64_probe_satp_alive(satp: u64) {
    let prev: u64;
    unsafe {
        core::arch::asm!("csrr {0}, satp", out(reg) prev, options(nostack, preserves_flags));
    }
    crate::arch::riscv64::page_table::write_satp(satp);
    early_marker!("RISCV_SATP_KERNEL_ALIVE_OK satp=0x{:x}", satp);
    crate::arch::riscv64::page_table::write_satp(prev);
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
const RING3_INIT_SERVER_TID: u64 = 1;
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
const RING3_SUPERVISOR_TID: u64 = 2;
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
const RING3_PM_SERVER_TID: u64 = 3;
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
const INITRAMFS_HELLO_WORLD_IMAGE_ID: u64 = 0x494E_4954_5256_484C; // "INITRVHL"

// Stage 197A removed the synthetic `initramfs_static_hello_world_elf` fallback and the
// `load_init_elf_from_initramfs_vfs` Option-collapsing loader. The required `/init` ELF is now
// loaded via the arch-neutral `crate::kernel::boot::load_required_init_elf_bytes()`, which
// distinguishes every fatal reason; a failure halts boot with an explicit `BOOT_FATAL_*` marker.

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
const INITRD_INIT_ELF_MAX_SIZE: usize = 16 * 1024 * 1024;

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn load_supervisor_elf_from_initramfs_vfs() -> Option<alloc::vec::Vec<u8>> {
    let bytes = crate::kernel::boot::Bootstrap::boot_initrd_bytes()?;
    let entry = yarm_srv_common::cpio::CpioArchive::new(bytes)
        .find("sbin/supervisor")
        .ok()
        .flatten()?;
    let file_data = entry.file_data();
    if file_data.len() > INITRD_INIT_ELF_MAX_SIZE {
        return None;
    }
    Some(alloc::vec::Vec::from(file_data))
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn load_pm_elf_from_initramfs_vfs() -> Option<alloc::vec::Vec<u8>> {
    let bytes = crate::kernel::boot::Bootstrap::boot_initrd_bytes()?;
    let entry = yarm_srv_common::cpio::CpioArchive::new(bytes)
        .find("sbin/process_manager")
        .ok()
        .flatten()?;
    let file_data = entry.file_data();
    if file_data.len() > INITRD_INIT_ELF_MAX_SIZE {
        return None;
    }
    Some(alloc::vec::Vec::from(file_data))
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
pub fn bootstrap_first_user_task(
    kernel: &mut crate::kernel::boot::KernelState,
) -> Result<(), crate::kernel::boot::KernelError> {
    use crate::kernel::boot::UserImageSpec;
    use crate::kernel::task::TaskClass;

    if kernel.task_asid(RING3_INIT_SERVER_TID).is_some() {
        return Ok(());
    }

    let (init_asid, _) = kernel.create_user_address_space()?;
    // Stage 197A: the `/init` ELF is MANDATORY — no synthetic fallback. Any load failure halts
    // boot with an explicit `BOOT_FATAL_*` diagnostic via the shared per-arch fatal-halt path.
    if crate::kernel::boot::force_init_zc_load_fail() {
        crate::yarm_log!("BOOT_FATAL_INIT_ZC_LOAD_FAILED reason=fault_injection");
        panic!("BOOT_FATAL_INIT_ZC_LOAD_FAILED: forced init load fault injection");
    }
    let init_owned = match crate::kernel::boot::load_required_init_elf_bytes() {
        Ok(bytes) => bytes,
        Err(reason) => {
            crate::kernel::boot::log_init_load_fatal(reason);
            panic!("init load fatal: {:?}", reason);
        }
    };
    let init_bytes: &[u8] = &init_owned;
    let init_source = "initrd";
    let init_elf_info = match yarm_srv_common::elf::ElfImageInfo::parse(0, init_bytes) {
        Ok(info) => info,
        Err(e) => {
            crate::yarm_log!(
                "BOOT_FATAL_INIT_ELF_INVALID reason=parse_header err={:?}",
                e
            );
            panic!("BOOT_FATAL_INIT_ELF_INVALID: {:?}", e);
        }
    };
    let (_, init_first_pt_load, init_heap) =
        match kernel.load_elf_pt_load_segments(init_asid, init_bytes) {
            Ok(v) => v,
            Err(e) => {
                crate::yarm_log!("BOOT_FATAL_INIT_ZC_LOAD_FAILED reason=pt_load err={:?}", e);
                panic!("BOOT_FATAL_INIT_ZC_LOAD_FAILED: {:?}", e);
            }
        };
    let init_entry = init_elf_info.entry as usize;
    crate::yarm_log!("INIT_ELF_HEADER_ENTRY value={:#x}", init_elf_info.entry);
    crate::yarm_log!("INIT_FIRST_PT_LOAD_VADDR value={:#x}", init_first_pt_load);
    crate::yarm_log!("INIT_SELECTED_ENTRY value={:#x}", init_entry);
    if init_entry == init_first_pt_load {
        crate::yarm_log!(
            "INIT_ENTRY_EQUALS_FIRST_PT_LOAD_WARN: ELF e_entry matches first PT_LOAD base; entry may be wrong"
        );
    }
    crate::yarm_log!(
        "YARM_INITRD_INIT_ELF_SELECTED entry={:#x} source={}",
        init_entry,
        init_source
    );

    let supervisor_image = load_supervisor_elf_from_initramfs_vfs();
    let supervisor_aei: Option<(_, usize, usize)> = if let Some(ref sup_bytes) = supervisor_image {
        let sup_elf_info = yarm_srv_common::elf::ElfImageInfo::parse(1, sup_bytes)
            .map_err(|_| crate::kernel::boot::KernelError::WrongObject)?;
        let (sup_asid, _) = kernel.create_user_address_space()?;
        let (_, sup_first_pt_load, sup_heap) =
            kernel.load_elf_pt_load_segments(sup_asid, sup_bytes)?;
        let sup_entry = sup_elf_info.entry as usize;
        crate::yarm_log!(
            "SUPERVISOR_ELF_HEADER_ENTRY value={:#x}",
            sup_elf_info.entry
        );
        crate::yarm_log!(
            "SUPERVISOR_FIRST_PT_LOAD_VADDR value={:#x}",
            sup_first_pt_load
        );
        crate::yarm_log!("SUPERVISOR_SELECTED_ENTRY value={:#x}", sup_entry);
        if sup_entry == sup_first_pt_load {
            crate::yarm_log!(
                "SUPERVISOR_ENTRY_EQUALS_FIRST_PT_LOAD_WARN: ELF e_entry matches first PT_LOAD base; entry may be wrong"
            );
        }
        Some((sup_asid, sup_entry, sup_heap))
    } else {
        crate::yarm_log!("YARM_SUPERVISOR_ELF_MISSING path=sbin/supervisor");
        return Err(crate::kernel::boot::KernelError::MemoryObjectMissing);
    };

    let pm_image = load_pm_elf_from_initramfs_vfs();
    let pm_aei: Option<(_, usize, usize)> = if let Some(ref pm_bytes) = pm_image {
        let pm_elf_info = yarm_srv_common::elf::ElfImageInfo::parse(2, pm_bytes)
            .map_err(|_| crate::kernel::boot::KernelError::WrongObject)?;
        let (pm_asid, _) = kernel.create_user_address_space()?;
        let (_, pm_first_pt_load, pm_heap) = kernel.load_elf_pt_load_segments(pm_asid, pm_bytes)?;
        let pm_entry = pm_elf_info.entry as usize;
        crate::yarm_log!("PM_ELF_HEADER_ENTRY value={:#x}", pm_elf_info.entry);
        crate::yarm_log!("PM_FIRST_PT_LOAD_VADDR value={:#x}", pm_first_pt_load);
        crate::yarm_log!("PM_SELECTED_ENTRY value={:#x}", pm_entry);
        if pm_entry == pm_first_pt_load {
            crate::yarm_log!(
                "PM_ENTRY_EQUALS_FIRST_PT_LOAD_WARN: ELF e_entry matches first PT_LOAD base; entry may be wrong"
            );
        }
        Some((pm_asid, pm_entry, pm_heap))
    } else {
        crate::yarm_log!("YARM_PM_ELF_MISSING path=sbin/process_manager");
        return Err(crate::kernel::boot::KernelError::MemoryObjectMissing);
    };

    // Stage 199D-WA3B: RESERVE, do not register. The pre-spawn capability grants below still
    // need a destination CNode and kernel-side provisioning — a reservation owns exactly those —
    // but a reservation is not a live task, so the spawns consume an exact one-shot token.
    let supervisor_reservation = if supervisor_aei.is_some() {
        Some(
            kernel
                .reserve_task_for_spawn_with_class(RING3_SUPERVISOR_TID, TaskClass::SystemServer)?,
        )
    } else {
        None
    };
    let pm_reservation = if pm_aei.is_some() {
        Some(
            kernel
                .reserve_task_for_spawn_with_class(RING3_PM_SERVER_TID, TaskClass::SystemServer)?,
        )
    } else {
        None
    };
    let init_reservation =
        kernel.reserve_task_for_spawn_with_class(RING3_INIT_SERVER_TID, TaskClass::SystemServer)?;

    let (_, pm_inbound_send_root, pm_inbound_recv_root) = kernel.create_endpoint(16)?;
    let pm_inbound_send_init = kernel.grant_capability_task_to_task_with_rights(
        0,
        pm_inbound_send_root,
        RING3_INIT_SERVER_TID,
        crate::kernel::capabilities::CapRights::SEND,
    )?;
    crate::yarm_log!(
        "CAP_GRANT_BOOT dst_tid={} slot=1 cap={} rights=SEND result=ok",
        RING3_INIT_SERVER_TID,
        pm_inbound_send_init.0
    );
    let pm_inbound_send_sup = if supervisor_aei.is_some() {
        let c = kernel.grant_capability_task_to_task_with_rights(
            0,
            pm_inbound_send_root,
            RING3_SUPERVISOR_TID,
            crate::kernel::capabilities::CapRights::SEND,
        )?;
        crate::yarm_log!(
            "CAP_GRANT_BOOT dst_tid={} slot=1 cap={} rights=SEND result=ok",
            RING3_SUPERVISOR_TID,
            c.0
        );
        Some(c)
    } else {
        None
    };
    let pm_inbound_recv_pm = if pm_aei.is_some() {
        let c = kernel.grant_capability_task_to_task_with_rights(
            0,
            pm_inbound_recv_root,
            RING3_PM_SERVER_TID,
            crate::kernel::capabilities::CapRights::RECEIVE,
        )?;
        crate::yarm_log!(
            "CAP_GRANT_BOOT dst_tid={} slot=17 cap={} rights=RECEIVE result=ok",
            RING3_PM_SERVER_TID,
            c.0
        );
        Some(c)
    } else {
        None
    };

    let (_, _, init_reply_recv_root) = kernel.create_endpoint(8)?;
    let init_reply_recv_init = kernel.grant_capability_task_to_task_with_rights(
        0,
        init_reply_recv_root,
        RING3_INIT_SERVER_TID,
        crate::kernel::capabilities::CapRights::RECEIVE,
    )?;
    crate::yarm_log!(
        "CAP_GRANT_BOOT dst_tid={} slot=2 cap={} rights=RECEIVE result=ok",
        RING3_INIT_SERVER_TID,
        init_reply_recv_init.0
    );

    // Dedicated PM outbound reply endpoint: PM receives on startup slot 2.
    let (_, _, pm_outbound_reply_recv_root) = kernel.create_endpoint(8)?;
    let pm_outbound_reply_recv_pm = if pm_aei.is_some() {
        let c = kernel.grant_capability_task_to_task_with_rights(
            0,
            pm_outbound_reply_recv_root,
            RING3_PM_SERVER_TID,
            crate::kernel::capabilities::CapRights::RECEIVE,
        )?;
        crate::yarm_log!(
            "CAP_GRANT_BOOT dst_tid={} slot=2 cap={} rights=RECEIVE result=ok",
            RING3_PM_SERVER_TID,
            c.0
        );
        Some(c)
    } else {
        None
    };

    let (_, _, sup_fault_recv_root) = kernel.create_endpoint(8)?;
    let sup_fault_recv_sup = if supervisor_aei.is_some() {
        let c = kernel.grant_capability_task_to_task_with_rights(
            0,
            sup_fault_recv_root,
            RING3_SUPERVISOR_TID,
            crate::kernel::capabilities::CapRights::RECEIVE,
        )?;
        crate::yarm_log!(
            "CAP_GRANT_BOOT dst_tid={} slot=3 cap={} rights=RECEIVE result=ok",
            RING3_SUPERVISOR_TID,
            c.0
        );
        Some(c)
    } else {
        None
    };

    // EP4: Supervisor control — supervisor SEND (slot 4), supervisor RECV (slot 5).
    let (_, sup_ctrl_send_root, sup_ctrl_recv_root) = kernel.create_endpoint(8)?;
    let sup_ctrl_send_sup = if supervisor_aei.is_some() {
        let c = kernel.grant_capability_task_to_task_with_rights(
            0,
            sup_ctrl_send_root,
            RING3_SUPERVISOR_TID,
            crate::kernel::capabilities::CapRights::SEND,
        )?;
        crate::yarm_log!(
            "CAP_GRANT_BOOT dst_tid={} slot=4 cap={} rights=SEND result=ok",
            RING3_SUPERVISOR_TID,
            c.0
        );
        Some(c)
    } else {
        None
    };
    let sup_ctrl_send_init = if supervisor_aei.is_some() {
        let c = kernel.grant_capability_task_to_task_with_rights(
            0,
            sup_ctrl_send_root,
            RING3_INIT_SERVER_TID,
            crate::kernel::capabilities::CapRights::SEND,
        )?;
        crate::yarm_log!(
            "CAP_GRANT_BOOT dst_tid={} slot=4 cap={} rights=SEND result=ok",
            RING3_INIT_SERVER_TID,
            c.0
        );
        Some(c)
    } else {
        None
    };
    let sup_ctrl_recv_sup = if supervisor_aei.is_some() {
        let c = kernel.grant_capability_task_to_task_with_rights(
            0,
            sup_ctrl_recv_root,
            RING3_SUPERVISOR_TID,
            crate::kernel::capabilities::CapRights::RECEIVE,
        )?;
        crate::yarm_log!(
            "CAP_GRANT_BOOT dst_tid={} slot=5 cap={} rights=RECEIVE result=ok",
            RING3_SUPERVISOR_TID,
            c.0
        );
        Some(c)
    } else {
        None
    };

    // EP5: Supervisor PM reply — supervisor gets RECV (slot 2); distinct from init's EP2.
    let (_, _, sup_pm_reply_recv_root) = kernel.create_endpoint(8)?;
    let sup_pm_reply_recv_sup = if supervisor_aei.is_some() {
        let c = kernel.grant_capability_task_to_task_with_rights(
            0,
            sup_pm_reply_recv_root,
            RING3_SUPERVISOR_TID,
            crate::kernel::capabilities::CapRights::RECEIVE,
        )?;
        crate::yarm_log!(
            "CAP_GRANT_BOOT dst_tid={} slot=2 cap={} rights=RECEIVE result=ok",
            RING3_SUPERVISOR_TID,
            c.0
        );
        Some(c)
    } else {
        None
    };

    if let Some(fault_cap) = sup_fault_recv_sup {
        kernel.set_supervisor_endpoint_for_task(RING3_SUPERVISOR_TID, fault_cap)?;
    }

    if let Some((sup_asid, sup_entry, sup_heap)) = supervisor_aei {
        let mut sup_args = UserImageSpec::DEFAULT_STARTUP_ARGS;
        sup_args[0] = RING3_SUPERVISOR_TID;
        if let Some(c) = pm_inbound_send_sup {
            sup_args[1] = c.0;
        }
        if let Some(c) = sup_pm_reply_recv_sup {
            sup_args[2] = c.0;
        }
        if let Some(c) = sup_fault_recv_sup {
            sup_args[3] = c.0;
        }
        if let Some(c) = sup_ctrl_send_sup {
            sup_args[4] = c.0;
        }
        if let Some(c) = sup_ctrl_recv_sup {
            sup_args[5] = c.0;
        }
        sup_args[8] = RING3_INIT_SERVER_TID;
        for n in 0..10usize {
            crate::yarm_log!("SUP_STARTUP_SLOT slot={} value={}", n, sup_args[n]);
        }
        let supervisor_reservation =
            supervisor_reservation.ok_or(crate::kernel::boot::KernelError::TaskMissing)?;
        kernel.spawn_user_task_from_image(
            supervisor_reservation,
            UserImageSpec {
                tid: RING3_SUPERVISOR_TID,
                entry: sup_entry,
                asid: Some(sup_asid),
                class: TaskClass::SystemServer,
                startup_args: sup_args,
                ..Default::default()
            },
        )?;
        kernel.set_task_brk_bounds(RING3_SUPERVISOR_TID, sup_heap, sup_heap)?;
        crate::yarm_log!("YARM_SUPERVISOR_TID2_SPAWNED tid={}", RING3_SUPERVISOR_TID);
    }

    if let Some((pm_asid, pm_entry, pm_heap)) = pm_aei {
        let mut pm_args = UserImageSpec::DEFAULT_STARTUP_ARGS;
        pm_args[0] = RING3_PM_SERVER_TID;
        if let Some(c) = pm_outbound_reply_recv_pm {
            pm_args[2] = c.0;
        }
        if let Some(c) = pm_inbound_recv_pm {
            pm_args[17] = c.0;
        }
        let pm_reservation = pm_reservation.ok_or(crate::kernel::boot::KernelError::TaskMissing)?;
        kernel.spawn_user_task_from_image(
            pm_reservation,
            UserImageSpec {
                tid: RING3_PM_SERVER_TID,
                entry: pm_entry,
                asid: Some(pm_asid),
                class: TaskClass::SystemServer,
                startup_args: pm_args,
                ..Default::default()
            },
        )?;
        kernel.set_task_brk_bounds(RING3_PM_SERVER_TID, pm_heap, pm_heap)?;
        crate::yarm_log!("YARM_PM_TID3_SPAWNED tid={}", RING3_PM_SERVER_TID);
    }

    let mut init_args = UserImageSpec::DEFAULT_STARTUP_ARGS;
    init_args[0] = RING3_INIT_SERVER_TID;
    init_args[1] = pm_inbound_send_init.0;
    init_args[2] = init_reply_recv_init.0;
    if let Some(c) = sup_ctrl_send_init {
        init_args[4] = c.0;
    }
    init_args[9] = RING3_SUPERVISOR_TID;
    // Stage 159BC/D: knob-gated (`yarm.ipc_recv_proof=1`) IPC recv-v2 oracle
    // loopback. Slots 6/7 (init_alert_send/recv, unused by init's bootstrap) are
    // populated ONLY when the proof knob is set; a normal boot leaves them zero
    // and init runs byte-identically.
    if let Some((proof_send_cap, proof_recv_cap)) =
        crate::kernel::boot::provision_init_ipc_recv_proof_loopback(kernel, RING3_INIT_SERVER_TID)
    {
        init_args[6] = proof_send_cap as u64;
        init_args[7] = proof_recv_cap as u64;
    }
    // Stage 163: sub-knob-gated (`yarm.ipc_recv_proof_sender_wake=1`) coordination
    // endpoint E2 recv cap in slot 13 (service_extra_cap_0, unused by init).
    if let Some(e2_recv_cap) = crate::kernel::boot::provision_init_ipc_recv_proof_sender_wake_e2(
        kernel,
        RING3_INIT_SERVER_TID,
    ) {
        init_args[13] = e2_recv_cap as u64;
        // Stage 163A: communicate E1's buffered capacity (slot 14, service_extra_cap_1)
        // so init fills E1 to exactly full with non-blocking sends and never blocks.
        init_args[14] = crate::kernel::boot::IPC_RECV_PROOF_E1_DEPTH as u64;
    }
    // Stage 198C2 (REPLY-CAP DIRECT PARITY): sub-knob-gated (`yarm.ipc_send_reply_cap_oracle=1`)
    // coordination endpoint recv cap in slot 13 + a kernel-provisioned transferable reply cap in
    // slot 14 + a discriminator in slot 17 (init never uses slot 17). The (13 + 14 + 17) pattern
    // tells init to run the IpcSend reply-cap DIRECT live oracle, distinct from sender-wake
    // (13 + 14, no slot 17) and the ordinary-cap oracle (13 only). Mirrors the x86_64 target. The
    // RISC-V reply-cap IpcSend uses the canonical in-lock publish + post-lock boundary drain; the
    // SENDING caller stays current (RiscvTrapEntryOutcome::ReturnToCurrent). Oracle-only
    // provisioning: NO reply-cap ENQUEUE slot, no shared region, normal-boot semantics unchanged.
    else if let Some((coord_recv_cap, reply_cap, reply_recv_cap)) =
        crate::kernel::boot::provision_init_ipc_send_reply_cap_oracle(kernel, RING3_INIT_SERVER_TID)
    {
        init_args[13] = coord_recv_cap as u64;
        init_args[14] = reply_cap as u64;
        // Stage 198C2B: slot 17 carries init's reply-endpoint RECV cap (the wakeable
        // caller) AND doubles as the reply-cap-oracle discriminator (a real non-zero cap
        // is `Some`); init otherwise leaves slot 17 zero.
        init_args[17] = reply_recv_cap as u64;
    }
    // Stage 198B (ORDINARY-CAP PARITY): sub-knob-gated (`yarm.ipc_send_cap_oracle=1`) coordination
    // endpoint recv cap in slot 13 (service_extra_cap_0), with slot 14 LEFT EMPTY. That presence
    // pattern (slot 13 set + slot 14 empty) tells init to run the IpcSend ORDINARY cap-transfer
    // blocked-receiver live oracle. Mutually exclusive with sender-wake (13 + 14) and plain (14).
    // The RISC-V ordinary-cap IpcSend uses the canonical in-lock publish + post-lock boundary drain;
    // the SENDING caller stays current (ReturnToCurrent). NO reply-cap / shared-region provisioning.
    else if let Some(coord_recv_cap) =
        crate::kernel::boot::provision_init_ipc_send_cap_oracle_coord(kernel, RING3_INIT_SERVER_TID)
    {
        init_args[13] = coord_recv_cap as u64;
    }
    // Stage 198A (SECOND-COHORT PLAIN PARITY): sub-knob-gated (`yarm.ipc_send_plain_oracle=1`)
    // coordination endpoint recv cap in slot 14 (service_extra_cap_1), with slot 13 LEFT EMPTY.
    // That presence pattern (slot 13 empty + slot 14 set) tells init to run the IpcSend-plain
    // blocked-receiver live oracle. Mutually exclusive with the sender-wake block above (which
    // sets BOTH 13 + 14 and, when its knob is off, leaves both zero). Mirrors the x86_64 target
    // exactly (arch/x86_64/boot.rs). The RISC-V plain IpcSend uses the canonical in-lock publish
    // + post-lock boundary drain; the caller stays current (RiscvTrapEntryOutcome::ReturnToCurrent),
    // so NO pre-lock gate entry is needed. NO capability transfer is provisioned in this stage.
    else if let Some(coord_recv_cap) =
        crate::kernel::boot::provision_init_ipc_send_plain_oracle_coord(
            kernel,
            RING3_INIT_SERVER_TID,
        )
    {
        init_args[14] = coord_recv_cap as u64;
    }
    // Stage 198A: sub-knob-gated (`yarm.ipc_send_enqueue_oracle=1`) PLAIN no-waiter enqueue
    // oracle. It needs NO coordination cap (no fork, no blocked receiver — a plain send to the
    // loopback E1 simply enqueues), so it is signalled by slot 17 ALONE (slots 13 + 14 empty).
    // init runs it against E1 (slots 6/7, provisioned under the base proof knob).
    else if crate::kernel::boot::ipc_send_enqueue_oracle_active() {
        init_args[17] = 1; // enqueue-oracle discriminator (init otherwise leaves slot 17 zero)
        crate::yarm_log!("IPC_SEND_ENQUEUE_ORACLE_PROVISION_OK slot17=1");
    }
    // Stage 198B: sub-knob-gated (`yarm.ipc_send_cap_enqueue_oracle=1`) ORDINARY-cap no-waiter
    // enqueue oracle. Shares the slot-17 discriminator with the plain enqueue (198A) but uses
    // value 2 (slots 13 + 14 empty). Like the plain enqueue it needs no cap beyond E1.
    else if crate::kernel::boot::ipc_send_cap_enqueue_oracle_active() {
        init_args[17] = 2; // cap-enqueue-oracle discriminator (init otherwise leaves slot 17 zero)
        crate::yarm_log!("IPC_SEND_CAP_ENQUEUE_ORACLE_PROVISION_OK slot17=2");
    }
    // Stage 198E3C2C: default-off + feature-gated RISC-V DIRECT shared-region live oracle. Mirrors
    // the x86_64/AArch64 targets EXACTLY except for the slot-5 selector (=7, since RISC-V selectors
    // 1–6 already name the FutexWake / queue-switch / FutexWait-switch / FutexWait-idle / Yield-two /
    // Yield-lone oracles). It reuses init startup slot 5 (supervisor_control_recv_ep, unused by init)
    // as the SELECTOR and the two free service-extra slots 13/14 for the source MemoryObject cap and
    // the combined SEND|RECEIVE endpoint cap, calling the SAME arch-neutral provisioning helper. It is
    // mutually exclusive with EVERY slot-13/14 oracle above (only fires when both are still zero) AND
    // with the six slot-5 oracles below (they share slot 5): if the shared-region knob AND any other
    // slot-5 knob are both set the boot arms NEITHER (fail closed). Transactional + leak-free.
    #[cfg(feature = "riscv-shared-region-direct-oracle")]
    if init_args[5] == 0 && init_args[13] == 0 && init_args[14] == 0 {
        let slot5_conflict = crate::kernel::boot::riscv_yield_lone_task_oracle_enabled()
            || crate::kernel::boot::riscv_yield_two_task_oracle_enabled()
            || crate::kernel::boot::riscv_futex_wait_idle_oracle_enabled()
            || crate::kernel::boot::riscv_futex_wait_oracle_enabled()
            || crate::kernel::boot::riscv_queue_switch_foundation_oracle_enabled()
            || crate::kernel::boot::riscv_futex_wake_oracle_enabled();
        // U9-XFER2 §4: the witness knob arms the SAME provisioning and the SAME slot 5, so it
        // fails closed against the other slot-5 knobs on exactly the same terms.
        if crate::kernel::boot::shared_region_oracle_provisioning_armed() && slot5_conflict {
            crate::yarm_log!(
                "RISCV_ORACLE_SLOT5_CONFLICT shared_region=1 other_slot5=1 result=arm_neither"
            );
        } else if let Some(caps) =
            crate::kernel::boot::provision_init_shared_region_oracle(kernel, RING3_INIT_SERVER_TID)
        {
            // U9-XFER2 §4: the SAME provisioning serves two cells. Selector 12 runs the NR 30 +
            // NR 4 grant witness (the ENQUEUE path a non-blocking probe needs); selector 2 runs the
            // DIRECT blocked-waiter oracle. Slot 5 is mutually exclusive, so exactly one is armed.
            init_args[5] = if crate::kernel::boot::xfer2_grant_witness_enabled() {
                crate::kernel::boot::XFER2_GRANT_WITNESS_SELECTOR
            } else if crate::kernel::boot::ipc_residual1_queued_cap_witness_enabled() {
                crate::kernel::boot::IPC_RESIDUAL1_QUEUED_CAP_WITNESS_SELECTOR
            } else if crate::kernel::boot::ipc_residual2_park_witness_enabled() {
                crate::kernel::boot::IPC_RESIDUAL2_PARK_WITNESS_SELECTOR
            } else if crate::kernel::boot::ipc_send_final_fault_witness_enabled() {
                crate::kernel::boot::IPC_SEND_FINAL_FAULT_WITNESS_SELECTOR
            } else if crate::kernel::boot::timer5_idle_return_witness_enabled() {
                crate::kernel::boot::TIMER5_IDLE_RETURN_WITNESS_SELECTOR
            } else if crate::kernel::boot::ipc_displace1_witness_enabled() {
                crate::kernel::boot::IPC_DISPLACE1_WITNESS_SELECTOR
            } else if crate::kernel::boot::futex_requeue_witness_enabled() {
                crate::kernel::boot::FUTEX_REQUEUE_WITNESS_SELECTOR
            } else {
                crate::kernel::boot::RISCV_SHARED_REGION_ORACLE_SELECTOR
            };
            init_args[13] = caps.mem_cap as u64;
            init_args[14] = caps.endpoint_cap as u64;
            crate::yarm_log!(
                "SHARED_REGION_ORACLE_SLOTS slot5={} slot13={} slot14={} eidx={}",
                init_args[5],
                init_args[13],
                init_args[14],
                caps.endpoint_idx
            );
        }
    }
    // Stage 199A2C2: default-off + feature-gated RISC-V DIRECT IpcCall/IpcReply live round-trip
    // oracle. Reuses init startup slot 5 (=8 selector) + slots 13/14 for the request + reply endpoint
    // caps (each SEND|RECEIVE, in init's shared CNode), calling the SAME arch-neutral provisioning
    // helper as x86/AArch64. Mutually exclusive with EVERY slot-5/13/14 oracle above (it only fires
    // when all three are still zero, so a conflicting oracle already armed leaves this one stood
    // down). Transactional + leak-free.
    #[cfg(feature = "riscv-ipccall-direct-oracle")]
    if init_args[5] == 0
        && init_args[13] == 0
        && init_args[14] == 0
        && crate::kernel::boot::riscv_ipccall_direct_oracle_enabled()
    {
        if let Some(caps) =
            crate::kernel::boot::provision_init_ipccall_direct_oracle(kernel, RING3_INIT_SERVER_TID)
        {
            init_args[5] = crate::kernel::boot::ipccall_direct_oracle_slot5(
                crate::kernel::boot::RISCV_IPCCALL_DIRECT_ORACLE_SELECTOR,
            );
            init_args[13] = caps.request_ep_cap as u64;
            init_args[14] = caps.reply_ep_cap as u64;
            crate::yarm_log!(
                "IPCCALL_DIRECT_ORACLE_SLOTS slot5={} slot13={} slot14={} req_eidx={} rep_eidx={}",
                init_args[5],
                init_args[13],
                init_args[14],
                caps.request_endpoint_idx,
                caps.reply_endpoint_idx
            );
        }
    }
    // Stage 196C/196D/196E/196F: default-off RISC-V oracle WORKLOADS reuse init slot 5
    // (supervisor_control_recv_ep, unused by init on RISC-V) as a sentinel: 7 = Stage 198E3C2C DIRECT
    // shared-region oracle; 1 = FutexWake live oracle (196C); 2 = queue-switch context-switch
    // FOUNDATION oracle (196D); 3 = FutexWait SWITCH oracle workload (196E/196F); 4 = FutexWait
    // no-incoming IDLE oracle workload (196F); 5/6 = Yield two/lone (196G). A normal boot leaves it 0
    // and init skips all. NB: these are WORKLOAD selectors only — the FutexWait retirement mechanism
    // itself is DEFAULT-ON (no knob) as of 196F. The chain never overwrites a selector the
    // shared-region oracle already set (guarded by `init_args[5] == 0`).
    // Stage 200C2C2: default-off RISC-V reply-receive TIMEOUT retirement oracle. Provisions a
    // request + a confined reply endpoint into init's CNode (the SAME arch-neutral
    // `provision_init_ipc_reply_timeout_oracle` used by the x86_64 and AArch64 cells) and encodes
    // the mode in the slot-5 value: 9 = timeout-wins, 10 = reply-wins. Mutually exclusive with
    // every other RISC-V slot-5 oracle: it fires only when slots 5/13/14 are ALL still zero, so a
    // selector collision fails closed (this oracle simply stands down). Transactional +
    // fail-closed inside the provisioning helper.
    //
    // 199E-R1(B): provisioning is gated on the COMPILE-TIME proof feature, not on the runtime
    // oracle selector. The two are deliberately different things — the feature decides whether the
    // client/server workload exists in the image, the selector decides whether the ORACLE pre-arms
    // a confined `OracleHardware` deadline. Gating provisioning on the selector meant a
    // selector-off boot provisioned nothing, so the ordinary `arm_production_reply_deadline`
    // registration had no workload to register for and production expiry was unobservable. x86_64
    // already publishes the canonical workload selector here; this brings RISC-V into line.
    // AArch64 is intentionally left as it was.
    #[cfg(feature = "riscv64-ipc-reply-timeout-oracle")]
    if init_args[5] == 0 && init_args[13] == 0 && init_args[14] == 0 {
        if let Some(caps) = crate::kernel::boot::provision_init_ipc_reply_timeout_oracle(
            kernel,
            RING3_INIT_SERVER_TID,
        ) {
            // Stage 200C2C2C-R2C: the selector is produced by the ARCHITECTURE-LOCAL encoder
            // in `yarm_ipc_abi::ipc_reply_liveness_abi` — the exact inverse of the decoder
            // userspace applies — so the kernel never hand-writes a slot-5 number and the
            // two sides cannot drift apart.
            // With a runtime selector armed this is that selector, unchanged; with NO selector it
            // is the TIMEOUT-WINS scenario — the one whose client blocks on a reply endpoint with a
            // finite timeout and lets the deadline win, i.e. the workload that drives
            // `IpcRecvTimeout -> arm_production_reply_deadline -> expiry -> collector/drain ->
            // TimedOut`. The encoder is the architecture-local one from the shared ABI, so the
            // kernel still never hand-writes a slot-5 number.
            //
            // 199E-R1: RISC-V publishes through its OWN entry point. With a runtime selector
            // armed the two are identical, so the accepted `OracleHardware` cell is unchanged;
            // with none armed this publishes `ProductionTimeoutWins` rather than `TimeoutWins`,
            // which is what tells userspace the deadline under test is the production one and
            // that the workload must therefore let BOTH parties block so the CPU can reach the
            // terminal idle boundary that arms the periodic timer. x86_64 keeps calling the
            // shared helper, so its selector-off cell is untouched.
            init_args[5] = crate::kernel::boot::riscv_ipc_reply_timeout_workload_selector();
            init_args[13] = caps.request_ep_cap as u64;
            init_args[14] = caps.reply_ep_cap as u64;
            crate::yarm_log!(
                "IPC_REPLY_TIMEOUT_ORACLE_SLOTS slot5={} slot13={} slot14={} req_eidx={} rep_eidx={} mode={}",
                init_args[5],
                init_args[13],
                init_args[14],
                caps.request_endpoint_idx,
                caps.reply_endpoint_idx,
                crate::kernel::boot::x86_ipc_reply_timeout_oracle_mode()
            );
        }
    }
    if init_args[5] == 0 && crate::kernel::boot::riscv_yield_lone_task_oracle_enabled() {
        init_args[5] = 6;
        crate::yarm_log!("RISCV_YIELD_LONE_TASK_ORACLE_PROVISION_OK slot5=6");
    } else if crate::kernel::boot::riscv_yield_two_task_oracle_enabled() {
        init_args[5] = 5;
        crate::yarm_log!("RISCV_YIELD_TWO_TASK_ORACLE_PROVISION_OK slot5=5");
    } else if crate::kernel::boot::riscv_futex_wait_idle_oracle_enabled() {
        init_args[5] = 4;
        crate::yarm_log!("RISCV_FUTEX_WAIT_IDLE_ORACLE_PROVISION_OK slot5=4");
    } else if crate::kernel::boot::riscv_futex_wait_oracle_enabled() {
        init_args[5] = 3;
        crate::yarm_log!("RISCV_FUTEX_WAIT_ORACLE_PROVISION_OK slot5=3");
    } else if crate::kernel::boot::riscv_queue_switch_foundation_oracle_enabled() {
        init_args[5] = 2;
        crate::yarm_log!("RISCV_QUEUE_SWITCH_FOUNDATION_PROVISION_OK slot5=2");
    } else if crate::kernel::boot::riscv_futex_wake_oracle_enabled() {
        init_args[5] = 1;
        crate::yarm_log!("RISCV_FUTEX_WAKE_ORACLE_PROVISION_OK slot5=1");
    }
    // Stage 200D-0D1: the RISC-V ExitCurrentTask live-oracle slot-5 write. This IS the
    // production activation — without it the feature and the knob arm nothing and init never
    // sees the scenario. The value is NOT written literally: it comes from the shared
    // `yarm_ipc_abi::exit_current_task_abi` encoder via `riscv_exit_current_task_selector()`,
    // and the init server decodes it through the inverse of that same helper. This oracle needs
    // no capabilities, so it takes slot 5 only, and is mutually exclusive with every slot-5
    // oracle above (guarded by `init_args[5] == 0`).
    // QEMU-IRQ1 §3: the UART external-interrupt witness. Compile-time gated only — a build with
    // the feature is the witness build — and mutually exclusive with every slot-5/13/14 cell above
    // (it stands down unless all three are still zero). The line is read from the executed
    // machine's DTB (`serial@` → `interrupts`), never assumed; with no DTB node nothing is bound.
    #[cfg(feature = "riscv-uart-irq-witness")]
    if init_args[5] == 0 && init_args[13] == 0 && init_args[14] == 0 {
        let dtb_line = captured_dtb()
            .and_then(|dtb| crate::arch::fdt::find_node_interrupt_by_name_prefix(dtb, b"serial@"))
            .and_then(|irq| u16::try_from(irq).ok());
        match dtb_line {
            Some(line) => {
                if let Some(p) = crate::kernel::boot::provision_init_uart_irq_witness(
                    kernel,
                    RING3_INIT_SERVER_TID,
                    init_asid,
                    line,
                ) {
                    init_args[5] = crate::kernel::boot::UART_IRQ_WITNESS_SELECTOR;
                    init_args[13] = p.notification_recv_cap as u64;
                    init_args[14] = p.park_endpoint_cap as u64;
                    crate::yarm_log!(
                        "IRQ1_WITNESS_SLOTS slot5={} slot13={} slot14={} notification={}",
                        init_args[5],
                        init_args[13],
                        init_args[14],
                        p.notification_idx
                    );
                }
            }
            None => crate::yarm_log!("IRQ1_WITNESS_PROVISION_FAIL step=dtb_uart_line"),
        }
    }
    // QEMU-SMP3: the two-hart witness's four kernel-built tasks. Compile-time gated, and armed only
    // with the AP dispatch knob; init itself is untouched.
    #[cfg(feature = "riscv64-smp3-witness")]
    if crate::kernel::boot::ap_user_dispatch_enabled()
        && let Err(e) = crate::arch::riscv64::smp3_witness::provision(kernel)
    {
        crate::yarm_log!("SMP3_WITNESS_PROVISION_FAIL err={:?} result=fail", e);
    }
    // AP-SCHED1: the production AP-scheduling witness — armed only WITHOUT the diagnostic knob.
    #[cfg(feature = "riscv64-apsched-witness")]
    if !crate::kernel::boot::ap_user_dispatch_enabled()
        && let Err(e) = crate::kernel::apsched_witness::provision(kernel)
    {
        crate::yarm_log!("APSW_PROVISION_FAIL err={:?} result=fail", e);
    }
    // VM-SHARED2: the fork-exclusion witness's endpoints (compile-time gated).
    #[cfg(all(feature = "vm-shared2-witness", not(feature = "hosted-dev")))]
    crate::kernel::vm_shared2_witness::provision(kernel, &mut init_args, RING3_INIT_SERVER_TID);
    // RT-SCHED1A: the RT selection witness's two user processes (provisioned, not placed). Compile-
    // time gated and armed only by `yarm.sched_profile=rt`.
    #[cfg(feature = "riscv64-rt-sched-witness")]
    if let Err(e) = crate::kernel::rt_witness::provision(kernel) {
        crate::yarm_log!("RTW_PROVISION_FAIL err={:?} result=fail", e);
    }
    #[cfg(feature = "riscv-exit-current-task-oracle")]
    if crate::kernel::boot::riscv_exit_oracle_enabled() && init_args[5] == 0 {
        init_args[5] = crate::kernel::boot::riscv_exit_current_task_selector();
        crate::yarm_log!(
            "EXIT_TASK_ORACLE_SLOTS arch=riscv64 slot5={} caps=none result=ok",
            init_args[5]
        );
    }
    // U9-PAGEFAULT1 §2 — the RISC-V TERMINAL-FAULT oracle slot-5 write.
    //
    // The same scenario, selector and knob the other two ports use: init takes one deliberate
    // unhandled read at address 0. Default-off, mutually exclusive with every slot-5 oracle
    // above (guarded by `init_args[5] == 0`), and needs no provisioned caps.
    if crate::kernel::boot::terminal_fault_oracle_enabled() && init_args[5] == 0 {
        init_args[5] = crate::kernel::boot::TERMINAL_FAULT_ORACLE_SELECTOR;
        crate::yarm_log!(
            "TERMINAL_FAULT_ORACLE_PROVISION_OK arch=riscv64 slot5={} caps=none result=ok",
            init_args[5]
        );
    }
    // U9-PAGEFAULT1 §2: the INSTRUCTION-FETCH scenario. Mutually exclusive with the read
    // scenario by the same `init_args[5] == 0` guard, so arming both knobs arms the read.
    if crate::kernel::boot::terminal_fault_fetch_oracle_enabled() && init_args[5] == 0 {
        init_args[5] = crate::kernel::boot::TERMINAL_FAULT_FETCH_ORACLE_SELECTOR;
        crate::yarm_log!(
            "TERMINAL_FAULT_FETCH_ORACLE_PROVISION_OK arch=riscv64 slot5={} caps=none result=ok",
            init_args[5]
        );
    }
    // BL2-a: the ILLEGAL-INSTRUCTION scenario — init executes one illegal instruction. Mutually
    // exclusive with the scenarios above by the same guard.
    if crate::kernel::boot::terminal_fault_illegal_oracle_enabled() && init_args[5] == 0 {
        init_args[5] = crate::kernel::boot::TERMINAL_FAULT_ILLEGAL_ORACLE_SELECTOR;
        crate::yarm_log!(
            "TERMINAL_FAULT_ILLEGAL_ORACLE_PROVISION_OK arch=riscv64 slot5={} caps=none result=ok",
            init_args[5]
        );
    }
    crate::yarm_log!(
        "YARM_FIRST_USER_STARTUP_ARGS tid={} arg0={} arg1={} arg2={} arg3={}",
        RING3_INIT_SERVER_TID,
        init_args[0],
        init_args[1],
        init_args[2],
        init_args[3]
    );
    kernel.spawn_user_task_from_image(
        init_reservation,
        UserImageSpec {
            tid: RING3_INIT_SERVER_TID,
            entry: init_entry,
            asid: Some(init_asid),
            class: TaskClass::SystemServer,
            startup_args: init_args,
            ..Default::default()
        },
    )?;
    kernel.set_task_brk_bounds(RING3_INIT_SERVER_TID, init_heap, init_heap)?;
    crate::yarm_log!(
        "YARM_INIT_DONE arch=riscv64 phase=kernel_static_init_elf image_id=0x{:x} seeded=0 initramfs_handled=1 devfs_handled=0",
        INITRAMFS_HELLO_WORLD_IMAGE_ID
    );
    // U9-RECV-FINAL — run the graduated proof HERE, while `&mut KernelState` is already held.
    //
    // It is not diagnostics: it runs the D3 scratch transaction and sets the completion flag that
    // gates `ap_scheduler_online_admission`. Its only trigger was the terminal broad acquisition,
    // which unlocking is removing — see `run_unlock_graduated_proof_at_bootstrap`. Placed at the
    // END of bootstrap so init's cnode exists, and before any AP is online, which is the
    // single-CPU topology the proof requires rather than merely happens to find.
    kernel.run_unlock_graduated_proof_at_bootstrap(RING3_INIT_SERVER_TID);
    Ok(())
}

#[cfg(any(feature = "hosted-dev", not(target_arch = "riscv64")))]
pub fn bootstrap_first_user_task(
    _kernel: &mut crate::kernel::boot::KernelState,
) -> Result<(), crate::kernel::boot::KernelError> {
    Ok(())
}

/// AP-SCHED2 §2 — the secondary handoff table size (slot = hart id); the policy owns the value.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
const QEMU_VIRT_HSM_SECONDARY_HART_LIMIT: usize = crate::arch::riscv_hart_admission::HANDOFF_SLOTS;
/// The trap stack of a parked secondary that has no dispatch-sized stack: it can only ever take
/// the park's own traps.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
const RISCV64_SECONDARY_STACK_BYTES: usize = 4096;
/// QEMU-SMP3 — a secondary's EXECUTION stack. It runs the release, the scheduler admission and
/// the first idle entry (formatting markers on the way), so it is sized for that rather than for
/// the old park loop alone.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
const RISCV64_SECONDARY_BOOT_STACK_BYTES: usize = 64 * 1024;
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
const RISCV64_SECONDARY_ACK_EMPTY: usize = 0;
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
const RISCV64_SECONDARY_ACK_START_REQUESTED: usize = 1;
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
const RISCV64_SECONDARY_ACK_PARKED: usize = 2;
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
// Stage 199D link 7: the ack now lands AFTER the trap-ready sequence, which emits six SBI
// console lines (an ecall per byte), so the boot hart's bounded wait must cover them.
const RISCV64_SECONDARY_ACK_POLL_ITERS: usize = 200_000_000;

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
#[repr(C)]
#[derive(Clone, Copy)]
struct SecondaryHartHandoff {
    /// OFFSET 0 — the OpenSBI hart id. Read by Rust only.
    hart_id: usize,
    /// OFFSET 8 — the hart's private execution stack top. **The secondary entry asm reads this
    /// at a hardcoded `ld sp, 8(a1)`, so this field must stay at offset 8.**
    stack_top: usize,
    /// OFFSET 16 — start/park acknowledgement.
    ack: usize,
    /// Stage 199D link 7: the authoritative LOGICAL CpuId this hart owns. Validated and claimed
    /// exactly once by the boot hart before the start request; `usize::MAX` means "no valid
    /// mapping", and the secondary fails closed on it.
    cpu_id: usize,
    /// Stage 199D link 7: the authoritative kernel `satp`, captured from the BOOT HART's live CSR
    /// rather than reconstructed. Installing the value the boot hart is actually executing on
    /// needs no ASID allocation and cannot materialise `Asid(0)`.
    kernel_satp: usize,
    /// Stage 199D link 7: this hart's PRIVATE trap-stack top, the value `sscratch` must hold for
    /// the existing trap-entry ABI (`yarm_riscv64_trap_vector` swaps `sp` with it). Separate from
    /// `stack_top`: the vector would otherwise clobber the running stack.
    trap_stack_top: usize,
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
impl SecondaryHartHandoff {
    const fn empty() -> Self {
        Self {
            hart_id: usize::MAX,
            stack_top: 0,
            ack: RISCV64_SECONDARY_ACK_EMPTY,
            cpu_id: usize::MAX,
            kernel_satp: 0,
            trap_stack_top: 0,
        }
    }
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
#[repr(align(16))]
#[derive(Clone, Copy)]
struct SecondaryHartStack([u8; RISCV64_SECONDARY_STACK_BYTES]);

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
#[repr(align(16))]
#[derive(Clone, Copy)]
struct SecondaryBootStack([u8; RISCV64_SECONDARY_BOOT_STACK_BYTES]);

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static mut RISCV64_SECONDARY_HANDOFFS: [SecondaryHartHandoff; QEMU_VIRT_HSM_SECONDARY_HART_LIMIT] =
    [SecondaryHartHandoff::empty(); QEMU_VIRT_HSM_SECONDARY_HART_LIMIT];
/// AP-SCHED3 §A — the secondaries' EXECUTION stacks, indexed by LOGICAL CPU − 1 (never by hart
/// id): only a hart that claimed a logical CPU is ever started, and the ceiling bounds those, so
/// the pool is sized to the ceiling rather than to the hart-id table.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static mut RISCV64_SECONDARY_STACKS: [SecondaryBootStack;
    crate::arch::riscv_hart_admission::SECONDARY_STACK_SLOTS] =
    [SecondaryBootStack([0; RISCV64_SECONDARY_BOOT_STACK_BYTES]);
        crate::arch::riscv_hart_admission::SECONDARY_STACK_SLOTS];

/// AP-SCHED2 §2 / AP-SCHED3 §A — the dispatch-sized trap stacks, one per secondary the production
/// ceiling admits (index = logical CPU − 1, `riscv_hart_admission::dispatch_stack_index`). A
/// dispatching CPU runs the whole syscall, fault and timer settlement on its trap stack exactly as
/// the boot hart does, so each gets the boot hart's size: the `riscv-trap-stack-debt` note on
/// `RISCV_TRAP_STACK_SIZE` is why that is a correctness size and not a measured bound, and no stack
/// is shared. Cost: 7 × 2 MiB = 14 MiB of `.bss`, reserved statically on every machine whatever
/// its hart count (RAM only, not image size), beside the boot hart's own 2 MiB; allocation
/// proportional to the admitted CPUs is open work. `stage_riscv64_ram_map` refuses to boot if the
/// image's end reaches the initrd QEMU places above it.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static mut RISCV64_DISPATCH_TRAP_STACKS: [RiscvTrapStack;
    crate::arch::riscv_hart_admission::DISPATCH_TRAP_STACKS] =
    [const { RiscvTrapStack([0; RISCV_TRAP_STACK_SIZE]) };
        crate::arch::riscv_hart_admission::DISPATCH_TRAP_STACKS];

/// AP-SCHED2 §2 — logical CPUs that hold a dispatch-sized trap stack (bit 0, the boot hart's,
/// always). Only these are released to dispatch in production.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static RISCV64_DISPATCH_CAPABLE: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(1);

/// The logical CPUs that may dispatch: the boot hart and every secondary given a dispatch stack.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
pub fn riscv_dispatch_capable_bitmap() -> u64 {
    RISCV64_DISPATCH_CAPABLE.load(core::sync::atomic::Ordering::Acquire)
}

/// QEMU-SMP3 — the size of each published secondary trap-stack region (index = slot), stored
/// BEFORE its top, so a reader that sees the top sees the size.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static RISCV64_SECONDARY_TRAP_STACK_SIZES: [core::sync::atomic::AtomicUsize;
    QEMU_VIRT_HSM_SECONDARY_HART_LIMIT] =
    [const { core::sync::atomic::AtomicUsize::new(0) }; QEMU_VIRT_HSM_SECONDARY_HART_LIMIT];

/// Stage 199D link 7: per-hart TRAP stacks. `sscratch` must point at a stack the trap vector can
/// swap `sp` with; reusing `RISCV64_SECONDARY_STACKS` would let a trap clobber the very stack the
/// parked hart is running on, and sharing the boot hart's `RISCV_TRAP_STACK` would corrupt it.
///
/// AP-SCHED3 §A: indexed by logical CPU − 1, like the execution stacks.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static mut RISCV64_SECONDARY_TRAP_STACKS: [SecondaryHartStack;
    crate::arch::riscv_hart_admission::SECONDARY_STACK_SLOTS] =
    [SecondaryHartStack([0; RISCV64_SECONDARY_STACK_BYTES]);
        crate::arch::riscv_hart_admission::SECONDARY_STACK_SLOTS];

/// Stage 199D link 7: which logical CpuIds have been claimed, so a duplicate mapping fails closed.
/// Bit N set ⇒ `CpuId(N)` is already owned. Bit 0 is pre-claimed for the boot hart.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static RISCV64_CPU_ID_CLAIMED: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(1);

/// Stage 199D link 2: logical CpuIds whose hart acknowledged TRAP-READY PARKED. Only a hart that
/// published `RISCV_SECONDARY_TRAP_READY_PARKED` and then set `ack` is eligible for scheduler
/// registration — the ack is the boot hart's proof that link 7 completed on that hart.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static RISCV64_TRAP_READY_ACKED: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// The trap-ready-acknowledged CpuId bitmap, for the boot hart's registration step.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
pub fn riscv_trap_ready_acked_bitmap() -> u64 {
    RISCV64_TRAP_READY_ACKED.load(core::sync::atomic::Ordering::Acquire)
}

#[cfg(any(feature = "hosted-dev", not(target_arch = "riscv64")))]
pub fn riscv_trap_ready_acked_bitmap() -> u64 {
    0
}

/// Stage 199D link 7: the trap-stack top of each secondary, published so the trap bridge can
/// derive the trapping hart's logical CpuId from the frame pointer it was handed. Index = slot;
/// `0` = unclaimed.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static RISCV64_SECONDARY_TRAP_STACK_TOPS: [core::sync::atomic::AtomicUsize;
    QEMU_VIRT_HSM_SECONDARY_HART_LIMIT] =
    [const { core::sync::atomic::AtomicUsize::new(0) }; QEMU_VIRT_HSM_SECONDARY_HART_LIMIT];

/// Stage 199D link 7: logical CpuId owned by each secondary slot; `usize::MAX` = unowned.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static RISCV64_SECONDARY_CPU_IDS: [core::sync::atomic::AtomicUsize;
    QEMU_VIRT_HSM_SECONDARY_HART_LIMIT] = [const { core::sync::atomic::AtomicUsize::new(usize::MAX) };
    QEMU_VIRT_HSM_SECONDARY_HART_LIMIT];

/// The park trap-stack top of logical CPU `cpu`, or `None` outside the secondary pool.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn secondary_park_trap_stack_top_for_cpu(cpu: usize) -> Option<usize> {
    let index = crate::arch::riscv_hart_admission::dispatch_stack_index(
        cpu,
        crate::arch::riscv_hart_admission::SECONDARY_STACK_SLOTS,
    )?;
    let stacks = core::ptr::addr_of_mut!(RISCV64_SECONDARY_TRAP_STACKS) as *mut SecondaryHartStack;
    // SAFETY: `index < SECONDARY_STACK_SLOTS` by the policy; only the address is taken.
    Some(
        (unsafe {
            stacks
                .add(index)
                .cast::<u8>()
                .add(RISCV64_SECONDARY_STACK_BYTES) as usize
        }) & !0xf,
    )
}

/// Validate and CLAIM a logical CpuId for `hart_id`, or fail closed.
///
/// **The hart id is NOT the logical CpuId.** OpenSBI chooses the boot hart nondeterministically —
/// a QEMU `-smp 2` boot may enter on hart 0 or hart 1 — while the trap bridge always names the
/// boot hart `CpuId(BOOTSTRAP_CPU_ID)`. So logical CPU 0 belongs to whichever hart booted, and a
/// secondary must never receive it. Assuming `hart_id == CpuId` collided exactly there: when
/// OpenSBI booted hart 1, secondary hart 0 claimed logical CpuId 0 — the boot hart's own id.
///
/// Logical id 0 is therefore PRE-CLAIMED for the boot hart, and each secondary is allocated the
/// lowest free id ≥ 1, deterministically in hart-id order. Out of range for the scheduler's
/// `MAX_CPUS`, out of range for the handoff table, the boot hart's own hart id, or no free id all
/// return `None`. The claim is a compare-and-swap, so no id can be handed to two harts.
///
/// AP-SCHED2 §2: both decisions are the policy's (`riscv_hart_admission`), so the hosted suite
/// executes exactly this rule; a refusal is named by the caller.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn claim_logical_cpu_id_for_hart(
    hart_id: usize,
) -> Result<usize, crate::arch::riscv_hart_admission::Exclusion> {
    use crate::arch::riscv_hart_admission as policy;
    use core::sync::atomic::Ordering;
    policy::admissible_secondary_hart(hart_id, boot_hart_id())?;
    let mut seen = RISCV64_CPU_ID_CLAIMED.load(Ordering::Acquire);
    loop {
        // Lowest free logical id at or above 1 — id 0 is the boot hart's, always.
        let id = policy::next_logical_cpu(seen, crate::kernel::scheduler::MAX_CPUS)?;
        match RISCV64_CPU_ID_CLAIMED.compare_exchange_weak(
            seen,
            seen | (1u64 << id),
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return Ok(id),
            Err(observed) => seen = observed,
        }
    }
}

/// Stage 199D link 7: the logical CpuId of the hart whose trap stack contains `frame_ptr`.
///
/// The trap vector swaps `sp` with `sscratch`, so every trap frame is allocated on the trapping
/// hart's OWN trap stack. Matching the frame against the published per-hart trap-stack regions is
/// therefore an authoritative hart-local derivation — no new CSR, no per-CPU register convention,
/// and no lock. A frame outside every secondary region belongs to the boot hart.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn riscv_logical_cpu_for_trap_frame(frame_ptr: usize) -> crate::kernel::scheduler::CpuId {
    use core::sync::atomic::Ordering;
    for slot in 0..QEMU_VIRT_HSM_SECONDARY_HART_LIMIT {
        let Some((base, top)) = secondary_trap_stack_region(slot) else {
            continue;
        };
        if frame_ptr >= base && frame_ptr < top {
            let cpu = RISCV64_SECONDARY_CPU_IDS[slot].load(Ordering::Acquire);
            if cpu != usize::MAX && cpu <= u8::MAX as usize {
                return crate::kernel::scheduler::CpuId(cpu as u8);
            }
        }
    }
    crate::kernel::scheduler::CpuId(crate::arch::platform_constants::BOOTSTRAP_CPU_ID)
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
unsafe extern "C" {
    fn yarm_riscv64_secondary_entry() -> !;
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
#[unsafe(no_mangle)]
extern "C" fn yarm_riscv64_secondary_boot(handoff_ptr: usize) -> ! {
    let mut hart_id = usize::MAX;
    // QEMU-SMP3: the logical CPU this hart parks as, once link 7 completed on it.
    let mut parked_cpu: Option<usize> = None;
    if handoff_ptr != 0 {
        let handoff = handoff_ptr as *const SecondaryHartHandoff;
        unsafe {
            hart_id = core::ptr::read_volatile(core::ptr::addr_of!((*handoff).hart_id));
        }
    }
    // Stage 199D link 7: the acknowledgement is written at the END of the trap-ready sequence,
    // not here. The boot hart blocks on it in `wait_for_secondary_ack`, so deferring it (a) makes
    // `ack=1` attest "trap-ready and parked" rather than merely "reached Rust", and (b) keeps the
    // two harts off the shared SBI console at the same time — acking early let the boot hart
    // resume mid-sequence and interleave its own markers with the secondary's, corrupting both.
    // Required early-boot marker: a non-bootstrap hart has reached a safe,
    // Rust-controlled park. This runs on the secondary's own per-hart stack,
    // with interrupts masked, before it could ever touch kernel bootstrap.
    early_marker!("RISCV_SECONDARY_HART_PARK hart={}", hart_id);
    crate::arch::riscv64::console::write_line("YARM_RISCV64_SMP_SECONDARY_PARKED");

    // ── Stage 199D link 7: TRAP-READY PARKED foundation ──────────────────────────────────
    //
    // Give this hart a valid kernel execution/trap context, then park with EVERY interrupt
    // admission still disabled. No scheduler registration, no task selection, no user return,
    // no timer, no cross-CPU work consumption — CPU 1 does NOT become scheduler-online here.
    //
    // Ordering is causal and load-bearing: identity → address space → trap stack → trap vector
    // → interrupt proof → park. The real vector is installed LAST of the state steps, because
    // until `satp`, `sscratch` and the CPU identity are valid a trap taken through it could not
    // be serviced.
    if handoff_ptr != 0 {
        let handoff = handoff_ptr as *const SecondaryHartHandoff;
        let (cpu_id, kernel_satp, trap_stack_top) = unsafe {
            (
                core::ptr::read_volatile(core::ptr::addr_of!((*handoff).cpu_id)),
                core::ptr::read_volatile(core::ptr::addr_of!((*handoff).kernel_satp)),
                core::ptr::read_volatile(core::ptr::addr_of!((*handoff).trap_stack_top)),
            )
        };
        // Fail closed: an unvalidated mapping parks in the pre-existing safe loop rather than
        // installing a trap vector it has no identity to service.
        if cpu_id == usize::MAX || trap_stack_top == 0 {
            early_marker!(
                "RISCV_SECONDARY_TRAP_READY_DECLINED hart={} reason=no_valid_cpu_id_mapping",
                hart_id
            );
        } else {
            // (1) hart-local CPU binding, published BEFORE any trap code can run.
            early_marker!(
                "RISCV_SECONDARY_CPU_ID_BOUND hart={} cpu={} trap_stack_top=0x{:x}",
                hart_id,
                cpu_id,
                trap_stack_top
            );
            // (2) the authoritative kernel address space, followed by the required fence.
            //     Every reported value is READ BACK from the CSR, never the intended value.
            let satp_readback: usize;
            unsafe {
                core::arch::asm!(
                    "csrw satp, {v}",
                    "sfence.vma x0, x0",
                    "csrr {out}, satp",
                    v = in(reg) kernel_satp,
                    out = out(reg) satp_readback,
                    options(nostack, preserves_flags)
                );
            }
            early_marker!(
                "RISCV_SECONDARY_KERNEL_SATP_ACTIVE hart={} cpu={} satp=0x{:x} sfence=1",
                hart_id,
                cpu_id,
                satp_readback
            );
            // (3) `sscratch` per the EXISTING trap-entry ABI: the vector's first act is
            //     `csrrw sp, sscratch, sp`, so this must be this hart's own trap-stack top.
            let sscratch_readback: usize;
            unsafe {
                core::arch::asm!(
                    "csrw sscratch, {v}",
                    "csrr {out}, sscratch",
                    v = in(reg) trap_stack_top,
                    out = out(reg) sscratch_readback,
                    options(nostack, preserves_flags)
                );
            }
            early_marker!(
                "RISCV_SECONDARY_SSCRATCH_READY hart={} cpu={} sscratch=0x{:x}",
                hart_id,
                cpu_id,
                sscratch_readback
            );
            // (4) the REAL trap vector — only now that identity, address space and trap stack
            //     are all valid.
            let stvec_readback: usize;
            let vector = unsafe { core::ptr::addr_of!(yarm_riscv64_trap_vector) as usize };
            unsafe {
                core::arch::asm!(
                    "csrw stvec, {v}",
                    "csrr {out}, stvec",
                    v = in(reg) vector,
                    out = out(reg) stvec_readback,
                    options(nostack, preserves_flags)
                );
            }
            early_marker!(
                "RISCV_SECONDARY_TRAP_VECTOR_INSTALLED hart={} cpu={} stvec=0x{:x} expected=0x{:x}",
                hart_id,
                cpu_id,
                stvec_readback,
                vector
            );
            // (5) prove every interrupt admission is still shut. `sie` is cleared outright (no
            //     SSIE, no STIE, no SEIE) and `sstatus.SIE` stays 0 — both read back.
            let sie_readback: usize;
            let sstatus_readback: usize;
            unsafe {
                core::arch::asm!(
                    "csrw sie, zero",
                    "csrci sstatus, 2",
                    "csrr {sie}, sie",
                    "csrr {sst}, sstatus",
                    sie = out(reg) sie_readback,
                    sst = out(reg) sstatus_readback,
                    options(nostack, preserves_flags)
                );
            }
            early_marker!(
                "RISCV_SECONDARY_INTERRUPTS_DISABLED hart={} cpu={} sie=0x{:x} sstatus_sie={} ssie={} stie={} seie={}",
                hart_id,
                cpu_id,
                sie_readback,
                (sstatus_readback >> 1) & 1,
                (sie_readback >> 1) & 1,
                (sie_readback >> 5) & 1,
                (sie_readback >> 9) & 1
            );
            // (5b) QEMU-SMP3 — `sie.SSIE` as a WAKE SOURCE ONLY. With `sstatus.SIE` still 0 no
            //      trap can be taken here; a pending supervisor software interrupt merely ends
            //      the park's `wfi` (QEMU resumes `wfi` only for a pending interrupt enabled in
            //      `sie`, and the old park, with `sie = 0`, could never be released at all). Only
            //      the boot hart's release — sent under `yarm.ap_user_dispatch=1` — ever raises it.
            let wake_sie = crate::arch::riscv64::ipi::enable_ssie_on_this_hart();
            let wake_sstatus: usize;
            unsafe {
                core::arch::asm!("csrr {0}, sstatus", out(reg) wake_sstatus,
                    options(nostack, nomem, preserves_flags));
            }
            early_marker!(
                "RISCV_SECONDARY_PARK_WAKE_SOURCE hart={} cpu={} sie=0x{:x} ssie={} sstatus_sie={} delivery=wfi_wake_only",
                hart_id,
                cpu_id,
                wake_sie,
                (wake_sie >> 1) & 1,
                (wake_sstatus >> 1) & 1
            );
            // (6) trap-ready, and parked. Nothing below this point runs any kernel work.
            early_marker!(
                "RISCV_SECONDARY_TRAP_READY_PARKED hart={} cpu={} online=0 user=0 scheduler=0",
                hart_id,
                cpu_id
            );
            parked_cpu = Some(cpu_id);
        }
    }

    // Trap-ready (or explicitly declined) and about to park: release the boot hart. Nothing below
    // this point writes to the console, so the boot hart's own markers cannot interleave.
    if handoff_ptr != 0 {
        let handoff = handoff_ptr as *mut SecondaryHartHandoff;
        unsafe {
            core::ptr::write_volatile(
                core::ptr::addr_of_mut!((*handoff).ack),
                RISCV64_SECONDARY_ACK_PARKED,
            );
        }
    }

    // The park. QEMU-SMP3: a trap-ready hart leaves it only through the boot hart's release —
    // its flag, announced by an IPI that ends this `wfi`. Every other wake re-parks.
    loop {
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack, preserves_flags));
        }
        if let Some(cpu_id) = parked_cpu {
            let cpu = crate::kernel::scheduler::CpuId(cpu_id as u8);
            if crate::arch::riscv64::ipi::take_park_release(cpu) {
                #[cfg(feature = "riscv64-smp3-witness")]
                crate::arch::riscv64::smp3_witness::note_park_release(cpu, hart_id);
                riscv_secondary_dispatch_main(cpu, hart_id);
            }
        }
    }
}

/// QEMU-SMP3 — a released secondary's life, from the park to its first idle boundary.
///
/// Order is the contract:
/// 1. the release is the END of the boot hart's `&mut KernelState` window, so nothing shared was
///    touched before it;
/// 2. `sstatus.SUM`, which the boot hart's first user entry sets for itself: this hart's trap path
///    reaches its users' memory the same way;
/// 3. the scheduler's ONE admission transition (`admit_pinned_dispatch`: wake-only → dispatching,
///    placeholder cleared, balanced placement never chooses it) — the same owner AArch64 uses;
/// 4. this hart's idle wake source, then its publication as an IPI target, last;
/// 5. the same authenticated idle boundary the boot hart parks at: `sscratch` at its own trap-stack
///    top, its own latch armed, `SIE` set only inside the stack-free `wfi` loop.
///
/// Any refusal leaves the CPU wake-only and masked.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn riscv_secondary_dispatch_main(cpu: crate::kernel::scheduler::CpuId, hart_id: usize) -> ! {
    const SSTATUS_SUM: usize = 1 << 18;
    let sstatus: usize;
    unsafe {
        core::arch::asm!(
            "csrs sstatus, {sum}",
            "csrr {out}, sstatus",
            sum = in(reg) SSTATUS_SUM,
            out = out(reg) sstatus,
            options(nostack, preserves_flags)
        );
    }
    early_marker!(
        "RISCV_SMP3_SECONDARY_RELEASED hart={} cpu={} sum={} sstatus_sie={}",
        hart_id,
        cpu.0,
        (sstatus >> 18) & 1,
        (sstatus >> 1) & 1
    );
    let Some(shared) = trap_shared_kernel_riscv() else {
        riscv_secondary_unadmitted(cpu, "no_shared_kernel");
    };
    if !crate::kernel::boot::ap_user_dispatch_enabled() {
        riscv_secondary_production_admission(shared, cpu, hart_id);
    }
    if let Err(e) = shared.admit_ap_pinned_dispatch_split(cpu) {
        early_marker!(
            "RISCV_SMP3_SECONDARY_ADMISSION_REFUSED cpu={} reason={:?} result=fail",
            cpu.0,
            e
        );
        riscv_secondary_unadmitted(cpu, "scheduler_refused");
    }
    crate::arch::riscv64::timer::mark_idle_wake_source(cpu.0 as usize);
    crate::arch::riscv64::ipi::mark_ready(cpu);
    early_marker!(
        "RISCV_SMP3_SECONDARY_ADMITTED hart={} cpu={} wake_only=0 balance_excluded=1 idle_placeholder=cleared ipi_ready=1 trap_stack_top=0x{:x} result=ok",
        hart_id,
        cpu.0,
        riscv_trap_stack_top_for_cpu(cpu.0 as usize).unwrap_or(0)
    );
    #[cfg(feature = "riscv64-smp3-witness")]
    crate::arch::riscv64::smp3_witness::secondary_admitted(shared, cpu);
    // AP-SCHED1 §3: the secondary has run only in the kernel's space so far; the transition is
    // the same one every idle arrival takes, so its first idle is no exception.
    crate::arch::hal::leave_user_root(cpu);
    crate::arch::riscv64::timer::reestablish_idle_boundary(cpu.0 as usize);
    riscv_idle_halt(cpu, "secondary_idle_awaiting_ipi")
}

/// AP-SCHED1 §4 — a released secondary's PRODUCTION admission: no knob, no fixed task identities,
/// no pinning. The CPU joins balanced placement and runs whatever the ordinary owners place on it.
///
/// Order is the contract — admission is published LAST, once the CPU can take both work and
/// interrupts:
/// 1. the kernel's own address space (`leave_user_root`): the root this CPU's idle holds is never
///    a user one, so no teardown has to wait on an idle CPU;
/// 2. its OWN periodic timer (`arm_secondary_timer`): an unpinned, non-yielding task placed here is
///    preempted by this CPU's quantum, and an idle wait has a periodic wake. It consumes only this
///    CPU's quantum; the global tick stays the clock owner's;
/// 3. its idle wake source, then its publication as a reschedule-IPI target: every enqueue another
///    CPU commits here is followed by a notification that reaches it;
/// 4. the scheduler's ONE transition (`admit_dispatch`): out of wake-only, idle placeholder
///    cleared, and — unlike the diagnostic `admit_pinned_dispatch` — eligible for balanced
///    placement.
///
/// A refusal at (2) or (4) leaves the CPU wake-only, with every enable bit cleared.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn riscv_secondary_production_admission(
    shared: &'static crate::runtime::SharedKernel,
    cpu: crate::kernel::scheduler::CpuId,
    hart_id: usize,
) -> ! {
    let root_released = crate::arch::hal::leave_user_root(cpu);
    if !crate::arch::riscv64::timer::arm_secondary_timer(cpu.0 as usize) {
        riscv_secondary_unadmitted(cpu, "no_ap_timer");
    }
    crate::arch::riscv64::timer::mark_idle_wake_source(cpu.0 as usize);
    crate::arch::riscv64::ipi::mark_ready(cpu);
    // AP-SCHED2 §2: interrupt readiness is checked from the hart's own state, not assumed from
    // the calls above — a CPU that cannot take its timer and the reschedule IPI is never admitted.
    if !riscv_secondary_irq_ready(cpu) {
        riscv_secondary_unadmitted(cpu, "no_irq_ready");
    }
    if let Err(e) = shared.admit_ap_dispatch_split(cpu) {
        early_marker!(
            "RISCV_AP_SCHED_ADMISSION_REFUSED cpu={} reason={:?} result=fail",
            cpu.0,
            e
        );
        riscv_secondary_unadmitted(cpu, "scheduler_refused");
    }
    early_marker!(
        "RISCV_AP_SCHED_ADMITTED hart={} cpu={} mode=production wake_only=0 balance_excluded=0 timer=own ipi_ready=1 root=kernel root_released={} trap_stack_top=0x{:x} result=ok",
        hart_id,
        cpu.0,
        u8::from(root_released),
        riscv_trap_stack_top_for_cpu(cpu.0 as usize).unwrap_or(0)
    );
    early_marker!(
        "RISCV_AP_STATE cpu={} discovered=1 initialized=1 irq_ready=1 admitted=1 dispatching=1 reason=none",
        cpu.0
    );
    #[cfg(feature = "riscv64-apsched-witness")]
    crate::kernel::apsched_witness::ap_admitted(cpu);
    crate::arch::riscv64::timer::reestablish_idle_boundary(cpu.0 as usize);
    riscv_idle_halt(cpu, "secondary_idle_awaiting_work")
}

/// AP-SCHED2 §2 — the interrupt-ready state of THIS hart: `sie.STIE` and `sie.SSIE` are set, its
/// timer is recorded as armed, and it is published as a reschedule-IPI target.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn riscv_secondary_irq_ready(cpu: crate::kernel::scheduler::CpuId) -> bool {
    const SIE_SSIE: usize = 1 << 1;
    const SIE_STIE: usize = 1 << 5;
    let sie: usize;
    unsafe {
        core::arch::asm!("csrr {}, sie", out(reg) sie, options(nostack, preserves_flags));
    }
    sie & (SIE_SSIE | SIE_STIE) == (SIE_SSIE | SIE_STIE)
        && crate::arch::riscv64::timer::stie_enabled_on(cpu.0 as usize)
        && crate::arch::riscv64::ipi::ready(cpu)
}

/// A released secondary whose admission failed: nothing is ever placed on it (it stays
/// wake-only, so the scheduler refuses every enqueue to it and balanced placement skips it), it
/// is withdrawn as an IPI target, and it waits with every interrupt source disabled. AP-SCHED2 §2:
/// named with the states it did reach.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn riscv_secondary_unadmitted(cpu: crate::kernel::scheduler::CpuId, reason: &str) -> ! {
    unsafe {
        core::arch::asm!(
            "csrw sie, zero",
            "csrci sstatus, 2",
            options(nostack, preserves_flags)
        );
    }
    let irq_ready = crate::arch::riscv64::timer::stie_enabled_on(cpu.0 as usize)
        && crate::arch::riscv64::ipi::ready(cpu);
    crate::arch::riscv64::ipi::withdraw_ready(cpu);
    early_marker!(
        "RISCV_SMP3_SECONDARY_UNADMITTED cpu={} reason={} result=fail",
        cpu.0,
        reason
    );
    early_marker!(
        "RISCV_AP_STATE cpu={} discovered=1 initialized=1 irq_ready={} admitted=0 dispatching=0 reason={}",
        cpu.0,
        u8::from(irq_ready),
        reason
    );
    crate::arch::riscv64::timer::halt_wait_loop()
}

/// The execution-stack top of logical CPU `cpu`, or `None` outside the secondary pool.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn secondary_boot_stack_top_for_cpu(cpu: usize) -> Option<usize> {
    let index = crate::arch::riscv_hart_admission::dispatch_stack_index(
        cpu,
        crate::arch::riscv_hart_admission::SECONDARY_STACK_SLOTS,
    )?;
    let stacks = core::ptr::addr_of_mut!(RISCV64_SECONDARY_STACKS) as *mut SecondaryBootStack;
    // SAFETY: `index < SECONDARY_STACK_SLOTS` by the policy; only the address is taken.
    Some(unsafe {
        stacks
            .add(index)
            .cast::<u8>()
            .add(RISCV64_SECONDARY_BOOT_STACK_BYTES) as usize
    })
}

/// The trap-stack region `(top, size)` a claimed logical CPU gets. AP-SCHED2 §2: every logical
/// CPU the policy gives a dispatch stack gets its OWN dispatch-sized one, and is published
/// dispatch-capable; any other keeps the slot's park-sized stack and is never released.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn secondary_trap_stack_for(slot: usize, cpu_id: usize) -> (usize, usize) {
    use crate::arch::riscv_hart_admission as policy;
    match policy::dispatch_stack_index(cpu_id, policy::DISPATCH_TRAP_STACKS) {
        Some(index) => {
            let stacks = core::ptr::addr_of!(RISCV64_DISPATCH_TRAP_STACKS) as *const RiscvTrapStack;
            // SAFETY: `index < DISPATCH_TRAP_STACKS` by the policy; only the address is taken.
            let base = unsafe { stacks.add(index) } as usize;
            RISCV64_DISPATCH_CAPABLE.fetch_or(1u64 << cpu_id, core::sync::atomic::Ordering::AcqRel);
            ((base + RISCV_TRAP_STACK_SIZE) & !0xf, RISCV_TRAP_STACK_SIZE)
        }
        None => {
            early_marker!(
                "RISCV_AP_EXCLUDED cpu={} slot={} reason={}",
                cpu_id,
                slot,
                policy::Exclusion::NoDispatchStack.marker()
            );
            match secondary_park_trap_stack_top_for_cpu(cpu_id) {
                Some(top) => (top, RISCV64_SECONDARY_STACK_BYTES),
                None => (0, 0),
            }
        }
    }
}

/// Returns the handoff to start the hart with, or `None` when its claim was refused: such a hart
/// is named (`RISCV_SECONDARY_CPU_ID_REJECTED … reason=`) and NEVER started, so it cannot hold a
/// logical identity, a stack or any work (AP-SCHED3 §A: a hart beyond the production ceiling is
/// excluded exactly like one beyond the handoff table).
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn prepare_secondary_handoff(slot: usize, hart_id: usize) -> Option<usize> {
    use core::sync::atomic::Ordering;
    let handoffs = core::ptr::addr_of_mut!(RISCV64_SECONDARY_HANDOFFS) as *mut SecondaryHartHandoff;
    let handoff = unsafe { handoffs.add(slot) };
    // Stage 199D link 7: validate + claim the logical CpuId, capture the BOOT HART's live `satp`
    // as the authoritative kernel root (no ASID is allocated, so `Asid(0)` cannot be
    // materialised), and publish this hart's trap-stack region so the trap bridge can derive the
    // trapping CpuId from a frame pointer. A rejected mapping leaves `cpu_id = usize::MAX` and
    // the secondary fails closed into its pre-existing safe park.
    let claim = claim_logical_cpu_id_for_hart(hart_id);
    if let Err(why) = claim {
        early_marker!(
            "RISCV_SECONDARY_CPU_ID_REJECTED hart={} slot={} reason={} started=0",
            hart_id,
            slot,
            why.marker()
        );
        return None;
    }
    let cpu_id = *claim.as_ref().unwrap_or(&usize::MAX);
    // The execution stack is the claimed logical CPU's own (AP-SCHED3 §A). A claim always lies
    // inside the pool (the ceiling bounds both); one that did not would be refused here, by name.
    let Some(boot_stack_top) = secondary_boot_stack_top_for_cpu(cpu_id) else {
        early_marker!(
            "RISCV_SECONDARY_CPU_ID_REJECTED hart={} slot={} reason={} started=0",
            hart_id,
            slot,
            crate::arch::riscv_hart_admission::Exclusion::NoDispatchStack.marker()
        );
        return None;
    };
    let (trap_stack_top, trap_stack_size) = if cpu_id == usize::MAX {
        (0, 0)
    } else {
        secondary_trap_stack_for(slot, cpu_id)
    };
    let boot_hart_satp: usize;
    unsafe {
        core::arch::asm!("csrr {out}, satp", out = out(reg) boot_hart_satp,
            options(nostack, nomem, preserves_flags));
    }
    if cpu_id != usize::MAX {
        RISCV64_SECONDARY_CPU_IDS[slot].store(cpu_id, Ordering::Release);
        RISCV64_SECONDARY_TRAP_STACK_SIZES[slot].store(trap_stack_size, Ordering::Release);
        RISCV64_SECONDARY_TRAP_STACK_TOPS[slot].store(trap_stack_top, Ordering::Release);
    }
    unsafe {
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*handoff).hart_id), hart_id);
        core::ptr::write_volatile(
            core::ptr::addr_of_mut!((*handoff).stack_top),
            boot_stack_top,
        );
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*handoff).cpu_id), cpu_id);
        core::ptr::write_volatile(
            core::ptr::addr_of_mut!((*handoff).kernel_satp),
            boot_hart_satp,
        );
        core::ptr::write_volatile(
            core::ptr::addr_of_mut!((*handoff).trap_stack_top),
            trap_stack_top,
        );
        core::ptr::write_volatile(
            core::ptr::addr_of_mut!((*handoff).ack),
            RISCV64_SECONDARY_ACK_START_REQUESTED,
        );
    }
    Some(handoff as usize)
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn secondary_ack(slot: usize) -> usize {
    let handoffs = core::ptr::addr_of!(RISCV64_SECONDARY_HANDOFFS) as *const SecondaryHartHandoff;
    let handoff = unsafe { handoffs.add(slot) };
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!((*handoff).ack)) }
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn wait_for_secondary_ack(slot: usize) -> bool {
    for _ in 0..RISCV64_SECONDARY_ACK_POLL_ITERS {
        if secondary_ack(slot) == RISCV64_SECONDARY_ACK_PARKED {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

/// Ensures the QEMU-virt secondary harts are brought to a Rust-controlled
/// park exactly once. On QEMU virt + OpenSBI, non-boot harts wait in firmware
/// for an HSM `hart_start`; this drives that start so each secondary lands in
/// `yarm_riscv64_secondary_boot`, emits `RISCV_SECONDARY_HART_PARK hart=N`,
/// and spins in `wfi`. The `swap` guard makes this idempotent so the early
/// (pre-bootstrap) call and the legacy post-bootstrap call cannot double-start
/// a hart (`SBI_ERR_ALREADY_*`).
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static RISCV64_SECONDARIES_PARKED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn park_qemu_virt_secondaries_once(context: &str) {
    if RISCV64_SECONDARIES_PARKED.swap(true, core::sync::atomic::Ordering::AcqRel) {
        return;
    }

    let hsm_available =
        match crate::arch::riscv64::sbi::probe_extension(crate::arch::riscv64::sbi::SBI_EXT_HSM) {
            Ok(0) => false,
            Ok(_) => true,
            Err(_) => false,
        };
    if !hsm_available {
        early_marker!(
            "RISCV_SECONDARY_PARK_SKIPPED reason=no_hsm context={}",
            context
        );
        return;
    }

    let entry_addr = (yarm_riscv64_secondary_entry as *const () as usize)
        .saturating_sub(crate::arch::platform_constants::KERNEL_LINK_VIRT_BASE as usize);
    // Use the OpenSBI-reported boot-hart id captured in _start; the legacy
    // BOOTSTRAP_CPU_ID constant was wrong for any nonzero boot hart.
    let boot_hart = boot_hart_id();
    let mut parked_count: usize = 0;
    for hart_id in 0..QEMU_VIRT_HSM_SECONDARY_HART_LIMIT {
        if hart_id == boot_hart {
            continue;
        }
        // AP-SCHED2 §2: only a hart the firmware reports present (HSM STOPPED) is given a slot,
        // a logical CPU id and a dispatch stack. Starting blind over every slot let an absent
        // hart claim a logical id: harmless with QEMU's contiguous hart ids (the absent ones come
        // last), but with a gap it would take an id ahead of a real hart and break the dense
        // numbering the DTB plan stages.
        const HSM_STATUS_STOPPED: usize = 1;
        match crate::arch::riscv64::sbi::hsm_hart_get_status(hart_id) {
            Ok(HSM_STATUS_STOPPED) => {}
            Ok(status) => {
                early_marker!(
                    "RISCV_SECONDARY_NOT_STARTABLE hart={} hsm_status={}",
                    hart_id,
                    status
                );
                continue;
            }
            // Absent (every slot beyond `-smp N` on QEMU): nothing claimed, nothing said.
            Err(_) => continue,
        }
        let slot = hart_id;
        let Some(handoff_ptr) = prepare_secondary_handoff(slot, hart_id) else {
            continue;
        };
        match crate::arch::riscv64::sbi::hsm_hart_start(hart_id, entry_addr, handoff_ptr) {
            Ok(()) => {
                let acked = wait_for_secondary_ack(slot);
                if acked {
                    parked_count = parked_count.saturating_add(1);
                    // Stage 199D link 2 step 4: the boot hart CONSUMES the ack. Because the
                    // secondary now acks only after publishing TRAP_READY_PARKED, this bit means
                    // "link 7 completed on that hart" — the precondition for registration.
                    let cpu =
                        RISCV64_SECONDARY_CPU_IDS[slot].load(core::sync::atomic::Ordering::Acquire);
                    if cpu != usize::MAX && cpu < 64 {
                        RISCV64_TRAP_READY_ACKED
                            .fetch_or(1u64 << cpu, core::sync::atomic::Ordering::AcqRel);
                    }
                }
                crate::yarm_log!(
                    "YARM_RISCV64_SMP_HART_START hart={} ret=0 ack={} state=parked_not_online entry=0x{:x} handoff=0x{:x} context={}",
                    hart_id,
                    acked as u8,
                    entry_addr,
                    handoff_ptr,
                    context
                );
            }
            // The hart was reported present and stopped, so a refusal here is a fact to name: it
            // keeps its claimed logical id, never becomes trap-ready and is never released.
            Err(e) => {
                early_marker!(
                    "RISCV_SECONDARY_START_FAILED hart={} reason={:?}",
                    hart_id,
                    e
                );
            }
        }
    }
    early_marker!("RISCV_SECONDARY_HARTS_PARKED count={}", parked_count);
}

/// Stage 199D link 2: register every TRAP-READY-acknowledged secondary as a scheduler-online,
/// **wake-only** CPU.
///
/// Wake-only means online but explicitly NON-DISPATCHABLE: `least_loaded_online_cpu` skips it, so
/// no ordinary runnable task is ever placed there, and `dispatching = online & !wake_only` keeps
/// user dispatch on the boot hart alone. The hart owns no timer, consumes no queue and admits no
/// interrupt — it remains in the `wfi` park established by link 7.
///
/// `RISCV_SCHEDULER_SMP_ONLINE` is published only after the scheduler state is READ BACK as
/// present=1, online=1 and wake_only=1 for that CPU; a partial registration is rolled back and
/// reported instead.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn riscv_bring_trap_ready_secondaries_online_wake_only(
    kernel: &mut crate::kernel::boot::KernelState,
) {
    let acked = riscv_trap_ready_acked_bitmap();
    if acked == 0 {
        return;
    }
    let present = kernel.present_cpu_bitmap();
    for cpu_id in 0..64u8 {
        let mask = 1u64 << cpu_id;
        if acked & mask == 0 || present & mask == 0 {
            continue;
        }
        if cpu_id == crate::arch::platform_constants::BOOTSTRAP_CPU_ID {
            continue;
        }
        let cpu = crate::kernel::scheduler::CpuId(cpu_id);
        // Wake-only FIRST: no window in which the CPU is online and placement-eligible.
        if kernel.mark_cpu_wake_only(cpu, true).is_err() {
            crate::yarm_log!(
                "RISCV_SCHEDULER_SMP_ONLINE_FAIL cpu={} reason=wake_only_mark_failed",
                cpu_id
            );
            continue;
        }
        if kernel.bring_up_cpu(cpu).is_err() {
            let _ = kernel.mark_cpu_wake_only(cpu, false);
            crate::yarm_log!(
                "RISCV_SCHEDULER_SMP_ONLINE_FAIL cpu={} reason=bring_up_failed",
                cpu_id
            );
            continue;
        }
        // The scheduler-owned idle current (tid 0) — the existing convention for an
        // online-but-non-dispatching CPU, shared with x86_64 and AArch64.
        if kernel.install_ap_idle_current(cpu).is_err() {
            crate::yarm_log!(
                "RISCV_SCHEDULER_SMP_ONLINE_FAIL cpu={} reason=idle_install_failed",
                cpu_id
            );
        }
        // Step 6: publish ONLY after reading the state back out of the scheduler.
        let present_rb = (kernel.present_cpu_bitmap() & mask) != 0;
        let online_rb = (kernel.online_cpu_bitmap() & mask) != 0;
        let wake_only_rb = (kernel.wake_only_cpu_bitmap() & mask) != 0;
        if present_rb && online_rb && wake_only_rb {
            crate::yarm_log!(
                "RISCV_SCHEDULER_SMP_ONLINE cpu={} present=1 online=1 wake_only=1 dispatchable=0 user_dispatch=0 timer=0 queue=0 irq=0",
                cpu_id
            );
        } else {
            let _ = kernel.mark_cpu_wake_only(cpu, false);
            crate::yarm_log!(
                "RISCV_SCHEDULER_SMP_ONLINE_FAIL cpu={} reason=readback_mismatch present={} online={} wake_only={}",
                cpu_id,
                present_rb as u8,
                online_rb as u8,
                wake_only_rb as u8
            );
        }
    }
}

/// Parks the secondary harts early, before kernel bootstrap. Called from the
/// boot-hart primary entry so non-boot harts are in a safe Rust-controlled
/// `wfi` loop before any BSS use, allocator init, cmdline capture, or kernel
/// bootstrap on the boot hart.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn park_secondary_harts_early() {
    park_qemu_virt_secondaries_once("early_primary");
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
pub fn release_secondary_cpus_after_bootstrap() {
    // Idempotent: a no-op if the secondaries were already parked early.
    park_qemu_virt_secondaries_once("post_bootstrap");
}

#[cfg(any(feature = "hosted-dev", not(target_arch = "riscv64")))]
pub fn release_secondary_cpus_after_bootstrap() {}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
pub fn enter_dispatched_user_task_if_available(
    mut boot: crate::runtime::BootExclusive,
    dispatched_tid: Option<u64>,
) -> &'static crate::runtime::SharedKernel {
    // BLR1: every read below is from the exclusive state; the token is published immediately
    // before the secondaries' release and the `sret`, and handed back published otherwise.
    let kernel = boot.state();
    if let Some(tid) = dispatched_tid {
        // U9-RECV-FINAL — the cross-arch live audit runs HERE, at first dispatch, while
        // `&KernelState` is already held. Read-only, one-shot, shared latch with the trap-path
        // driver. Its topology claim only becomes true once a user task is actually running, which
        // is why it is not at `bootstrap_first_user_task` with the graduated proof.
        kernel.run_cross_arch_live_audit_at_first_dispatch(tid);
    }

    let Some(tid) = dispatched_tid else {
        return boot.publish();
    };
    early_marker!("RISCV_FIRST_USER_PREP_BEGIN tid={}", tid);

    let Some(context) = kernel.thread_user_context(tid) else {
        early_marker!(
            "RISCV_USERSPACE_DEFERRED reason=no_user_context tid={}",
            tid
        );
        return boot.publish();
    };
    if context.instruction_ptr.0 == 0 || context.stack_ptr.0 == 0 {
        early_marker!(
            "RISCV_USERSPACE_DEFERRED reason=empty_user_context tid={} pc=0x{:x} sp=0x{:x}",
            tid,
            context.instruction_ptr.0,
            context.stack_ptr.0
        );
        return boot.publish();
    }
    let Some(asid) = kernel.task_asid(tid) else {
        early_marker!("RISCV_USERSPACE_DEFERRED reason=no_asid tid={}", tid);
        return boot.publish();
    };

    // Phase 1: Sv39 plan — install the kernel-shared gigapage into the user
    // root so the kernel/trap path survives the satp switch.
    early_marker!("RISCV_SV39_PLAN_BEGIN");
    let (kstart, kend) = match crate::arch::riscv64::page_table::map_kernel_shared_into_asid(asid) {
        Ok(range) => range,
        Err(err) => {
            early_marker!(
                "RISCV_USERSPACE_DEFERRED reason=gigapage_install_failed err={:?}",
                err
            );
            return boot.publish();
        }
    };
    early_marker!(
        "RISCV_SV39_MAP_KERNEL start=0x{:x} end=0x{:x}",
        kstart,
        kend
    );
    let trap_vector = unsafe { core::ptr::addr_of!(yarm_riscv64_trap_vector) as u64 };
    early_marker!(
        "RISCV_SV39_MAP_TRAP_VECTOR va=0x{:x} pa=0x{:x}",
        trap_vector,
        trap_vector
    );
    let kernel_sp = riscv_trap_stack_top();
    early_marker!(
        "RISCV_SV39_MAP_KERNEL_STACK va=0x{:x} pa=0x{:x}",
        kernel_sp,
        kernel_sp
    );
    // The RISC-V console is SBI (ecall to M-mode), so no UART MMIO mapping is
    // required while a user address space is active.
    early_marker!("RISCV_SV39_MAP_UART va=0x0 pa=0x0 note=sbi_console_no_mmio_needed");
    early_marker!("RISCV_SV39_USER_ROOT_READY tid={}", tid);
    early_marker!("RISCV_SV39_PLAN_DONE");

    let Some(satp) = crate::arch::riscv64::page_table::cr3_for_asid(asid) else {
        early_marker!("RISCV_USERSPACE_DEFERRED reason=no_satp tid={}", tid);
        return boot.publish();
    };

    // Phase 1 proof: switch to the user satp, run kernel code, switch back.
    early_marker!("RISCV_SATP_INSTALL_BEGIN root=0x{:x}", satp);
    riscv64_probe_satp_alive(satp);
    early_marker!("RISCV_SATP_INSTALL_DONE value=0x{:x}", satp);

    // Phase 2: the real S-mode trap vector (installed by the enter-user asm via
    // `csrw stvec` just before sret).
    early_marker!("RISCV_TRAP_VECTOR_INSTALL_BEGIN");
    early_marker!("RISCV_TRAP_VECTOR_INSTALL_DONE base=0x{:x}", trap_vector);

    // Phase 3: build the user context and sret into U-mode.
    early_marker!(
        "RISCV_FIRST_USER_ELF_OK tid={} entry=0x{:x}",
        tid,
        context.instruction_ptr.0
    );
    early_marker!(
        "RISCV_FIRST_USER_STACK_OK tid={} sp=0x{:x}",
        tid,
        context.stack_ptr.0
    );
    let tls = kernel.thread_tls_base(tid).unwrap_or(0) as u64;
    let ctx = RiscvEnterUserCtx {
        satp,
        sepc: context.instruction_ptr.0,
        user_sp: context.stack_ptr.0,
        kernel_sp,
        a0: context.arg0 as u64,
        a1: context.arg1 as u64,
        a2: context.arg2 as u64,
        a3: context.arg3 as u64,
        a4: context.arg4 as u64,
        a5: context.arg5 as u64,
        tp: tls,
    };
    early_marker!(
        "RISCV_FIRST_USER_CONTEXT_OK tid={} pc=0x{:x} sp=0x{:x}",
        tid,
        ctx.sepc,
        ctx.user_sp
    );
    early_marker!("RISCV_ENTER_USER_ATTEMPT tid={}", tid);
    // BLR1 — END OF THE BOOT EXCLUSIVE PHASE. `kernel` is not used past this line (`publish`
    // consumes the token it was borrowed from). QEMU-SMP3: nothing between here and the `sret`
    // touches shared kernel state. Under `yarm.ap_user_dispatch=1` (and only then) this hart
    // becomes an IPI target and releases every trap-ready secondary; otherwise a no-op.
    let _shared = boot.publish();
    crate::arch::riscv64::ipi::release_secondaries_at_boot_borrow_end(
        riscv_trap_ready_acked_bitmap(),
    );
    early_marker!("RISCV_ENTER_USER_SRET tid={}", tid);
    // VM-INVALIDATION1: the first user entry loads `asid`'s root inside the diverging stub, so it
    // is recorded just before. The root it replaces is the boot root, which no teardown frees.
    crate::arch::hal::note_address_space_activated(
        crate::kernel::scheduler::CpuId(crate::arch::platform_constants::BOOTSTRAP_CPU_ID),
        asid,
    );
    unsafe { yarm_riscv64_enter_user(&ctx as *const RiscvEnterUserCtx) }
}

#[cfg(any(feature = "hosted-dev", not(target_arch = "riscv64")))]
pub fn enter_dispatched_user_task_if_available(
    boot: crate::runtime::BootExclusive,
    _dispatched_tid: Option<u64>,
) -> &'static crate::runtime::SharedKernel {
    boot.publish()
}

pub fn run_with_prepared_kernel(run: fn(crate::runtime::BootExclusive)) {
    // Stage 196A: own KernelState through a boot-constructed `SharedKernel`
    // (the same Stage-2N shared trap path x86_64/AArch64 use), so the S-mode
    // trap bridge can route through the RISC-V shared wrapper's bounded
    // `with_cpu` broad-lock phase + post-lock drain instead of a persistent
    // raw `&'static mut KernelState`. `init_shared_static` writes the
    // canonical `SharedKernel` into BOOTSTRAP_SHARED_KERNEL (.bss, inside the
    // kernel-shared Sv39 gigapage), like `init_static` did for
    // BOOTSTRAP_KERNEL_STATE — the heap-boxing OOM path (§5) is still avoided.
    let mut boot = crate::kernel::boot::Bootstrap::init_shared_static().expect("kernel init");
    // BLR1: `boot` is the exclusive owner of the kernel state until the first `sret` publishes
    // it. Install the SharedKernel pointer for the S-mode trap bridge before any user task runs
    // (BOOTSTRAP_SHARED_KERNEL lives in .bss, so the pointer remains valid for the life of the
    // kernel); the bridge refuses to use it before publication, `sstatus.SIE` stays clear on this
    // hart until the `sret`, and every secondary waits in its park for the publication-ordered
    // release (`release_secondaries_at_boot_borrow_end`).
    install_riscv_trap_shared_kernel(boot.shared_for_trap_installation());
    let kernel = boot.state();
    crate::yarm_log!("YARM_LOCK_SPLIT_STAGE196A_INSTALLED arch=riscv64 shared=1 raw=0");
    // Stage 200C2C2C-R2C: one-shot boot-instance identifier (see `emit_boot_instance_nonce`).
    crate::kernel::boot::emit_boot_instance_nonce("riscv64");
    // ── Stage 199D link 2: bring trap-ready secondaries scheduler-online, WAKE-ONLY ──────
    //
    // Steps 5 and 6 of the required ordering. Steps 1–4 already happened: HSM start succeeded,
    // the secondary published its link-7 state and TRAP_READY_PARKED, acked only then, and the
    // boot hart consumed that ack (`riscv_trap_ready_acked_bitmap`).
    //
    // This uses the GENERIC registration mechanism — the same `mark_cpu_wake_only` +
    // `bring_up_cpu` + `install_ap_idle_current` sequence x86_64 (Stage 183.5) and AArch64
    // (Stage 195D) use. No RISC-V-private scheduler and no second online bitmap.
    //
    // WAKE-ONLY IS MARKED FIRST, before onlining, so there is no window in which the CPU is
    // online and placement-eligible: `least_loaded_online_cpu` skips wake-only CPUs outright, and
    // `dispatching = online & !wake_only` keeps user dispatch BSP-only. The secondary itself never
    // calls the scheduler — it stays in its `wfi` park with SIE/SSIE/STIE/SEIE all off.
    riscv_bring_trap_ready_secondaries_online_wake_only(kernel);

    crate::yarm_log!(
        "YARM_BOOT_OK present_cpus={} present_bitmap=0x{:x} online_cpus={}",
        kernel.present_cpu_count(),
        kernel.present_cpu_bitmap(),
        kernel.online_cpu_count()
    );
    crate::yarm_log!("RISCV_KERNEL_BOOT_OK");
    // ── Canonical 199E: arm the periodic supervisor timer BEFORE any user task can run ──
    //
    // This is the earliest point at which every precondition holds: the boot hart is identified,
    // the real trap vector and trap stack are installed and BOTH trap paths exist (the U-origin
    // bridge with its asynchronous-context save/restore, and the audited S-origin idle fast
    // path), `SharedKernel` is installed above so the bridge can reach the kernel, SBI TIME is
    // probed inside the call, and the secondaries brought online just above are wake-only with
    // every interrupt-enable bit clear — so no other hart can claim ownership.
    //
    // Arming here rather than at the terminal-idle boundary is what breaks the old circularity:
    // a CPU-bound first user task never reaches idle, so an idle-armed timer could never preempt
    // it. `sstatus.SIE` stays CLEAR — U-mode delivery rides on privilege rules — so nothing
    // between here and the first `sret` becomes interruptible, and an interrupt that goes pending
    // in the meantime is taken at that `sret` with a fresh re-arm rather than a catch-up storm.
    let timer_deferral = crate::arch::riscv64::timer::arm_timer_at_boot_safe_point();
    crate::yarm_log!(
        "RISCV_TIMER_BOOT_ARM result={} reason={}",
        if timer_deferral.is_none() {
            "ok"
        } else {
            "deferred"
        },
        timer_deferral.unwrap_or("none")
    );
    run(boot);
}

/// Tracks whether the RISC-V boot command line has already been captured.
///
/// The boot command line is owned by the firmware-provided DTB and must be
/// captured exactly once, from the boot hart, using the OpenSBI `a1` pointer.
/// If this function is ever re-entered (e.g. a pre-kernel fault restarts the
/// payload entry before the early trap vector is in force), a later
/// missing-DTB capture must NOT clobber the already-valid command line.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static RISCV64_CMDLINE_CAPTURED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
pub fn prepare_arch_boot(start_info_ptr: usize) {
    // Monotonic, capture-once guard: the first call wins and records the
    // command line; any subsequent call is a no-op that preserves it. This is
    // the single source of truth for "the cmdline is captured", so a re-entry
    // with a missing/garbage DTB pointer can never replace a valid cmdline
    // with an empty one (requirement: no missing-DTB overwrite loop).
    if RISCV64_CMDLINE_CAPTURED.swap(true, core::sync::atomic::Ordering::AcqRel) {
        early_marker!("RISCV_CMDLINE_PRESERVED reason=missing_dtb_after_valid");
        return;
    }

    let Some(dtb) = dtb_slice_from_start_info(start_info_ptr) else {
        // DTB parse failed on the one-and-only capture. Record an empty
        // command line once and report the precise reason; the boot hart can
        // still proceed (the QEMU `-append` may be absent).
        early_marker!(
            "RISCV_DTB_PARSE_FAILED reason=bad_magic_or_size ptr=0x{:x}",
            start_info_ptr
        );
        let captured = crate::kernel::boot_command_line::set_raw_cmdline_from_bytes_monotonic(&[]);
        crate::yarm_log!(
            "YARM_BOOT_CMDLINE_CAPTURE arch=riscv64 len={} truncated={} source=missing_dtb",
            captured.raw_cmdline().len(),
            captured.cmdline_was_truncated() as u8
        );
        early_marker!(
            "RISCV_CMDLINE_CAPTURE_ONCE len={}",
            captured.raw_cmdline().len()
        );
        return;
    };
    // Discover and stage the present-hart bitmap so YARM_BOOT_OK reports the
    // real OpenSBI topology, not the conservative single-hart fallback.
    stage_riscv64_present_cpu_bitmap(dtb);
    let captured = crate::kernel::boot_command_line::set_raw_cmdline_from_bytes_monotonic(
        crate::arch::fdt::chosen_bootargs(dtb).unwrap_or(&[]),
    );
    crate::yarm_log!(
        "YARM_BOOT_CMDLINE_CAPTURE arch=riscv64 len={} truncated={}",
        captured.raw_cmdline().len(),
        captured.cmdline_was_truncated() as u8
    );
    early_marker!(
        "RISCV_CMDLINE_CAPTURE_ONCE len={}",
        captured.raw_cmdline().len()
    );

    // Save the DTB slice for late consumers (PLIC discovery, future
    // interrupt-source enumeration). The slice is `'static` because it
    // points at firmware-owned memory that the bootloader does not
    // recycle for the lifetime of the kernel.
    save_dtb_for_late_consumers(dtb);

    // Stage the real RAM window and reserve firmware/DTB/initrd so the frame
    // allocator never hands out MMIO or firmware memory. Without this the
    // common fallback memory map (NEXT_ANON_PHYS_BASE = 0x1000_0000, the QEMU
    // virt UART region, which is BELOW RAM at 0x8000_0000) seeded the
    // allocators with MMIO addresses, producing a store access fault when the
    // first frame was written.
    stage_riscv64_boot_memory(dtb, start_info_ptr);
}

/// Discovers present harts from the FDT `/cpus` node, stages the bitmap
/// for the scheduler, and emits the topology breadcrumbs the smoke gate
/// pins. Online CPUs remain 1 (BSP-only) until RISC-V SMP scheduling
/// lands; the breadcrumb explicitly records that.
///
/// The binary FDT walker (`arch::fdt::cpus_hart_id_bitmap`) is consulted
/// directly here -- not through the generic `topology::discover_present_cpu_bitmap`
/// fallback chain -- so a malformed or empty `/cpus` node is reported with
/// an explicit `RISCV_DTB_CPU_SCAN_FAILED` breadcrumb instead of silently
/// returning the single-hart default. The smoke gate rejects that silent
/// fallback under `-smp >1`.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn stage_riscv64_present_cpu_bitmap(dtb: &'static [u8]) {
    early_marker!("RISCV_DTB_CPU_SCAN_BEGIN dtb=0x{:x}", dtb.as_ptr() as usize);
    let bitmap = match crate::arch::fdt::cpus_hart_id_bitmap(dtb) {
        Some(bitmap) if bitmap != 0 => {
            emit_dtb_cpu_node_markers(bitmap);
            early_marker!(
                "RISCV_DTB_CPU_SCAN_DONE bitmap=0x{:x} count={}",
                bitmap,
                bitmap.count_ones()
            );
            bitmap
        }
        Some(_) => {
            early_marker!("RISCV_DTB_CPU_SCAN_FAILED reason=no_cpus_node_found");
            crate::arch::riscv64::topology::default_present_cpu_bitmap()
        }
        None => {
            early_marker!("RISCV_DTB_CPU_SCAN_FAILED reason=malformed_fdt");
            crate::arch::riscv64::topology::default_present_cpu_bitmap()
        }
    };
    let boot_hart = boot_hart_id();
    // AP-SCHED2 §2: the scheduler's present set is LOGICAL CPUs — the numbering the claims above
    // produced — never the hart-id bitmap, which differs whenever hart ids are non-contiguous.
    // Harts a real limit excludes are named here, once.
    {
        use crate::arch::riscv_hart_admission as policy;
        let max = crate::kernel::scheduler::MAX_CPUS;
        let logical = policy::logical_present_bitmap(bitmap, boot_hart, max);
        let excluded = policy::excluded_harts(bitmap, boot_hart, max);
        let plan = policy::plan(bitmap, boot_hart, max);
        for (hart, outcome) in plan.iter().enumerate() {
            if let Err(Some(why)) = outcome {
                early_marker!(
                    "RISCV_HART_EXCLUDED hart={} reason={} dispatch=0",
                    hart,
                    why.marker()
                );
            }
        }
        // The claims the early start made (from the firmware's view) must be this plan (from the
        // DTB's view); a hart where they differ is named.
        for (hart, planned) in plan
            .iter()
            .enumerate()
            .take(QEMU_VIRT_HSM_SECONDARY_HART_LIMIT)
        {
            if hart == boot_hart {
                continue;
            }
            let claimed =
                RISCV64_SECONDARY_CPU_IDS[hart].load(core::sync::atomic::Ordering::Acquire);
            let agrees = match planned {
                Ok(cpu) => claimed == *cpu,
                Err(_) => claimed == usize::MAX,
            };
            if !agrees {
                early_marker!(
                    "RISCV_LOGICAL_CPU_MISMATCH hart={} planned={:?} claimed={}",
                    hart,
                    planned,
                    claimed as isize
                );
            }
        }
        early_marker!(
            "RISCV_LOGICAL_CPUS present=0x{:x} count={} excluded_harts=0x{:x} hart_bitmap=0x{:x} boot_hart={}",
            logical,
            logical.count_ones(),
            excluded,
            bitmap,
            boot_hart
        );
        let _ = crate::arch::boot_entry::stage_present_cpu_bitmap_for_bootstrap(logical);
    }
    emit_present_hart_markers(bitmap);
    early_marker!(
        "RISCV_HART_TOPOLOGY present_cpus={} present_bitmap=0x{:x} boot_hart={}",
        bitmap.count_ones(),
        bitmap,
        boot_hart
    );
    crate::yarm_log!(
        "RISCV_SCHEDULER_BSP_ONLY online_cpus=1 reason=riscv_smp_scheduler_not_enabled"
    );
    // Live multi-hart IRQ delivery is not validated in this build. The
    // smoke gate accepts live timer + PLIC under -smp 1; for present_cpus
    // > 1 we explicitly record the deferral so a regression cannot
    // silently widen the IRQ scope.
    if bitmap.count_ones() > 1 {
        crate::yarm_log!(
            "RISCV_IRQ_SMP_TOPOLOGY_DEFERRED reason=present_topology_not_live_validated"
        );
    }
}

/// Emits one `RISCV_DTB_CPU_NODE hart=N` marker per hart bit set, in the
/// scan-result bitmap returned by the binary FDT walker.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn emit_dtb_cpu_node_markers(bitmap: u64) {
    let mut hart_id = 0u32;
    let mut remaining = bitmap;
    while remaining != 0 {
        if remaining & 1 != 0 {
            early_marker!("RISCV_DTB_CPU_NODE hart={}", hart_id);
        }
        remaining >>= 1;
        hart_id += 1;
    }
}

/// Emits one `RISCV_HART_PRESENT hart=N` marker per hart bit set in the
/// staged present-CPU bitmap.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn emit_present_hart_markers(bitmap: u64) {
    let mut hart_id = 0u32;
    let mut remaining = bitmap;
    while remaining != 0 {
        if remaining & 1 != 0 {
            early_marker!("RISCV_HART_PRESENT hart={}", hart_id);
        }
        remaining >>= 1;
        hart_id += 1;
    }
}

/// Stages the real RAM window from the DTB and reserves the firmware, DTB, and
/// initramfs regions for the frame allocator. RISC-V-specific; mirrors what the
/// PVH (x86_64) and DTB (AArch64) paths already do for their allocators.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn stage_riscv64_boot_memory(dtb: &'static [u8], dtb_ptr: usize) {
    let page = crate::kernel::vm::PAGE_SIZE as u64;

    let Some((ram_base, ram_size)) = crate::arch::fdt::memory_reg(dtb) else {
        // Fail closed: without a trustworthy RAM window we must not guess, or
        // the allocator could stomp MMIO/firmware. The kernel image range is
        // still reserved by default_reserved_ranges; bootstrap will then fail
        // deterministically rather than corrupt memory.
        early_marker!("RISCV_MEM_PARSE_FAILED reason=no_memory_reg");
        return;
    };
    let ram_end = ram_base.saturating_add(ram_size);
    early_marker!(
        "RISCV_MEM_RAM base=0x{:x} size=0x{:x} end=0x{:x}",
        ram_base,
        ram_size,
        ram_end
    );
    let _ = crate::arch::boot_entry::stage_detected_ram_for_bootstrap(&[
        crate::kernel::frame_allocator::MemoryRegion {
            start: ram_base,
            len: ram_size,
            usable: true,
        },
    ]);

    let mut reserved: [(u64, u64); MAX_BOOT_EXTRA_RESERVED_RISCV] =
        [(0, 0); MAX_BOOT_EXTRA_RESERVED_RISCV];
    let mut reserved_len = 0usize;

    // Firmware (OpenSBI) occupies RAM from ram_base up to the kernel image.
    let kernel_start = (core::ptr::addr_of!(__kernel_start) as u64) & !(page - 1);
    if kernel_start > ram_base {
        reserved[reserved_len] = (ram_base, kernel_start);
        reserved_len += 1;
        early_marker!(
            "RISCV_MEM_RESERVE_FIRMWARE start=0x{:x} end=0x{:x}",
            ram_base,
            kernel_start
        );
    }

    // The DTB blob itself (we are still reading it; reserve so it survives).
    let dtb_start = (dtb_ptr as u64) & !(page - 1);
    let dtb_end = ((dtb_ptr as u64).saturating_add(dtb.len() as u64) + (page - 1)) & !(page - 1);
    if dtb_end > dtb_start && reserved_len < reserved.len() {
        reserved[reserved_len] = (dtb_start, dtb_end);
        reserved_len += 1;
        early_marker!(
            "RISCV_MEM_RESERVE_DTB start=0x{:x} end=0x{:x}",
            dtb_start,
            dtb_end
        );
    }

    // The initramfs, located via /chosen. Register it for later ELF loading and
    // reserve its frames.
    if let Some((initrd_start, initrd_end)) = crate::arch::fdt::chosen_initrd(dtb) {
        let initrd_len = initrd_end.saturating_sub(initrd_start) as usize;
        if initrd_len > 0 {
            // SAFETY: the DTB-provided initrd window is immutable boot memory
            // inside the RAM region staged above.
            let bytes =
                unsafe { core::slice::from_raw_parts(initrd_start as *const u8, initrd_len) };
            crate::kernel::boot::Bootstrap::install_boot_initrd_bytes(bytes);
        }
        // AP-SCHED2 §2 — a real resource limit, enforced rather than assumed. QEMU's loader places
        // the initrd at a fixed distance above the kernel's load address, and the image's static
        // footprint (its `.bss`, which carries one 2 MiB dispatch trap stack per possible
        // secondary) must end below it. Report the headroom every boot; refuse to continue on an
        // overlap, which would mean the `.bss` clear already wrote over the initramfs.
        let kernel_end = core::ptr::addr_of!(__kernel_end) as u64;
        early_marker!(
            "RISCV_KERNEL_IMAGE_HEADROOM kernel_end=0x{:x} initrd_start=0x{:x} headroom=0x{:x}",
            kernel_end,
            initrd_start,
            initrd_start.saturating_sub(kernel_end)
        );
        if kernel_end > initrd_start {
            early_marker!(
                "RISCV_KERNEL_IMAGE_OVERLAPS_INITRD kernel_end=0x{:x} initrd_start=0x{:x} result=fatal",
                kernel_end,
                initrd_start
            );
            riscv_trap_halt("kernel_image_overlaps_initrd");
        }
        let initrd_pa_start = initrd_start & !(page - 1);
        let initrd_pa_end = (initrd_end + (page - 1)) & !(page - 1);
        if initrd_pa_end > initrd_pa_start && reserved_len < reserved.len() {
            reserved[reserved_len] = (initrd_pa_start, initrd_pa_end);
            reserved_len += 1;
        }
        early_marker!(
            "RISCV_MEM_RESERVE_INITRD start=0x{:x} end=0x{:x} len=0x{:x}",
            initrd_start,
            initrd_end,
            initrd_len
        );
    } else {
        early_marker!("RISCV_INITRD_ABSENT reason=no_chosen_initrd");
    }

    crate::kernel::boot::Bootstrap::install_boot_extra_reserved_ranges(&reserved[..reserved_len]);
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
const MAX_BOOT_EXTRA_RESERVED_RISCV: usize = 4;

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn dtb_slice_from_start_info(start_info_ptr: usize) -> Option<&'static [u8]> {
    if start_info_ptr == 0 {
        return None;
    }
    let magic_be = unsafe { core::ptr::read_unaligned(start_info_ptr as *const u32) };
    if u32::from_be(magic_be) != 0xd00dfeed {
        return None;
    }
    let total_size_be = unsafe { core::ptr::read_unaligned((start_info_ptr + 4) as *const u32) };
    let total_size = u32::from_be(total_size_be) as usize;
    if !(40..=2 * 1024 * 1024).contains(&total_size) {
        return None;
    }
    Some(unsafe { core::slice::from_raw_parts(start_info_ptr as *const u8, total_size) })
}

#[cfg(any(feature = "hosted-dev", not(target_arch = "riscv64")))]
pub fn prepare_arch_boot(_start_info_ptr: usize) {}

pub fn emit_panic(_info: &core::panic::PanicInfo<'_>) {}
