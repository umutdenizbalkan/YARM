// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

use crate::kernel::lock::SpinLock;

/// Maximum number of boot command-line bytes retained by the kernel.
///
/// The storage is policy-neutral and keeps arbitrary bytes; UTF-8 validation is
/// left to consumers that interpret a particular option.
pub const BOOT_COMMAND_LINE_MAX_BYTES: usize = 2048;
pub const YARM_BOOT_OPTION_MAX_KEY_BYTES: usize = 64;
pub const YARM_BOOT_OPTION_MAX_VALUE_BYTES: usize = 1024;
pub const YARM_MANIFEST_PATH_MAX_BYTES: usize = 255;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootCommandLineStatus {
    Absent,
    Captured,
    Truncated,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct BootCommandLine {
    bytes: [u8; BOOT_COMMAND_LINE_MAX_BYTES],
    len: usize,
    status: BootCommandLineStatus,
}

impl core::fmt::Debug for BootCommandLine {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("BootCommandLine")
            .field("bytes", &self.raw_cmdline())
            .field("status", &self.status)
            .finish()
    }
}

impl BootCommandLine {
    pub const fn absent() -> Self {
        Self {
            bytes: [0; BOOT_COMMAND_LINE_MAX_BYTES],
            len: 0,
            status: BootCommandLineStatus::Absent,
        }
    }

    /// Copies bytes through the first NUL, if present, into fixed-size storage.
    ///
    /// Empty input and an immediately terminating NUL are represented as absent.
    /// Inputs longer than the fixed buffer are truncated and marked accordingly.
    /// Bytes are stored losslessly; invalid UTF-8 is not rejected.
    pub fn set_raw_cmdline_from_bytes(&mut self, source: &[u8]) {
        self.bytes.fill(0);
        let nul = source.iter().position(|byte| *byte == 0);
        let source_len = nul.unwrap_or(source.len());
        self.len = core::cmp::min(source_len, BOOT_COMMAND_LINE_MAX_BYTES);
        self.bytes[..self.len].copy_from_slice(&source[..self.len]);
        self.status = if self.len == 0 {
            BootCommandLineStatus::Absent
        } else if source_len > BOOT_COMMAND_LINE_MAX_BYTES {
            BootCommandLineStatus::Truncated
        } else {
            BootCommandLineStatus::Captured
        };
    }

    pub fn raw_cmdline(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    pub const fn status(&self) -> BootCommandLineStatus {
        self.status
    }

    pub const fn cmdline_was_truncated(&self) -> bool {
        matches!(self.status, BootCommandLineStatus::Truncated)
    }

    /// Monotonic capture: copies `source` UNLESS doing so would replace an
    /// already-stored non-empty command line with an empty one, in which case
    /// the existing command line is preserved untouched.
    ///
    /// This protects the firmware-provided command line on architectures
    /// whose early-boot entry can be re-reached (e.g. RISC-V, where a
    /// pre-kernel fault could restart the payload entry): a later capture that
    /// no longer has a valid DTB pointer must never clear a command line that
    /// was already captured from a valid DTB. Returns `true` if the stored
    /// command line was (re)written, `false` if the existing value was kept.
    pub fn set_raw_cmdline_from_bytes_monotonic(&mut self, source: &[u8]) -> bool {
        let incoming_len = source
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(source.len());
        if incoming_len == 0 && self.len > 0 {
            return false;
        }
        self.set_raw_cmdline_from_bytes(source);
        true
    }
}

static BOOT_COMMAND_LINE: SpinLock<BootCommandLine> = SpinLock::new(BootCommandLine::absent());

/// Applies the YARM boot-option knobs carried by a captured command line.
///
/// Stage 108/109/120: `yarm.loglevel=` sets the console loglevel,
/// `yarm.x86_ap_rust=` flips the x86_64 AP Rust-entry gate, and
/// `yarm.d6_switch_proof=` gates the x86_64-only controlled one-shot
/// switch proof harness. Knobs are applied
/// ONLY when present and valid; otherwise production defaults are kept. The
/// `BootCommandLine` storage itself stays policy-neutral. This is the single
/// chokepoint every arch boot path routes through, so no arch boot file needs
/// to change.
fn apply_boot_option_knobs(captured: &BootCommandLine) {
    let parsed = parse_yarm_boot_options(captured.raw_cmdline());
    if let Some(level) = parsed.console_loglevel {
        crate::kernel::printk::set_console_loglevel(
            crate::kernel::printk::LogLevel::from_u8_public(level),
        );
        crate::yarm_log!("YARM_LOGLEVEL_SET level={}", level);
    }
    if let Some(enabled) = parsed.x86_ap_rust {
        #[cfg(target_arch = "x86_64")]
        {
            crate::arch::x86_64::smp::set_ap_rust_entry_enabled(enabled);
            crate::yarm_log!("YARM_X86_AP_RUST_SET enabled={}", enabled);
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = enabled;
    }
    if let Some(enabled) = parsed.d6_switch_proof {
        #[cfg(target_arch = "x86_64")]
        crate::kernel::boot::set_d6_controlled_switch_proof_enabled(enabled);
        #[cfg(not(target_arch = "x86_64"))]
        let _ = enabled;
    }
    if let Some(enabled) = parsed.d6_switch_a {
        // Stage 166 (D6-SWITCH-A): x86_64-only gate that opts a real production
        // switch into the unlocked path. Default-off; no-op on other arches.
        #[cfg(target_arch = "x86_64")]
        {
            crate::kernel::boot::set_d6_switch_a_enabled(enabled);
            if enabled {
                crate::yarm_log!("D6_SWITCH_A_ENABLED");
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = enabled;
    }
    // Stage 182 (REMOVE-FALLBACKS): the per-seam graduation SELECTOR knobs
    // (`yarm.d6_genuine`, `yarm.d2_recv_genuine`, `yarm.d2_send_genuine`) are DELETED.
    // The graduated out-of-lock dispatch seams are the only x86_64 `-smp 1` production
    // path (a compile-time gate now — see `boot::d6_genuine_enabled`), so these knobs
    // no longer select any execution path. They are still recognized ONLY to report
    // that they are obsolete + ignored (proving a stale boot line cannot re-enable the
    // old in-lock production fallback). They never toggle behavior.
    if parsed.d6_genuine.is_some() {
        crate::yarm_log!("UNLOCK_FALLBACK_KNOB_OBSOLETE knob=yarm.d6_genuine action=ignored");
    }
    if parsed.d2_recv_genuine.is_some() {
        crate::yarm_log!("UNLOCK_FALLBACK_KNOB_OBSOLETE knob=yarm.d2_recv_genuine action=ignored");
    }
    if parsed.d2_send_genuine.is_some() {
        crate::yarm_log!("UNLOCK_FALLBACK_KNOB_OBSOLETE knob=yarm.d2_send_genuine action=ignored");
    }
    if let Some(enabled) = parsed.sched_timeout {
        // Stage 171 (SCHED-TIMEOUT): arch-neutral, default-off DIAGNOSTIC gate for
        // the scheduler timeout/deadline hardening markers. Changes no scheduling
        // behavior or ABI — only emits SCHED_TIMEOUT_* / SCHED_IDLE_* markers.
        crate::kernel::boot::set_sched_timeout_enabled(enabled);
        if enabled {
            crate::yarm_log!("SCHED_TIMEOUT_ENABLED");
        }
    }
    if let Some(enabled) = parsed.vm_cow {
        // Stage 172 (VM-COW): arch-neutral, default-off DIAGNOSTIC gate for the
        // VM/COW/page-table/fork phase-boundary markers. Changes no VM behavior or
        // ABI — only emits VM_COW_* / VM_MAP_* / VM_UNMAP_* / VM_TLB_* markers.
        crate::kernel::boot::set_vm_cow_enabled(enabled);
        if enabled {
            crate::yarm_log!("VM_COW_ENABLED");
        }
    }
    if let Some(enabled) = parsed.cap_cnode {
        // Stage 173 (CAP-CNODE): arch-neutral, default-off DIAGNOSTIC gate for the
        // capability/CNode phase-boundary markers + one-shot proof. Changes no
        // cap/CNode behavior or ABI — only emits CAP_CNODE_* markers.
        crate::kernel::boot::set_cap_cnode_enabled(enabled);
        if enabled {
            crate::yarm_log!("CAP_CNODE_ENABLED");
        }
    }
    if let Some(enabled) = parsed.fault_delivery {
        // Stage 174 (FAULT-DELIVERY): arch-neutral, default-off DIAGNOSTIC gate for
        // the kernel-fault → supervisor delivery / fault-channel lifecycle markers +
        // one-shot proof. Changes no fault/IPC behavior or ABI — only emits
        // FAULT_DELIVERY_* markers.
        crate::kernel::boot::set_fault_delivery_enabled(enabled);
        if enabled {
            crate::yarm_log!("FAULT_DELIVERY_ENABLED");
        }
    }
    if let Some(enabled) = parsed.spawn_lifecycle {
        // Stage 175 (SPAWN-LIFECYCLE): arch-neutral, default-off DIAGNOSTIC gate for
        // the spawn / image-loading / lifecycle-metadata markers + one-shot proof.
        // Changes no spawn/PM behavior or ABI — only emits SPAWN_LIFECYCLE_* markers.
        crate::kernel::boot::set_spawn_lifecycle_enabled(enabled);
        if enabled {
            crate::yarm_log!("SPAWN_LIFECYCLE_ENABLED");
        }
    }
    if let Some(enabled) = parsed.global_state {
        // Stage 176 (GLOBAL-STATE): arch-neutral, default-off DIAGNOSTIC gate for the
        // remaining direct global-KernelState mutation audit + lock-rank markers +
        // one-shot audit. Changes no state/ABI behavior — only emits GLOBAL_STATE_*.
        crate::kernel::boot::set_global_state_enabled(enabled);
        if enabled {
            crate::yarm_log!("GLOBAL_STATE_ENABLED");
        }
    }
    if let Some(enabled) = parsed.smp_ready {
        // Stage 177 (SMP-READY): arch-neutral, default-off DIAGNOSTIC gate for the
        // x86_64 SMP-readiness audit markers + one-shot audit. Changes no state/ABI/
        // SMP behavior (APs stay out of the production scheduler) — only emits
        // SMP_READY_* markers.
        crate::kernel::boot::set_smp_ready_enabled(enabled);
        if enabled {
            crate::yarm_log!("SMP_READY_ENABLED");
        }
    }
    if let Some(enabled) = parsed.cross_arch_d6 {
        // Stage 178 (CROSS-ARCH-D6): arch-neutral, default-off DIAGNOSTIC gate for the
        // AArch64/RISC-V D6 restore-path audit markers + one-shot audit. Changes no
        // state/ABI/dispatch behavior and live-wires no cross-arch D6 restore — only
        // emits CROSS_ARCH_D6_* markers.
        crate::kernel::boot::set_cross_arch_d6_enabled(enabled);
        if enabled {
            crate::yarm_log!("CROSS_ARCH_D6_ENABLED");
        }
    }
    if let Some(enabled) = parsed.d3_full {
        // Stage 179 (D3-FULL): arch-neutral, default-off gate for the D3 VM
        // anon-map/unmap two-phase markers + one-shot self-contained proof. Changes
        // no production VM ABI and claims no real SMP shootdown — only emits D3_*.
        crate::kernel::boot::set_d3_full_enabled(enabled);
        if enabled {
            crate::yarm_log!("D3_FULL_ENABLED");
        }
    }
    // Stage 182 (REMOVE-FALLBACKS): the `yarm.unlock_graduated` umbrella knob is DELETED,
    // including its `=0` EMERGENCY OPT-OUT that forced the old global-lock production
    // path. Graduation is no longer a runtime toggle — `boot::d6_genuine_enabled()` is a
    // compile-time constant (graduated on x86_64 unless a D6-switch diagnostic owns the
    // path; in-lock only on other arches / SMP>1 via the eligibility guard). The knob is
    // recognized ONLY to report it is obsolete + ignored; it can never re-enable the
    // fallback. (No `set_*` calls: the seam gates have no setter anymore.)
    if parsed.unlock_graduated.is_some() {
        crate::yarm_log!("UNLOCK_FALLBACK_KNOB_OBSOLETE knob=yarm.unlock_graduated action=ignored");
    }
    if let Some(enabled) = parsed.ipc_recv_proof {
        // Arch-neutral: the exercise drives the same recv-v2 delivery markers on
        // every arch (the AArch64 queued-split gap is the motivating case).
        crate::kernel::boot::set_ipc_recv_oracle_proof_enabled(enabled);
        crate::yarm_log!("YARM_IPC_RECV_PROOF_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.ipc_recv_proof_sender_wake {
        // Stage 163 sub-knob: only meaningful in combination with the base proof
        // knob above; gates the sender-wake coordination hook + workload.
        crate::kernel::boot::set_ipc_recv_proof_sender_wake_enabled(enabled);
        crate::yarm_log!("YARM_IPC_RECV_PROOF_SENDER_WAKE_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.ipc_send_plain_oracle {
        // Stage 193B sub-knob: only meaningful with the base proof knob above;
        // gates the receiver-blocked coordination hook + IpcSend-plain live oracle.
        crate::kernel::boot::set_ipc_send_plain_oracle_enabled(enabled);
        crate::yarm_log!("YARM_IPC_SEND_PLAIN_ORACLE_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.ipc_send_cap_oracle {
        // Stage 193C sub-knob: only meaningful with the base proof knob above;
        // gates the receiver-blocked coordination hook + IpcSend ordinary-cap oracle.
        crate::kernel::boot::set_ipc_send_cap_oracle_enabled(enabled);
        crate::yarm_log!("YARM_IPC_SEND_CAP_ORACLE_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.ipc_send_reply_cap_oracle {
        // Stage 193D sub-knob: only meaningful with the base proof knob above;
        // gates the receiver-blocked coordination hook + IpcSend reply-cap oracle.
        crate::kernel::boot::set_ipc_send_reply_cap_oracle_enabled(enabled);
        crate::yarm_log!("YARM_IPC_SEND_REPLY_CAP_ORACLE_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.ipc_send_enqueue_oracle {
        // Stage 193E sub-knob: only meaningful with the base proof knob above;
        // gates the IpcSend plain no-waiter enqueue live oracle workload.
        crate::kernel::boot::set_ipc_send_enqueue_oracle_enabled(enabled);
        crate::yarm_log!("YARM_IPC_SEND_ENQUEUE_ORACLE_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.ipc_send_cap_enqueue_oracle {
        // Stage 193F sub-knob: only meaningful with the base proof knob above;
        // gates the IpcSend ordinary-cap no-waiter enqueue live oracle workload.
        crate::kernel::boot::set_ipc_send_cap_enqueue_oracle_enabled(enabled);
        crate::yarm_log!("YARM_IPC_SEND_CAP_ENQUEUE_ORACLE_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.aarch64_futex_wake_oracle {
        // Stage 195C: default-off AArch64 FutexWake live oracle knob (independent of the
        // IPC proof knob). Signals init to run the parent/child FutexWake oracle.
        crate::kernel::boot::set_aarch64_futex_wake_oracle_enabled(enabled);
        crate::yarm_log!("YARM_AARCH64_FUTEX_WAKE_ORACLE_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.aarch64_futex_wait_oracle {
        // Stage 195E/195F: default-off AArch64 FutexWait queue-advancing SWITCH oracle WORKLOAD
        // knob. The retirement MECHANISM is default-on as of 195F; this knob only signals init
        // (slot 5 = 2, via the retire flag as discriminator) to run the two-task parent/child
        // flow that proves the switch outcome + drain markers.
        crate::kernel::boot::set_aarch64_futex_wait_retire_enabled(enabled);
        crate::kernel::boot::set_aarch64_futex_wake_oracle_enabled(enabled);
        crate::yarm_log!("YARM_AARCH64_FUTEX_WAIT_ORACLE_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.aarch64_futex_wait_idle_oracle {
        // Stage 195F: default-off AArch64 FutexWait NO-INCOMING idle-oracle WORKLOAD knob.
        // Signals init (slot 5 = 3) to enter a final FutexWait with no other runnable user task,
        // so the default-on post-lock drain takes the Idle outcome and enters the BSP idle loop.
        crate::kernel::boot::set_aarch64_futex_wait_idle_oracle_enabled(enabled);
        crate::yarm_log!(
            "YARM_AARCH64_FUTEX_WAIT_IDLE_ORACLE_SET enabled={}",
            enabled
        );
    }
    if let Some(enabled) = parsed.aarch64_yield_oracle {
        // Stage 195G: default-off AArch64 Yield TWO-TASK oracle WORKLOAD knob (slot 5 = 4). The
        // Yield retirement MECHANISM is default-on; this knob only selects the two-task workload.
        crate::kernel::boot::set_aarch64_yield_oracle_enabled(enabled);
        crate::yarm_log!("YARM_AARCH64_YIELD_ORACLE_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.aarch64_yield_lone_oracle {
        // Stage 195G: default-off AArch64 Yield LONE-TASK oracle WORKLOAD knob (slot 5 = 5).
        crate::kernel::boot::set_aarch64_yield_lone_oracle_enabled(enabled);
        crate::yarm_log!("YARM_AARCH64_YIELD_LONE_ORACLE_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.terminal_fault_fetch_oracle {
        crate::yarm_log!("YARM_TERMINAL_FAULT_FETCH_ORACLE_SET enabled={}", enabled);
        crate::kernel::boot::set_terminal_fault_fetch_oracle_enabled(enabled);
    }
    if let Some(enabled) = parsed.terminal_fault_waiter_oracle {
        crate::yarm_log!("YARM_TERMINAL_FAULT_WAITER_ORACLE_SET enabled={}", enabled);
        crate::kernel::boot::set_terminal_fault_waiter_oracle_enabled(enabled);
    }
    if let Some(enabled) = parsed.terminal_fault_portio_oracle {
        crate::yarm_log!("YARM_TERMINAL_FAULT_PORTIO_ORACLE_SET enabled={}", enabled);
        crate::kernel::boot::set_terminal_fault_portio_oracle_enabled(enabled);
    }
    if let Some(enabled) = parsed.terminal_fault_illegal_oracle {
        crate::yarm_log!("YARM_TERMINAL_FAULT_ILLEGAL_ORACLE_SET enabled={}", enabled);
        crate::kernel::boot::set_terminal_fault_illegal_oracle_enabled(enabled);
    }
    if let Some(enabled) = parsed.aarch64_terminal_fault_oracle {
        // 199E-A64CALL: default-off AArch64 TERMINAL-FAULT oracle knob (slot 5 = 23, A64-DEPTH; it
        // was 21 until that collided with the reserved AArch64 ExitCurrentTask selector). Gives the
        // U9-FT4 terminal-PageFault witness a deliberate trigger of its own, so the default
        // profile boots its service chain clean.
        crate::kernel::boot::set_aarch64_terminal_fault_oracle_enabled(enabled);
        crate::yarm_log!("YARM_AARCH64_TERMINAL_FAULT_ORACLE_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.riscv64_post_lock_foundation_oracle {
        // Stage 196A: default-off RISC-V post-lock-drain FOUNDATION oracle knob. Arms the shared
        // trap wrapper's one-shot publish/consume drain-ordering proof; enables no retirement.
        crate::kernel::boot::set_riscv_post_lock_foundation_oracle_enabled(enabled);
        crate::yarm_log!(
            "YARM_RISCV64_POST_LOCK_FOUNDATION_ORACLE_SET enabled={}",
            enabled
        );
    }
    if let Some(enabled) = parsed.riscv64_futex_wake_oracle {
        // Stage 196C: default-off RISC-V FutexWake (NR 10) live-oracle knob. Provisions init
        // startup slot 5 so init runs the parent/child split-FutexWake proof (counts 1 then 0).
        crate::kernel::boot::set_riscv_futex_wake_oracle_enabled(enabled);
        crate::yarm_log!("YARM_RISCV64_FUTEX_WAKE_ORACLE_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.x86_64_futex_wake_oracle {
        // Stage 197A: default-off x86_64 FutexWake (NR 10) live-oracle knob. Provisions init
        // startup slot 5 so init runs the parent/child split-FutexWake proof (counts 1 then 0,
        // waiter resumes once) — closing the first-cohort matrix at 12/12 LIVE.
        crate::kernel::boot::set_x86_futex_wake_oracle_enabled(enabled);
        crate::yarm_log!("YARM_X86_64_FUTEX_WAKE_ORACLE_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.xfer2_grant_witness {
        // U9-XFER2 §4: arm the NR 30 + NR 4 grant witness. Default off, so an ordinary boot is
        // unchanged.
        crate::kernel::boot::set_xfer2_grant_witness_enabled(enabled);
        crate::yarm_log!("YARM_XFER2_GRANT_WITNESS_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.timer5_idle_return_witness {
        // U9-TIMER5 §3: arm the idle-boundary return witness. Default off, so an ordinary boot is
        // unchanged.
        crate::kernel::boot::set_timer5_idle_return_witness_enabled(enabled);
        crate::yarm_log!("YARM_TIMER5_IDLE_RETURN_WITNESS_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.ipc_displace1_witness {
        // IPC-DISPLACE1-ACCEPTANCE: arm the live competing-receiver witness. Default off.
        crate::kernel::boot::set_ipc_displace1_witness_enabled(enabled);
        crate::yarm_log!("YARM_IPC_DISPLACE1_WITNESS_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.ipc_lease1_witness {
        // IPC-LEASE1: arm the live acknowledgement-ownership witness. Default off.
        crate::kernel::boot::set_ipc_lease1_witness_enabled(enabled);
        crate::yarm_log!("YARM_IPC_LEASE1_WITNESS_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.futex_requeue_witness {
        // FUTEX-REQUEUE1: arm the live compare-and-requeue witness. Default off.
        crate::kernel::boot::set_futex_requeue_witness_enabled(enabled);
        crate::yarm_log!("YARM_FUTEX_REQUEUE_WITNESS_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.ipc_residual2_park_witness {
        // U9-IPC-RESIDUAL2 §4: arm the full-endpoint park witness. Default off.
        crate::kernel::boot::set_ipc_residual2_park_witness_enabled(enabled);
        crate::yarm_log!("YARM_IPC_RESIDUAL2_PARK_WITNESS_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.ipc_send_final_fault_witness {
        // U9-SEND-FINAL §3: arm the NR 1 source-fault witness. Default off.
        crate::kernel::boot::set_ipc_send_final_fault_witness_enabled(enabled);
        crate::yarm_log!("YARM_IPC_SEND_FINAL_FAULT_WITNESS_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.ipc_residual1_queued_cap_witness {
        // U9-IPC-RESIDUAL1 §4: arm the queued cap-bearing reply witness. Default off.
        crate::kernel::boot::set_ipc_residual1_queued_cap_witness_enabled(enabled);
        crate::yarm_log!(
            "YARM_IPC_RESIDUAL1_QUEUED_CAP_WITNESS_SET enabled={}",
            enabled
        );
    }
    if let Some(enabled) = parsed.x86_64_shared_region_direct_oracle {
        // Stage 198E3C1: default-off x86_64 DIRECT shared-region (`IpcSendSharedRegionDirect`)
        // live-oracle knob. Provisions init startup slot 5 (=2) so init runs the parent/child
        // shared-region delivery proof AND arms the shared IPC/oracle-proof knob so the direct
        // producer is live. Does NOT enable the queued class or any non-x86 architecture.
        crate::kernel::boot::set_x86_shared_region_direct_oracle_enabled(enabled);
        crate::yarm_log!(
            "YARM_X86_64_SHARED_REGION_DIRECT_ORACLE_SET enabled={}",
            enabled
        );
    }
    if let Some(enabled) = parsed.aarch64_shared_region_direct_oracle {
        // Stage 198E3C2B: default-off AArch64 DIRECT shared-region (`IpcSendSharedRegionDirect`)
        // live-oracle knob. Provisions init startup slot 5 (=6) so init runs the SAME arch-neutral
        // parent/child shared-region delivery proof AND arms the shared IPC/oracle-proof knob so the
        // direct producer is live. Does NOT enable the queued class, the x86 oracle, or RISC-V.
        crate::kernel::boot::set_aarch64_shared_region_direct_oracle_enabled(enabled);
        crate::yarm_log!(
            "YARM_AARCH64_SHARED_REGION_DIRECT_ORACLE_SET enabled={}",
            enabled
        );
    }
    if let Some(enabled) = parsed.riscv_shared_region_direct_oracle {
        // Stage 198E3C2C: default-off RISC-V DIRECT shared-region (`IpcSendSharedRegionDirect`)
        // live-oracle knob. Provisions init startup slot 5 (=7) so init runs the SAME arch-neutral
        // parent/child shared-region delivery proof AND arms the shared IPC/oracle-proof knob so the
        // direct producer is live. Does NOT enable the queued class, the x86 oracle, or the AArch64
        // oracle.
        crate::kernel::boot::set_riscv_shared_region_direct_oracle_enabled(enabled);
        crate::yarm_log!(
            "YARM_RISCV_SHARED_REGION_DIRECT_ORACLE_SET enabled={}",
            enabled
        );
    }
    if let Some(enabled) = parsed.x86_64_ipccall_direct_oracle {
        // Stage 199A2B4: default-off x86_64 DIRECT IpcCall/IpcReply live round-trip oracle knob.
        // Provisions init startup slot 5 (=3) so init runs the parent(client)/child(server) NR6
        // request + NR7 reply round trip AND arms the NR6/NR7 off-lock proof gate so both direct
        // gates go live. Does NOT enable queued calls, timeouts, notifications, or any non-x86 arch.
        crate::kernel::boot::set_x86_ipccall_direct_oracle_enabled(enabled);
        crate::yarm_log!("YARM_X86_64_IPCCALL_DIRECT_ORACLE_SET enabled={}", enabled);
    }
    // Stage 200D-0B1: DEFAULT-OFF x86_64 ExitCurrentTask live-oracle knob.
    #[cfg(feature = "x86-exit-current-task-oracle")]
    if parsed.x86_64_exit_current_task_oracle == Some(true) {
        crate::kernel::boot::set_x86_exit_oracle_enabled(true);
        crate::yarm_log!("YARM_X86_64_EXIT_CURRENT_TASK_ORACLE_SET enabled=1");
    }
    // Stage 200D-0C1: DEFAULT-OFF AArch64 ExitCurrentTask live-oracle knob.
    #[cfg(feature = "aarch64-exit-current-task-oracle")]
    if parsed.aarch64_exit_current_task_oracle == Some(true) {
        crate::kernel::boot::set_aarch64_exit_oracle_enabled(true);
        crate::yarm_log!("YARM_AARCH64_EXIT_CURRENT_TASK_ORACLE_SET enabled=1");
    }
    // Stage 200D-0D1: DEFAULT-OFF RISC-V ExitCurrentTask live-oracle knob.
    #[cfg(feature = "riscv-exit-current-task-oracle")]
    if parsed.riscv_exit_current_task_oracle == Some(true) {
        crate::kernel::boot::set_riscv_exit_oracle_enabled(true);
        crate::yarm_log!("YARM_RISCV_EXIT_CURRENT_TASK_ORACLE_SET enabled=1");
    }
    if let Some(mode) = parsed.x86_64_ipc_reply_timeout_oracle {
        // Stage 200C2A: arm the reply-timeout oracle mode (1=timeout-wins, 2=reply-wins). The slot-5
        // provisioning + registration/scan wiring are additionally feature- and arch-gated.
        crate::kernel::boot::set_x86_ipc_reply_timeout_oracle_mode(mode);
        crate::yarm_log!("YARM_X86_64_IPC_REPLY_TIMEOUT_ORACLE_SET mode={}", mode);
    }
    if let Some(mode) = parsed.riscv_ipc_reply_timeout_oracle {
        // Stage 200C2C2: arm the SAME arch-neutral reply-timeout oracle mode from the RISC-V knob.
        crate::kernel::boot::set_x86_ipc_reply_timeout_oracle_mode(mode);
        crate::yarm_log!("YARM_RISCV_IPC_REPLY_TIMEOUT_ORACLE_SET mode={}", mode);
    }
    if let Some(mode) = parsed.aarch64_ipc_reply_timeout_oracle {
        // Stage 200C2C1: arm the SAME arch-neutral reply-timeout oracle mode from the AArch64 knob.
        // The slot-5 provisioning + off-lock collector/drain wiring are additionally feature- and
        // arch-gated (aarch64-ipc-reply-timeout-oracle + target_arch = aarch64).
        crate::kernel::boot::set_x86_ipc_reply_timeout_oracle_mode(mode);
        crate::yarm_log!("YARM_AARCH64_IPC_REPLY_TIMEOUT_ORACLE_SET mode={}", mode);
    }
    if let Some(enabled) = parsed.x86_64_ipccall_direct_smp_oracle {
        // Stage 199A2D2A: default-off x86_64 SMP=2 cross-CPU DIRECT IpcCall (request-only) oracle.
        // Mutually exclusive with the SMP=1 functional selector (the setter refuses if that is on);
        // activation additionally requires QEMU_SMP>=2 and the x86-ipccall-direct-smp-oracle feature.
        crate::kernel::boot::set_x86_ipccall_direct_smp_oracle_enabled(enabled);
        crate::yarm_log!(
            "YARM_X86_64_IPCCALL_DIRECT_SMP_ORACLE_SET enabled={}",
            enabled
        );
    }
    if let Some(enabled) = parsed.x86_64_ipccall_direct_smp_recv_v2_server {
        // Stage 199A2D2C2B1: default-off sub-selector of the SMP oracle. When set, the single AP
        // workload becomes a REAL recv-v2 IPC server (request endpoint + RECEIVE cap in its own CNode
        // + payload/meta buffers) whose userspace stub issues a genuine recv-v2 syscall that blocks on
        // CPU 1 and publishes the authoritative blocked-server acknowledgement. Unset keeps the
        // Stage 199A2D2C2A Yield saved-frame proof so that seal is untouched.
        crate::kernel::boot::set_x86_ipccall_direct_smp_recv_v2_server_enabled(enabled);
        crate::yarm_log!(
            "YARM_X86_64_IPCCALL_DIRECT_SMP_RECV_V2_SERVER_SET enabled={}",
            enabled
        );
    }
    if let Some(enabled) = parsed.x86_64_ipccall_direct_smp_request {
        // Stage 199A2D2C2B2: default-off sub-selector. Implies the recv-v2 server sub-selector and
        // additionally provisions a REAL CPU-0 client that delivers ONE cross-CPU NR6 request to the
        // CPU-1 server, sends the reschedule IPI, and resumes the server's recv-v2 continuation on
        // CPU 1. Marks the cross-CPU request path active (the AP saved-frame resume takes its pending
        // flag from the real IPI). Does NOT begin NR7.
        crate::kernel::boot::set_x86_ipccall_direct_smp_request_enabled(enabled);
        crate::yarm_log!(
            "YARM_X86_64_IPCCALL_DIRECT_SMP_REQUEST_SET enabled={}",
            enabled
        );
    }
    if let Some(enabled) = parsed.x86_64_ipccall_direct_smp_reply {
        // Stage 199A2D2C2C: default-off sub-selector. Implies the request sub-selector and additionally
        // drives the REVERSE (NR7 reply) direction: the CPU-0 client blocks in recv-v2 on its reply
        // endpoint, the CPU-1 server issues a genuine NR7 with the Reply cap it read in ring 3, CPU 1
        // sends the reverse reschedule IPI to CPU 0, and CPU 0's saved-frame resume validates the reply.
        crate::kernel::boot::set_x86_ipccall_direct_smp_reply_enabled(enabled);
        crate::yarm_log!(
            "YARM_X86_64_IPCCALL_DIRECT_SMP_REPLY_SET enabled={}",
            enabled
        );
    }
    if let Some(enabled) = parsed.x86_64_smp1_witness {
        #[cfg(all(
            feature = "x86-smp1-witness",
            not(feature = "hosted-dev"),
            target_arch = "x86_64"
        ))]
        crate::arch::x86_64::smp1_witness::set_enabled(enabled);
        crate::yarm_log!("YARM_X86_64_SMP1_WITNESS_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.x86_64_vmi2_witness {
        #[cfg(all(
            feature = "x86-vmi2-witness",
            not(feature = "hosted-dev"),
            target_arch = "x86_64"
        ))]
        crate::arch::x86_64::vmi2_witness::set_enabled(enabled);
        crate::yarm_log!("YARM_X86_64_VMI2_WITNESS_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.x86_64_overtaken_witness {
        #[cfg(all(
            feature = "x86-overtaken-witness",
            not(feature = "hosted-dev"),
            target_arch = "x86_64"
        ))]
        crate::arch::x86_64::overtaken_witness::set_enabled(enabled);
        crate::yarm_log!("YARM_X86_64_OVERTAKEN_WITNESS_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.aarch64_ipccall_direct_oracle {
        // Stage 199A2C1: default-off AArch64 DIRECT IpcCall/IpcReply live round-trip oracle knob.
        // Provisions init startup slot 5 (=7) so init runs the SAME arch-neutral round trip AND arms
        // the shared NR6/NR7 off-lock proof gate. Does NOT arm the x86_64 oracle-enabled flag or any
        // non-AArch64 arch; does NOT enable queued calls, timeouts, notifications, or server-death wake.
        crate::kernel::boot::set_aarch64_ipccall_direct_oracle_enabled(enabled);
        crate::yarm_log!("YARM_AARCH64_IPCCALL_DIRECT_ORACLE_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.riscv_ipccall_direct_oracle {
        // Stage 199A2C2: default-off RISC-V DIRECT IpcCall/IpcReply live round-trip oracle knob.
        // Provisions init startup slot 5 (=8) so init runs the SAME arch-neutral round trip AND arms
        // the shared NR6/NR7 off-lock proof gate. Does NOT arm the x86_64/AArch64 oracle-enabled
        // flags; does NOT enable queued calls, timeouts, notifications, or server-death wake.
        crate::kernel::boot::set_riscv_ipccall_direct_oracle_enabled(enabled);
        crate::yarm_log!("YARM_RISCV_IPCCALL_DIRECT_ORACLE_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.force_init_zc_load_fail {
        // Stage 197A: default-off fault-injection knob. Forces the required init ELF load to
        // fail so the fatal `BOOT_FATAL_INIT_ZC_LOAD_FAILED` halt path is exercisable under QEMU.
        crate::kernel::boot::set_force_init_zc_load_fail(enabled);
        crate::yarm_log!("YARM_FORCE_INIT_ZC_LOAD_FAIL_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.riscv_typed_outcome_internal_error_oracle {
        // Stage 197B: default-off NEGATIVE oracle knob. Forces a genuine internal trap-handling
        // error on the first RISC-V syscall from a live task, proving the bridge fatals (never
        // enters FutexWait typed idle) on the error channel.
        crate::kernel::boot::set_riscv_typed_outcome_internal_error_oracle_enabled(enabled);
        crate::yarm_log!(
            "YARM_RISCV_TYPED_OUTCOME_INTERNAL_ERROR_ORACLE_SET enabled={}",
            enabled
        );
    }
    if let Some(enabled) = parsed.riscv64_queue_switch_foundation_oracle {
        // Stage 196D: default-off RISC-V queue-advancing context-switch FOUNDATION oracle knob.
        // Arms the one-shot post-lock switch (publish/re-enqueue outgoing, defer, drain to
        // incoming with a real SATP/sfence.vma + frame restore + sret). Enables NO retirement.
        crate::kernel::boot::set_riscv_queue_switch_foundation_oracle_enabled(enabled);
        crate::yarm_log!(
            "YARM_RISCV64_QUEUE_SWITCH_FOUNDATION_ORACLE_SET enabled={}",
            enabled
        );
    }
    if let Some(enabled) = parsed.riscv64_futex_wait_oracle {
        // Stage 196E/196F: default-off RISC-V FutexWait (NR 9) SWITCH-oracle WORKLOAD knob. Runs
        // the two-task switch workload (slot-5 = 3). As of 196F it does NOT arm kernel retirement
        // (that is default-on) — it only creates the workload that the production drain retires.
        crate::kernel::boot::set_riscv_futex_wait_oracle_enabled(enabled);
        crate::yarm_log!("YARM_RISCV64_FUTEX_WAIT_ORACLE_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.riscv64_futex_wait_idle_oracle {
        // Stage 196F: default-off RISC-V FutexWait no-incoming IDLE-oracle WORKLOAD knob. Init (the
        // last runnable user task) blocks on a never-woken futex (slot-5 = 4), driving the
        // production default-on drain to its post-lock IDLE outcome (caller stays Blocked, current
        // None, deferral cleared, broad lock released, real RISC-V idle loop entered).
        crate::kernel::boot::set_riscv_futex_wait_idle_oracle_enabled(enabled);
        crate::yarm_log!(
            "YARM_RISCV64_FUTEX_WAIT_IDLE_ORACLE_SET enabled={}",
            enabled
        );
    }
    if let Some(enabled) = parsed.riscv64_yield_two_task_oracle {
        // Stage 196G: default-off RISC-V Yield TWO-TASK oracle WORKLOAD knob (slot-5 = 5). A yields
        // (retired default-on) → post-lock switch to B; B blocks (FutexWait) → drain re-dispatches
        // A; A resumes once. Does NOT arm kernel retirement (default-on).
        crate::kernel::boot::set_riscv_yield_two_task_oracle_enabled(enabled);
        crate::yarm_log!("YARM_RISCV64_YIELD_TWO_TASK_ORACLE_SET enabled={}", enabled);
    }
    if let Some(enabled) = parsed.riscv64_yield_lone_task_oracle {
        // Stage 196G: default-off RISC-V Yield LONE-TASK oracle WORKLOAD knob (slot-5 = 6). Init is
        // the only runnable task; its Yield re-enqueues itself, and the post-lock drain dequeues
        // the caller ITSELF (self-redispatch, never idle) and resumes it after the ecall.
        crate::kernel::boot::set_riscv_yield_lone_task_oracle_enabled(enabled);
        crate::yarm_log!(
            "YARM_RISCV64_YIELD_LONE_TASK_ORACLE_SET enabled={}",
            enabled
        );
    }
    if let Some(profile) = parsed.sched_profile {
        // RT-SCHED1A: record the profile, then install it if the domain already exists (the
        // quantum override's two boot orders, below).
        crate::kernel::boot::set_sched_profile_override(profile);
        let live = crate::kernel::boot::install_sched_profile_on_live_domain();
        crate::yarm_log!(
            "YARM_SCHED_PROFILE profile={} route={}",
            profile.marker(),
            if live { "live_domain" } else { "construction" }
        );
    }
    if let Some(on) = parsed.sched_budget {
        // RT-SCHED1B: the budget-enforcement request, after the profile it depends on. The line
        // states the clock the budgets are measured in and enforced at (§24.2).
        crate::kernel::boot::set_sched_budget_override(on);
        let live = crate::kernel::boot::install_sched_budget_on_live_domain();
        let rt = crate::kernel::boot::sched_profile()
            == crate::kernel::scheduler::SchedProfile::RealTime;
        let enforced = live.unwrap_or(on && rt);
        crate::yarm_log!(
            "YARM_SCHED_BUDGET req={} profile={} result={} route={} clock=global_scheduler_tick owner=cpu{} grain=1tick enforce=tick period_ns={} pool={} default={}/{}",
            if on { "on" } else { "off" },
            if rt { "rt" } else { "gp" },
            if enforced {
                "enforced"
            } else if on {
                "refused_gp"
            } else {
                "off"
            },
            if live.is_some() {
                "live"
            } else {
                "construction"
            },
            crate::arch::platform_constants::BOOTSTRAP_CPU_ID,
            crate::arch::platform_constants::SCHED_TICK_PERIOD_NS,
            crate::kernel::sched_budget::CTX_PER_CPU,
            crate::kernel::sched_budget::BUDGET_DEFAULT_PERIOD,
            crate::kernel::sched_budget::BUDGET_DEFAULT_PERIOD
        );
    }
    if let Some(ticks) = parsed.sched_quantum_ticks {
        // U9-TIMER1 §3: record the override, then install it if the timer already exists.
        //
        // The two halves cover the two boot orders. x86_64 captures its command line in
        // `prepare_arch_boot`, ahead of `init_shared_static*`, so the construction-time read
        // picks the value up and `install_*` finds nothing to do. AArch64 and RISC-V capture
        // theirs after the kernel state is built, so there the install is what takes effect.
        // Both resolve `boot::sched_quantum_ticks()`, so neither route can disagree with the
        // other; unset (`0`) leaves the shipped quantum untouched on every port.
        crate::kernel::boot::set_sched_quantum_ticks_override(ticks as u64);
        let live = crate::kernel::boot::install_sched_quantum_on_live_timer();
        crate::yarm_log!(
            "YARM_SCHED_QUANTUM_OVERRIDE ticks={} route={}",
            ticks,
            if live { "live_timer" } else { "construction" }
        );
    }
    if let Some(enabled) = parsed.ap_user_dispatch {
        // Stage 189C6 (LIVE-AP-DISPATCH): x86_64-only, default-off gate arming the
        // first live AP user dispatch. No-op on other arches; when OFF the AP
        // idle-loop hook is inert and the SMP baseline is preserved.
        crate::kernel::boot::set_ap_user_dispatch_enabled(enabled);
        if enabled {
            crate::yarm_log!("AP_USER_DISPATCH_ENABLED");
        }
    }
}

pub fn set_raw_cmdline_from_bytes(source: &[u8]) -> BootCommandLine {
    let captured = {
        let mut command_line = BOOT_COMMAND_LINE.lock();
        command_line.set_raw_cmdline_from_bytes(source);
        *command_line
    };
    apply_boot_option_knobs(&captured);
    captured
}

/// Monotonic variant of [`set_raw_cmdline_from_bytes`]: captures `source` and
/// applies the boot-option knobs, but never replaces an already-captured
/// non-empty command line with an empty one. Used by early-boot entries that
/// can be re-reached so a missing-DTB re-capture cannot clobber a valid
/// command line. Returns the resulting (possibly preserved) command line.
pub fn set_raw_cmdline_from_bytes_monotonic(source: &[u8]) -> BootCommandLine {
    let (captured, wrote) = {
        let mut command_line = BOOT_COMMAND_LINE.lock();
        let wrote = command_line.set_raw_cmdline_from_bytes_monotonic(source);
        (*command_line, wrote)
    };
    // Apply knobs only when this call actually (re)captured; a preserved
    // command line keeps the knob state established by its original capture.
    if wrote {
        apply_boot_option_knobs(&captured);
    }
    captured
}

pub fn boot_command_line() -> BootCommandLine {
    *BOOT_COMMAND_LINE.lock()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlatformOption {
    #[default]
    Auto,
    QemuVirt,
    Rpi5,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BootPhase {
    Entry,
    Uart,
    Dtb,
    Mmu,
    #[default]
    Kernel,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct YarmBootOptions<'a> {
    pub manifest_path: Option<&'a [u8]>,
    pub platform: PlatformOption,
    pub boot_phase: BootPhase,
    pub max_cpus: Option<usize>,
    /// Stage 108 / Milestone 2 Pass 1: `yarm.loglevel=` observability knob.
    ///
    /// Accepts a printk level as a digit `0`–`7` or a name
    /// (`emerg|alert|crit|err|warn|notice|info|debug`). `None` when the key
    /// is absent or the value is invalid — the console loglevel is then left
    /// at its production default (Info). The knob can only be applied at
    /// boot-cmdline capture time; it never changes the default.
    pub console_loglevel: Option<u8>,
    /// Stage 109 / Milestone 2 Pass 2: `yarm.x86_ap_rust=1` knob. Sets the
    /// `set_ap_rust_entry_enabled` gate in `arch::x86_64::smp` at capture
    /// time. Today the trampoline asm is unchanged and ignores the gate;
    /// the knob exists as Pass 2 scaffolding so the cmdline plumbing for
    /// Pass 3's live Rust-entry wiring is already in place and testable.
    pub x86_ap_rust: Option<bool>,
    /// Stage 120: `yarm.d6_switch_proof=1` gates the x86_64-only,
    /// single-CPU-only, one-shot unlocked `switch_frames` proof harness.
    /// Non-x86_64 builds parse but ignore the knob so AArch64/RISC-V
    /// behavior remains unchanged.
    pub d6_switch_proof: Option<bool>,
    /// Stage 166 (D6-SWITCH-A): `yarm.d6_switch_a=1` gates the x86_64-only,
    /// single-CPU-only first narrow production Outcome A — a real production
    /// `switch_frames` that drops the global lock. Default-off; non-x86_64
    /// builds parse but ignore it so AArch64/RISC-V behavior is unchanged.
    pub d6_switch_a: Option<bool>,
    /// Stage 167 (D6-GENUINE-A): `yarm.d6_genuine=1` gates the x86_64-only,
    /// single-CPU-only, default-off live wire that makes the rank-1 scheduler
    /// split seam (`with_scheduler_split_mut`) its first production caller,
    /// running one `local_dispatch_step_split` observation outside the global
    /// lock per eligible trap. Default-off; non-x86_64 builds parse but ignore
    /// it so AArch64/RISC-V behavior is unchanged.
    pub d6_genuine: Option<bool>,
    /// Stage 168 (D2-GENUINE-RECV): `yarm.d2_recv_genuine=1` gates the x86_64-only,
    /// default-off blocking-recv rank-clean phase live-wire (scheduler/task/IPC
    /// phase markers + Stage 168 out-of-global-lock dispatch seam where eligible).
    /// Default-off; non-x86_64 builds parse but ignore it so AArch64/RISC-V
    /// behavior is unchanged.
    pub d2_recv_genuine: Option<bool>,
    /// Stage 169 (D2-GENUINE-SEND): `yarm.d2_send_genuine=1` gates the x86_64-only,
    /// default-off blocking-send rank-clean phase live-wire (scheduler/task/IPC
    /// phase markers + out-of-global-lock dispatch seam). Default-off; non-x86_64
    /// builds parse but ignore it so AArch64/RISC-V behavior is unchanged.
    pub d2_send_genuine: Option<bool>,
    /// Stage 171 (SCHED-TIMEOUT): `yarm.sched_timeout=1` gates the arch-neutral,
    /// default-off scheduler timeout/deadline DIAGNOSTIC markers (no behavior/ABI
    /// change; the chunked-scan hardening is always on).
    pub sched_timeout: Option<bool>,
    /// Stage 172 (VM-COW): `yarm.vm_cow=1` gates the arch-neutral, default-off
    /// VM/COW/page-table/fork phase-boundary DIAGNOSTIC markers (no behavior/ABI
    /// change).
    pub vm_cow: Option<bool>,
    /// Stage 173 (CAP-CNODE): `yarm.cap_cnode=1` gates the arch-neutral, default-off
    /// capability/CNode phase-boundary DIAGNOSTIC markers + one-shot proof (no
    /// behavior/ABI change).
    pub cap_cnode: Option<bool>,
    /// Stage 174 (FAULT-DELIVERY): `yarm.fault_delivery=1` gates the arch-neutral,
    /// default-off kernel-fault → supervisor delivery / fault-channel lifecycle
    /// DIAGNOSTIC markers + one-shot fault-delivery proof (no behavior/ABI change).
    pub fault_delivery: Option<bool>,
    /// Stage 175 (SPAWN-LIFECYCLE): `yarm.spawn_lifecycle=1` gates the arch-neutral,
    /// default-off spawn / image-loading / lifecycle-metadata DIAGNOSTIC markers +
    /// one-shot rollback proof (no behavior/ABI/PM-policy change).
    pub spawn_lifecycle: Option<bool>,
    /// Stage 176 (GLOBAL-STATE): `yarm.global_state=1` gates the arch-neutral,
    /// default-off remaining direct global-`KernelState` mutation audit + lock-rank
    /// discipline DIAGNOSTIC markers + one-shot audit (no behavior/ABI change).
    pub global_state: Option<bool>,
    /// Stage 177 (SMP-READY): `yarm.smp_ready=1` gates the arch-neutral, default-off
    /// x86_64 SMP-readiness audit (AP bring-up / per-CPU / remote-wake + IPI
    /// readiness) DIAGNOSTIC markers + one-shot audit (no behavior/ABI/SMP change).
    pub smp_ready: Option<bool>,
    /// Stage 178 (CROSS-ARCH-D6): `yarm.cross_arch_d6=1` gates the arch-neutral,
    /// default-off AArch64/RISC-V D6 restore-path audit (trapframe / exception-return
    /// / dispatch / lock-drop readiness) DIAGNOSTIC markers + one-shot audit (no
    /// behavior/ABI/dispatch change; no cross-arch D6 live-wire).
    pub cross_arch_d6: Option<bool>,
    /// Stage 179 (D3-FULL): `yarm.d3_full=1` gates the arch-neutral, default-off D3 VM
    /// anonymous map/unmap two-phase diagnostic markers + one-shot self-contained D3
    /// proof (local TLB flush live, remote shootdown prepped/deferred; no VM ABI change).
    pub d3_full: Option<bool>,
    /// Stage 181 (GRADUATE-KNOBS): `yarm.unlock_graduated=0|1` umbrella. Absent ⇒
    /// default (graduated on x86_64 single-CPU); `1` explicitly graduates; `0` is the
    /// emergency opt-out that forces the conservative per-stage-off path. This is a
    /// REAL production-behavior gate, not a diagnostic knob.
    pub unlock_graduated: Option<bool>,
    /// Stage 159: `yarm.ipc_recv_proof=1` gates the default-off, arch-neutral
    /// userspace IPC recv-v2 oracle exercise client. When set, the control-plane
    /// bootstrap provisions a loopback endpoint into the exercise workload, which
    /// deterministically drives the queued-split, sender-wake, and rollback
    /// recv-v2 markers. Default-off: nothing is provisioned or run otherwise.
    pub ipc_recv_proof: Option<bool>,
    /// Stage 163: `yarm.ipc_recv_proof_sender_wake=1` SUB-knob. Default-off and
    /// only meaningful with `ipc_recv_proof`; gates the deterministic sender-wake
    /// coordination hook + workload, isolating it from the green queued-split +
    /// rollback proof boots.
    pub ipc_recv_proof_sender_wake: Option<bool>,
    /// Stage 193B: `yarm.ipc_send_plain_oracle=1` SUB-knob. Default-off and only
    /// meaningful with `ipc_recv_proof`; gates the deterministic IpcSend-plain
    /// live oracle (a forked child blocks on recv-v2, init plain-sends to it) that
    /// fires the 193A `class=IpcSendPlain` boundary split in QEMU. Independent of
    /// the sender-wake sub-knob (mutually exclusive coordination-slot pattern).
    pub ipc_send_plain_oracle: Option<bool>,
    /// Stage 193C: `yarm.ipc_send_cap_oracle=1` SUB-knob. Default-off and only
    /// meaningful with `ipc_recv_proof`; gates the deterministic IpcSend ordinary
    /// cap-transfer live oracle (a forked child blocks on recv-v2, init sends it a
    /// message carrying one ordinary cap) that fires the 193C
    /// `class=IpcSendOrdinaryCap` boundary split in QEMU. Independent of the plain
    /// and sender-wake sub-knobs (mutually exclusive coordination-slot pattern).
    pub ipc_send_cap_oracle: Option<bool>,
    /// Stage 193D: `yarm.ipc_send_reply_cap_oracle=1` SUB-knob. Default-off and only
    /// meaningful with `ipc_recv_proof`; gates the deterministic IpcSend reply-cap
    /// transfer live oracle (a forked child blocks on recv-v2, init transfers it a
    /// kernel-provisioned one-shot reply cap) that fires the 193D
    /// `class=IpcSendReplyCap` boundary split in QEMU. Independent of the plain,
    /// ordinary-cap, and sender-wake sub-knobs.
    pub ipc_send_reply_cap_oracle: Option<bool>,
    /// Stage 193E: `yarm.ipc_send_enqueue_oracle=1` SUB-knob. Default-off and only
    /// meaningful with `ipc_recv_proof`; gates the IpcSend plain no-waiter enqueue live
    /// oracle (init plain-sends to the loopback with no blocked receiver → the message
    /// enqueues) that fires the 193E `class=IpcSendPlainEnqueue` boundary split in QEMU.
    pub ipc_send_enqueue_oracle: Option<bool>,
    /// Stage 193F: `yarm.ipc_send_cap_enqueue_oracle=1` SUB-knob. Default-off and only
    /// meaningful with `ipc_recv_proof`; gates the IpcSend ordinary-cap no-waiter enqueue
    /// live oracle (init sends a cap-transfer to the loopback with no blocked receiver → the
    /// message enqueues; a later recv materializes a fresh receiver-local cap) that fires the
    /// 193F `class=IpcSendOrdinaryCapEnqueue` boundary split in QEMU.
    pub ipc_send_cap_enqueue_oracle: Option<bool>,
    /// Stage 195C: `yarm.aarch64_futex_wake_oracle=1` DEFAULT-OFF knob (independent of the
    /// IPC proof knob). Signals AArch64 init to run the parent/child FutexWake live oracle
    /// that fires the `class=FutexWake` split retirement + wake-count proof in QEMU.
    pub aarch64_futex_wake_oracle: Option<bool>,
    /// Stage 195E: `yarm.aarch64_futex_wait_oracle=1` DEFAULT-OFF knob. Enables the AArch64
    /// FutexWait (NR 9) queue-advancing out-of-lock retirement AND signals init (slot 5 = 2) to
    /// run the parent/child flow proving the drain dispatched task B (kernel drain markers +
    /// `AARCH64_FUTEX_WAIT_LIVE_ORACLE_DONE`).
    pub aarch64_futex_wait_oracle: Option<bool>,
    /// Stage 195F: `yarm.aarch64_futex_wait_idle_oracle=1` DEFAULT-OFF knob. Signals init (slot
    /// 5 = 3) to run the NO-INCOMING idle oracle (a final FutexWait with no other runnable user
    /// task), exercising the default-on post-lock Idle outcome + BSP idle loop.
    pub aarch64_futex_wait_idle_oracle: Option<bool>,
    /// Stage 195G: `yarm.aarch64_yield_oracle=1` DEFAULT-OFF knob (slot 5 = 4) — two-task Yield
    /// oracle (Proof A).
    pub aarch64_yield_oracle: Option<bool>,
    /// Stage 195G: `yarm.aarch64_yield_lone_oracle=1` DEFAULT-OFF knob (slot 5 = 5) — lone-task
    /// Yield oracle (Proof B).
    pub aarch64_yield_lone_oracle: Option<bool>,
    /// 199E-A64CALL: `yarm.aarch64_terminal_fault_oracle=1` DEFAULT-OFF knob (slot 5 = 23) —
    /// makes init take one deliberate unhandled read at 0x0, the trigger the U9-FT4 terminal
    /// PageFault witness needs now that the defect it used to observe is repaired.
    pub aarch64_terminal_fault_oracle: Option<bool>,
    /// U9-PAGEFAULT1 §2: `yarm.terminal_fault_fetch_oracle=1` DEFAULT-OFF knob — init takes one
    /// deliberate unhandled INSTRUCTION FETCH from address 0, exercising each architecture's
    /// instruction-abort decode rather than its data-abort decode.
    pub terminal_fault_fetch_oracle: Option<bool>,
    /// U9-PAGEFAULT2 §4: `yarm.terminal_fault_waiter_oracle=1` DEFAULT-OFF knob — init takes the
    /// same deliberate unhandled read, but only after yielding enough turns for the supervisor to
    /// park on the fault endpoint, so the report takes the WAITER-DELIVERY ending instead of the
    /// buffered one.
    pub terminal_fault_waiter_oracle: Option<bool>,
    /// BL2: `yarm.terminal_fault_portio_oracle=1` DEFAULT-OFF knob (x86_64) — init issues one
    /// forbidden ring-3 port read, which the CPU refuses with `#GP`.
    pub terminal_fault_portio_oracle: Option<bool>,
    /// BL2-a: `yarm.terminal_fault_illegal_oracle=1` DEFAULT-OFF knob (RISC-V) — init executes one
    /// illegal instruction, which the CPU refuses in U-mode.
    pub terminal_fault_illegal_oracle: Option<bool>,
    /// Stage 196A: `yarm.riscv64_post_lock_foundation_oracle=1` DEFAULT-OFF knob. Arms the RISC-V
    /// shared trap wrapper's one-shot post-lock-drain FOUNDATION oracle (publish token in the
    /// broad-lock phase, consume it after the lock drops via a real `with_cpu` re-acquire). It
    /// enables ZERO retirement classes and mutates no scheduler / cap / user-copy / switch state.
    pub riscv64_post_lock_foundation_oracle: Option<bool>,
    /// Stage 196C: `yarm.riscv64_futex_wake_oracle=1` DEFAULT-OFF knob. Provisions init startup
    /// slot 5 (=1) so init runs the parent/child split-FutexWake (NR 10) live proof. The
    /// FutexWake retirement MECHANISM is live once the class is enabled; this only selects the
    /// proof workload. Independent of the foundation-oracle knob.
    pub riscv64_futex_wake_oracle: Option<bool>,
    /// Stage 197A: `yarm.x86_64_futex_wake_oracle=1` DEFAULT-OFF knob. Provisions init startup
    /// slot 5 (=1) so init runs the parent/child split-FutexWake (NR 10) live proof (counts 1
    /// then 0, waiter resumes once). Selects the proof workload only; the FutexWake retirement
    /// MECHANISM is already live by default. Closes the first-cohort matrix at 12/12 LIVE.
    pub x86_64_futex_wake_oracle: Option<bool>,
    /// Stage 198E3C1: `yarm.x86_64_shared_region_direct_oracle=1` DEFAULT-OFF knob. Provisions init
    /// startup slot 5 (=2) so init runs the parent/child DIRECT shared-region
    /// (`IpcSendSharedRegionDirect`) delivery proof, and arms the shared IPC/oracle-proof knob so the
    /// direct producer is live for the run. Selects the workload + enables exactly one x86_64
    /// shared-region class; the queued class and all non-x86 architectures stay disabled.
    pub x86_64_shared_region_direct_oracle: Option<bool>,
    /// U9-XFER2 §4: `yarm.xfer2_grant_witness=1` DEFAULT-OFF knob. Arms init startup slot 5 (=12)
    /// so init runs the NR 30 + NR 4 end-to-end grant witness over the SAME disposable authority
    /// the shared-region oracle provisions. Architecture-neutral: the whole cell is the same
    /// syscalls on all three ports.
    pub xfer2_grant_witness: Option<bool>,
    /// U9-IPC-RESIDUAL1 §4: `yarm.ipc_residual1_queued_cap_witness=1` DEFAULT-OFF knob. Arms init
    /// startup slot 5 (=13) so init exercises the one newly-served shape no service issues: an
    /// `IpcReply` carrying a transferred capability to a caller that is not blocked.
    /// Architecture-neutral, over the same disposable authority the shared-region oracle
    /// provisions.
    pub ipc_residual1_queued_cap_witness: Option<bool>,
    /// U9-TIMER5 §3: `yarm.timer5_idle_return_witness=1` DEFAULT-OFF knob. Arms init startup slot
    /// 5 (=16) so init runs repeated deadline-expiry cycles over the SAME disposable endpoint the
    /// shared-region oracle provisions — the one shape that drives a uniprocessor CPU to its
    /// kernel idle boundary WITH queued work, which no ordinary boot produces (measured: 0 on both
    /// changed ports at base). Architecture-neutral; the register-file verification is bracketed
    /// per port.
    pub timer5_idle_return_witness: Option<bool>,
    /// IPC-DISPLACE1-ACCEPTANCE: `yarm.ipc_displace1_witness=1` DEFAULT-OFF knob. Arms init
    /// startup slot 5 (=17) so two of init's threads compete for ONE disposable endpoint: the
    /// second receiver must be refused `QueueFull` and restored while the first stays the waiter.
    /// No ordinary boot has two receivers on one endpoint. Architecture-neutral.
    pub ipc_displace1_witness: Option<bool>,
    /// IPC-LEASE1: `yarm.ipc_lease1_witness=1` DEFAULT-OFF knob. With the direct-IpcCall oracle's
    /// provisioning, arms init startup slot 5 (=19): a server's receive is won by a competing
    /// delivery while an NR 6 request holds its acknowledgement, the server re-blocks in another
    /// receive, and the stale request must not reach it. Needs the `ipc-lease1-witness` feature.
    pub ipc_lease1_witness: Option<bool>,
    /// FUTEX-REQUEUE1: `yarm.futex_requeue_witness=1` DEFAULT-OFF knob. Arms init startup slot 5
    /// (=18): ten of init's threads wait on a condition variable and a broadcast requeues all but
    /// one of them onto the mutex. Architecture-neutral.
    pub futex_requeue_witness: Option<bool>,
    /// U9-IPC-RESIDUAL2 §4: `yarm.ipc_residual2_park_witness=1` DEFAULT-OFF knob. Arms init
    /// startup slot 5 (=14) so init exercises the one newly-served shape no production workload
    /// reaches: an `IpcCall` onto an endpoint whose queue is FULL, which parks the sender.
    /// Architecture-neutral, over the same disposable authority the shared-region oracle
    /// provisions.
    pub ipc_residual2_park_witness: Option<bool>,
    /// U9-SEND-FINAL §3: `yarm.ipc_send_final_fault_witness=1` DEFAULT-OFF knob. Arms init
    /// startup slot 5 (=15) so a DISPOSABLE child issues a real `IpcSend` whose source buffer is
    /// unreadable — the one NR 1 shape no production workload reaches, because ordinary senders
    /// pass buffers they own. Architecture-neutral, over the same disposable authority the
    /// shared-region oracle provisions.
    pub ipc_send_final_fault_witness: Option<bool>,
    /// Stage 198E3C2B: `yarm.aarch64_shared_region_direct_oracle=1` DEFAULT-OFF knob. Provisions init
    /// startup slot 5 (=6) so init runs the SAME arch-neutral DIRECT shared-region delivery proof on
    /// AArch64, and arms the shared IPC/oracle-proof knob. Selects the workload + enables exactly one
    /// AArch64 shared-region class; the queued class, x86_64 oracle, and RISC-V stay disabled.
    pub aarch64_shared_region_direct_oracle: Option<bool>,
    /// Stage 198E3C2C: `yarm.riscv_shared_region_direct_oracle=1` DEFAULT-OFF knob. Provisions init
    /// startup slot 5 (=7) so init runs the SAME arch-neutral DIRECT shared-region delivery proof on
    /// RISC-V, and arms the shared IPC/oracle-proof knob. Selects the workload + enables exactly one
    /// RISC-V shared-region class; the queued class, x86_64 oracle, and AArch64 oracle stay disabled.
    pub riscv_shared_region_direct_oracle: Option<bool>,
    /// Stage 199A2B4: `yarm.x86_64_ipccall_direct_oracle=1` DEFAULT-OFF knob. Provisions init startup
    /// slot 5 (=3) so init runs the parent(client)/child(server) DIRECT IpcCall(NR6) + IpcReply(NR7)
    /// live round trip through the accepted off-lock transactions, and arms the NR6/NR7 proof gate so
    /// both direct gates go live for the run. Selects the workload + enables exactly the two x86_64
    /// direct classes; queued calls, timeouts, notifications, server-death wake, and all non-x86
    /// architectures stay disabled.
    pub x86_64_ipccall_direct_oracle: Option<bool>,
    /// Stage 200C2A: `yarm.x86_64_ipc_reply_timeout_oracle=timeout-wins|reply-wins|server-dies` DEFAULT-OFF knob.
    /// Provisions init startup slot 5 (=10) so init runs the reply-receive TIMEOUT live oracle, and
    /// arms the production reply-timeout registration + scan wiring for the run. `Some(1)` =
    /// timeout-wins, `Some(2)` = reply-wins; `None` = off. Mutually exclusive with every other slot-5
    /// oracle. Requires `target_arch = x86_64` + the `x86-ipc-reply-timeout-oracle` feature.
    pub x86_64_ipc_reply_timeout_oracle: Option<u8>,
    /// Stage 200D-0B1: `yarm.x86_64_exit_current_task_oracle=1` DEFAULT-OFF knob. Spawns one
    /// disposable, non-essential userspace task that invokes NR 16 and must never return.
    pub x86_64_exit_current_task_oracle: Option<bool>,
    /// Stage 200D-0C1: `yarm.aarch64_exit_current_task_oracle=1` DEFAULT-OFF knob — the AArch64
    /// sibling of the knob above. Spawns one disposable, non-essential userspace task that
    /// invokes NR 16 and must never return to EL0.
    pub aarch64_exit_current_task_oracle: Option<bool>,
    /// Stage 200D-0D1: `yarm.riscv_exit_current_task_oracle=1` DEFAULT-OFF knob — the RISC-V
    /// sibling. Spawns one disposable, non-essential userspace task that invokes NR 16 and must
    /// never return to U-mode.
    pub riscv_exit_current_task_oracle: Option<bool>,
    /// Stage 200C2C1: `yarm.aarch64_ipc_reply_timeout_oracle=timeout-wins|reply-wins|server-dies` DEFAULT-OFF
    /// knob — the AArch64 port of the reply-receive TIMEOUT retirement oracle. Same per-boot mode
    /// discriminator as the x86 knob (`Some(1)` = timeout-wins, `Some(2)` = reply-wins; `None` = off),
    /// arming the SAME arch-neutral registration + off-lock collector/drain wiring. Mutually exclusive
    /// with every other slot-5 oracle. Requires `target_arch = aarch64` + the
    /// `aarch64-ipc-reply-timeout-oracle` feature.
    pub aarch64_ipc_reply_timeout_oracle: Option<u8>,
    /// Stage 200C2C2: `yarm.riscv_ipc_reply_timeout_oracle=timeout-wins|reply-wins|server-dies` DEFAULT-OFF
    /// knob — the RISC-V port of the reply-receive TIMEOUT retirement oracle. Same per-boot mode
    /// discriminator as the x86/AArch64 knobs, arming the SAME arch-neutral registration +
    /// off-lock collector/drain wiring. Mutually exclusive with every other slot-5 oracle.
    /// Requires `target_arch = riscv64` + the `riscv64-ipc-reply-timeout-oracle` feature.
    pub riscv_ipc_reply_timeout_oracle: Option<u8>,
    /// Stage 199A2D2A: `yarm.x86_64_ipccall_direct_smp_oracle=1` DEFAULT-OFF knob. Arms the x86_64
    /// SMP=2 cross-CPU DIRECT IpcCall (request-only) oracle: one userspace IPC server blocked in
    /// recv-v2 on CPU 1, one NR6 direct request from a CPU 0 client, remote wake + resume on CPU 1.
    /// Proves ONLY the cross-CPU request direction (no NR7 reply, no complete SMP seal). Mutually
    /// exclusive with `x86_64_ipccall_direct_oracle`; additionally requires QEMU_SMP>=2 and the
    /// `x86-ipccall-direct-smp-oracle` feature.
    pub x86_64_ipccall_direct_smp_oracle: Option<bool>,
    /// Stage 199A2D2C2B1: `yarm.x86_64_ipccall_direct_smp_recv_v2_server=1` DEFAULT-OFF sub-selector of
    /// the SMP oracle. When set, the single AP workload becomes a REAL recv-v2 IPC server that blocks
    /// on CPU 1 and publishes the authoritative blocked-server acknowledgement. Unset keeps the
    /// Stage 199A2D2C2A Yield saved-frame proof. Has no effect without the SMP oracle knob.
    pub x86_64_ipccall_direct_smp_recv_v2_server: Option<bool>,
    /// Stage 199A2D2C2B2: `yarm.x86_64_ipccall_direct_smp_request=1` DEFAULT-OFF sub-selector. Implies
    /// the recv-v2 server and additionally provisions a REAL CPU-0 client that delivers ONE cross-CPU
    /// NR6 request to the CPU-1 server, sends the reschedule IPI, and resumes the server on CPU 1.
    pub x86_64_ipccall_direct_smp_request: Option<bool>,
    /// Stage 199A2D2C2C: `yarm.x86_64_ipccall_direct_smp_reply=1` DEFAULT-OFF sub-selector. Implies the
    /// request sub-selector and additionally drives the REVERSE (NR7 reply) direction: the CPU-0 client
    /// blocks in recv-v2 on its reply endpoint, the CPU-1 server issues a genuine NR7, CPU 1 sends the
    /// reverse reschedule IPI to CPU 0, and CPU 0's saved-frame resume validates the reply in ring 3.
    pub x86_64_ipccall_direct_smp_reply: Option<bool>,
    /// QEMU-SMP1 §3: `yarm.x86_64_smp1_witness=1` DEFAULT-OFF. With the `x86-smp1-witness`
    /// build and the reply sub-selector, swaps the two cross-CPU oracle tasks for the IPI / TLB
    /// witness programs. Parsed everywhere; acted on only by that build.
    pub x86_64_smp1_witness: Option<bool>,
    pub x86_64_vmi2_witness: Option<bool>,
    /// QEMU-SMP3-ACCEPTANCE §2: `yarm.x86_64_overtaken_witness=1` DEFAULT-OFF. With the
    /// `x86-overtaken-witness` build and the reply sub-selector, swaps the two cross-CPU oracle tasks
    /// for the overtaken-deferral witness programs. Parsed everywhere; acted on only by that build.
    pub x86_64_overtaken_witness: Option<bool>,
    /// Stage 199A2C1: `yarm.aarch64_ipccall_direct_oracle=1` DEFAULT-OFF knob. Mirror of the x86_64
    /// knob on AArch64: provisions init startup slot 5 (=7) so init runs the SAME arch-neutral
    /// parent(client)/child(server) NR6 request + NR7 reply round trip, and arms the shared NR6/NR7
    /// proof gate. Selects the workload + enables exactly the two AArch64 direct classes; queued
    /// calls, timeouts, notifications, the x86_64 oracle, and RISC-V stay disabled.
    pub aarch64_ipccall_direct_oracle: Option<bool>,
    /// Stage 199A2C2: `yarm.riscv_ipccall_direct_oracle=1` DEFAULT-OFF knob. Mirror of the x86_64/
    /// AArch64 knobs on RISC-V: provisions init startup slot 5 (=8) so init runs the SAME arch-neutral
    /// parent(client)/child(server) NR6 request + NR7 reply round trip, and arms the shared NR6/NR7
    /// proof gate. Selects the workload + enables exactly the two RISC-V direct classes; queued calls,
    /// timeouts, notifications, the x86_64 oracle, and the AArch64 oracle stay disabled.
    pub riscv_ipccall_direct_oracle: Option<bool>,
    /// Stage 197A: `yarm.force_init_zc_load_fail=1` DEFAULT-OFF fault-injection knob. Forces the
    /// required init ELF load to fail so the fatal `BOOT_FATAL_INIT_ZC_LOAD_FAILED` halt path is
    /// exercisable under QEMU. NEVER set on a normal boot.
    pub force_init_zc_load_fail: Option<bool>,
    /// Stage 197B: `yarm.riscv_typed_outcome_internal_error_oracle=1` DEFAULT-OFF negative oracle.
    /// Forces a genuine internal RISC-V trap-handling error on the first syscall from a live task,
    /// proving the bridge fatals (`RISCV_TRAP_HANDLE_FAILED`) and never enters FutexWait typed idle.
    pub riscv_typed_outcome_internal_error_oracle: Option<bool>,
    /// Stage 196D: `yarm.riscv64_queue_switch_foundation_oracle=1` DEFAULT-OFF knob. Provisions
    /// init startup slot 5 (=2) so init runs the two-task queue-advancing context-switch
    /// FOUNDATION proof (task A yields → post-lock switch to task B with a real SATP/sfence.vma +
    /// frame restore + sret → B runs → A resumes). Enables NO syscall retirement class.
    pub riscv64_queue_switch_foundation_oracle: Option<bool>,
    /// Stage 196E: `yarm.riscv64_futex_wait_oracle=1` DEFAULT-OFF knob. Provisions init startup
    /// slot 5 (=3) so init runs the two-task FutexWait (NR 9) queue-advancing RETIREMENT proof
    /// (task A blocks on FutexWait → post-lock switch to task B with a real SATP/sfence.vma +
    /// frame restore + sret → B wakes A via split FutexWake → A resumes). One-shot: only the
    /// single intended FutexWait is retired; later FutexWait calls use the legacy path.
    pub riscv64_futex_wait_oracle: Option<bool>,
    /// Stage 196F: `yarm.riscv64_futex_wait_idle_oracle=1` DEFAULT-OFF knob. Provisions init
    /// startup slot 5 (=4) so init (the last runnable user task) blocks on a never-woken futex,
    /// driving the production default-on FutexWait drain to its post-lock IDLE outcome.
    pub riscv64_futex_wait_idle_oracle: Option<bool>,
    /// Stage 196G: `yarm.riscv64_yield_two_task_oracle=1` DEFAULT-OFF knob. Provisions init slot 5
    /// (=5) so init runs the two-task Yield (NR 0) queue-advancing RETIREMENT proof (A yields →
    /// post-lock switch to B → B blocks → A resumes once).
    pub riscv64_yield_two_task_oracle: Option<bool>,
    /// Stage 196G: `yarm.riscv64_yield_lone_task_oracle=1` DEFAULT-OFF knob. Provisions init slot 5
    /// (=6) so init (the only runnable task) yields and self-redispatches (the drain dequeues the
    /// re-enqueued caller itself — never idle).
    pub riscv64_yield_lone_task_oracle: Option<bool>,
    /// Stage 189C6: `yarm.ap_user_dispatch=1` DEFAULT-OFF gate that arms the first
    /// live x86_64 AP user dispatch (build probe task → wake AP → ring3 entry +
    /// probe syscall re-entry). Off ⇒ the accepted smp2/smp4 baseline is preserved.
    pub ap_user_dispatch: Option<bool>,
    /// U9-TIMER1 §3: `yarm.sched_quantum_ticks=N` DEFAULT-OFF override for the number of TIMER
    /// INTERRUPTS in a scheduling quantum.
    ///
    /// It was added while the quantum and the hardware interval were the same constant
    /// (`BOOTSTRAP_TIMER_DEADLINE_TICKS`) in incompatible units — a preempting tick arrived after
    /// 50M interrupts on x86_64 and 3.1M on AArch64. Since BL4b the shipped quantum is its own
    /// constant (`SCHED_QUANTUM_TICKS`, about 100 ms of interrupts per port).
    ///
    /// The knob changes neither the hardware interval nor any IPC timeout unit: unset (the
    /// default) leaves the quantum exactly as it shipped. It is not a
    /// tuning knob and it is not a test harness — the hardware timer still fires on its normal
    /// deadline and the interrupt is serviced by the production route; only the number of those
    /// interrupts that make a quantum changes.
    pub sched_quantum_ticks: Option<usize>,
    /// RT-SCHED1A: `yarm.sched_profile=rt|gp` — the scheduling profile of the one active
    /// scheduling domain (`doc/SCHEDULING_CONTRACT.md` §23). Unset is the general-purpose default.
    pub sched_profile: Option<crate::kernel::scheduler::SchedProfile>,
    /// RT-SCHED1B: `yarm.sched_budget=on|off` — scheduling-context budget enforcement, honoured
    /// only together with `yarm.sched_profile=rt` (`doc/SCHEDULING_CONTRACT.md` §24). Unset is off.
    pub sched_budget: Option<bool>,
}

/// Parse a `yarm.loglevel=` value: digit 0–7 or a level name.
fn parse_loglevel_value(value: &[u8]) -> Option<u8> {
    match value {
        [d @ b'0'..=b'7'] => Some(d - b'0'),
        b"emerg" => Some(0),
        b"alert" => Some(1),
        b"crit" => Some(2),
        b"err" => Some(3),
        b"warn" => Some(4),
        b"notice" => Some(5),
        b"info" => Some(6),
        b"debug" => Some(7),
        _ => None,
    }
}

/// Parses YARM-owned `key=value` tokens without applying any boot policy.
///
/// Tokens are ASCII-whitespace separated. Tokens without `=` and keys outside
/// the `yarm.` namespace are ignored. Duplicate recognized keys use last-wins
/// semantics. Unknown `yarm.*` keys are ignored. The returned manifest path is
/// borrowed from `raw` and is never read from CPIO or acted upon here.
pub fn parse_yarm_boot_options(raw: &[u8]) -> YarmBootOptions<'_> {
    let mut options = YarmBootOptions::default();
    for token in raw.split(|byte| byte.is_ascii_whitespace()) {
        if token.is_empty() {
            continue;
        }
        let Some(separator) = token.iter().position(|byte| *byte == b'=') else {
            continue;
        };
        let key = &token[..separator];
        let value = &token[separator + 1..];
        if key.len() > YARM_BOOT_OPTION_MAX_KEY_BYTES
            || value.len() > YARM_BOOT_OPTION_MAX_VALUE_BYTES
            || !key.starts_with(b"yarm.")
        {
            continue;
        }
        match key {
            b"yarm.manifest" => {
                options.manifest_path = valid_manifest_path(value).then_some(value);
            }
            b"yarm.platform" => {
                if let Some(platform) = parse_platform_option(value) {
                    options.platform = platform;
                }
            }
            b"yarm.boot_phase" => {
                if let Some(phase) = parse_boot_phase(value) {
                    options.boot_phase = phase;
                }
            }
            b"yarm.max_cpus" => {
                if let Some(max_cpus) = parse_positive_usize(value) {
                    options.max_cpus = Some(max_cpus);
                }
            }
            b"yarm.sched_quantum_ticks" => {
                if let Some(ticks) = parse_positive_usize(value) {
                    options.sched_quantum_ticks = Some(ticks);
                }
            }
            b"yarm.sched_budget" => match value {
                b"on" | b"1" => options.sched_budget = Some(true),
                b"off" | b"0" => options.sched_budget = Some(false),
                _ => {}
            },
            b"yarm.sched_profile" => match value {
                b"rt" => {
                    options.sched_profile = Some(crate::kernel::scheduler::SchedProfile::RealTime)
                }
                b"gp" => {
                    options.sched_profile =
                        Some(crate::kernel::scheduler::SchedProfile::GeneralPurpose)
                }
                _ => {}
            },
            _ => {}
        }
        if key == b"yarm.loglevel" {
            // Invalid values leave the option unset (last-wins only among
            // valid values would deviate from the manifest key's last-wins
            // semantics, so mirror those exactly: last token wins, and an
            // invalid last token clears back to None).
            options.console_loglevel = parse_loglevel_value(value);
        }
        if key == b"yarm.x86_ap_rust" {
            options.x86_ap_rust = parse_bool_knob(value);
        }
        if key == b"yarm.d6_switch_proof" {
            options.d6_switch_proof = parse_bool_knob(value);
        }
        if key == b"yarm.d6_switch_a" {
            options.d6_switch_a = parse_bool_knob(value);
        }
        if key == b"yarm.d6_genuine" {
            options.d6_genuine = parse_bool_knob(value);
        }
        if key == b"yarm.d2_recv_genuine" {
            options.d2_recv_genuine = parse_bool_knob(value);
        }
        if key == b"yarm.d2_send_genuine" {
            options.d2_send_genuine = parse_bool_knob(value);
        }
        if key == b"yarm.sched_timeout" {
            options.sched_timeout = parse_bool_knob(value);
        }
        if key == b"yarm.vm_cow" {
            options.vm_cow = parse_bool_knob(value);
        }
        if key == b"yarm.cap_cnode" {
            options.cap_cnode = parse_bool_knob(value);
        }
        if key == b"yarm.fault_delivery" {
            options.fault_delivery = parse_bool_knob(value);
        }
        if key == b"yarm.spawn_lifecycle" {
            options.spawn_lifecycle = parse_bool_knob(value);
        }
        if key == b"yarm.global_state" {
            options.global_state = parse_bool_knob(value);
        }
        if key == b"yarm.smp_ready" {
            options.smp_ready = parse_bool_knob(value);
        }
        if key == b"yarm.cross_arch_d6" {
            options.cross_arch_d6 = parse_bool_knob(value);
        }
        if key == b"yarm.d3_full" {
            options.d3_full = parse_bool_knob(value);
        }
        if key == b"yarm.unlock_graduated" {
            options.unlock_graduated = parse_bool_knob(value);
        }
        if key == b"yarm.ipc_recv_proof" {
            options.ipc_recv_proof = parse_bool_knob(value);
        }
        if key == b"yarm.ipc_recv_proof_sender_wake" {
            options.ipc_recv_proof_sender_wake = parse_bool_knob(value);
        }
        if key == b"yarm.ipc_send_plain_oracle" {
            options.ipc_send_plain_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.ipc_send_cap_oracle" {
            options.ipc_send_cap_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.ipc_send_reply_cap_oracle" {
            options.ipc_send_reply_cap_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.ipc_send_enqueue_oracle" {
            options.ipc_send_enqueue_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.ipc_send_cap_enqueue_oracle" {
            options.ipc_send_cap_enqueue_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.aarch64_futex_wait_idle_oracle" {
            options.aarch64_futex_wait_idle_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.aarch64_yield_lone_oracle" {
            options.aarch64_yield_lone_oracle = parse_bool_knob(value);
        }
        // U9-PAGEFAULT1 §2: one knob, two spellings, one flag. The scenario is
        // architecture-neutral, so the neutral name is the one the x86_64 and RISC-V cells pass;
        // the AArch64 spelling stays valid so its existing cell is untouched.
        if key == b"yarm.aarch64_terminal_fault_oracle" || key == b"yarm.terminal_fault_oracle" {
            options.aarch64_terminal_fault_oracle = parse_bool_knob(value);
        }
        // U9-PAGEFAULT1 §2: the instruction-fetch scenario's own knob. A separate knob rather
        // than a value on the one above, so each scenario is armed by name and the two cannot
        // be confused by a typo in a numeric argument.
        if key == b"yarm.terminal_fault_fetch_oracle" {
            options.terminal_fault_fetch_oracle = parse_bool_knob(value);
        }
        // U9-PAGEFAULT2 §4: the waiter-delivery scenario's own knob, named for the same reason
        // the fetch scenario has one — each scenario is armed by name, never by a number.
        if key == b"yarm.terminal_fault_waiter_oracle" {
            options.terminal_fault_waiter_oracle = parse_bool_knob(value);
        }
        // BL2: the port-I/O scenario's own knob, armed by name like the others.
        if key == b"yarm.terminal_fault_portio_oracle" {
            options.terminal_fault_portio_oracle = parse_bool_knob(value);
        }
        // BL2-a: the illegal-instruction scenario's own knob.
        if key == b"yarm.terminal_fault_illegal_oracle" {
            options.terminal_fault_illegal_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.riscv64_post_lock_foundation_oracle" {
            options.riscv64_post_lock_foundation_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.riscv64_futex_wake_oracle" {
            options.riscv64_futex_wake_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.x86_64_futex_wake_oracle" {
            options.x86_64_futex_wake_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.x86_64_shared_region_direct_oracle" {
            options.x86_64_shared_region_direct_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.xfer2_grant_witness" {
            options.xfer2_grant_witness = parse_bool_knob(value);
        }
        if key == b"yarm.timer5_idle_return_witness" {
            options.timer5_idle_return_witness = parse_bool_knob(value);
        }
        if key == b"yarm.ipc_displace1_witness" {
            options.ipc_displace1_witness = parse_bool_knob(value);
        }
        if key == b"yarm.ipc_lease1_witness" {
            options.ipc_lease1_witness = parse_bool_knob(value);
        }
        if key == b"yarm.futex_requeue_witness" {
            options.futex_requeue_witness = parse_bool_knob(value);
        }
        if key == b"yarm.ipc_residual2_park_witness" {
            options.ipc_residual2_park_witness = parse_bool_knob(value);
        }
        if key == b"yarm.ipc_send_final_fault_witness" {
            options.ipc_send_final_fault_witness = parse_bool_knob(value);
        }
        if key == b"yarm.ipc_residual1_queued_cap_witness" {
            options.ipc_residual1_queued_cap_witness = parse_bool_knob(value);
        }
        if key == b"yarm.aarch64_shared_region_direct_oracle" {
            options.aarch64_shared_region_direct_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.riscv_shared_region_direct_oracle" {
            options.riscv_shared_region_direct_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.x86_64_ipccall_direct_oracle" {
            options.x86_64_ipccall_direct_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.x86_64_exit_current_task_oracle" {
            options.x86_64_exit_current_task_oracle = Some(matches!(value, b"1" | b"true"));
        }
        // Stage 200D-0C1: the PARSE arm is feature-gated, not just the arming site. Leaving it
        // unconditional keeps the key's byte literal in `.rodata` of a feature-off image — the
        // literal-cleanliness requirement is about the shipped bytes, not about reachability,
        // and a knob that can arm nothing is dead weight regardless.
        #[cfg(feature = "aarch64-exit-current-task-oracle")]
        if key == b"yarm.aarch64_exit_current_task_oracle" {
            options.aarch64_exit_current_task_oracle = Some(matches!(value, b"1" | b"true"));
        }
        // Stage 200D-0D1: feature-gated for the same reason as the AArch64 arm above — an
        // ungated parse arm keeps the key's byte literal in a feature-off image's `.rodata`.
        #[cfg(feature = "riscv-exit-current-task-oracle")]
        if key == b"yarm.riscv_exit_current_task_oracle" {
            options.riscv_exit_current_task_oracle = Some(matches!(value, b"1" | b"true"));
        }
        if key == b"yarm.x86_64_ipc_reply_timeout_oracle" {
            // Stage 200C2A: two mutually-exclusive string modes. An unrecognized value leaves the
            // oracle inert (feature-on without a VALID selector is a no-op).
            options.x86_64_ipc_reply_timeout_oracle = match value {
                b"timeout-wins" | b"1" => {
                    Some(crate::kernel::boot::IPC_REPLY_TIMEOUT_MODE_TIMEOUT_WINS)
                }
                b"reply-wins" | b"2" => {
                    Some(crate::kernel::boot::IPC_REPLY_TIMEOUT_MODE_REPLY_WINS)
                }
                // Stage 200D-2B1C: the third scenario. `IPC_REPLY_TIMEOUT_MODE_SERVER_DIES`
                // existed and the whole ServerDies mechanism was wired behind it, but no
                // selector value mapped to it — so the scenario was unreachable from a boot
                // command line and could never run live.
                b"server-dies" | b"3" => {
                    Some(crate::kernel::boot::IPC_REPLY_TIMEOUT_MODE_SERVER_DIES)
                }
                _ => None,
            };
        }
        if key == b"yarm.riscv_ipc_reply_timeout_oracle" {
            // Stage 200C2C2: same two mutually-exclusive string modes; an unrecognized value
            // leaves the oracle inert (feature-on without a valid selector).
            options.riscv_ipc_reply_timeout_oracle = match value {
                b"timeout-wins" | b"1" => {
                    Some(crate::kernel::boot::IPC_REPLY_TIMEOUT_MODE_TIMEOUT_WINS)
                }
                b"reply-wins" | b"2" => {
                    Some(crate::kernel::boot::IPC_REPLY_TIMEOUT_MODE_REPLY_WINS)
                }
                // Stage 200D-2B1C: the third scenario. `IPC_REPLY_TIMEOUT_MODE_SERVER_DIES`
                // existed and the whole ServerDies mechanism was wired behind it, but no
                // selector value mapped to it — so the scenario was unreachable from a boot
                // command line and could never run live.
                b"server-dies" | b"3" => {
                    Some(crate::kernel::boot::IPC_REPLY_TIMEOUT_MODE_SERVER_DIES)
                }
                _ => None,
            };
        }
        if key == b"yarm.aarch64_ipc_reply_timeout_oracle" {
            // Stage 200C2C1: same two mutually-exclusive string modes as the x86 knob; an
            // unrecognized value leaves the oracle inert (feature-on without a valid selector).
            options.aarch64_ipc_reply_timeout_oracle = match value {
                b"timeout-wins" | b"1" => {
                    Some(crate::kernel::boot::IPC_REPLY_TIMEOUT_MODE_TIMEOUT_WINS)
                }
                b"reply-wins" | b"2" => {
                    Some(crate::kernel::boot::IPC_REPLY_TIMEOUT_MODE_REPLY_WINS)
                }
                // Stage 200D-2B1C: the third scenario. `IPC_REPLY_TIMEOUT_MODE_SERVER_DIES`
                // existed and the whole ServerDies mechanism was wired behind it, but no
                // selector value mapped to it — so the scenario was unreachable from a boot
                // command line and could never run live.
                b"server-dies" | b"3" => {
                    Some(crate::kernel::boot::IPC_REPLY_TIMEOUT_MODE_SERVER_DIES)
                }
                _ => None,
            };
        }
        if key == b"yarm.x86_64_ipccall_direct_smp_oracle" {
            options.x86_64_ipccall_direct_smp_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.x86_64_ipccall_direct_smp_recv_v2_server" {
            options.x86_64_ipccall_direct_smp_recv_v2_server = parse_bool_knob(value);
        }
        if key == b"yarm.x86_64_ipccall_direct_smp_request" {
            options.x86_64_ipccall_direct_smp_request = parse_bool_knob(value);
        }
        if key == b"yarm.x86_64_ipccall_direct_smp_reply" {
            options.x86_64_ipccall_direct_smp_reply = parse_bool_knob(value);
        }
        if key == b"yarm.x86_64_smp1_witness" {
            options.x86_64_smp1_witness = parse_bool_knob(value);
        }
        if key == b"yarm.x86_64_vmi2_witness" {
            options.x86_64_vmi2_witness = parse_bool_knob(value);
        }
        if key == b"yarm.x86_64_overtaken_witness" {
            options.x86_64_overtaken_witness = parse_bool_knob(value);
        }
        if key == b"yarm.aarch64_ipccall_direct_oracle" {
            options.aarch64_ipccall_direct_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.riscv_ipccall_direct_oracle" {
            options.riscv_ipccall_direct_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.force_init_zc_load_fail" {
            options.force_init_zc_load_fail = parse_bool_knob(value);
        }
        if key == b"yarm.riscv_typed_outcome_internal_error_oracle" {
            options.riscv_typed_outcome_internal_error_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.riscv64_queue_switch_foundation_oracle" {
            options.riscv64_queue_switch_foundation_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.riscv64_futex_wait_oracle" {
            options.riscv64_futex_wait_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.riscv64_futex_wait_idle_oracle" {
            options.riscv64_futex_wait_idle_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.riscv64_yield_two_task_oracle" {
            options.riscv64_yield_two_task_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.riscv64_yield_lone_task_oracle" {
            options.riscv64_yield_lone_task_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.aarch64_yield_oracle" {
            options.aarch64_yield_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.aarch64_futex_wait_oracle" {
            options.aarch64_futex_wait_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.aarch64_futex_wake_oracle" {
            options.aarch64_futex_wake_oracle = parse_bool_knob(value);
        }
        if key == b"yarm.ap_user_dispatch" {
            options.ap_user_dispatch = parse_bool_knob(value);
        }
    }
    options
}

fn parse_bool_knob(value: &[u8]) -> Option<bool> {
    match value {
        b"1" | b"true" | b"yes" | b"on" => Some(true),
        b"0" | b"false" | b"no" | b"off" => Some(false),
        _ => None,
    }
}

fn parse_platform_option(value: &[u8]) -> Option<PlatformOption> {
    match value {
        b"auto" => Some(PlatformOption::Auto),
        b"qemu-virt" => Some(PlatformOption::QemuVirt),
        b"rpi5" => Some(PlatformOption::Rpi5),
        _ => None,
    }
}

fn parse_boot_phase(value: &[u8]) -> Option<BootPhase> {
    match value {
        b"entry" => Some(BootPhase::Entry),
        b"uart" => Some(BootPhase::Uart),
        b"dtb" => Some(BootPhase::Dtb),
        b"mmu" => Some(BootPhase::Mmu),
        b"kernel" => Some(BootPhase::Kernel),
        _ => None,
    }
}

fn parse_positive_usize(value: &[u8]) -> Option<usize> {
    if value.is_empty() {
        return None;
    }
    let mut parsed = 0usize;
    for byte in value {
        if !byte.is_ascii_digit() {
            return None;
        }
        parsed = parsed
            .checked_mul(10)?
            .checked_add((byte - b'0') as usize)?;
    }
    (parsed > 0).then_some(parsed)
}

fn valid_manifest_path(path: &[u8]) -> bool {
    !path.is_empty()
        && path.len() <= YARM_MANIFEST_PATH_MAX_BYTES
        && path[0] == b'/'
        && path
            .iter()
            .all(|byte| !byte.is_ascii_whitespace() && !byte.is_ascii_control())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_defaults_to_absent() {
        let command_line = BootCommandLine::absent();
        assert_eq!(command_line.raw_cmdline(), b"");
        assert_eq!(command_line.status(), BootCommandLineStatus::Absent);
    }

    #[test]
    fn riscv_monotonic_valid_cmdline_then_missing_dtb_is_preserved() {
        // RISC-V early boot: a valid command line is captured from a valid
        // DTB, then a later re-capture with a missing DTB (empty source) must
        // NOT clear it.
        let mut command_line = BootCommandLine::absent();
        let wrote =
            command_line.set_raw_cmdline_from_bytes_monotonic(b"console=ttyS0 rdinit=/init");
        assert!(wrote, "first valid capture must be written");
        assert_eq!(command_line.raw_cmdline(), b"console=ttyS0 rdinit=/init");
        assert_eq!(command_line.status(), BootCommandLineStatus::Captured);

        // Missing-DTB re-capture: empty source must be ignored, value kept.
        let wrote_again = command_line.set_raw_cmdline_from_bytes_monotonic(b"");
        assert!(
            !wrote_again,
            "empty re-capture must not overwrite valid cmdline"
        );
        assert_eq!(
            command_line.raw_cmdline(),
            b"console=ttyS0 rdinit=/init",
            "valid cmdline must survive a missing-DTB re-capture"
        );
        assert_eq!(command_line.status(), BootCommandLineStatus::Captured);

        // Even repeated empty re-captures keep the original (no overwrite loop).
        for _ in 0..8 {
            assert!(!command_line.set_raw_cmdline_from_bytes_monotonic(b""));
        }
        assert_eq!(command_line.raw_cmdline(), b"console=ttyS0 rdinit=/init");
    }

    #[test]
    fn riscv_monotonic_missing_dtb_first_records_empty_once_and_is_idempotent() {
        // If the very first capture has a missing DTB (empty source), it is
        // recorded as absent exactly once; subsequent empty captures remain a
        // stable no-op (no spam, no flapping), and a later valid capture can
        // still populate it.
        let mut command_line = BootCommandLine::absent();
        let wrote = command_line.set_raw_cmdline_from_bytes_monotonic(b"");
        assert!(
            wrote,
            "first empty capture records the empty/absent state once"
        );
        assert_eq!(command_line.raw_cmdline(), b"");
        assert_eq!(command_line.status(), BootCommandLineStatus::Absent);

        // Repeated empty captures stay a stable no-op.
        let wrote_again = command_line.set_raw_cmdline_from_bytes_monotonic(b"");
        assert!(
            wrote_again,
            "empty-over-empty still records empty (nothing to preserve)"
        );
        assert_eq!(command_line.raw_cmdline(), b"");
        assert_eq!(command_line.status(), BootCommandLineStatus::Absent);

        // A subsequent valid capture is still allowed to populate it.
        assert!(command_line.set_raw_cmdline_from_bytes_monotonic(b"console=ttyS0"));
        assert_eq!(command_line.raw_cmdline(), b"console=ttyS0");
        assert_eq!(command_line.status(), BootCommandLineStatus::Captured);
    }

    #[test]
    fn riscv_monotonic_stops_at_nul_when_deciding_emptiness() {
        // A source that is NUL-first is treated as empty for preservation
        // purposes (mirrors set_raw_cmdline_from_bytes NUL handling).
        let mut command_line = BootCommandLine::absent();
        assert!(command_line.set_raw_cmdline_from_bytes_monotonic(b"yarm.manifest=/boot/a"));
        assert_eq!(command_line.raw_cmdline(), b"yarm.manifest=/boot/a");
        // Leading NUL => incoming length 0 => preserve existing.
        assert!(!command_line.set_raw_cmdline_from_bytes_monotonic(b"\0ignored"));
        assert_eq!(command_line.raw_cmdline(), b"yarm.manifest=/boot/a");
    }

    #[test]
    fn command_line_copies_normal_and_invalid_bytes_losslessly() {
        let mut command_line = BootCommandLine::absent();
        command_line.set_raw_cmdline_from_bytes(b"console=ttyS0 \xff");
        assert_eq!(command_line.raw_cmdline(), b"console=ttyS0 \xff");
        assert_eq!(command_line.status(), BootCommandLineStatus::Captured);
    }

    #[test]
    fn command_line_accepts_exact_maximum() {
        let source = [b'x'; BOOT_COMMAND_LINE_MAX_BYTES];
        let mut command_line = BootCommandLine::absent();
        command_line.set_raw_cmdline_from_bytes(&source);
        assert_eq!(command_line.raw_cmdline(), source);
        assert!(!command_line.cmdline_was_truncated());
    }

    #[test]
    fn command_line_truncates_overlong_input() {
        let source = [b'x'; BOOT_COMMAND_LINE_MAX_BYTES + 1];
        let mut command_line = BootCommandLine::absent();
        command_line.set_raw_cmdline_from_bytes(&source);
        assert_eq!(
            command_line.raw_cmdline().len(),
            BOOT_COMMAND_LINE_MAX_BYTES
        );
        assert!(command_line.cmdline_was_truncated());
    }

    #[test]
    fn command_line_stops_at_nul_before_applying_limit() {
        let mut command_line = BootCommandLine::absent();
        command_line.set_raw_cmdline_from_bytes(b"yarm.manifest=/boot/a\0ignored");
        assert_eq!(command_line.raw_cmdline(), b"yarm.manifest=/boot/a");
        assert_eq!(command_line.status(), BootCommandLineStatus::Captured);
    }

    #[test]
    fn parser_extracts_manifest_and_ignores_linux_options() {
        let parsed = parse_yarm_boot_options(
            b"console=ttyS0 rdinit=/init other=value yarm.manifest=/boot/services-core.txt",
        );
        assert_eq!(
            parsed.manifest_path,
            Some(b"/boot/services-core.txt".as_slice())
        );
    }

    #[test]
    fn parser_uses_last_manifest_value() {
        let parsed = parse_yarm_boot_options(
            b"yarm.manifest=/boot/first.txt yarm.unknown=x yarm.manifest=/boot/last.txt",
        );
        assert_eq!(parsed.manifest_path, Some(b"/boot/last.txt".as_slice()));
    }

    #[test]
    fn stage108_loglevel_parses_digits_and_names() {
        for (raw, expected) in [
            (b"yarm.loglevel=0".as_slice(), Some(0u8)),
            (b"yarm.loglevel=7".as_slice(), Some(7)),
            (b"yarm.loglevel=debug".as_slice(), Some(7)),
            (b"yarm.loglevel=info".as_slice(), Some(6)),
            (b"yarm.loglevel=warn".as_slice(), Some(4)),
            (b"yarm.loglevel=emerg".as_slice(), Some(0)),
        ] {
            assert_eq!(
                parse_yarm_boot_options(raw).console_loglevel,
                expected,
                "{raw:?}"
            );
        }
    }

    #[test]
    fn stage108_loglevel_rejects_invalid_values_keeping_default() {
        for raw in [
            b"yarm.loglevel=8".as_slice(),
            b"yarm.loglevel=99".as_slice(),
            b"yarm.loglevel=".as_slice(),
            b"yarm.loglevel=verbose".as_slice(),
            b"yarm.loglevel=-1".as_slice(),
            b"loglevel=7".as_slice(), // non-yarm namespace ignored
            b"console=ttyS0 rdinit=/init".as_slice(), // absent
        ] {
            assert_eq!(
                parse_yarm_boot_options(raw).console_loglevel,
                None,
                "{raw:?} must leave the production default untouched"
            );
        }
    }

    #[test]
    fn stage108_loglevel_last_token_wins_including_invalid() {
        // Mirrors yarm.manifest semantics exactly: last token wins, and an
        // invalid last token clears back to None (production default).
        let parsed = parse_yarm_boot_options(b"yarm.loglevel=debug yarm.loglevel=3");
        assert_eq!(parsed.console_loglevel, Some(3));
        let parsed = parse_yarm_boot_options(b"yarm.loglevel=3 yarm.loglevel=bogus");
        assert_eq!(parsed.console_loglevel, None);
    }

    #[test]
    fn stage108_loglevel_does_not_disturb_manifest_parsing() {
        // RPi5 Stage1 / existing cmdline-semantics preservation: the new key
        // must not interfere with yarm.manifest or any non-yarm token.
        let parsed = parse_yarm_boot_options(
            b"console=ttyAMA0 yarm.loglevel=debug yarm.manifest=/boot/services-core.txt",
        );
        assert_eq!(
            parsed.manifest_path,
            Some(b"/boot/services-core.txt".as_slice())
        );
        assert_eq!(parsed.console_loglevel, Some(7));
    }

    #[test]
    fn stage108_capture_applies_loglevel_then_restores_default_capture_does_not() {
        use crate::kernel::printk::{LogLevel, console_loglevel, set_console_loglevel};
        // Capture WITH the knob: console loglevel changes.
        let _ = set_raw_cmdline_from_bytes(b"console=ttyS0 yarm.loglevel=debug");
        assert_eq!(console_loglevel(), LogLevel::Debug);
        // Restore default, then capture WITHOUT the knob: default untouched.
        set_console_loglevel(LogLevel::Info);
        let _ = set_raw_cmdline_from_bytes(b"console=ttyS0 rdinit=/init");
        assert_eq!(
            console_loglevel(),
            LogLevel::Info,
            "absent knob must leave the production default unchanged"
        );
    }

    #[test]
    fn parser_rejects_invalid_manifest_paths() {
        for raw in [
            b"yarm.manifest=relative".as_slice(),
            b"yarm.manifest=".as_slice(),
            b"yarm.manifest=/boot/control\x01path".as_slice(),
            b"yarm.manifest=\"/boot/has space\"".as_slice(),
        ] {
            assert_eq!(parse_yarm_boot_options(raw).manifest_path, None, "{raw:?}");
        }
    }

    #[test]
    fn platform_phase_and_cpu_options_parse_with_qemu_preserving_defaults() {
        let defaults = parse_yarm_boot_options(b"");
        assert_eq!(defaults.platform, PlatformOption::Auto);
        assert_eq!(defaults.boot_phase, BootPhase::Kernel);
        assert_eq!(defaults.max_cpus, None);

        let parsed =
            parse_yarm_boot_options(b"yarm.platform=rpi5 yarm.boot_phase=uart yarm.max_cpus=1");
        assert_eq!(parsed.platform, PlatformOption::Rpi5);
        assert_eq!(parsed.boot_phase, BootPhase::Uart);
        assert_eq!(parsed.max_cpus, Some(1));
    }

    #[test]
    fn recognized_boot_options_are_last_wins_and_invalid_values_are_ignored() {
        let parsed = parse_yarm_boot_options(
            b"yarm.platform=qemu-virt yarm.platform=rpi5 yarm.boot_phase=dtb \
              yarm.boot_phase=bogus yarm.max_cpus=4 yarm.max_cpus=0",
        );
        assert_eq!(parsed.platform, PlatformOption::Rpi5);
        assert_eq!(parsed.boot_phase, BootPhase::Dtb);
        assert_eq!(parsed.max_cpus, Some(4));
    }

    // Stage 159: the userspace IPC recv-v2 oracle exercise gate parses as a
    // standard bool knob, defaults to None (off), and is independent of the
    // other yarm.* knobs.
    #[test]
    fn ipc_recv_proof_knob_parses_and_defaults_off() {
        assert_eq!(parse_yarm_boot_options(b"").ipc_recv_proof, None);
        assert_eq!(
            parse_yarm_boot_options(b"yarm.ipc_recv_proof=1").ipc_recv_proof,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.ipc_recv_proof=0").ipc_recv_proof,
            Some(false)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.ipc_recv_proof=bogus").ipc_recv_proof,
            None
        );
        // Does not collide with the other knobs.
        let parsed = parse_yarm_boot_options(
            b"yarm.loglevel=info yarm.d6_switch_proof=1 yarm.ipc_recv_proof=true",
        );
        assert_eq!(parsed.ipc_recv_proof, Some(true));
        assert_eq!(parsed.d6_switch_proof, Some(true));
    }

    // Stage 163: the sender-wake SUB-knob parses as a standard bool knob, defaults
    // to None (off), and is independent of the base ipc_recv_proof knob — the two
    // keys must not alias (one is a prefix of the other).
    #[test]
    fn ipc_recv_proof_sender_wake_subknob_parses_and_defaults_off() {
        assert_eq!(
            parse_yarm_boot_options(b"").ipc_recv_proof_sender_wake,
            None
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.ipc_recv_proof_sender_wake=1")
                .ipc_recv_proof_sender_wake,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.ipc_recv_proof_sender_wake=0")
                .ipc_recv_proof_sender_wake,
            Some(false)
        );
        // The base knob alone must NOT set the sub-knob (no prefix aliasing).
        let base_only = parse_yarm_boot_options(b"yarm.ipc_recv_proof=1");
        assert_eq!(base_only.ipc_recv_proof, Some(true));
        assert_eq!(base_only.ipc_recv_proof_sender_wake, None);
        // Both together parse independently.
        let both =
            parse_yarm_boot_options(b"yarm.ipc_recv_proof=1 yarm.ipc_recv_proof_sender_wake=1");
        assert_eq!(both.ipc_recv_proof, Some(true));
        assert_eq!(both.ipc_recv_proof_sender_wake, Some(true));
    }

    // Stage 195C: the AArch64 FutexWake live-oracle knob parses as a standard bool knob,
    // defaults to None (off), and is fully independent of every IPC-proof knob (no aliasing).
    #[test]
    fn aarch64_futex_wake_oracle_knob_parses_and_defaults_off() {
        assert_eq!(parse_yarm_boot_options(b"").aarch64_futex_wake_oracle, None);
        assert_eq!(
            parse_yarm_boot_options(b"yarm.aarch64_futex_wake_oracle=1").aarch64_futex_wake_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.aarch64_futex_wake_oracle=0").aarch64_futex_wake_oracle,
            Some(false)
        );
        // Independent of the IPC-proof knobs (no prefix aliasing in either direction).
        let ipc_only = parse_yarm_boot_options(b"yarm.ipc_recv_proof=1");
        assert_eq!(ipc_only.aarch64_futex_wake_oracle, None);
        let oracle_only = parse_yarm_boot_options(b"yarm.aarch64_futex_wake_oracle=1");
        assert_eq!(oracle_only.ipc_recv_proof, None);
        assert_eq!(oracle_only.ipc_recv_proof_sender_wake, None);
        // Both together parse independently.
        let both =
            parse_yarm_boot_options(b"yarm.ipc_recv_proof=1 yarm.aarch64_futex_wake_oracle=1");
        assert_eq!(both.ipc_recv_proof, Some(true));
        assert_eq!(both.aarch64_futex_wake_oracle, Some(true));
    }

    // Stage 195E: the AArch64 FutexWait queue-advancing oracle knob parses as a standard bool
    // knob, defaults to None (off), and is independent of the FutexWake oracle knob.
    #[test]
    fn aarch64_futex_wait_oracle_knob_parses_and_defaults_off() {
        assert_eq!(parse_yarm_boot_options(b"").aarch64_futex_wait_oracle, None);
        assert_eq!(
            parse_yarm_boot_options(b"yarm.aarch64_futex_wait_oracle=1").aarch64_futex_wait_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.aarch64_futex_wait_oracle=0").aarch64_futex_wait_oracle,
            Some(false)
        );
        // Independent of the FutexWake oracle knob (no prefix aliasing in either direction).
        let wait_only = parse_yarm_boot_options(b"yarm.aarch64_futex_wait_oracle=1");
        assert_eq!(wait_only.aarch64_futex_wake_oracle, None);
        let wake_only = parse_yarm_boot_options(b"yarm.aarch64_futex_wake_oracle=1");
        assert_eq!(wake_only.aarch64_futex_wait_oracle, None);
    }

    // Stage 195F: the AArch64 FutexWait NO-INCOMING idle-oracle knob parses as a standard bool
    // knob, defaults to None (off), and is independent of the switch-oracle knob.
    #[test]
    fn aarch64_futex_wait_idle_oracle_knob_parses_and_defaults_off() {
        assert_eq!(
            parse_yarm_boot_options(b"").aarch64_futex_wait_idle_oracle,
            None
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.aarch64_futex_wait_idle_oracle=1")
                .aarch64_futex_wait_idle_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.aarch64_futex_wait_idle_oracle=0")
                .aarch64_futex_wait_idle_oracle,
            Some(false)
        );
        // Independent of the switch-oracle knob (no prefix aliasing in either direction).
        let idle_only = parse_yarm_boot_options(b"yarm.aarch64_futex_wait_idle_oracle=1");
        assert_eq!(idle_only.aarch64_futex_wait_oracle, None);
        let switch_only = parse_yarm_boot_options(b"yarm.aarch64_futex_wait_oracle=1");
        assert_eq!(switch_only.aarch64_futex_wait_idle_oracle, None);
    }

    // Stage 195G: the AArch64 Yield two-task + lone-task oracle knobs parse as standard bool
    // knobs, default to None (off), and are independent of each other.
    #[test]
    fn aarch64_terminal_fault_oracle_knob_parses_and_defaults_off() {
        // Default-off: an empty cmdline, and a normal boot cmdline, must both leave it unset so
        // the service chain never takes the deliberate fault.
        assert_eq!(
            parse_yarm_boot_options(b"").aarch64_terminal_fault_oracle,
            None
        );
        assert_eq!(
            parse_yarm_boot_options(b"console=ttyS0 rdinit=/init").aarch64_terminal_fault_oracle,
            None
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.aarch64_terminal_fault_oracle=1")
                .aarch64_terminal_fault_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.aarch64_terminal_fault_oracle=0")
                .aarch64_terminal_fault_oracle,
            Some(false)
        );
        // No prefix aliasing against the neighbouring AArch64 oracle knobs, in either direction.
        let tf = parse_yarm_boot_options(b"yarm.aarch64_terminal_fault_oracle=1");
        assert_eq!(tf.aarch64_yield_oracle, None);
        assert_eq!(tf.aarch64_yield_lone_oracle, None);
        let yl = parse_yarm_boot_options(b"yarm.aarch64_yield_lone_oracle=1");
        assert_eq!(yl.aarch64_terminal_fault_oracle, None);
    }

    #[test]
    fn aarch64_yield_oracle_knobs_parse_and_default_off() {
        assert_eq!(parse_yarm_boot_options(b"").aarch64_yield_oracle, None);
        assert_eq!(parse_yarm_boot_options(b"").aarch64_yield_lone_oracle, None);
        assert_eq!(
            parse_yarm_boot_options(b"yarm.aarch64_yield_oracle=1").aarch64_yield_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.aarch64_yield_lone_oracle=1").aarch64_yield_lone_oracle,
            Some(true)
        );
        // Independent (no prefix aliasing in either direction).
        let two = parse_yarm_boot_options(b"yarm.aarch64_yield_oracle=1");
        assert_eq!(two.aarch64_yield_lone_oracle, None);
        let lone = parse_yarm_boot_options(b"yarm.aarch64_yield_lone_oracle=1");
        assert_eq!(lone.aarch64_yield_oracle, None);
    }

    // Stage 196A: the RISC-V post-lock-drain foundation oracle knob parses independently and
    // defaults off (None). It must not prefix-alias any aarch64 oracle knob in either direction.
    #[test]
    fn riscv64_post_lock_foundation_oracle_knob_parses_and_defaults_off() {
        assert_eq!(
            parse_yarm_boot_options(b"").riscv64_post_lock_foundation_oracle,
            None
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.riscv64_post_lock_foundation_oracle=1")
                .riscv64_post_lock_foundation_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.riscv64_post_lock_foundation_oracle=0")
                .riscv64_post_lock_foundation_oracle,
            Some(false)
        );
        // Independent of the aarch64 oracle knobs (no cross-arch aliasing).
        let riscv = parse_yarm_boot_options(b"yarm.riscv64_post_lock_foundation_oracle=1");
        assert_eq!(riscv.aarch64_yield_oracle, None);
        assert_eq!(riscv.aarch64_futex_wait_idle_oracle, None);
        // The 196C FutexWake oracle knob is independent of the 196A foundation oracle knob.
        assert_eq!(riscv.riscv64_futex_wake_oracle, None);
    }

    // Stage 197A: the x86_64 FutexWake live-oracle knob parses independently and defaults off.
    #[test]
    fn x86_64_futex_wake_oracle_knob_parses_and_defaults_off() {
        assert_eq!(parse_yarm_boot_options(b"").x86_64_futex_wake_oracle, None);
        assert_eq!(
            parse_yarm_boot_options(b"yarm.x86_64_futex_wake_oracle=1").x86_64_futex_wake_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.x86_64_futex_wake_oracle=0").x86_64_futex_wake_oracle,
            Some(false)
        );
        // Independent of the RISC-V FutexWake knob (no cross-arch aliasing).
        let x = parse_yarm_boot_options(b"yarm.x86_64_futex_wake_oracle=1");
        assert_eq!(x.riscv64_futex_wake_oracle, None);
    }

    // Stage 198E3C1: the x86_64 DIRECT shared-region live-oracle knob parses independently and
    // defaults off, and does not alias the FutexWake knob or any non-x86 arch knob.
    #[test]
    fn x86_64_shared_region_direct_oracle_knob_parses_and_defaults_off() {
        assert_eq!(
            parse_yarm_boot_options(b"").x86_64_shared_region_direct_oracle,
            None
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.x86_64_shared_region_direct_oracle=1")
                .x86_64_shared_region_direct_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.x86_64_shared_region_direct_oracle=0")
                .x86_64_shared_region_direct_oracle,
            Some(false)
        );
        // Independent of the FutexWake knob and never aliases a non-x86 arch.
        let x = parse_yarm_boot_options(b"yarm.x86_64_shared_region_direct_oracle=1");
        assert_eq!(x.x86_64_futex_wake_oracle, None);
        assert_eq!(x.riscv64_futex_wake_oracle, None);
        // Selecting the x86 knob never arms the AArch64 shared-region knob.
        assert_eq!(x.aarch64_shared_region_direct_oracle, None);
    }

    // Stage 198E3C2B: the AArch64 DIRECT shared-region live-oracle knob parses independently and
    // defaults off, and does not alias the x86_64 shared-region knob or any non-AArch64 arch knob.
    #[test]
    fn aarch64_shared_region_direct_oracle_knob_parses_and_defaults_off() {
        assert_eq!(
            parse_yarm_boot_options(b"").aarch64_shared_region_direct_oracle,
            None
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.aarch64_shared_region_direct_oracle=1")
                .aarch64_shared_region_direct_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.aarch64_shared_region_direct_oracle=0")
                .aarch64_shared_region_direct_oracle,
            Some(false)
        );
        // Independent of the x86 shared-region knob and never aliases a non-AArch64 arch.
        let a = parse_yarm_boot_options(b"yarm.aarch64_shared_region_direct_oracle=1");
        assert_eq!(a.x86_64_shared_region_direct_oracle, None);
        assert_eq!(a.riscv64_futex_wake_oracle, None);
        // Selecting the AArch64 knob never arms the RISC-V shared-region knob.
        assert_eq!(a.riscv_shared_region_direct_oracle, None);
    }

    // Stage 198E3C2C: the RISC-V DIRECT shared-region live-oracle knob parses independently and
    // defaults off, and does not alias the x86_64/AArch64 shared-region knobs or any other arch knob.
    #[test]
    fn riscv_shared_region_direct_oracle_knob_parses_and_defaults_off() {
        assert_eq!(
            parse_yarm_boot_options(b"").riscv_shared_region_direct_oracle,
            None
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.riscv_shared_region_direct_oracle=1")
                .riscv_shared_region_direct_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.riscv_shared_region_direct_oracle=0")
                .riscv_shared_region_direct_oracle,
            Some(false)
        );
        // Independent of the x86/AArch64 shared-region knobs and never aliases another arch knob.
        let r = parse_yarm_boot_options(b"yarm.riscv_shared_region_direct_oracle=1");
        assert_eq!(r.x86_64_shared_region_direct_oracle, None);
        assert_eq!(r.aarch64_shared_region_direct_oracle, None);
        assert_eq!(r.riscv64_futex_wake_oracle, None);
    }

    // Stage 196C: the RISC-V FutexWake live-oracle knob parses independently and defaults off.
    #[test]
    fn riscv64_futex_wake_oracle_knob_parses_and_defaults_off() {
        assert_eq!(parse_yarm_boot_options(b"").riscv64_futex_wake_oracle, None);
        assert_eq!(
            parse_yarm_boot_options(b"yarm.riscv64_futex_wake_oracle=1").riscv64_futex_wake_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.riscv64_futex_wake_oracle=0").riscv64_futex_wake_oracle,
            Some(false)
        );
        // Independent of the foundation oracle knob (no prefix aliasing).
        let fw = parse_yarm_boot_options(b"yarm.riscv64_futex_wake_oracle=1");
        assert_eq!(fw.riscv64_post_lock_foundation_oracle, None);
        assert_eq!(fw.riscv64_queue_switch_foundation_oracle, None);
    }

    // Stage 196D: the RISC-V queue-switch foundation oracle knob parses independently, defaults
    // off, and does not alias the 196A/196C oracle knobs in either direction.
    #[test]
    fn riscv64_queue_switch_foundation_oracle_knob_parses_and_defaults_off() {
        assert_eq!(
            parse_yarm_boot_options(b"").riscv64_queue_switch_foundation_oracle,
            None
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.riscv64_queue_switch_foundation_oracle=1")
                .riscv64_queue_switch_foundation_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.riscv64_queue_switch_foundation_oracle=0")
                .riscv64_queue_switch_foundation_oracle,
            Some(false)
        );
        let qs = parse_yarm_boot_options(b"yarm.riscv64_queue_switch_foundation_oracle=1");
        assert_eq!(qs.riscv64_futex_wake_oracle, None);
        assert_eq!(qs.riscv64_post_lock_foundation_oracle, None);
        // The 196E FutexWait oracle knob is independent of the 196D foundation knob.
        assert_eq!(qs.riscv64_futex_wait_oracle, None);
    }

    // Stage 196E: the RISC-V FutexWait retirement oracle knob parses independently, defaults
    // off, and does not alias the 196C/196D oracle knobs in either direction.
    #[test]
    fn riscv64_futex_wait_oracle_knob_parses_and_defaults_off() {
        assert_eq!(parse_yarm_boot_options(b"").riscv64_futex_wait_oracle, None);
        assert_eq!(
            parse_yarm_boot_options(b"yarm.riscv64_futex_wait_oracle=1").riscv64_futex_wait_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.riscv64_futex_wait_oracle=0").riscv64_futex_wait_oracle,
            Some(false)
        );
        let fw = parse_yarm_boot_options(b"yarm.riscv64_futex_wait_oracle=1");
        assert_eq!(fw.riscv64_futex_wake_oracle, None);
        assert_eq!(fw.riscv64_queue_switch_foundation_oracle, None);
        // The 196F idle-oracle knob is independent of the switch-oracle knob.
        assert_eq!(fw.riscv64_futex_wait_idle_oracle, None);
    }

    // Stage 196F: the RISC-V FutexWait no-incoming IDLE-oracle knob parses independently and
    // defaults off, independent of the switch-oracle knob in either direction.
    #[test]
    fn riscv64_futex_wait_idle_oracle_knob_parses_and_defaults_off() {
        assert_eq!(
            parse_yarm_boot_options(b"").riscv64_futex_wait_idle_oracle,
            None
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.riscv64_futex_wait_idle_oracle=1")
                .riscv64_futex_wait_idle_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.riscv64_futex_wait_idle_oracle=0")
                .riscv64_futex_wait_idle_oracle,
            Some(false)
        );
        let idle = parse_yarm_boot_options(b"yarm.riscv64_futex_wait_idle_oracle=1");
        assert_eq!(idle.riscv64_futex_wait_oracle, None);
    }

    // Stage 196G: the RISC-V Yield two-task + lone-task oracle knobs parse independently, default
    // off, and do not alias each other or the FutexWait knobs.
    #[test]
    fn riscv64_yield_oracle_knobs_parse_and_default_off() {
        assert_eq!(
            parse_yarm_boot_options(b"").riscv64_yield_two_task_oracle,
            None
        );
        assert_eq!(
            parse_yarm_boot_options(b"").riscv64_yield_lone_task_oracle,
            None
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.riscv64_yield_two_task_oracle=1")
                .riscv64_yield_two_task_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.riscv64_yield_lone_task_oracle=1")
                .riscv64_yield_lone_task_oracle,
            Some(true)
        );
        let two = parse_yarm_boot_options(b"yarm.riscv64_yield_two_task_oracle=1");
        assert_eq!(two.riscv64_yield_lone_task_oracle, None);
        assert_eq!(two.riscv64_futex_wait_oracle, None);
        let lone = parse_yarm_boot_options(b"yarm.riscv64_yield_lone_task_oracle=1");
        assert_eq!(lone.riscv64_yield_two_task_oracle, None);
    }

    // Stage 193B: the send-plain-oracle SUB-knob parses as a standard bool knob,
    // defaults to None (off), is independent of the base ipc_recv_proof knob, and
    // does NOT alias the sender-wake sub-knob.
    #[test]
    fn ipc_send_plain_oracle_subknob_parses_and_defaults_off() {
        assert_eq!(parse_yarm_boot_options(b"").ipc_send_plain_oracle, None);
        assert_eq!(
            parse_yarm_boot_options(b"yarm.ipc_send_plain_oracle=1").ipc_send_plain_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.ipc_send_plain_oracle=0").ipc_send_plain_oracle,
            Some(false)
        );
        // The base knob alone must NOT set the sub-knob.
        let base_only = parse_yarm_boot_options(b"yarm.ipc_recv_proof=1");
        assert_eq!(base_only.ipc_send_plain_oracle, None);
        // The two sub-knobs are independent (no aliasing).
        let sw_only = parse_yarm_boot_options(b"yarm.ipc_recv_proof_sender_wake=1");
        assert_eq!(sw_only.ipc_send_plain_oracle, None);
        let both = parse_yarm_boot_options(b"yarm.ipc_recv_proof=1 yarm.ipc_send_plain_oracle=1");
        assert_eq!(both.ipc_recv_proof, Some(true));
        assert_eq!(both.ipc_send_plain_oracle, Some(true));
        assert_eq!(both.ipc_recv_proof_sender_wake, None);
    }

    // Stage 193C: the cap-oracle SUB-knob parses as a standard bool knob, defaults
    // to None (off), and does NOT alias the plain oracle or sender-wake sub-knobs.
    #[test]
    fn ipc_send_cap_oracle_subknob_parses_and_defaults_off() {
        assert_eq!(parse_yarm_boot_options(b"").ipc_send_cap_oracle, None);
        assert_eq!(
            parse_yarm_boot_options(b"yarm.ipc_send_cap_oracle=1").ipc_send_cap_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.ipc_send_cap_oracle=0").ipc_send_cap_oracle,
            Some(false)
        );
        // No aliasing with the plain oracle sub-knob.
        let plain_only = parse_yarm_boot_options(b"yarm.ipc_send_plain_oracle=1");
        assert_eq!(plain_only.ipc_send_cap_oracle, None);
        let cap_only = parse_yarm_boot_options(b"yarm.ipc_send_cap_oracle=1");
        assert_eq!(cap_only.ipc_send_plain_oracle, None);
        let both = parse_yarm_boot_options(b"yarm.ipc_recv_proof=1 yarm.ipc_send_cap_oracle=1");
        assert_eq!(both.ipc_recv_proof, Some(true));
        assert_eq!(both.ipc_send_cap_oracle, Some(true));
    }

    // Stage 193D: the reply-cap-oracle SUB-knob parses as a standard bool knob,
    // defaults to None (off), and does NOT alias the plain/cap/sender-wake sub-knobs.
    #[test]
    fn ipc_send_reply_cap_oracle_subknob_parses_and_defaults_off() {
        assert_eq!(parse_yarm_boot_options(b"").ipc_send_reply_cap_oracle, None);
        assert_eq!(
            parse_yarm_boot_options(b"yarm.ipc_send_reply_cap_oracle=1").ipc_send_reply_cap_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.ipc_send_reply_cap_oracle=0").ipc_send_reply_cap_oracle,
            Some(false)
        );
        // No aliasing with the cap oracle sub-knob (one key is not a prefix of the other).
        let cap_only = parse_yarm_boot_options(b"yarm.ipc_send_cap_oracle=1");
        assert_eq!(cap_only.ipc_send_reply_cap_oracle, None);
        let reply_only = parse_yarm_boot_options(b"yarm.ipc_send_reply_cap_oracle=1");
        assert_eq!(reply_only.ipc_send_cap_oracle, None);
        let both =
            parse_yarm_boot_options(b"yarm.ipc_recv_proof=1 yarm.ipc_send_reply_cap_oracle=1");
        assert_eq!(both.ipc_recv_proof, Some(true));
        assert_eq!(both.ipc_send_reply_cap_oracle, Some(true));
    }

    // Stage 193E: the enqueue-oracle SUB-knob parses as a standard bool knob, defaults
    // to None (off), and does NOT alias the reply-cap sub-knob.
    #[test]
    fn ipc_send_enqueue_oracle_subknob_parses_and_defaults_off() {
        assert_eq!(parse_yarm_boot_options(b"").ipc_send_enqueue_oracle, None);
        assert_eq!(
            parse_yarm_boot_options(b"yarm.ipc_send_enqueue_oracle=1").ipc_send_enqueue_oracle,
            Some(true)
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.ipc_send_enqueue_oracle=0").ipc_send_enqueue_oracle,
            Some(false)
        );
        let reply_only = parse_yarm_boot_options(b"yarm.ipc_send_reply_cap_oracle=1");
        assert_eq!(reply_only.ipc_send_enqueue_oracle, None);
        let both = parse_yarm_boot_options(b"yarm.ipc_recv_proof=1 yarm.ipc_send_enqueue_oracle=1");
        assert_eq!(both.ipc_recv_proof, Some(true));
        assert_eq!(both.ipc_send_enqueue_oracle, Some(true));
    }

    // Stage 193F: the cap-enqueue-oracle SUB-knob parses as a standard bool knob, defaults
    // to None (off), and does NOT alias the plain enqueue sub-knob (one key is a prefix).
    #[test]
    fn ipc_send_cap_enqueue_oracle_subknob_parses_and_defaults_off() {
        assert_eq!(
            parse_yarm_boot_options(b"").ipc_send_cap_enqueue_oracle,
            None
        );
        assert_eq!(
            parse_yarm_boot_options(b"yarm.ipc_send_cap_enqueue_oracle=1")
                .ipc_send_cap_enqueue_oracle,
            Some(true)
        );
        // The plain enqueue knob must NOT set the cap-enqueue knob (no prefix aliasing).
        let plain_only = parse_yarm_boot_options(b"yarm.ipc_send_enqueue_oracle=1");
        assert_eq!(plain_only.ipc_send_cap_enqueue_oracle, None);
        let cap_only = parse_yarm_boot_options(b"yarm.ipc_send_cap_enqueue_oracle=1");
        assert_eq!(cap_only.ipc_send_enqueue_oracle, None);
        let both =
            parse_yarm_boot_options(b"yarm.ipc_recv_proof=1 yarm.ipc_send_cap_enqueue_oracle=1");
        assert_eq!(both.ipc_recv_proof, Some(true));
        assert_eq!(both.ipc_send_cap_enqueue_oracle, Some(true));
    }
}
