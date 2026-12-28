// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

#[cfg(not(feature = "hosted-dev"))]
use core::arch::global_asm;

#[cfg(not(feature = "hosted-dev"))]
global_asm!(
    r#"
    .section .note.Xen,"a",@note
    .align 4
    .long 4
    .long 4
    .long 18
    .asciz "Xen"
    .align 4
    .long pvh_start32

    // ===========================================================
    // Low-VA boot data: page tables, GDT64 + descriptor, and a
    // tiny dedicated 4 KiB stack used while running in 32-bit
    // protected mode.  All these symbols are referenced by 32-bit
    // immediate operands in pvh_start32 below, so they MUST stay
    // in the low-VA prefix declared by the linker script.
    // ===========================================================

    .section .data.boot,"aw",@progbits
    .align 4096
boot_pml4:
    // PML4[0]   -> boot_pdpt_low   : low identity for first 4 GiB.
    .quad boot_pdpt_low + 0x3
    // PML4[1..510] -> null.
    .zero 4080
    // PML4[511] -> boot_pdpt_direct : higher-half kernel window.
    .quad boot_pdpt_direct + 0x3

    .align 4096
boot_pdpt_low:
    .quad boot_pd + 0x3
    .zero 16
    .quad boot_pd_hi + 0x3
    .zero 4064

    .align 4096
boot_pdpt_direct:
    // Higher-half mapping rooted at PML4[511] = 0xFFFF_FF80_0000_0000:
    //   PDPT[0..509] -> 1 GiB direct identity huge pages
    //                   (PA 0..510 GiB at VA 0xFFFF_FF80_0000_0000+).
    //                   Used as the bootstrap PA->VA direct map.
    //   PDPT[510] -> boot_pd      : low identity 0..64 MiB at
    //                                VA 0xFFFF_FFFF_8000_0000+.
    //                                THIS WINDOW HOSTS THE KERNEL IMAGE.
    //   PDPT[511] -> boot_pd_hi   : 3..4 GiB at
    //                                VA 0xFFFF_FFFF_C000_0000+ (PCD set,
    //                                covers LAPIC/IOAPIC MMIO).
    .set direct_map_page_flags, 0x83
    .set direct_map_index, 0
    .rept 510
    .quad (direct_map_index * 0x40000000) | direct_map_page_flags
    .set direct_map_index, direct_map_index + 1
    .endr
    .quad boot_pd + 0x3
    .quad boot_pd_hi + 0x3

    .align 4096
boot_pd:
    // Bootstrap identity map for first 64 MiB.
    // - first 2 MiB via 4 KiB PTEs (boot_pt0)
    // - 2..64 MiB via 2 MiB executable pages
    .set page_flags_pt, 0x03
    .set page_flags_exec, 0x83
    .quad boot_pt0 + page_flags_pt
    .set page_index, 1
    .rept 31
    .quad (page_index * 0x200000) | page_flags_exec
    .set page_index, page_index + 1
    .endr
    .zero 3840

    .align 4096
boot_pt0:
    .set pte_flags_exec, 0x003
    .set pte_index, 0
    .rept 512
    .quad (pte_index * 0x1000) | pte_flags_exec
    .set pte_index, pte_index + 1
    .endr

    .align 4096
boot_pd_hi:
    // Bootstrap identity map for the 3..4 GiB window with PCD (uncached)
    // so LAPIC/IOAPIC MMIO at 0xFE??_???? is reachable as
    // 0xFFFF_FFFF_FE??_???? without needing a separate fixmap.
    .set hi_page_flags_exec, 0x93
    .set hi_page_index, 0
    .rept 512
    .quad (0xC0000000 + (hi_page_index * 0x200000)) | hi_page_flags_exec
    .set hi_page_index, hi_page_index + 1
    .endr

    .align 8
gdt64:
    .quad 0x0000000000000000
    .quad 0x00af9a000000ffff
    .quad 0x00af92000000ffff
gdt64_end:

gdt64_ptr:
    .word gdt64_end - gdt64 - 1
    .long gdt64
    .long 0

    // 4 KiB stack used only while running in 32-bit protected mode
    // (until the long-mode handoff sets RSP to the high alias of
    // boot_stack).  Keeping this in .data.boot means its symbol value
    // fits in a 32-bit immediate, which is required for `mov esp, ...`.
    .align 16
pmode_boot_stack:
    .skip 0x1000
pmode_boot_stack_end:

    // ===========================================================
    // Low-VA boot stack.  Lives in .bss.bootstack which the linker
    // script keeps in the low-VA prefix.  Referenced from the
    // long-mode entry by `movabs rsp, offset boot_stack_end` and
    // OR'd with KERNEL_VIRT_BASE to obtain the high alias.
    // ===========================================================

    .section .bss.bootstack,"aw",@nobits
    .align 16
    .global boot_stack
    .global boot_stack_end
boot_stack:
    .skip 0x01000000
boot_stack_end:

    // ===========================================================
    // pvh_start32 — runs in 32-bit protected mode at LOW VA.
    // ===========================================================

    .section .text.boot32,"ax",@progbits
    .code32
.Lyarm_nofp_boot32_begin:
    .global pvh_start32
    .type pvh_start32,@function
pvh_start32:
    cli
    // Remap legacy 8259 PIC vectors away from CPU exception slots.
    // Master: 0x20..0x27, Slave: 0x28..0x2F.
    mov al, 0x11
    out 0x20, al
    out 0xA0, al
    mov al, 0x20
    out 0x21, al
    mov al, 0x28
    out 0xA1, al
    mov al, 0x04
    out 0x21, al
    mov al, 0x02
    out 0xA1, al
    mov al, 0x01
    out 0x21, al
    out 0xA1, al
    // Mask all PIC IRQ inputs; LAPIC/IOAPIC takeover happens later.
    mov al, 0xFF
    out 0x21, al
    out 0xA1, al
    // Preserve PVH start_info ptr.
    mov esi, ebx

    // BSS zeroing is deferred to long_mode_entry where 64-bit
    // immediates are available; __bss_start / __bss_end live in
    // the high-VA suffix and won't fit in a 32-bit immediate here.

    mov esp, offset pmode_boot_stack_end

    // FIXUP: rebuild boot_pml4 / boot_pdpt_* pointer entries from
    // their actual runtime addresses (the assembler-time .quad
    // forms above use symbol values that are correct for the LMA
    // we are loaded at, but writing them again with `or 0x3` makes
    // the present + RW + user flags explicit and keeps the entries
    // robust against minor relocations of .data.boot).
    mov eax, offset boot_pdpt_low
    or eax, 0x3
    mov dword ptr [boot_pml4 + 0], eax
    mov dword ptr [boot_pml4 + 4], 0

    mov eax, offset boot_pdpt_direct
    or eax, 0x3
    mov dword ptr [boot_pml4 + 4088], eax
    mov dword ptr [boot_pml4 + 4092], 0

    mov eax, offset boot_pd
    or eax, 0x3
    mov dword ptr [boot_pdpt_low + 0], eax
    mov dword ptr [boot_pdpt_low + 4], 0
    mov dword ptr [boot_pdpt_direct + 4080], eax
    mov dword ptr [boot_pdpt_direct + 4084], 0

    mov eax, offset boot_pd_hi
    or eax, 0x3
    mov dword ptr [boot_pdpt_low + 24], eax
    mov dword ptr [boot_pdpt_low + 28], 0
    mov dword ptr [boot_pdpt_direct + 4088], eax
    mov dword ptr [boot_pdpt_direct + 4092], 0

    mov eax, offset boot_pt0
    or eax, 0x3
    mov dword ptr [boot_pd + 0], eax
    mov dword ptr [boot_pd + 4], 0

    mov bl, 'A'
    call uart_putc32
    mov eax, offset boot_pml4
    mov cr3, eax
    mov bl, 'B'
    call uart_putc32

    mov eax, cr4
    // CR4.PAE (bit 5), CR4.OSFXSR (bit 9), CR4.OSXMMEXCPT (bit 10)
    or eax, 0x620
    // Conditionally enable CR4.SMEP and CR4.SMAP when CPUID advertises them.
    push eax
    mov eax, 7
    xor ecx, ecx
    cpuid
    pop eax
    test ebx, 0x80
    jz 3f
    or eax, 0x100000
3:
    test ebx, 0x100000
    jz 4f
    or eax, 0x200000
4:
75:
    mov cr4, eax
76:
    // KERNEL-NOFP1: audited exception/region record (scripts/check-kernel-nofp.py).
    .pushsection .yarm_nofp_map, "", @progbits
    .balign 8
    .quad 0x3150464F4E4D5259
    .quad 75b
    .quad 76b
    .asciz "X86_CR4_WRITE"
    .balign 8
    .popsection

    mov ecx, 0xC0000080
    rdmsr
    // EFER.SCE (bit 8) — enable SYSCALL/SYSRET.
    or eax, 0x100
    // Conditionally enable EFER.NXE (bit 11).
    mov edi, eax
    mov eax, 0x80000000
    cpuid
    cmp eax, 0x80000001
    jb 5f
    mov eax, 0x80000001
    cpuid
    test edx, 0x100000
    jz 5f
    or edi, 0x800
5:
    mov ecx, 0xC0000080
    mov eax, edi
    wrmsr

    mov bl, 'C'
    call uart_putc32

    lgdt [gdt64_ptr]
    mov eax, cr0
    // Clear CR0.EM, set CR0.PE | CR0.MP | CR0.PG.
    and eax, 0xFFFFFFFB
    or eax, 0x80000003
75:
    mov cr0, eax
76:
    // KERNEL-NOFP1: audited exception/region record (scripts/check-kernel-nofp.py).
    .pushsection .yarm_nofp_map, "", @progbits
    .balign 8
    .quad 0x3150464F4E4D5259
    .quad 75b
    .quad 76b
    .asciz "X86_CR0_WRITE"
    .balign 8
    .popsection

    // Far-return into the LOW-VA 64-bit thunk.  long_mode_low_thunk's
    // symbol value fits in a 32-bit immediate because it lives in
    // the .text.boot64_thunk low-VA section.
    push 0x08
    mov eax, offset long_mode_low_thunk
    push eax
    retf

uart_wait32:
    mov dx, 0x3FD
2:
    in al, dx
    test al, 0x20
    jz 2b
    ret

uart_putc32:
    push eax
    push edx
    call uart_wait32
    mov dx, 0x3F8
    mov al, bl
    out dx, al
    pop edx
    pop eax
    ret
.Lyarm_nofp_boot32_end:
    // The whole of .text.boot32 is 32-bit code: the check decodes it as such.
    // KERNEL-NOFP1: audited exception/region record (scripts/check-kernel-nofp.py).
    .pushsection .yarm_nofp_map, "", @progbits
    .balign 8
    .quad 0x3150464F4E4D5259
    .quad .Lyarm_nofp_boot32_begin
    .quad .Lyarm_nofp_boot32_end
    .asciz "CODE32 boot32"
    .balign 8
    .popsection

    // ===========================================================
    // .text.boot64_thunk — 64-bit code at LOW VA.
    //
    // pvh_start32 far-returns here in long mode.  The thunk uses
    // a 64-bit movabs to load the high-VA absolute address of
    // long_mode_entry and jumps to it.  After this jump every
    // RIP-relative call resolves through PML4[511]/PDPT[510] (the
    // high alias of the kernel image), so subsequent CR3 switches
    // that drop PML4[0] do not strand the kernel.
    // ===========================================================

    .section .text.boot64_thunk,"ax",@progbits
    .code64
    .global long_mode_low_thunk
    .type long_mode_low_thunk,@function
long_mode_low_thunk:
    cli
    // Diagnostic 'D': blast a single byte to the UART without waiting
    // for the line-status register.  At QEMU speeds the previous 'C'
    // byte has already drained, so this almost always lands.
    mov dx, 0x3F8
    mov al, 'D'
    out dx, al

    movabs rax, offset long_mode_entry
    jmp rax

    // ===========================================================
    // .text.boot — 64-bit code at HIGH VA.  Reached only via the
    // thunk above.  All RIP-relative references from here resolve
    // to high-VA symbols.
    // ===========================================================

    .section .text.boot,"ax",@progbits
    .code64

    .weak _start
    .type _start,@function
_start:
    .global long_mode_entry
    .type long_mode_entry,@function
long_mode_entry:
    cli

    // Establish a high-VA stack.  boot_stack_end lives at LOW VA in
    // .bss.bootstack; OR with KERNEL_VIRT_BASE = 0xFFFF_FFFF_8000_0000
    // to obtain the high alias mapped via PML4[511]/PDPT[510]/boot_pd.
    movabs rsp, offset boot_stack_end
    movabs rax, 0xFFFFFFFF80000000
    or rsp, rax

    // Zero kernel BSS now that we have a stack and 64-bit immediates
    // are available.  __bss_start / __bss_end are linker symbols in
    // the high-VA suffix.
    movabs rdi, offset __bss_start
    movabs rcx, offset __bss_end
    sub rcx, rdi
    xor eax, eax
    rep stosb

    // Re-establish a stack pointer because the rep stosb above does
    // not touch RSP, but be conservative and ensure stack is still
    // aligned for the upcoming call.
    and rsp, -16

    // Build a minimal catch-all IDT in memory: all 256 gates point at
    // emergency_idt_stub.  boot_idt and boot_idt_ptr live in the
    // high-VA .data section, so RIP-relative LEA from high RIP works.
    lea r8, [rip + emergency_idt_stub]
    lea rdi, [rip + boot_idt]
    mov ecx, 256
0:
    mov word ptr [rdi + 0], r8w
    mov word ptr [rdi + 2], 0x08
    mov byte ptr [rdi + 4], 0
    mov byte ptr [rdi + 5], 0x8E
    mov rax, r8
    shr rax, 16
    mov word ptr [rdi + 6], ax
    mov rax, r8
    shr rax, 32
    mov dword ptr [rdi + 8], eax
    mov dword ptr [rdi + 12], 0
    add rdi, 16
    dec ecx
    jnz 0b
    lidt [rip + boot_idt_ptr]

    xor rbp, rbp
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax

    mov dil, 'E'
    call uart_putc64
    mov dil, 'F'
    call uart_putc64

    // Move PVH start_info pointer into rdi (first argument).  esi
    // holds the low-PA pointer (always < 4 GiB), so a 32-bit move
    // is sufficient and zero-extends the high half.
    mov edi, esi
    .weak yarm_kernel_main
    call yarm_kernel_main
    mov dil, 'G'
    call uart_putc64
1:
    hlt
    jmp 1b

    // ===========================================================
    // Default high-linked .text and .data: utility helpers and
    // statics referenced from long_mode_entry.
    // ===========================================================

    .text
    .code64
uart_wait64:
    mov dx, 0x3FD
3:
    in al, dx
    test al, 0x20
    jz 3b
    ret

uart_putc64:
    push rax
    push rdx
    call uart_wait64
    mov dx, 0x3F8
    mov al, dil
    out dx, al
    pop rdx
    pop rax
    ret

emergency_idt_stub:
    cli
1:
    hlt
    jmp 1b

    .data
    .align 16
boot_idt:
    .zero 4096
boot_idt_end:

boot_idt_ptr:
    .word boot_idt_end - boot_idt - 1
    .quad boot_idt
    "#
);

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
const RING3_INIT_SERVER_TID: u64 = 1;
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
const RING3_SUPERVISOR_TID: u64 = 2;
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
const RING3_PM_SERVER_TID: u64 = 3;
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
const INITRAMFS_HELLO_WORLD_IMAGE_ID: u64 = 0x494E_4954_5848_454C; // "INITXHEL"
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
// AP-SCHED4 §B: must equal `smp::AP_STACK_PHYS_BASE` (63 MiB, above the kernel image + BSS).
const AP_STACK_PHYS_BASE: u64 = crate::arch::x86_64::smp::AP_STACK_PHYS_BASE;
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
const AP_STACK_BYTES: u64 = 16 * 1024;

// Stage 197A removed the synthetic `initramfs_static_hello_world_elf` fallback and the
// `load_init_elf_from_initramfs_vfs` Option-collapsing loader. The required `/init` ELF is now
// loaded via the arch-neutral `crate::kernel::boot::load_required_init_elf_bytes()`, which
// distinguishes every fatal reason; a failure halts boot with an explicit `BOOT_FATAL_*` marker.

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
const INITRD_INIT_ELF_MAX_SIZE: usize = 16 * 1024 * 1024;

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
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

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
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

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
pub fn bootstrap_first_user_task(
    kernel: &mut crate::kernel::boot::KernelState,
) -> Result<(), crate::kernel::boot::KernelError> {
    use crate::kernel::boot::UserImageSpec;
    use crate::kernel::task::TaskClass;
    crate::yarm_log!("BOOTSTRAP_STAGE: begin");

    if kernel.task_asid(RING3_INIT_SERVER_TID).is_some() {
        return Ok(());
    }

    let (init_asid, _) = kernel.create_user_address_space().map_err(|e| {
        crate::yarm_log!("BOOTSTRAP_ERROR: {:?}", e);
        e
    })?;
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
        let sup_elf_info =
            yarm_srv_common::elf::ElfImageInfo::parse(1, sup_bytes).map_err(|e| {
                crate::yarm_log!("BOOTSTRAP_ERROR parse_supervisor_elf_header: {:?}", e);
                crate::kernel::boot::KernelError::WrongObject
            })?;
        let (sup_asid, _) = kernel.create_user_address_space().map_err(|e| {
            crate::yarm_log!(
                "YARM_FIRST_USER_FAIL step=create_supervisor_asid err={:?}",
                e
            );
            e
        })?;
        let (_, sup_first_pt_load, sup_heap) = kernel
            .load_elf_pt_load_segments(sup_asid, sup_bytes)
            .map_err(|e| {
                crate::yarm_log!("YARM_FIRST_USER_FAIL step=load_supervisor_elf err={:?}", e);
                e
            })?;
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
        let pm_elf_info = yarm_srv_common::elf::ElfImageInfo::parse(2, pm_bytes).map_err(|e| {
            crate::yarm_log!("BOOTSTRAP_ERROR parse_pm_elf_header: {:?}", e);
            crate::kernel::boot::KernelError::WrongObject
        })?;
        let (pm_asid, _) = kernel.create_user_address_space().map_err(|e| {
            crate::yarm_log!("YARM_FIRST_USER_FAIL step=create_pm_asid err={:?}", e);
            e
        })?;
        let (_, pm_first_pt_load, pm_heap) = kernel
            .load_elf_pt_load_segments(pm_asid, pm_bytes)
            .map_err(|e| {
                crate::yarm_log!("YARM_FIRST_USER_FAIL step=load_pm_elf err={:?}", e);
                e
            })?;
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

    // Stage 199D-WA3B: RESERVE, do not register. The bootstrap dependency is unchanged — the
    // capability grants below still need a destination CNode and kernel-side provisioning, and a
    // reservation owns exactly those — but a reservation is NOT a live task, so the spawns below
    // consume an exact one-shot token instead of overwriting whatever occupies the TID.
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

    // U9-PAGEFAULT2 §4 — the WAITER-DELIVERY witness's one provisioning difference.
    //
    // The fault report is routed to the FAULT-HANDLER endpoint when one is registered, and to
    // the supervisor endpoint otherwise. This profile registers only the latter, and the
    // supervisor does not wait on it: MEASURED on this boot, the supervisor is blocked in
    // `recv` on its CONTROL endpoint when init faults, and the supervisor endpoint shows
    // `waiters=0`. So every terminal fault takes the buffered ending and the waiter-delivery
    // ending — the one U9-PAGEFAULT1 declined as "a different mechanism" and §2 converted — has
    // no live witness in any profile.
    //
    // Registering the endpoint the supervisor ACTUALLY waits on as the fault handler is not a
    // contrivance: that is what a fault-handler registration is for, and it is the ordinary
    // configuration for a system whose supervisor services faults from its main receive. The
    // route, the delivery owner and the waiter's own receive machinery are all unchanged — the
    // only thing that changes is which registered endpoint the report resolves to, which is
    // exactly the coordinate that selects the delivery ending.
    //
    // Default-off, and scoped to this oracle: with the knob unarmed nothing here runs and the
    // fault-handler route stays unregistered, exactly as it is today.
    if crate::kernel::boot::terminal_fault_waiter_oracle_enabled()
        && let Some(ctrl_cap) = sup_ctrl_recv_sup
    {
        kernel.set_fault_handler_for_task(RING3_SUPERVISOR_TID, ctrl_cap)?;
        crate::yarm_log!(
            "TERMINAL_FAULT_WAITER_ORACLE_ROUTE_OK tid={} cap={} result=ok",
            RING3_SUPERVISOR_TID,
            ctrl_cap.0
        );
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
    // and init runs byte-identically. This is not on the D6/CR3/TSS/PF path.
    if let Some((proof_send_cap, proof_recv_cap)) =
        crate::kernel::boot::provision_init_ipc_recv_proof_loopback(kernel, RING3_INIT_SERVER_TID)
    {
        init_args[6] = proof_send_cap as u64;
        init_args[7] = proof_recv_cap as u64;
    }
    // Stage 163: sub-knob-gated (`yarm.ipc_recv_proof_sender_wake=1`) coordination
    // endpoint E2 recv cap in slot 13 (service_extra_cap_0, unused by init).
    // Active only when BOTH proof knobs are set; queued-split + rollback proof
    // boots (base knob only) leave slot 13 zero.
    if let Some(e2_recv_cap) = crate::kernel::boot::provision_init_ipc_recv_proof_sender_wake_e2(
        kernel,
        RING3_INIT_SERVER_TID,
    ) {
        init_args[13] = e2_recv_cap as u64;
        // Stage 163A: communicate E1's buffered capacity (slot 14, service_extra_cap_1)
        // so init fills E1 to exactly full with non-blocking sends and never blocks.
        init_args[14] = crate::kernel::boot::IPC_RECV_PROOF_E1_DEPTH as u64;
    }
    // Stage 193C: sub-knob-gated (`yarm.ipc_send_cap_oracle=1`) coordination
    // endpoint recv cap in slot 13 (service_extra_cap_0), with slot 14 LEFT EMPTY.
    // That presence pattern (slot 13 set + slot 14 empty) tells init to run the
    // IpcSend ordinary cap-transfer live oracle. Mutually exclusive with sender-wake
    // (slots 13 + 14) and the plain oracle (slot 14 only). x86_64-only live target.
    else if let Some(coord_recv_cap) =
        crate::kernel::boot::provision_init_ipc_send_cap_oracle_coord(kernel, RING3_INIT_SERVER_TID)
    {
        init_args[13] = coord_recv_cap as u64;
    }
    // Stage 193D: sub-knob-gated (`yarm.ipc_send_reply_cap_oracle=1`) coordination
    // endpoint recv cap in slot 13 + a kernel-provisioned transferable reply cap in
    // slot 14 + a discriminator in slot 17 (init never uses slot 17). The (13 + 14 +
    // 17) pattern tells init to run the IpcSend reply-cap live oracle, distinct from
    // sender-wake (13 + 14, no slot 17). x86_64-only live target.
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
    // Stage 193B: sub-knob-gated (`yarm.ipc_send_plain_oracle=1`) coordination
    // endpoint E2 recv cap in slot 14 (service_extra_cap_1), with slot 13 LEFT
    // EMPTY. That presence pattern (slot 13 empty + slot 14 set) tells init to run
    // the IpcSend-plain live oracle instead of the sender-wake proof. Mutually
    // exclusive with the sender-wake block above (its knob is off here, so it left
    // both slots zero). x86_64-only live target; other arches never set the knob.
    else if let Some(coord_recv_cap) =
        crate::kernel::boot::provision_init_ipc_send_plain_oracle_coord(
            kernel,
            RING3_INIT_SERVER_TID,
        )
    {
        init_args[14] = coord_recv_cap as u64;
    }
    // Stage 193E: sub-knob-gated (`yarm.ipc_send_enqueue_oracle=1`) plain no-waiter enqueue
    // oracle. It needs NO coordination cap (no fork, no blocked receiver — a plain send to
    // the loopback E1 simply enqueues), so it is signalled by slot 17 ALONE (slots 13 + 14
    // empty), distinct from every other oracle's slot pattern. init runs it against E1
    // (slots 6/7, provisioned under the base proof knob). x86_64-only live target.
    else if crate::kernel::boot::ipc_send_enqueue_oracle_active() {
        init_args[17] = 1; // enqueue-oracle discriminator (init otherwise leaves slot 17 zero)
        crate::yarm_log!("IPC_SEND_ENQUEUE_ORACLE_PROVISION_OK slot17=1");
    }
    // Stage 193F: the ordinary-cap no-waiter enqueue oracle shares the slot-17 discriminator
    // with 193E but uses value 2 (slots 13 + 14 empty). Like 193E it needs no cap beyond E1
    // (slots 6/7, base proof knob). x86_64-only live target.
    else if crate::kernel::boot::ipc_send_cap_enqueue_oracle_active() {
        init_args[17] = 2; // cap-enqueue-oracle discriminator
        crate::yarm_log!("IPC_SEND_CAP_ENQUEUE_ORACLE_PROVISION_OK slot17=2");
    }
    // Stage 198E3C1B: default-off + feature-gated x86_64 DIRECT shared-region live oracle. It
    // reuses init startup slot 5 (supervisor_control_recv_ep, unused by init) as a SELECTOR (=2)
    // and the two free service-extra slots 13/14 for the source MemoryObject cap and the combined
    // SEND|RECEIVE endpoint cap. It is mutually exclusive with EVERY slot-13/14 oracle above (only
    // fires when both are still zero) AND with the FutexWake oracle below (they share slot 5): if
    // both slot-5 knobs are set the boot arms NEITHER (fail closed). Transactional + leak-free — a
    // provisioning failure rolls back and leaves the oracle un-armed.
    #[cfg(feature = "x86-shared-region-direct-oracle")]
    if init_args[5] == 0 && init_args[13] == 0 && init_args[14] == 0 {
        // U9-XFER2 §4: the witness knob arms the SAME provisioning and the SAME slot 5, so it
        // fails closed against the other slot-5 knob on exactly the same terms.
        if crate::kernel::boot::shared_region_oracle_provisioning_armed()
            && crate::kernel::boot::x86_futex_wake_oracle_enabled()
        {
            crate::yarm_log!(
                "X86_ORACLE_SLOT5_CONFLICT shared_region=1 futex_wake=1 result=arm_neither"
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
                crate::kernel::boot::SHARED_REGION_ORACLE_SELECTOR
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
    // Stage 197A: default-off x86_64 FutexWake live oracle. init startup slot 5
    // (supervisor_control_recv_ep, unused by init) is reused as a sentinel (=1) ONLY under
    // `yarm.x86_64_futex_wake_oracle=1`. A normal boot leaves it 0 and init skips this. Slot-5
    // mutual exclusion (Stage 198E3C1B): it never overwrites a selector the shared-region oracle
    // already set, and it stands down entirely if the shared-region knob is set (fail closed).
    if crate::kernel::boot::x86_futex_wake_oracle_enabled()
        && init_args[5] == 0
        && !crate::kernel::boot::x86_shared_region_direct_oracle_enabled()
    {
        init_args[5] = 1;
        crate::yarm_log!("X86_FUTEX_WAKE_ORACLE_PROVISION_OK slot5=1");
    }
    // Stage 199A2B4: default-off + feature-gated x86_64 DIRECT IpcCall/IpcReply live round-trip
    // oracle. Reuses init startup slot 5 (=3 selector) + the two free service-extra slots 13/14 for
    // the request + reply endpoint caps (each SEND|RECEIVE, in init's shared CNode). Mutually
    // exclusive with EVERY slot-5/13/14 oracle above (it only fires when all three are still zero),
    // so a conflicting oracle already armed leaves this one stood down. Transactional + leak-free —
    // a provisioning failure rolls back and leaves the oracle un-armed.
    #[cfg(feature = "x86-ipccall-direct-oracle")]
    if crate::kernel::boot::x86_ipccall_direct_oracle_enabled()
        && init_args[5] == 0
        && init_args[13] == 0
        && init_args[14] == 0
    {
        if let Some(caps) =
            crate::kernel::boot::provision_init_ipccall_direct_oracle(kernel, RING3_INIT_SERVER_TID)
        {
            init_args[5] = crate::kernel::boot::ipccall_direct_oracle_slot5(
                crate::kernel::boot::IPCCALL_DIRECT_ORACLE_SELECTOR,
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
    // Stage 200C2A: default-off + feature-gated x86_64 LIVE reply-receive TIMEOUT oracle. Reuses init
    // startup slot 5 (=10) + the two service-extra slots 13/14 for the request + reply endpoint caps,
    // plus slot 15 for the mode (1=timeout-wins, 2=reply-wins). Mutually exclusive with EVERY slot-5/
    // 13/14 oracle above (it only fires when they are all zero), so a conflicting oracle already armed
    // leaves this one stood down. Transactional + fail-closed.
    // Canonical 199E: provisioned by the COMPILE-TIME feature, not by the runtime selector, so
    // the same client can be run with the selector OFF — where the oracle pre-arm stands down and
    // the PRODUCTION reply-deadline registration owns the token. Still mutually exclusive with
    // every other slot-5/13/14 oracle, and still absent entirely without the feature.
    #[cfg(feature = "x86-ipc-reply-timeout-oracle")]
    if init_args[5] == 0 && init_args[13] == 0 && init_args[14] == 0 {
        if let Some(caps) = crate::kernel::boot::provision_init_ipc_reply_timeout_oracle(
            kernel,
            RING3_INIT_SERVER_TID,
        ) {
            // Encode the mode in the slot-5 value: 10 = timeout-wins, 11 = reply-wins
            // (both mutually exclusive with every other slot-5 oracle).
            // Stage 200C2C2C-R2C: the selector is produced by the ARCHITECTURE-LOCAL encoder
            // in `yarm_ipc_abi::ipc_reply_liveness_abi` — the exact inverse of the decoder
            // userspace applies — so the kernel never hand-writes a slot-5 number and the
            // two sides cannot drift apart.
            init_args[5] = crate::kernel::boot::ipc_reply_timeout_workload_selector();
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
    // Stage 200D-0B2: provision the x86_64 ExitCurrentTask oracle's slot-5 selector (20).
    //
    // Stage 200D-0B1 declared the selector constant and the boot knob but never wired this
    // step, so the knob armed and init's slot 5 stayed 0 — the disposable task was never
    // reached and the first live run produced zero exit markers. Feature-gated, and taken
    // only when slot 5 is still free, so it stays mutually exclusive with every other
    // slot-5 oracle. This oracle needs no provisioned caps: the disposable task performs
    // no IPC, it only calls NR 16.
    #[cfg(feature = "x86-exit-current-task-oracle")]
    if crate::kernel::boot::x86_exit_oracle_enabled() && init_args[5] == 0 {
        init_args[5] = crate::kernel::boot::X86_EXIT_CURRENT_TASK_ORACLE_SELECTOR;
        crate::yarm_log!(
            "EXIT_TASK_ORACLE_SLOTS slot5={} caps=none result=ok",
            init_args[5]
        );
    }
    // QEMU-IRQ3 §3: the COM1 external-interrupt witness. Compile-time gated only, and mutually
    // exclusive with every slot-5/13/14 cell above. The route is bound to the line the production
    // decoder will report — the GSI the executed machine's MADT gives COM1's ISA IRQ, delivered at
    // vector 0x20 + GSI — never to an assumed constant; with no MADT nothing is bound.
    #[cfg(feature = "x86_64-uart-irq-witness")]
    if init_args[5] == 0 && init_args[13] == 0 && init_args[14] == 0 {
        match crate::arch::x86_64::uart_irq_witness::derive_route() {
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
                        "IRQ3_WITNESS_SLOTS slot5={} slot13={} slot14={} notification={} line={}",
                        init_args[5],
                        init_args[13],
                        init_args[14],
                        p.notification_idx,
                        line
                    );
                }
            }
            None => crate::yarm_log!("IRQ1_WITNESS_PROVISION_FAIL step=madt_route"),
        }
    }
    // QEMU-CONTEXT1 §3: the user execution-state witness. Compile-time gated only, and mutually
    // exclusive with every slot-5/13/14 cell above (it stands down unless all three are zero).
    #[cfg(feature = "context1-witness")]
    if init_args[5] == 0 && init_args[13] == 0 && init_args[14] == 0 {
        if let Some(park) =
            crate::kernel::boot::provision_init_context_witness(kernel, RING3_INIT_SERVER_TID)
        {
            init_args[5] = crate::kernel::boot::CONTEXT1_WITNESS_SELECTOR;
            init_args[14] = park as u64;
            crate::yarm_log!(
                "CTX1_WITNESS_SLOTS slot5={} slot14={}",
                init_args[5],
                init_args[14]
            );
        }
    }
    // AP-SCHED4: the production AP-scheduling witness's one process P. Compile-time gated, and
    // armed only WITHOUT the diagnostic dispatch knob: it exercises the production admission of
    // every secondary. Its stack paint runs first, before any secondary leaves its boot stack.
    #[cfg(feature = "x86-apsched-witness")]
    if !crate::kernel::boot::ap_user_dispatch_enabled() {
        crate::kernel::apsched_witness::ap_stack::paint_all();
        if let Err(e) = crate::kernel::apsched_witness::provision(kernel) {
            crate::yarm_log!("APSW_PROVISION_FAIL err={:?} result=fail", e);
        }
    }
    // VM-SHARED2: the fork-exclusion witness's endpoints (compile-time gated).
    #[cfg(all(feature = "vm-shared2-witness", not(feature = "hosted-dev")))]
    crate::kernel::vm_shared2_witness::provision(kernel, &mut init_args, RING3_INIT_SERVER_TID);
    // RT-SCHED1A: the RT selection witness's two user processes (provisioned, not placed). Compile-
    // time gated and armed only by `yarm.sched_profile=rt`.
    #[cfg(feature = "x86-rt-sched-witness")]
    if let Err(e) = crate::kernel::rt_witness::provision(kernel) {
        crate::yarm_log!("RTW_PROVISION_FAIL err={:?} result=fail", e);
    }
    // VM-INVALIDATION2: the dispatch-gap TLB witness's two tasks (observer on CPU 1, mutator on
    // CPU 0, one shared address space). Compile-time gated and armed only by its own knob; it
    // reaches the real empty-current/root-loaded window and races a production replace against it.
    #[cfg(feature = "x86-vmi2-witness")]
    if crate::arch::x86_64::vmi2_witness::enabled() {
        if let Err(e) = crate::arch::x86_64::vmi2_witness::provision(kernel) {
            crate::yarm_log!("VMI2_PROVISION_FAIL err={:?} result=fail", e);
        }
    }
    // U9-PAGEFAULT1 §2 — the x86_64 TERMINAL-FAULT oracle slot-5 write.
    //
    // The same scenario, selector and knob AArch64 has used since 199E-A64CALL: init takes one
    // deliberate unhandled read at address 0 so the terminal PageFault route has a trigger of its
    // own rather than an accident to watch for. Default-off and taken only when slot 5 is still
    // free, so it stays mutually exclusive with every other slot-5 oracle, and it needs no
    // provisioned caps because the fault performs no IPC.
    //
    // It exists because the x86_64 core profile witnesses ZERO page faults of any class — a
    // measured fact, not an assumption — so the terminal row could not be admitted on evidence
    // until something produced one.
    if crate::kernel::boot::terminal_fault_oracle_enabled() && init_args[5] == 0 {
        init_args[5] = crate::kernel::boot::TERMINAL_FAULT_ORACLE_SELECTOR;
        crate::yarm_log!(
            "TERMINAL_FAULT_ORACLE_PROVISION_OK arch=x86_64 slot5={} caps=none result=ok",
            init_args[5]
        );
    }
    // U9-PAGEFAULT1 §2: the INSTRUCTION-FETCH scenario. Mutually exclusive with the read
    // scenario by the same `init_args[5] == 0` guard, so arming both knobs arms the read.
    if crate::kernel::boot::terminal_fault_fetch_oracle_enabled() && init_args[5] == 0 {
        init_args[5] = crate::kernel::boot::TERMINAL_FAULT_FETCH_ORACLE_SELECTOR;
        crate::yarm_log!(
            "TERMINAL_FAULT_FETCH_ORACLE_PROVISION_OK arch=x86_64 slot5={} caps=none result=ok",
            init_args[5]
        );
    }
    // U9-PAGEFAULT2 §4: the WAITER-DELIVERY scenario. Mutually exclusive with the other two by
    // the same `init_args[5] == 0` guard, and it needs no provisioned caps either — the waiter
    // it depends on is the SUPERVISOR, which already holds the fault endpoint's receive
    // capability from its own boot grant. The only thing this scenario changes is when init
    // faults relative to that supervisor reaching its idle receive.
    if crate::kernel::boot::terminal_fault_waiter_oracle_enabled() && init_args[5] == 0 {
        init_args[5] = crate::kernel::boot::TERMINAL_FAULT_WAITER_ORACLE_SELECTOR;
        crate::yarm_log!(
            "TERMINAL_FAULT_WAITER_ORACLE_PROVISION_OK arch=x86_64 slot5={} caps=none result=ok",
            init_args[5]
        );
    }
    // BL2: the PORT-I/O scenario. Same guard, no caps: the fault is init's own forbidden
    // `in`, refused by the CPU with `#GP` in ring 3 and settled by the terminal user-fault
    // owners.
    if crate::kernel::boot::terminal_fault_portio_oracle_enabled() && init_args[5] == 0 {
        init_args[5] = crate::kernel::boot::TERMINAL_FAULT_PORTIO_ORACLE_SELECTOR;
        crate::yarm_log!(
            "TERMINAL_FAULT_PORTIO_ORACLE_PROVISION_OK arch=x86_64 slot5={} caps=none result=ok",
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
    kernel
        .spawn_user_task_from_image(
            init_reservation,
            UserImageSpec {
                tid: RING3_INIT_SERVER_TID,
                entry: init_entry,
                asid: Some(init_asid),
                class: TaskClass::SystemServer,
                startup_args: init_args,
                ..Default::default()
            },
        )
        .map_err(|e| {
            crate::yarm_log!("BOOTSTRAP_ERROR: {:?}", e);
            e
        })?;
    crate::yarm_log!("BOOTSTRAP_STAGE: after stack allocation");
    kernel.set_task_brk_bounds(RING3_INIT_SERVER_TID, init_heap, init_heap)?;
    crate::yarm_log!(
        "YARM_INIT_DONE arch=x86_64 phase={} image_id=0x{:x} seeded=0 initramfs_handled=1 devfs_handled=0",
        if init_source == "initrd" {
            "initrd_init_elf"
        } else {
            "kernel_static_init_elf"
        },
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

#[cfg(any(feature = "hosted-dev", not(target_arch = "x86_64")))]
pub fn bootstrap_first_user_task(
    _kernel: &mut crate::kernel::boot::KernelState,
) -> Result<(), crate::kernel::boot::KernelError> {
    Ok(())
}

pub fn release_secondary_cpus_after_bootstrap() {}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
pub fn enter_dispatched_user_task_if_available(
    mut boot: crate::runtime::BootExclusive,
    dispatched_tid: Option<u64>,
) -> &'static crate::runtime::SharedKernel {
    // BLR1: every read below is from the exclusive state; the token is published immediately
    // before the `iretq`, and every early return publishes it too — the phase ends either way.
    let kernel = boot.state();
    if let Some(tid) = dispatched_tid {
        // U9-RECV-FINAL — the cross-arch live audit runs HERE, at first dispatch, while
        // `&KernelState` is already held. Read-only, one-shot, shared latch with the trap-path
        // driver. Its topology claim only becomes true once a user task is actually running, which
        // is why it is not at `bootstrap_first_user_task` with the graduated proof.
        kernel.run_cross_arch_live_audit_at_first_dispatch(tid);
    }

    const DEBUG_DISPATCH_CONTEXT_LOG: bool = false;
    let Some(tid) = dispatched_tid else {
        if DEBUG_DISPATCH_CONTEXT_LOG {
            crate::yarm_log!("ENTER_USER_LOOKUP_MISS tid=<none>");
        }
        return boot.publish();
    };
    if DEBUG_DISPATCH_CONTEXT_LOG {
        crate::yarm_log!("ENTER_USER_LOOKUP tid={}", tid);
    }
    if tid == 0 {
        if DEBUG_DISPATCH_CONTEXT_LOG {
            crate::yarm_log!("ENTER_USER_REJECT_IDLE tid={}", tid);
        }
        return boot.publish();
    }
    let Some(asid) = kernel.task_asid(tid) else {
        if DEBUG_DISPATCH_CONTEXT_LOG {
            crate::yarm_log!("ENTER_USER_LOOKUP_MISS tid={} reason=missing_asid", tid);
        }
        return boot.publish();
    };
    let Some(context) = kernel.thread_user_context(tid) else {
        if DEBUG_DISPATCH_CONTEXT_LOG {
            crate::yarm_log!("ENTER_USER_LOOKUP_MISS tid={} reason=missing_context", tid);
        }
        return boot.publish();
    };
    if context.instruction_ptr.0 != 0 && context.stack_ptr.0 != 0 {
        let entry_resolve =
            super::page_table::resolve_page(asid, context.instruction_ptr).is_some();
        let stack_probe = crate::kernel::vm::VirtAddr(context.stack_ptr.0.saturating_sub(8));
        let stack_resolve = super::page_table::resolve_page(asid, stack_probe).is_some();
        crate::yarm_log!(
            "YARM_RING3_PRECHECK tid={} asid={} entry=0x{:x} entry_ok={} stack_top=0x{:x} stack_probe=0x{:x} stack_ok={}",
            tid,
            asid.0,
            context.instruction_ptr.0,
            entry_resolve,
            context.stack_ptr.0,
            stack_probe.0,
            stack_resolve
        );
        if !entry_resolve || !stack_resolve {
            return boot.publish();
        }
        // The initial stack pointer is pre-adjusted to RSP ≡ 8 (mod 16) for
        // x86-64 SysV ABI compliance (see spawn_user_task_from_image in
        // exec_state.rs).  Accept 8-byte-aligned stacks (both 0 and 8 mod 16).
        if (context.stack_ptr.0 & 0x7) != 0 {
            crate::yarm_log!(
                "ENTER_USER_ABORT reason=stack_unaligned rsp=0x{:x}",
                context.stack_ptr.0
            );
            return boot.publish();
        }
        crate::yarm_log!("BOOTSTRAP_STAGE: before enter_user_mode");
        let Ok(intended_cr3) = super::page_table::activate_asid(asid) else {
            return boot.publish();
        };
        // VM-INVALIDATION1: record the first user activation on the BSP after the root load.
        crate::arch::hal::note_address_space_activated(
            crate::kernel::scheduler::CpuId(crate::arch::platform_constants::BOOTSTRAP_CPU_ID),
            asid,
        );
        let mut active_cr3: u64 = 0;
        unsafe {
            core::arch::asm!(
                "mov {}, cr3",
                out(reg) active_cr3,
                options(nostack, preserves_flags)
            );
        }
        let cs: u16 = 0x23;
        let ss: u16 = 0x1b;
        let rflags: u64 = 0x202;
        crate::yarm_log!(
            "ENTER_USER asid={} rip=0x{:x} rsp=0x{:x}",
            asid.0,
            context.instruction_ptr.0,
            context.stack_ptr.0
        );
        crate::yarm_log!(
            "ENTER_USER_CTX intended_cr3=0x{:x} active_cr3=0x{:x} cs=0x{:x} ss=0x{:x} rflags=0x{:x}",
            intended_cr3,
            active_cr3,
            cs,
            ss,
            rflags
        );
        crate::yarm_log!(
            "YARM_RING3_INIT_TASK tid={} asid={} intended_cr3=0x{:x} entry=0x{:x} stack_top=0x{:x}",
            tid,
            asid.0,
            intended_cr3,
            context.instruction_ptr.0,
            context.stack_ptr.0
        );
        if DEBUG_DISPATCH_CONTEXT_LOG {
            crate::yarm_log!("USER_ENTRY rip=0x{:x}", context.instruction_ptr.0);
        }
        // Stage 140: enforce hw CR3 == task_cr3 immediately before IRET.
        super::trap::ensure_user_return_cr3(kernel, tid, asid);
        // BLR1 — END OF THE BOOT EXCLUSIVE PHASE. `kernel` is not used past this line (the
        // compiler holds us to it: `publish` consumes the token it was borrowed from). Only now
        // may a secondary receive its first dispatch request; this CPU's interrupts stay masked
        // until the `iretq` below loads the user RFLAGS.
        let _shared = boot.publish();
        crate::arch::x86_64::smp::release_deferred_ap_dispatch_at_publication();
        #[cfg(feature = "x86_64-uart-irq-witness")]
        crate::arch::x86_64::uart_irq_witness::note_admission_at_first_user_entry();
        #[allow(unreachable_code)]
        {
            // The stack pointer was pre-adjusted to RSP ≡ 8 (mod 16) at task
            // spawn time (spawn_user_task_from_image in exec_state.rs) to
            // satisfy the x86-64 SysV ABI requirement at function entry.  Use
            // it directly here — no further adjustment is needed.
            crate::yarm_log!("X86_ENTER_USER_RSP stack=0x{:x}", context.stack_ptr.0,);
            super::descriptor_tables::enter_user_mode_iret(
                context.instruction_ptr.0,
                context.stack_ptr.0,
                context.arg0 as u64,
                context.arg1 as u64,
                context.arg2 as u64,
                context.arg3 as u64,
                context.arg4 as u64,
                context.arg5 as u64,
            );
            crate::yarm_log!("RETURNED_FROM_USER");
        }
    }
    boot.publish()
}

#[cfg(any(feature = "hosted-dev", not(target_arch = "x86_64")))]
pub fn enter_dispatched_user_task_if_available(
    boot: crate::runtime::BootExclusive,
    _dispatched_tid: Option<u64>,
) -> &'static crate::runtime::SharedKernel {
    boot.publish()
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
const MAX_PVH_MEMMAP_ENTRIES: usize = 128;
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
const MAX_PVH_MODULES: usize = 32;
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
const PVH_MAGIC: u32 = 0x336e_c578;
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
const MAX_PVH_PHYS_EXCLUSIVE: u64 = 1u64 << 52;

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
#[repr(C)]
struct PvhStartInfo {
    _magic: u32,
    _version: u32,
    _flags: u32,
    nr_modules: u32,
    modlist_paddr: u64,
    cmdline_paddr: u64,
    _rsdp_paddr: u64,
    memmap_paddr: u64,
    memmap_entries: u32,
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
#[repr(C)]
#[derive(Clone, Copy)]
struct PvhModule {
    paddr_start: u64,
    size: u64,
    cmdline_paddr: u64,
    _reserved: u64,
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
#[repr(C)]
#[derive(Clone, Copy)]
struct PvhMemMapEntry {
    addr: u64,
    size: u64,
    kind: u32,
    _reserved: u32,
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
#[derive(Clone, Copy)]
struct PvhModuleWindow {
    start: u64,
    end: u64,
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
#[derive(Clone, Copy)]
struct PvhModuleSummary {
    module_count: usize,
    initramfs: Option<PvhModuleWindow>,
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
fn capture_pvh_command_line(start_info_ptr: usize) {
    use crate::kernel::boot_command_line::{
        BOOT_COMMAND_LINE_MAX_BYTES, set_raw_cmdline_from_bytes,
    };

    if start_info_ptr == 0 {
        let captured = set_raw_cmdline_from_bytes(&[]);
        crate::yarm_log!(
            "YARM_BOOT_CMDLINE_CAPTURE arch=x86_64 len={} truncated={}",
            captured.raw_cmdline().len(),
            captured.cmdline_was_truncated() as u8
        );
        return;
    }
    let start_info = unsafe { &*(start_info_ptr as *const PvhStartInfo) };
    // AP-SCHED4 §B: production reads the MADT (the processors to admit) through the RSDP the PVH
    // boot protocol hands over; the QEMU-IRQ3 witness reads the same table through it.
    if start_info._magic == PVH_MAGIC {
        crate::arch::x86_64::acpi::capture_rsdp(start_info._rsdp_paddr);
    }
    let physical = start_info.cmdline_paddr;
    let read_len = BOOT_COMMAND_LINE_MAX_BYTES + 1;
    let direct_map_limit = crate::arch::platform_layout::KERNEL_PHYS_DIRECT_MAP_BYTES;
    if start_info._magic != PVH_MAGIC
        || physical == 0
        || physical > direct_map_limit.saturating_sub(read_len as u64)
    {
        let captured = set_raw_cmdline_from_bytes(&[]);
        crate::yarm_log!(
            "YARM_BOOT_CMDLINE_CAPTURE arch=x86_64 len={} truncated={} source=absent_or_invalid",
            captured.raw_cmdline().len(),
            captured.cmdline_was_truncated() as u8
        );
        return;
    }

    let virtual_address =
        crate::arch::platform_layout::KERNEL_BOOTSTRAP_VIRT_BASE.saturating_add(physical);
    // SAFETY: valid PVH physical boot data is covered by the bootstrap direct
    // map. Reading MAX+1 bytes lets fixed storage distinguish exact-fit input
    // from an unterminated/overlong source without allocating.
    let source = unsafe { core::slice::from_raw_parts(virtual_address as *const u8, read_len) };
    let captured = set_raw_cmdline_from_bytes(source);
    crate::yarm_log!(
        "YARM_BOOT_CMDLINE_CAPTURE arch=x86_64 len={} truncated={}",
        captured.raw_cmdline().len(),
        captured.cmdline_was_truncated() as u8
    );
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
fn read_pvh_module_summary(start_info_ptr: usize) -> Option<PvhModuleSummary> {
    if start_info_ptr == 0 {
        return None;
    }
    let start_info = unsafe { &*(start_info_ptr as *const PvhStartInfo) };
    crate::yarm_log!(
        "YARM_BOOT_PVH_START_INFO ptr=0x{:x} magic=0x{:x} version={} flags=0x{:x} nr_modules={} modlist_paddr=0x{:x} cmdline_paddr=0x{:x}",
        start_info_ptr,
        start_info._magic,
        start_info._version,
        start_info._flags,
        start_info.nr_modules,
        start_info.modlist_paddr,
        start_info.cmdline_paddr
    );
    if start_info._magic != PVH_MAGIC {
        return None;
    }
    if start_info.nr_modules == 0 || start_info.modlist_paddr == 0 {
        return Some(PvhModuleSummary {
            module_count: 0,
            initramfs: None,
        });
    }

    let module_count = core::cmp::min(start_info.nr_modules as usize, MAX_PVH_MODULES);
    let mut initramfs = None;
    let modlist_ptr = (crate::arch::platform_layout::KERNEL_BOOTSTRAP_VIRT_BASE
        .saturating_add(start_info.modlist_paddr)) as *const PvhModule;
    for idx in 0..module_count {
        let module_ptr = modlist_ptr.wrapping_add(idx);
        let module = unsafe { core::ptr::read_unaligned(module_ptr) };
        crate::yarm_log!(
            "YARM_BOOT_PVH_MODULE idx={} start=0x{:x} size=0x{:x} end=0x{:x} cmdline_paddr=0x{:x}",
            idx,
            module.paddr_start,
            module.size,
            module.paddr_start.saturating_add(module.size),
            module.cmdline_paddr
        );
        if module.cmdline_paddr != 0 {
            let cmdline_ptr = (crate::arch::platform_layout::KERNEL_BOOTSTRAP_VIRT_BASE
                .saturating_add(module.cmdline_paddr)) as *const u8;
            let mut len = 0usize;
            while len < 96 {
                let b = unsafe { core::ptr::read_volatile(cmdline_ptr.add(len)) };
                if b == 0 {
                    break;
                }
                len += 1;
            }
            if len > 0 {
                let raw = unsafe { core::slice::from_raw_parts(cmdline_ptr, len) };
                if let Ok(text) = core::str::from_utf8(raw) {
                    crate::yarm_log!("YARM_BOOT_PVH_MODULE_CMDLINE idx={} text={}", idx, text);
                }
            }
        }
        if module.paddr_start == 0 || module.size == 0 {
            continue;
        }
        let module_end = module.paddr_start.saturating_add(module.size);
        if initramfs.is_none() {
            initramfs = Some(PvhModuleWindow {
                start: module.paddr_start,
                end: module_end,
            });
        }
    }

    Some(PvhModuleSummary {
        module_count,
        initramfs,
    })
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
fn log_pvh_boot_metadata(start_info_ptr: usize) {
    use crate::arch::x86_64::console::write_line;

    if start_info_ptr == 0 {
        write_line("PVH: null ptr");
        return;
    }
    let start_info = unsafe { &*(start_info_ptr as *const PvhStartInfo) };
    if start_info._magic != PVH_MAGIC {
        write_line("PVH: bad magic");
        return;
    }
    write_line("PVH: magic OK");
    if let Some(summary) = read_pvh_module_summary(start_info_ptr) {
        if let Some(window) = summary.initramfs {
            let len = window.end.saturating_sub(window.start) as usize;
            if len > 0 {
                let page = crate::kernel::vm::PAGE_SIZE as u64;
                let reserved_start = window.start & !(page - 1);
                let reserved_end = (window.end + (page - 1)) & !(page - 1);
                crate::kernel::boot::Bootstrap::install_boot_reserved_range(
                    reserved_start,
                    reserved_end,
                );
                // SAFETY: PVH module window is immutable boot-provided memory.
                let initrd_ptr = (crate::arch::platform_layout::KERNEL_BOOTSTRAP_VIRT_BASE
                    .saturating_add(window.start)) as *const u8;
                let bytes = unsafe { core::slice::from_raw_parts(initrd_ptr, len) };
                crate::kernel::boot::Bootstrap::install_boot_initrd_bytes(bytes);
            }
        }
        crate::yarm_log!(
            "YARM_BOOT_PVH_MODULES total={} initramfs_start=0x{:x} initramfs_end=0x{:x}",
            summary.module_count,
            summary.initramfs.map(|window| window.start).unwrap_or(0),
            summary.initramfs.map(|window| window.end).unwrap_or(0)
        );
    }
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
fn init_pt_allocator_from_pvh_memmap(start_info_ptr: usize) {
    let (regions, used) = collect_pvh_usable_regions(start_info_ptr);
    if used == 0 {
        return;
    }

    let default_reserved = crate::kernel::boot::Bootstrap::default_reserved_ranges_for_arch_boot();
    // Reserve contiguous AP stack backing memory so frame allocator cannot
    // reuse it after SMP bring-up.
    let ap_stack_total =
        AP_STACK_BYTES.saturating_mul(crate::arch::platform_constants::MAX_CPUS as u64);
    let ap_stack_end = AP_STACK_PHYS_BASE.saturating_add(ap_stack_total);
    let reserved = [default_reserved[0], (AP_STACK_PHYS_BASE, ap_stack_end)];
    let (sanitized, sanitized_len) =
        crate::kernel::boot::Bootstrap::apply_reserved_ranges(&regions[..used], &reserved);
    if sanitized_len > 0 {
        let _ =
            crate::kernel::frame_allocator::init_pt_frame_allocator(&sanitized[..sanitized_len]);
    }
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
fn collect_pvh_usable_regions(
    start_info_ptr: usize,
) -> (
    [crate::kernel::frame_allocator::MemoryRegion; MAX_PVH_MEMMAP_ENTRIES],
    usize,
) {
    const PAGE_SIZE_U64: u64 = crate::kernel::vm::PAGE_SIZE as u64;
    const RESERVED_LOW_EXCLUSIVE: u64 = crate::arch::platform_layout::NEXT_ANON_PHYS_BASE;
    const DIRECT_MAP_LIMIT: u64 = crate::arch::platform_layout::KERNEL_PHYS_DIRECT_MAP_BYTES;
    const MEMMAP_ENTRY_SIZE: u64 = core::mem::size_of::<PvhMemMapEntry>() as u64;
    const MEMMAP_ENTRY_ALIGN: u64 = core::mem::align_of::<PvhMemMapEntry>() as u64;

    let mut regions = [crate::kernel::frame_allocator::MemoryRegion {
        start: 0,
        len: 0,
        usable: false,
    }; MAX_PVH_MEMMAP_ENTRIES];

    if start_info_ptr == 0 {
        return (regions, 0);
    }
    let start_info = unsafe { &*(start_info_ptr as *const PvhStartInfo) };
    if start_info._magic != PVH_MAGIC
        || start_info.memmap_paddr == 0
        || start_info.memmap_entries == 0
        || !start_info.memmap_paddr.is_multiple_of(MEMMAP_ENTRY_ALIGN)
    {
        return (regions, 0);
    }
    let count = core::cmp::min(start_info.memmap_entries as usize, MAX_PVH_MEMMAP_ENTRIES);
    let Some(memmap_bytes) = (count as u64).checked_mul(MEMMAP_ENTRY_SIZE) else {
        return (regions, 0);
    };
    let Some(memmap_end) = start_info.memmap_paddr.checked_add(memmap_bytes) else {
        return (regions, 0);
    };
    if memmap_end > MAX_PVH_PHYS_EXCLUSIVE {
        return (regions, 0);
    }

    let mut used = 0usize;
    for idx in 0..count {
        let Some(entry_paddr) = start_info
            .memmap_paddr
            .checked_add((idx as u64).saturating_mul(MEMMAP_ENTRY_SIZE))
        else {
            break;
        };
        let entry = unsafe { core::ptr::read_unaligned(entry_paddr as *const PvhMemMapEntry) };
        if entry.kind != 1 || entry.size == 0 {
            continue;
        }
        let Some(raw_end) = entry.addr.checked_add(entry.size) else {
            continue;
        };
        let mut start = entry.addr;
        let end = raw_end.min(MAX_PVH_PHYS_EXCLUSIVE).min(DIRECT_MAP_LIMIT);
        if end <= RESERVED_LOW_EXCLUSIVE || start >= end {
            continue;
        }
        if start < RESERVED_LOW_EXCLUSIVE {
            start = RESERVED_LOW_EXCLUSIVE;
        }
        let aligned_start = start.div_ceil(PAGE_SIZE_U64) * PAGE_SIZE_U64;
        let aligned_end = (end / PAGE_SIZE_U64) * PAGE_SIZE_U64;
        if aligned_end <= aligned_start || used >= regions.len() {
            continue;
        }
        if regions[..used].iter().any(|existing| {
            let existing_end = existing.start.saturating_add(existing.len);
            aligned_start < existing_end && aligned_end > existing.start
        }) {
            continue;
        }
        regions[used] = crate::kernel::frame_allocator::MemoryRegion {
            start: aligned_start,
            len: aligned_end - aligned_start,
            usable: true,
        };
        used += 1;
    }
    (regions, used)
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
static PREPARED_PVH_BOOT_MEMMAP_LEN: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
static mut PREPARED_PVH_BOOT_MEMMAP: [crate::kernel::frame_allocator::MemoryRegion;
    MAX_PVH_MEMMAP_ENTRIES] = [crate::kernel::frame_allocator::MemoryRegion {
    start: 0,
    len: 0,
    usable: false,
}; MAX_PVH_MEMMAP_ENTRIES];

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
fn store_prepared_boot_memory_map(regions: &[crate::kernel::frame_allocator::MemoryRegion]) {
    let count = core::cmp::min(regions.len(), MAX_PVH_MEMMAP_ENTRIES);
    unsafe {
        PREPARED_PVH_BOOT_MEMMAP[..count].copy_from_slice(&regions[..count]);
    }
    PREPARED_PVH_BOOT_MEMMAP_LEN.store(count, core::sync::atomic::Ordering::Release);
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
fn debug_uart_marker(byte: u8) {
    unsafe {
        core::arch::asm!(
            "2:",
            "in al, dx",
            "test al, 0x20",
            "jz 2b",
            in("dx") 0x3FDu16,
            lateout("al") _,
            options(nomem, nostack)
        );
        core::arch::asm!(
            "out dx, al",
            in("dx") 0x3F8u16,
            in("al") byte,
            options(nomem, nostack)
        );
    }
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
pub fn run_with_prepared_kernel(run: fn(crate::runtime::BootExclusive)) {
    use crate::kernel::boot::Bootstrap;

    // Descriptor tables are scaffolded during prepare_arch_boot() before run_kernel_boot().
    // Keep the run path free from additional serial-marker calls so boot remains deterministic.
    let prepared_len = PREPARED_PVH_BOOT_MEMMAP_LEN.load(core::sync::atomic::Ordering::Acquire);
    crate::arch::x86_64::console::write_line("KI0");
    let mut boot = if prepared_len > 0 {
        let boot_regions = unsafe { &PREPARED_PVH_BOOT_MEMMAP[..prepared_len] };
        let reserved_ranges = Bootstrap::default_reserved_ranges_for_arch_boot();
        Bootstrap::init_shared_static_with_boot_memory_map(
            Bootstrap::default_capacity_profile(),
            boot_regions,
            &reserved_ranges,
        )
        .expect("kernel init with pvh memmap")
    } else {
        Bootstrap::init_shared_static().expect("kernel init")
    };
    crate::arch::x86_64::console::write_line("KI1");
    crate::yarm_log!("YARM_BOOT_INIT_READY prepared_pvh_regions={}", prepared_len);
    // BLR1: `boot` is the exclusive owner of the kernel state until the first user entry
    // publishes it. The trap-entry target is installed now (before STI) but every trap entry
    // refuses to use it before publication. The BSP LAPIC timer is NOT armed here (BT2 fix):
    // `start_bsp_periodic_timer` arms it, inside the boot CPU's interrupt exclusion, so no timer
    // ISR is admitted before publication. The secondaries started below park in their pure-asm
    // idle loop and touch no kernel state until their first dispatch request, which is sent only
    // at publication (`release_deferred_ap_dispatch_at_publication`).
    crate::arch::x86_64::descriptor_tables::install_trap_shared_kernel(
        boot.shared_for_trap_installation(),
    );
    let kernel = boot.state();
    crate::yarm_log!("YARM_LOCK_SPLIT_STAGE2N_INSTALLED arch=x86_64 shared=1 raw=0");
    crate::arch::irq_guard::configure_external_irq_controller_from_platform_layout();
    crate::yarm_log!("YARM_SMP_LAPIC_READY source=platform_layout");
    let started_secondary = crate::arch::x86_64::smp::start_secondary_cpus(kernel).unwrap_or(0);
    crate::yarm_log!(
        "YARM_SMP_STARTUP started_secondary={} online_cpus={} present_cpus={}",
        started_secondary,
        kernel.online_cpu_count(),
        kernel.present_cpu_count()
    );
    crate::yarm_log!("YARM_BOOT_STAGE post_smp_startup");
    // BT2: timer is NOT armed here; armed after bootstrap in start_bsp_periodic_timer().
    crate::arch::x86_64::irq::enable_interrupts_for_boot();
    debug_uart_marker(b'J');
    crate::yarm_log!("YARM_BOOT_STAGE pre_boot_ok");
    // Stage 200C2C2C-R2C: one-shot boot-instance identifier (see `emit_boot_instance_nonce`).
    crate::kernel::boot::emit_boot_instance_nonce("x86_64");
    crate::yarm_log!(
        "YARM_BOOT_OK present_cpus={} present_bitmap=0x{:x} online_cpus={}",
        kernel.present_cpu_count(),
        kernel.present_cpu_bitmap(),
        kernel.online_cpu_count()
    );
    crate::yarm_log!("YARM_BOOT_STAGE pre_scheduler_bootstrap");
    run(boot);
}

#[cfg(any(feature = "hosted-dev", not(target_arch = "x86_64")))]
pub fn run_with_prepared_kernel(run: fn(crate::runtime::BootExclusive)) {
    use crate::kernel::boot::Bootstrap;
    // BLR1: the hosted boot owns its state through the same exclusive token as the freestanding
    // ports, so there is one construction and one publication path.
    let mut boot = Bootstrap::init_shared_static().expect("kernel init");
    let kernel = boot.state();
    // Stage 200C2C2C-R2C: one-shot boot-instance identifier (see `emit_boot_instance_nonce`).
    crate::kernel::boot::emit_boot_instance_nonce("x86_64");
    crate::yarm_log!(
        "YARM_BOOT_OK present_cpus={} present_bitmap=0x{:x} online_cpus={}",
        kernel.present_cpu_count(),
        kernel.present_cpu_bitmap(),
        kernel.online_cpu_count()
    );
    run(boot);
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
pub fn prepare_arch_boot(start_info_ptr: usize) {
    // AP-SCHED4 §A2: before anything can ask which CPU is executing.
    crate::arch::x86_64::descriptor_tables::bind_bootstrap_cpu();
    crate::arch::x86_64::descriptor_tables::ensure_boot_descriptor_tables_scaffolded();
    crate::arch::x86_64::console::write_line("KM0");
    crate::arch::x86_64::console::write_line("KM1");
    log_pvh_boot_metadata(start_info_ptr);
    capture_pvh_command_line(start_info_ptr);
    // AP-SCHED4 §B: the processors to admit, from the MADT the RSDP above names; staged as the
    // scheduler's present set before the kernel state is built.
    crate::arch::x86_64::smp::plan_cpus_from_firmware();
    crate::arch::x86_64::console::write_line("KM2");
    let (regions, used) = collect_pvh_usable_regions(start_info_ptr);
    store_prepared_boot_memory_map(&regions[..used]);
    init_pt_allocator_from_pvh_memmap(start_info_ptr);
    crate::arch::x86_64::console::write_line("KM3");
}

#[cfg(any(feature = "hosted-dev", not(target_arch = "x86_64")))]
pub fn prepare_arch_boot(_start_info_ptr: usize) {}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
pub fn emit_panic(info: &core::panic::PanicInfo<'_>) {
    use core::fmt::Write;

    struct PanicUartWriter;
    impl Write for PanicUartWriter {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            for &byte in s.as_bytes() {
                debug_uart_marker(byte);
            }
            Ok(())
        }
    }
    let mut writer = PanicUartWriter;
    let _ = writer.write_str("PANIC ");
    if let Some(location) = info.location() {
        let _ = write!(
            writer,
            "{}:{}:{}",
            location.file(),
            location.line(),
            location.column()
        );
    } else {
        let _ = writer.write_str("<unknown>");
    }
    let _ = writer.write_str(": ");
    let _ = write!(writer, "{}", info.message());
    let _ = writer.write_str("\n");
}

#[cfg(any(feature = "hosted-dev", not(target_arch = "x86_64")))]
pub fn emit_panic(_info: &core::panic::PanicInfo<'_>) {}
