// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

/// AP-SCHED1/2/3 — the production AP-scheduling witness's port-neutral half (provisioning,
/// observation words, the causal record, the reaper, the dump). Compiled only with a port's
/// witness feature (`riscv64-` / `aarch64-` / `x86-apsched-witness`); no default or
/// production profile carries it.
#[cfg(all(
    feature = "apsched-witness",
    not(feature = "hosted-dev"),
    any(
        target_arch = "riscv64",
        target_arch = "aarch64",
        target_arch = "x86_64"
    )
))]
pub mod apsched_witness;
pub mod boot;
pub(crate) mod boot_command_line;
pub mod cap_transfer_split;
pub mod capabilities;
/// QEMU-CONTEXT1 §3 — the kernel half of the user execution-state witness (markers only).
#[cfg(any(test, feature = "context1-witness"))]
pub mod context_witness;
pub mod deadline_token;
pub mod direct_ack_census;
pub mod direct_ack_store;
pub mod direct_dispatch;
pub mod direct_disposition;
pub mod direct_eligibility;
pub mod direct_ipc_counters;
pub mod direct_ipc_seal;
pub mod dispatch_post_work;
pub mod frame_allocator;
pub mod global_allocator;
pub mod idle_boundary;
pub mod ipc;
pub mod ipccall_direct;
pub mod ipccall_direct_txn;
/// KTHREAD1-ACCEPTANCE §2 — the kernel-thread window of the device-interrupt witnesses
/// (default-off; layered on one port's device-interrupt witness).
#[cfg(all(
    feature = "kthread-irq-witness",
    not(feature = "hosted-dev"),
    any(
        all(target_arch = "riscv64", feature = "riscv-uart-irq-witness"),
        all(target_arch = "aarch64", feature = "aarch64-pl011-irq-witness"),
        all(target_arch = "x86_64", feature = "x86_64-uart-irq-witness")
    )
))]
pub mod kirq_witness;
pub mod kthread;
#[cfg(feature = "kthread1-witness")]
pub mod kthread_witness;
#[cfg(all(feature = "rt-sched-witness", not(feature = "hosted-dev")))]
pub mod rt_witness;
#[cfg(any(test, feature = "sched-time-witness", feature = "futex-time-witness"))]
pub(crate) mod sat_witness;
#[cfg(feature = "futex-seal-witness")]
pub mod seal_witness;
#[cfg(feature = "sched-time-witness")]
pub mod sleep_witness;

/// The selection owner's hook for [`kirq_witness`]: compiled with the feature, and a no-op unless
/// the port's device-interrupt witness is compiled too.
#[cfg(feature = "kthread-irq-witness")]
#[inline(always)]
pub(crate) fn kirq_witness_maybe_start(
    _shared: &crate::runtime::SharedKernel,
    _cpu: crate::kernel::scheduler::CpuId,
) {
    #[cfg(all(
        not(feature = "hosted-dev"),
        any(
            all(target_arch = "riscv64", feature = "riscv-uart-irq-witness"),
            all(target_arch = "aarch64", feature = "aarch64-pl011-irq-witness"),
            all(target_arch = "x86_64", feature = "x86_64-uart-irq-witness")
        )
    ))]
    kirq_witness::maybe_start(_shared, _cpu);
}
pub mod lock;
/// SCHED-LOCK1 — the QEMU independence and wake witness (default-off; layered on the AP-scheduling
/// witness, whose workload it runs on). No default or production profile carries it.
#[cfg(all(
    feature = "sched-lock1-witness",
    not(feature = "hosted-dev"),
    any(
        target_arch = "riscv64",
        target_arch = "aarch64",
        target_arch = "x86_64"
    )
))]
pub mod schedlock1_witness;
// VR1-F2: the directed live interleaving for NR 6's queued-lane settlement (default-off; its
#[cfg(any(test, feature = "nr6-settle-witness"))] // probe's state machine is hosted-tested)
pub(crate) mod nr6_settle_witness;
// IPC-LEASE1: the directed live acknowledgement-ownership witness (default-off).
#[cfg(all(feature = "ipc-lease1-witness", not(feature = "hosted-dev")))]
pub(crate) mod ipc_lease1_witness;
// VM-SHARED2: the live fork-exclusion witness (default-off).
pub mod ticket_lock;
#[cfg(all(feature = "vm-shared2-witness", not(feature = "hosted-dev")))]
pub(crate) mod vm_shared2_witness;
// SCHED-LOCK1-ORDER1: the witness's in-hold membership rule, a pure function of record order —
// compiled with the witness and into the hosted tests, which pin its boundary deterministically.
#[cfg(any(test, feature = "sched-lock1-witness"))]
pub(crate) mod schedlock1_hold_order;
// QEMU-LOCK1: the real subdomain-lock contention / interrupt-progress witness. Default off.
#[cfg(feature = "riscv64-lock1-witness")]
pub mod lock1_witness;
// QEMU-LOCK2: the AArch64 twin — the same lock, SGI work attributed at the GICv2. Default off.
#[cfg(feature = "aarch64-lock2-witness")]
pub mod lock2_witness;
// QEMU-LOCK3: the x86_64 twin — the same lock, the reschedule IPI attributed at the local APIC.
#[cfg(feature = "x86_64-lock3-witness")]
pub mod lock3_witness;
// The facade `SpinLockIrq` calls for the one witnessed lock (exactly one of LOCK1/2/3).
#[cfg(feature = "lock-witness")]
pub mod lock_witness;
#[cfg(any(
    feature = "aarch64-overtaken-witness",
    feature = "x86-overtaken-witness"
))]
pub mod overtaken_witness;
pub mod printk;
pub mod process;
pub mod recv_core;
pub mod recv_waiter_split;
#[cfg(test)]
#[path = "rt_sched1a_tests/tests.rs"]
mod rt_sched1a_tests;
#[cfg(test)]
#[path = "rt_sched1b_tests/tests.rs"]
mod rt_sched1b_tests;
pub mod sched_budget;
#[cfg(test)]
#[path = "sched_fair1_tests/tests.rs"]
mod sched_fair1_tests;
#[cfg(test)]
#[path = "sched_lock1_tests/tests.rs"]
mod sched_lock1_tests;
#[cfg(test)]
#[path = "sched_lock2a_tests/tests.rs"]
mod sched_lock2a_tests;
#[cfg(test)]
#[path = "sched_lock2b_tests/tests.rs"]
mod sched_lock2b_tests;
pub mod scheduler;
pub mod scheduler_timer;
pub mod smp;
/// Stage 199D-WA3A — production-enforced exact task status transitions.
pub mod spawn_reservation;
/// VFS-RING1 recovery — the supervisor startup query's evidence on the quiet console.
pub mod startup_query_evidence;
pub mod syscall;
pub mod syscall_split;
pub mod task;
/// U9-SPAWN1 SP-1: THE task-enqueue policy and its rank-1 commit.
pub(crate) mod task_enqueue;
pub(crate) mod task_transition;
pub mod terminal_ownership;
pub mod time;
/// SCHED-TIME-FOUNDATION1 B — CLOCK_MONOTONIC / CLOCK_REALTIME in nanoseconds.
pub mod timekeeping;
pub mod topology;
pub mod trap;
pub mod trapframe;
/// QEMU-CONTEXT1 §2 — per-task user FP/SIMD and control-state homes, and their pure rules.
pub mod user_fpu;
pub mod vm;

pub use boot::{Bootstrap, KernelState};
pub use yarm_ipc_abi::{driver_abi, process_abi, vfs_abi};
