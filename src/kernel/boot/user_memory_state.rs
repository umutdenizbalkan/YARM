// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

use super::{KernelError, KernelState};
use crate::kernel::ipc::Message;
use crate::kernel::vm::{Asid, VirtAddr, VmError};

/// How often an all-or-nothing copy-out judges its pages. One round per copy-on-write page is
/// ordinary. Each further round needs another thread of the same process to fork, or to change the
/// page, inside the few microseconds of one private copy, so this bound is not a wait.
pub(super) const COPY_OUT_ATTEMPTS: usize = 16;

impl KernelState {
    #[cfg(feature = "hosted-dev")]
    fn write_user_byte(&mut self, asid: Asid, va: VirtAddr, value: u8) -> Result<(), KernelError> {
        self.with_memory_state_mut(|memory| {
            memory.user_memory.insert((asid.0, va.0), value);
        });
        Ok(())
    }

    #[cfg(not(feature = "hosted-dev"))]
    fn write_user_byte(
        &mut self,
        _asid: Asid,
        _va: VirtAddr,
        value: u8,
    ) -> Result<(), KernelError> {
        let ptr = Self::phys_to_direct_map_ptr(_va.0).ok_or(KernelError::UserMemoryFault)?;
        unsafe {
            core::ptr::write_volatile(ptr, value);
        }
        Ok(())
    }

    #[cfg(feature = "hosted-dev")]
    fn read_user_byte(&self, asid: Asid, va: VirtAddr) -> Result<u8, KernelError> {
        self.with_memory_state(|memory| {
            memory
                .user_memory
                .get(&(asid.0, va.0))
                .copied()
                .ok_or(KernelError::UserMemoryFault)
        })
    }

    #[cfg(not(feature = "hosted-dev"))]
    fn read_user_byte(&self, _asid: Asid, va: VirtAddr) -> Result<u8, KernelError> {
        let ptr = Self::phys_to_direct_map_ptr(va.0).ok_or(KernelError::UserMemoryFault)?;
        Ok(unsafe { core::ptr::read_volatile(ptr) })
    }

    #[cfg(not(feature = "hosted-dev"))]
    pub(crate) fn phys_to_direct_map_ptr(phys: u64) -> Option<*mut u8> {
        if phys >= crate::arch::platform_layout::KERNEL_PHYS_DIRECT_MAP_BYTES {
            return None;
        }
        #[cfg(target_arch = "x86_64")]
        {
            let virt =
                crate::arch::platform_layout::KERNEL_BOOTSTRAP_VIRT_BASE.checked_add(phys)?;
            Some(virt as usize as *mut u8)
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        {
            // Early non-hosted AArch64/RISC-V bootstrap uses identity-mapped
            // lower memory in TTBR0/SATP, so physical addresses are directly
            // accessible as kernel virtual addresses in this phase.
            Some(phys as usize as *mut u8)
        }
        #[cfg(not(any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64"
        )))]
        {
            let virt =
                crate::arch::platform_layout::KERNEL_BOOTSTRAP_VIRT_BASE.checked_add(phys)?;
            Some(virt as usize as *mut u8)
        }
    }

    /// Copy a byte range into a user address space.
    /// Body: [`super::vm_image_locked::copy_to_user_locked`].
    pub fn copy_to_user(
        &mut self,
        asid: Asid,
        va: VirtAddr,
        bytes: &[u8],
    ) -> Result<(), KernelError> {
        self.with_vm_then_memory_mut(|vm, memory| {
            super::vm_image_locked::copy_to_user_locked(vm, memory, asid, va, bytes)
        })
    }

    /// SCHED-TIME-FOUNDATION1 B — [`Self::copy_to_user`] that writes NOTHING unless every byte
    /// of the range is writable by the user, so a fault never leaves a torn value behind.
    ///
    /// VM-COPYOUT1: the broad twin of [`crate::runtime::SharedKernel::copy_out_all_or_nothing_split`],
    /// with the same judgement and the same single-hold write. The private copy is the broad COW
    /// owner's. Production answers NR 18 on the split route.
    pub(crate) fn copy_to_user_all_or_nothing(
        &mut self,
        asid: Asid,
        va: VirtAddr,
        bytes: &[u8],
    ) -> Result<(), KernelError> {
        for _ in 0..COPY_OUT_ATTEMPTS {
            let shared = self.with_vm_then_memory_mut(|vm, memory| {
                super::vm_image_locked::write_user_all_or_nothing_locked(
                    vm, memory, asid, va, bytes,
                )
            })?;
            let Some(page) = shared else {
                return Ok(());
            };
            self.try_handle_cow_fault(asid, page)?;
        }
        Err(KernelError::WouldBlock)
    }

    pub fn copy_from_user(
        &self,
        asid: Asid,
        va: VirtAddr,
        len: usize,
    ) -> Result<[u8; Message::MAX_PAYLOAD], KernelError> {
        if len > Message::MAX_PAYLOAD {
            return Err(KernelError::UserMemoryFault);
        }

        let mut out = [0u8; Message::MAX_PAYLOAD];
        for (i, slot) in out.iter_mut().take(len).enumerate() {
            let addr = va.0 as usize + i;
            let phys = self.validate_user_access_for_asid(asid, addr, false)?;
            *slot = self.read_user_byte(asid, VirtAddr(phys))?;
        }
        Ok(out)
    }

    pub fn write_user_memory(
        &mut self,
        tid: u64,
        ptr: usize,
        data: &[u8],
    ) -> Result<(), KernelError> {
        let asid = self.task_asid(tid).ok_or(KernelError::UserMemoryFault)?;
        self.copy_to_user(asid, VirtAddr(ptr as u64), data)
    }

    pub fn read_user_memory(
        &self,
        tid: u64,
        ptr: usize,
        len: usize,
    ) -> Result<[u8; Message::MAX_PAYLOAD], KernelError> {
        let asid = self.task_asid(tid).ok_or(KernelError::UserMemoryFault)?;
        self.copy_from_user(asid, VirtAddr(ptr as u64), len)
    }

    #[cfg(test)]
    pub fn read_user_memory_for_asid(
        &self,
        asid: Asid,
        ptr: usize,
        len: usize,
    ) -> Result<[u8; Message::MAX_PAYLOAD], KernelError> {
        self.copy_from_user(asid, VirtAddr(ptr as u64), len)
    }

    #[cfg(test)]
    pub fn write_user_memory_for_asid(
        &mut self,
        asid: Asid,
        ptr: usize,
        data: &[u8],
    ) -> Result<(), KernelError> {
        self.copy_to_user(asid, VirtAddr(ptr as u64), data)
    }

    #[cfg(any(
        feature = "hosted-dev",
        not(any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64"
        ))
    ))]
    fn validate_user_access_for_asid(
        &self,
        asid: Asid,
        va: usize,
        need_write: bool,
    ) -> Result<u64, KernelError> {
        let page_base = va & !(crate::kernel::vm::PAGE_SIZE - 1usize);
        let page_off = (va - page_base) as u64;
        self.with_user_spaces(|spaces| {
            let aspace = spaces
                .get(asid)
                .ok_or(KernelError::Vm(VmError::InvalidAsid))?;
            let mapping = aspace
                .resolve(VirtAddr(page_base as u64))
                .ok_or(KernelError::UserMemoryFault)?;
            if !mapping.flags.user || !mapping.flags.read || (need_write && !mapping.flags.write) {
                return Err(KernelError::UserMemoryFault);
            }
            mapping
                .phys
                .0
                .checked_add(page_off)
                .ok_or(KernelError::UserMemoryFault)
        })
    }

    #[cfg(all(
        not(feature = "hosted-dev"),
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64"
        )
    ))]
    fn validate_user_access_for_asid(
        &self,
        asid: Asid,
        va: usize,
        need_write: bool,
    ) -> Result<u64, KernelError> {
        if cfg!(all(not(feature = "hosted-dev"), feature = "trace_boot_vm")) {
            crate::yarm_log!(
                "VALIDATE asid={} va=0x{:x} need_write={}",
                asid.0,
                va,
                need_write
            );
        }
        let page_base = va & !(crate::kernel::vm::PAGE_SIZE - 1usize);
        let page_off = (va - page_base) as u64;
        let (user_space_exists, shadow_mapping_present) = self.with_user_spaces(|spaces| {
            let exists = spaces.get(asid).is_some();
            let shadow = spaces
                .get(asid)
                .and_then(|aspace| aspace.resolve(VirtAddr(page_base as u64)))
                .is_some();
            (exists, shadow)
        });
        if cfg!(all(not(feature = "hosted-dev"), feature = "trace_boot_vm")) {
            crate::yarm_log!("ASID_EXISTS={}", user_space_exists);
        }
        if !user_space_exists {
            return Err(KernelError::Vm(VmError::InvalidAsid));
        }
        let pte_result =
            crate::arch::selected_isa::page_table::resolve_page(asid, VirtAddr(page_base as u64));
        if cfg!(all(not(feature = "hosted-dev"), feature = "trace_boot_vm")) {
            crate::yarm_log!(
                "VALIDATE_PAGE asid={} page_va=0x{:x} shadow_present={} resolve_ok={}",
                asid.0,
                page_base,
                shadow_mapping_present,
                pte_result.is_some()
            );
        }
        let pte = pte_result.ok_or(KernelError::UserMemoryFault)?;
        if !Self::pte_allows_user_access(pte, need_write) {
            if cfg!(all(not(feature = "hosted-dev"), feature = "trace_boot_vm")) {
                crate::yarm_log!(
                    "VALIDATE_PERM_FAIL asid={} page_va=0x{:x} pte=0x{:x}",
                    asid.0,
                    page_base,
                    pte.0
                );
            }
            return Err(KernelError::UserMemoryFault);
        }
        let resolved_phys = pte
            .addr()
            .checked_add(page_off)
            .ok_or(KernelError::UserMemoryFault)?;
        if cfg!(all(not(feature = "hosted-dev"), feature = "trace_boot_vm")) {
            crate::yarm_log!(
                "VALIDATE_OK asid={} page_va=0x{:x} page_off=0x{:x} phys=0x{:x}",
                asid.0,
                page_base,
                page_off,
                resolved_phys
            );
        }
        Ok(resolved_phys)
    }

    #[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
    pub(crate) fn pte_allows_user_access(
        pte: crate::arch::selected_isa::page_table::PageTableEntry,
        need_write: bool,
    ) -> bool {
        let user = (pte.0 & crate::arch::selected_isa::page_table::PageTableEntry::USER) != 0;
        let writable =
            (pte.0 & crate::arch::selected_isa::page_table::PageTableEntry::WRITABLE) != 0;
        user && (!need_write || writable)
    }

    #[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
    pub(crate) fn pte_allows_user_access(
        pte: crate::arch::selected_isa::page_table::PageTableEntry,
        need_write: bool,
    ) -> bool {
        let user = (pte.0 & crate::arch::selected_isa::page_table::PageTableEntry::USER) != 0;
        let read_only =
            (pte.0 & crate::arch::selected_isa::page_table::PageTableEntry::READ_ONLY) != 0;
        user && (!need_write || !read_only)
    }

    #[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
    pub(crate) fn pte_allows_user_access(
        pte: crate::arch::selected_isa::page_table::PageTableEntry,
        need_write: bool,
    ) -> bool {
        let user = (pte.0 & crate::arch::selected_isa::page_table::PageTableEntry::USER) != 0;
        let readable = (pte.0 & crate::arch::selected_isa::page_table::PageTableEntry::READ) != 0;
        let writable = (pte.0 & crate::arch::selected_isa::page_table::PageTableEntry::WRITE) != 0;
        user && readable && (!need_write || writable)
    }

    /// Stage 188B: validate that `[user_ptr, user_ptr+len)` is user-readable and
    /// writable in `asid`, WITHOUT copying — a read-only page-table walk, one
    /// probe per 4 KiB page boundary crossed. Returns the same
    /// `UserMemoryFault` / `InvalidAsid` a subsequent `copy_to_user` would raise
    /// for the same range (identical `validate_user_access_for_asid` checks).
    ///
    /// Used by the blocked-waiter plain-delivery producer to pre-validate the
    /// waiter's buffers under the broad borrow so the deferred post-boundary copy
    /// (Stage 186E seam) is infallible on the supported single-CPU config (nothing
    /// runs between the producer and the trap-entry drain to change the mapping).
    /// This performs NO user-memory copy and takes NO `ipc_state_lock`.
    pub(crate) fn validate_user_range_writable_for_asid(
        &self,
        asid: Asid,
        user_ptr: usize,
        len: usize,
    ) -> Result<(), KernelError> {
        // 199G-C4 §3: the walk itself is shared with the off-lock mirror below; only the leaf
        // page check differs (broad `&self` here, rank-5 seam there).
        walk_user_range_by_page(user_ptr, len, |probe| {
            self.validate_user_access_for_asid(asid, probe, true)
                .map(|_| ())
        })
    }

    pub fn copy_to_current_user(
        &mut self,
        user_ptr: usize,
        bytes: &[u8],
    ) -> Result<(), KernelError> {
        let tid = self.current_tid().ok_or(KernelError::TaskMissing)?;
        let asid = self.task_asid(tid).ok_or(KernelError::UserMemoryFault)?;
        self.copy_to_user(asid, VirtAddr(user_ptr as u64), bytes)
    }

    pub fn copy_from_current_user(
        &self,
        user_ptr: usize,
        len: usize,
    ) -> Result<[u8; Message::MAX_PAYLOAD], KernelError> {
        let tid = self.current_tid().ok_or(KernelError::TaskMissing)?;
        let asid = self.task_asid(tid).ok_or(KernelError::UserMemoryFault)?;
        self.copy_from_user(asid, VirtAddr(user_ptr as u64), len)
    }

    /// Copy a kernel slice into an arbitrary task's virtual address space.
    ///
    /// Uses one page-table walk per 4 KiB page boundary crossed, then a bulk
    /// copy for each aligned chunk — avoids per-byte overhead for large buffers.
    ///
    /// Phase 2B temporary bridge: used by initramfs_srv to copy CPIO data into
    /// PM's transfer buffer.  Replace with page-cap grant in Phase 3.
    pub fn copy_slice_to_task(
        &mut self,
        target_tid: u64,
        user_ptr: usize,
        src: &[u8],
    ) -> Result<(), KernelError> {
        let asid = self
            .task_asid(target_tid)
            .ok_or(KernelError::UserMemoryFault)?;
        let page_size = crate::kernel::vm::PAGE_SIZE;
        let len = src.len();
        let mut done = 0usize;
        while done < len {
            let va_addr = user_ptr + done;
            let offset_in_page = va_addr & (page_size - 1);
            let bytes_in_page = page_size - offset_in_page;
            let chunk = (len - done).min(bytes_in_page);
            let phys = self.validate_user_access_for_asid(asid, va_addr, true)?;
            #[cfg(not(feature = "hosted-dev"))]
            {
                let dst_ptr =
                    Self::phys_to_direct_map_ptr(phys).ok_or(KernelError::UserMemoryFault)?;
                // SAFETY: phys validated above; chunk ≤ remaining bytes in that page.
                unsafe {
                    core::ptr::copy_nonoverlapping(src[done..].as_ptr(), dst_ptr, chunk);
                }
            }
            #[cfg(feature = "hosted-dev")]
            {
                for i in 0..chunk {
                    self.write_user_byte(asid, VirtAddr(phys + i as u64), src[done + i])?;
                }
            }
            done += chunk;
        }
        Ok(())
    }

    /// Copy a kernel slice into the current user task's virtual address space.
    ///
    /// Uses one page-table walk per 4 KiB page boundary crossed, then a bulk
    /// copy for each aligned chunk — avoids per-byte `validate_user_access_for_asid`
    /// overhead for large buffers (e.g. ELF images).
    pub fn copy_to_current_user_from_slice(
        &mut self,
        user_ptr: usize,
        src: &[u8],
    ) -> Result<(), KernelError> {
        let tid = self.current_tid().ok_or(KernelError::TaskMissing)?;
        let asid = self.task_asid(tid).ok_or(KernelError::UserMemoryFault)?;
        let page_size = crate::kernel::vm::PAGE_SIZE;
        let len = src.len();
        let mut done = 0usize;
        while done < len {
            let va_addr = user_ptr + done;
            let offset_in_page = va_addr & (page_size - 1);
            let bytes_in_page = page_size - offset_in_page;
            let chunk = (len - done).min(bytes_in_page);
            // One page-table walk per page boundary.
            let phys = self.validate_user_access_for_asid(asid, va_addr, true)?;
            #[cfg(not(feature = "hosted-dev"))]
            {
                let dst_ptr =
                    Self::phys_to_direct_map_ptr(phys).ok_or(KernelError::UserMemoryFault)?;
                // SAFETY: phys validated above; chunk ≤ remaining bytes in that page;
                // src slice has at least `len` bytes.
                unsafe {
                    core::ptr::copy_nonoverlapping(src[done..].as_ptr(), dst_ptr, chunk);
                }
            }
            #[cfg(feature = "hosted-dev")]
            {
                for i in 0..chunk {
                    self.write_user_byte(asid, VirtAddr(phys + i as u64), src[done + i])?;
                }
            }
            done += chunk;
        }
        Ok(())
    }

    /// Copy an arbitrary-length slice from the current user task's virtual address space.
    ///
    /// Uses one page-table walk per 4 KiB page boundary crossed, then a bulk
    /// copy for each aligned chunk — avoids per-byte `validate_user_access_for_asid`
    /// overhead for large buffers (e.g. ELF images).
    pub fn copy_from_current_user_into_slice(
        &self,
        user_ptr: usize,
        len: usize,
        out: &mut [u8],
    ) -> Result<(), KernelError> {
        if out.len() < len {
            return Err(KernelError::UserMemoryFault);
        }
        let tid = self.current_tid().ok_or(KernelError::TaskMissing)?;
        let asid = self.task_asid(tid).ok_or(KernelError::UserMemoryFault)?;
        let page_size = crate::kernel::vm::PAGE_SIZE;
        let mut done = 0usize;
        while done < len {
            let va_addr = user_ptr + done;
            let offset_in_page = va_addr & (page_size - 1);
            let bytes_in_page = page_size - offset_in_page;
            let chunk = (len - done).min(bytes_in_page);
            // One page-table walk per page boundary.
            let phys = self.validate_user_access_for_asid(asid, va_addr, false)?;
            #[cfg(not(feature = "hosted-dev"))]
            {
                let src_ptr =
                    Self::phys_to_direct_map_ptr(phys).ok_or(KernelError::UserMemoryFault)?;
                // SAFETY: phys validated above; chunk ≤ remaining bytes in that page;
                // out slice has at least `len` bytes (checked above).
                unsafe {
                    core::ptr::copy_nonoverlapping(src_ptr, out[done..].as_mut_ptr(), chunk);
                }
            }
            #[cfg(feature = "hosted-dev")]
            {
                for i in 0..chunk {
                    out[done + i] = self.read_user_byte(asid, VirtAddr(phys + i as u64))?;
                }
            }
            done += chunk;
        }
        Ok(())
    }
}

/// 199G-C4 §3 — THE page walk a "is this whole user range writable?" question performs.
///
/// One page-stepping rule — the empty range is vacuously fine, the end is computed with an
/// overflow check, each covered page is offered to `validate_page` exactly once, and stepping
/// past the address space is a `UserMemoryFault` rather than a wrap — shared by the broad
/// `KernelState` validator and its off-lock `SharedKernel` mirror. Only the leaf differs; the
/// set of pages examined, and therefore what "validated" means, cannot drift between them.
pub(crate) fn walk_user_range_by_page(
    user_ptr: usize,
    len: usize,
    mut validate_page: impl FnMut(usize) -> Result<(), KernelError>,
) -> Result<(), KernelError> {
    if len == 0 {
        return Ok(());
    }
    let page_size = crate::kernel::vm::PAGE_SIZE;
    let mut probe = user_ptr;
    let end = user_ptr
        .checked_add(len)
        .ok_or(KernelError::UserMemoryFault)?;
    while probe < end {
        validate_page(probe)?;
        // Advance to the next page boundary (or the end).
        let next_page = (probe & !(page_size - 1)).checked_add(page_size);
        probe = match next_page {
            Some(p) => p,
            None => return Err(KernelError::UserMemoryFault),
        };
    }
    Ok(())
}

// ── Stage 186E-prereq: VM/user-copy split-mut seam ─────────────────────────────
//
// Seam-based mirrors of `KernelState::copy_to_user` / `copy_from_user` /
// `validate_user_access_for_asid` that operate on `&SharedKernel` through the
// rank-5 VM seam (`with_vm_user_spaces_split_mut`) and the rank-6 memory seam
// (`with_memory_split_mut`, hosted) / direct physical map (bare-metal) ONLY.
//
// They NEVER form a broad `&mut KernelState`, and NEVER take the IPC (rank 3),
// capability (rank 4), task (rank 2), or scheduler (rank 1) locks — so a future
// IPC vertical conversion can copy user memory WITHOUT holding any of those. Like
// the legacy copy path they perform NO COW fault-in: a non-writable / unmapped
// target returns `UserMemoryFault` (byte-identical error semantics — the legacy
// `validate_user_access_for_asid` also only validates flags and never faults in).
//
// Validation status:
// - `copy_to_user_split`: M2_SEAM_LIVE_187A_RECV_BOUNDARY — live since Stage
//   187A via the queued-split recv delivery boundary (`SharedKernel::
//   complete_recv_boundary_user_copy` → recv_core boundary executors), which
//   copies payload/meta AFTER the `with_cpu` broad borrow is dropped. It is
//   never called while a broad `&mut KernelState` is live and never under
//   `ipc_state_lock`.
// - `copy_from_user_split` / `validate_user_access_for_asid_split`:
//   M2_SEAM_HELPER_ONLY — no live caller yet (future recv/send conversions).
//
// Cap-transfer materialization (`materialize_received_message_cap_routed`)
// remains a SEPARATE blocker for the `ipc_reply` conversion — the Stage 187A
// boundary makes its seam form wireable next, but it is NOT wired yet (see
// doc/KERNEL_UNLOCKING.md, Stage 187A).
impl crate::runtime::SharedKernel {
    /// Rank-5 VM-seam mirror of `KernelState::validate_user_access_for_asid`.
    /// Read-only over `user_spaces`; returns the resolved physical address or a
    /// real `UserMemoryFault` / `InvalidAsid` — never hides a fault.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn validate_user_access_for_asid_split(
        &self,
        asid: Asid,
        va: usize,
        need_write: bool,
    ) -> Result<u64, KernelError> {
        let page_base = va & !(crate::kernel::vm::PAGE_SIZE - 1usize);
        let page_off = (va - page_base) as u64;

        #[cfg(any(
            feature = "hosted-dev",
            not(any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "riscv64"
            ))
        ))]
        {
            self.with_vm_user_spaces_split_mut(|spaces| {
                let aspace = spaces
                    .get(asid)
                    .ok_or(KernelError::Vm(VmError::InvalidAsid))?;
                let mapping = aspace
                    .resolve(VirtAddr(page_base as u64))
                    .ok_or(KernelError::UserMemoryFault)?;
                if !mapping.flags.user
                    || !mapping.flags.read
                    || (need_write && !mapping.flags.write)
                {
                    return Err(KernelError::UserMemoryFault);
                }
                mapping
                    .phys
                    .0
                    .checked_add(page_off)
                    .ok_or(KernelError::UserMemoryFault)
            })
        }
        #[cfg(all(
            not(feature = "hosted-dev"),
            any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "riscv64"
            )
        ))]
        {
            // Existence check under the VM seam; the hardware PTE is the phys +
            // permission authority (same as the legacy path).
            let user_space_exists =
                self.with_vm_user_spaces_split_mut(|spaces| spaces.get(asid).is_some());
            if !user_space_exists {
                return Err(KernelError::Vm(VmError::InvalidAsid));
            }
            let pte = crate::arch::selected_isa::page_table::resolve_page(
                asid,
                VirtAddr(page_base as u64),
            )
            .ok_or(KernelError::UserMemoryFault)?;
            if !KernelState::pte_allows_user_access(pte, need_write) {
                return Err(KernelError::UserMemoryFault);
            }
            pte.addr()
                .checked_add(page_off)
                .ok_or(KernelError::UserMemoryFault)
        }
    }

    /// 199G-C4 §3 — the OFF-LOCK mirror of
    /// `KernelState::validate_user_range_writable_for_asid`.
    ///
    /// Same page walk (`walk_user_range_by_page`, the one owner), same leaf question, same
    /// errors — only the acquisition differs: the rank-5 VM seam instead of a broad `&self`.
    /// This is what lets an off-lock delivery producer pre-validate exactly the ranges the
    /// broad producer pre-validates, so a deferred copy planned off the broad lock is
    /// infallible for the same reason the broad one is.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn validate_user_range_writable_for_asid_split(
        &self,
        asid: Asid,
        user_ptr: usize,
        len: usize,
    ) -> Result<(), KernelError> {
        walk_user_range_by_page(user_ptr, len, |probe| {
            self.validate_user_access_for_asid_split(asid, probe, true)
                .map(|_| ())
        })
    }

    #[cfg(feature = "hosted-dev")]
    #[cfg_attr(not(test), allow(dead_code))]
    fn read_user_byte_split(&self, asid: Asid, va: VirtAddr) -> Result<u8, KernelError> {
        self.with_memory_split_mut(|memory| {
            memory
                .user_memory
                .get(&(asid.0, va.0))
                .copied()
                .ok_or(KernelError::UserMemoryFault)
        })
    }

    #[cfg(not(feature = "hosted-dev"))]
    #[cfg_attr(not(test), allow(dead_code))]
    fn read_user_byte_split(&self, _asid: Asid, va: VirtAddr) -> Result<u8, KernelError> {
        let ptr = KernelState::phys_to_direct_map_ptr(va.0).ok_or(KernelError::UserMemoryFault)?;
        // SAFETY: `phys_to_direct_map_ptr` bounds-checks against the direct map;
        // identical to the legacy `read_user_byte` bare-metal path.
        Ok(unsafe { core::ptr::read_volatile(ptr) })
    }

    // Stage 191C: `pub(crate)` so the `SharedKernel::copy_slice_to_user_asid_split_write`
    // seam in `runtime.rs` can use it as the hosted leaf byte-write (the bare-metal seam
    // writes the direct map directly).
    #[cfg(feature = "hosted-dev")]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn write_user_byte_split(
        &self,
        asid: Asid,
        va: VirtAddr,
        value: u8,
    ) -> Result<(), KernelError> {
        self.with_memory_split_mut(|memory| {
            memory.user_memory.insert((asid.0, va.0), value);
        });
        Ok(())
    }

    #[cfg(not(feature = "hosted-dev"))]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn write_user_byte_split(
        &self,
        _asid: Asid,
        va: VirtAddr,
        value: u8,
    ) -> Result<(), KernelError> {
        let ptr = KernelState::phys_to_direct_map_ptr(va.0).ok_or(KernelError::UserMemoryFault)?;
        // SAFETY: identical to the legacy `write_user_byte` bare-metal path.
        unsafe {
            core::ptr::write_volatile(ptr, value);
        }
        Ok(())
    }

    /// Rank-5/6-seam mirror of `KernelState::copy_from_user`. No IPC/cap/scheduler
    /// lock is taken; error semantics are identical to the legacy path.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn copy_from_user_split(
        &self,
        asid: Asid,
        va: VirtAddr,
        len: usize,
    ) -> Result<[u8; Message::MAX_PAYLOAD], KernelError> {
        if len > Message::MAX_PAYLOAD {
            return Err(KernelError::UserMemoryFault);
        }
        let mut out = [0u8; Message::MAX_PAYLOAD];
        for (i, slot) in out.iter_mut().take(len).enumerate() {
            let addr = va.0 as usize + i;
            let phys = self.validate_user_access_for_asid_split(asid, addr, false)?;
            *slot = self.read_user_byte_split(asid, VirtAddr(phys))?;
        }
        Ok(out)
    }

    /// VM-COPYOUT1 — write all of `bytes` into `tid`'s own memory at `va`, or none of them, making
    /// private any page a fork left copy-on-write. `cpu` and `tid` are the trap's.
    ///
    /// The judgement and the write are one hold of ranks 5 and 6
    /// ([`super::vm_image_locked::write_user_all_or_nothing_locked`]), and that hold is where this
    /// write is ordered against a fork. The private copy runs between two such holds with no lock
    /// held while it waits for another CPU. Whatever happens to the pages in between, the next
    /// hold judges them afresh, so a copy that was overtaken costs a round and never a byte.
    ///
    /// The ordinary case takes one hold and nothing else. On an error no byte was written; a page
    /// that was made private by then stays private, with the same bytes and the caller's
    /// capability to it, exactly as if the caller had stored to it.
    pub(crate) fn copy_out_all_or_nothing_split(
        &self,
        cpu: crate::kernel::scheduler::CpuId,
        tid: u64,
        asid: Asid,
        va: VirtAddr,
        bytes: &[u8],
    ) -> Result<(), KernelError> {
        for _ in 0..COPY_OUT_ATTEMPTS {
            #[cfg(test)]
            super::cow_hook::at(super::cow_hook::Step::BeforeWrite);
            let shared = self.with_vm_then_memory_split_mut(|vm, memory| {
                super::vm_image_locked::write_user_all_or_nothing_locked(
                    vm, memory, asid, va, bytes,
                )
            })?;
            let Some(page) = shared else {
                return Ok(());
            };
            let page = super::CowPage {
                cpu,
                tid,
                asid,
                page,
                parked: None,
            };
            let outcome = self.cow_private_copy_split(page, true);
            #[cfg(all(feature = "vm-shared2-witness", not(feature = "hosted-dev")))]
            crate::kernel::vm_shared2_witness::clock_copied(page, outcome);
            outcome.for_syscall()?;
        }
        Err(KernelError::WouldBlock)
    }

    /// Rank-5/6-seam mirror of `KernelState::copy_to_user`. No IPC/cap/scheduler
    /// lock is taken; performs NO COW fault-in (non-writable target ⇒
    /// `UserMemoryFault`, identical to the legacy path).
    ///
    /// M2_SEAM_LIVE_187A_RECV_BOUNDARY — live since Stage 187A: the queued-split
    /// recv delivery boundary copies payload/meta through this seam AFTER the
    /// `with_cpu` broad borrow is dropped (never under `ipc_state_lock`, never
    /// while a broad `&mut KernelState` is live).
    pub(crate) fn copy_to_user_split(
        &self,
        asid: Asid,
        va: VirtAddr,
        bytes: &[u8],
    ) -> Result<(), KernelError> {
        for (i, &byte) in bytes.iter().enumerate() {
            let addr = va.0 as usize + i;
            #[cfg(test)]
            super::cow_hook::byte(addr as u64);
            let phys = self.validate_user_access_for_asid_split(asid, addr, true)?;
            self.write_user_byte_split(asid, VirtAddr(phys), byte)?;
        }
        Ok(())
    }
}
