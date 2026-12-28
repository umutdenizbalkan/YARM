// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! STORAGE-TRANSPORT1 (ABI v16) — NR 13 object mode, the anonymous-mapping transaction's second
//! shape. It shares `vm_txn`'s owners, page records and compensation (`settle_rollback_shootdowns`)
//! and keeps that module's discipline: its journal is this module's ONLY allocation, reserved,
//! fallibly, before any owner call that could mutate anything
//! (`object_transaction_allocates_only_its_journal`).

use crate::kernel::boot::KernelError;
use crate::kernel::capabilities::CapId;
use crate::kernel::syscall::SyscallError;
use crate::kernel::syscall::vm_txn::*;
use crate::kernel::vm::{ForkPolicy, PAGE_SIZE, PhysAddr, VirtAddr};

/// STORAGE-TRANSPORT1 (ABI v16) — NR 13 OBJECT MODE: one zeroed, allocator-owned MemoryObject
/// for the whole range, mapped into the caller's own address space, with ONE capability the
/// caller can name.
///
/// | phase | acquisition | on failure |
/// |---|---|---|
/// | V: validate, resolve the caller's space, every page unmapped | rank 2 / rank 5 reads | nothing acquired |
/// | J: reserve the journal | none | nothing acquired |
/// | R: contiguous frames + one object, PINNED; zero the frames | rank 6; no lock for the zeroing (unreachable object) | release the unminted object (extent back to the allocator) |
/// | M: mint the one capability | rank 4 | unpin, release the unminted object |
/// | I: install every page FRESH, take the map references | ONE rank 5 → rank 6 | the acquisition restores every page it wrote; then the shootdowns, then the capability, then the pin (which reclaims the object) |
/// | S: release this transaction's pin | rank 6 | — |
///
/// All-or-nothing: every refusal before phase I leaves no frame, object, capability or mapping;
/// a phase-I refusal leaves none either once its removals are acknowledged. If an acknowledgement
/// does not arrive the object keeps its pin and capability (the delivered fail-closed quarantine,
/// see [`settle_rollback_shootdowns`]) rather than being reissued under a live translation.
///
/// Differences from the per-page transaction, all deliberate: no stack-guard rule (this is not a
/// stack), READ required and EXEC refused, at most [`VM_ANON_OBJECT_MAX_PAGES`] pages, and a
/// mapped page anywhere in the range refuses the request instead of being displaced.
///
/// Returns `(addr, map_len, cap)`.
pub(crate) fn run_vm_anon_object_transaction<O: VmMapOwners>(
    owners: &mut O,
    addr: usize,
    len: usize,
    prot: usize,
    fork_policy: ForkPolicy,
) -> Result<(usize, usize, CapId), SyscallError> {
    let args = validate_map_args(addr, len, prot)?;
    if !args.flags.read || args.flags.execute {
        return Err(SyscallError::InvalidArgs);
    }
    let pages = args.map_len / PAGE_SIZE;
    if pages == 0 || pages > VM_ANON_OBJECT_MAX_PAGES {
        return Err(SyscallError::InvalidArgs);
    }
    let tid = owners
        .caller_tid()
        .ok_or(SyscallError::from(KernelError::TaskMissing))?;
    let asid = resolve_map_target(owners, tid, MapTarget::CallerAddressSpace)?;
    for i in 0..pages {
        let virt = VirtAddr((args.addr + i * PAGE_SIZE) as u64);
        if owners
            .is_page_mapped(asid, virt)
            .map_err(SyscallError::from)?
        {
            return Err(SyscallError::InvalidArgs);
        }
    }
    owners.note(VmTxnEvent::Validated {
        asid,
        addr: args.addr,
        len: args.map_len,
    });
    let cnode = owners.caller_cnode(tid);

    // ── Phase J.
    let mut records: alloc::vec::Vec<PageRecord> = alloc::vec::Vec::new();
    if records.try_reserve_exact(pages).is_err() {
        owners.note(VmTxnEvent::RolledBack {
            reason: VmRollbackReason::JournalReserve,
            released: 0,
            retained: 0,
        });
        return Err(SyscallError::from(KernelError::MemoryObjectFull));
    }

    // ── Phase R: the extent and its one object, pinned before anything can name it.
    crate::kernel::syscall::vm::anonymous_rights_admit(args.flags).map_err(SyscallError::from)?;
    let (object_id, phys) = match owners.acquire_contiguous_object(pages, args.flags, fork_policy) {
        Ok(acquired) => acquired,
        Err(e) => {
            owners.note(VmTxnEvent::RolledBack {
                reason: VmRollbackReason::FrameAlloc,
                released: 0,
                retained: 0,
            });
            return Err(SyscallError::from(e));
        }
    };
    if !owners.pin_object(object_id) {
        owners.release_unminted_object(object_id);
        owners.note(VmTxnEvent::RolledBack {
            reason: VmRollbackReason::FrameAlloc,
            released: 1,
            retained: 0,
        });
        return Err(SyscallError::from(KernelError::MemoryObjectMissing));
    }
    // Nothing names the object yet — no capability, no page-table entry — so the frames are
    // zeroed before anything could read what a previous owner left in them. Frames that cannot be
    // cleared are never handed out.
    if !owners.zero_object_frames(phys, pages) {
        owners.unpin_object(object_id);
        owners.release_unminted_object(object_id);
        owners.note(VmTxnEvent::RolledBack {
            reason: VmRollbackReason::FrameAlloc,
            released: 1,
            retained: 0,
        });
        return Err(SyscallError::Internal);
    }
    for i in 0..pages {
        records.push(PageRecord::new(
            VirtAddr((args.addr + i * PAGE_SIZE) as u64),
            object_id,
            PhysAddr(phys.0 + (i * PAGE_SIZE) as u64),
        ));
    }
    owners.note(VmTxnEvent::FramesAcquired { count: pages });

    // ── Phase M: the one capability, before the address space is touched.
    let cap = match owners.mint_frame_cap(object_id, phys) {
        Ok(cap) => cap,
        Err(e) => {
            owners.unpin_object(object_id);
            owners.release_unminted_object(object_id);
            owners.note(VmTxnEvent::RolledBack {
                reason: VmRollbackReason::CapabilityMint,
                released: 1,
                retained: 0,
            });
            return Err(SyscallError::from(e));
        }
    };

    // ── Phase I: every page fresh, in one acquisition.
    if let Err((_failed_index, e)) = owners.install_object_fresh(asid, args.flags, &mut records) {
        let unacknowledged = settle_rollback_shootdowns(owners, asid, &mut records);
        if unacknowledged != 0 {
            // A removed translation may still be cached somewhere: keep the pin AND the
            // capability, exactly as the per-page rollback keeps them (permanent quarantine,
            // process teardown is the capability's cleanup owner).
            owners.note(VmTxnEvent::RolledBack {
                reason: VmRollbackReason::PageTableUpdate,
                released: 0,
                retained: unacknowledged,
            });
            return Err(SyscallError::from(e));
        }
        // Capability first (the pin keeps the object from being reclaimed under it), then the
        // pin, whose release reclaims the now-unreferenced object and returns its whole extent.
        let frame = ProvisionalFrame {
            object_id,
            cap,
            phys,
        };
        let mut released = 0usize;
        let mut retained = 0usize;
        if let Some(cnode) = cnode {
            match owners.release_provisional_cap(cnode, frame) {
                ProvisionalReleaseOutcome::Released => {
                    owners.account_released_cap(frame);
                    released = 1;
                }
                ProvisionalReleaseOutcome::NotOurs | ProvisionalReleaseOutcome::Derived => {
                    retained = 1;
                }
            }
        } else {
            retained = 1;
        }
        owners.unpin_object(object_id);
        owners.note(VmTxnEvent::RolledBack {
            reason: VmRollbackReason::PageTableUpdate,
            released,
            retained,
        });
        return Err(SyscallError::from(e));
    }
    owners.note(VmTxnEvent::Installed { count: pages });

    // ── Phase S: the map references now hold the object; this transaction's pin goes.
    owners.unpin_object(object_id);
    Ok((args.addr, args.map_len, cap))
}
