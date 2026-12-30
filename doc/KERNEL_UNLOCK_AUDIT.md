<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->

# YARM Kernel-Unlock Audit

**Evidence-based audit of the broad `SpinLock<KernelState>` ("global lock") and the
canonical roadmap to full kernel unlocking.**

This document is generated from the source tree, not from prior stage reports. Where a
prior report and the source disagree, the source wins and the disagreement is recorded.

**The canonical stage definitions for 199C–205D are owner-supplied and authoritative.**
They live in `doc/KERNEL_UNLOCKING.md` §0 and are reproduced in status form in §3 here.
Historical stage numbering (`199A2D2C2B3`, `200D-2B1D5B`, and the historical `200A`/`200B`/
`200C`) is **not** a progress measure and is retained only as commit-evidence. **A
historical stage carrying the same number does not complete the canonical stage unless it
satisfies the canonical definition.**

> **Correction notice.** The first revision of this document (Pass 6, commit `f8a3c04`)
> invented a stage ladder by grouping recent branch history under the 199C–205D numbers.
> That was wrong in a specific and consequential way: it mapped the historical
> reply-timeout stages onto canonical `200A`/`200B`/`200C` and reported them **COMPLETE**,
> when canonical 200A–200C are the **capability** subsystem stages and have essentially no
> production wiring. It also placed defect retirement in `205A`, which is a reporting
> stage. Every status in §3 has been recalculated from source against the owner-supplied
> definitions.

---

## 0. Audited baseline

| Item | Value |
|------|-------|
| Audited branch | `claude/kernel-unlock-audit-i7nt1t` |
| Audited commit | `757993b699b309dafdb3d17c428380c08d7fc9f7` |
| Audited tree | `1118b61b74588e73b0dc235dc96086ec7488257c` |
| `main` | `757993b699b309dafdb3d17c428380c08d7fc9f7` |
| `origin/main` | `757993b699b309dafdb3d17c428380c08d7fc9f7` |
| `main == origin/main` | **verified** |
| Working tree | clean at audit time |
| QEMU runs performed | **none** (out of scope for this audit) |

> **Preflight correction.** At session start the local `main` ref was stale at
> `1b100cc1540e7f3282b67bc7ec3833b7cf71cdea` (tree `d49beacd`) — 46 commits behind the
> remote. `git ls-remote --heads origin` reported `refs/heads/main = 757993b`, and an
> explicit `git fetch origin main` advanced `origin/main` `1b100cc..757993b`. Local `main`
> was then fast-forwarded to `origin/main`. **Every statement in this document describes
> `757993b`.** An audit taken against the stale `1b100cc` would have missed all of Stage
> 200C2C (the three-architecture reply-timeout matrix), all of Stage 200D (server death and
> `ExitCurrentTask`), and the entire `OwnerRevalidation` contract.

### Hosted validation actually executed for this audit

| Command | Result |
|---------|--------|
| `cargo test --lib -- --test-threads=1` | **ok — 3729 passed, 0 failed, 2 ignored** |
| `cargo test --tests -- --test-threads=1` | **ok — 3881 passed, 0 failed** (3729 lib + 152 integration, default features) |
| `cargo test --lib` (default parallel harness) | **completes — no abort in 5 of 5 runs**; 58–71 logical assertion failures remain, count varying per run |
| `cargo test --tests --features ipc-reply-timeout-oracle-core -- --test-threads=1` | **ok — 4045 passed, 0 failed** |
| all 13 repository gate scripts | **13 of 13 pass** (§3.10) |
| `cargo check` — x86_64 / AArch64 / RISC-V bare-metal `kernel_boot` | **clean** |
| `cargo check` — x86_64 / AArch64 / RISC-V freestanding `crash_test_srv` | **clean** |
| `cargo fmt --check`, `git diff --check` | **clean** |

**The parallel abort is fixed.** The first revision of this audit recorded
`cargo test --lib` aborting with `double free or corruption` / SIGABRT on 3 of 3 attempts
and listed it as a blocker. That was a real memory-safety bug with three independent
cross-test aliasing causes; the fixes were transplanted from `889026f3` and every parallel
run now reaches a normal test-result line. See `doc/KERNEL_TEST_RULES.md` Rule H1 for the
three causes and the surviving constraint.

What remains under a parallel harness is **logical** shared-machine contention, not memory
unsafety: modules that share process-global counters and one-shot latches
(`stage200d1_server_death` 11, `stage200c_reply_timeout_transaction` 8,
`stage198e3b2b_drain_switch` 8, `stage200d2a_deferred_death` 7, and ~15 more) fail
non-deterministically when run concurrently. Every "hosted evidence" claim in this document
is therefore still a **single-threaded** claim.

**This is test-infrastructure debt, not canonical Stage 205C work.** 205C is a
*long-running concurrency torture* of the running kernel — sustained IPC / spawn / exit /
reap / fork / VM / cap / futex / timeout / IRQ / restart load, with lock-rank violations,
duplicate current task, duplicate queue membership, cap-refcount anomalies and the various
leak counters all required to be zero. What fails here is the *hosted test corpus* sharing
process-global fixtures with itself. Removing that contention is a prerequisite for using
the hosted suite as a concurrency harness, and it may therefore **precede or support** 205C,
but it proves nothing about the kernel and closes no part of the stage. Do not report it as
205C progress.

---

## 1. Broad-lock census

### 1.1 What counts as the broad lock

> **BROAD-LOCK-RETIREMENT1 — the broad lock is DELETED.** `state: SpinLock<KernelState>`,
> `SharedKernel::with` and `SharedKernel::with_cpu` no longer exist in any production build. The
> state lives in a lock-free cell (`KernelStateCell`) whose only opening is the private raw
> `SharedKernel::state_ptr()`; boot owns it through the `BootExclusive` token until publication;
> the hosted suite keeps `with` / `with_cpu` / `lock` under exactly `#[cfg(test)]`. The census
> below is kept as the historical record it was; its current form has four kinds — production
> broad acquisitions, production broad-wrapper definitions and production broad-lock storage are
> all **0**, and test-only support is present only under `#[cfg(test)]`
> (`doc/KERNEL_UNLOCKING.md` §BLR1, `tests/broad_lock_census_guard.rs`).
>
> **VM-INVALIDATION1** leaves the census unchanged and moves no domain lock. It types the
> completion of every production invalidation (NR 3 / NR 13 and COW now fail on an unacknowledged
> one), deletes the two ambient-requester shootdown helpers, and gates the reap's address-space
> drain on loaded roots (`doc/KERNEL_UNLOCKING.md` §VMI1).

Before BLR1, `SharedKernel` (`src/runtime.rs:231`) owned exactly one broad lock:

```rust
pub struct SharedKernel {
    state: SpinLock<KernelState>,
}
```

Three methods acquire it, all in `src/runtime.rs`:

| Method | Line | Acquires | Notes |
|--------|------|----------|-------|
| `SharedKernel::lock` | `runtime.rs:341` | `self.state.lock()` | `#[cfg(test)]` only — not production |
| `SharedKernel::with` | `runtime.rs:345` | `self.state.lock()` | broad `&mut KernelState`, no CPU binding |
| `SharedKernel::with_cpu` | `runtime.rs:350` | `self.state.lock()` + `set_current_cpu(cpu)` | broad `&mut KernelState`, CPU-bound |

Everything else that reads or mutates kernel state does so through the **per-domain
split seams**, which derive raw field pointers from `self.state.data_ptr()` and take only
one rank-ordered domain lock (`scheduler_state`, `ipc_state_lock`, `task_state_lock`,
`vm_state_lock`, `capability_state_lock`, `memory_state_lock`, `fault_state_lock`,
`driver_state_lock`, `restart_state_lock`, `telemetry_state_lock`,
`boot_config_state_lock` — declared at `src/kernel/boot/mod.rs:6791`).

"Unlocking" therefore has one measurable definition: **the number of production
callsites of `with` / `with_cpu`, driven to zero, after which the `SpinLock<KernelState>`
field itself can be deleted.**

### 1.2 Production callsite census (test code excluded)

Method: every `.rs` file under `src/` and `crates/`, excluding whole-file test modules
(`tests.rs`) and everything after a `#[cfg(test)] mod tests {` boundary; comment-only
lines excluded.

| Category | Production callsites |
|----------|---------------------|
| `SharedKernel::with_cpu` | **0** |
| `SharedKernel::with` (broad `&mut KernelState`) | **0** |
| Raw `self.state.lock()` | **0** (BLR1: 3 → 0 — the three definitions and the lock are deleted) |
| Production broad-wrapper definitions | **0** (BLR1) |
| Production broad-lock storage | **0** (BLR1) |
| **Total broad-lock acquisition sites** | **0** |

> **U9-D3 — DELIVERED; U9 REMAINS OPEN.** The D3 fence of `AI_AGENT_RULES` §14.4 is discharged:
> vector `0xF1` is the SOLE target-side invalidation and generation-matched ACK producer and earns
> **real ACKs from both CPL0 and CPL3** (`qemu-x86_64-ap-saved-return-smoke`, three identical runs:
> `kernel_acks=2, user_acks=1`, `DONE result=ok context=user_origin`). Split unmap enforces
> **unmap before ACK before reclaim** with no domain lock held while waiting, targeting the
> VM-derived ASID residency mask (`live_cpu_bitmap_for_asid_split`), not an online/wake-only
> approximation. Ordinary `MemoryObject`/`DmaRegion` rollback and the functional D6 stack repair
> are now **broad-free**. Census **6 → 2**; the two survivors are the terminal broad dispatchers.
> Direct-IpcCall production remains **OFF**.
>
> ***U9 is NOT complete.*** It remains OPEN until those two terminal dispatchers are retired.
>
> A repeated-spin defect (a 20,000,000-iteration residency poll on every BSP trap) was
> INTRODUCED during this increment, BISECTED to it, FIXED and GUARDED — measured on
> `qemu-x86_64-ap-cross-cpu-request-smoke`: base 3/3 green, intermediate checkpoint 2/2 red,
> fixed 3/3 green.
>
> Six live profiles are red; **all six are exact-base deferrals with byte-identical failure
> signatures at base `d3032f8`, not candidate regressions** (both D6 core-smoke profiles,
> x86_64/AArch64/RISC-V server-dies, AArch64 exit-current-task, AArch64 shared-region-direct).
> **Neither D6 profile is claimed globally green** — only the §7 marker-family equivalence is.


Canonical census form is `with_cpu / with_broad / TOTAL` = **2 / 0 / 2**. The 3 raw
`self.state.lock()` sites are the BODIES of `SharedKernel::lock` / `with` / `with_cpu` — the
implementations every callsite goes through, not callsites themselves — so they are separate
bookkeeping and are never the third census field.

**U9-D3 took the census 6 → 2**, and the two survivors are exactly the terminal broad
dispatchers: the canonical Phase-2 trap dispatch in `src/arch/trap_entry.rs` and its RISC-V
counterpart in `src/arch/riscv64/trap.rs`. `src/runtime.rs` now holds **no production broad
acquisition of any kind**.

### 1.3 `with_cpu` — production callsites

| File | Count | Lines |
|------|-------|-------|
| `src/runtime.rs` | 8 | U1 deleted the obsolete `handle_trap_with_cpu` acquisition (13 → 12). This row had not been re-derived when U3 retired `current_tid_authoritative` onto the rank-1 scheduler transaction (12 → 11); it is corrected here rather than carried forward. U3 (203C) then retired the three homologous blocked-waiter Phase-C completions — `execute_dispatch_post_work`, `execute_blocked_waiter_reply_cap_delivery`, `execute_blocked_waiter_ordinary_cap_delivery` — onto ONE shared, class-neutral, rank-ordered transaction, `complete_blocked_waiter_delivery_split` (11 → 8). U3 (203C) then retired the post-drain idle-owner revalidation, `revalidate_idle_owner_after_drains`, onto a CPU-local rank-1/rank-2 transaction (11 → 8 → 7), then the two homologous recv copy-fault completions in `complete_recv_boundary_user_copy` onto ONE class-neutral rank-1 → rank-8 transaction, `record_recv_boundary_user_fault_split` (7 → 5), then the ordinary-cap DEFERRED SENDER WAKE onto `apply_split_sender_wake_plan_split`, which reuses the SHARED `wake_tid_to_runnable_split` body (5 → 4). The capability-rollback re-entry in that same method is dependency-blocked and stays broad. The mechanical per-file count in `tests/broad_lock_census_guard.rs` is the authority for this figure. |
| `src/arch/trap_entry.rs` | 2 | U3 retired the AArch64 FutexWait and Yield switch-success restores (11 → 9), then the two homologous x86_64 D2 switch-success restores — blocking send and blocking receive — onto one neutral exact-token transaction, `x86_post_lock_resume_marked_incoming` (9 → 7), then the x86_64 FutexWait and Yield switch-success restores, which reuse that same transaction unchanged (7 → 5), then the AArch64 `CurrentTaskExited` VALIDATION reacquisition onto the shared `post_lock_exit_validation_split` (5 → 4), then the AArch64 `CurrentTaskExited` REPLACEMENT RESTORE reacquisition onto `post_exit_replacement_restore_split` plus the off-lock `aarch64::trap::post_exit_restore_replacement` (4 → 3), then the AArch64 deferred-FutexWait NO-INCOMING idle current-TID read onto the EXISTING authoritative rank-1 transaction `SharedKernel::current_tid_authoritative(cpu)` — no new seam — which applies the same `validate_online_cpu` predicate `set_current_cpu` applies, performs the same `current_cpu` binding, and reads the same `current_tid_on(current_cpu())` (MPIDR-derived on freestanding AArch64), all under ONE rank-1 acquisition instead of the broad guard's two separate scheduler acquisitions (3 → 2). That read had previously been retired onto `current_tid_split_read` and RESTORED. `current_tid_authoritative` is the correct consumer — not the split reader, and not `terminal_idle_on_cpu_split`, whose extra `runnable_count_on` condition would strengthen the predicate. **Superseded — see the CPU-authority correction below.** That wording described `current_tid_authoritative` as validate-BIND-read. It no longer binds: `scheduler.current_cpu` is one process-global field, so an off-broad bind retargeted every ambient reader on every CPU. The helper is now validate-and-READ for the EXPLICIT CPU; its returned value is unchanged, and broad `with_cpu` keeps its own legacy binding. The predicate and the refusal policy are outcome-for-outcome unchanged: `Some(0)` is the idle task, and BOTH `no current task` and `CPU refused` arrive as `None` and are mapped to `true` by the same `unwrap_or(true)`. The TWO that remain are the canonical broad Phase-2 trap dispatch and the production post-switch architectural-state restore, whose ordinary x86_64/AArch64 path is split and lock-free, with a retained broad tail for functional D6 stack-repair cleanup — the latter's broad tail DELIBERATELY retained, because its body also runs the D6 proof cleanup (`d6_ensure_post_cleanup_task_stacks_mapped` maps kernel stack pages into the active root and every live task root), which is D3-fenced by `AI_AGENT_RULES` §14.4 and has no split form, so splitting the site would leave a broad drain behind at census delta 0. **U9/203C** moved the PRODUCTION post-switch architectural-state restore off the broad lock at `arch/trap_entry.rs`'s second acquisition. The site had been published as "the D3-fenced D6 controlled-proof restore"; both halves of that label were wrong. It was never D6-exclusive — `post_switch_restore_arch_thread_state` ran inside the same `with_cpu` on every ordinary single-CPU x86_64/AArch64 switch — and the `if is_proof_done` block it shared the acquisition with is not obsolete diagnostics: `D6_SWITCH_A_DONE` is emitted only there, for the D6-SWITCH-A *production* unlocked-switch milestone whose knob runs it with the controlled-proof knob OFF, and `d6_ensure_post_cleanup_task_stacks_mapped` is a functional cross-root stack repair without which a post-cleanup trap faults on a supervisor stack write (Stage 165D/165F/165G). The restore is now `post_switch_restore_arch_thread_state_split`: rank 1 (`post_switch_restore_admit_split` — the `validate_online_cpu` admission AND the `current_cpu` bind `with_cpu` performed, with the current TID read under that same guard, never through the deliberately non-binding `current_tid_split_read`) fully released, then ONE rank-2 acquisition (x86_64 reuses the EXISTING `owner_revalidation_snapshot_split`, re-keyed from an `OwnerRevalidationSelection` to the bare `tid` it always read out of it; AArch64 reuses the EXISTING `take_thread_restore_facts`) fully released, then the arch apply with NO lock held — `x86_apply_owner_revalidation_restore` on x86_64, carrying the complete pre-IRET CR3 invariant through `ensure_user_return_cr3_split`, and `apply_restored_thread_state` on AArch64, which now has one writer and three producers. The second premise this increment started from was also false: the production restore DOES perform cross-address-space page-table mutation, in `ensure_user_return_cr3`'s `hw_cr3 != task_cr3` repair branch — but it only MAPS, never unmaps, so it owes no shootdown, it reaches the page tables through a module that takes no `KernelState` lock, and U3 already shipped its production-live off-lock twin. RISC-V is not split: its stash gate opens with `!cfg!(target_arch = "riscv64")`, so the drain is statically unreachable there and it keeps its verbatim in-lock restore inside the retained tail. What still holds the lock is `post_switch_restore_broad_tail`, entered only by the D6 cleanup or that unreachable RISC-V arm; an ordinary production switch now enters no broad acquisition here. **The census does not move — `with_cpu` 6, `with_broad` 0, acquisitions 6 (census 6 / 0 / 6); the 3 raw `state_lock` method definitions in `runtime.rs` are separate bookkeeping and are NOT the third census field — and the reason it does not move is D3, not effort:** the cleanup allocates backing frames (`alloc_user_data_frame`, rank 6) and maps them across address spaces, so a split form would have to add `with_memory_split_mut`, fenced by `AI_AGENT_RULES` §14.4 until the lock-free `await_tlb_shootdown_ack` design and its multi-CPU smoke land — the same conclusion U3 recorded when it excluded this site. **U9-D3 (census 6 → 2).** The D3 fence that held this site — and the three ordinary rollback fallbacks in `runtime.rs` — is LIFTED, and the site is retired. Vector `0xF1` is now the SOLE target-side invalidation and generation-matched ACK producer: the trampoline's sched-idle mailbox service block is deleted, so no second producer can race the handler, and the handler reads its saved `CS` at a CPL-invariant offset to record `origin=kernel|user` alongside the ACK. It earns real ACKs from BOTH privilege levels, proven live and three times identically on `qemu-x86_64-ap-saved-return-smoke`: `kernel_acks=2, user_acks=1`, with `X86_TLB_SHOOTDOWN_ACK cpu=1 gen=3 origin=user` and `DONE result=ok context=user_origin targets=0x2 attempt=0`. `SharedKernel::complete_unmap_shootdown_split` drives it with NO domain or broad lock held — deliberately NOT `request_live_asid_shootdown`, which impersonates the requester onto each target, drains their mailboxes from the requester and calls `yield_current`. §6 then routed `MemoryObject`/`DmaRegion` through the phased composition, which now PERFORMS the active-transfer-mapping unmap (with real D3 completion), the supervisor `SUPERVISOR_OP_TRANSFER_REVOKED` report, the rank-6 `cap_refcount` drop and a reclaim gated on every target having acknowledged — unmap before ACK before reclaim, with a frame left OUT of the allocator rather than recycled when an ACK does not arrive. All three broad fallbacks went with it (6 → 3). §7 then split THIS tail: `d6_ensure_post_cleanup_task_stacks_mapped_split` takes rank 1 for the current TID, ONE rank-2 acquisition for every live task's kernel stack BY VALUE, then walks the page tables with nothing held, taking rank 6 for each frame ALLOCATION alone and releasing it before mapping — plus an exact rollback of any frame whose mapping failed, which the broad body leaked. Every D6 marker, counter and the `VmFull` verdict are unchanged, proven by exact-base comparison: across the whole 60-line D6 cleanup family in BOTH profiles (`D6_SWITCH_PROOF=1` and `D6_SWITCH_A=1`), base `d3032f8` and the split head differ in exactly one line — `D6_POST_CLEANUP_FIRST_TRAP_R14`, a kernel code pointer that moved because the code moved — with `STACK_MAP_DONE tasks=4 roots=3 failures=0 guard_pages=4`, `CLEANUP_DONE` and `D6_SWITCH_A_DONE` byte-identical. The RISC-V in-lock restore that shared the tail went with it and nothing reachable was removed: `maybe_switch_kernel_context` gates the stash on `!cfg!(target_arch = "riscv64")`, so the drain's `has_plan()` entry condition is never true there; all three arch arms of the FOUNDATION `post_switch_restore_arch_thread_state` remain defined (3 → 2). **The two survivors are the terminal broad dispatchers, out of scope for every pass.** |
| `src/arch/riscv64/trap.rs` | 2 | U3 retired six: two read-only current-TID re-acquisitions (foundation-oracle drain 8 → 7, FutexWait no-incoming idle 7 → 6), the three homologous switch/restore drains — queue-switch foundation, FutexWait switch-success, Yield switch-success (6 → 3) — onto the exact-token rank-2 transaction, and the post-lock `CurrentTaskExited` validation snapshot onto `post_lock_exit_validation_split`, one coherent rank-1 scheduler transaction with the rank-2 task acquisition nested inside it (3 → 2). U3 (203C) then retired the post-lock blocked-syscall TERMINAL-IDLE predicate onto `terminal_idle_on_cpu_split`, one coherent rank-1 scheduler snapshot (2 → 1). **`src/arch/riscv64/trap.rs` is now fully drained of reacquisitions**: its sole remaining production `with_cpu` is the canonical broad Phase-2 trap handler. |
| `src/arch/x86_64/smp.rs` | 0 | U3 retired the AP saved-resume enqueue→dispatch placement onto `enqueue_then_dispatch_on_cpu_split` (4 → 3), the AP return-to-idle `block_current_on_cpu` onto `block_current_on_cpu_split` (3 → 2), the BSP saved-resume preempt-prefer onto `on_preempt_prefer_on_cpu_split` (2 → 1), and finally the ED-2 next-task placement onto the same `enqueue_then_dispatch_on_cpu_split` under `EnqueueRefusalPolicy::Decline` (1 → **0**), once the existing SELECTOR-OFF two-task AP workload was proven to reach it live. **This file is now fully drained.** |
| `src/arch/riscv64/boot.rs` | 1 | 1048 |

Structural reading of those 7, re-derived from the final tree (full per-site inventory in
§1.4a):

* **2 are the authoritative trap dispatch** — `trap_entry.rs:310`
  (`handle_trap_entry_shared`, shared by x86_64 and AArch64) and its RISC-V twin
  `riscv64/trap.rs:829` (`handle_riscv_trap_entry_shared`). These are *the* global lock of the
  system: every syscall that is not on the split whitelist, plus every timer IRQ, external IRQ
  and page fault, runs its entire handler inside this closure.
* **0 are post-lock re-acquisitions.** The whole D2/D6/FutexWait/Yield/exit drain class is
  retired onto narrow seams. `riscv64/trap.rs` and `arch/x86_64/smp.rs`'s saved-resume paths
  hold none; `trap_entry.rs` keeps only the D3-fenced D6 controlled-**proof** restore at
  `trap_entry.rs:1694`, which is not a plain restore drain — its body also performs
  cross-address-space page-table mutation.
* **`src/arch/x86_64/smp.rs` contributes 0.** Its last acquisition, the ED-2 next-task
  placement in `ap_sched_next_or_idle`, was retired once the existing selector-off two-task AP
  workload was proven to reach it live. That file is now fully drained.
* **4 are the recv / delivery boundary in `runtime.rs`** — one Phase-A multi-domain composite
  (`try_split_ipc_recv_queued_plain_into_frame:4093`) and three re-entries of the same
  `rollback_materialized_recv_cap` capability-teardown body (`4193`, `4486`, `5278`).
* **The identity, SMP, deadline, thread-creation and RISC-V-resume groups are gone.**
  `descriptor_tables.rs`, `thread_state.rs` and `riscv64/boot.rs` each hold **0** broad
  acquisitions today.

> The AArch64 split-return site that used to sit at `trap_entry.rs:1432` is **gone**: Stage 199D
> removed it when readiness blocker 2 was closed (§6.1.12), taking `trap_entry.rs` from 12 to 11
> and the tree from 51 to 50. Blocker 3's post-lock direct dispatch drain (§6.1.13) added **no**
> replacement — unlike the drains above it takes no `with_cpu` at all — so this table is
> unchanged at 40 across that increment.

> **Correction — the `trap_entry.rs` row was stale by one before this checkpoint.** It read **5**
> while the source already held **4**: the U3 AArch64 `CurrentTaskExited` VALIDATION retirement
> took it 5 → 4 and this table was not re-derived at the time. The U3 AArch64 `CurrentTaskExited`
> REPLACEMENT RESTORE retirement takes it 4 → **3**, and the row is now recomputed mechanically
> from source rather than decremented from the stale value. The published TOTALS were never wrong:
> they are taken from `tests/broad_lock_census_guard.rs`, which counts comment-stripped
> `.with_cpu(` / `.with(|` / `state.lock()` occurrences in production source on every run. The
> correction is bookkeeping in this table only.

### 1.4 Broad `.with(|state| …)` — 0 production callsites

There is **no** production broad `SharedKernel::with` callsite left anywhere in the tree.
The last one — the `ap_saved_resume_context` read in `c2c_bsp_saved_frame_resume`
(`src/arch/x86_64/smp.rs:2453`) — was retired by U3 once its path became live-reached; see
the closing subsection below.

**U3 retired all four `src/runtime.rs` broad acquisitions (6 → 2).** The two home-CPU
wrappers (`smp_request_wake_target_split_read`, `smp_assign_task_home_cpu`) now read and
write `cpu_affinity` through the rank-2 task seam, reproducing
`KernelState::task_home_cpu` / `set_task_home_cpu` exactly. The reply-win disarm
(`disarm_reply_deadline_on_reply_win`) became two SEQUENTIAL narrow acquisitions — rank 2
for the exact `{caller_tid, caller_asid}` handle read, fully released, then rank 3 for the
exact token disarm — never nested. The old body already dropped the broad lock between its
two `self.with(...)` calls, so the inter-operation window is unchanged; the token's
generation and epoch remain the stale-disarm protection. **Caller-census honesty:** these
four acquisitions were compiled in production source, but at the retirement base none of
the three enclosing `SharedKernel` wrappers had a production caller — two were reached only
by hosted tests and one had no caller at all. No live production path moved. The underlying
`KernelState` methods are untouched and keep their other uses.

**U3 then retired the AP one of the two x86 SMP reads (2 → 1), as a REDUCED cohort.**
`ap_saved_frame_resume` now calls `SharedKernel::ap_saved_resume_context_split`, one
authoritative rank-2 transaction: a single task-domain acquisition copies the ASID, the
status, the full `UserRegisterContext` and the TLS pointer out by value; the guard is
released; only then is the ASID resolved to a page-table root through
`x86_64::page_table::cr3_for_asid`, whose `PAGE_TABLE_STATE` is an independent, unranked
lock that must not be held under the task lock. This is stronger than the legacy
`KernelState::ap_saved_resume_context` body, which answered the same question across four
separate reads (`task_asid`, `cr3_for_asid`, `task_status`, `with_tcbs`) and so could not
state that the ASID, the status and the register context belonged to one incarnation. The
refusal set is byte-for-byte unchanged: absent TCB, absent ASID, and absent page-table root
each return `None`; `runnable_saved` is still `Runnable | Running` AND a complete
(`rip != 0 && rsp != 0`) frame. It claims no exact-incarnation authority the caller does not
hold — the task is still located by numeric TID, with its ASID taken from the same snapshot.

**The BSP read at 2453 was initially NOT converted, and has since been retired.** Baseline
reachability at `f7e25f2` showed `c2c_bsp_saved_frame_resume` was never live-reached: across
five runs of `qemu-x86_64-ap-cross-cpu-reply-smoke.sh` the chain died before the reply was
delivered, so `X86_BSP_SAVED_DISPATCH_OK cpu=0 mode=saved` never fired (0/5). An unreached
site is not retired merely because it is homologous to a reached one, so it kept the broad
read while that held.

**U3 then retired BOTH BSP saved-resume acquisitions in one pass (1 → 0 broad, 9 → 8
`with_cpu`).** The explicit-CPU authority and the deterministic REQUEST_OK proof rendezvous
delivered at `c2b9b77` made the path repeatedly live-reached, and the retirement was proven
against it: five consecutive clean runs of the same script, twelve named markers each exactly
once per run, `X86_BSP_SAVED_DISPATCH_OK cpu=0 mode=saved` among them (5/5).

* The **saved-context read** moved onto the EXISTING rank-2 snapshot
  `SharedKernel::ap_saved_resume_context_split` — the same one the AP site runs, so no second
  reader was created — destructured by NAME (`ApSavedResumeContext { asid, cr3, rip, rsp,
  gprs, fs_base, runnable_saved }`). The retired positional 7-tuple could not prevent a
  consumer transposing `rip`/`rsp` or reading `fs_base` where `cr3` was meant. Refusals are
  unchanged outcome for outcome, as tabulated for the AP conversion above.
* The **preempt-prefer mutation** moved onto ONE new rank-1 transaction,
  `SharedKernel::on_preempt_prefer_on_cpu_split`, running the SAME
  `Scheduler::on_preempt_prefer_on` primitive the retired `KernelState::on_preempt_prefer_on_cpu`
  wrapper ran — that wrapper immediately re-entered the rank-1 scheduler lock anyway, so the
  broad guard added nothing but width. The policy still has exactly one implementation.
  **The legacy fallback is preserved deliberately, not improved:** when the preferred TID is
  not queued on that CPU the scheduler may still select some other runnable task and return
  it, and the caller's `made_current != Some(client_tid)` comparison is what rejects that. An
  invalid or offline CPU still yields `None` with no mutation — reached now by the scheduler's
  own `check_online_cpu` rather than by `with_cpu` refusing and `.unwrap_or(None)` collapsing
  the error.

Neither transaction reads or writes the process-global ambient `scheduler.current_cpu`: both
are named by the explicit `cpu` the caller trapped on. Identity is **not** strengthened — this
path holds only a numeric `client_tid` and the ASID the snapshot discovers, carries no
generation-bearing incarnation token, and no `DispatchMarkToken` or generation authority was
fabricated for it. The consumer's 8-step ordering is intact, snapshot still BEFORE the
scheduler mutation, and every domain guard is released before `DONE.swap`, the marker,
`configure_syscall_msrs_for_self`, the FS-base WRMSR, the CR3 write, the frame construction and
`resume_user_mode_iret`. Both caller-free `KernelState` helpers
(`ap_saved_resume_context`, `on_preempt_prefer_on_cpu`) were deleted.
`src/arch/x86_64/smp.rs` now holds exactly one acquisition: the unreached ED-2 next-task
placement in `ap_sched_next_or_idle`, retained byte-for-byte with its `Err(_) => None` policy.

`src/kernel/boot/orchestrator_state.rs:47` matches the same textual pattern but is
`LOCK_ORDER_LAST_RANK.with(|last| …)` — a `thread_local!` accessor, **not** a broad-lock
acquisition. It is excluded from the count.

The `SharedKernel::run_reply_timeout_completion` broad-lock wrapper that used to occupy
this table was **deleted by U1**: it had no production caller. Its off-lock counterpart,
`OffLockReplyTimeout` (`runtime.rs:247`), which composes the same transaction from
`with_ipc_split_mut` / `with_task_tcbs_split_mut` / `enqueue_reply_timeout_wake_split`, is
the production path on x86_64 and is unchanged. **Broad reply-timeout processing did not
disappear:** the single completion body `KernelState::run_reply_timeout_completion_locked`
(`kernel/boot/ipc_state.rs`) is untouched, the in-lock timer scan still calls it directly on
every architecture, and off-lock scanning remains x86_64-only. Canonical **199E** stays
**OPEN**.

### 1.4a Per-callsite classification — the Stage 204A deliverable

Canonical Stage 204A requires every runtime callsite classified **boot-only / test-only /
runtime-required / obsolete fallback**, with no undocumented runtime callsite remaining.
Enclosing functions were resolved mechanically from source.

| Class | Count |
|-------|-------|
| boot-only | **0** |
| test-only | **0** |
| obsolete | **0** |
| runtime-required | **0** |
| undocumented | **0** |

#### test-only (0)

**None.** U2 relocated all three into test-only modules the census excludes:
`ipc_recv_with_deadline_split_bridge` (2 acquisitions — never a trap-seam path, only hosted
callers) moved to `src/kernel/boot/tests.rs`, and the
`SharedKernel::control_plane_set_process_cnode_slots_via_syscall` wrapper (1 acquisition —
only callers were `runtime.rs`'s own test module) became a helper inside that
`#[cfg(test)] mod tests`. The tests keep their exact coverage; production NR 8 is unchanged
on `control_plane_set_process_cnode_slots_split_mut`, and the `KernelState` method of the
same name is untouched.

#### obsolete (0)

**None.** U1 deleted both: `SharedKernel::handle_trap_with_cpu` (no in-tree caller at all)
and `SharedKernel::run_reply_timeout_completion` (no production caller; superseded by the
`OffLockReplyTimeout` composition). Neither deletion changed runtime behavior, and the
reply-timeout completion body itself was not touched.

#### runtime-required (6)

Re-derived mechanically from the final tree by replaying the census guard's own algorithm
(`production_rs_files` → `test_module_cutoff` → `is_comment` → `with_cpu_line` /
`with_broad_line`), then resolving each hit's enclosing `fn` from source. Line numbers below
are from that same pass, not carried forward. Source and
`tests/broad_lock_census_guard.rs` agree site-for-site: **`with_cpu` 6, broad `with` 0.**

| # | File : line | Enclosing symbol | Form | Class | Role / path | Why it remains | Expected to retire under |
|---|-------------|------------------|------|-------|-------------|----------------|--------------------------|
| 1 | `src/arch/trap_entry.rs:310` | `handle_trap_entry_shared` | `with_cpu` | runtime-required | **The** authoritative broad Phase-2 trap dispatch (x86_64 + AArch64): every syscall not on the split whitelist, plus every timer IRQ, external IRQ and page fault, runs its whole handler inside this closure | This *is* the global lock. It is the terminal target of the entire unlock programme, not a callsite to be moved onto a seam | End state of canonical **203C** (rank-1/rank-2 seams authoritative end-to-end on all three architectures) |
| 2 | `src/arch/riscv64/trap.rs:829` | `handle_riscv_trap_entry_shared` | `with_cpu` | runtime-required | The RISC-V twin of the same authoritative Phase-2 trap dispatch | Same as row 1. **This file is otherwise fully drained** — it holds no post-lock reacquisition at all | End state of canonical **203C** |
| 3 | `src/arch/trap_entry.rs:1694` | `handle_trap_entry_shared` (post-switch restore section) | `with_cpu` | runtime-required | D6 controlled-switch **proof** restore: `post_switch_restore_arch_thread_state` with a live frame, plus the D6 proof cleanup | Deliberately retained. Its body also runs `d6_ensure_post_cleanup_task_stacks_mapped`, which maps kernel-stack pages into the active root **and every live task root** — cross-address-space page-table mutation, to which the `AI_AGENT_RULES` §14.4 **D3 fence** applies, and no split form exists. Splitting the site would leave a broad drain behind at census delta 0 | Blocked on the **D3** lock-free `await_tlb_shootdown_ack` design; not retirable by U3 alone |
| 4 | `src/runtime.rs:4241` | `complete_recv_boundary_user_copy` | `with_cpu` | runtime-required | §58 **capability rollback** on user-copy failure — `rollback_materialized_recv_cap`, for NON-Reply objects only (U9-C routes the Reply class to `rollback_reply_cap_split`, off the broad lock) | Dependency-blocked cohort (see note below) | Blocked on **D3** `await_tlb_shootdown_ack` |
| 5 | `src/runtime.rs:4534` | `complete_recv_boundary_ordinary_cap` | `with_cpu` | runtime-required | The same body on the ordinary-cap return-register encode-failure path. **Ordinary objects only** — `runtime.rs` states it: *"Cannot occur: ordinary (non-reply) objects only reach here."* | Same cohort as row 4 | Blocked on **D3** |
| 6 | `src/runtime.rs:5326` | `execute_blocked_waiter_ordinary_cap_delivery` | `with_cpu` | runtime-required | The same body on the blocked-waiter ordinary-cap copy-failure path; ordinary objects only | Same cohort as row 4 | Blocked on **D3** |

Per-file subtotals, matching source and guard exactly:

| File | `with_cpu` | Broad `with` |
|------|-----------|--------------|
| **Total** | **0** | **0** |

**U9-TERMINAL-FINAL §5 — the table is empty.** `src/arch/trap_entry.rs` and
`src/arch/riscv64/trap.rs` each held exactly one acquisition, the canonical broad Phase-2 trap
dispatcher for its ports. Both are DELETED. Every supported trap outcome is now settled by a
pre-lock owner, and a trap that reaches the end of either bridge with none of the six settlement
flags set is settled PER EVENT CLASS by `arch::trap_entry::settle_unowned_trap` — one policy,
two drivers. Its `Syscall` arm reproduces the broad arm on BOTH axes, value and channel:
`dispatch_syscall`'s `InvalidNumber` written into the caller's own frame, and `Ok(())`, so the
errno returns to userspace exactly as `KernelState::handle_trap` returned it rather than
halting the kernel. The RISC-V driver additionally composes the existing rank-1
`bind_current_cpu_split`, because `with_cpu` was `lock` + `set_current_cpu(cpu)?` + body and
that admission was never about the lock.

**There is no production acquisition of the broad `SpinLock<KernelState>` left in the tree, in
any form.**

`src/runtime.rs` is absent from this table because U9-D3 §6 retired its last three — the
ordinary `rollback_materialized_recv_cap` fallbacks — so it now holds **zero** broad
acquisitions of any form.

**U9-RECV-BLOCK2 §3 — `trap_entry.rs` back to 1, and boot-only back to 0.** The driver below no
longer takes a lock: it runs from `run_scheduler_loop`, immediately after `dispatch_ready_task()`,
where `&mut KernelState` is already owned by the boot loop. Every gate the audit applies holds at
that point — the APs were released above, the graduated proof completed in
`bootstrap_first_user_task`, and `dispatch_ready_task()` has just made a real user task current,
which is the gate that kept it off bootstrap in the first place. The provisioning, the one-shot
latch and the audit body are unchanged; only the driver moved. The §6 record is kept below because
the dependency it documents is the durable finding.

**U9-RECV-BLOCK1 §6 — `trap_entry.rs` 1 -> 2, and the one boot-only site (SUPERSEDED by §3).**
`drive_pending_x86_smp_unlock_audit` repairs a dependency that closing the receive family
exposed. `maybe_run_x86_smp_unlock_audit` clears an AP's wake-only bit and drives
`live_ap_user_dispatch` -> `build_ap_workload`, and both of its call sites sit inside
`KernelState::handle_trap`'s BROAD syscall and timer arms — so it ran only on traps the split
routes declined. That was never a designed dependency; it held because some syscall class always
fell through. On the x86_64 SMP oracle profile the 114 blocking NR 2 receives per boot that used
to yield now commit a queue advance pre-lock, the audit stopped being reached, and CPU 1 never
received a workload at all.

It is bounded to ONE acquisition per boot by off-lock pre-screening of every gate the audit
itself applies — its own one-shot latch read lock-free, `present > 1` through the topology split
read, a real user task current through the authoritative split read, and the graduated proof's
completion flag. An `-smp 1` boot never acquires. It is classified **boot-only**, not
runtime-required: no steady-state syscall, trap or drain depends on it. And it lives in
`trap_entry.rs` rather than on `SharedKernel` so that `src/runtime.rs` keeps the zero this table
publishes.

`src/arch/x86_64/smp.rs` is absent from this table because it now holds **zero** broad
acquisitions of any form — U3 retired its last one, the ED-2 next-task placement.

> **RETIRED BY U9-C.** The Phase-A row that stood here — `src/runtime.rs:4141`,
> `try_split_ipc_recv_queued_plain_into_frame` — **no longer exists**. Its body now runs off the
> broad lock as `SharedKernel::recv_queued_split_phase_a_split`, and the reply-cap arm that was
> its only remaining blocker is served by `materialize_reply_cap_split`. The analysis below is
> retained as the derivation that identified the boundary; it is history, not current state.
> Census: **7 → 6**, `runtime.rs` **4 → 3**.

**Row 4 (as it was) — the exact blocking boundary, derived under U9.** Phase A is a composite, but it is no
longer an *undecomposed* one. Replaying each of its dependencies against the existing seam set
shows that all but one already have an authoritative off-lock form:

| Phase-A dependency | Domain / rank | Off-lock form already in the tree |
|---|---|---|
| `is_kernel_task` (`current_task_has_user_asid`) | scheduler 1 → task 2 | `current_tid_authoritative(cpu)` (already called *before* the closure) + `task_asid_for_tid_split_read` |
| `RecvRequest` construction, `plan_recv_core` | none (frame only) | pure |
| `resolve_endpoint_index` | config + IPC 3 | `runtime_capacity_config_split_read` + `with_ipc_split_mut` |
| `ipc_try_recv_queued_*` dequeue + refill | IPC 3 | body is already `with_ipc_state_mut`-only; `with_ipc_split_mut` hosts it unchanged |
| `note_endpoint_only_queued_recv_split` | telemetry 10 | IPC-domain counter, same acquisition |
| ordinary-cap envelope snapshot | IPC 3 + capability 4 + task 2 | consume/resolve/cnode reads, each already split-available; the **mint** is already off-lock (`complete_recv_boundary_ordinary_cap`, 186D2/186D3) |
| deferred sender wake | scheduler 1 | `apply_split_sender_wake_plan_split(cpu, …)` — already exists and is already used off-lock |
| user writeback | — | already deferred to Phase B (186E seam) |
| **reply-cap materialization** | **capability 4 mint + IPC 3 reply-record bind** | **none.** `materialize_received_message_cap_routed_with_delegation_split` explicitly refuses this class, returning `CapTransferMaterializeOutcome::DeferredReplyCap` |

The reply-cap arm is not a dormant edge case. On an **ordinary default x86_64 core smoke** — no
oracle, no selector — Phase A performs exactly one reply-cap materialization:
`YARM_D5_SPLIT_MATERIALIZE kind=reply receiver_tid=3 local_cap=65538`,
`IPC_REPLY_CAP_ONESHOT_OK receiver_tid=3 local_reply_cap=65538`,
`IPC_RECV_BOUNDARY_SNAPSHOT_OK receiver_tid=3 cap=65538 reply=true`. It is PM receiving a call
that carries a reply cap, and it happens on every boot.

That rules out the two otherwise-available exits. Refusing the class **pre-dequeue** would not be
an "exact refusal of a non-admitted case" — the class is admitted and live-served today, so the
refusal would reroute a default production path onto the legacy global dispatcher, i.e. onto
the very terminal-dispatcher acquisition U9 exists to delete. And refusing it **post-dequeue** is
impossible: the message has already been consumed by then, so there is nothing to fall back to.

Retiring row 4 therefore requires minting a receiver-local reply cap (capability, rank 4) while
the reply-object record is bound in the IPC domain (rank 3) — the unsolved
`reply_cap_ipc_rank_inversion`. It is a capability-domain fence, and U9's own stop rule applies.

> **CORRECTION (U9-B). "One fence, four sites" was wrong — and rows 5-7 are the harder fence.**
> U9-A asserted that solving `reply_cap_ipc_rank_inversion` would take the census 7 -> 3 in one
> cohort. Source disproves that for the two ordinary-cap rollback sites, which can **never carry a
> Reply object at all**: `runtime.rs:4512` states it outright — *"Cannot occur: ordinary
> (non-reply) objects only reach here."* Their rollback therefore always takes the **non-Reply
> arm** of `rollback_materialized_recv_cap`, which calls `revoke_capability_in_cnode`
> (`capability_lifecycle_state.rs:525`). That function unconditionally performs, in one body:
>
> * `collect_delegated_descendants` + `revoke_capability_direct_in_process_cnode` — recursive
>   revocation across **other processes'** cnodes;
> * `revoke_active_transfer_mappings_for_cap` -> `unmap_range_two_phase(asid, base, len)` — a
>   cross-address-space page-table unmap whose own comment names
>   `execute_tlb_shootdown_wait_plan`. **This is the D3 fence verbatim** (`AI_AGENT_RULES` §14.4);
> * `adjust_memory_object_cap_refcount(-1)` then `reclaim_memory_object_if_unreferenced` ->
>   `with_memory_state_mut` + `free_frame` — **rank-6 memory reclaim**;
> * `destroy_notification_for_revoked_cap` -> `destroy_notification` +
>   `wake_destroyed_notification_waiter` — notification teardown plus a **scheduler wake (rank 1)
>   issued from a rank-4 capability rollback**, i.e. the reverse-rank wake policy.
>
> The third rollback site is reachable by that same arm: Phase A excludes `OPCODE_SHARED_MEM` from
> the ordinary route (`syscall.rs:1671`), so a shared-region message falls to
> `materialize_received_message_cap_routed`, its `MemoryObject` becomes
> `pending.materialized_cap`, and a copy failure rolls back a MemoryObject **carrying an active
> transfer mapping** — the `unmap_range_two_phase` path exactly.
>
> So the cohort is **two fences, not one**. The Phase-A site is reply-cap-fenced; the three
> rollback sites are fenced by capability-revoke-with-object-teardown (D3 + rank-6 reclaim +
> reverse-rank wake). Solving the reply-cap inversion alone yields **7 -> 6**, not 7 -> 3, and no
> class filter reaches 7 -> 3 without an approximation the directive forbids.

**The Phase-A site alone.** Solving `reply_cap_ipc_rank_inversion` retires it — census 7 -> 6.
The three rollback sites need a separate off-lock capability-revoke-with-teardown transaction,
which is D3-gated.

**The capability-rollback cohort (rows 5–7).** All three call the single body
`KernelState::rollback_materialized_recv_cap`, on three different failure paths. They are
dependency-blocked, not merely unconverted: unwinding a materialized receive capability
touches the delegation graph and notification teardown, and the reclaim path is subject to the
same D3 shootdown fence as row 3. No split form exists, and inventing one is out of scope for a
callsite-by-callsite retirement.

U9 re-verified this against source rather than carrying the description forward. The body is
object-authoritative (`src/kernel/boot/transfer_state.rs:193`), and its Reply arm runs
`fast_revoke_reply_cap_in_cnode` followed by `clear_reply_cap_waiter_cap` — a **capability-domain
rollback that must also mutate the IPC reply record**. That is the same
`reply_cap_ipc_rank_inversion` as row 4, taken in the opposite direction. The transfer arm runs
`revoke_capability_in_cnode`, which reaches object reclaim. Both arms therefore stay
CAP/VM-teardown fenced; the §1 exclusion holds unchanged.

**Groups that no longer exist.** The earlier enumeration listed *post-lock drain
re-acquisitions* (14 sites across `trap_entry.rs` and `riscv64/trap.rs`), a three-site *first
resume trampoline* group, an *AArch64 split return path*, a *RISC-V resume* site in
`riscv64/boot.rs`, and an *identity / SMP / deadline helpers* group in `runtime.rs`. Every one
of those has been retired onto a narrow seam by Stage 199D and directives U1–U3; none appears
in the current tree. `src/kernel/boot/thread_state.rs`, `src/arch/riscv64/boot.rs`,
`src/arch/x86_64/descriptor_tables.rs` and now `src/arch/x86_64/smp.rs` hold **zero**
acquisitions each.

> **The earlier naming hazard is resolved.** A previous revision of this section warned that
> `smp_request_wake_target_split_read` was named `*_split_read` while taking the broad lock via
> `self.with(|k| k.task_home_cpu(tid))`. U3 retired that acquisition: the function now reads
> `cpu_affinity` through `with_task_tcbs_split_mut`, so its name and its lock behaviour agree.
> No `*_split*`-named function in the tree takes a broad lock today.

> **Historical snapshot, retained as provenance only.** The counts quoted in older paragraphs of
> this document — 51, 50, 49, 47, 44, 39, 21 runtime-required, 8, and the per-group line numbers
> that went with them — are historical and are **not** claims about the current tree. The
> authority for the current census is `tests/broad_lock_census_guard.rs`, which recomputes it
> from source on every run.

### 1.5 Raw / global `KernelState` mutation

There is **no** production path that mutates `KernelState` through a raw global other
than the three `SharedKernel` methods. Specifically:

* No `static mut KernelState`, no `static KERNEL: …<KernelState>` exists. The only
  kernel-wide `static` of that shape is `KERNEL_GLOBAL_ALLOCATOR`
  (`src/kernel/global_allocator.rs:679/685`), which is an allocator, not kernel state.
* `KernelState` is reachable only via `SharedKernel::state`, either through the broad
  lock or through the `*_split_mut` / `*_split_read` seams that go via
  `self.state.data_ptr()`.
* The split seams *do* use `unsafe` raw-pointer derivation, but each one takes the
  matching domain lock before touching the storage, and the pointers are recomputed fresh
  on every call (the Stage 114 staleness fix documented at `runtime.rs:325`).

The residual risk is therefore **not** uncontrolled global mutation; it is **lock-domain
ordering** and **the size of the remaining broad-lock closures**.

### 1.6 Legacy global-lock fallback handlers

| Fallback | Site | Trigger | Status |
|----------|------|---------|--------|
| Default-deny split-dispatch fallback | `syscall_split.rs:885` `classify_split_eligible_nr_only` → `_ => None` | every non-whitelisted syscall | **by design, permanent until §4 retires each class** |
| In-helper decline → broad lock | `try_split_ipc_recv_queued_plain_into_frame`, `try_split_vm_brk_shrink_into_frame`, `try_split_debug_log_into_frame`, `try_split_futex_wake_into_frame` all return `None` for cases they cannot service | narrow-case miss | active |
| Reply-timeout broad-lock completion | `runtime.rs:3725` | non-x86_64, or off the off-lock collector | active |
| D2/D6 drain `reason=state_changed` fallback | `trap_entry.rs:445, 521, 876` | re-verify failed after the broad guard dropped | active |
| `d6_genuine_enabled()` compile-time false | `src/kernel/boot/mod.rs:766` | **AArch64 and RISC-V always** | active — see B4 |

`d6_genuine_enabled()` is `cfg!(target_arch = "x86_64") && !d6_controlled_switch_proof_enabled()
&& !d6_switch_a_enabled()`. There is no production opt-out on x86_64, and no opt-**in** on
the other two architectures: **the off-lock authoritative dispatch is an x86_64-only
mechanism today.**

---

## 2. Syscall / path matrix per architecture

### 2.1 Split-dispatch admission, by architecture

`try_split_dispatch_into_frame` (`src/kernel/syscall_split.rs:206`) is the single
pre-broad-lock seam. What reaches it differs per architecture:

| NR | Syscall | x86_64 | AArch64 | RISC-V | Gate |
|----|---------|--------|---------|--------|------|
| 15 | `DebugLog` | ✅ off-lock | ✅ off-lock¹ | ✅ off-lock | ungated |
| 10 | `FutexWake` | ✅ off-lock | ✅ off-lock¹ | ✅ off-lock | ungated |
| 8 | `ControlPlaneSetCnodeSlots` | ✅ off-lock | ❌ not imported | ❌ excluded by NR gate | ungated |
| 2 | `IpcRecv` (kernel-task queued-plain only) | ✅ narrow | ❌ not imported | ❌ excluded | ungated |
| 14 | `VmBrk` (page-crossing shrink only) | ✅ narrow | ❌ not imported | ❌ excluded | ungated |
| 6 | `IpcCall` direct | 🧪 gated | 🧪 gated | 🧪 gated | `ipccall_direct_proof_enabled()` — **default OFF** |
| 7 | `IpcReply` direct | 🧪 gated | 🧪 gated | 🧪 gated | `ipccall_direct_proof_enabled()` — **default OFF** |
| 0,1,3,4,5,9,11,12,13,16,23,24,26,28,29,30,31 | all others | ❌ | ❌ | ❌ | broad lock only |

¹ AArch64 reaches the seam only for NRs its selective ABI import admits
(`trap_entry.rs:1384` `pre_split_import_syscall_abi`): NR 15, NR 10, plus NR 6/7 under the
proof gate, plus everything when `ipc_recv_oracle_proof_enabled()`. Every other syscall
keeps `nr = 0` in the frame and is declined at the NR gate.

RISC-V does **not** use `handle_trap_entry_shared`. It has a purpose-built bridge,
`handle_riscv_trap_entry_shared` (`src/arch/riscv64/trap.rs:417`), whose own gate
(`riscv64/trap.rs:452`) admits exactly `DebugLog | FutexWake | (IpcCall|IpcReply if gated)`
— so NR 8 / NR 2 / NR 14 can never be split-serviced on RISC-V even though the shared
dispatcher knows them.

**Production off-lock syscall classes, ungated: 5 on x86_64, 2 on AArch64, 2 on RISC-V.**
Everything else — including all of `IpcSend`, `IpcRecvTimeout`, `FutexWait`, `Yield`,
`Fork`, `SpawnThread`, all VM and all spawn syscalls, and `ExitCurrentTask` — enters the
broad lock.

### 2.2 Per-path matrix

Legend — **Lock**: `broad` = inside `with_cpu`; `split` = per-domain seams only;
`split+broad` = off-lock body with a broad re-acquisition somewhere on the path.

| Path | Arch | Implementation | Locks acquired | Blocking / wake | Post-lock work | Rollback | Hosted evidence | Live evidence |
|------|------|----------------|----------------|-----------------|----------------|----------|-----------------|---------------|
| `DebugLog` NR 15 | x86_64 | `try_split_debug_log_into_frame` (`syscall_split.rs:363`) | **split** — task read + VM user-copy split-read | none; caller stays `current` | none | n/a (pure read) | 3725-test suite | `FIRST_COHORT_LIVE_MATRIX arches=3 classes=4 live_cells=12 result=ok` |
| `DebugLog` NR 15 | AArch64 | same helper | **split+broad** — `finalize_split_handled_syscall` re-takes `with_cpu` (`trap_entry.rs:1432`) | none | none | n/a | same | same |
| `DebugLog` NR 15 | RISC-V | same helper via RISC-V bridge | **split** — early return, broad phase never entered | none | none | n/a | same | `RISCV_DEBUGLOG_SPLIT_USER_RETURN_OK` |
| `FutexWake` NR 10 | x86_64 | `try_split_futex_wake_into_frame` | **split** — task split-mut wake scan + scheduler split-mut enqueue | wakes waiters; caller never switches | none | waiter scan is single-pass, no partial state | 3725-test suite | `X86_FUTEX_WAKE_LIVE_ORACLE_DONE result=ok first_wake=1 second_wake=0 waiter_resumes=1` |
| `FutexWake` NR 10 | AArch64 | same | **split+broad** (return path) | as above | none | as above | same | oracle |
| `FutexWake` NR 10 | RISC-V | same via bridge | **split** | as above | none | as above | same | `RISCV_FUTEX_WAKE_LIVE_ORACLE_DONE result=ok first_wake=1 second_wake=0` |
| `FutexWait` NR 9 | x86_64 | in-lock `futex_wait_current`, dispatch deferred | **broad** + post-lock drain | **blocks caller**, queue-advancing dispatch | Stage 192A drain (`trap_entry.rs:537`) runs the authoritative dispatch off-lock | drain re-verifies `Blocked`; `reason=state_changed` → broad fallback | suite | first-cohort matrix |
| `FutexWait` NR 9 | AArch64 | in-lock + Stage 195E drain (`trap_entry.rs:612`) | **broad** + drain | blocks caller | 195E drain | as above | suite | `FIRST_COHORT_SEAL arch=aarch64 class=FutexWait result=ok proof=live` — see the idle-oracle note below |
| `FutexWait` NR 9 | RISC-V | in-lock, typed idle outcome | **broad** | blocks caller | typed `EnterKernelIdle` | typed outcome, not an `Err` sentinel | suite | `FIRST_COHORT_SEAL arch=riscv64 class=FutexWait result=ok proof=live`; `RISCV_FUTEX_WAIT_IDLE_ORACLE_DONE result=ok lock_dropped=1 current_none=1 outgoing_blocked=1` when the idle oracle completes — see the note below |
| `Yield` NR 0 | x86_64 | in-lock `yield_current`, deferred | **broad** + Stage 192B drain (`trap_entry.rs:792`) | preempts caller | 192B drain | re-verify → broad fallback | suite | first-cohort matrix |
| `Yield` NR 0 | AArch64 | Stage 195G drain (`trap_entry.rs:717`) | **broad** + drain | preempts caller | 195G drain | as above | suite | first-cohort matrix |
| `Yield` NR 0 | RISC-V | Stage 196G post-lock retirement drain | **broad** + drain | preempts caller | full drain (~13 console lines/yield) | as above | suite | first-cohort matrix |
| `ControlPlaneSetCnodeSlots` NR 8 | x86_64 | `control_plane_set_process_cnode_slots_split_mut` | **split** — task read r2 → boot-config read → cap mutate r4 | none | none | precondition miss → `None` → broad path emits canonical `InvalidArgs` | suite | `YARM_LOCK_SPLIT_DISPATCH nr=8 result=ok` |
| `ControlPlaneSetCnodeSlots` NR 8 | AArch64 / RISC-V | — | **broad** | none | none | n/a | suite | — |
| `IpcRecv` NR 2 (kernel-task queued-plain) | x86_64 | `try_split_ipc_recv_queued_plain_into_frame` | **split** | non-blocking case only | none | recv-v2 queued-split rollback re-rolls the materialized cap, then `set_err` | suite | Stage 32B markers |
| `IpcRecv` NR 2 (all other cases) | all | broad handler | **broad** | **blocks receiver** | D2-recv drain (x86_64 only) | drain re-verify | suite | — |
| `IpcSend` NR 1 plain | all 3 | broad handler + off-lock blocked-receiver delivery | **broad** | blocks sender on full endpoint | Stage 188B delivery | synchronous error, no stash | suite | `SECOND_COHORT_PLAIN_SEAL arches=3 classes=2 live_cells=6 result=ok` |
| `IpcSend` NR 1 ordinary-cap | all 3 | as above | **broad** | as above | Stage 188C delivery | as above | suite | `SECOND_COHORT_ORDINARY_CAP` 3×2 matrix |
| `IpcSend` NR 1 shared-region direct | all 3 | post-lock transaction + origin-neutral executor | **broad** + post-lock txn | blocked receiver | off-lock mapping / finalization | executor-owned cleanup, generation-bearing teardown, cancellation fuse | suite | `SECOND_COHORT_SHARED_REGION_DIRECT_MATRIX_SEAL arches=3 classes=1 live_cells=3 fuse_trips=0 result=ok` |
| `IpcCall` NR 6 direct | x86_64 | `try_split_ipccall_direct_into_frame` | **split** (gate on) | server wake, cross-CPU IPI | reply-authority substrate | reserve → commit → cancel; `commit=GoneDead` on peer death | suite | `STAGE_199_IPCCALL_DIRECT_SMP_REQUEST_USER_SEAL … cross_cpu=1 result=ok` |
| `IpcReply` NR 7 direct | x86_64 | `try_split_ipcreply_direct_into_frame` | **split** (gate on) | caller wake, reverse IPI | one-shot consumed barrier | `IPCREPLY_DIRECT_SMP_DUPLICATE_REFUSED reason=consumed_barrier` | suite | `IPCREPLY_DIRECT_SMP_REPLY_OK … cross_cpu=1 result=ok` |
| `IpcCall`/`IpcReply` NR 6/7 | AArch64 / RISC-V | same helpers, arch gates 199A2C1/199A2C2 | **split** (gate on) | as above | as above | as above | suite | `qemu-ipccall-reply-direct-matrix-seal.sh` |
| `IpcRecvTimeout` NR 5 | x86_64 | deadline pre-read split; completion via `OffLockReplyTimeout` | **broad** entry + **split** completion | blocks receiver until deadline | `run_due_ipc_timeout_work` → `drain_reply_timeout_post_work` (U7: ungated production) | terminal-claim + generation-bearing deadline token; reply-wins disarms | suite | `IPC_REPLY_TIMEOUT_LOCK_STATUS arch=x86_64 scan_broad_lock=0 completion_transaction_narrow=1 classes=IpcReplyTimeout+IpcSendTimeout production=1 result=ok` (ordinary boot) |
| `IpcRecvTimeout` NR 5 | AArch64 | port landed 200C2C1B; U7 promoted the scan to production | **split** scan + **split** completion | as above | shared `run_due_ipc_timeout_work` | as above | suite | matrix cell + `IPC_REPLY_TIMEOUT_LOCK_STATUS arch=aarch64 scan_broad_lock=0 … production=1` (ordinary boot) |
| `IpcRecvTimeout` NR 5 | RISC-V | port landed 200C2C2C-R2A/B; U7 promoted the scan to production | **split** scan + **split** completion | as above | RISC-V Phase-3 `run_due_ipc_timeout_work` | causal reply-win reservation | suite | matrix cell + `IPC_REPLY_TIMEOUT_LOCK_STATUS arch=riscv64 scan_broad_lock=0 … production=1` (ordinary boot) |
| `IpcSendTimeout` (U7, 199E) | all 3 | `collect_due_ipc_timeout_work` + `drain_send_timeout_post_work` | **split** scan + **split** settle | wakes a timed-out blocking sender | `run_due_ipc_timeout_work` (ungated, one driver per port) | exact `{tid, asid, send_generation}` claim; U6 publish-before-wake; one envelope consume + one no-reclaim pin release | suite (`u7_production_timeout_promotion`) | `U7_SEND_TIMEOUT_SETTLED … broad_lock=0 result=ok`; seal `GLOBAL_LOCK_RETIRE_CLASS_DONE class=IpcSendTimeout` from the U6 delivery point |
| Reply-timeout matrix | all 3 | — | — | — | — | — | suite | **`STAGE_200_IPC_REPLY_TIMEOUT_MATRIX_SEAL` — 6 live cells (timeout-wins + reply-wins × 3 arches), commit `72a4ebf`** |
| Server death (`ServerDies`) | all 3 | `drain_server_death_post_work` (`trap_entry.rs:1129`) | **broad** entry + **split** completion | wakes stranded caller | dedicated post-lock drain | terminal claim, `ServerReplyLink` detach | suite (200D-1/2A/2B1B) | **none — 0 live cells** |
| `ExitCurrentTask` NR 16 | x86_64 | non-returning disposition, in-lock consumer | **broad** + full post-lock drain chain | terminates caller, never returns | `EXIT_TASK_POST_LOCK_DRAIN_DONE`, then owner revalidation | `OwnerRevalidation` / `OwnerCommit` fail-closed | suite | live cell sealed at `0b5e98f` |
| `ExitCurrentTask` NR 16 | AArch64 | as above, disposition consumed **after** drains | **broad** + drains | as above | as above | as above | suite | live cell sealed (`EXIT_TASK_BROAD_LOCK_RELEASED arch=aarch64 … result=ok`) |
| `ExitCurrentTask` NR 16 | RISC-V | consumer + oracle prepared | **broad** + drains | as above | as above | as above | suite | **not earned** — first run at `fb5f040` produced a complete correct chain but timed out on the survivor loop; runner fixed at `5488d8e`, **re-run pending** |
| Timer IRQ / external IRQ / page fault | all 3 | `handle_trap_entry_with_fault_bookkeeping_mode` | **broad** — whole handler | may preempt | fault bookkeeping pre-recorded off-lock (`record_fault_split_mut`) | n/a | suite | core smokes |

> **Idle-oracle note (U3 / 203C, AArch64 FutexWait no-incoming idle).** The `…_IDLE_ORACLE_DONE`
> markers are the evidence for the *idle outcome* of the FutexWait drains, and they are separate
> from the FutexWait **class** seal, which is live-proven on all three architectures. On AArch64
> the idle-oracle workload does **not** complete: a fresh `qemu-first-cohort-retirement-seal.sh`
> run emits `AARCH64_FUTEX_WAIT_IDLE_ORACLE_PROVISION_OK` = 1 and
> `AARCH64_FUTEX_WAIT_IDLE_ORACLE_SET` = 1 but `AARCH64_FUTEX_WAIT_IDLE_ORACLE_DONE` = **0**, and
> the seal reports `aarch64 FutexWait idle oracle proof missing`. Its precondition ("all servers up
> and blocked on recv") is unreachable behind the pre-existing SpawnV5/initramfs stall. That is
> true at the U3 AArch64 FutexWait-idle checkpoint **and** at its exact base `6dd3ca4`, with an
> identical marker census at both, so the retirement of that read is an **exact-base deferral for
> the target AArch64 cell** and is **not** live proof of it. The RISC-V idle oracle is
> **intermittent** under the harness's timing bound — observed absent at `6dd3ca4` and present at
> the checkpoint from bit-identical RISC-V kernel binaries — so its `…_DONE` marker is not a
> stable gate either. The rows above previously named the AArch64 `…_DONE` marker as that cell's
> live evidence; that claim is corrected here rather than carried forward.


### 2.3 Post-lock drain chain (order is load-bearing)

`handle_trap_entry_shared` after `with_cpu` returns (`trap_entry.rs:359`–`1129`):

1. `drain_dispatch_post_work` — blocked-waiter delivery (Stage 188A channel)
2. D2-send drain *(x86_64)*
3. D2-recv drain *(x86_64)*
4. FutexWait drain — Stage 192A *(x86_64)* / Stage 195E *(AArch64)*
5. Yield drain — Stage 192B *(x86_64)* / Stage 195G *(AArch64)*
6. D6-genuine mutating dispatch *(x86_64)*
7. Stage 117 switch-plan stash drain
8. `drain_reply_timeout_post_work`
9. `drain_server_death_post_work`

RISC-V runs its own equivalent chain inside `handle_riscv_trap_entry_shared`
(`riscv64/trap.rs:417`+), including a RISC-V-local reply-timeout collector — it does not
flow through step 8 above (noted explicitly at `trap_entry.rs:1109`).

### 2.4 Confirmed architecture asymmetries

| # | Asymmetry | Evidence | Consequence |
|---|-----------|----------|-------------|
| A1 | AArch64 split classes re-acquire the broad lock on return | `trap_entry.rs:1432` inside `finalize_split_handled_syscall` | AArch64 `DebugLog`/`FutexWake` are **not** broad-lock-free end to end; the seal language "off-lock" overstates AArch64 |
| A2 | Off-lock authoritative dispatch is x86_64-only | `mod.rs:766` `d6_genuine_enabled()` is `cfg!(target_arch = "x86_64") && …` | AArch64/RISC-V take every queue-advancing dispatch in-lock |
| A3 | RISC-V admits only 2 split classes | `riscv64/trap.rs:452` | NR 8 / NR 2 / NR 14 unreachable off-lock on RISC-V |
| A4 | x86_64 resolves the restore owner **in-lock**; AArch64 and RISC-V resolve it **after** the drains | Stage 200D-0B3 vs 200D-2B1C guard `a07` | produced the Stage 200D-2B1D4 live hang; patched by `revalidate_idle_owner_after_drains` (`runtime.rs`, x86_64 only) — **the patch itself is x86_64-only and live-unproven** |
| A5 | RISC-V `Yield` is ~13 console lines per call | Stage 200D-0D2 commit body | RISC-V live oracles need architecture-specific loop bounds; a copied x86_64 bound times out the boot |

---

## 3. Canonical stage status — 199C … 205D

**The definitions below are owner-supplied and authoritative.** Full definition text lives
in `doc/KERNEL_UNLOCKING.md` §0.3; this section carries the recalculated status and the
source evidence for each verdict. Three levels are distinguished, and only the third
counts as done:

* **hosted foundation** — seams exist and are hosted-tested. May be `HELPER_ONLY`, i.e.
  wired into nothing.
* **live proof** — proven on a clean QEMU boot. May be knob-gated, in which case it proves
  the mechanism and **not** the production path.
* **stage complete** — the definition's full scope is retired on the production path, on
  every required architecture, with no broad-lock fallback.

### 3.1 Phase 2 — IPC subsystem unlocking

| Stage | Scope (abbreviated) | Status | Evidence and gap |
|-------|--------------------|--------|------------------|
| **199C** | Blocking `IpcSend` — sender-waiter publication retired, sparse-queue + timeout parity | **DELIVERED / CLOSED** | The publication route is off-lock: `blocking_send_publication_snapshot` mutates nothing in-lock and stashes the **complete canonical `Message`**; `commit_blocking_send_split` publishes the waiter in a rank 1 → 2 → 3 transaction. U6-FRAME live-proved the exit condition on **x86_64 and RISC-V** (three consecutive clean runs each): `U6_BLOCKING_SEND_INLOCK=0`, waiter publication once, completion `result=0` once, zero stale refusals, `IPC_RECV_V2_SENDER_WAKE_ORDER_OK` once, and the receiver observing the blocked sender's exact envelope (`sender_tid=10008 opcode=0 len=10`) once at the FIFO tail. Sparse-queue behaviour unchanged; timeout parity carried by the closed 199E pipeline. AArch64 keeps the strict exact-base pre-admission deferral at `INIT_SPAWN_V5_CALL_BEGIN` — no live U6 proof claimed there. |
| **199D** | `IpcCall` + reply-object lifecycle as one transaction, incl. **server crash cleanup** | **OPEN** — hosted foundation + knob-gated live proof | Off-lock transaction exists (`ipccall_direct_txn.rs`; `syscall_split.rs:295/307`), reserve→commit→cancel, incarnation-safe records, one-shot consumed barrier. Live-proven x86_64 SMP=2 both directions (`STAGE_199_X86_DIRECT_IPC_FINAL_SEAL … result=ok`) but **default-OFF** (`mod.rs:3095`), so no production boot takes it. Server-crash cleanup: accounting **repaired** and the **first live cell EARNED on x86_64** — `STAGE_200D2B1C_X86_64_SERVER_DIES_SEAL` at `f5669cb5`/`e2fd0b5c`, scoped vector `[1;9]`, quiescent `created=54 closed=54 live_links=0`, `EXIT_TASK_OWNER_REVALIDATED … committed=replacement`, zero `result=fail` (`doc/IPC.md` §8.5). **Still open as a stage: 1 of 3 architectures, and the NR6/NR7 gate is default-OFF.** |
| **199E** | IPC timeout + cancellation: recv, **send**, **call**, reply | **DELIVERED / CLOSED** | U7 delivered this stage; the row is corrected here from source, having been carried forward stale. **The off-lock scan is NOT x86_64-only:** the production entry `SharedKernel::run_due_ipc_timeout_work` carries no `cfg(target_arch)` and is wired on all three architectures — `src/arch/trap_entry.rs:1759` (x86_64 + AArch64) and `src/arch/riscv64/trap.rs:931`. **`IpcSend` timeout IS retired:** `run_due_ipc_timeout_work_at` runs one scan (`collect_due_ipc_timeout_work`) then the class drains — `drain_reply_timeout_post_work` and `drain_send_timeout_post_work` — in that fixed order, off the broad lock. `IpcCall`'s timeout is the reply-wait deadline and is covered by the reply class; no separate call-timeout machinery exists. The cited broad fallback at `runtime.rs:3725` no longer exists — that line is now inside an unrelated transaction, and the obsolete `SharedKernel::run_reply_timeout_completion` wrapper was deleted by U1. The single completion body `KernelState::run_reply_timeout_completion_locked` is unchanged and is still reached directly by the in-lock timer scan, which is not a fallback. Live: `STAGE_200_IPC_REPLY_TIMEOUT_MATRIX_SEAL` (`72a4ebf`). |
| **199F** | Notification signal / wait / wait-timeout / multi-signal; no global lock in IRQ-originated delivery | **OPEN** | Only `notification_waiter_count_split_read` exists, and it is a read helper. `signal_notification` (`ipc_state.rs:5196`) takes `&mut self` under the broad lock. IRQ-originated delivery runs inside the broad trap closure. |
| **199G** | Full IPC seal — zero IPC broad-lock acquisitions | **OPEN** | Blocked on 199C–199F. |

### 3.2 Phase 3 — Capability subsystem unlocking

| Stage | Scope | Status | Evidence and gap |
|-------|-------|--------|------------------|
| **200A** | CNode slot lookup / reservation / generation / install-remove / rollback | **OPEN** — narrow foundation | `control_plane_set_process_cnode_slots_split_mut` retires one control-plane op (NR 8); read helpers `cnode_slot_capacity_split_read`, `cnode_registered_split_read`, `process_cnode_for_identity_split_read`. The five-part decomposition does not exist. |
| **200B** | Cap copy / mint / move / release / revoke, identity+refcount separated from slot mutation | **OPEN** — hosted foundation, **zero production wiring** | `cap_transfer_split.rs`, `cap_memory_mint_split.rs`, `cap_transfer_materialize_split.rs`, `cap_transfer_delegation_split.rs` are each marked **`M2_SEAM_HELPER_ONLY`** and documented as **"NOT wired into"** `ipc_reply` / `ipc_send` / `recv` / `call` / `materialize_received_message_cap_routed`. |
| **200C** | Object lifetime + transfer-envelope cleanup for Endpoint, Notification, Reply, MemoryObject, AddressSpace, Task, IRQ | **OPEN** — 1 of 7 object classes | Shared-region transaction cleanup is real and 3-arch live for the direct class (executor-owned protocol A, generation-bearing teardown, cancellation fuse; `orphan_pages=0`, `duplicate_unmaps=0`, `leaked_transactions=0`). `with_capability_state_split_mut` has exactly **one** production caller (`capability_lifecycle_state.rs:864`). |
| **200D** | Capability subsystem seal + failure injection | **OPEN** | Blocked on 200A–200C. |

> The historical stages labelled `200A` / `200B` / `200C` (terminal ownership, deadline
> token store, reply-timeout transaction) are **IPC timeout work and belong to canonical
> 199E**. They contribute nothing to canonical 200A–200C.

### 3.3 Phase 4 — VM and memory-object unlocking

| Stage | Scope | Status | Evidence and gap |
|-------|-------|--------|------------------|
| **201A** | Anon map + MemoryObject creation, initial page ownership, AS reservation | **OPEN** | `VmAnonMap` (NR 13) broad-lock only. |
| **201B** | `VM_MAP` / `VM_UNMAP` transactional model | **OPEN** — narrow foundation | Only `VmBrk` (NR 14) page-crossing shrink is split, x86_64 only, single-CPU-online gated. `with_vm_user_spaces_split_mut` / `with_memory_split_mut` exist. |
| **201C** | ZC grant + file-slice MemoryObjects (`FILE_GRANT_RO`, NR 28) with complete explicit failure handling | **OPEN** | NR 28 / NR 29 broad-lock only. NR 27 confirmed removed (Stage 197A), so the no-fallback premise holds. |
| **201D** | Page fault + demand mapping off the broad lock | **OPEN** | Only diagnostic bookkeeping is off-lock (`record_fault_split_mut`). Classification, AS lookup, MO lookup, page allocation, mapping commit and disposition all run in `handle_trap_event` (`fault_state.rs:1127`) under `with_cpu`. |
| **201E** | COW + fork memory lifetime | **OPEN** | `Fork` (NR 12) broad-lock only. |
| **201F** | Cross-arch TLB seal | **OPEN** — x86_64 mechanism landed | x86_64 has a real cross-CPU shootdown ACK coordinator (`tlb_shootdown.rs`, Stage 189A); the ack is produced by the target AP's mailbox handler and never fabricated. The **AArch64/RISC-V wake-only-AP rationale the stage explicitly requires is not written.** |
| **201G** | VM subsystem seal | **OPEN** | Blocked on 201A–201F. |

### 3.4 Phase 5 — Task and process lifecycle unlocking

| Stage | Scope | Status | Evidence and gap |
|-------|-------|--------|------------------|
| **202A** | Thread creation + admission; x86 naked-trampoline fix generalized as an explicit **entry ABI contract** | **OPEN** | `thread_state.rs` no longer takes `with_cpu` — U3 retired the D6 first-resume binding onto `bind_current_cpu_split` — but thread creation + admission itself is untouched and the trampoline fix has still not been generalized into a stated contract. |
| **202B** | Process spawn with rollback; no partially visible process | **OPEN** | NR 23 / 24 / 26 / 29 broad-lock only. |
| **202C** | Fork/COW transaction; child published only after commit | **OPEN** | Blocked on 201E and 202B. |
| **202D** | Exit + normal reap: thread/process exit, scheduler removal, IPC waiter cancellation, **reply-object cleanup**, VM teardown, cap teardown, parent notification | **OPEN** — partial foundation, 2/3 live cells for one sub-path | `ExitCurrentTask` (NR 16) ABI + non-returning disposition landed; live cells x86_64 (`0b5e98f`) and AArch64; **RISC-V unearned** (runner bound corrected `5488d8e`, re-run never executed). NR 16 still runs **inside** the broad lock with post-lock drains; the other seven elements are not retired. The ServerDies link-accounting defect — this stage's **reply-object-cleanup** element, overlapping 199D's server-crash cleanup — is **repaired** (`doc/IPC.md` §8.5); the rest of the stage is untouched. |
| **202E** | `ReapFaultedTask` (NR 31) out of the broad-lock-only path | **OPEN** | `handle_reap_faulted_task` (`syscall/process.rs:933`) dispatches under the broad lock; `reap_faulted_task_noalloc_cleanup` (`restart_state.rs:361`) takes `&mut self`. |
| **202F** | Lifecycle subsystem seal | **OPEN** | Blocked on 202A–202E. |

### 3.5 Phase 6 — Timer, IRQ, and scheduler hot paths

| Stage | Scope | Status | Evidence and gap |
|-------|-------|--------|------------------|
| **203A** | Timer tick + deadline processing; **no broad lock from timer interrupt context** | **OPEN** — partial foundation | The tick is handled inside `handle_trap_entry_with_fault_bookkeeping_mode`, i.e. inside `with_cpu`. `scheduler_tick_now_split_read` and the post-lock reply-timeout drain are partial foundations. |
| **203B** | IRQ delivery — ack, notification delivery, waiter wake, mask/unmask; fast paths never take the broad lock | **OPEN** | External IRQs enter the same broad trap closure. |
| **203C** | Scheduler core; rank-1/rank-2 seams become **authoritative, not compatibility helpers** | **OPEN** — partial | **Correction, from source.** This row previously read "the rank-1 seam is authoritative for queue-advancing dispatch on **x86_64 only**", citing `d6_genuine_enabled()`. That cites the wrong predicate: U4 introduced `queue_advancing_dispatch_enabled()` (`src/kernel/boot/mod.rs`) as the CANONICAL predicate for queue-advancing blocking dispatch, and it is **architecture-neutral** — `!d6_controlled_switch_proof_enabled() && !d6_switch_a_enabled()`, with no `cfg!(target_arch)`. `d6_genuine_enabled()` still exists and still is `cfg!(target_arch = "x86_64") && …`, but it governs the D6 genuine-seam observation, a different question its own doc comment spells out. Queue-advancing dispatch is therefore not x86_64-only. The drain re-acquisition class is fully retired: of the **7** remaining runtime-required callsites, **0** are post-lock drains (§1.4a). What remains is the authoritative trap dispatch itself (2), the production post-switch architectural-state restore (ordinary x86_64/AArch64 path split and lock-free; retained broad tail for functional D6 stack-repair cleanup) (1) and the recv/delivery boundary (4). **U9/203C label correction:** that middle site was published as "the D3-fenced D6 controlled-proof restore". It was never D6-exclusive — the PRODUCTION post-switch architectural-state restore ran inside the same acquisition — and it is no longer a restore: U9 split that restore onto `post_switch_restore_arch_thread_state_split` (rank-1 admission and bind, rank-2 gather, then a lock-free arch apply), so an ordinary production switch on x86_64 or AArch64 now enters no broad acquisition here. What is left is `post_switch_restore_broad_tail`: the D6 proof / D6-SWITCH-A cleanup, plus the statically-unreachable RISC-V restore. The census does not move, and the reason is D3, not effort — `d6_ensure_post_cleanup_task_stacks_mapped` allocates backing frames (rank 6) and maps them across address spaces, so a split form would need `with_memory_split_mut`, fenced by §14.4. **203C stays OPEN/PARTIAL** because scheduler operations still execute inside those two authoritative trap dispatches and that site's D3-fenced broad tail remains. |
| **203D** | Cross-CPU work; AArch64/RISC-V may stay BSP-only **provided APs are explicitly wake-only and no runnable task can be stranded** | **OPEN** — x86_64 live-proven, knob-gated | x86_64: shootdown mailboxes, reschedule IPIs both directions, remote wake, cross-CPU placement, per-CPU current — all live at SMP=2 under default-off knobs; production scheduler still BSP-only. The AArch64/RISC-V wake-only + no-stranding argument the stage requires is **not documented**. |

### 3.6 Phase 7 — Remove the monolithic runtime path

| Stage | Scope | Status | Evidence and gap |
|-------|-------|--------|------------------|
| **204A** | Broad-lock callsite census, every runtime use classified boot-only / test-only / runtime-required / obsolete fallback; **no undocumented runtime callsite** | **COMPLETE** | §1.4a: all **7** callsites enumerated with file, line, enclosing symbol, form, role, why it remains and expected retiring directive. **0 boot-only, 0 test-only, 0 obsolete, 7 runtime-required, 0 undocumented.** (Stage 199D retired the AArch64 handled-split syscall return; U1 deleted the two obsolete acquisitions, 49 → 47; U2 relocated the three test-only ones, 47 → 44; U3 has since retired the entire drain class, both x86_64 BSP saved-resume acquisitions and the x86_64 ED-2 next-task placement, 44 → … → 10 → 8 → **7**. The census is exactly the runtime-required set.) Raw/global `KernelState` mutation outside the three `SharedKernel` methods: none exists (§1.5). Kept honest by `tests/broad_lock_census_guard.rs` (7 tests), which recomputes the census from source and fails on any added or removed production callsite. |
| **204B** | Decompose `KernelState` ownership; `SharedKernel` may remain a container but must not serialize the kernel | **OPEN** — partial foundation | 11 ranked domain locks and a full seam set already exist, but `with_cpu` still forms a broad `&mut KernelState`. |
| **204C** | Remove fallback-to-global handlers | **OPEN** | Five families live: default-deny `_ => None` (`syscall_split.rs:885`), four in-helper `None` declines, drain `reason=state_changed` re-acquires, the reply-timeout broad completion, and `d6_genuine_enabled()` being compile-time false on two architectures. |
| **204D** | Remove retirement scaffolding | **OPEN** | `GLOBAL_LOCK_DROP_TRAP_PATH_ACTIVE`, one-shot class logging and the foundation oracles are all live. |
| **204E** | Delete the runtime `SpinLock` + anti-reintroduction guard | **OPEN** | `state: SpinLock<KernelState>` (`runtime.rs:232`) present; no guard exists. |

### 3.7 Phase 8 — Full unlocking seal

| Stage | Scope | Status | Evidence and gap |
|-------|-------|--------|------------------|
| **205A** | Complete syscall matrix — arch, class, locks, blocking, post-lock work, rollback, **address-space restore**, live proof. **Every runtime cell localized.** | **OPEN** — matrix drafted, localization false | §2 supplies the matrix across all three architectures with locks / blocking / post-lock / rollback / hosted / live columns. Two gaps: the **address-space restore** column is not populated per cell, and the exit condition (every runtime cell localized) is false while **7** runtime-required broad callsites remain. **205A reports cells; it is not where defects are retired.** |
| **205B** | Fault-injection matrix at every transactional boundary | **OPEN** — isolated precedents | Shared-region 12-case race seal, reply-cap 18-case negative seal, 24 deterministic ServerDies races. No unified matrix; no coverage of allocation failure, slot exhaustion, queue full, or shootdown failure. |
| **205C** | Long-running concurrency torture with all anomaly counters zero | **OPEN** | No sustained harness exists, and no torture load has been run. Separately, the hosted suite cannot currently *serve* as such a harness because its own fixtures contend (§0) — that is test-infrastructure debt, a prerequisite rather than a part of this stage. |
| **205D** | Cross-arch full-unlock seal — `KERNEL_RUNTIME_GLOBAL_LOCK_CALLS … count=0` ×3, `KERNEL_FULL_UNLOCK_SEAL … result=ok` ×3, `KERNEL_FULL_UNLOCK_CROSS_ARCH_SEAL arches=3 result=ok` | **OPEN** | **None of the three marker families exists anywhere in the tree** (grep over `src`, `crates`, `tests`, `scripts`). |

### 3.8 Summary

| Phase | Complete | Partial foundation | Open |
|-------|----------|--------------------|------|
| 2 — IPC | 0 of 5 | 199D, 199E | 199C, 199F, 199G |
| 3 — Capability | 0 of 4 | 200A, 200C | 200B, 200D |
| 4 — VM | 0 of 7 | 201B, 201F | 201A, 201C, 201D, 201E, 201G |
| 5 — Lifecycle | 0 of 6 | 202D | 202A, 202B, 202C, 202E, 202F |
| 6 — Timer/IRQ/sched | 0 of 4 | 203A, 203C, 203D | 203B |
| 7 — Monolith removal | **1 of 5** (204A) | 204B | 204C, 204D, 204E |
| 8 — Seal | 0 of 4 | 205A | 205B, 205C, 205D |
| **Total** | **1 of 35** | 12 | 22 |

**No canonical stage in Phases 2–6 or 8 is complete.** The one completed stage, 204A, is
documentation rather than lock retirement.

> **Arithmetic correction.** An earlier revision reported *1 of 34* with 11 partials. Phase 7
> was the only row written without an `N of M` denominator, and the totals silently counted it
> as four stages. **The dropped stage was `204B` (decompose `KernelState` ownership), the sole
> Phase-7 partial**, which is why both the total (34 → **35**) and the partial count
> (11 → **12**) were low by exactly one. All 35 stages were, and remain, individually
> documented and classified; only the summary arithmetic was wrong. `204B` is classified
> **partial foundation**: the eleven ranked domain locks and the `*_split_mut` / `*_split_read`
> seam set already exist, but `with_cpu` still forms a broad `&mut KernelState`, so the
> container still serializes the kernel.


### 3.9 Documentation defects found during the stage mapping

* **Stage 200C2C was entirely undocumented.** The three-architecture reply-timeout matrix
  (6 live cells, canonical 199E evidence) existed only in commit messages. Migrated into
  `doc/IPC.md` §8.4 and `doc/PROJECT_HISTORY.md`.
* **`doc/SYSCALL_ABI.md` was stale**: it declared "Public syscall count: 16 (`0..=15`)"
  while NR 16 `ExitCurrentTask` had landed, and its slot matrix still listed `16..=22` as a
  reserved gap. Both corrected.
* **`doc/STATUS.md` was roughly seventy stages stale**, describing Stage 129–132 as the
  frontier.
* **Three doc references were broken and all are now repaired** — see
  `doc/DOCUMENTATION_MAP.md` "Broken references found in Pass 6 — all repaired".
  `doc/ABI_CONTRACT_FREEZE.md` was deleted in `3c86f362` with no migration while
  `scripts/check-contract-doc-enforcement.sh` still grepped it, so that gate could not
  pass; its content is recovered, re-verified and folded into `doc/SYSCALL_ABI.md`.

### 3.10 Gate status

**Every repository gate passes — 13 of 13.**

| Gate | Result |
|------|--------|
| `check-boundary-milestone-freeze` | ✅ |
| `check-ci-workflow-enforcement` | ✅ |
| `check-contract-doc-enforcement` | ✅ (was failing — repaired, see §3.9) |
| `check-crate-graph-boundary` | ✅ |
| `check-current-contracts` | ✅ |
| `check-hal-conformance-targets` | ✅ |
| `check-kernel-arch-boundary` | ✅ (was failing — repaired, see below) |
| `check-pr-scope-and-message` | ✅ |
| `check-proc-vfs-codec-freeze` | ✅ |
| `check-roadmap-readiness` | ✅ |
| `check-service-arch-boundary` | ✅ (was failing — repaired, see below) |
| `check-service-domain-ownership` | ✅ |
| `check-tid-allocation-policy` | ✅ |

Two source-boundary gates were red on `origin/main` (`757993b`) and remained red through
the first two revisions of this branch. Both are now repaired, minimally and
architecturally — no behaviour changed in either case.

**`check-kernel-arch-boundary`** rejected `target_arch = "x86_64"` in
`src/bin/kernel_boot.rs`: the freestanding entry point chose between calling `run()`
directly (x86_64, where `prepare_arch_boot` has already consumed the IRQ-controller
description) and `run_kernel_boot(run)` (everything else). The rule is that the bin routes
ISA details through `src/arch/*`, and that predicate is genuinely an arch-layer decision.
It moved into `arch::boot_entry::enter_kernel_run_loop`, which the bin now calls
unconditionally. The two-arm `cfg` is byte-identical; only its location changed.

**`check-service-arch-boundary`** reported
`crates/yarm-control-plane-servers/src/bin/crash_test_srv.rs:1: missing delegation to
service/runtime entrypoint`. Every other control-plane bin is entry glue that calls
`yarm_control_plane_servers::run_<name>()`; `crash_test_srv` alone carried its whole
service body inline. The body moved to `control_plane::crash_test`, exported as
`run_crash_test_srv()`, and the bin now matches its five siblings. The marker sequence
(`CRASH_TEST_SRV_ENTRY` → `_READY` → `_DELAY_BEGIN` → `_DELAY_DONE` → `_FAULT_NOW`), the
128-yield delay and the deterministic null-write fault that SUP-L5B depends on are all
preserved; the delay bound is now a shared constant so the hosted and freestanding paths
cannot drift.

---

## 4. Roadmap to full unlock

The ordering is the canonical phase order (`doc/KERNEL_UNLOCKING.md` §0). Phases 2–6
retire subsystems; Phase 7 removes the monolith; Phase 8 seals. Within a phase, a seal
stage cannot precede the stages it seals.

Because **no** Phase 2–6 stage is complete, the useful near-term sequencing is:

| # | Work | Canonical stage | Why now |
|---|------|-----------------|---------|
| — | ServerDies reply-link accounting repair | **199D** increment (+ 202D cleanup) | **LANDED** — removed the tree's only `result=fail` and unblocked every ServerDies live cell (`doc/IPC.md` §8.5) |
| 2 | x86_64 ServerDies live cell | 199D | first exercise of `revalidate_idle_owner_after_drains`, which has never run in QEMU |
| 3 | RISC-V `ExitCurrentTask` runner re-run | 202D | pure execution debt; the kernel chain is already proven correct |
| 4 | AArch64 + RISC-V ServerDies live cells | 199D | completes server-crash cleanup proof across architectures |
| 5 | Flip `ipccall_direct_proof_enabled()` to production default | 199D | until this lands, the entire off-lock direct-IPC transaction benefits nothing |
| 6 | AArch64 + RISC-V reply-timeout scan off-lock | 199E | the wrapper deletion half is **delivered by U1** (49 → 47); the remaining, and larger, half is porting the AArch64/RISC-V scans off-lock, which U1 did **not** do |
| 7 | `IpcSend` timeout + `IpcCall` timeout retirement | 199E | the two untouched quarters of 199E |
| 8 | Blocking `IpcSend` sender-waiter publication | 199C | largest remaining Phase-2 item |
| 9 | Notification signal/wait/timeout seams | 199F | last Phase-2 subsystem before the 199G seal |
| 10 | Wire the `HELPER_ONLY` capability seams into production | 200A–200C | Phase 3 currently has zero production wiring |

Phases 4–6 follow. Phase 7 (204B–204E) is the actual broad-lock removal and cannot start
meaningfully until Phases 2–6 have localized their paths; 204A is already complete and its
census is the input to 204B.

---

## 5. Highest-priority blockers

| # | Blocker | Where | Blocks |
|---|---------|-------|--------|
| **B1** | `revalidate_idle_owner_after_drains` has never run in QEMU | `runtime.rs:665`, wired `descriptor_tables.rs:1324` | the ServerDies live programme rests on an unexercised repair. **Now the leading blocker** — the link-accounting `result=fail` that used to head this list is resolved (§3.1, `doc/IPC.md` §8.5), leaving no hard failure in the tree |
| **B2** | NR 6 / NR 7 off-lock direct IPC is default-OFF | `mod.rs:3095` | 199D — the landed transaction delivers no production benefit |
| **B3** | `d6_genuine_enabled()` is compile-time x86_64-only | `mod.rs:766` | 203C; AArch64/RISC-V cannot retire any queue-advancing class |
| **B4** | Every capability seam is `M2_SEAM_HELPER_ONLY` | `cap_transfer_split.rs`, `cap_memory_mint_split.rs`, `cap_transfer_materialize_split.rs`, `cap_transfer_delegation_split.rs` | all of Phase 3 (200A–200D) |
| **B5** | `FutexWait` off-lock seams landed helper-only and were never wired | `syscall_split.rs:786`–`803` | 203C; the largest blocking class stays broad-lock-only |
| **B6** | Reply-timeout scan off-lock on x86_64 only; `IpcSend`/`IpcCall` timeouts untouched; broad fallback survives | `runtime.rs:3725`; `IPC_REPLY_TIMEOUT_LOCK_STATUS scan_broad_lock=1` on AArch64/RISC-V | 199E |
| **B7** | RISC-V `ExitCurrentTask` live cell never earned — kernel chain proven correct, runner bound corrected, re-run not executed | `5488d8e` | 202D |
| **B8** | Parallel `cargo test --lib` produces 58–71 shared-state assertion failures from process-global counters and one-shot latches — **test-infrastructure debt**, not a kernel defect and not 205C completion work | `stage200d1_server_death`, `stage200c_reply_timeout_transaction`, `stage198e3b2b_drain_switch`, `stage200d2a_deferred_death`, ~15 more | keeps every hosted claim single-threaded-only; a prerequisite for using the hosted suite as a 205C harness |
| **B9** | AArch64 re-acquires the broad lock on its split return path | `trap_entry.rs:1432` | 204B/204E must localize it; **205A reports the cell, it does not retire it** |

The memory-corruption blocker recorded in the first revision of this document is
**resolved** — see §0 and `doc/KERNEL_TEST_RULES.md` Rule H1.

---

## 6. Smallest next production stage

### Flip `ipccall_direct_proof_enabled()` to a production default on x86_64 — a **199D** increment

The previous recommendation (the ServerDies reply-link accounting repair) has **landed**;
see §3.1, §3.4 and `doc/IPC.md` §8.5. There is no longer a hard `result=fail` in the tree.

Two things are now unblocked, and they are different kinds of work:

* **Live proof, no production code** — the x86_64 ServerDies live cell. The kernel chain is
  complete, the accounting is repaired, and `revalidate_idle_owner_after_drains`
  (blocker **B1**) has still never executed in QEMU. One clean boot both earns the first
  ServerDies cell and exercises that repair. This is the highest-value next act, but it is
  a runner act, not a production change.
* **Smallest production change** — flip the NR 6 / NR 7 direct-IPC gate
  (`ipccall_direct_proof_enabled()`, `src/kernel/boot/mod.rs:3095`) from a default-OFF
  proof knob to the production default on x86_64.

**Why the gate flip is the right production increment:** the entire off-lock direct
request/reply transaction is implemented, hosted-tested and live-proven at SMP=2 in both
directions (`STAGE_199_X86_DIRECT_IPC_FINAL_SEAL … result=ok`), yet **no production boot
takes it**, so it delivers nothing today. It is one production path, the seals that must
re-run green already exist, and it converts landed-but-dormant work into the first genuine
production benefit of canonical 199D.

**Exit criteria:** a normal x86_64 boot services NR 6 and NR 7 through the off-lock
transaction with no knob set; every Stage 199 seal re-runs green **ungated**; the feature-off
image stays marker-clean; AArch64 and RISC-V are untouched (their flip is 199D's next
increment).

**Hosted tests:** ≥12, including gate-removal guards proving no production path still reads
the knob, and the fallback still being reachable for the cases the helpers decline.

**Live cells:** the existing Stage 199 cells re-earned **ungated**. **Expected broad-lock
callsite reduction: 0** — the off-lock path already exists; this makes it reachable.

Neither act completes canonical 199D. The stage additionally requires the full call/reply
transaction proven with no broad-lock fallback, and server-crash cleanup proven live on all
three architectures.

---

## 6.1 Why the NR6/NR7 production-default flip is NOT the smallest next increment

Recorded because the flip was attempted and stopped, and the reason is a design constraint
rather than an oversight.

Making the off-lock NR 6 / NR 7 path production-default on x86_64 was expected to be a
one-predicate change to `ipccall_direct_proof_enabled()`. It is not: **enablement is
two-layered**, and the proof gate is only the outer layer.

| Layer | Site | Effect |
|-------|------|--------|
| 1 — proof gate | `ipccall_direct_proof_enabled()` (`mod.rs:3095`), consumed at `syscall_split.rs:243/298/310`, `trap_entry.rs:1403/1430`, `riscv64/trap.rs:451` | admits NR 6 / NR 7 to the split dispatcher at all |
| 2 — **oracle endpoint confinement** | `ipccall_direct_oracle_request_endpoint_is` / `..._reply_endpoint_is` (`mod.rs:3496/3502`), enforced inside `try_split_ipccall_direct_into_frame` (`syscall_split.rs:648`) and its NR 7 twin | services **only the oracle's** request/reply endpoint; every other endpoint returns `None` → legacy broad-lock path |

Layer 2's own comment states the intent: *"confine the off-lock request path to the oracle's
request endpoint so a NORMAL system IpcCall (the live service chain) stays byte-identical on
its legacy path **even while the proof gate is armed**."*

So removing only the proof-gate dependency makes the path *reachable* but leaves it
declining every ordinary `IpcCall`. The two proof obligations — "normal feature-off x86 boots
use the off-lock NR6/NR7 path" and "no broad-lock fallback for eligible x86 NR6/NR7" — are
**unachievable** by that change alone.

Removing layer 2 as well is not a small increment. It used to collide with a second
constraint as well: the blocked-server / blocked-caller acknowledgement was a **single
slot** classified ORACLE-ONLY / SINGLE-OUTSTANDING-PAIR, whose real-build `publish` refused
a second simultaneous pair. The off-lock request path requires a committed ack before it
will service a call, and a production service chain runs many concurrent bound `IpcCall`s —
the x86_64 ServerDies cell measured **54 reverse links in a single boot** — so unconfining
the path would have driven multiple outstanding pairs through a one-pair slot.

**That prerequisite is now met.** `src/kernel/direct_ack_store.rs` implements the bounded,
endpoint-indexed, generation-bearing multi-pair store the Stage 199A2D1 race model named:
`DIRECT_ACK_STORE_CAPACITY` independent `(endpoint_index, endpoint_generation)` pairs
coexist under a reserve → commit → consume/cancel lifecycle, with exactly-once
acknowledgement, incarnation-exact identity, fail-closed rejection of stale/duplicate/
foreign consumption, capacity refused *before* any irreversible publication, and
leak-free rollback. Both ack modules are now endpoint-keyed views over it, and both
split-dispatch consumers name the exact endpoint incarnation they are entitled to. Proved
by `stage199d_multi_pair_races` (deterministic barrier-aligned races over 2 and
`DIRECT_ACK_STORE_CAPACITY` simultaneous pairs, contended consumption, capacity
exhaustion, same-endpoint reservation, stale/foreign consumption, reserve→cancel rollback),
`stage199d_multi_pair_boundary`, and the store's own unit tests. See `doc/IPC.md` §8.6.

**Still blocking the flip.** With the acknowledgement prerequisite met, the flip was
attempted again and stopped a second time. Removing the two gates is *mechanically* small,
but the direct transaction body itself was written against the **oracle's** message
contract, not the production one. Three defects were found by audit; each would be a
correctness regression on a normal boot, and none is a gating question.

### 6.1.1 HARD-STOP A — RESOLVED: the NR6 direct delivery now conforms

**The defect.** Production `IpcCall` frames a request as `[app_opcode_le(2)] ++ data`
(`crates/yarm-user-rt/src/lib.rs:986`). Because the kernel message is built with
`opcode = OPCODE_INLINE` and `flags = FLAG_REPLY_CAP`, the inline-prefix framing predicate
is **true**, so every legacy delivery path stripped the 2-byte prefix and reported the
application opcode in the metadata. The direct NR6 transaction did neither: it copied the
snapshot payload verbatim and encoded `OPCODE_INLINE` with the unstripped length. A
receiver observed:

| Metadata field | Legacy (blocked recv-v2 reply-cap delivery) | Direct NR6 (before) |
|---|---|---|
| `meta.opcode` | application opcode (payload bytes 0..2) | `OPCODE_INLINE` (0) |
| `meta.payload_len` | `data.len()` | `2 + data.len()` |
| payload buffer | `data` | `[opcode_le] ++ data` |
| `meta.flags` | `0` | `FLAG_REPLY_CAP` |

Userspace decodes **exclusively** from the metadata — `ipc_recv_v2` states it outright
(`crates/yarm-user-rt/src/lib.rs:425`) and takes `opcode = meta.opcode` (`:469`) with
`payload[..meta.payload_len]`. Production servers dispatch on that opcode (e.g.
`crates/yarm-fs-servers/src/fs/initramfs/service.rs:212`). The oracle did not catch it
because its server reparsed the prefix itself and asserted the unstripped framing.

**The fix.** One canonical delivery projection now serves every path:
`src/kernel/syscall/ipc_recv_core.rs` holds `RecvDelivery`,
`project_recv_delivery(&Message)`, `project_recv_delivery_parts(opcode, flags, sender, raw)`
and `should_strip_inline_opcode_prefix_parts`. It determines the receiver-visible
application opcode, the payload offset and length, the reply-cap `recv_meta_flags`, and the
malformed/too-short disposition (a framed message whose raw payload is shorter than the
2-byte prefix falls back to the sender's own opcode and the verbatim payload — the frozen
historical behaviour, preserved deliberately rather than "fixed" into a rejection).

Converged onto it:

| Site | What changed |
|---|---|
| `src/kernel/syscall.rs` × 4 (blocked-waiter completions) | four identical inline copies replaced by `project_recv_delivery` |
| `src/kernel/syscall/ipc.rs` (immediate full-recv) | inline copy replaced by `project_recv_delivery` |
| `src/kernel/syscall/ipc_abi.rs` | `should_strip_inline_opcode_prefix` delegates to the canonical rule |
| `src/kernel/ipccall_direct_txn.rs` (direct NR6) | projects the header words it *would* have framed, copies `delivery.app_payload`, encodes via the shared blocked-waiter encoder |
| `src/kernel/syscall.rs`, `src/runtime.rs`, direct NR6 | all three blocked-waiter producers share `encode_blocked_waiter_meta` |

The oracle server was rewritten to consume the **ordinary production `ipc_recv_v2`
contract** — `msg.opcode` from the metadata and `msg.as_slice()` as the data, with no manual
prefix reparse. Its marker changed from `framed_ok=…` to `opcode_ok=… data_ok=…`, and the
three per-arch runner greps were updated to match (the oracle core is arch-neutral).

**Proof.** `stage199d_delivery_projection_differential` feeds the same message through BOTH
deliveries and compares every receiver-visible field. Neither side is computed by the test:
the legacy observation comes from a real `IpcCall` trap
(`handle_ipc_call` → `complete_blocked_recv_for_waiter`, which writes the receiver's payload
and metadata through `copy_to_user`; the deferred reply-cap producer declines in a hosted
build because `GLOBAL_LOCK_DROP_TRAP_PATH_ACTIVE` is clear), and the direct observation
comes from `drain_direct_request_post_work`. Compared: `status`, `opcode`, `flags`,
`payload_len`, `cap_id`, `recv_meta_flags`, `sender_tid`, the payload bytes read back from
the receiver's own address space, and the reply-cap identity (both resolve to a `Reply`
object in the server's cnode). Cases: empty application data, nonzero application opcode,
zero application opcode, the maximum framed inline payload (126 bytes of data in a 128-byte
frame), and the malformed too-short prefix.

**Live proof.** Re-earned round-trip cell at commit
`458bb3d4505e1aac3747d4c653463bf1a07eb1b2` (tree
`97513076e09248c5fad86b1fd9ce3e3ca71da81f`):
`STAGE_199_IPCCALL_REPLY_DIRECT_LIVE_SEAL arch=x86_64 classes=2 live_cells=2
duplicate_replies=0 duplicate_wakes=0 result=ok`. The boot log carries the two numbers that
were wrong before — `opcode=1543` (`0x0607`, the application opcode; previously `0`) and
`plen=8` (the stripped length; previously `10`) — with `framed_ok=` absent and
`YARM_BOOT_OK` present. This **supersedes** the identically-named seal earned at `2c07ac96`
for the NR6 delivery path. Recorded in `doc/IPC.md` §8.6.1.

**Scope kept.** The proof gate stays proof-only, the oracle endpoint confinement is
unchanged, the error disposition (B) and return lanes (C) are untouched, and no endpoint-mode
policy was added.

### 6.1.2 HARD-STOP B — RESOLVED: typed disposition contract

**The defect.** Both split helpers discarded the transaction result
(`let _ = shared.drain_direct_request_post_work(&work);` and its NR7 twin), each followed
unconditionally by `frame.set_ok(0, 0, 0)`. Every failure the transaction classifies became
**success with no message delivered** — silent loss, no error, no fallback. Invisible on the
oracle path, which never fails.

**The fix.** `src/kernel/direct_disposition.rs` holds one pure, exhaustive mapping per
direction onto three dispositions — `Completed`, `DeclinedBeforeMutation`,
`Failed(SyscallError)`. **No wildcard arm**: adding a variant to either error enum is a
compile error until its disposition is decided. Neither drain's `Result` is discarded.

`DeclinedBeforeMutation` is admissible only when all six conditions hold of the state the
transaction *leaves*: no reply record reserved or committed, no capability minted or
installed, no user payload/meta copied, no waiter or run-queue change, no acknowledgement
committed as a delivery, no wake published. Two clarifications are load-bearing and are
recorded in the module: a completed rollback of a `Reserved` (never-invokable) record and a
revoked provisional mint genuinely leave nothing; and a claimed-then-discarded
acknowledgement published nothing — it only forfeits the direct path's own retry, which
fails safe. Any *attempted* user copy disqualifies fallback, because a faulted copy may have
written a prefix.

`Failed` encodes the canonical error with `frame.set_err(err.code())` — byte-for-byte how the
global-lock handler encodes a `SyscallError` (`fault_state.rs`), so frame parity reduces to
error-code equality.

#### Request disposition table (14 variants, exhaustive)

| Variant | Disposition | State left behind | Legacy equivalent |
|---|---|---|---|
| `WouldBlock` | Declined | pristine; ack restored | legacy queues or blocks the caller |
| `LeaseNotClaimed` | Declined | pristine (duplicate drain) | legacy re-runs the send |
| `CallerGone` | Declined | pristine; no cap resolved | legacy raises the canonical cap error |
| `SendEndpoint(_)` | Declined | pristine | `validate_endpoint_right(cap, SEND)` |
| `ReplyEndpoint(_)` | Declined | pristine | `validate_endpoint_right(reply, RECEIVE)` |
| `EndpointGenerationChanged` | Declined | pristine | legacy re-resolves the endpoint |
| `RecordFull` | Declined | pristine (probe/reserve refused) | `create_reply_cap_for_caller` table-full error |
| `ServerCnodeMissing` | Declined | reservation cancelled | legacy fails later in materialization |
| `MintFailed` | Declined | reservation cancelled, mint revoked | `materialize_received_message_cap` → `CapabilityFull` |
| `PayloadCopyFault` | **Failed(`InvalidArgs`)** | a user copy was attempted | `complete_blocked_recv_for_waiter` → `InvalidArgs` |
| `MetaCopyFault` | **Failed(`InvalidArgs`)** | a user copy was attempted | same, after rolling the cap back |
| `WaiterLost` | **Failed(`WrongObject`)** | payload **and** meta already in the server's address space | none — legacy would have *queued*; see below |
| `ServerGone` | **Failed(`ServerDied`)** | waiter claimed, deliberately not restored | the request will never be answered by that incarnation |
| `RecordCommitFailed` | **Failed(`Internal`)** | server committed `Runnable` | defensive; unreachable |

#### Reply disposition table (10 variants, exhaustive)

| Variant | Disposition | State left behind | Legacy equivalent |
|---|---|---|---|
| `WouldBlock` | Declined | pristine | legacy `ipc_reply` runs |
| `LeaseNotClaimed` | Declined | pristine (duplicate drain) | legacy re-runs the reply |
| `ReplyCapResolve(_)` | Declined | pristine | legacy raises the canonical cap error |
| `ReservePreconditionFailed` | Declined | pristine (reservation refused) | legacy one-shot/stale-record error |
| `WaiterLost` | Declined | pristine — the **pre-reserve, pre-copy** check | legacy re-resolves the caller waiter |
| `PayloadCopyFault` | **Failed(`InvalidArgs`)** | a user copy was attempted | legacy reply copy fault → `InvalidArgs` |
| `MetaCopyFault` | **Failed(`InvalidArgs`)** | a user copy was attempted | same |
| `WaiterLostAfterCopy` | **Failed(`WrongObject`)** | reply already in the caller's address space | stale reply authority |
| `CallerGone` | **Failed(`WrongObject`)** | waiter claimed, record discarded | the reply cap names a caller that no longer exists |
| `RecordConsumeFailed` | **Failed(`Internal`)** | caller committed `Runnable` | defensive; unreachable |

**One enum change was required.** The reply `WaiterLost` was returned from *two* positions
with **different** post-states — step (2), before any reservation or copy, and step (5),
after both copies had landed in the caller's address space. One variant cannot carry two
dispositions, so step (5) is now `WaiterLostAfterCopy`.

**Where honest parity does not exist.** For request `WaiterLost`, legacy would find no
endpoint waiter and *queue* the message, returning success. The direct path cannot queue —
the request bytes are already in the server's buffer — so it reports the stale-authority
error rather than inventing parity or risking a duplicate delivery. This is recorded rather
than papered over.

**Proof.** `stage199d_delivery_projection_differential::injection` injects each
deterministically reachable variant through the real drain and asserts the exact error, its
disposition, zero reply-record/cap/waiter/wake leak, and zero duplicate delivery. For both
copy faults the frame error code is compared against the code the **legacy path actually
produces** for the same injected condition (an unmapped destination), measured in the same
test. The pure mapping is covered exhaustively by `direct_disposition`'s own tests, whose
per-variant tables are the mutation guards: every arm is pinned individually, the tables are
asserted duplicate-free and count-exact, and `failure()`/`permits_legacy_fallback()` are
asserted mutually exclusive.

**Race-only variants.** `ServerGone`, reply `CallerGone`, `WaiterLostAfterCopy`,
`RecordCommitFailed` and `RecordConsumeFailed` cannot be injected deterministically in a
single-threaded hosted build: the prevalidate and commit steps evaluate the *same* predicate
with no yield between them, the two waiter reads hit the same slot, and the record-commit
branches are defensive. No production test hook was added to force them (a guard asserts the
transaction carries none). All five are `Failed`, pinned by test.

### 6.1.3 HARD-STOP C — RESOLVED: the successful return lanes match legacy

**The defect.** Legacy `handle_ipc_call` ends its success path with
`frame.set_ok(0, 0, 0)` followed by `encode_transfer_cap_ret(frame, None)?`
(`src/kernel/syscall/ipc.rs`), which writes `ret2 = SYSCALL_NO_TRANSFER_CAP` (`u64::MAX`).
The direct path wrote `set_ok(0, 0, 0)` alone, leaving `ret2 = 0` — a silent divergence from
the legacy ABI on the **successful** path.

**The audit did not confirm NR7 was already correct.** `handle_ipc_reply` ends with the
*identical* two-call encoding, so the direct reply path's `ret2` diverged exactly as NR6's
did. Both are fixed by one shared encoder, which is precisely why sharing it is correct
rather than merely convenient.

**The fix.** `direct_disposition::apply_direct_disposition` is the single frame-encoding site
for both directions:

| Disposition | Frame effect |
|---|---|
| `Completed` | `set_ok(0, 0, SYSCALL_NO_TRANSFER_CAP as usize)` — the sentinel comes from the same constant `encode_transfer_cap_ret` writes, not a duplicated literal |
| `Failed(err)` | `set_err(err.code())`, which zeroes `ret0`/`ret1`/`ret2` first, so no stale success value — including the sentinel — can survive |
| `DeclinedBeforeMutation` | nothing written; the legacy fallback receives a pristine frame |

Neither split helper writes a return lane after the drain (asserted structurally).

**Proof.**

* `direct_request_success_lanes_match_legacy_byte_for_byte` — runs a SUCCESSFUL legacy
  `IpcCall` trap, captures `error`/`ret0`/`ret1`/`ret2`, and compares every lane against the
  production encoder's output. The encoder is fed a **poisoned** frame first, so parity
  cannot be an accident of a zeroed frame.
* `direct_reply_success_lanes_match_legacy_byte_for_byte` — pins at source level that both
  legacy handlers end with the same `set_ok` + `encode_transfer_cap_ret` pair (adjacent
  lines), and that `encode_transfer_cap_ret(_, None)` writes `SYSCALL_NO_TRANSFER_CAP`, then
  asserts the encoder's lanes. Driving a successful legacy `IpcReply` end-to-end
  additionally requires the caller committed-blocked on its reply endpoint, which the
  NR6-oriented fixture does not arrange; the lane *values* are pinned empirically by the
  `IpcCall` baseline and the *encoding* is pinned for both handlers.
* `failed_dispositions_leave_no_stale_success_lane` — starts from a full success frame
  (sentinel present) and asserts every `Failed` arm clears all three lanes.
* `declined_disposition_leaves_the_frame_untouched` — asserts no return lane, no syscall
  argument and not the syscall number changes before fallback.
* `successful_drain_encodes_the_legacy_success_lanes` — end-to-end through the real drain.

**Live attestation.** `yarm-user-rt` gained `ipc_call_with_transfer_ret`, which `ipc_call`
delegates to (one syscall sequence, identical behaviour), returning the transfer-cap lane.
The oracle client compares it against `SYSCALL_NO_TRANSFER_CAP`, emits
`IPCCALL_DIRECT_ORACLE_CLIENT_CALL_RET2`, and **gates** its round-trip completion on it; the
runner requires that marker with the exact numeric sentinel. Observed on the sealed boot:

```
IPCCALL_DIRECT_ORACLE_CLIENT_CALL_RET2 ret2=18446744073709551615
    expected=18446744073709551615 ret2_ok=1 result=ok
```

Replacement seal at commit `a4bb63e3e83e93ecc3e9e33582e493c8b37c33fe` (tree
`2f0fddddfccd2b5018c761a32967804d8f64ea95`), recorded in `doc/IPC.md` §8.6.

**One thing the live run caught that hosted tests could not.** The first attempt also added
`call_ret2_ok=1` to the round-trip completion marker. `user_log` truncates at 192 bytes and
that line was already at the cap, so the boot silently clipped ` result=ok` and the runner
failed closed. The evidence now rides in the dedicated marker and the completion literal is
unchanged; the completion is still *gated* on the attestation. A hosted test could not have
found this — only a real boot through the real logging path.

### 6.1.4 Non-blocking gaps found in the same audit

* **No endpoint-mode check.** The direct transaction never inspects `EndpointMode`. Generic
  production eligibility must restrict it to the mode it actually implements (`Buffered`);
  `Synchronous` endpoints carry rendezvous semantics (`src/kernel/boot/ipc_state.rs:5510`,
  `:6092`) the direct path does not reproduce. Rights *are* already enforced —
  `resolve_endpoint_send_cap_in_pid_from_raw` requires `SEND`
  (`src/kernel/boot/orchestrator_state.rs:2084`) and the reply-endpoint resolver requires
  `RECEIVE`.
* **Observability.** The legacy path emits `IPC_CALL_BEGIN`, `IPC_CALL_WAKE_RECEIVER`,
  `IPC_CALL_SPLIT_DELIVERY` and `IPC_CALL_SENT_OR_QUEUED`; the direct path emits none of
  them. Any log-based check that assumes those markers on a normal boot would change
  meaning under the flip.

### 6.1.5 Status

**All three correctness defects are resolved.** The flip is no longer blocked by the two
gates, the acknowledgement store, delivery conformance (A), error disposition (B), or
return-lane parity (C). What remains is not defect repair but the enablement work itself:

~~A (delivery conformance)~~ **done** → ~~B (error disposition)~~ **done** →
~~C (return-lane parity)~~ **done** → **mode eligibility + production counters** →
**gate removal** → **live flip proof**.

**Mode eligibility and the production counters have landed.**
`src/kernel/direct_eligibility.rs` is the pure, exhaustive contract: NR6 requires `SEND`
rights, a current endpoint incarnation, `Buffered` mode and a supported message shape, and
`Synchronous` endpoints decline before any mutation to the legacy rendezvous path; NR7 stays
tied to a live one-shot `Reply` object with no invented mode requirement.
`src/kernel/direct_ipc_counters.rs` adds per-direction attempts / eligible /
declined_ineligible_mode / declined_preflight / declined_pre_transaction / completed /
failed_by_error_code / legacy_fallback_after_decline, plus the ack lifecycle and every
fail-closed fuse, with a balance invariant proved live (`balanced=1`, both directions). The
non-blocking gap §6.1.4 recorded is closed. See `doc/IPC.md` §8.6.4.

### 6.1.6 The gates are removed; the flip is HELD OFF on four new live blockers

**The gate removal has landed.** The outer proof-gate admission, the oracle request/reply
endpoint confinement in eligibility, and the oracle-only filtering at both acknowledgement
publication sites are all gone, replaced by arch-split predicates
(`ipccall_direct_admission_enabled`, `ipccall_direct_publication_enabled`,
`ipccall_direct_{request,reply}_endpoint_admitted`) that consult one compile-time constant.
Oracle selectors survive for scenario setup and diagnostics only; structural guards pin that
the split dispatcher contains no proof-gate and no oracle-endpoint reference, and that
endpoint admission short-circuits on the production constant. AArch64 and RISC-V still
resolve to the proof gate and the oracle confinement, so their boots are byte-identical.

**The flip itself is held off.** `ipccall_direct_production_enabled()` returns `false`;
changing it to `cfg!(target_arch = "x86_64")` is the whole enablement. It was flipped, built
and run on a normal feature-off x86_64 boot, and hard-stopped:

| constant | `scripts/qemu-x86_64-core-smoke.sh` |
| --- | --- |
| `false` | `all 6 service entries present exactly once` |
| `cfg!(target_arch = "x86_64")` | 6 entries **missing**, `PM_ELF_ZC_FAIL`, boot times out |

1. **Capability transfer is silently dropped** (fatal). The direct NR7 path never reads
   `SYSCALL_ARG_TRANSFER_CAP`; legacy `ipc_reply` does, and stashes a transfer handle. A
   cap-bearing reply taken by the direct path loses the capability, so VFS's read-only grant
   never reaches PM and the blkcache / virtio-blk / driver-manager chain never spawns.
2. **The acknowledgement store has no production release path.** Publication is driven by
   blocking, consumption only by direct delivery; any legacy-satisfied recv orphans a
   `Committed` slot forever.
3. **Orphans trip the overwrite fuse** — 17 trips on one short boot.
4. **Capacity pressure is structural** — capacity 8, more than 8 servers blocked at once.

Blockers 2–4 are one unpaired-lifecycle defect; blocker 1 is independent and is the one that
breaks the boot. All four were invisible under the confinement, which is exactly what the
confinement was hiding. Full evidence, live markers and fix directions: `doc/IPC.md` §8.6.5.

**No production-default seal is issued.** The oracle regression still passes
(`live_cells=2 result=ok`) and the feature-off boot is healthy with the flip held off. The
remaining sequence is: **transfer-cap handling** → **ack lifecycle release** → **capacity
re-derivation** → **live flip proof**.

### 6.1.7 Blockers 1–3 closed; capacity is the only one left

**Transfer-cap safety.** `DirectReplyFacts::transfer_cap_present` +
`DirectReplyEligibility::TransferCapUnsupported`: a cap-bearing reply declines before any
mutation and the legacy path does the transfer. The presence question is asked through the one
canonical `ipc_abi::transfer_cap_arg_present` predicate the legacy decode is itself built on, so
the two cannot disagree — including that a raw `0` *is* a capability id. The check precedes every
capability resolution, so a cap-bearing reply can never reach an acknowledgement claim or the
transaction, and the transaction contains no transfer machinery at all. Direct capability
transfer remains unimplemented.

**The acknowledgement lease is owned by the endpoint waiter lifecycle.**
`DirectAckStore::release` is a fourth slot state (`Released`) and the non-direct terminal edge,
exact in endpoint index, endpoint generation, waiter TID and waiter ASID. It is called from
`IpcSubsystem::release_direct_ack_lease`, which is called from exactly the three waiter-removal
primitives every canonical closing edge funnels through — `take_endpoint_waiter`,
`clear_endpoint_waiter_if_identity`, `clear_endpoint_waiters_for_identity` — and nowhere else.
Direct consume and non-direct release are mutually exclusive terminals, proved by two 200-run
deterministic races (edge-vs-edge, and release-vs-slot-recycle).

**Live, feature-off x86_64 boot with the flip temporarily enabled:** the service chain is fully
healthy (**all 6 service entries present exactly once**, `PM_ELF_ZC_FAIL count=0` — blocker 1
gone), the overwrite fuse went from **17 trips to 0**, and **52 NR6 / 64 NR7** leases were
retired by their departing waiters. **10** cap-bearing replies declined to legacy.

**The only remaining blocker is capacity.** The genuine post-release high-watermark is **8 —
full capacity** — with one `CAPACITY_REFUSED` per store. The eight live leases are not orphans:
`reserve == consume + release + cancel + live` is exact in both directions (113 == 53+52+0+8 and
113 == 41+64+0+8). Ten distinct servers blocked over the boot, and at `INIT_IDLE_PARK_BEGIN` the
resident services are all parked holding legitimate leases. `DIRECT_ACK_STORE_CAPACITY = 8` is
simply smaller than the steady-state parked-server count, so a ninth endpoint gets no lease and
falls back to legacy. Resizing was explicitly out of scope for this increment.

Two measurement corrections the live boot forced: the quiescent trigger moved to
`INIT_IDLE_PARK_BEGIN` (the previous trigger read `high_watermark=2` before the store went on to
saturate), and **`live == 0` is not a valid quiescence requirement for a running microkernel** —
`QuiescentVerdict::ok` now requires `no_orphaned_lease` instead. Full evidence: `doc/IPC.md`
§8.6.6.

### 6.1.8 Blocker 4 closed — x86_64 NR6/NR7 is the production default

**Capacity is derived, not chosen.** `DIRECT_ACK_STORE_CAPACITY` is
`crate::kernel::boot::ENDPOINT_WAITER_SLOTS` — the length of the authoritative endpoint
receive-waiter table — with compile-time assertions pinning `>=` and `==` against it. A lease
exists exactly while an endpoint receive-waiter does, so the bound is exact rather than merely
sufficient. The store is one slot per endpoint index, which makes endpoint uniqueness and the
absence of capacity exhaustion structural, turns reservation into a single compare-exchange,
removes the leaf admission spinlock entirely (every store operation is now lock-free), and
removes the release-vs-recycle race with it.

**An independent waiter census** (`src/kernel/direct_ack_census.rs`) measures the same
population from the endpoint receive-waiter table, deliberately unbounded by the store's
capacity — that is what lets it detect an under-sized store rather than agreeing with one. It
reports current and high-watermark waiter counts maintained by the waiter table's own mutators,
and a final two-pass bijection matching live leases against eligible waiters on the complete
`{endpoint_index, endpoint_generation, waiter_tid, waiter_asid}` identity. It runs on the IPC
(rank 3) and task (rank 2) split seams, never simultaneously, so it adds no broad-lock
acquisition; `tests/broad_lock_census_guard.rs` enforces that.

**The flip is healthy — and held off on a fifth blocker.** With the constant temporarily
enabled, the normal feature-off x86_64 boot is fully healthy: `YARM_BOOT_OK`, all 6 service
entries exactly once, `PM_ELF_ZC_FAIL count=0`, **53 NR6 and 41 NR7 ordinary syscalls completed
on the direct path with zero broad-lock entries**, zero capacity refusals, zero overwrite-fuse
trips, zero stale/foreign/duplicate/crossed terminals, and an exact lease/waiter bijection in
both directions (`IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL nr6_ok=1 nr7_ok=1 census_ok=1
result=ok`). Ten cap-bearing NR7 replies correctly stayed on the mutation-free legacy fallback.
The x86 direct NR6/NR7 oracle regression passes with the flip on (`live_cells=2 result=ok`).

`live=9` and `terminal_edges=0` are reported, not gated: they are nine resident services
legitimately parked in recv-v2, each holding a valid lease. `no_orphan=1` —
`reserve == consume + release + cancel + live`, 114 == 53+52+0+9 and 114 == 41+64+0+9 — is the
leak invariant that holds on a running system, and the census confirms it independently.

**No seal is issued and the constant is restored to `false`: the ServerDies regression fails.**
`SharedKernel::register_server_reply_link_split` — the direct NR6 transaction's reverse-link
installation — writes `tcb.server_reply_link` but does not stamp
`server_dies_counters::note_link_created`, while its legacy twin
`KernelState::register_server_reply_link` does. With the direct path as the default, every
request installs a link the system-wide leak accounting never counts as created while the close
edge still counts: `IPC_SERVER_DEATH_LINK_LEAK created=0 closed=13 scope=system result=fail`.
The links are installed and closed correctly — this is an instrumentation gap in the split twin,
not a link leak — but while it is open the attestation that would detect a *real* reverse-link
leak is blind on the production path. Fix: stamp the creation edge in the split twin as the
legacy one does, then re-run ServerDies.

AArch64 and RISC-V are untouched and remain proof-gated. Full evidence: `doc/IPC.md` §8.6.7.

### 6.1.9 Creation parity closed; the close edge mirrors it

**Reverse-link CREATION accounting is now identical on both installation paths.** The legacy and
split seams carried independent copies of the same decision and drifted — the split twin
installed the link without stamping `note_link_created`. Both now delegate to
`boot::install_server_reply_link`: one status gate, one set of match arms, one stamp, with the
stamp unreachable from every refusal arm. Live, `created` went from 0 to 54.

**That exposed the mirror defect on the CLOSE edge.** Of four close sites only two stamp
`note_link_closed`; `SharedKernel::unregister_server_reply_link_split` (the direct NR7 close) and
`rt_detach_server_reply_link` (reply-timeout domain) do not. With the direct path as the
production default the totals read `created=54 closed=13` — the 41 missing closes being exactly
the 41 direct NR7 completions — and the ServerDies seal fails. As with creation the links are
correct and this is an accounting gap, but the leak attestation is now wrong in the permissive
direction on the production path.

**Everything else about the flip is proven healthy** at commit `c94cd304`: `YARM_BOOT_OK`, all 6
service entries exactly once, `PM_ELF_ZC_FAIL count=0`, 53 NR6 and 41 NR7 ordinary syscalls
completed off-lock with zero broad-lock entries, zero capacity refusals, zero fuse trips, exact
lease/waiter bijection (`IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL nr6_ok=1 nr7_ok=1 census_ok=1
result=ok`), and the oracle regression passing with the flip on (`live_cells=2 result=ok`).

The constant is restored to `false`.

### 6.1.10 Close parity closed; terminal-arbitrated replies declined; **x86_64 production default ON**

**Reverse-link CLOSE accounting is identical on all four closing paths**, which delegate to
`boot::close_server_reply_link` with an `Exact`/`Any` selector. Exactly one close mutation and
one `note_link_closed` call remain in the tree, mirroring creation.

**Terminal-arbitrated replies are explicitly ineligible for direct NR7.** A reply whose record
is arbitrated by an armed terminal-ownership / reply-timeout cell must reserve its terminal
before the caller copy and commit it after; that lease lives only on the legacy path, so
servicing one off-lock made the reply reserve, roll back and lose to the timeout's deferred
path. `DirectReplyFacts::terminal_arbitrated` is read from the authoritative
`reply_terminal_ownership` cell, exact in record index AND generation, under one rank-3
acquisition — and arming provably precedes reply deliverability, so it is not a racy test.
Porting the lease into the direct transaction is recorded as future canonical **199E** work.

**FIRST x86_64 NR6/NR7 PRODUCTION-DEFAULT LIVE SEAL — exact commit `0b5ec254`.**

* **Core boot:** `YARM_BOOT_OK`, all 6 service entries exactly once, `PM_ELF_ZC_FAIL count=0`,
  **53 NR6 + 41 NR7 ordinary syscalls off-lock with zero broad-lock entries**,
  `IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL nr6_ok=1 nr7_ok=1 census_ok=1 result=ok`, waiter/lease
  bijection `result=ok` both directions.
* **Oracle regression:** `live_cells=2 result=ok`.
* **ServerDies:** vector `[1;9]`, `created=54 closed=54 live_links=0`, one PeerDeath winner, one
  caller wake, `result=ok`.
* **x86 reply-timeout matrix, both cells, zero `[fail]` lines:** reply-wins with
  `IPC_REPLY_WIN_RESERVE=1`, `IPC_REPLY_BEATS_TIMEOUT_OK=1`, `IPC_REPLY_WIN_ROLLBACK=0`,
  `IPC_REPLY_TIMEOUT_DEFERRED=0` and `arbitrated=1`; timeout-wins unchanged with
  `late_reply=rejected`.

Zero `result=fail`, leak, duplicate, stale or fatal markers in any run. The AArch64 and RISC-V
matrix cells could not be executed — `qemu-system-aarch64`/`qemu-system-riscv64` are not
installed in this environment — and neither architecture was changed. Canonical 199D remains
open. Full evidence: `doc/IPC.md` §8.6.9.

### 6.1.11 AArch64 NR6/NR7 readiness — NOT READY, three blockers

**The canonical contract stack is already AArch64-ready.** Eligibility, disposition, the
acknowledgement store, the waiter census, the counters, the projection and `ipccall_direct.rs`
contain **zero** `target_arch` references; the transaction body has two, both selector-gated
x86 SMP-oracle IPI sends. Neither the transaction nor the split helper takes a broad lock. No
AArch64 semantic copy is needed.

**Three blockers, all in the AArch64 arch bracketing:**

1. **The syscall-ABI import is proof-gated.** `pre_split_import_syscall_abi` admits NR6/NR7
   only under `ipccall_direct_proof_enabled()`, so with the proof gate off `nr` stays 0 and the
   split dispatcher declines — flipping the production predicate alone would be a silent no-op
   on AArch64. *Fix:* ask the canonical `ipccall_direct_admission_enabled()`.
2. **The split return path reacquires the broad lock — decisive.**
   `finalize_split_handled_syscall` calls `shared.with_cpu(...)` to save the user context,
   restore arch thread state and export x0..x5. Every HANDLED AArch64 split syscall, NR6/NR7
   included, takes the broad lock on the way out. x86_64's finalize is an empty no-op because
   its trap stub returns from the ret lanes. *Fix:* move those three steps onto task-domain
   (rank 2) seams, or prove they need no kernel state. Real work, not a config flip.
3. **Off-lock authoritative dispatch is x86_64-only.** `d6_genuine_enabled()` is
   `cfg!(target_arch = "x86_64")`, so an AArch64 wake's downstream dispatch and saved-frame
   resume run under the broad lock. The transaction still completes (it only enqueues), but the
   end-to-end wake is not off-lock.

Nothing was staged live; the production default is unchanged (x86_64 only).
`stage199d_aarch64_readiness_audit` pins all three blockers and the two ready properties, so the
map is executable. `qemu-system-aarch64` is also absent here, so no AArch64 live suite could
run regardless. Full evidence: `doc/IPC.md` §8.6.10.

### 6.1.12 AArch64 blockers 1 and 2 CLOSED; blocker 3 still open

Structural preparation only — **the AArch64 production default remains OFF**, no live AArch64
seal was issued, no RISC-V work, no dispatch retirement.

1. **CLOSED — the syscall-ABI import uses the canonical predicate.** Both
   `pre_split_import_syscall_abi` and its return-path twin `finalize_split_handled_syscall`
   admit NR6/NR7 through `ipccall_direct_admission_enabled()`, the same predicate the split
   dispatcher uses; **no `ipccall_direct_proof_enabled()` call survives in
   `src/arch/trap_entry.rs`**, so AArch64 has no architecture-specific admission rule. The
   predicate is still `production || proof` with production `cfg!(target_arch = "x86_64")`, so
   AArch64 still resolves to the armed proof gate and a normal boot is byte-identical.
2. **CLOSED — the handled split return takes no broad lock.** The `shared.with_cpu(...)`
   wrapper is gone. `split_finalize_handled_syscall` is driven by an exact entering identity
   `SplitReturnIdentity { tid, asid }` captured *before* `try_split_dispatch_into_frame` and
   threaded to both finalize call sites, so nothing after the direct transaction re-discovers an
   unqualified "current task". Work is split into frame-only steps outside every lock (resume PC
   from `last_vector_raw_elr()` with no extra `+4`, `export_syscall_result_to_user_gprs`, the
   `args[0..2]` resync, diagnostics) and **two bounded rank-2 task-domain transactions**:
   `split_return_take_tls_split(id)` and `split_return_commit_context_split(id, ctx)`, both
   exact-incarnation validated and both reaching storage through
   `KernelState::task_return_split_mut_ptrs_from_raw` — one rank-2 lock over two same-domain
   storages. **The pre-export save → restore → read-back round trip was proved redundant and
   removed**, not relocated: `apply_user_context(capture_user_context())` is an exact nine-field
   identity, the TCB setter/getter are verbatim, the read-back was the save's only consumer, and
   the post-export save overwrites it before anything observes it. The TLS take and the
   stale-incarnation bail are kept. Byte-for-byte preserved: success and error lanes, ELR/SPSR/SP
   and all user GPRs, x18 TLS, stale-identity behaviour, and every existing AArch64 split class.
   No fallback to the broad path after a handled direct transaction.
   *Census effect:* `src/arch/trap_entry.rs` 12 → 11; tree total 51 → **50**;
   `AUDITED_WITH_CPU_TOTAL` 41 → **40**; `CLASS_RUNTIME_REQUIRED` 46 → **45**. No new
   broad-lock acquisition site was introduced.
3. **STILL OPEN — off-lock authoritative dispatch is x86_64-only.** `d6_genuine_enabled()` is
   unchanged. The sole remaining gating item for an AArch64 production flip.

`stage199d_aarch64_readiness_audit` now pins 1 and 2 closed and 3 open;
`stage199d_split_return_without_broad_lock` adds 11 differential and structural tests against
the legacy AArch64 non-task-switched return. Full evidence: `doc/IPC.md` §8.6.11.

### 6.1.13 AArch64 blocker 3 CLOSED structurally; live acceptance pending

The authoritative queue-advancing dispatch — the step that picks the next runnable task and
actually resumes it — was reachable only through `d6_genuine_enabled()`, a compile-time x86_64
constant, so an AArch64 wake finished under the broad lock even when the direct transaction had
not taken it. **The AArch64 production default remains OFF; no flip, no live seal, no RISC-V
work, no dispatch retirement.**

**Classification.** NR6 publishes post-lock dispatch work exactly at the reply-blocked commit —
after Phase A removed the caller from `current`, Phase B committed
`Blocked(EndpointReceive(reply_cap))` and Phase C published the waiter. NR7 publishes **nothing**:
the replying server stays `current`, the caller is woken/enqueued once inside the transaction,
and the replier returns through §6.1.12's narrow handled-return finalizer. Enforced twice — a
reply never reaches the publishing commit, and `try_publish` independently refuses the
`IpcReply` class.

**The work item** is typed and generation-bearing:
`DirectDispatchWork { outgoing_tid, outgoing_asid, blocked_generation, cpu, class }`. `{tid,
asid}` identifies the incarnation, `blocked_generation` the block, `cpu` confines it to its
publisher, `class` makes the direction a type. Publication is a per-CPU compare-exchange
(single-shot; a second declines rather than overwrites) and the drain **takes** it destructively,
so one item drives at most one dispatch.

**The drain**, with the broad guard already dropped: (1) revalidate the exact outgoing
incarnation and committed blocked state (rank 2); (2) **one** authoritative dequeue through the
rank-1 scheduler seam; (3) mark Running (rank 2) and confirm the authoritative `current` slot
agrees with the selection; (4) activate ASID/TTBR0 through the same arch primitive and ordering
the in-lock path uses; (5) restore the complete EL0 frame, x18 TLS and any parked blocked-syscall
completion; (6) return through the existing eret model, or the existing `idle_no_eret_loop()`
primitive when nothing is runnable.

Steps 2–3 and the idle outcome **reuse the existing machinery** — the same rank-1 dequeue and
rank-2 mark-Running seam FutexWait/Yield use, and the same idle loop — so there is one scheduler
policy in the tree, not two. What differs is that this drain takes **no broad lock**: what those
drains obtain from a brief `with_cpu` re-acquire, this obtains from bounded rank-2 seams, each
acquired and released before the next (no nested rank acquisition). **AArch64 FutexWait/Yield
behaviour is unchanged.**

To make step 4 possible without a `KernelState` mutation, the HAL's active-ASID record moved out
of `SelectedIsaHal` into a lock-free cell that `SelectedIsaHal::active_asid()` now reads — one
authority, not two, so on- and off-lock activations are observed identically.

**Races are exhaustive and fail closed.** `DrainOutcome` has no wildcard arm: `NoWork`,
`Dispatched`, `Idle`, `StateChangedBeforeDrain`, `OutgoingAlreadyRunnable`, `StaleIdentity`,
`DispatchCurrentDisagreement`. Exactly one advances the queue; every other resumes nothing and
mutates nothing. **No broad-lock fallback exists after a direct transaction has committed.**

**Admission.** `d6_genuine_enabled()` is unchanged and still x86_64-only (it gates the D6
queue-neutral slice and three `exec_state` decisions). AArch64 is admitted by the canonical
replacement `offlock_authoritative_dispatch_enabled()`, which resolves to
`ipccall_direct_admission_enabled()` there — and because production is x86_64-only, that is the
armed proof/oracle gate. An ordinary AArch64 boot publishes nothing and drains nothing.

**Census: unchanged at 50**, with a new guard
(`stage199d_blocker3_added_no_broad_lock_acquisition_site`) asserting it stays at 50 or
decreases and that the drain acquires no broad lock.

`stage199d_aarch64_offlock_dispatch` (17 tests) and `kernel::direct_dispatch` (7 tests) carry the
proof obligations. Live acceptance is pending: `qemu-system-aarch64` is absent here. Full
evidence: `doc/IPC.md` §8.6.12.


### 6.1.14 Correctness repair of the post-lock dispatch

The §6.1.13 landing had four defects. All are repaired; the AArch64 production default is still
OFF and no live seal was issued.

1. **Publication protocol.** The `PENDING` boolean conflated *being written*, *readable* and
   *being read*, so it was correct only under an unstated non-reentrancy assumption. Replaced by
   an explicit per-CPU state machine `EMPTY → WRITING → READY → READING → EMPTY`: a publisher
   claims only `EMPTY`, a taker only `READY`, and the slot recycles only after the payload has
   been copied out. A second publisher can never overwrite `WRITING`/`READY`/`READING`, and a
   publisher can never overwrite a payload a reader still holds.

2. **The `current`-clear is a DEBT (the serious defect).** The drain treated its pre-mutation
   revalidation as a verdict: a caller a reply or timeout had made `Runnable` produced
   `OutgoingAlreadyRunnable`, the drain returned "declined", and the CPU `eret`-ed through a
   parked task's frame with `current` still `None` and the woken task still queued. The
   revalidation is now an **observation** used for diagnostics only, and settlement is
   unconditional: every taken debt ends in `Dispatched` or `Idle`. A wake before the drain does
   not cancel the debt — the woken caller is a normal dequeue candidate. After the dequeue has
   mutated scheduler state, a later failure rolls back **exactly** (status, `current`, queue —
   via the existing `preempt_reenqueue_only_on` inverse) and takes an **explicit fatal path**
   that never returns to userspace. The only remaining no-debt exit is a superseded lease.

3. **The generation claim.** `tcb.blocked_recv_generation` is never incremented anywhere in the
   tree — always 0, so it could not distinguish any two cycles. The claim is withdrawn and
   replaced by a per-CPU **dispatch lease**: a monotonic epoch opened at exactly one site (the
   `current`-clear commit) and carried in the item, so `lease_is_current` decides staleness for
   real. Changing the reply-timeout arbitration that also reads that field stays out of scope.

4. **`ACTIVE_ASID` was one global cell.** `TTBR0_EL1`/`CR3` are per-core registers, so a single
   cell let one core's activation overwrite another's. The record is now a per-CPU table keyed
   by `CpuId`; `Hal::switch_address_space` takes the `CpuId` explicitly; `active_asid_on(cpu)`
   replaces `active_asid()` and all five consumers pass `self.current_cpu()`.

Census unchanged at **50 / 40 / 45** — the repair added no broad-lock acquisition. Because the
HAL authority changed globally, the x86_64 live core-boot and ServerDies regressions were re-run
alongside the hosted battery. Full evidence: `doc/IPC.md` §8.6.13.

### 6.1.15 Canonical Stage 199D closure audit — `CANONICAL_199D_CLOSABLE=no`

An audit increment: **no runtime semantics, production predicate or target-spec changed**. It
reconciles the live-evidence ledger and classifies every coordinate of canonical 199D against the
tree.

**Ledger reconciliation.** The accepted pre-production subtotal was **39** (30 Stage 198F + 6
reply-timeout matrix + 2 `ExitCurrentTask` + 1 x86_64 ServerDies). The x86_64 NR6/NR7
production-default seal at `0b5ec254` is **one** production-path increment — the first live
evidence of NR6/NR7 running off-lock with `ipccall_direct_production_enabled()` true rather than
under a proof knob — so the production-path total is **40**. The six x86 SMP direct-IPC cells
frozen by `STAGE_199_X86_DIRECT_IPC_FINAL_SEAL` are knob-gated **mechanism** evidence; their
re-earning at `7d5a22c9` (§0.1 of `doc/STATUS.md`) preserves historical evidence and **adds no
new cell**, so the combined total is **46**. The superseded pair "39 / 45" and the never-coherent
"43" are retired. The arithmetic is recomputed from its constituent seals by
`stage199d_live_evidence_ledger` (6 tests), and `PROJECT_HISTORY.md` carries the previously
missing `0b5ec254` row.

| Production / proof-gated / total | Figure | Arithmetic |
|---|---|---|
| Production-path | **40** | 30 + 6 + 2 + 1 + 1 |
| Proof-gated (knob-gated mechanism) | **6** | `STAGE_199_X86_DIRECT_IPC_FINAL_SEAL`, counted once |
| Total | **46** | 40 + 6 |

#### Taxonomy

Four in-scope classifications, plus one exclusion:

| Classification | Meaning |
|---|---|
| `COMPLETE` | Landed, exercised hosted, and proven by live evidence on every architecture the coordinate claims. |
| `STRUCTURALLY_COMPLETE` | Landed and exercised hosted; live evidence is not obtainable here. Carries a blocker kind. |
| `PARTIAL` | Landed and sealed for some architectures / sub-paths only. |
| `OPEN` | Not retired. |
| `DEFERRED_TO_CANONICAL_199E` | **Not a 199D coordinate at all.** Excluded from the tally and from `CANONICAL_199D_CLOSABLE` — it can neither close 199D nor block it. |

Blocker kinds are distinguished because a missing emulator, a missing production flip and missing
code are not the same debt:

* `LIVE_EVIDENCE_PENDING` — code landed and enabled; only the live run is missing.
* `LIVE_EVIDENCE_PENDING_AND_CONDITIONAL_PRODUCTION_ENABLEMENT` — live evidence is unobtainable
  here **and** the architecture's production predicate must be enabled first, in a stated order.
  Still not a code blocker.
* `CODE_THEN_ENABLEMENT_THEN_EVIDENCE` — the code does not exist yet, and reaching live evidence
  needs an ordered chain beyond writing it.
* `OUT_OF_SCOPE_199E` — tracked against canonical 199E.

#### Evidence is bound to the coordinate it proves

The previous revision of this audit checked only that a marker literal existed **somewhere** in
the tree. That is not evidence: it let `IPC_DIRECT_TRANSFER_CAP` — a transfer-cap counter dump,
emitted by `emit_direction` — stand as the proof for the reply-vs-timeout terminal race, a
proposition it says nothing about. Every evidence entry now names the **file and the emitting
function** whose body must contain the literal, plus the exact observation (a field the emitter
actually prints, or a live count this audit actually records). A marker emitted by an unrelated
reporter can no longer be borrowed. `stage199d_closure_matrix` enforces this in
`every_evidence_marker_is_emitted_by_the_function_that_claims_it` and
`every_evidence_observation_is_supported_by_emitter_and_audit`.

#### The closure matrix

23 in-scope coordinates plus 1 excluded deferral. `stage199d_closure_matrix` (12 tests) verifies
that every named seam and test module exists, that every evidence marker is emitted by the
function that claims it with the observation it claims, that no live-pending or open cell claims
evidence, that blocker kinds agree with status, and that the verdict is **computed** from the
in-scope matrix rather than asserted beside it.

| # | Coordinate | Status | Seam | Test | Live evidence (emitter → observation) |
|---|---|---|---|---|---|
| 1 | NR6 reply-record creation | COMPLETE | `reserve_direct_reply_record_split` | `stage199d_ack_lease_lifecycle` | `IPC_DIRECT_ACK_COUNTERS` (`emit_direction`) → `reserve=` |
| 2 | NR6 provisional reply-cap mint | COMPLETE | `sr_mint_split` | `stage199d_ack_lease_lifecycle` | `IPCCALL_DIRECT_REQUEST_OK` (`emit_ipccall_direct_request_live_markers`) |
| 3 | NR6 reverse-link installation accounting | COMPLETE | `install_server_reply_link` | `stage199d_link_creation_parity` | `IPC_SERVER_DEATH_LINK_BALANCE_QUIESCENT` (`maybe_emit_server_dies_link_balance`) → `created=` |
| 4 | NR6 server wake (enqueue LAST, non-fallible) | COMPLETE | `sr_enqueue_committed_receiver_split` | `stage199d_remote_wake_authority` | `IPCCALL_DIRECT_REQUEST_OK` (`emit_ipccall_direct_request_live_markers`) |
| 5 | NR6 delivery projection (inline-opcode framing parity) | COMPLETE | `project_recv_delivery` | `stage199d_delivery_projection_differential` | `X86_AP_RECV_V2_USER_VALIDATED` (`build_ap_workload`) |
| 6 | NR7 one-shot record consumption (duplicate barrier) | COMPLETE | `consume_reply_record_split` | `stage199d_link_close_parity` | `IPCREPLY_DIRECT_SMP_DUPLICATE_REFUSED` (`try_split_ipcreply_direct_into_frame`) |
| 7 | NR7 reverse-link close accounting | COMPLETE | `close_server_reply_link` | `stage199d_link_close_parity` | `IPC_SERVER_DEATH_LINK_BALANCE_QUIESCENT` (`maybe_emit_server_dies_link_balance`) → `closed=` |
| 8 | NR7 caller wake (enqueue LAST, non-fallible) | COMPLETE | `sr_claim_endpoint_waiter_split` | `stage199d_remote_wake_authority` | `IPCREPLY_DIRECT_OK` (`emit_ipcreply_direct_live_markers`) |
| 9 | Local enqueue authority — no IPI | COMPLETE | `current_cpu_split_read` | `stage199d_remote_wake_authority` | `IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL` (`maybe_emit_quiescent_attestation`) → `result=` |
| 10 | Remote enqueue authority — one IPI at the home CPU | COMPLETE | `send_reschedule_ipi_to` | `stage199d_remote_wake_authority` | `X86_AP_RESCHEDULE_IPI_SENT` (`send_reschedule_ipi_to`) |
| 11 | Reverse (NR7) remote enqueue authority | COMPLETE | `c2c_send_reschedule_ipi_to` | `stage199d_remote_wake_authority` | `X86_BSP_RESCHEDULE_IPI_SENT` (`c2c_send_reschedule_ipi_to`) |
| 12 | Transfer-cap decline before mutation → legacy | COMPLETE | `transfer_cap_arg_present` | `stage199d_transfer_cap_safety` | `IPC_DIRECT_TRANSFER_CAP` (`emit_direction`) → `declined_transfer_cap=` |
| 13 | **Terminal-arbitrated NR7 declines before mutation; legacy wins the causal reply-vs-timeout race** | **COMPLETE** | `reply_record_terminal_arbitrated_split_read` | `stage199d_terminal_arbitration_safety` | **the causal set — see below** |
| 14 | *Terminal-lease port into the direct transaction (direct-path arbitration)* | **`DEFERRED_TO_CANONICAL_199E`** *(excluded from the tally)* | `reserve_reply_win_before_copy` | `stage199d_terminal_arbitration_safety` | — |
| 15 | Caller exit / replacement terminal race | COMPLETE | `direct_caller_exact_still_blocked` | `stage199d_ack_lease_lifecycle` | `IPC_DIRECT_ACK_FUSES` (`emit_direction`) → `stale=` |
| 16 | **Server death terminal race (reply-link cleanup) — x86_64 only** | **PARTIAL** · `LIVE_EVIDENCE_PENDING` | `close_server_reply_link` | `stage199d_link_close_parity` | `STAGE_200D2B1C_X86_64_SERVER_DIES_SEAL` → `live_cells=1` |
| 17 | Stale generation / foreign / duplicate release | COMPLETE | `release_endpoint_index` | `stage199d_ack_lease_lifecycle` | `IPC_DIRECT_ACK_FUSES` (`emit_direction`) → `dup_release=` |
| 18 | Recycled-slot behaviour (positional, endpoint-keyed) | COMPLETE | `direct_ack_store` | `stage199d_ack_lease_lifecycle` | `IPC_DIRECT_ACK_COUNTERS` (`emit_direction`) → `spent_released=` |
| 19 | Waiter census / lease bijection | COMPLETE | `direct_ack_census` | `stage199d_waiter_census` | `IPC_DIRECT_WAITER_BIJECTION` (`emit_census`) → `waiters_without_lease=` |
| 20 | x86_64 production default ON + live sealed | COMPLETE | `ipccall_direct_production_enabled` | `stage199d_production_default_guards` | `IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL` (`maybe_emit_quiescent_attestation`) → `nr6_ok=` |
| 21 | **AArch64 off-lock NR6/NR7 + authoritative dispatch** | **`STRUCTURALLY_COMPLETE`** · `LIVE_EVIDENCE_PENDING_AND_CONDITIONAL_PRODUCTION_ENABLEMENT` | `offlock_authoritative_dispatch_enabled` | `stage199d_aarch64_offlock_dispatch` | — |
| 22 | **AArch64 broad-lock-free handled-syscall return** | **`STRUCTURALLY_COMPLETE`** · `LIVE_EVIDENCE_PENDING_AND_CONDITIONAL_PRODUCTION_ENABLEMENT` | `split_finalize_handled_syscall` | `stage199d_split_return_without_broad_lock` | — |
| 23 | **RISC-V off-lock NR6/NR7** | **OPEN** · `CODE_THEN_ENABLEMENT_THEN_EVIDENCE` | `ipccall_direct_proof_enabled` | `stage199a2c3_matrix_guards` | — |
| 24 | SMP=2 cross-CPU request/reply preservation | COMPLETE | `drain_direct_reply_post_work` | `stage199d_smp_oracle_request_framing` | `STAGE_199_X86_DIRECT_IPC_FINAL_SEAL` → `cross_cpu_request_smp2=1` |

**In-scope tally: 19 COMPLETE, 2 STRUCTURALLY_COMPLETE (live + enablement pending), 1 PARTIAL,
1 OPEN.** Plus 1 `DEFERRED_TO_CANONICAL_199E`, excluded from the tally.

#### Coordinate 13 — the 199D terminal-arbitration safety proposition

What 199D owns here is a **safety** proposition, and it is COMPLETE: a terminal-arbitrated NR7
declines **before any mutation**, so the legacy terminal lease wins the causal reply-vs-timeout
race intact. Its evidence is therefore the causal reply-win set, each entry emitted by the
function that performs the step it attests:

| Evidence | Emitter | Required observation |
|---|---|---|
| `IPC_DIRECT_PRODUCTION_QUIESCENT` | `emit_quiescent` (`src/kernel/direct_ipc_counters.rs`) | `arbitrated=1` |
| `IPC_REPLY_WIN_RESERVE` | `reserve_reply_win_before_copy` (`src/kernel/boot/ipc_state.rs`) | count = 1 |
| `IPC_REPLY_BEATS_TIMEOUT_OK` | `commit_reply_win_after_delivery` (`src/kernel/boot/ipc_state.rs`) | count = 1 |
| `IPC_REPLY_WIN_ROLLBACK` | `rollback_reply_win` (`src/kernel/boot/ipc_state.rs`) | count = 0 |
| `IPC_REPLY_TIMEOUT_DEFERRED` | `drain_reply_timeout_post_work` (`src/runtime.rs`) | count = 0 |

Read together: the reply reserved the terminal once, beat the timeout once, never rolled back,
and the timeout never deferred a claim — while the direct path recorded the arbitrated decline.
That is the causal chain. `IPC_DIRECT_TRANSFER_CAP` is **not** part of it and must never be
assigned here again; `the_terminal_arbitration_coordinate_carries_the_causal_evidence_set` pins
both the required set and that exclusion.

#### Coordinate 14 — deferred, not blocking

Porting the terminal lease **into** the direct transaction, so the direct path can arbitrate
rather than decline, is a canonical **199E** deliverable. 199D's contract is the decline, and the
decline is proven at coordinate 13. Coordinate 14 is recorded so the deferral is visible and
typed — **not** so it can be counted. It is `DEFERRED_TO_CANONICAL_199E`, excluded from the tally
and from `CANONICAL_199D_CLOSABLE`: it can neither close 199D nor block it.

#### Verdict

```
CANONICAL_199D_CLOSABLE=no
```

Three in-scope blockers remain. None is a defect in the landed x86_64 production path.

| Order | Blocker | Kind | Why |
|---|---|---|---|
| 1 | AArch64 off-lock NR6/NR7 + authoritative dispatch (#21) | `LIVE_EVIDENCE_PENDING_AND_CONDITIONAL_PRODUCTION_ENABLEMENT` | Landed and exercised hosted (`stage199d_aarch64_offlock_dispatch`, 17 tests). Needs the sequence below; **not** flipped in this audit-only increment. |
| 2 | AArch64 broad-lock-free handled-syscall return (#22) | `LIVE_EVIDENCE_PENDING_AND_CONDITIONAL_PRODUCTION_ENABLEMENT` | Same sequence, behind #1 — the return path is only observable live once a direct AArch64 transaction runs. |
| 3 | ServerDies live — AArch64 and RISC-V (#16, 1 of 3 earned) | `LIVE_EVIDENCE_PENDING` | x86_64 is sealed (`f5669cb5`). The AArch64 cell falls out of the AArch64 sequence; the RISC-V cell is the **last** link of the separate RISC-V chain. |
| 4 | RISC-V off-lock NR6/NR7 (#23) | `CODE_THEN_ENABLEMENT_THEN_EVIDENCE` | The code does not exist — proof-gated only, with no post-lock dispatch. Four independent links, below; **link 1 (target-spec) is closed, links 2–4 are not**, so the coordinate stays OPEN. |

**AArch64 required sequence.** AArch64 is not "just a missing emulator": live evidence
additionally requires enabling the production predicate, and that enablement is only justified
once the proof/oracle run has passed.

1. proof/oracle QEMU run under `qemu-system-aarch64`, AArch64 production predicate still **OFF**;
2. enable the AArch64 production predicate;
3. on **one exact commit**: normal feature-off boot + direct oracle + ServerDies + timeout
   regressions.

**RISC-V dependency chain — four independent links, not one missing emulator.** Naming RISC-V
alongside AArch64 as a single environment gap was the taxonomy error this repair corrects.

1. **kernel target-spec / toolchain repair** — link 1 is **CLOSED**; see §6.1.16.
2. **RISC-V off-lock NR6/NR7 code** — proof-gated only today, with no post-lock dispatch.
3. **RISC-V production enablement.**
4. **live RISC-V NR6/NR7 and ServerDies evidence.**

Only link 4 is an evidence gap; links 1–3 are code, and each strictly precedes the next.
Coordinate 23 remains **OPEN** on links 2–4.

### 6.1.16 RISC-V dependency-chain link 1 — CLOSED (target-spec only)

A target-spec-only repair. **No runtime semantics, production predicate, ABI, ISA, memory layout
or linker semantics changed**, and no QEMU seal is required or claimed. Coordinate 23 stays OPEN,
the closure tally is unchanged, and the live-evidence ledger is unchanged at 39 / 7 / 46.

**The failure, reproduced at the clean parent `2db42681`:**

```
error: failed to parse target machine config to target machine:
       could not create LLVM TargetMachine for triple: riscv64gc-unknown-none-elf
```

**The rejected field is `llvm-target`.** `riscv64gc` is a **Rust target-name** component, not an
LLVM architecture — LLVM has no `riscv64gc` arch, so `Triple` parsed it as unknown and
`createTargetMachine` failed before any codegen. The filename and Rust target name never had to
equal the LLVM triple, and in this tree they never did elsewhere: every other spec already names
a real LLVM arch (`x86_64-unknown-none`, `aarch64-unknown-none`), and the sibling
`riscv64-yarm-user-none.json` has always declared `riscv64-unknown-none-elf` and built fine.

The accepted triple was derived from the installed toolchain, not substituted blindly. The
toolchain's own built-in `riscv64gc-unknown-none-elf` **Rust target** declares
`llvm-target: "riscv64"` — proof that the `gc` belongs to the Rust name and the ISA belongs in
`features`. Probing rustc 1.99.0-nightly / LLVM 22.1.8 directly:

| Candidate triple | Result |
|---|---|
| `riscv64gc-unknown-none-elf` | **REJECTED** — `could not create LLVM TargetMachine` |
| `riscv64-unknown-none-elf` | accepted |
| `riscv64` | accepted |
| `riscv64-unknown-elf` | accepted |

**The repair is one token** — `riscv64gc-unknown-none-elf` → `riscv64-unknown-none-elf`, matching
the sibling user target. Every other field is byte-identical: `arch` riscv64, features
`+m,+a,+f,+d,+c`, `llvm-abiname` lp64d, little endian, 64-bit pointers, static relocation, medium
code model, max atomic width 64, panic abort, and the same `-Ttargets/riscv64-yarm-none.ld`.

**Proofs.**

1. **rustc creates the target and prints its cfg** — the command that previously failed now
   emits a full cfg set.
2. **`target_arch="riscv64"`; `target_feature` covers `m`, `a`, `f`, `d`, `c`** (plus LLVM 22's
   implied decompositions `zaamo`, `zalrsc`, `zca`, `zicsr`). The ISA/ABI cfg is **identical** to
   the already-working RISC-V user target, so the expansion is the toolchain's, not the repair's.
3. **Freestanding kernel builds feature-off** against the custom spec.
4. **Kernel builds with `riscv-ipccall-direct-oracle`** and with `riscv-shared-region-direct-oracle`.
5. **RISC-V user target still builds.**
6. **Control-plane and fs server packages build** for the RISC-V user target
   (`yarm-control-plane-servers`, `yarm-fs-servers`); `init_server`, `process_manager` and
   `vfs_server` all link as `EXEC`, machine RISC-V, flags `0x5` — the same ABI as the kernel.
7. **The linked kernel ELF is static and correct**: `EXEC` (not `DYN`), entry `0x80200000` =
   `_start` = `__kernel_start` from the linker script, two `PT_LOAD` segments R‑E and RW,
   `.text.boot` first, **no `INTERP`, no dynamic section, 0 undefined symbols, 0 relocations**.
8. **ELF flags `0x5` = `EF_RISCV_RVC | EF_RISCV_FLOAT_ABI_DOUBLE`** — RV64GC + lp64d, intact.
9. **x86_64 and AArch64 freestanding kernel and user checks are unchanged** (all pass).

**Differential against the existing build path.** `scripts/build-qemu-riscv64-artifacts.sh` and
`.cargo/config.toml` drive the RISC-V kernel through the **built-in** `riscv64gc-unknown-none-elf`
Rust target with the YARM linker script applied via `rustflags` — which is why the broken custom
spec never blocked the artifact build. Linking the same binary both ways gives identical
`type=EXEC`, `machine=RISC-V`, `entry=0x80200000` and `flags=0x5, RVC, double-float ABI`, with
`PT_LOAD` addresses, permissions and alignment identical; only segment byte sizes differ slightly
(the built-in target lists `+zicsr,+zifencei` explicitly). **The layout contract is unchanged.**
Nothing in the build path was repointed — that is not a target-spec repair.

**Guards.** `stage199d_riscv_target_spec_guards` (8 tests) pins the LLVM triple, the ISA feature
set and the ABI as three **independent** propositions, so the triple can never be "fixed" by
weakening what it used to imply. The triple's architecture component must be exactly `riscv64`;
`riscv64gc` must never reappear in any RISC-V spec; each of `+m`, `+a`, `+f`, `+d`, `+c` is
asserted individually **by name**; `lp64d` is pinned; the kernel and user specs must agree on ISA
and ABI; and the preserved machine-shape fields plus the `ENTRY(_start)` /
`KERNEL_LOAD_BASE = 0x80200000` contract are pinned. Each guard is mutation-tested: restoring the
`riscv64gc` triple, dropping `+c`, and switching `lp64d` to `lp64` each fail by name.

---


---
### 6.1.17 RISC-V dependency-chain link 2 — AUDIT ONLY: `RISCV_199D_READINESS=case_c`

An audit. **No runtime code, production predicate or target spec changed.** One question:

> Can an eligible RISC-V NR6/NR7 transaction complete end-to-end without entering or re-entering
> the broad `KernelState` lock?

**No.** A return-path code blocker remains even at SMP=1.

```
RISCV_199D_READINESS=case_c
```

Coordinate 23 stays **OPEN**. It is *not* reclassified to
`STRUCTURALLY_COMPLETE / CONDITIONAL_PRODUCTION_ENABLEMENT_AND_LIVE_EVIDENCE`, because that
classification would assert the mechanism is already structurally production-ready, and it is not.

#### The traced path

| Stage | Finding |
|---|---|
| ecall ABI import (`a7`, `a0..a5`) | **Complete.** `yarm_riscv64_trap_bridge` sets `a7` → `syscall_num` and `a0..a5` → `arg(0..5)`; all 31 GPRs are mirrored into the portable frame. `TRAPFRAME_ARG_REGS = 6`. |
| Pre-global-lock decoding and admission | **Present but proof-gated.** `handle_riscv_trap_entry_shared` Phase 1 admits NR6/NR7 — but on `ipccall_direct_proof_enabled()`, **not** the canonical `ipccall_direct_admission_enabled()`. **Blocker 1.** |
| Request/reply eligibility, pre-mutation declines | **Inherited unchanged.** `direct_eligibility` / `direct_disposition` contain **zero** `target_arch` references. A decline mutates nothing and falls to legacy. |
| Acknowledgement claim and direct transaction | **Inherited unchanged and broad-lock-free.** The whole of `ipccall_direct_txn.rs` takes no broad lock; its only two `target_arch` references are the x86 wake sends. |
| Payload/meta projection, transfer-cap sentinel | **Available.** `SYSCALL_ARG_TRANSFER_CAP = TRAPFRAME_ARG_REGS - 1` = `a5` on RISC-V, which the import provides; `SYSCALL_NO_TRANSFER_CAP` is the shared sentinel. |
| Record / reverse-link lifecycle, census | **Inherited unchanged**, architecture-neutral. |
| Caller/server enqueue target | **Authoritative.** `sr_enqueue_committed_receiver_split` returns the CPU it committed to; the drains compare it to `current_cpu_split_read()`. |
| Local vs remote wake authority | **Local: correct on RISC-V.** No IPI for a local target, on any architecture. **Remote: absent.** Both wake sends are `#[cfg(target_arch = "x86_64")]`, and RISC-V exposes no IPI seam — the SBI surface carries HSM (hart start/status) and no IPI extension. **Blocker 3**, latent only because RISC-V is BSP-only. |
| Result-lane encoding | **Parity.** Same-task return writes `a0=ret0`, `a1=ret1`, `a2=ret2`, `a3=error` — the YARM ABI, matching what `apply_direct_disposition` produces. |
| `sepc` advancement | **Exactly once.** One site: `let advance = if scause == EXC_USER_ECALL { 4 } else { 0 };`, pre-applied at import; `handle_trap_entry` deliberately adds no second `+4`. |
| `sstatus`, SATP/ASID, GPRs, `tp`/TLS | **Preserved** — but the SATP activation is one of the broad-lock acquisitions below. `tp` (x4) is mirrored back from the saved frame; the write-back skip list is ABI lanes only and never contains `tp`. |
| Trap return to the issuing task | **Correct**, and the issuer *is* still `current` (see below) — but the resume identity is re-derived through the broad lock. |
| Broad-lock fallback / post-work reacquisition | **Three unconditional acquisitions bracket every trap.** **Blocker 2 — decisive.** |

#### The decisive finding

The RISC-V trap **wrapper** is clean: `handle_riscv_trap_entry_shared` Phase 1 returns
`ReturnToCurrent` *before* the broad-lock phase, without ever setting
`GLOBAL_LOCK_DROP_TRAP_PATH_ACTIVE`, so no drain is owed and nothing is left true across the
`sret`. The blocker is in the **bridge that wraps it**. `yarm_riscv64_trap_bridge` calls:

* `let entering_tid = shared.current_tid_authoritative(cpu)` — **before** the split dispatcher;
* `.current_tid_authoritative(cpu)` for `resume_tid` — **after** the handler returns;
* `.with_cpu(cpu, |k| k.task_asid(resume_tid))` — the SATP asid lookup, also after.

`current_tid_authoritative` **was** `self.with_cpu(cpu, |kernel| kernel.current_tid())` — a
broad-lock acquisition — when this blocker was written. **U3 (203C) retired that acquisition:** it
is now one rank-1 scheduler transaction that validates the EXPLICIT CPU and reads it without binding `current_cpu` (see the CPU-authority note in §1.3)
before reading, so the two identity reads above no longer enter the broad lock. The remaining
broad entry on this path is the `with_cpu(cpu, |k| k.task_asid(resume_tid))` SATP asid lookup, so
**a handled RISC-V NR6/NR7 now enters the broad lock once, not three times.** The residual blocker
is that one lookup, still outside the wrapper and still unavoided by the Phase-1 early return. This is the RISC-V analogue of AArch64 readiness blocker
(ii) — same class of defect, different site.

#### What is NOT a blocker: post-lock dispatch

Neither NR6 nor NR7 clears `current`, so **no post-lock authoritative dispatch is owed on
RISC-V.** Waking a task is not switching to it, and the audit checked this rather than inferring
it:

* **NR6 is request-send-only** — "success returns now (the caller blocks via a later recv)". It
  copies off-lock, claims the ack, runs the transaction, encodes the success lanes and returns to
  its own caller.
* **NR7's replier stays `current`** — it "delivers the reply and wakes the caller"; the replier
  itself returns `Ok`.
* Neither split handler contains a `set_current` or a `dispatch_next_task`.
* The `current`-clear that genuinely owes a post-lock dispatch is in
  `block_current_on_receive_with_deadline` — the **recv** path, a different syscall — and its
  publication is `#[cfg(target_arch = "aarch64")]`, so RISC-V publishes nothing.
* `direct_dispatch::try_publish` refuses `DirectDispatchClass::IpcReply` unconditionally, so the
  reply direction cannot acquire a debt even by mistake.

Consequently `offlock_authoritative_dispatch_enabled()` resolving to `false` on RISC-V is **not**
a blocker for NR6/NR7.

#### Blocker map

| # | Blocker | Severity | Site |
|---|---|---|---|
| 1 | NR6/NR7 admission asks `ipccall_direct_proof_enabled()`, not the canonical `ipccall_direct_admission_enabled()` — enabling the production default alone is a **silent no-op** | silent no-op | `src/arch/riscv64/trap.rs` |
| 2 | The trap bridge brackets every trap with three unconditional `with_cpu` acquisitions — entering identity, resume identity, SATP asid — so a **handled** direct transaction still enters the broad lock three times | **decisive** | `src/arch/riscv64/boot.rs` |
| 3 | No RISC-V cross-hart wake authority: both post-enqueue reschedule sends are x86_64-cfg-gated, and the SBI surface has no IPI extension | latent at current topology (BSP-only) | `src/kernel/ipccall_direct_txn.rs`, `src/arch/riscv64/sbi.rs` |

Blocker 2 is why this is **case C** rather than case B: the SMP=1 path is not complete, so the
question fails before remote wake is even reached.

#### Smallest next code increment

**Make the RISC-V trap bridge's identity and SATP lookups broad-lock-free** — blocker 2, alone.
The replacement seams already exist and are architecture-neutral, so this is a call-site swap,
not a new mechanism and not a RISC-V semantic copy:

* `shared.current_tid_authoritative(cpu)` → `shared.current_tid_split_read(cpu)` (rank-1
  scheduler seam; `current_tid_split_read_matches_with_cpu_current_tid_entering_snapshot` and its
  exiting-snapshot twin already prove the equivalence);
* `with_cpu(cpu, |k| k.task_asid(resume_tid))` → `task_asid_for_tid_split_read(resume_tid)`
  (rank-2 task seam, already used by the NR6/NR7 split handlers themselves).

Blocker 1 is a one-line predicate swap, but it must **not** land first or alone: admitting NR6/NR7
while the bridge still brackets the trap would produce a path that claims off-lock NR6/NR7 while
entering the broad lock three times per syscall — false evidence. Blocker 3 is only reachable once
RISC-V boots more than one hart, and is not on the path to a first SMP=1 cell.

The audit is executable: `stage199d_riscv_production_readiness_audit` (18 tests) pins the exact
admission predicate, the absence of any broad lock inside the transaction, the presence of the
three bridge acquisitions, the ABI import and return-lane parity, `sepc` advancing exactly once,
`tp` preservation, local enqueue authority, the absent remote wake, the inherited transfer-cap and
terminal-arbitration declines, that neither NR6 nor NR7 clears `current`, and the case-C verdict
computed from the blocker map.

---

### 6.1.18 RISC-V readiness blocker 2 — CLOSED (narrow trap-bridge snapshots)

§6.1.17 answered *"can an eligible RISC-V NR6/NR7 transaction complete end-to-end without
entering or re-entering the broad `KernelState` lock?"* with **no**, and named the decisive
reason: `yarm_riscv64_trap_bridge` bracketed **every** trap — including a handled Phase-1 direct
transaction — with broad-lock acquisitions. **That blocker 2 is **CLOSED**.**

Scope: a call-site swap to seams that already existed. No new mechanism, no RISC-V semantic copy,
and no change to NR6/NR7 admission, production predicates, cross-hart wake, scheduler policy,
AArch64, ServerDies or Stage 199E. No QEMU seal.

| Site | Was | Now |
|---|---|---|
| entering identity | `current_tid_authoritative(cpu)` | `current_tid_split_read(cpu)` |
| typed-idle invariant read | `current_tid_authoritative(cpu)` | `current_tid_split_read(cpu)` |
| resume identity | `current_tid_authoritative(cpu)` | `current_tid_split_read(cpu)` |
| SATP asid | `with_cpu(\|k\| k.task_asid(resume_tid))` | `task_asid_for_tid_split_read(resume_tid)` |

§6.1.17 counted three sites; the bridge in fact held a **fourth** — the typed-idle invariant read
in the `EnterKernelIdle` arm. It is converted too, because the structural guard is *no broad-lock
acquisition anywhere in the bridge*, and leaving one behind would have left the guard unenforceable.

#### Why the equivalence holds here, given `current_tid_split_read` is marked TRAP_FORBIDDEN

`current_tid_split_read` carries an explicit warning — *"stale at the pre-global-lock x86_64 trap
seam (Stage 29A proof: returned tid 0 instead of running requester)"* — and the Stage 4T+6R revert
records an x86_64 service-chain stall when the entering/exiting snapshots were converted. That
warning was taken seriously rather than waved past.

`KernelState::current_tid()` is `current_tid_on(self.current_cpu())`, and `with_cpu(cpu, ..)`
calls `set_current_cpu(cpu)` **first**. So the broad-lock read resolves to `current_tid_on(cpu)`
— exactly what the narrow seam reads. The two can differ in only two ways:

1. **Serialization** against a concurrent broad-lock holder. RISC-V is BSP-only
   (`online_cpus == 1`), so there is no second hart to hold it.
2. **The `set_current_cpu` side effect**, which a pure read does not perform. This is the more
   important one, and is the likelier mechanism behind the x86_64 revert: converting the read
   also removed a binding. On this bridge it is vacuous — the bridge always passes
   `BOOTSTRAP_CPU_ID` (`= 0`), and `validate_online_cpu` refuses every other CPU while one hart
   is online, so `current_cpu` is invariant and the rebind can only ever be a no-op.

`riscv_current_cpu_binding_is_invariant` pins premise 2 — including that binding `CpuId(1)` is
refused while one CPU is online — so if RISC-V ever boots a second hart, the test fails rather
than the bridge silently regressing. The TRAP_FORBIDDEN annotation on the seam remains correct
**for x86_64**, where neither premise holds.

#### The fail-closed SATP translation

This is the one place where a naive swap would have been a real defect.
`with_cpu(|k| k.task_asid(tid))` returns `Option<Asid>`, and `None` means *leave the installed
SATP alone*. `task_asid_for_tid_split_read` returns a raw `u64` and reports **both** "no such TID"
and "TID has no address space" as `0`. Passing that through unchanged would have made a stale or
missing resume identity install address space **0** — activating some other task's page table
instead of declining, and `cr3_for_asid` would have materialised a root for it.

The bridge therefore translates explicitly:

```rust
let resume_asid = match shared.task_asid_for_tid_split_read(resume_tid) {
    0 => None,
    raw => Some(crate::kernel::vm::Asid(raw as u16)),
};
```

`0` is unambiguous as an absence because the ASID allocator never hands out `Asid(0)`
(`kernel::vm`: *"ASID 0 must never be allocated"*). The activation and `sfence.vma` ordering below
it is untouched, and absence still skips activation entirely — the existing fatal/idle contract.

#### Preserved semantics

Both snapshots are taken at the **same program boundaries** as before — entering before the
wrapper call, resume after it and before the register write-back — and SATP is still selected from
the **exact** resume TID. The `unwrap_or(entering_tid)` fallback is unchanged, so a missing current
still resolves to the entering task and never names some other one. Every trap outcome is
unaffected: same-task return, split NR6/NR7 success and handled error, ordinary broad-lock syscall
fallback, queue-advancing switch to an incoming task, `ExitCurrentTask` with replacement,
intentional no-current idle, and stale/missing resume identity.

#### Effect on the audited question

A handled Phase-1 direct transaction now returns to userspace **without any broad-lock
acquisition at all**: the wrapper's handled path already returned before the broad-lock phase, and
the bridge that wraps it is now clean on both sides.
`a_handled_direct_transaction_never_touches_the_broad_lock` proves the whole handled trap is
broad-lock-free, before and after the wrapper call.

**Coordinate 23 remains OPEN, and `RISCV_199D_READINESS=case_c` still stands.** Closing the
return-path blocker does not make RISC-V production-ready:

* **Blocker 1 — still open.** NR6/NR7 admission still asks `ipccall_direct_proof_enabled()`
  rather than the canonical `ipccall_direct_admission_enabled()`, so with the proof gate off an
  SMP=1 production boot does not run NR6/NR7 off-lock **at all**. That is a code blocker
  reachable at SMP=1, which is why the case-C verdict is unchanged.
* **Blocker 3 — still open.** No cross-hart wake authority: both post-enqueue sends remain
  x86_64-cfg-gated and the SBI surface still exposes no IPI extension.

`stage199d_riscv_narrow_trap_snapshots` (16 tests) proves the narrow snapshots match the old
authoritative results for the same-current, switched-current, replacement and no-current cases,
proves the fail-closed asid translation against the broad-lock read it replaces, and pins the
structural guards: no broad-lock acquisition inside the bridge, none before or after a handled
direct transaction, blocker 1 still proof-gated, blocker 3 still open, production predicates
unchanged, and coordinate 23 still OPEN.

---

### 6.1.19 RISC-V readiness blocker 1 — CLOSED; readiness recomputed to `case_b`

The RISC-V Phase-1 whitelist asked `ipccall_direct_proof_enabled()` **directly**. That made the
RISC-V production predicate un-flippable in practice: with the proof gate off, `nr` never reached
`try_split_dispatch_into_frame`, so enabling production would have been a **silent no-op**. It now
asks the canonical `ipccall_direct_admission_enabled()` — blocker 1 is **CLOSED**.

Neither predicate's implementation changed, and the RISC-V production default was **not** enabled.

#### Why this is behaviour-preserving today

```rust
pub fn ipccall_direct_admission_enabled() -> bool {
    ipccall_direct_production_enabled() || ipccall_direct_proof_enabled()
}
pub const fn ipccall_direct_production_enabled() -> bool { cfg!(target_arch = "x86_64") }
```

On RISC-V the first disjunct is a **compile-time false**, so canonical admission reduces to
`false || proof` — *exactly* the predicate the site used to ask. Concretely:

* **RISC-V production predicate remains false** — `cfg!(target_arch = "x86_64")` is unchanged and
  no default moved.
* **Proof selector OFF** — admission is closed, NR6/NR7 are not split-eligible, and they fall
  through unchanged to the broad-lock handler. A normal boot stays byte-identical.
* **Proof selector ON** — admission is open for exactly the same population as before; the
  disjunction adds no term on RISC-V.
* **No ordinary feature-off production traffic is newly admitted** — the whitelist still admits
  exactly `DebugLog`, `FutexWake` and the gated direct-IPC term, and nothing else.
* **x86_64 and AArch64 are unchanged** — the portable trap entry already asked the canonical
  helper and was not touched.

#### No direct proof-predicate dependency remains

All three admission questions now flow through the one canonical helper, so a future production
flip cannot silently no-op:

| Question | Where | Status |
|---|---|---|
| NR6/NR7 ABI import | `yarm_riscv64_trap_bridge` | **unconditional** — `a7`→nr and `a0..a5`→args are imported for every ecall, so there was never a proof dependency here |
| whitelist admission | `handle_riscv_trap_entry_shared` | **canonical** (repaired here) |
| direct-handler reachability | `syscall_split::try_split_dispatch_into_frame` | **canonical** (already) |

No `ipccall_direct_proof_enabled()` **call** survives anywhere in `src/arch/` — only a comment in
the repaired site explaining what it used to ask.

#### Recomputed readiness

```
RISCV_199D_READINESS=case_b
```

Blockers 1 and 2 are closed, so the **SMP=1 / local path is structurally complete**: admission is
canonical, the contract stack is inherited broad-lock-free, the trap bridge is broad-lock-free on
both sides of the wrapper call, the ABI import and return lanes have parity, `sepc` advances
exactly once, `tp` is preserved, and local enqueue authority is architecture-neutral.

What remains is **blocker 3 — no cross-hart wake authority**. Both post-enqueue reschedule sends
are `#[cfg(target_arch = "x86_64")]` and the SBI surface exposes HSM but no IPI extension. That is
precisely case B: *local delivery complete, remote enqueue lacks an authoritative wake mechanism.*
The §6.1.17 case-C finding and its blocker map are preserved — an audit does not un-find what it
found — with the recomputed verdict recorded beside it.

**Coordinate 23 remains OPEN.** Structural completeness of the SMP=1 path is not production
readiness: the remote-wake requirement is unresolved, the RISC-V production predicate is still
false, and no live evidence has been earned.

#### QEMU evidence — TAKEN (revalidation; adds no live cell)

`qemu-system-riscv64` was **installed for this purpose** (Ubuntu 24.04, `apt-get install
qemu-system-misc`, giving QEMU 8.2.2) and both runs were executed from a clean `c9840e0f` tree
after a fresh `scripts/build-qemu-riscv64-artifacts.sh`. `qemu-system-aarch64` was deliberately
**not** installed — no AArch64 run was in scope.

**Run 2 — `scripts/qemu-ipccall-reply-direct-riscv64-smoke.sh`: PASS.**

```
STAGE_199_IPCCALL_REPLY_DIRECT_LIVE_SEAL arch=riscv64 classes=2 live_cells=2
  duplicate_replies=0 duplicate_wakes=0 result=ok
```

| Required observation | Live evidence |
|---|---|
| proof-gated NR6 request delivery | `IPCCALL_DIRECT_REQUEST_OK arch=riscv64 source_copy_offlock=1 reply_cap=1 server_wakes=1` |
| proof-gated NR7 reply delivery | `IPCREPLY_DIRECT_OK arch=riscv64 source_copy_offlock=1 caller_wakes=1 one_shot=1` |
| request userspace validation | `IPCCALL_DIRECT_ORACLE_SERVER_RECV opcode=1543 opcode_ok=1 data_ok=1 plen=8 reply_cap_ok=1` |
| reply userspace validation | `IPCCALL_DIRECT_ORACLE_CLIENT_REPLY_RECV plen=8 reply_ok=1` |
| deliberate duplicate NR7 rejected | `IPCCALL_DIRECT_ORACLE_SERVER_DUP dup_rejected=1 err=Err(WrongObject)`, and `IPC_DIRECT_ACK_FUSES … dir=nr7 duplicate=1` — the one deliberate duplicate, refused |
| return-lane parity | `IPCCALL_DIRECT_ORACLE_CLIENT_CALL_RET2 ret2=18446744073709551615 expected=18446744073709551615 ret2_ok=1 result=ok` — `ret2` is `SYSCALL_NO_TRANSFER_CAP`, the same success lane the shared encoder writes |
| zero broad-lock NR6/NR7 entries | `GLOBAL_LOCK_RETIRE_CLASS_DONE arch=riscv64 class=IpcCallDirectRequest result=ok` and `class=IpcReplyDirect result=ok`; **no** `UNEXPECTED_INLOCK_DISPATCH`, `YARM_SPLIT_DISPATCH_FALLBACK` or `UNLOCK_GRADUATED_FALLBACK` anywhere in the log |
| no fault / stale / duplicate wake / overwrite fuse / fatal | `RISCV_EARLY_TRAP`, `PAGE_FAULT_UNHANDLED`, `PANIC`, `FATAL`, `RISCV_TRAP_HANDLE_FAILED`, `USER_FAULT` all **0**; settled fuses `capacity_refused=0 overwrite_fuse=0 stale=0 foreign=0 dup_release=0 crossed=0 not_committed=0` both directions |
| lease balance | nr6 and nr7 both `reserve=1 commit=1 consume=1 release=0 cancel=0 live=0`, i.e. `reserve == consume + release + cancel + live`, at `capacity=256` — the structural bound, not the retired magic 8 |
| round-trip summary | `RISCV_IPCCALL_DIRECT_ROUNDTRIP_DONE request_ok=1 reply_ok=1 duplicate_reply=rejected server_wakes=1 caller_wakes=1 client_continuations=1 server_continuations=1 result=ok` |

**Selector OFF / ON.** The script builds a **feature-off** kernel and fails if the binary contains
any direct-class literal — it is marker-clean, so feature-off NR6/NR7 stay on the legacy path.
With the selector on, the admitted population is the same single oracle round trip as before
`c9840e0f`: exactly one NR6 and one NR7 reservation (`reserve=1` each), which is what the
canonical-admission swap predicted, since on RISC-V admission reduces to the proof gate.

**Two observations are attested indirectly, and are recorded as such.** No marker in this oracle
prints `sepc` on the return path or the `tp` value, so *"sepc advanced exactly once"* and
*"tp/TLS preserved"* are not directly asserted by a log line. What the run does show is
`client_continuations=1 server_continuations=1` with both userspace sides completing their
round trip and no fault: a missing advance would loop on the `ecall`, and a double advance would
fault into the next instruction — neither happened. SATP/ASID preservation is likewise attested
by both tasks continuing to execute in their own mappings (`USER_MAP_PA_CHECK asid=1 …`) with
zero page-fault markers, rather than by a dedicated SATP marker.

#### Run 1 — feature-off RISC-V core boot: the stale harness blocker, now CLOSED

The first attempt failed on a **harness** pattern, not a kernel boundary:

```
[fail] rejected pattern present: \bcapacity\b
[fail] qemu-riscv64-core-smoke: 1 check(s) failed (qemu_status=124)
```

The boot itself was healthy — `YARM_BOOT_OK`, service chain up, ending in the script's own
expected `RISCV_KERNEL_IDLE_WAITING_FOR_IO reason=no_runnable_task all_services_blocked` →
`RISCV_TRAP_HALTED reason=kernel_idle_awaiting_io`, with **no other rejected pattern present**.

**Why the pattern existed.** `\bcapacity\b` was added at **Stage 181 (`2a30515d`)**, in the
resource-exhaustion cluster beside `Vm\(Full\)` and `\boom\b`. At that time no kernel marker
printed the word benignly, so a bare word match was a sound proxy for "an allocator or table ran
out". Stage 199D (`fcfc55e3`) replaced the magic ack-store capacity of 8 with a structural bound
and added the independent waiter census; those reporters print `capacity=256`, `ack_capacity=256`
and `capacity_refused=0` on **every** healthy boot, so the proxy stopped discriminating.

**The repair narrows, it does not delete.** Every current log form carrying the word was
enumerated and split:

| Benign — must be ACCEPTED | Genuine exhaustion — must still be REJECTED |
|---|---|
| `IPC_DIRECT_ACK_COUNTERS … capacity=256` | `IPC_DIRECT_ACK_FUSES … capacity_refused=N` (N > 0) |
| `IPC_DIRECT_PRODUCTION_ACK_QUIESCENT … capacity=256` | `SHARED_REGION_CANCEL_FUSE_SET reason=capacity_exhausted` |
| `IPC_DIRECT_WAITER_CENSUS … ack_capacity=256 eligible=0 live_leases=0` | `IPC_SERVER_REPLY_LINK_REGISTER_FAIL … reason=capacity result=rolled_back` |
| `IPC_DIRECT_ACK_FUSES … capacity_refused=0` | `FORK_COW_FAIL reason=cow_capacity` |
| `EXIT_TASK_PREFLIGHT_OK … deferred_capacity=ok result=ok` | `D6_KERNEL_SWITCH_STACK_MAP_ACTIVE_FAILED … reason=page_table_capacity` / `reason=user_vm_capacity` |
| | `EXIT_TASK_SYSCALL_DECLINED … reason=deferred_capacity result=would_block` |
| | `IPC_RECV_REPLY_CAP_MATERIALIZE_FAIL … cnode_capacity=` |

The single generic pattern is replaced by that exact set. Two boundary subtleties are deliberate:
`reason=capacity\b` does **not** match `reason=capacity_exhausted` (`_` is a word character, so
there is no boundary), and `reason=deferred_capacity` does **not** match the benign
`deferred_capacity=ok`. `CapabilityFull` and `TaskTableFull` — which surface only as the Debug
field `kernel_error={:?}` of `FORK_COW_FAIL` and never contained the substring "capacity", so the
retired word match never covered them — are named explicitly, so the narrowing leaves no `*Full`
error unchecked beside the already-rejected `Vm\(Full\)`.

`tests/riscv_core_smoke_capacity_rejection.rs` (11 tests) is **behavioural, not textual**: it
parses `REJECT_PATTERNS` out of the script and evaluates fixture lines with `rg` exactly as the
script does (`rg -n "$pat"`, regex). It proves `capacity=256`, `ack_capacity=256`,
`capacity_refused=0` and `deferred_capacity=ok` are accepted; that `capacity_refused=1` and every
multi-digit refusal, plus all seven named exhaustion forms, are rejected; that `Vm(Full)` is
rejected **by the `Vm\(Full\)` pattern specifically** rather than incidentally; that OOM, PANIC,
FATAL, ASSERT, page-fault, early-trap, in-lock-dispatch and publish-race rejections remain active;
and that no bare-word capacity rejection survives.

#### Both RISC-V SMP=1 smokes now PASS

From one clean repair tree, after a fresh `scripts/build-qemu-riscv64-artifacts.sh`:

**Feature-off core smoke — PASS.** `[ok] qemu-riscv64-core-smoke passed (smp=1, qemu_status=124)`,
exit 0. `YARM_BOOT_OK present_cpus=1 online_cpus=1`; service chain up; terminal
`RISCV_KERNEL_IDLE_WAITING_FOR_IO reason=no_runnable_task all_services_blocked`. Every genuine
exhaustion predicate reads 0, as do `Vm\(Full\)`, `\boom\b`, `RISCV_EARLY_TRAP`,
`PAGE_FAULT_UNHANDLED`, `RISCV_TRAP_UNHANDLED`, `UNEXPECTED_INLOCK_DISPATCH`,
`UNLOCK_GRADUATED_FALLBACK`, `D2_PUBLISH_RACE_UNWIND` and `duplicate_wake`. **The direct-oracle
markers are absent**, as a feature-off run requires: `IPCCALL_DIRECT_REQUEST_OK`,
`IPCREPLY_DIRECT_OK`, `IPCCALL_DIRECT_ORACLE*`, the live seal and both direct retirement classes
all count 0.

**Proof-gated direct smoke — PASS, unchanged.**
`STAGE_199_IPCCALL_REPLY_DIRECT_LIVE_SEAL arch=riscv64 classes=2 live_cells=2
duplicate_replies=0 duplicate_wakes=0 result=ok`, with request and reply userspace validation,
the deliberate duplicate NR7 refused (`dup_rejected=1 err=Err(WrongObject)`), both direct classes
retired off-lock and zero in-lock dispatch or fallback markers, and settled fuses clean in both
directions apart from the one deliberate `duplicate=1`.

**No live cell is added.** This revalidates historical proof-gated evidence after the trap-bridge
and admission changes; the ledger stays **39 production / 7 non-production / 46 total**,
`RISCV_199D_READINESS` remains **`case_b`**, and coordinate 23 remains **OPEN** solely on the
cross-hart wake requirement, production enablement, and production live evidence. The stale
harness blocker is **closed**; it was never a kernel defect and closing it earns no cell.

`stage199d_riscv_canonical_admission` (11 tests) pins: NR6 and NR7 both use canonical admission;
no `ipccall_direct_proof_enabled()` call remains in the RISC-V ingress; all three admission
questions flow through the canonical helper; production-disabled admission equals the proof gate;
feature-off stays marker-clean; the bridge stays broad-lock-free before and after a handled
Phase-1 transaction (blocker 2 still closed); blocker 3 explicitly open; and no production
predicate changed.

---

### 6.1.20 RISC-V readiness blocker 3 — remote-wake audit: `RISCV_REMOTE_WAKE=D_REMOTE_ENQUEUE_UNREACHABLE_UNDER_CURRENT_TOPOLOGY`

Audit only. No runtime code, production predicate or scheduler policy changed; nothing was
implemented, no hart was given user work, no affinity was re-homed. Ledger stays **39 / 7 / 46**
and coordinate 23 remains **OPEN**.

```
RISCV_REMOTE_WAKE=D_REMOTE_ENQUEUE_UNREACHABLE_UNDER_CURRENT_TOPOLOGY
```

**The chain does not fail at the transport. It fails at its first link.** A remote enqueue cannot
even be *requested* on RISC-V, so every downstream question is moot until the topology changes.

#### The intended chain, traced

| # | Link | Seam | Status |
|---|---|---|---|
| 1 | a RISC-V task can be pinned to a non-boot CPU | `set_task_home_cpu` (RISC-V scope) | **absent** |
| 2 | the scheduler brings CPU 1 online | `RISCV_SCHEDULER_SMP_ONLINE` | **absent** |
| 3 | committed wake target compared to the enqueueing CPU | `if success.wake_target_cpu != enqueueing_cpu` | present |
| 4 | a RISC-V arch wake seam | `riscv64::smp::send_reschedule_ipi_to` | **absent** |
| 5 | an SBI IPI transport | `SBI_EXT_IPI` | **absent** |
| 6 | `sie.SSIE` enabled | `SSIE` | **absent** |
| 7 | hart 1's `stvec` is the YARM trap vector | `RISCV_SECONDARY_TRAP_VECTOR_INSTALLED` | **absent** |
| 8 | cause 1 has a decoder arm | `IRQ_SUPERVISOR_SOFT` | **absent** |
| 9 | cross-CPU work consumer on a trap path | `kernel.process_cross_cpu_work_for_cpu(cpu)` | present |
| 10 | hart 1 can perform saved user dispatch | `RISCV_SECONDARY_USER_DISPATCH` | **absent** |

Only links 3 and 9 exist. `stage199d_riscv_remote_wake_readiness` (13 tests) computes the
classification from the earliest missing link, and each `present` flag is checked against the
tree under an **architecture-scoped** probe — scoping matters, because
`set_task_home_cpu(.., CpuId(1))` does exist in the tree, for x86_64, and an unscoped search
would have reported the RISC-V pin as present when no RISC-V path has one.

#### Answers

**1. Does YARM start hart 1 through SBI HSM under `-smp 2`? YES.** Live:

```
YARM_RISCV64_SMP_HART_START hart=1 ret=0 ack=1 state=parked_not_online entry=0x80200062 …
RISCV_SECONDARY_HART_PARK hart=1
YARM_RISCV64_SMP_SECONDARY_PARKED
RISCV_SECONDARY_HARTS_PARKED count=1
```

**2. Online, or parked? Parked.** The marker says so itself, and the scheduler confirms it:

```
RISCV_DTB_CPU_SCAN_DONE bitmap=0x3 count=2
RISCV_HART_TOPOLOGY present_cpus=2 present_bitmap=0x3 boot_hart=0
RISCV_SCHEDULER_BSP_ONLY online_cpus=1 reason=riscv_smp_scheduler_not_enabled
YARM_BOOT_OK present_cpus=2 present_bitmap=0x3 online_cpus=1
```

Hart 1 is **present** and **started**, but **not a scheduler-online CPU**. Differential against
`-smp 1`, same tree: `present_cpus=1 present_bitmap=0x1 online_cpus=1`, `count=0` secondaries.

**3. What hart 1 owns.** From `yarm_riscv64_secondary_entry`: a private stack (`ld sp, 8(a1)`
from the handoff); an `stvec` pointing at a **local `wfi` park label**, *not*
`yarm_riscv64_trap_entry`; `sstatus.SIE` explicitly **cleared** (`csrc sstatus, t1`, t1 = 2); and
**no `sscratch`, no `satp`, no per-CPU binding**. `yarm_riscv64_secondary_boot` writes its ack,
emits the park marker and spins in `wfi` forever, touching no scheduler or kernel state.

**4. Supervisor software interrupts enabled? NO, on either hart.** The only `sie` bit the tree
ever sets is `STIE` (bit 5, timer), in `timer.rs`. `SSIE` (bit 1) is not named anywhere.
`sstatus.SIE` is set on the boot hart after the trap vector is installed, and explicitly cleared
on hart 1.

**5. Can an SBI IPI reach hart 1 and enter a real YARM handler? Firmware yes; YARM no.** The
QEMU-virt firmware advertises the transport — `OpenSBI v1.3`, `Platform HART Count : 2`,
`Platform IPI Device : aclint-mswi` — so `sbi_send_ipi` would raise a supervisor software
interrupt on hart 1. YARM never calls it: the SBI surface carries HSM and TIME only. And even if
one arrived, hart 1 has `sstatus.SIE` clear and an `stvec` that parks, so it could not be taken.

**6. Could the handler acknowledge and consume cross-CPU work? The consumer exists; the handler
does not.** `process_cross_cpu_work_for_cpu(cpu)` is wired into
`handle_trap_entry_with_fault_bookkeeping_mode`, so the **boot hart** consumes cross-CPU work on
every trap. `decode_trap_context` recognises only causes 5 (timer) and 9 (external); a supervisor
software interrupt is cause **1**, which falls to `TrapEvent::Unknown`. There is no pending-bit
acknowledgement path because there is no arm to acknowledge from.

**7. Can hart 1 perform saved user dispatch? No — park-only.** Its terminal state is a `wfi` loop
inside `yarm_riscv64_secondary_boot`; there is no AP dispatcher and no user-return path.

**8. Can a real NR6/NR7 commit a waiter to CPU 1? No — every task is effectively `home_cpu=0`.**
`sr_enqueue_committed_receiver_split` uses `affinity.unwrap_or(sched.current_cpu)`; the affinity
is `ReceiverCommit::Committed(tcb.cpu_affinity)`; `cpu_affinity` is set only by
`set_task_home_cpu`, whose sole `CpuId(1)` caller is `build_ap_workload`, reached only from
`arch/x86_64/smp.rs`. No RISC-V path calls it. So the committed `wake_target_cpu` always equals
the enqueueing CPU, and the remote branch is dead code — which is additionally
`#[cfg(target_arch = "x86_64")]` on both directions.

**9. Unreachable, or reachable-but-unwakeable? UNREACHABLE.** Two independent reasons, either
sufficient: no RISC-V task is ever pinned to CPU 1, and CPU 1 is not scheduler-online
(`riscv_smp_scheduler_not_enabled`), so an enqueue could not target it even if one were
requested.

**10. Minimum needed: (d) a larger RISC-V SMP foundation.** Computed, not asserted: links
1, 2, 6, 7, 8 and 10 are missing *in addition to* the transport links 4 and 5, so (a)
transport-only, (b) transport + trap consumer and (c) transport + AP dispatch are all
insufficient.

#### The SBI IPI calling convention, derived and pinned

Not assumed — derived from the SBI specification's ASCII extension encoding and cross-checked
against the firmware this environment actually runs.

| Item | Value |
|---|---|
| Extension ID (EID) | `0x735049` — ASCII `'s'<<16 \| 'P'<<8 \| 'I'` = `"sPI"` |
| Function ID (FID) | `0` — `sbi_send_ipi` |
| `a0` | `hart_mask` — a bit vector of harts, **relative to `hart_mask_base`** |
| `a1` | `hart_mask_base` — the hart id that bit 0 of `hart_mask` refers to |
| all-harts form | `hart_mask_base == usize::MAX` (all ones) ⇒ ignore the mask, send to every hart |
| success | `sbiret.error == SBI_SUCCESS (0)` |
| invalid hart | `SBI_ERR_INVALID_PARAM (-3)` — a hart id in the mask is invalid or not startable |
| target = current hart | permitted; the sender receives its own software interrupt |
| target offline/absent | reported through `sbi_hart_get_status`/`SBI_ERR_INVALID_PARAM`, never silently dropped |
| effect | raises the **supervisor software interrupt** (`sip.SSIP`) on each target; the handler must clear `sip.SSIP` to acknowledge |

To wake hart 1 specifically from hart 0: `hart_mask = 1 << (1 - hart_mask_base)` with
`hart_mask_base = 1`, i.e. `a0 = 0b1, a1 = 1`. The existing `sbi.rs` already has the ecall
wrapper and `SbiError::from_error_code`, so the transport is a small addition — it is simply not
the binding constraint.

**This convention is recorded, not implemented.** An empirical `probe_extension(0x735049)` is
deferred to the implementation increment, where it is a hard-stop precondition.

#### Smallest next code increment

**Bring CPU 1 online in the RISC-V scheduler and give hart 1 a real trap vector — nothing else.**
That is link 2 plus link 7, the two that make every other link testable. Concretely: replace the
secondary park with an entry that installs `yarm_riscv64_trap_entry` in `stvec`, establishes
`sscratch` and the per-CPU binding, activates the kernel address space, and registers the hart as
scheduler-online — then stops, still with `sstatus.SIE` clear and no user work.

Hard-stop conditions for that increment:

1. **`probe_extension(0x735049)` must return non-zero** on the target firmware before any IPI code
   is written. If it does not, stop and report — the transport assumption is wrong.
2. **`-smp 1` must remain byte-identical.** If the single-hart boot changes at all, stop.
3. **Hart 1 must not run user code.** No dispatch, no user return, no affinity change — if the
   increment needs any of those to show progress, it is too large.
4. **`online_cpus` must go 1 → 2 with the service chain still healthy.** If bringing CPU 1 online
   destabilises the boot hart's chain, revert and stop.
5. **No production predicate flip, no ServerDies, no AArch64, no Stage 199E.**
6. If enabling `sie.SSIE` on either hart produces an unhandled cause-1 trap before the decoder arm
   exists, that ordering is wrong — install the decoder arm first.

Only after CPU 1 is genuinely online does the question "was that enqueue remote?" become
answerable on RISC-V, and only then is the IPI transport worth writing.

---

### 6.1.21 RISC-V blocker 3, link 7 — TRAP-READY PARKED secondary hart

Recorded outcome: **link 7 and its hart-local prerequisites are structurally closed.** Hart 1 now owns a valid
kernel execution/trap context and parks with every interrupt admission disabled. **Link 2 remains
absent** — CPU 1 is *not* scheduler-online, runs no scheduler work and no userspace — so
`RISCV_REMOTE_WAKE` remains **D**, `RISCV_199D_READINESS` remains **`case_b`**, coordinate 23
remains **OPEN**, and the ledger stays **39 / 7 / 46**.

#### Pre-analysis: where the trap bridge assumed BSP-only

Exactly one code site assumed it — `yarm_riscv64_trap_bridge` opened with

```rust
let cpu = CpuId(crate::arch::platform_constants::BOOTSTRAP_CPU_ID);
```

and the accepted **§6.1.18 (`d82ef8de`) narrow-snapshot proof rested on that premise**: it argued
the dropped `set_current_cpu` rebind was vacuous *because* `current_cpu` was invariant on a
BSP-only architecture. Requirement 5 forces the bridge to derive the real CpuId, so that premise
can no longer hold by construction.

**It is replaced, not deleted.** The per-hart argument: `with_cpu(cpu, ..)` calls
`set_current_cpu(cpu)` and then reads `current_tid_on(current_cpu)`, so both reads resolve to
`current_tid_on(cpu)` **for whatever `cpu` the bridge derives** — the equivalence never depended
on *which* CPU it was. What the old premise additionally bought is now bought by the fact that
only the boot hart can reach the bridge at all: the secondaries park with every interrupt
admission disabled and never enter userspace, so no second hart generates a trap.
`the_bridge_derives_a_per_hart_cpu_identity` replaces
`riscv_current_cpu_binding_is_invariant` and pins both halves.

#### What was implemented

| # | Requirement | Implementation |
|---|---|---|
| 1 | authoritative logical CpuId, validated, fail-closed | `claim_logical_cpu_id_for_hart` refuses out-of-range (`MAX_CPUS`, handoff table, 64-bit claim word), the boot hart's own id, and duplicates — via an atomic `compare_exchange`. A rejected mapping leaves `cpu_id = usize::MAX` and the secondary parks **without** installing a vector (`RISCV_SECONDARY_TRAP_READY_DECLINED`). |
| 2 | kernel address space + `sfence.vma`, no `Asid(0)` | The handoff carries the **boot hart's live `satp`**, read from its CSR at prepare time. The secondary writes it, executes `sfence.vma x0, x0`, then reads the CSR back. **No ASID is allocated**, so `Asid(0)` cannot be materialised — the guard forbids `ensure_asid_root`, `activate_asid`, `cr3_for_asid` and `Asid(0)` in that function. |
| 3 | hart-local CPU binding before any shared code | `RISCV64_SECONDARY_CPU_IDS` / `RISCV64_SECONDARY_TRAP_STACK_TOPS` are published by the boot hart *before* the start request; the secondary's first marker is the binding. |
| 4 | `sscratch` per the existing ABI | The trap vector's first act is `csrrw sp, sscratch, sp`, so `sscratch` is this hart's **private** trap-stack top from a dedicated `RISCV64_SECONDARY_TRAP_STACKS` array — not the boot hart's `RISCV_TRAP_STACK` (which it would corrupt) and not its own execution stack (which a trap would clobber). **No second frame convention.** |
| 5 | the bridge derives the trapping CpuId | `riscv_logical_cpu_for_trap_frame(frame_ptr)`. Every trap frame is allocated on the trapping hart's own trap stack, so matching the frame against the published regions names the hart authoritatively — no new CSR, no per-CPU register convention, no lock. A frame outside every secondary region is the boot hart's, reproducing the previous constant exactly. |
| 6 | real vector installed LAST | `stvec ← yarm_riscv64_trap_vector` only after identity, SATP, fence and `sscratch`; pinned by `the_real_vector_is_installed_last_of_the_state_steps`. |
| 7 | all interrupt admission disabled | `csrw sie, zero` (SSIE, STIE and SEIE all off) and `csrci sstatus, 2`, both read back. |
| 8 | dedicated trap-ready park | Terminal `wfi` loop; the guards forbid any scheduler, dispatch, enqueue, cross-CPU, timer, `sret` or `enter_user` token in the function's code lines. |

**Markers report read-back CSR values, never intended values** — each `csrw` is followed by a
`csrr` into the binding the marker prints, and `sfence.vma` sits between the SATP write and its
read-back. `the_csr_markers_report_read_back_values` pins that ordering.

#### A defect found and fixed by the live run

The first `-smp 2` run passed the smoke but produced **garbled console output**: the secondary
wrote its `ack` *before* emitting its markers, so the boot hart resumed from
`wait_for_secondary_ack` mid-sequence and interleaved its own lines with hart 1's, corrupting
both. The acknowledgement now lands **after** the trap-ready sequence, so `ack=1` attests
"trap-ready and parked" rather than merely "reached Rust", and the two harts are never on the
shared SBI console at once. The bounded poll budget was raised to cover the six console lines.

#### Live evidence

**`-smp 1` — unchanged.** `[ok] qemu-riscv64-core-smoke passed (smp=1)`,
`YARM_BOOT_OK present_cpus=1 present_bitmap=0x1 online_cpus=1`, and **all six secondary markers
count 0**. The proof-gated direct-IPC smoke still passes:
`STAGE_199_IPCCALL_REPLY_DIRECT_LIVE_SEAL arch=riscv64 classes=2 live_cells=2 result=ok`.

**`-smp 2` — `[ok] qemu-riscv64-core-smoke passed (smp=2)`.** Each marker exactly once, in causal
order:

```
RISCV_SECONDARY_CPU_ID_BOUND hart=1 cpu=1 trap_stack_top=0x815fd7c0
RISCV_SECONDARY_KERNEL_SATP_ACTIVE hart=1 cpu=1 satp=0x0 sfence=1
RISCV_SECONDARY_SSCRATCH_READY hart=1 cpu=1 sscratch=0x815fd7c0
RISCV_SECONDARY_TRAP_VECTOR_INSTALLED hart=1 cpu=1 stvec=0x8023a290 expected=0x8023a290
RISCV_SECONDARY_INTERRUPTS_DISABLED hart=1 cpu=1 sie=0x0 sstatus_sie=0 ssie=0 stie=0 seie=0
RISCV_SECONDARY_TRAP_READY_PARKED hart=1 cpu=1 online=0 user=0 scheduler=0
YARM_RISCV64_SMP_HART_START hart=1 ret=0 ack=1 state=parked_not_online …
```

* **`present_cpus=2`** — `RISCV_HART_TOPOLOGY present_cpus=2 present_bitmap=0x3 boot_hart=0`.
* **HSM start + ack exactly once** — `ret=0 ack=1`, one `RISCV_SECONDARY_HART_PARK`.
* **Hart 1 owns `CpuId(1)`, not `CpuId(0)`** — every marker reads `cpu=1`.
* **`stvec` is the real YARM trap entry** — read back equals `expected`.
* **`sscratch` is valid for the existing frame ABI** — it equals the `trap_stack_top` reported by
  the binding marker, a private per-hart trap stack.
* **SIE, SSIE, STIE (and SEIE) all disabled** — read back as `0`.
* **`online_cpus` remains exactly 1** — `RISCV_SCHEDULER_BSP_ONLY online_cpus=1
  reason=riscv_smp_scheduler_not_enabled`, `YARM_BOOT_OK … online_cpus=1`.
* **No user task, dispatch or timer on hart 1**, and no `RISCV_SECONDARY_TRAP_READY_DECLINED` or
  `RISCV_SECONDARY_CPU_ID_REJECTED`.
* **Boot hart healthy** — service chain up, terminal `RISCV_KERNEL_IDLE_WAITING_FOR_IO`.
* **No unexpected trap, fault, reset or duplicate startup** — `RISCV_EARLY_TRAP`,
  `RISCV_TRAP_UNHANDLED`, `PAGE_FAULT_UNHANDLED`, `RISCV_TRAP_HANDLE_FAILED`, `PANIC` all 0.

**On `satp=0x0`.** That is the boot hart's *live* value at secondary-start time: RISC-V YARM
executes the kernel in **bare mode** and switches `satp` only to enter a user address space. The
correctness property being established is that hart 1's translation state is **identical to the
boot hart's**, captured rather than invented; the marker reports the read-back, so it claims
exactly that and no more.

#### No hard-stop triggered

Interrupts were not enabled to make the vector safe (the park emits no faulting instruction);
neither the kernel `satp` nor the CpuId required a new global-lock dependency (a CSR read and a
lock-free atomic claim); `online_cpus` stayed 1; hart 1 executed no userspace or scheduler work;
`-smp 1` is unchanged; and no trap reached the new vector.

**Chain status after this increment: links 3, 7 and 9 present; 1, 2, 4, 5, 6, 8, 10 absent.**
The next increment remains link 2 — bring CPU 1 online — under the hard-stops already recorded in
§6.1.20, including that `probe_extension(0x735049)` must succeed before any IPI transport work.

---

### 6.1.22 RISC-V remote-wake chain link 2 — CPU 1 scheduler-online, WAKE-ONLY

Logical CPU 1 is registered scheduler-online in the explicitly **non-dispatchable** wake-only
state. **The verdict does not move**: link 1 is still absent, so `RISCV_REMOTE_WAKE` remains
**D**, `RISCV_199D_READINESS` remains **`case_b`**, coordinate 23 remains **OPEN**, and the ledger
stays **39 / 7 / 46**. No production flip, no new live cell.

#### Pre-audit: the tree already represents the required state — no hard-stop

The hard-stop asked whether `present=1`, `online=1`, `wake_only=1` plus no dispatch, no placement,
no timer, no queue consumption and no interrupt admission can be represented simultaneously. They
can, through the **generic** mechanism x86_64 (Stage 183.5) and AArch64 (Stage 195D) already use:

* `mark_cpu_wake_only(cpu, bool)` → `Scheduler::set_cpu_wake_only`, with `wake_only_bitmap()`.
* **`least_loaded_online_cpu` skips wake-only CPUs outright** — *"wake-only CPUs are online but
  accept no task placement (no dispatcher runs on them yet) — never balance onto them."* This is
  the decisive fact: onlining does **not** make CPU 1 eligible for ordinary placement.
* `dispatching = online_cpu_bitmap() & !wake_only_bitmap()` keeps user dispatch BSP-only.
* `install_ap_idle_current(cpu)` installs the scheduler-owned idle current (tid 0), the existing
  convention for an online-but-non-dispatching CPU.

No RISC-V-private scheduler and no second online bitmap were created.

#### Ordering, as required

1. HSM start succeeds (§6.1.21). 2. The secondary publishes CpuId, SATP read-back, private
`sscratch`, real `stvec` and the interrupts-disabled proof. 3. It publishes
`RISCV_SECONDARY_TRAP_READY_PARKED` and **only then** sets `ack`. 4. The boot hart consumes the
ack and records the CpuId in `RISCV64_TRAP_READY_ACKED` — so the bit means *link 7 completed on
that hart*. 5. On the boot hart, with a live `&mut KernelState`,
`riscv_bring_trap_ready_secondaries_online_wake_only` marks **wake-only first** (no window in
which the CPU is online and placement-eligible), then brings it up, then installs the idle
current. 6. `RISCV_SCHEDULER_SMP_ONLINE` is published **only after** the scheduler state reads
back `present=1 online=1 wake_only=1`; a mismatch rolls the wake-only mark back and reports
`reason=readback_mismatch` instead.

The secondary itself never calls the scheduler — it stays in its link-7 `wfi` park with
`SIE`/`SSIE`/`STIE`/`SEIE` all off.

#### A real defect the live run exposed

The first `-smp 2` run after registration failed with `online_cpus=1` and **`hart=0 cpu=0`** in
the secondary's own markers. The cause: **OpenSBI chooses the boot hart nondeterministically** —
that run entered on hart 1 — while the trap bridge always names the boot hart
`CpuId(BOOTSTRAP_CPU_ID)`. Link 7's mapping assumed `hart_id == logical CpuId`, so secondary
hart 0 claimed logical CpuId 0: **the boot hart's own id**. The duplicate check could not catch
it because nothing had claimed bit 0 — the claim word was initialised to `0` even though its own
doc comment said bit 0 was pre-claimed.

Fixed: logical id 0 is genuinely pre-claimed for the boot hart, and each secondary is allocated
the **lowest free id ≥ 1** in hart-id order. Verified across three consecutive `-smp 2` runs that
booted on hart 0 *and* hart 1 — `cpu=1` and `online_cpus=2` in every one. This was a latent link-7
defect that only a second hart could expose.

A second, smaller defect: the new smoke assertions used `rg -n` on a log containing control
bytes, so ripgrep printed *"binary file matches"* instead of line numbers and `set -u` tripped on
the extracted value. The line-number and count lookups now use `-a`, and the ordering comparison
validates both operands are numeric before arithmetic.

#### The smoke gate had to change, and how

`scripts/qemu-riscv64-core-smoke.sh` hard-required `online_cpus=1` at **any** `-smp`, which would
have failed this increment by construction. It now expects `online_cpus == present_cpus` and adds
per-CPU assertions that make onlining safe to accept: every secondary marker exactly
`N-1` times, the full non-dispatch tuple, the trap-ready-before-registration ordering, and — at
`-smp 1` — that **no** secondary marker appears at all. The pre-bootstrap
`RISCV_SCHEDULER_BSP_ONLY` breadcrumb is unchanged and still required; it records the state at DTB
scan time, which `RISCV_SCHEDULER_SMP_ONLINE` supersedes later in the boot.

#### Live evidence

**`-smp 2` — `[ok] qemu-riscv64-core-smoke passed (smp=2)`.**

```
RISCV_SECONDARY_CPU_ID_BOUND hart=1 cpu=1 trap_stack_top=0x815fd7c0
RISCV_SECONDARY_KERNEL_SATP_ACTIVE hart=1 cpu=1 satp=0x0 sfence=1
RISCV_SECONDARY_SSCRATCH_READY hart=1 cpu=1 sscratch=0x815fd7c0
RISCV_SECONDARY_TRAP_VECTOR_INSTALLED hart=1 cpu=1 stvec=0x8023a380 expected=0x8023a380
RISCV_SECONDARY_INTERRUPTS_DISABLED hart=1 cpu=1 sie=0x0 sstatus_sie=0 ssie=0 stie=0 seie=0
RISCV_SECONDARY_TRAP_READY_PARKED hart=1 cpu=1 online=0 user=0 scheduler=0
RISCV_SCHEDULER_SMP_ONLINE cpu=1 present=1 online=1 wake_only=1 dispatchable=0 user_dispatch=0 timer=0 queue=0 irq=0
YARM_BOOT_OK present_cpus=2 present_bitmap=0x3 online_cpus=2
```

`present_cpus=2`, `online_cpus=2`, CPU 1 explicitly `wake_only=1`; all six link-7 markers exactly
once and in causal order with `stvec`, `sscratch`, SATP and interrupt read-backs **unchanged**
from §6.1.21. **Zero CPU-1 activity**: no `SCHED_DISPATCH`, `RISCV_STARTUP_ARGS`, dequeue, timer
tick or task switch names `cpu=1` — hart 1's *only* log lines are its trap-ready sequence and its
HSM start. Services and the boot-hart idle chain are healthy; `RISCV_EARLY_TRAP`,
`RISCV_TRAP_UNHANDLED`, `PAGE_FAULT_UNHANDLED`, `RISCV_TRAP_HANDLE_FAILED`, `PANIC`,
`RISCV_SCHEDULER_SMP_ONLINE_FAIL`, `RISCV_SECONDARY_TRAP_READY_DECLINED` and
`RISCV_SECONDARY_CPU_ID_REJECTED` are all 0.

**`-smp 1` — unchanged.** `[ok] … passed (smp=1)`,
`YARM_BOOT_OK present_cpus=1 present_bitmap=0x1 online_cpus=1`, **zero** secondary and link-2
markers, and the proof-gated direct-IPC seal is still green:
`STAGE_199_IPCCALL_REPLY_DIRECT_LIVE_SEAL arch=riscv64 classes=2 live_cells=2 result=ok`.

#### Chain status

Links **2, 3, 7 and 9 present**; **1, 4, 5, 6, 8 and 10 absent**. The earliest missing link is now
**1** — no RISC-V task is pinned to a non-boot CPU, so the committed `wake_target_cpu` is still
always the enqueueing CPU and a remote enqueue still cannot be *named*, let alone signalled. That
is why the verdict stays **D** even with CPU 1 online. `probe_extension(0x735049)` was **not**
probed and remains a hard-stop for the later transport increment.

---

### 6.1.23 RISC-V chain link 1 — HARD-STOP on retirement; link 1 remains ABSENT

Pre-audit only. **No code was written**, no oracle was added and no chain entry moved. Links
2, 3, 7 and 9 remain present; **1, 4, 5, 6, 8 and 10 remain absent**; `RISCV_REMOTE_WAKE` recomputes
unchanged to **D**; `RISCV_199D_READINESS` remains **`case_b`**; coordinate 23 remains **OPEN**;
the ledger remains **39 / 7 / 46**. `probe_extension(0x735049)` remains uncalled.

The hard-stop asked whether a disposable proof task can satisfy five conditions.
**Conditions 1–4 are satisfiable. Condition 5 is not.**

| # | Condition | Verdict |
|---|---|---|
| 1 | created and run initially on CPU 0 | **YES** — the existing RISC-V direct-IPC oracle already spawns a disposable child server that runs on the boot hart. |
| 2 | parked in the exact NR6/NR7 waiter state | **YES** — that server blocks in recv-v2 and publishes its blocked-server acknowledgement; the green `STAGE_199_IPCCALL_REPLY_DIRECT_LIVE_SEAL` is the standing proof. |
| 3 | `home_cpu = CpuId(1)` via generic `set_task_home_cpu` | **YES** — the seam is architecture-neutral and already carries `CpuId(1)` on x86_64. |
| 4 | remotely enqueued to CPU 1 without executing there | ~~**YES**~~ → **CORRECTED TO NO by §6.1.25.** `enqueue_on_with_priority` does **not** accept CPU 1 merely because it is online: it *denies* placement on a wake-only CPU. `sr_enqueue_committed_receiver_split` discards that `Err` and returns the requested CPU anyway, which is what made this row read YES. |
| 5 | **safely removed/retired afterwards, without modifying production scheduler or lifecycle semantics** | **NO** |

#### Why condition 5 fails

Once the transaction commits the enqueue, the task sits in **CPU 1's runqueue**, and CPU 1 never
dispatches. Removing it requires a seam that does not exist:

* `RingQueue::remove_tid` is **private to `scheduler.rs`** and is reachable from exactly one
  caller — `on_preempt_prefer`, which also *dispatches*. Verified exhaustively: no reference to
  `remove_tid` exists anywhere outside `src/kernel/scheduler.rs`.
* There is **no `Scheduler`-level** "remove this TID from that CPU's runqueue" method.
* There is **no `KernelState`-level** equivalent — `task_present_in_any_runqueue` and
  `task_present_anywhere` are read-only, and `peek_next_runnable_on` is a non-mutating peek.

That leaves two routes, and both are excluded by the condition itself:

1. **Dispatch it on CPU 1** (`dispatch_next_on(CpuId(1))`, then `block_current_on`). This
   *schedules* the task onto CPU 1 — it becomes CPU 1's `current` — which is exactly the
   "no ordinary runnable-task placement / `target_executed=0`" property the proof is supposed to
   establish, and it destroys the wake-only idle-current invariant: `install_ap_idle_current`
   refuses to restore the tid-0 placeholder while a current task is present
   (`SchedulerError::AlreadyQueued`). It also leaves a window in which the task is `Runnable` but
   in no queue — a lost task.
2. **Add a generic `Scheduler` removal seam.** That is new **production scheduler surface**, which
   condition 5 explicitly forbids.

Fabricating a proof that skipped retirement — observing the commit and leaving the task parked on
CPU 1's runqueue forever — would violate the required post-cleanup evidence ("CPU 1 runqueue
contains no leaked oracle task") and is not done here.

#### The exact contract that must be split first

Link 1 needs a **generic, arch-neutral, non-dispatching runqueue withdrawal**:

```
Scheduler::withdraw_queued_tid_on(cpu: CpuId, tid: ThreadId) -> bool
```

removing `tid` from `cpu`'s priority queues **without** touching `current`, **without**
dispatching, and **without** altering the task's TCB status — with a `KernelState` wrapper beside
`task_present_in_any_runqueue`. `RingQueue::remove_tid` already implements the queue mechanics and
already compacts correctly (`ring_queue_remove_tid_compacts_correctly`); what is missing is the
non-dispatching path to it. That seam is production scheduler surface and belongs in its own
increment, with its own guards proving it never dispatches and never changes task status.

Only once withdrawal exists can a disposable task be enqueued to CPU 1 and then retired, which is
what makes the `RISCV_REMOTE_ENQUEUE_COMMITTED … target_executed=0 result=ok` observation safe to
take.

#### Scope note

Both directions were considered. Splitting into **link 1A (NR6)** and **link 1B (NR7)** does not
help: retirement blocks both identically, since both end in a committed enqueue on CPU 1. No
partial proof is claimed.

---

### 6.1.24 The generic non-dispatching runqueue-withdrawal foundation

This closes the **contract split** §6.1.23 named as the prerequisite for link 1. It is **not**
link 1. Nothing is wired: the seam has no caller outside the scheduler, its `KernelState` wrapper
and tests, and that is machine-checked by a source-tree walk
(`the_seam_is_wired_into_no_oracle_or_production_path`).

**Verdicts unchanged.** Links 2, 3, 7, 9 present; **1, 4, 5, 6, 8, 10 absent**;
`RISCV_REMOTE_WAKE` = **D**; `RISCV_199D_READINESS` = **`case_b`**; coordinate 23 **OPEN**;
ledger **39 production / 7 non-production / 46 total**; **no live cell, no QEMU seal**. The
production predicate is still `cfg!(target_arch = "x86_64")`.

#### The seam

```
PriorityScheduler::withdraw_queued_tid(tid)          -> WithdrawOutcome   (pub(crate))
SmpScheduler::withdraw_queued_tid_on(cpu, tid)       -> WithdrawOutcome   (pub(crate))
KernelState::withdraw_queued_tid_on(cpu, tid: u64)   -> WithdrawOutcome   (pub(crate))
```

§6.1.23 sketched the return type as `bool`. **`bool` is genuinely ambiguous here**, so the
smallest typed outcome is used instead: a bare `false` would conflate *not queued*, *is the
CPU's current task*, *appears more than once* and *that CPU is not online* — four different
facts with four different correct responses. Hence:

| Outcome | Meaning |
|---|---|
| `Removed` | Exactly one queued incarnation was removed. |
| `NotQueued` | The TID holds no queued slot on that CPU. Nothing mutated. |
| `RefusedCurrent` | The TID is that CPU's `current` — including the scheduler-owned tid-0 idle placeholder. Refused **before** any mutation. |
| `RefusedDuplicate` | More than one queued slot. **Fail closed**: no queue modified. |
| `InvalidCpu` | CPU id out of range or not online. |

#### Required semantics and where each is proved

| # | Requirement | Proof |
|---|---|---|
| 1 | Exact CPU confinement | `withdraw_leaves_a_tid_queued_on_another_cpu_untouched`; only `schedulers[idx]` is reachable from the seam. |
| 2 | Non-dispatching | Behavioural: `withdraw_changes_no_topology_or_current_state`. Structural: `the_seam_contains_no_dispatch_or_context_switch_token` bans `dispatch_next`, `on_preempt_prefer`, `block_current`, `set_current`, `install_ap_idle_current`, `yield_current`, `switch_to`, `context_switch`, `preempt_reenqueue`, `self.current =`, `enqueue`. |
| 3 | Current-task protection, before mutation | `withdraw_refuses_the_current_task_without_mutation`; the `current` check is the first statement. |
| 4 | Idle-task protection | `withdraw_preserves_the_scheduler_owned_idle_current` — tid 0 is `current` on a wake-only CPU, so (3) already covers it. |
| 5 | Exact-one rule | `withdraw_fails_closed_on_a_duplicate_occurrence_with_zero_mutation`. `count_tid` scans **all three** priority queues first; mutation happens only at a total of exactly 1. |
| 6 | Wrong-CPU behaviour | Same test as (1) — CPU 0's withdrawal reports `NotQueued` and CPU 1's queue is intact. |
| 7 | No policy changes | `withdraw_changes_no_topology_or_current_state` compares online/present/wake-only bitmaps and both current slots; `the_seam_changes_no_policy_state` bans the topology, affinity, priority, timeslice, balancing and timer tokens. |
| 8 | No task-state mutation | `the_wrapper_leaves_the_task_status_byte_for_byte_unchanged` images the TCB `status` field's raw bytes before and after, for `Runnable`, `Blocked(Poll)`, `Blocked(Join)` and `Exited`; `the_seam_contains_no_task_state_mutation_token` proves the seam never names a TCB at all. |
| 9 | Queue integrity | `withdraw_handles_head_middle_and_tail_positions` (FIFO order of survivors) and `withdraw_compacts_a_wrapped_ring_queue` (head 56, len 10 over a 64-slot ring, removal at the last physical slot with successors past the wrap). |

#### No duplicated queue algorithm

Removal delegates to the existing `RingQueue::remove_tid` compaction, and the exact-one count
reuses the ring's own `Self::index` mapping (`the_seam_reuses_the_existing_compaction_mechanism`,
which also proves `count_tid` is a pure scan). The **one** thing withdrawal must do that
`remove_tid` alone does not is update the membership mirror: `remove_tid`'s only pre-existing
caller, `on_preempt_prefer`, moves the task queue → `current`, so it stays present in that
scheduler and membership must *not* change. Withdrawal removes it from the scheduler entirely, so
membership must be cleared — otherwise a later `enqueue_with_priority` would refuse the TID as
already queued. `withdraw_removes_from_each_priority_queue` re-enqueues after every withdrawal
precisely to pin that.

#### Architecture neutrality and visibility

`the_seam_has_no_architecture_specific_reference` bans `riscv`, `aarch64`, `x86`, `target_arch`,
`hart`, `sbi`, `ipi`, `satp` and `BOOTSTRAP_CPU_ID`. `the_seam_is_not_a_public_api` pins every
level — and `WithdrawOutcome` itself — at `pub(crate)`.

Each forbidden-token guard was mutation-tested: injecting `dispatch_next_on` into the scheduler
seam fails (2); injecting `set_task_status_for_test` into the `KernelState` wrapper fails (8)
*and* fails the byte-for-byte status proof. Both guards also assert their own extraction is
non-degenerate, so a broken slice cannot make them pass vacuously.

#### What is still missing for link 1

Withdrawal alone. The remaining link-1 work — spawning a disposable proof task, parking it in the
NR6/NR7 waiter state, assigning `home_cpu = CpuId(1)`, observing
`RISCV_REMOTE_ENQUEUE_COMMITTED … target_executed=0`, then retiring it through this seam — is a
separate increment and is **not** claimed here.

> **Superseded by §6.1.25.** "Withdrawal alone" was wrong. The attempt found a second, earlier
> blocker: the remote CPU cannot hold the task at all while it is wake-only.

---

### 6.1.25 RISC-V chain link 1 (NR6) — HARD-STOP on wake-only placement; link 1 remains ABSENT

The requested proof was that a genuine NR6 transaction commits its wake target to CPU 1 while
CPU 1 is simultaneously **online**, **wake-only**, and holding the server **queued exactly once**.
**Those three facts are mutually exclusive**, and the contradiction is in the production scheduler
contract, not in the oracle, the affinity seam or the withdrawal foundation.

**Verdicts unchanged.** Link 1 **ABSENT**; links 2, 3, 7, 9 present; 1, 4, 5, 6, 8, 10 absent;
`RISCV_REMOTE_WAKE` recomputes mechanically to **D**; `RISCV_199D_READINESS` remains **`case_b`**;
coordinate 23 remains **OPEN**; ledger remains **39 / 7 / 46**; **no new canonical live cell**.
**NR7 remote reachability is NOT live-proved** — it was out of scope for this increment and the
NR6 blocker applies to it identically, since both end in the same rank-1 placement.

#### What was built, run, and then reverted

The full choreography was implemented and booted, because a hard-stop asserted from source alone
would not have been trustworthy: steps 1–5 and 7–9 all *work*, and only a live run distinguishes
"the target was committed" from "the target was requested". The mechanism — a recv-entry pin
through the generic `set_task_home_cpu`, and a post-lock observe → withdraw → rehome → requeue
bounce on the direct-request drain, both default-off and oracle-gated — was **reverted in full**
once it produced its evidence. Nothing of it survives in the tree; a source-tree walk
(`no_remote_enqueue_proof_mechanism_landed`) proves it.

#### The live evidence

QEMU-virt/OpenSBI, `-smp 2`, `yarm.riscv_ipccall_direct_oracle=1`, one clean boot:

```text
RISCV_SECONDARY_TRAP_READY_PARKED hart=1 cpu=1 online=0 user=0 scheduler=0
RISCV_SCHEDULER_SMP_ONLINE cpu=1 present=1 online=1 wake_only=1 dispatchable=0 …
YARM_BOOT_OK present_cpus=2 present_bitmap=0x3 online_cpus=2
RISCV_REMOTE_ENQUEUE_SERVER_PINNED direction=nr6 tid=10008 endpoint=6 home_cpu=1 \
    target_online=1 target_wake_only=1 result=ok
SCHED_ENQUEUE_DENIED_WAKE_ONLY cpu=1 tid=10008 reason=no_ap_dispatcher_yet     ← the blocker
IPCCALL_DIRECT_REQUEST_OK arch=riscv64 source_copy_offlock=1 reply_cap=1 server_wakes=1
RISCV_REMOTE_ENQUEUE_COMMITTED direction=nr6 enqueueing_cpu=0 wake_target_cpu=1 \
    target_online=1 target_wake_only=1 target_executed=0 queued_exactly_once=0 result=fail
RISCV_REMOTE_ENQUEUE_WITHDRAWN direction=nr6 cpu=1 outcome=NotQueued target_executed=0 result=fail
RISCV_REMOTE_ENQUEUE_REHOMED direction=nr6 from_cpu=1 to_cpu=0 queued_cpu1=0 queued_cpu0=1 result=ok
USER_LOG tid=1 msg=RISCV_IPCCALL_DIRECT_ROUNDTRIP_DONE request_ok=1 reply_ok=1 … result=ok
```

Read it precisely. The pin landed. The transaction ran off-lock and completed. `wake_target_cpu`
came back as **1**. The round trip finished and the ack/waiter censuses stayed clean. But the
server was **never queued on CPU 1** — `queued_exactly_once=0`, and the withdrawal that followed
found `NotQueued`. Requirement 6 is unsatisfiable.

#### The first missing causal boundary

`SmpScheduler::enqueue_on_with_priority` refuses placement on a wake-only CPU:

```rust
// Stage 183.5: a wake-only online CPU runs no dispatcher — a task placed on
// its queue would strand forever. Deny placement explicitly (nothing pins
// work to APs today; 183.6 lifts this per CPU when the AP dispatcher lands).
if self.wake_only & (1u64 << idx) != 0 {
    crate::yarm_log!("SCHED_ENQUEUE_DENIED_WAKE_ONLY cpu={} tid={} reason=no_ap_dispatcher_yet", …);
    return Err(SchedulerError::CpuOffline);
}
```

Wake-only *means* "explicit placement is denied" — it is the property that made §6.1.22's
onlining safe in the first place. So "CPU 1 is wake-only" and "the server is queued on CPU 1" are
the same question asked twice with opposite answers. `queued_on_the_target_and_target_wake_only_are_mutually_exclusive`
computes the truth table over the real scheduler: `(wake_only=false → queued)`,
`(wake_only=true → not queued)`. There is no satisfying row.

Lifting the denial is **Stage 183.6** work with a named owner (the AP dispatcher), and it is
production scheduler policy — which the increment's own hard-stop list forbids modifying. So does
clearing `wake_only` around the enqueue, which mutates the exact topology state §6.1.24
requirement 7 pins as immutable. There is no third route.

#### A second finding: the committed wake target is not a committed placement

`sr_enqueue_committed_receiver_split` documents its return value as *"the CPU the receiver was
**actually enqueued on**"*, read "out of the same rank-1 acquisition, so the two cannot disagree".
They can:

```rust
let cpu = affinity.unwrap_or(sched.current_cpu);
let _ = sm.enqueue_on_with_priority(cpu, ThreadId(tid), priority);   // Err discarded
cpu                                                                  // returned regardless
```

`the_committed_wake_target_can_report_a_placement_that_never_happened` drives the real seam against
an online wake-only CPU and shows it returning `CpuId(1)` for a task that ends up in **no**
runqueue. This is what made §6.1.23 score condition 4 as **YES** — that scoring is hereby
**corrected to NO**: `enqueue_on_with_priority` does *not* accept CPU 1 merely because it is
online.

The defect is **latent, not live, on x86_64**: the SMP oracle brings its AP up dispatching, so
`wake_only` is clear there and the denial never fires. It is not repaired in this increment —
it is production behaviour on the one architecture where NR6 is the default, and repairing it
(returning the achieved placement, or failing the transaction when the wake cannot be placed) is
its own increment with its own live seal.

> **Repaired in §6.1.26.** Both halves: the seam now reports what it actually did, and a refused
> placement rolls the publication back instead of leaving a Runnable-but-unqueued receiver.



#### The exact contract that must be split first

Before link 1 can close, one of these must land — each is a production scheduler change, not a
proof:

1. **Split `wake_only`** into "excluded from balanced placement / dispatch" and "may receive an
   explicit remote enqueue", so a CPU can hold a queued task it will not run. This is the minimal
   split, and it is exactly what a remote-enqueue proof needs: a task parked on a queue that is
   never drained, then withdrawn.
2. **Or land the AP dispatcher** (Stage 183.6) so CPU 1 is a genuine dispatching CPU — which
   requires links 4, 5, 6, 8 and 10 as well, i.e. the whole remote-wake chain.

Route 1 is far smaller and is the recommended next increment. It must also carry the
`sr_enqueue_committed_receiver_split` repair, or the proof would still be reading a requested
target rather than an achieved one.

#### Scope note

The withdrawal foundation from §6.1.24 is **not** implicated: it worked exactly as specified —
`outcome=NotQueued` on a TID that was genuinely not queued is its correct, fail-closed answer.
It remains unwired (`the_withdrawal_foundation_remains_unwired`).


### 6.1.26 The false-success enqueue contract — repaired

§6.1.25's second finding, closed. This changes no production predicate, no wake-only semantics
and no RISC-V status; it repairs the seam that reports a wake and the two transactions that
consume it.

**RISC-V status is untouched and recomputes unchanged:** link 1 **ABSENT**; links 2, 3, 7, 9
present; 4, 5, 6, 8, 10 absent; `RISCV_REMOTE_WAKE` = **D**; `RISCV_199D_READINESS` = **`case_b`**;
coordinate 23 **OPEN**; ledger **39 / 7 / 46**; **no new live cell**. The §6.1.24 withdrawal
foundation remains unwired.

#### The contract

```rust
let cpu = requested_target;
let _ = enqueue_on_with_priority(cpu, tid, priority);   // Err discarded
cpu                                                     // reported regardless
```

became

```rust
match sm.enqueue_on_with_priority(cpu, ThreadId(tid), priority) {
    Ok(())     => ReceiverEnqueue::Enqueued { cpu },
    Err(error) => ReceiverEnqueue::Rejected { cpu, error },
}
```

> **Partly unsound — corrected in §6.1.27.** `Rejected`'s documented meaning ("the receiver is in
> no run queue") is false for `AlreadyQueued`, which reports *pre-existing* membership.

`ReceiverEnqueue` adds no parallel taxonomy. The five distinctions the direct paths must tell
apart are exactly `SchedulerError`'s — `InvalidCpu`, `CpuOffline`, `WakeOnly`, `QueueFull`,
`AlreadyQueued` — so the outcome carries `SchedulerError` verbatim and adds only the one thing it
cannot say: *which CPU* a success landed on. `WakeOnly` is new: it used to be folded into
`CpuOffline`, and "the target is down" versus "the target is up but refuses work" are materially
different answers for a wake.

**The load-bearing rule is structural.** `enqueued_cpu()` is the only accessor, it returns `None`
for every rejection, and both transactions bind through an `Enqueued` let-else — so a
`wake_target_cpu` cannot be written down unless `enqueue_on_with_priority` returned `Ok` under the
authoritative rank-1 acquisition. No success object exists on failure, and the drain's IPI and
retirement marker both sit inside `if let Ok(success)`, so a refused enqueue signals nothing.

#### Route B: complete rollback, not a bare `Err`

At the enqueue, NR6 has already reserved and published a reply record, minted and bound a
server-local reply cap, copied payload and metadata into the server's buffers, claimed the
endpoint waiter, transitioned the server `Runnable` and registered the reverse link. Returning
`Err` there would leave the server **Runnable but in no run queue** — unschedulable forever, and
invisible to the reply timeout, which only fires for a *blocked* task. That is what
`ca55400b`'s live `-smp 2` run actually produced.

Preflight admission (route A) was rejected: `QueueFull` is genuinely racy against other CPUs'
enqueues, so a preflight could not stay authoritative, and the real enqueue result must remain the
authority. So the publication is undone, in exact reverse order:

| # | published | undone by |
|---|---|---|
| 11b | reverse link registered | `unregister_server_reply_link_split` (idempotent) |
| 11 | record `Reserved → Available` | `cancel_direct_reply_record_split` |
| 6/7 | provisional server-local reply cap | `sr_revoke_split` |
| 10 | server `Blocked → Runnable` | `sr_uncommit_blocked_receiver_split` *(new)* |
| 9 | endpoint waiter claimed | `sr_restore_endpoint_waiter_split` |

Order matters twice. Record and cap go first, so no reply authority is reachable at any instant.
And the receiver must return to `Blocked` **before** its waiter is restored, because
`sr_restore_endpoint_waiter_split` prevalidates exactly that. The wait reason is captured from the
TCB immediately before the commit clears it. The blocked-return registers the commit zeroed are
deliberately not restored — they are the recv syscall's return lanes, meaningless while blocked,
and rewritten by whatever eventually completes the task. `blocked_recv_state` is untouched: it was
consumed into the snapshot at ack production, *before* the transaction began, so it is already
`None` in the state being restored to.

The payload and metadata already copied into the receiver's buffers cannot be un-copied. They are
never *observed*: the receiver returns to `Blocked` with no reply cap and no record, so it never
returns from `recv` on the strength of them, and the next delivery overwrites the same buffers.

**NR6 is retryable.** The ack lease is restored when the exact server is blocked again, so a later
drain can deliver. The end-to-end test proves this the strongest available way: after the
rollback it removes the refusal and re-runs the *same* transaction, which succeeds and yields a
real `wake_target_cpu`. That can only happen if the record slot, reverse link, CNode slot and
waiter were all genuinely returned.

**NR7 is terminal.** Its enqueue sits after `consume_reply_record_split` — the one-shot barrier.
Un-consuming would re-arm a second reply, so the record stays `Consumed`, which is the same
terminal the `CallerGone` arm uses (`discard_reply_record_split` *is* the consume). What is undone
is the caller's own state: back to `Blocked` with its waiter reinstalled, so the existing reply
timeout can still complete it. The lease is discarded, never restored.

> **WRONG — corrected in §6.1.27.** There is no "existing reply timeout" for this population.
> `classify_direct_reply_eligibility` declines `terminal_arbitrated` replies *before any
> mutation*, and `terminal_arbitrated` means exactly "a reply timeout is armed for this record
> incarnation" — so every direct-eligible reply is **untimed**. Leaving the caller `Blocked` with
> the record spent stranded it with **no terminal owner at all**.

The NR6 reverse-link-registration failure arm left the identical state and had the identical gap;
it now runs the same shared rollback rather than a second, weaker one.

#### Disposition

Both `EnqueueRejected` variants classify as `Failed(SyscallError::Internal)`, not
fallback-eligible. This file's standing rule is that anything past the copy line never falls
through, and both sit after step (8)/(4). The kernel could not *place* the wake — an internal
condition, not a userspace error.

#### Evidence

Twelve focused tests drive the **real** seam for each distinction — successful local, successful
remote to a dispatching CPU, online wake-only, offline, out-of-range, full queue, already queued —
plus the two end-to-end transaction rollbacks through the existing NR6/NR7 blocked fixtures, and
the structural proof that no rejection can yield a wake target by any route.

The regression test reproduces `ca55400b` exactly: target online **and** wake-only, enqueue
refused, task in no runqueue, and the seam must not answer `Enqueued { cpu: CpuId(1) }`.

Three guards that pinned the old contract were **updated, not deleted** —
`a_stale_home_cpu_fails_closed` had literally asserted `assert_eq!(target, bogus)` alongside "and
nothing is queued there", which is the defect written down as if it were correct.


### 6.1.27 The two unsound enqueue-rejection contracts — repaired

§6.1.26 fixed the false-success contract but shipped two unsound rejection contracts. Both are
closed here. No production predicate, no `wake_only` policy, no affinity, no SBI/IPI, no AArch64,
no 199E, and **no RISC-V status change**: link 1 **ABSENT**; links 2, 3, 7, 9 present; 4, 5, 6, 8,
10 absent; `RISCV_REMOTE_WAKE` = **D**; `RISCV_199D_READINESS` = **`case_b`**; coordinate 23
**OPEN**; ledger **39 / 7 / 46**; **no new live cell**.

#### Finding A — `AlreadyQueued` is not "nothing is queued"

`ReceiverEnqueue::Rejected` documented itself as "the receiver is in **no** run queue". That holds
for `InvalidCpu`, `CpuOffline`, `WakeOnly` and `QueueFull` — all fail before touching a queue. It
is **false** for `AlreadyQueued`, which reports *pre-existing membership*. Worse:
`PriorityScheduler::contains_tid` reads the membership mirror, which tracks the queues **plus the
dispatched `current` task** — so `AlreadyQueued` can mean *the receiver is executing right now*.
Running the ordinary `Runnable → Blocked` + waiter-restore rollback on that produces a `Blocked`
task that is still queued or current, and claims a restoration that did not happen.

Three changes:

1. **The reason survives.** `EnqueueRejected(SchedulerError)` on both directions, instead of one
   information-free variant. `Rejected` now states only that *this* enqueue did not commit.
2. **Reconciliation shares the detecting acquisition.** On `AlreadyQueued` the seam calls
   `withdraw_queued_tid_on` **inside the same `with_scheduler_split_mut` closure**, on the same
   `sm` binding. The seam contains exactly one acquisition — a second one *would be* the
   unlock/relock window — and never reconciles through `self`, which would re-acquire.
   `Rejected` carries the resulting `WithdrawOutcome`.
3. **Only `Removed` may roll back.** `receiver_is_unplaced()` is true for the four
   never-touched-a-queue reasons, and for `AlreadyQueued` only when the reconciliation removed
   exactly one queued entry — which by construction was *not* `current`. `RefusedCurrent`,
   `RefusedDuplicate`, `NotQueued` and `InvalidCpu` fail closed through
   `EnqueueRejectedUnreconciled(WithdrawOutcome)`: the externally visible authority is reclaimed,
   and **no claim is made that the receiver was restored**.

> **Placed too late — corrected in §6.1.28.** The preflight sat *after* the record reservation,
> the reply-cap mint and the user copy, so it could not support retry or restoration.

**On the hard-stop.** "Could an `AlreadyQueued` task already have executed or observed the
publication?" Rather than argue the window, it is **closed**: both transactions now run a
pre-commit membership preflight (NR6 step 9c, NR7 step 5c). A receiver that is still `Blocked`
with its endpoint waiter exclusively claimed cannot legitimately hold scheduler membership and
nothing can wake it while both are true — so the preflight does not race — and it declines
**before the first irreversible mutation**. After that, a post-publication `AlreadyQueued` can only
come from an invariant violation, and it fails closed rather than pretending. The `RefusedCurrent`
branch is precisely the "may already have observed the publication" case, and it never claims
restoration.

#### Finding B — a direct-eligible NR7 has no timeout owner

§6.1.26 justified leaving the caller `Blocked` with the record `Consumed` by saying the "existing
reply timeout" would complete it. That is false for exactly the population that reaches the direct
path: `classify_direct_reply_eligibility` declines `terminal_arbitrated` replies **before any
mutation**, and `terminal_arbitrated` *means* a reply timeout is armed for that record incarnation.
The whole direct-eligible reply population is therefore **untimed**. The claim is deleted.

**Route A** is implemented: the exact one-shot authority is restored so the same reply retries.
`restore_consumed_reply_record_split` moves the record `Consumed → Available` only when

* the slot is at the **exact generation** the transaction owned (a recycled slot can never be
  re-armed), and
* it is still bound to the **exact replier identity** `{tid, asid}` that consumed it, and
* it is in `Consumed` — not `Cancelled`, not already `Available`, so the restore cannot stack.

`consume_reply_record_split` closes the reverse link on the same edge, so the restore
re-registers it: the replier owes the reply again, exactly as before. The acknowledgement lease is
restored, not discarded.

> **Not atomic — corrected in §6.1.28.** The record was published `Available` *before* the link
> registration was attempted, so a refused registration left `Available`-without-link. Re-arming is admissible **only** when `receiver_is_unplaced()` holds —
otherwise the caller may already have observed the delivery, and arming a second reply against it
would be unsound.

#### What is proved after every recoverable rejection

Driven end-to-end through the existing NR6/NR7 blocked fixtures, for **each** of the four
reachable `SchedulerError` reasons:

* the task is `Blocked` on the **exact original recv cap** (compared as
  `WaitReason::EndpointReceive(cap)`, not merely "some Blocked");
* its exact waiter is restored **once**;
* it is neither queued nor current on any CPU;
* no success object, retirement marker or IPI exists — structurally, since both bind through an
  `Enqueued` let-else and the drain's IPI and marker sit inside `if let Ok(success)`;
* no reply cap, record or reverse-link leak — for NR6 proved by re-running the *same* transaction
  to success; for NR7 by the restored authority retrying, succeeding **exactly once**, and a
  duplicate remaining rejected, with `live_server_reply_link_count_split_read() == 1`.

#### Live verification of the layout change

Embedding the table changes production `IpcSubsystem` layout, so a live run is required rather
than optional. `scripts/qemu-x86_64-core-smoke.sh` (`-smp 1`) boots clean on the new layout: all
six service entries present exactly once, every `UNLOCK_GRADUATED_*` marker present, and the
WA1-GATE seals re-emitted unchanged from the live kernel —

```text
IPC_DIRECT_PRODUCTION_DISABLED_SEAL production_enabled=0 ordinary_nr6_direct=0 \
    ordinary_nr7_direct=0 proof_nr6_available=1 proof_nr7_available=1 result=ok
IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL_SKIPPED reason=production_default_disabled census_ok=1 result=ok
```

The x86_64 and RISC-V direct **proof** builds still compile unchanged; neither gains a cell. A
hosted test additionally asserts a freshly booted kernel holds **zero** ownership claims, which is
what helper-only means at runtime.

#### Mutation results

Three mutations, each caught:

| Mutation | Caught by |
|---|---|
| reconciliation replaced by a constant `Removed` (i.e. no atomic withdrawal) | `the_membership_reconciliation_shares_the_detecting_acquisition`, `already_queued_distinguishes_exactly_one_current_and_duplicate`, `no_blocked_task_ever_holds_queued_or_current_membership` |
| replier identity guard dropped from the authority restore | `the_reply_authority_restore_is_identity_and_generation_exact` |
| reverse-link re-registration dropped | initially **structural only** — a behavioural link-count assertion was added, and it now fails too |


### 6.1.28 Three rejection-safety defects — repaired

Review of §6.1.27 found three. All closed here. No production predicate, no `wake_only` policy,
no affinity, no SBI/IPI, no AArch64, no ServerDies, no 199E, no RISC-V link-1 work.
**RISC-V status recomputes unchanged**: link 1 **ABSENT**; links 2, 3, 7, 9 present; 4, 5, 6, 8,
10 absent; `RISCV_REMOTE_WAKE` = **D**; `RISCV_199D_READINESS` = **`case_b`**; coordinate 23
**OPEN**; ledger **39 / 7 / 46**; **no new live cell**.

#### 1. Membership detection moved before user-visible mutation

§6.1.27's preflight was placed too late. Traced exactly:

| direction | first userspace-observable mutation | old preflight | new |
|---|---|---|---|
| NR6 | (5) record reserved → visible to another transaction; (6)/(7) provisional cap in the **server's own cnode**; (8) copy into the server's user memory | (9c), after all three | **(4a)**, before all three |
| NR7 | (3) record `Available → Reserved`; (4) copy into the caller's user memory | (5c), after both | **(2b)**, before both |

A receiver reported `RefusedCurrent` may already be executing and may already have read those
bytes, so a check after them cannot support retry or authority restoration. The new check runs
before any user copy, any provisional capability in the receiver's cnode, any record state
exposed to another transaction, any waiter claim and any TCB mutation.

A legitimate `Blocked` receiver holding a committed waiter cannot acquire scheduler membership —
nothing can wake it while both are true — so an early positive result is an **invariant
violation**, not a retryable `WouldBlock`. It performs no mutation, **discards** the claimed
acknowledgement rather than re-arming it, returns the typed
`ReceiverMembershipViolation`, and claims nothing about the receiver being restored or unplaced.

The post-copy defence remains for genuine invariant violations, classified by the
same-acquisition `WithdrawOutcome`: `Removed` → rollback may proceed; `RefusedCurrent` →
publication may have been observed, never restore; `RefusedDuplicate` / `NotQueued` /
`InvalidCpu` → fail closed. And **no post-copy membership detection returns retryable
authority**: NR6 settles the lease only when `reconciled.is_none()`, NR7 restores the authority
only when `reconciled.is_none()` — so even a cleanly-`Removed` collision found after the copy is
terminal.

`direct_server_exact_still_blocked` and `direct_caller_exact_still_blocked` now also require the
absence of scheduler membership: `Blocked` plus an intact waiter is **not** sufficient when the
task is queued or current.

#### 2. The NR7 authority restore is all-or-nothing

The old version published `Consumed → Available` and only afterwards attempted registration,
which permits `Available`-without-link — an invokable reply with no teardown-visible link.

Replaced by one composed transaction. The task lock (rank 2) is taken first and held across the
whole operation; the ipc lock (rank 3) is nested inside it — ascending rank order, so the
discipline is preserved. Under that single hold: **(1)** locate the exact replier incarnation and
validate its link slot free (or already exactly ours) and its status live, **writing nothing**;
**(2)** at rank 3 validate the record (exact index, exact generation, `Consumed`, bound to this
exact replier) and flip it; **(3)** install the link through the shared
`install_server_reply_link` decision, which also stamps the leak accounting.

Step 1 makes step 3 unreachable, but the revert is implemented anyway and **exercised**: a
`#[cfg(test)]`-only fault hook forces the install to fail after the flip, and
`a_forced_link_install_failure_leaves_the_record_consumed` proves the record is reverted. Only
two outcomes are observable: **A** record `Available` and the exact link installed, or **B**
record `Consumed` and no newly installed link.

Five failure cases each proved to leave outcome B, with the live link count unchanged and no
second reply invokable: occupied link slot, changed replier incarnation, recycled generation,
already-`Available` record, `Cancelled` record.

#### 3. The hidden shared-region side effect is gone

§6.1.27 put the `AlreadyQueued` reconciliation in the seam that the shared-region finalizer also
calls, so that caller silently withdrew a pre-existing scheduler entry it had no rollback for.

**Option A** was taken — a separate seam, not a flag:

* `sr_enqueue_committed_receiver_split` — generic, **never** reconciles (`reconciled: None`);
* `sr_enqueue_committed_receiver_reconciled_split` — direct-IPC only, used by exactly the two
  transactions.

The shared-region finalizer cannot select the reconciling one because it calls the other
function; a guard pins that it names neither `reconciled_split` nor `withdraw_queued_tid`, and
that the reconciling seam has exactly two call sites.

Its rejection contract is repaired too: it no longer returns `Some(true)` after a refusal. On the
four never-touched-a-queue reasons it restores its own receiver (`Runnable → Blocked` on the
exact recv cap, waiter reinstalled) and reports `None`. On an unreconciled `AlreadyQueued` it
fails closed with **zero mutation** — it does not force `Blocked` on top of live membership and
does not touch the queue entry. Behavioural tests cover `WakeOnly`, `QueueFull`, and
`AlreadyQueued` as exactly-once, current and duplicate, each proving the pre-existing membership
is untouched.


### 6.1.29 Waiter-ownership exclusivity — HARD-STOP; Part B delivered

Three items were requested. **Part B is delivered.** **Parts A and C are hard-stopped** on the
same finding, and the audit that establishes it is executable and pinned
(`stage199d_waiter_ownership_exclusivity_audit`).

**`WAITER_OWNERSHIP_EXCLUSIVE=no`.**

Status unchanged: link 1 **ABSENT**; links 2, 3, 7, 9 present; 4, 5, 6, 8, 10 absent;
`RISCV_REMOTE_WAKE` = **D**; `RISCV_199D_READINESS` = **`case_b`**; coordinate 23 **OPEN**;
ledger **39 / 7 / 46**; **no new live cell**.

> **Read with §6.1.30.** This section was written while the x86 direct production default was
> still ON. Stage 199D-WA1-GATE subsequently disabled it — the **production default is OFF** on
> every architecture, admission and acknowledgement publication both require an explicit
> proof/oracle selector, and `AlreadyQueued` + `Removed` is terminal on every freestanding
> runtime build. Where the two sections touch the same contract, **§6.1.30 is operative**; the
> statements below have been corrected in place rather than left to be overridden silently.

#### A/C — the hard-stop

Both parts rest on the same premise: that claiming the exact generation-bearing endpoint waiter
*before* any user-visible mutation gives the transaction **exclusive** ownership of the receiver,
so nothing else can wake it between the claim and the commit. The instruction was explicit —
audit every non-endpoint wake owner, and hard-stop if any can legitimately wake this exact
receiver without invalidating or arbitrating against the owned claim.

Six owners were enumerated and classified from named source seams:

| Owner | Reaches the receiver via | Arbitrates against an owned claim? |
|---|---|---|
| endpoint send delivering to a blocked receiver | `take_endpoint_waiter` | **yes** — through the waiter table |
| the direct NR6/NR7 transactions | `sr_claim_endpoint_waiter_split` | **yes** — same table, one winner |
| server-death completion | `try_claim_peer_death_terminal` → revalidate caller + endpoint generation + blocked-recv generation → waiter claim | **yes** — terminal *and* waiter |
| reply-receive timeout (token-bearing) | `reply_terminal_ownership` | **yes** — terminal *and* waiter |
| **ordinary IPC timeout scan** | `tcb.ipc_timeout_deadline`, by TCB scan | **NO** |
| **notification signal wake** | `notification_waiters[i]`, by TID | **NO** |

The last two break exclusivity, and they break it *mechanically*, not incidentally:

* **The ordinary timeout scan wakes before it invalidates.** Phase 1 (rank 2) walks every TCB and
  sets `Runnable` for any `Blocked(WaitReason::EndpointReceive(_))` whose deadline expired. Phase 2
  (rank 3) clears the waiter slots **afterwards**. Because the wake strictly precedes the waiter
  invalidation, an owned claim cannot make it lose — there is no point at which the scan consults
  the waiter table before waking. Pinned by
  `the_timeout_scan_wakes_before_it_clears_the_waiter`.
* **The notification signal wake never consults the endpoint waiter at all.** It takes a TID out
  of `notification_waiters`, and its only guard is `matches!(tcb.status, Blocked(_))` — true for
  our receiver right up to commit. `endpoint_waiters` is never read. Pinned by
  `the_notification_wake_never_consults_the_endpoint_waiter`. The code's own comment documents
  that a snapshotted notification waiter can race a task woken by another route, so the staleness
  this depends on is an acknowledged, handled condition — not a hypothetical.

Ordinary recv/send deadlines are armed **independently** of `reply_timeout_token`, so
`terminal_arbitrated` — which gates direct NR7 eligibility — does not exclude them. The ordinary
timeout race with a direct publication is therefore **production-reachable**, not merely a
mechanism-level concern. The seven-site assignment evidence is in §6.1.30.

So the reorder is **not performed**. NR6 keeps its single claim at step (9) and NR7 at step (5);
there is still exactly one claim per transaction (pinned). The pre-mutation membership checks from
§6.1.28 remain — they are TOCTOU preflights, correctly described as such, and they are strictly
better than nothing while being no substitute for ownership.

**Part C is hard-stopped for the same reason.** The shared-region publication lease must claim the
waiter before the first receiver-visible cap mint, mapping or metadata copy, and then rely on that
claim to guarantee the receiver cannot run while resources are being published. That guarantee is
exactly what this audit refutes. Building the lease anyway would encode the same false exclusivity
into a third subsystem, and the instruction's own escape applies: *"Hard-stop and document the
missing terminal owner if the current case cannot be represented without revoking resources
underneath a running receiver."* The missing terminal owner is a **waiter-claim-aware wake
arbitration** that the ordinary timeout scan and the notification wake both honour.

**The contract that must be split first.** Either (1) reorder the ordinary timeout scan to
invalidate the waiter *before* waking, and give the notification wake a waiter-claim check, so
both lose to an owned claim; or (2) introduce a per-task wake-arbitration token that every wake
owner must claim, of which the endpoint waiter becomes one holder. Route 1 is smaller and is the
recommended next increment; both are production wake-path changes with their own live seals, and
neither belongs in a rejection-safety repair.

#### B — the rollback algebra for same-acquisition `Removed` (hosted-test evidence only)

§6.1.28's rule that every `reconciled.is_some()` is terminal was over-broad **as an algebraic
statement**, and §6.1.29 corrected the algebra. What `WithdrawOutcome::Removed` actually proves is
narrower than that correction originally claimed:

> `Removed` proves that **exactly one queued entry was withdrawn under the detecting scheduler
> acquisition**, and that the task was **not `current` at that acquisition**. It does **not**
> prove the task never ran, and it does not prove the task never observed an earlier publication.

Those two are different facts, and only the first is established. While waiter ownership is
non-exclusive another wake owner could have dispatched the task and re-queued it, leaving exactly
one entry and a non-`current` task at the moment we look.

**So the split is:**

| build | `AlreadyQueued` + `Removed` |
|---|---|
| hosted `#[cfg(test)]` | recoverable — the rollback algebra is exercised end-to-end |
| **every freestanding runtime build**, proof/oracle kernels included | **terminal**: restores neither the acknowledgement nor NR7 reply authority, and never returns the retryable variant |

`ReceiverEnqueue::rejection_is_runtime_recoverable()` is the predicate that enforces it
(§6.1.30 §3). The four reasons that provably fail **before touching a runqueue** —
`InvalidCpu`, `CpuOffline`, `WakeOnly`, `QueueFull` — keep their existing policy in every build.
Terminal in every build: `RefusedCurrent`, `RefusedDuplicate`, `NotQueued`, and an `InvalidCpu`
withdrawal outcome.

##### Hosted test-only evidence

Everything below is `#[cfg(test)]` evidence about the **rollback algebra**, not a description of
production behaviour. Because §6.1.28's pre-mutation check makes an ordinary post-copy
`AlreadyQueued` unreachable, the path is driven by a `#[cfg(test)]`-only hook that injects
membership immediately before the final enqueue (`1` = one queued entry → `Removed`;
`2` = dispatched → `RefusedCurrent`). Through the real transactions:

* **NR6 (hosted test only)** — `EnqueueRejected(AlreadyQueued)`, server `Blocked` on the exact
  original recv cap, exact waiter restored once, zero membership, lease restored, and the same
  transaction retried successfully.
* **NR7 (hosted test only)** — `EnqueueRejected(AlreadyQueued)`, exact caller `Blocked` on the
  exact recv cap, exact waiter restored once, record `Available` **at the same generation**,
  exact replier reverse link present (live link count 1), acknowledgement restored, the same
  reply retried successfully, and a duplicate still rejected.
* **NR6 `RefusedCurrent`** — `EnqueueRejectedUnreconciled(RefusedCurrent)`, lease discarded, no
  restoration claim. This one holds in **every** build.

On a freestanding runtime build neither retry above occurs: the rejection is terminal before it
can restore anything. §6.1.30 §3 is the operative contract; this section does not override it.

The accepted §6.1.28 composed record + reverse-link restore is preserved unchanged.


### 6.1.30 WA1-GATE — the x86 direct production default is OFF

Predicate, rejection policy, evidence and ledger only. No timeout processing, notification wake,
waiter representation, `WaitReason`, endpoint-waiter claiming, shared-region publication, RISC-V
link 1, SBI/IPI, affinity, `wake_only`, ServerDies or 199E work.

#### 1. The reachability record, corrected

§6.1.29 argued the ordinary timeout mechanism was unreachable for the direct-eligible population.
**That is retracted.** The argument rested on a grep for `ipc_timeout_deadline = Some(...)`, which
found exactly one site — the reply-receive timeout, which also arms `reply_timeout_token` under an
open terminal cell. A complete audit of `ipc_timeout_deadline\s*=` finds **seven** assignments,
of which three arm an ordinary deadline by assigning a variable:

| site | wait reason set alongside | reply token? |
|---|---|---|
| `ipc_state.rs:2011` `= Some(deadline_tick)` | reply-receive (terminal-arbitrated) | **yes** |
| `ipc_state.rs:3110` `= deadline` | `Blocked(EndpointReceive(plan.recv_cap))` in `recv_block_phase_b_task` | no |
| `ipc_state.rs:3412` `= deadline` | `Blocked(EndpointSend(send_cap))` | no |
| `ipc_state.rs:6441` `= deadline` | `Blocked(EndpointReceive(recv_cap))`, queued-recv block | no |
| `322`, `2968`, `3588` | clears (`= None`) | — |

**Corrected result.** Ordinary recv/send deadlines exist **independently** of
`reply_timeout_token`, so `terminal_arbitrated` — which gates direct NR7 eligibility — does not
exclude them. `process_ipc_timeout_deadlines` can therefore genuinely race an endpoint-blocked
receiver **during** a direct NR6/NR7 publication: it wakes at task rank before invalidating the
waiter at ipc rank, so it never consults the claim. `WAITER_OWNERSHIP_EXCLUSIVE` remains **no**,
and this is a **reachable production safety issue**, not a mechanism-level concern.

`every_ipc_timeout_deadline_assignment_site_is_enumerated` pins the complete list, so the
`= Some` error cannot recur.

#### 2. The gate

`ipccall_direct_production_enabled()` returns `false` on **every** architecture. Its body is
exactly `false` — no `target_arch`, no `cfg!`, no `||`, no atomic load — so no architecture branch
or boot selector can silently restore it. `ipccall_direct_admission_enabled()` is unchanged in
form (`production || proof`); only its production term went false, which makes admission exactly
the proof gate. Every explicit selector survives verbatim: `ipccall_direct_proof_enabled`, the
three per-arch oracle selectors and the umbrella `ipccall_direct_oracle_enabled`.

Driven behaviourally: with the proof selector clear, admission **and** publication are both
false — ordinary NR6/NR7 reach neither the direct transaction nor the blocked-waiter
acknowledgement, and fall back to the accepted legacy path. With it set, both are true.

#### 3. `AlreadyQueued + Removed` fails closed

`Removed` proves only that one queued entry was removed under the detecting scheduler
acquisition. It does **not** prove the receiver never ran, nor that it never observed an earlier
publication, while waiter ownership is non-exclusive. `rejection_is_runtime_recoverable()`
therefore makes it recoverable only under `cfg!(test)`; every freestanding runtime build —
including the explicit proof/oracle kernels — takes the terminal path, restoring no
acknowledgement, no NR7 reply authority and never returning the retryable variant. The four
reasons that provably fail before touching a runqueue keep their existing policy unchanged.

#### 4. Evidence, not re-labelled

The `0b5ec254` seal remains valid **historical** evidence that the x86 production default once
ran NR6 and NR7 off-lock. It is not evidence about the current configuration, and it is **not**
re-emitted with changed semantics. A distinct current-state seal is added beside it, computed
from the same authoritative per-direction counters (`REQUEST.completed` / `REPLY.completed`) —
never inferred from absent user logs:

```text
IPC_DIRECT_PRODUCTION_DISABLED_SEAL production_enabled=0 ordinary_nr6_direct=0 \
    ordinary_nr7_direct=0 proof_nr6_available=1 proof_nr7_available=1 result=ok
```

#### 5. Ledger: 39 / 7 / 46

Exactly one cell moves. The ledger records the x86 NR6+NR7 production-default increment as **one
combined cell**, not two, so current production goes 40 → **39** and non-production/mechanism
evidence goes 6 → **7**. The historical total is **46**, unchanged — nothing is retracted and **no
new live cell is earned**.

The seventh non-production cell is described accurately: originally earned **under the x86_64
production default** at `0b5ec254`, retained as historical mechanism/production evidence, and no
longer a claim about the current production predicate. It was **not** originally earned under a
proof knob.

#### Status

* ordinary timeout reachability correction — **accepted**
* `WAITER_OWNERSHIP_EXCLUSIVE` — **no**
* waiter-claim-aware timeout arbitration — **not implemented**
* generation-bearing notification arbitration — **not implemented**
* x86 direct production default — **OFF**
* explicit proof/oracle direct mechanism — **preserved**
* current ledger — **39 / 7 / 46**
* canonical 199D — **OPEN**
* RISC-V links/status — unchanged (link 1 ABSENT; 2, 3, 7, 9 present; 4, 5, 6, 8, 10 absent;
  `RISCV_REMOTE_WAKE=D`; `RISCV_199D_READINESS=case_b`; coordinate 23 OPEN)
* **no new live cell**

---

### 6.1.31 WA2A — the generation-bearing waiter-ownership primitive (helper-only)

> **Read with §6.1.32.** WA2A-R1 replaced this section's primitive (associative 64-slot table,
> transparent token, wrapping generation, `src/kernel/waiter_ownership.rs`) with an
> endpoint-indexed one owned by `IpcSubsystem`, and narrowed its census claim. Where the two
> sections touch the same contract, **§6.1.32 is operative**; §6.1.31 records what WA2A shipped
> and why it was insufficient.

An ownership-model increment only. No production call site, no transaction reorder, no timeout,
notification, shared-region, RISC-V, SBI/IPI, affinity, `wake_only`, ServerDies or 199E change,
and no change to the production predicate. §6.1.30 remains operative on every contract it states.

#### 1. The waiter-primitive callsite census

> **Relabelled at WA2A-R1.** This table is a **waiter-primitive callsite census**, not an
> exhaustive wake-owner census. Its collection method — grepping the four waiter primitives —
> can only find paths that touch a waiter, so by construction it cannot see a path that wakes a
> blocked receiver without touching one. §6.1.32 runs the independent census that can, finds
> seven more owners. §6.1.32 D set `WAITER_OWNER_CENSUS_COMPLETE` to `no`; §6.1.34 resolves the
> remaining twelve rows and raises it to **yes**.

Every production path that calls one of the four waiter primitives (`set_endpoint_waiter`,
`take_endpoint_waiter`, `clear_endpoint_waiter_if_identity`,
`clear_endpoint_waiters_for_identity`), mapped to its enclosing function:

| # | function | lock domains | waiter identity | endpoint generation | consults waiter? |
|---|---|---|---|---|---|
| 1 | `publish_recv_waiter_live` | ipc(3) | exact `{tid,asid}` | yes (slot) | installs |
| 2 | `try_publish_recv_waiter_audit_only` | ipc(3) | exact | yes | installs |
| 3 | `sr_claim_endpoint_waiter_split` | ipc(3) | exact | **yes, compared** | claims exactly once |
| 4 | `sr_restore_endpoint_waiter_split` | task(2) probe → ipc(3) | exact | yes | restores exact identity |
| 5 | `ipc_try_send_to_plain_receiver_endpoint_only` | ipc(3) | exact | yes | clears iff identity matches |
| 6 | `ipc_try_send_sync_endpoint_only` | ipc(3) | exact | yes | clears iff identity matches |
| 7 | `ipc_clear_plain_receiver_waiter_only` | ipc(3) | exact | yes | clears iff identity matches |
| 8 | `wake_waiter_for_endpoint` | ipc(3) → task(2) → sched(1) | index only | slot | takes unconditionally |
| 9 | `ipc_reply` | broad | index only | slot | takes unconditionally |
| 10 | `ctx_finalize_and_wake` (shared region) | ipc(3) | index only | slot | takes unconditionally |
| 11 | `clear_ipc_waiters_for_tid` (teardown) | ipc(3) | identity sweep | — | clears by identity |
| 12 | **`process_ipc_timeout_deadlines`** | task(2) **then** ipc(3) | identity sweep | — | **NO — wakes at task rank first** |
| 13 | **notification signal wake** | ipc(3) → task(2) → sched(1) | TID only | — | **NO — different table** |
| 14 | server-death completion | terminal → ipc(3) → task(2) | exact + blocked-recv gen | yes | claims terminal *and* waiter |
| 15 | reply-receive timeout | terminal → ipc(3) → task(2) | exact + blocked-recv gen | yes | claims terminal *and* waiter |

Rows **12** and **13** are the two exclusivity breaks named in §6.1.29/§6.1.30 — the same two
that keep `WAITER_OWNERSHIP_EXCLUSIVE=no`. Rows **8**, **9** and **10** take by index with no
identity compare, so they cannot distinguish a replacement waiter from the one they meant. The
census lives in `doc/` and in the module doc of `src/kernel/boot/waiter_ownership.rs`;
`the_already_found_facts_stay_explicit` pins that every row, both breaks and the three
index-only removers survive the relabelling.

#### 2. The primitive

`WaiterOwnershipTable` is a bounded (`WAITER_OWNERSHIP_SLOTS = 64`), allocation-free typed state
machine. Its key is exact in **four** dimensions where the waiter table is exact in two:

* endpoint index **and** endpoint generation,
* waiter `tid` **and** `asid` (via the existing `ReceiverWaiterIdentity`),
* the task's blocked-receive generation.

A recycled endpoint slot, a reused numeric TID under a new ASID, and a task that unblocked and
reblocked are therefore three distinct keys, and none can inherit another's claim. State is
`Available → Claimed{owner, claim_generation} → Consumed | Cancelled`, never a bool; owners are
the typed `DirectRequest | DirectReply | OrdinaryTimeout | LegacyDelivery | Notification |
Teardown`. **Naming an owner does not wire that path.**

`claim()` returns an owned, `Copy` `WaiterClaimToken`. Restoration (`consume`, `restore`,
`cancel`) validates the full key **and** the owner **and** the `claim_generation`, so a token
retained across a claim/cancel/re-claim cycle is rejected — including when the *same* owner
re-claims, which is the case a naive owner-only check would miss.

#### 3. Lock discipline

The module acquires **nothing**. It is a pure state machine over owned data borrowed as
`&mut WaiterOwnershipTable`, so the caller supplies the rank-3 ipc guard and the primitive
structurally cannot nest task(2) or scheduler(1) beneath it. The token is `Copy` and outlives the
guard. `the_primitive_touches_no_other_subsystem_and_takes_no_lock` pins that the source contains
no lock acquisition and no cross-subsystem import.

#### 4. Mutation results

Five mutations were applied to the real primitive and the hosted suite re-run:

| # | mutation | caught? |
|---|---|---|
| M1 | drop the owner comparison in `validate` | yes — 3 tests fail |
| M2 | drop the `claim_generation` comparison | **initially NO** |
| M3 | drop endpoint generation from the key | yes |
| M4 | drop ASID from the key | yes |
| M5 | drop the blocked-wait generation from the key | yes |

M2 survived because the existing stale-token test re-claimed under a *different* owner, so the
owner check masked the missing generation check. That is a real gap in the test, not in the
primitive: `a_stale_token_is_rejected_even_when_the_same_owner_reclaims` was added, and M2 now
fails. The gap is recorded rather than quietly repaired.

#### 5. Why no QEMU run

The precondition is mechanical, not asserted. Three files change: `src/kernel/mod.rs` (one module
declaration), `src/kernel/boot/tests.rs` (`#[cfg(test)]`-gated in its entirety) and the new
`src/kernel/waiter_ownership.rs`. Building the freestanding `x86_64-yarm-none` kernel at the base
commit and at this commit and diffing the defined-symbol sets of `libyarm.rlib` gives:

```text
symbols removed: 0
symbols changed: 0
symbols added:   2   (kernel::waiter_ownership::WaiterOwnershipTable::{new, Default::default})
```

Both added symbols are constructors with **zero callers anywhere in the tree**. No existing
symbol was added, removed or renamed, so no production runtime path changed and there is nothing
new for a live run to observe. `the_primitive_has_no_production_caller` walks the source tree and
enforces the zero-caller property going forward, with a non-vacuity assertion so it cannot pass
by finding nothing.

#### Status

* `WAITER_OWNERSHIP_EXCLUSIVE` — **no** (unchanged; rows 12 and 13 still break it)
* waiter-claim-aware timeout arbitration — **not implemented**
* generation-bearing notification arbitration — **not implemented**
* NR6/NR7 waiter claim position — **unchanged** (single late claim, step 9 / step 5)
* x86 direct production default — **OFF** on every architecture
* current ledger — **39 / 7 / 46** (no cell moves)
* canonical 199D — **OPEN**
* RISC-V links/status — unchanged (link 1 ABSENT; 2, 3, 7, 9 present; 4, 5, 6, 8, 10 absent;
  `RISCV_REMOTE_WAKE=D`; `RISCV_199D_READINESS=case_b`; coordinate 23 OPEN)
* **no new live cell**

---

### 6.1.32 WA2A-R1 — repairing the ownership foundation

> **Read with §6.1.33.** WA2A-R2 replaced this section's slot model — `claim` could install a key
> over a *terminal* one, which accepted a delayed request for an older incarnation — with an
> explicitly armed current incarnation, made the view truthful, and corrected the encapsulation
> claim in §B below. Where the two sections touch the same contract, **§6.1.33 is operative**.

Four repairs to §6.1.31, and nothing else: no NR6/NR7, timeout, notification, legacy-delivery,
shared-region or teardown wiring; neither late waiter claim moved; no production predicate,
scheduler policy, RISC-V link, ServerDies path, canonical 199E path or live-cell change. §6.1.30
remains operative on every contract it states.

#### A. The capacity leak, and the structural bound that replaces it

The WA2A table was **associative**: 64 slots, matched on the full incarnation key, retaining
`Available`, `Consumed` and `Cancelled` keys for incarnations that were long finished. Because a
key carries the blocked-wait generation, 64 sequential *completed* waits — one task, one endpoint,
blocking and unblocking 64 times — exhausted it with **zero live claims**. That is a leak in
lifetime, not in size, and no amount of extra slots fixes it.

The table is now **endpoint-indexed**: exactly one slot per endpoint index, with

```rust
pub(crate) const WAITER_OWNERSHIP_SLOTS: usize = ENDPOINT_WAITER_SLOTS;
const _: () = assert!(WAITER_OWNERSHIP_SLOTS == ENDPOINT_WAITER_SLOTS);
```

— derived, never a second numeric literal, and pinned at compile time exactly as
`DIRECT_ACK_STORE_CAPACITY` is. The structural argument is the same one
`crate::kernel::direct_ack_store` makes: at most one endpoint receive-waiter can exist per
endpoint index, so at most one ownership claim can either. A finished incarnation now occupies its
slot only until the **next** incarnation of that endpoint index claims it.

Per-index semantics, all typed and fail-closed:

| state | claim with the exact key | claim with a different incarnation | settle with an exact live token |
|---|---|---|---|
| `Vacant` | claim | claim | `NoSuchClaim` |
| `Claimed` | `AlreadyClaimed{by}` | `AlreadyClaimed{by}` | consume / restore / cancel |
| `Consumed{key}` | `Consumed` | **replace** with a claim | `NotClaimed{Consumed}` |
| `Cancelled{key}` | `Cancelled` | **replace** with a claim | `NotClaimed{Cancelled}` |

An index `>= ENDPOINT_WAITER_SLOTS` is a typed `EndpointIndexOutOfRange`, never a wrap or a panic.
A **live** claim is never evicted — not by a foreign incarnation, not by a later one, not by the
same owner. `restore` returns the slot to `Vacant` rather than to a key-bearing state, so nothing
is held against a future incarnation. A token for an evicted old key gets `NoSuchClaim` and
mutates nothing. `CapacityExhausted` is gone: an endpoint-indexed table has no such mode, and
`the_capacity_is_derived_from_the_endpoint_bound_not_duplicated` pins that it cannot return.

Nine hosted tests cover the required cases, including three that run **10 001** cycles each —
claim/restore, claim/consume/new-incarnation and claim/cancel/new-incarnation — over changing wait
generations without exhausting anything, and one that holds `ENDPOINT_WAITER_SLOTS` simultaneous
live claims.

#### B. Rank-3 ownership by construction

The table is no longer a free-standing type a caller could hold. It is a **private field of
`IpcSubsystem`** (`waiter_ownership_stores = 1`), indexed identically to `endpoint_waiters`, so
reaching it at all requires the ipc rank-3 guard the caller already holds. The module lives under
`src/kernel/boot/`, and every raw method on the table is **module-private**, so the typed
`IpcSubsystem::waiter_ownership_*` methods are the only way to *operate* it.

The field's visibility is `pub(in crate::kernel::boot)`, which is the tightest Rust can express
here: `pub(in …)` requires an *ancestor* module of the declaration, and `boot` is the nearest
ancestor shared by `defs` (which declares the field) and the ownership module (which must reach
it).

> **Corrected at WA2A-R2.** This section originally called a boot-domain `&mut
> WaiterOwnershipTable` **inert**. That was an overclaim: a boot sibling cannot call a method on
> the table, but it could still replace the whole thing by assignment, `mem::replace`/`swap` or a
> raw pointer write. The accurate description is **rank-3 co-location plus source-guarded
> encapsulation, not complete type-system-enforced inertness** — see §6.1.33 D.

Embedding the field changed `IpcSubsystem`'s layout, so the single initializer in
`bootstrap_state.rs` was updated explicitly with `WaiterOwnershipTable::vacant()` — a `const fn`,
matching `TerminalCell::vacant()` / `DeadlineTokenCell::vacant()`. No `unsafe`, no zero
initialization. It is the **only** construction site in the tree.

#### C. An opaque, generation-safe token

`WaiterClaimToken`'s fields are private to the module, so no struct literal anywhere else in the
crate can forge one — only a successful claim mints a token, at exactly one site. The read-only
accessors are the three facts a future owner genuinely needs (`owner()`, `endpoint_index()`,
`waiter()`); the claim generation is **not** among them, is not carried by the public
`WaiterOwnershipView`, and is not reported by `SettleError::StaleClaimGeneration`. Test
introspection and the two forgery helpers are `#[cfg(test)]`.

`wrapping_add` is gone. Generations start at 1 and advance by `checked_add(1)`; at saturation the
claim fails with a typed `ClaimGenerationExhausted`, leaving the slot **and** the counter
untouched, so no ancient token can ever be made valid again and neither zero nor a wrapped value
is issuable. The last usable generation is still handed out before the table closes.

#### D. The census: an independent pass, and an honest narrowing

The §6.1.31 table is relabelled a **waiter-primitive callsite census**. Its collection method
grepped the four waiter primitives, so by construction it could only find paths that touch a
waiter — and the interesting owners are exactly the ones that do not.

The independent pass starts from task status instead. In this kernel `status` is a plain field of
`ThreadControlBlock`, and a mechanical sweep of production source establishes that **no other
writer exists**: no `&mut …status` alias, no whole-TCB overwrite, no `mem::replace`/`swap`, and no
production path that removes a TCB from the array (the single write into it,
`task_policy_state.rs`, targets a slot already proven `is_none()`). So the set of paths that can
move a task out of `Blocked` is exactly the set of status-assignment sites. There are **37**,
across eight files, and `every_production_task_status_assignment_site_is_enumerated` pins the
per-file counts so a new one cannot appear unclassified.

Classified:

| verdict | n | sites |
|---|---|---|
| **CAN act on `Blocked(EndpointReceive)`** | 12 | below |
| **CANNOT**, with an exact source guard | 4 | `futex_wake_inner` and its split twin (`!= Blocked(Futex(addr))` → `continue`); `wake_joiners_for` (`!= Blocked(Join(t))` → `continue`); AP registration (`task_status(tid).is_some()` → `continue`, so the TCB is brand new) |
| transitions *into* `Blocked` | 7 | the three endpoint-block sites, two futex blocks, the send block, the join block |
| fresh-TCB constructor | 1 | `ThreadControlBlock::new` |
| non-production | 1 | `set_task_status_for_test` (`cfg(any(test, hosted-dev))`) |
| **UNPROVEN** | 12 | spawn/dispatch/yield/fault sites that assign a status with **no guard on the previous one** |

The twelve CAN owners, with what they actually check:

| owner | guard | identity | consults waiter? |
|---|---|---|---|
| blocked-recv completion (`ipc_state.rs:414`) | terminal claim upstream | exact + blocked-recv gen | yes |
| **`wake_tid_to_runnable`** | `Blocked(_)` | **TID only** | **no** |
| `process_ipc_timeout_deadlines` | `Blocked(EndpointReceive/Send)` | identity sweep, **after** the wake | **no** |
| notification signal wake | `Blocked(_)` | **TID only** | **no — different table** |
| **`wake_destroyed_notification_waiter`** | `Blocked(_)` | **TID only** | **no** |
| **`sr_wake_receiver_split`** | `Blocked(_)` | **TID only** | **no** |
| `sr_commit_blocked_receiver_split` | `Blocked(EndpointReceive(_))` | exact | yes, compared |
| **`apply_cross_cpu_wake_task`** | `Blocked(_)` | **TID only** | **no** |
| **`exit_task`** | **none** | TID only | no |
| **restart resume** (`restart_state.rs:311`) | **none** | TID only | no |
| **`mark_task_dead`** | **none** | TID only | no |
| **`reap_faulted_task_noalloc_cleanup`** | **none** | TID only | no |

Seven of these (bold) are **new** — the callsite census could not see them, because none of them
touches a waiter primitive. `wake_tid_to_runnable` is the sharpest: it is a *generic* wake helper
that accepts any `Blocked(_)` task by numeric TID, and it is what `wake_waiter_for_endpoint` and
the split wake plan both call. `the_newly_found_unguarded_wake_owners_are_recorded` pins that each
one really is guarded only on `Blocked(_)` (or not at all) and consults no endpoint waiter.

> **Superseded by §6.1.34.** All twelve unproven rows below are now resolved — nine to CAN, three
> to CANNOT — and the verdict is `WAITER_OWNER_CENSUS_COMPLETE=yes`. The reasoning recorded here
> is why they were open, not the current state.

**`WAITER_OWNER_CENSUS_COMPLETE` was `no` at WA2A-R1.** The candidate *enumeration* is mechanical
and pinned. The per-site *negative* was not: the twelve UNPROVEN sites assign a status with no guard on the
previous one, so "it cannot act on `Blocked(EndpointReceive)`" rests on a dynamic invariant — the
task was just registered, or is `current`, or was just dequeued — that the source alone does not
establish. Rather than retain an unsupported exhaustive claim, the completeness flag is set to
`no`. Proving those twelve negatives was prerequisite work for any increment that wants to claim
`WAITER_OWNERSHIP_EXCLUSIVE=yes`; §6.1.34 does that proof.

The three facts already established stay explicit and are separately pinned: the ordinary timeout
is non-exclusive; the notification wake uses a separate waiter table; and
`wake_waiter_for_endpoint`, `ipc_reply` and the shared-region finalization remove by index with no
exact identity comparison.

#### Mutation results

Ten mutations were applied to the repaired primitive and the hosted suite re-run. All ten fail:

| # | mutation | caught by |
|---|---|---|
| M1 | drop the owner comparison in `validate` | 1 test |
| M2 | drop the claim-generation comparison | 1 test |
| M3 | drop the key comparison in `validate` | 1 test |
| M4 | key equality ignores `endpoint_generation` | 2 tests |
| M5 | key equality ignores the waiter ASID | 2 tests |
| M6 | key equality ignores the blocked-wait generation | 4 tests |
| M7 | `wrapping_add` instead of `checked_add` | 2 tests |
| M8 | evict a live claim for a new incarnation | 1 test |
| M9 | `restore` retains the old key instead of `Vacant` | 5 tests |
| M10 | out-of-range endpoint index wraps instead of failing closed | 1 test |

M2 is the one that survived in WA2A (the stale-token test re-claimed under a different owner, so
the owner check masked it); the test added there still catches it here. M9 is the WA2A leak
itself, now caught rather than shipped.

#### Status

* `WAITER_OWNERSHIP_EXCLUSIVE` — **no** (the break is now known to be *wider*, not narrower)
* `WAITER_OWNER_CENSUS_COMPLETE` — **no** (12 unproven negatives)
* waiter-claim-aware timeout arbitration — **not implemented**
* generation-bearing notification arbitration — **not implemented**
* NR6/NR7 waiter claim position — **unchanged** (single late claim)
* x86 direct production default — **OFF** on every architecture
* current ledger — **39 / 7 / 46** (no cell moves)
* canonical 199D — **OPEN**
* RISC-V links/status — unchanged (link 1 ABSENT; 2, 3, 7, 9 present; 4, 5, 6, 8, 10 absent;
  `RISCV_REMOTE_WAKE=D`; `RISCV_199D_READINESS=case_b`; coordinate 23 OPEN)
* **no new live cell**

---

### 6.1.33 WA2A-R2 — an authoritative current incarnation

Lifecycle, view and encapsulation-claim repairs only. Still **zero production callers**: no NR6,
NR7, timeout, notification, legacy-delivery, teardown, shared-region or RISC-V wiring; neither
late direct waiter claim moved; no predicate, scheduler policy, seal, ledger or live-cell change.

#### The defect

WA2A-R1's `claim` accepted any key that differed from a terminal one, on the reasoning that "a
different incarnation is taking over". A key states *which* incarnation, never *when*, so that
reasoning cannot distinguish a newer incarnation from an older delayed one:

```text
claim A → consume A        (slot = Consumed{A})
claim B → consume B        (slot = Consumed{B};  B replaced A because B ≠ A)
delayed claim A            → Ok(token, claim_generation = 3)     ← WRONG
```

Reproduced against `e3e5de91` before the repair: the delayed claim for the already-consumed older
incarnation A returned a fresh token. The primitive rejected stale **tokens** and accepted stale
**claim requests** — which is the more dangerous half, because a token is only as good as the
claim that minted it.

#### A. An explicitly armed current incarnation

`claim` no longer installs a key. The only way a key enters a slot is `arm_current`, which the
eventual authoritative waiter-publication path will call under the same ipc rank-3 acquisition
that installs the receive-waiter:

```text
  Vacant ──arm_current(k)──► Available{k} ──claim(k,owner)──► Claimed{k,owner,gen}
    ▲                            ▲                              │
    │                            └──────── restore(token) ──────┤
    │                                                           │
    └── retire_current(k) ◄── Consumed{k} / Cancelled{k} ◄── consume/cancel(token)
```

| operation | accepted from | refused, with no mutation |
|---|---|---|
| `arm_current(k)` | `Vacant` only | any occupied slot → `SlotOccupied{holding}`; out-of-range |
| `claim(k, owner)` | `Available` **holding exactly `k`** | `Vacant` → `NoCurrentWaiter`; a different incarnation → `NoSuchCurrentIncarnation{holding}`; same key already claimed → `AlreadyClaimed{by}`; terminal → `Consumed`/`Cancelled`; out-of-range; generation exhausted |
| `restore(token)` | `Claimed` | → `Available{k}`, **not** `Vacant` |
| `consume`/`cancel(token)` | `Claimed` | → `Consumed{k}` / `Cancelled{k}` |
| `retire_current(k)` | `Available`/`Consumed`/`Cancelled` **holding exactly `k`** | a live claim → `LiveClaim{by}`; a stale key → `NoSuchCurrentIncarnation{holding}`; `Vacant` → `NotArmed`; out-of-range |

`restore` returns to `Available`, not `Vacant`, because the waiter is still published — unarming
there would let an older delayed request arm the slot, reintroducing the same defect through the
rollback path.

**Bounded and leak-free, with an explicit obligation.** No historical-key store returns: a slot
names exactly one incarnation, and `retire_current` returns it to `Vacant`. What buys that is a
duty the wiring increment inherits and which this section states rather than hides — **a terminal
slot blocks its endpoint index until it is retired.** That is fail-closed (a stale incarnation can
never be claimed) but it is a liveness obligation: whatever clears the authoritative receive-waiter
must also retire the slot, under the same rank-3 acquisition. Three 10 001-cycle tests
(arm/claim/consume/retire, /cancel/, /restore/) assert `occupied_count() == 0` after every cycle.

#### B. Stale incarnations cannot move the slot backward

| test | proves |
|---|---|
| `a_delayed_claim_for_a_consumed_and_retired_incarnation_is_refused` | the exact reported sequence; **fails against `e3e5de91`** |
| `a_delayed_claim_for_a_cancelled_and_retired_incarnation_is_refused` | same via the cancel path |
| `an_older_incarnation_is_refused_in_every_identity_dimension` | old endpoint generation, old ASID, old wait generation |
| `a_stale_arm_or_retire_can_neither_erase_nor_replace_the_current_incarnation` | a late arm and a late retire both bounce off `Available`, `Claimed` and terminal slots |
| `a_live_claim_can_be_neither_armed_over_nor_retired_nor_evicted` | including `retire_current` of the *exact* live key → `LiveClaim{by}` |
| `restore_returns_the_exact_incarnation_to_available_not_to_vacant` | and an older request still cannot take it over afterwards |
| `a_stale_token_is_rejected_even_when_the_same_owner_reclaims` | the claim-generation check, unmasked by owner or key |
| three 10 001-cycle tests | no leak across complete lifecycles |
| `every_endpoint_slot_can_be_armed_and_claimed_simultaneously` | `ENDPOINT_WAITER_SLOTS` live at once, then fully unwound |

#### C. A truthful, fail-closed view

WA2A-R1's view reported `Vacant` for an out-of-range index **and** for a key different from the
one occupying the slot. Both are claims that `claim(key)` could succeed, and both were false. The
view now distinguishes:

| view | means | claim-eligible? |
|---|---|---|
| `EndpointIndexOutOfRange` | no such slot | no |
| `Vacant` | nothing armed | no — `NoCurrentWaiter` until armed |
| `Available` | armed for **this** incarnation, unclaimed | **yes — eligible** |
| `Claimed { owner }` | this incarnation is owned | no |
| `Consumed` / `Cancelled` | this incarnation is terminal | no |
| `ForeignIncarnation { holding }` | a **different** incarnation holds the slot | no |

> **Corrected at WA2B-CENSUS.** This section originally headed the third column "would `claim`
> succeed?" and answered `Available` → **yes**. That is not literally true: with the generation
> counter saturated, an `Available` slot rejects with `ClaimGenerationExhausted`. The exact
> contract is that `Available` means armed-and-unclaimed and is the **only slot state
> structurally eligible** for a claim — not that a claim from it succeeds. §6.1.34 A carries the
> repair.

No variant carries `claim_generation` or any counter state, and
`the_view_carries_no_claim_generation_anywhere` shows the view is identical across two different
live generations.

#### D. The structural claim, corrected (route 2)

§6.1.32 B said a boot-domain `&mut WaiterOwnershipTable` was **inert**. It is not. A boot sibling
cannot call a single method on the table — all of them are module-private — but it could still
replace the whole table by assignment, `mem::replace`/`swap` or a raw pointer write, because the
field and `vacant()` are visible within `crate::kernel::boot`.

Route 1 (making replacement unnameable) requires either moving the ownership module under `defs`
and threading a ~25-field `IpcSubsystem` constructor through the single initializer, or hiding the
field behind a lazily-initialized `Option` that is itself still assignable. Both are broad
construction churn for a property the guards already give, so **route 2 is taken and stated
plainly**: what the primitive has is **rank-3 co-location plus source-guarded encapsulation, not
complete type-system-enforced inertness.**

`no_boot_sibling_can_replace_or_borrow_the_ownership_table` walks the whole production tree and
rejects, outside the ownership module: `.waiter_ownership =`, `waiter_ownership = `,
`mem::replace(&mut`, `mem::swap(&mut`, `ptr::write(&mut`, `&mut ipc.waiter_ownership`,
`&ipc.waiter_ownership`, `&mut self.waiter_ownership` and `&self.waiter_ownership`. It carries a
non-vacuity assertion on the file count, a positive control that exactly two files outside the
module name the field at all (the declaration and the single initializer), and an assertion that
neither the module doc nor this audit re-asserts the retracted "inert" wording.

#### Mutation results

All sixteen fail — the ten from §6.1.32 re-run against the new implementation, plus six for the
lifecycle:

| # | mutation | caught by |
|---|---|---|
| M1 | drop the owner comparison in `validate` | 2 tests |
| M2 | drop the claim-generation comparison | 1 test |
| M3 | drop the key comparison in `validate` | 1 test |
| M4 | key equality ignores `endpoint_generation` | 6 tests |
| M5 | key equality ignores the waiter ASID | 5 tests |
| M6 | key equality ignores the blocked-wait generation | 8 tests |
| M7 | `wrapping_add` instead of `checked_add` | 2 tests |
| M8 | evict a live claim | 4 tests |
| M9 | `restore` makes the incarnation terminal | 6 tests |
| M10 | out-of-range endpoint index wraps | 1 test |
| **M11** | **`claim` replaces a different terminal key** (the R2 defect) | 2 tests |
| **M12** | **`claim` from `Vacant` without `arm_current`** | 3 tests |
| **M13** | **`restore` to `Vacant` instead of `Available`** | 9 tests |
| **M14** | **retire a live claim** | 2 tests |
| **M15** | **report a foreign live incarnation as `Vacant`** | 3 tests |
| **M16** | **stale retire clears a newer incarnation** | 2 tests |

#### Live verification

The slot representation grew a variant, so the layout check was re-run:
`scripts/qemu-x86_64-core-smoke.sh` (`-smp 1`) boots clean, six service entries exactly once, all
`UNLOCK_GRADUATED_*` markers present, and the WA1-GATE seals re-emitted unchanged
(`IPC_DIRECT_PRODUCTION_DISABLED_SEAL production_enabled=0 … result=ok`). A hosted test asserts a
freshly booted kernel has `occupied_count() == 0` — helper-only, at runtime.

#### Status

* helper-only, **zero production callers**
* `WAITER_OWNERSHIP_EXCLUSIVE` — **no**
* `WAITER_OWNER_CENSUS_COMPLETE` — **no**
* x86 direct production default — **OFF** on every architecture
* NR6/NR7 waiter claim position — **unchanged** (single late claim)
* canonical 199D — **OPEN**
* current ledger — **39 / 7 / 46** (no cell moves)
* RISC-V links/status — unchanged (link 1 ABSENT; 2, 3, 7, 9 present; 4, 5, 6, 8, 10 absent;
  `RISCV_REMOTE_WAKE=D`; `RISCV_199D_READINESS=case_b`; coordinate 23 OPEN)
* **no new live cell**

---

### 6.1.34 WA2B-CENSUS — the wake-owner census, resolved

Census resolution and one contract repair. Still **zero production callers**: waiter ownership is
wired into nothing, neither late direct waiter claim moved, and no NR6/NR7, timeout, notification,
legacy-delivery, teardown, shared-region, scheduler-policy, predicate, seal, RISC-V, ServerDies or
199E change.

#### A. The view contract, corrected

§6.1.33 C headed its third column "would `claim` succeed?" and answered `Available` → **yes**.
That is not literally true:

```text
slot = Available { key };  next_claim_generation = u64::MAX
claim(key, owner) → Err(ClaimGenerationExhausted)
```

The implementation is unchanged and correct — the exhaustion path is exactly the fail-closed
behaviour §6.1.32 C asked for. Only the *contract* was overstated. It now reads:

* `Available` means the exact incarnation is **armed and unclaimed**;
* it is the **only** slot state structurally eligible for a claim;
* a claim from it may still fail closed with `ClaimGenerationExhausted`.

`the_view_agrees_with_what_claim_would_do` is replaced by
`available_is_the_only_claim_eligible_view_but_is_not_a_promise_of_success`, which proves all
three parts: every non-`Available` view necessarily rejects; an ordinary `Available` view admits;
and an **exhausted** `Available` view stays `Available`, rejects with `ClaimGenerationExhausted`
and mutates nothing. The view still exposes neither `claim_generation` nor any counter state — it
reports the same `Available` before and after saturation, so exhaustion is not predictable from
it.

#### B. The twelve unproven rows, resolved

Each row was resolved against the standard §6.1.32 D set: a site is **CANNOT** only when a
source-enforced precondition or a behavioural test proves it cannot receive an endpoint-blocked
task. "The task should be current", "it was probably just dequeued" and "spawn normally uses a
fresh TCB" are not proofs, and none of them was accepted.

| # | site | resolution | why |
|---|---|---|---|
| 1 | `build_ap_workload` (AP client spawn) | **CANNOT** | the write is lexically inside `if request_client && self.task_status(client_tid).is_none()`, and `client_tid` is bound locally (`base_tid + 1000`) |
| 2 | `spawn_user_task_from_image` | **CAN** | `spec.tid` is caller-supplied at **24** call sites, and `register_task_with_class` is *idempotent* (`if task_status(tid).is_some() { return Ok(()) }`) — an existing, possibly endpoint-blocked TID passes straight through to the `Runnable` write |
| 3 | `dispatch_next_task` → `Running` | **CAN** | `scheduler.rs` contains **zero** occurrences of `TaskStatus`: the run queue carries bare TIDs with no status precondition, and there is no status read between the dequeue and the write |
| 4 | `yield_current` → outgoing `Runnable` | **CAN** | selects `current_tid()` with no status read; a task that has just executed `recv_block_phase_b_task` is `Blocked(EndpointReceive)` **and** still `current` |
| 5 | `yield_current` → incoming `Running` | **CAN** | as row 3 |
| 6 | `yield_current_to` → outgoing `Runnable` | **CAN** | as row 4 |
| 7 | `yield_current_to` → incoming `Running` | **CAN** | as row 3, via `on_preempt_prefer_on` |
| 8 | `spawn_user_thread` | **CANNOT** | `let tid = self.allocate_thread_id()?` — the signature takes only `parent_tid`, so no caller can supply the TID written |
| 9 | `fork_complete_post_clone` | **CANNOT** | `let child_tid = match self.allocate_thread_id()` — same closure |
| 10 | `d6_genuine_mark_running_via_task_seam` | **CAN** | as row 3; `incoming` comes from the same dequeue |
| 11 | `direct_dispatch_rollback_split` | **CAN** | as row 3; undoes a dispatch with no status read |
| 12 | `fault_current_task_with_fault` | **CAN** | `let faulted_tid = self.block_current_cpu()` — selects by `current`, never by status |

Rows 8 and 9 rest on `allocate_thread_id`, which returns a candidate only where
`self.task_status(candidate).is_none()` and otherwise fails closed with `TaskTableFull`. That is a
source-enforced precondition, and `every_cannot_row_pins_its_guard_and_its_caller_closure` pins
both halves of it.

#### C. Call-graph closure

Every **CANNOT** — the four from §6.1.32 plus the three above — is closed *locally*, so no caller
can bypass it. Two shapes:

| shape | sites | closure |
|---|---|---|
| value-level filter over every TCB | `futex_wake_inner`, `futex_wake_split_mut`, `wake_joiners_for` | the loop visits all TCBs and `continue`s unless the exact `WaitReason` matches; no parameter selects a victim |
| locally bound TID behind a fail-closed check | `build_ap_workload` ×2, `spawn_user_thread`, `fork_complete_post_clone` | the TID is derived inside the function (`base_tid + i`, `base_tid + 1000`, `allocate_thread_id()`), never taken as the parameter that is written |

There is no third shape and no "helper trusted by its callers": had one existed, the site would
have been **CAN**.

Four guards fail on drift: a new or removed status assignment
(`every_status_writer_is_classified_by_its_enclosing_function`, which compares a *mechanical*
extraction of `(file, enclosing fn, count)` against the classified table); a disappeared
precondition or closure fact (`every_cannot_row_pins_its_guard_and_its_caller_closure`); an
unclassified writer (same extraction — an unlisted function makes the sets differ); and a
**newly appearing** guard that would invalidate a CAN row
(`the_can_verdicts_rest_on_absent_guards_that_must_stay_absent` pins that `scheduler.rs` still
knows nothing about `TaskStatus`, that dispatch still reads no status, and that registration is
still idempotent).

#### D. The verdict, computed

Counts derived from the classification table, not written down:

| class | sites (WA2B) | sites (after WA3A) |
|---|---|---|
| CAN | 21 | **13** |
| CANNOT | 7 | **15** |
| INTO_BLOCKED | 7 | 7 |
| FRESH_CONSTRUCTOR | 1 | 1 |
| NON_PRODUCTION | 1 | 1 |
| UNPROVEN | 0 | 0 |

Both columns total **37**, the mechanically enumerated set. §6.1.35 (WA3A) is what moved the nine
Group-3 sites, by enforcing their preconditions in production.

**`WAITER_OWNER_CENSUS_COMPLETE=yes`.** Zero rows remain dependent on an unstated runtime
invariant. No runtime code was changed to reach this: nine of the twelve resolved *against* the
comfortable answer, which is why the CAN set grew from 12 to 21.

**`WAITER_OWNERSHIP_EXCLUSIVE=no` is unchanged.** Completing the census says who the owners are;
it does not make them arbitrate. Not one of the 21 routes through the primitive yet.

#### E. Owner / origin matrix

**Design only — nothing here is implemented in this increment.**

##### E.0 Writer sites and logical origins are two different layers

WA2B-CENSUS's first matrix conflated them: a "Group 1 — eight status-writer sites" heading over a
table of ten *path* rows mixing writers, helpers and callers, with `ipc_reply` listed as though it
were a direct caller of `wake_tid_to_runnable` when the real chain runs through
`apply_scheduler_wake_plan`. The two layers are now separate, and the caller sets are pinned by
`the_helper_writer_direct_caller_sets_are_pinned`.

**Layer 1 — the 23 CAN status-assignment sites** (this is the census; the counts are the
classification table's):

| file | function | sites |
|---|---|---|
| `ipc_state.rs` | `rt_commit_receiver_runnable`, `wake_tid_to_runnable`, `process_ipc_timeout_deadlines`, `wake_notification_waiter_exact` | 4 |
| `runtime.rs` | `sr_commit_blocked_receiver_split`, `sr_wake_receiver_split`, `d6_genuine_mark_running_via_task_seam`, `direct_dispatch_rollback_split`, `wake_tid_to_runnable_split`, `drain_recv_timeout_post_work`, `recv_block_unwind_exact_split`, `wake_notification_waiter_exact_split` | 8 |
| `restart_state.rs` | `exit_task`, `restart_task`, `mark_task_dead`, `reap_faulted_task_noalloc_cleanup` | 4 |
| `exec_state.rs` | `spawn_user_task_from_image`, `dispatch_next_task`, `yield_current` ×2, `yield_current_to` ×2 | 6 |
| `scheduler_state.rs` | `apply_cross_cpu_wake_task` | 1 |
| `fault_state.rs` | `fault_current_task_with_fault` | 1 |

**VM-COPYOUT3 — `parked_delivery.rs` `complete_claimed_receive_split`** (1 site, after this table was
counted). The end of a delivery into a sleeping receiver, for the plain, ordinary-capability and
reply-capability messages. It took over this transition from `wake_tid_to_runnable_split`, which goes
by TID. It acts on one receive only: thread, address space and wait generation, still
`Blocked(EndpointReceive)` and still claimed, after its waiter record was removed under rank 3.

**VM-COPYOUT3A — `queued_wake.rs` `end_receive_for_queued_message_split`** (1 site, after this table
was counted). The end of a receive beside a message that was queued: NR 1, NR 6, NR 7, the kernel's
reports, and a delivery that gave the receive back. It too took over from `wake_tid_to_runnable_split`.
It acts on one receive only: thread, address space and wait generation, `Blocked(EndpointReceive)`,
not claimed, in the hold (ranks 2 → 3) that removes its waiter record. A slot of its run queue was
promised before, so the `Runnable` it writes always gets its entry.

**U9-RX3 — `recv_block_unwind_exact_split`** (U9-RECV-BLOCK1 §3 renamed it from
`recv_block_unwind_race_split` when it was made exact; see the note below this paragraph).
The split form of the reversal
`KernelState::recv_block_unwind_race` performs, and a CAN path because it writes
`Blocked(EndpointReceive) -> Runnable`. Its origin is exactly one: the `QueueNonEmpty` branch of
the split receive-block route, taken only when the rank-3 recheck found a message **before any
waiter was published**. It is the exact inverse of `recv_block_phase_b_split` and runs in reverse
rank order (task 2, then scheduler 1). It cannot act on a receiver that any sender can observe,
because no waiter exists for it to be found through.

**U9-RECV-BLOCK1 §3 — the same row, now exact.** The predecessor located its victim by
`t.tid.0 == tid` alone and then assigned `Runnable` whatever it found there, so a replacement
incarnation that had reused the numeric TID, another winner's status, or another transaction's
pending work could all be overwritten. Every fact needed to be exact was already minted and
simply unused: Phase A returns the priority it removed, Phase B mints the wait generation, and
Phase C carries `{tid, asid, wait_generation}`. The rank-2 half now requires all of
`{tid, asid, blocked_recv_generation}` to match AND the task to still be
`Blocked(EndpointReceive(_))`; the rank-1 half uses `restore_exact_current_on`, which refuses
unless this CPU's slot is still empty and the task is queued nowhere on it. The verdict and the
site count are unchanged — the writer was made exact, it did not multiply — and the caller now
learns from `RecvUnwindOutcome` whether it may return through the entering frame at all.
| `capability_lifecycle_state.rs` | `wake_destroyed_notification_waiter_split` | 1 |
| `exit_claim.rs` | `wake_joiners_for_locked` | 1 |
| `exit_claim.rs` | `apply_self_exit_writes_locked` | 1 |

**U9-EXIT1 §4 — `apply_self_exit_writes_locked`.** The self-exit's four TCB writes — cancel the
blocked receive, `Exited(code)`, install the freshly minted restart token, drop the asynchronously
preempted register file — in the one body BOTH NR 16 routes run. It replaces two rows rather than
adding one: `restart_state::exit_task`'s status write and `thread_state::wake_joiners_for`'s joiner
wake both now delegate here and to `wake_joiners_for_locked`, so the census falls 47 -> 45 by
de-duplication. It is a CAN path, and deliberately not classified by the guard nearest to it:
`claim_self_exit_locked` applies `status_is_self_exitable` (`Running` and nothing else) before
calling it, but the broad `exit_task` applies no status precondition at all, so the shared body can
still write `Exited` over a `Blocked` task exactly as `exit_task` always could. Its origins are
exactly two: the split route's `run_exit_transaction`, through the claim, and the broad
`handle_exit_current_task`, through `exit_task`.

**Layer 2 — logical origins**, i.e. every direct production caller of each helper writer:

| helper writer | direct production callers | count |
|---|---|---|
| `wake_tid_to_runnable` | `recv_block_unwind_race`, `wake_waiter_for_endpoint`, `apply_scheduler_wake_plan` | 3 |
| `apply_scheduler_wake_plan` | `apply_split_receiver_wake_plan`, `apply_split_sender_wake_plan`, `ipc_recv_with_optional_deadline` ×2, `ipc_reply` ×2, `ipc_send_with_optional_deadline`, `try_ipc_recv` | 8 |
| `wake_tid_to_runnable_split` | `complete_blocked_waiter_delivery_split` | 1 |

> NOTIF-WAITER1: `notification_recv_blocking`, the notification receive's own owner moved out
> of `ipc_recv_with_optional_deadline`, is a further direct caller of `wake_tid_to_runnable`:
> the unpublished unwind (gone incarnation, event taken, competing receiver). The live census
> is `stage199d_wa2b_wake_owner_census`.
| `apply_split_receiver_wake_plan` | `ctx_finalize_and_wake` ×2, `emit_fault_report_for_fault`, `handle_ipc_send`, `handle_ipc_call` | 5 |
| `wake_waiter_for_endpoint` | `send_message_to_endpoint_and_wake`, `ipc_send_with_optional_deadline` ×2 | 3 |
| `apply_cross_cpu_wake_task` | `apply_cross_cpu_work` (the `WorkItem::WakeTask` drain) | 1 |
| `rt_commit_receiver_runnable` | `complete_reply_timeout_over`, `complete_server_death_over` | 2 |
| `drain_recv_timeout_post_work` | `run_due_ipc_timeout_work` (the single production timeout entry) | 1 |

Later origins are pinned in `the_helper_writer_direct_caller_sets_are_pinned` rather than
re-tabulated here: `wake_tid_to_runnable` also gained `destroy_endpoint` (WA3C1 F) and two
calls in `block_current_on_receive_with_deadline` — the WA3C2 ownership-busy unwind and the
IPC-DISPLACE1 refused-publication unwind (`doc/IPC.md` §8.7).

> **U9-F — the notification waiter wake, split out.** `revoke_capability_in_cnode`'s sixth
> obligation (notification destroy + waiter wake) is one of the four that U9-F proved independent
> of the D3 fence. `wake_destroyed_notification_waiter_split` is its off-broad-lock form: rank 1
> reads the CPU `ensure_driver_affinity` would pin to, rank 2 applies the Blocked-only transition
> plus that driver pin, and rank 1 enqueues — three disjoint acquisitions, never nested. It is the
> same wake owner as its in-lock mirror `wake_destroyed_notification_waiter`, with the identical
> gate, and it writes only after the rank-3 `destroy_notification_split` has already snapshotted
> AND cleared the waiter slot, so at most one wake per destruction. Its one direct production
> caller is `revoke_capability_no_vm_split`, reached from the three ordinary recv-boundary
> rollback sites when the class is admitted. **No wake origin was added or removed; one moved off
> the broad lock**, and the broad writer remains for every refused class. The split writer lives
> in the same file as the broad revocation it mirrors — U9-F created no seam file — and it is
> **hosted-proven only**, which is sound because nothing in production creates, binds or mints a
> Notification capability; a source guard fails with an explicit admission message if that ever
> changes.

> **U3 (canonical 203C) — blocked-waiter Phase-C completions.** The three `runtime.rs` Phase-C
> completions (`execute_dispatch_post_work`, `execute_blocked_waiter_reply_cap_delivery`,
> `execute_blocked_waiter_ordinary_cap_delivery`) used to reach `apply_scheduler_wake_plan` by
> re-entering the broad `SharedKernel::with_cpu`. Those three broad acquisitions are retired: the
> three sites now call one shared, class-neutral, rank-ordered transaction,
> `complete_blocked_waiter_delivery_split`, whose wake phase is `wake_tid_to_runnable_split` — the
> split form of the same `Blocked|Running → Runnable` transition. So `apply_scheduler_wake_plan`
> loses three direct production callers and `wake_tid_to_runnable_split` becomes a new writer with
> exactly one. **No wake origin was added or removed; one moved off the broad lock.** Ownership is
> untouched: this population still claims nothing, and the `LegacyDelivery` disposition below is
> the design intent, not implemented state.

So `ipc_reply` is an origin **two hops** from the writer (`ipc_reply` →
`apply_scheduler_wake_plan` → `wake_tid_to_runnable`), and `ctx_finalize_and_wake` is **three**
(→ `apply_split_receiver_wake_plan` → `apply_scheduler_wake_plan` → `wake_tid_to_runnable`).

##### E.1 `rt_commit_receiver_runnable` — two terminal origins, not one

The writer has exactly two callers and they carry **different** terminal claimants:

| caller | result written | terminal cell already won as |
|---|---|---|
| `complete_reply_timeout_over` | `SyscallError::TimedOut` | `TerminalClaimant::Timeout` |
| `complete_server_death_over` | `SyscallError::ServerDied` | `TerminalClaimant::PeerDeath` |

Classifying the common writer as `OrdinaryTimeout` would map `ServerDied` onto a timeout, which is
wrong: they are distinct one-shot claimants of the *same* `TerminalCell`, and the peer-death path
additionally emits `IPC_SERVER_DEATH_TERMINAL_CLAIM terminal=PeerDeath`.

Both callers reach the writer having **already won** the reply-terminal cell. The design question
is therefore not "which owner claims the waiter" but **how an already-won terminal claimant is
translated into waiter ownership** — the terminal cell and the waiter slot are two authorities and
one must derive from the other.

> **Prerequisite for the wiring increment.** `WaiterOwner` today has `OrdinaryTimeout` and
> `Teardown` and no way to say "reply-terminal, claimant = Timeout | PeerDeath". Either it gains a
> `ReplyTerminal { claimant: TerminalClaimant }` variant, or the wiring proves that holding the
> terminal cell *is* waiter ownership for this population and the primitive is not consulted at
> all. **The enum is not changed in this documentation-only increment.**

##### E.2 Notification is not an endpoint owner

*(As found. The defect described here is repaired — see **E.2-R** below, which is the current
state. This paragraph is kept in the past tense it was written in, because the retraction that
follows it only makes sense against what was found.)*

`signal_notification` and `wake_destroyed_notification_waiter` took a **bare TID** out of
`notification_waiters`, guarded only on `matches!(tcb.status, TaskStatus::Blocked(_))`, and never
read `endpoint_waiters`. If that TID had since re-blocked on an endpoint receive, the wake landed
on a *valid, unrelated* endpoint wait.

The earlier matrix said these should claim the endpoint slot and settle it with `cancel`. **That
is wrong and is retracted.** Cancelling would make a stale notification destroy a live endpoint
wait — converting a lost notification into a lost IPC reply, which is strictly worse. A
notification that finds an endpoint-blocked task has nothing to deliver *to that wait*; it must
leave it alone.

Both paths therefore move **out** of the "should claim endpoint ownership" set and into the
production-enforced proven-negative / refusal set. The required future repair:

1. **generation-bearing notification waiter identity** — `notification_waiters` stores
   `Option<ThreadId>`; it must store the exact `{tid, asid}` plus a wait generation, exactly as
   `endpoint_waiters` stores `ReceiverWaiterIdentity`;
2. **a notification-specific blocked reason** (or an equivalent exact wait token), so
   "is this task still waiting on *this* notification" is answerable without guessing from
   `Blocked(_)`;
3. **mismatch or stale record → clear or ignore the notification waiter**, never wake;
4. **never consume, cancel or retire an unrelated endpoint waiter** — the endpoint slot is not
   this owner's to settle.

> Whether `WaiterOwner::Notification` survives is **open**. Once notification waits carry exact
> identity, a notification can no longer collide with an endpoint wait, and the variant may become
> obsolete. It is **kept** for now: removing it before the exact-identity design exists would
> lose the record that this collision was found. Decide at the wiring increment, not here.

###### E.2-R — U9-IRQ-UNKNOWN1 §2: the repair, and exactly how far it goes

The four requirements above were not a future increment's problem once IRQ delivery had to run
off the broad lock: the split route's whole point is that a device interrupt wakes a blocked
notification receiver, so the waiter slot became a *production* identity boundary rather than a
hosted-only one. Requirements **1, 3 and 4 are implemented**; requirement **2 is satisfied by a
different, already-minted token**, and that substitution is stated here rather than reported as
parity.

| requirement | state | how |
|---|---|---|
| 1. generation-bearing `{tid, asid}` waiter identity | **done** | `notification_waiters` is `[Option<EndpointWaiterRecord>; MAX_NOTIFICATIONS]` — the same `{ReceiverWaiterIdentity{tid, asid}, wait_generation}` record `endpoint_waiters` stores. The producer (`notification_recv_blocking`, formerly `ipc_recv_with_optional_deadline`'s notification arm; NOTIF-WAITER1, `doc/IPC.md` §8.9) bumps `blocked_recv_generation` and publishes the record it just minted. |
| 2. a notification-specific blocked reason | **substituted, not added** | No new `WaitReason` variant. The notification receive *is* an endpoint receive at the task layer — it blocks as `Blocked(WaitReason::EndpointReceive(_))` and mints the receive wait generation — so the exact token that answers "is this task still in the wait I published?" already existed: `blocked_recv_generation`. The wake requires all three of asid, that generation, and `Blocked(EndpointReceive(_))`. A new reason would be a *fourth* fact restating the first three; the collision E.2 found is closed by the generation, not by the reason tag. If notification waits are ever allowed to block under some other reason, this row must be re-derived — the guard pins the `Blocked(EndpointReceive(_))` arm so that change cannot pass silently. |
| 3. mismatch or stale record → ignore, never wake | **done** | `wake_notification_waiter_exact` (and its off-lock twin) return `false` on any of the three mismatches. The caller enqueues only on `true`, so a stale record costs a lost signal-wake, never a wrong wake. |
| 4. never settle an unrelated endpoint waiter | **done, and pinned** | Neither owner reads or writes `endpoint_waiters`; `the_notification_wake_never_consults_the_endpoint_waiter` asserts the absence. |

**One owner, two acquisitions of it.** The rule was previously written twice —
`signal_notification` and `wake_destroyed_notification_waiter` each carried a copy, both gated on
`matches!(tcb.status, TaskStatus::Blocked(_))`. Both now call `wake_notification_waiter_exact`,
and the off-lock callers (split IRQ delivery, `wake_destroyed_notification_waiter_split`) call
`SharedKernel::wake_notification_waiter_exact_split`, which applies the identical three-part
proof under a rank-2 acquisition because off-lock code can never obtain a `&mut KernelState`.
Layer 1 therefore records **−2 +1 in `ipc_state.rs` and +1 in `runtime.rs`**: the transition did
not multiply, one duplicate was removed and one split form of the same rule appeared.

**`WaiterOwner::Notification` is still kept, and the reason has changed.** It is no longer kept
to preserve the record of a collision — the collision is closed. It is kept because IRQ delivery
now has a production origin (`deliver_external_irq_split`) that the design matrix must be able to
name, which is precisely the wiring question E.2 deferred. Deciding it still belongs to the
wiring increment.

##### E.3 `wake_tid_to_runnable` — three origins, three different policies

One `LegacyDelivery` policy cannot cover all three.

**(1) `recv_block_unwind_race` — D2 receive-publication rollback.** The waiter publication
*failed*; this undoes the task block. It is not endpoint delivery, and there is no delivery to
own. Requirement: exact task incarnation + blocked generation, and a **proof that no ownership
slot is armed** for that endpoint incarnation (if one were armed, the publication succeeded and
this is not the rollback path). Settle: nothing to settle — the correct action is
`retire_current` of a slot that was never armed, i.e. a no-op that must *assert* rather than
silently succeed.

**(2) `wake_waiter_for_endpoint` — genuine endpoint delivery.** A valid ownership claimant:
`LegacyDelivery`, exact `WaiterKey`, token required, settle with `consume`. Note it takes the
waiter **by index with no identity compare** today (census rows 8–10), so the key must be
reconstructed from the slot before the claim, not after.

**(3) `apply_scheduler_wake_plan` — a generic `SchedulerWakePlan::Wake(tid)`.** The plan carries
`ThreadId` and nothing else, and its 11 origins span at least five distinct causes:

| origin | cause |
|---|---|
| `apply_split_receiver_wake_plan` (5 origins beneath it) | endpoint delivery / shared region / fault report |
| `apply_split_sender_wake_plan` | blocked **sender** wake |
| `ipc_reply` ×2 | reply delivery |
| `ipc_send_with_optional_deadline` | send-to-blocked-receiver |
| `try_ipc_recv`, `ipc_recv_with_optional_deadline` ×2 | receive-side sender wake |
| `complete_blocked_waiter_delivery_split`, reached from `execute_dispatch_post_work` and `execute_blocked_waiter_{reply,ordinary}_cap_delivery` | post-lock capability delivery |

**A bare `Wake(tid)` is insufficient.** `SchedulerWakePlan` must either carry a typed cause plus
the exact identity the cause implies (an endpoint `WaiterKey` for delivery, a `{tid, asid}` +
blocked generation for a sender wake, nothing for a rollback), or `apply_scheduler_wake_plan` must
**refuse in production** to wake a task whose status is `Blocked(EndpointReceive)` without a token.
Refusal is the smaller change and is fail-closed; the typed cause is the better long-term shape.

##### E.4 Cross-CPU wake items must be typed

`WorkItem::WakeTask { tid }` is a bare TID. Only an **endpoint-delivery-origin** remote wake may
carry an endpoint waiter ownership token; every other origin must carry its own identity and must
not be able to settle an endpoint slot. Required future forms (or an equivalent typed payload):

| form | payload it must carry | may carry an endpoint token? |
|---|---|---|
| endpoint delivery | `WaiterKey` + the claim token minted by the origin CPU | **yes** |
| futex / other scheduler wake | `{tid, asid}` + the futex wait address or wait generation | no |
| notification | `{tid, asid}` + notification index + notification wait generation | no |
| rollback / cancellation | `{tid, asid}` + blocked generation + the transaction it rolls back | no |
| lifecycle wake (spawn, restart, resume) | `{tid, asid}` + the lifecycle epoch | no |

Every form must carry enough to **reject stale TID reuse** — at minimum `{tid, asid}`, since a
numeric TID alone cannot distinguish a replacement task. It is explicitly **not** the design that every generic `WakeTask` carries an endpoint token.

> There is currently **no production producer** of `WorkItem::WakeTask`: the only occurrence in
> production source is the drain arm in `apply_cross_cpu_work`, and
> `the_helper_writer_direct_caller_sets_are_pinned` asserts that. So this is prerequisite design
> for the first producer, not remediation of an existing one — and the guard fails the moment a
> producer appears.

##### E.5 Group 3 preconditions must be production-enforced, not `debug_assert`

The earlier matrix suggested `debug_assert`. That is insufficient: `debug_assert` is compiled out
of release kernels, so the proof would not exist where it matters. Every future CANNOT proof must
be **enforced in production and fail closed** — a typed refusal, an error return, or an explicit
fatal, chosen per site.

| site | exact expected transition | fail-closed action on violation |
|---|---|---|
| `dispatch_next_task`, `yield_current` (incoming), `yield_current_to` (incoming), `d6_genuine_mark_running_via_task_seam` | `Runnable → Running` **only** | refuse the dispatch and re-enqueue; a dequeued task in any other state is a scheduler-invariant break |
| `yield_current` (outgoing), `yield_current_to` (outgoing) | `Running → Runnable` **only** | refuse the yield; leave `current` untouched |
| `direct_dispatch_rollback_split` | the exact transaction predecessor: `Running → Runnable`, and only for the `incoming` this transaction dispatched | refuse the rollback and take the existing explicit fatal path |
| `fault_current_task_with_fault` | the target is the **current, running** task on this CPU | refuse to fault a task that is not current-and-running |
| `spawn_user_task_from_image` | the destination TID is **absent** (no TCB) or freshly registered by this call | refuse with an error; never write into an existing TCB |

**`spawn_user_task_from_image` is the sharpest of these.** Two things that look sufficient are not:

* **`register_task_with_class` idempotence is not a precondition.** It *returns `Ok(())`* for an
  existing TID, so it silently licenses the write instead of refusing it. The check must be at the
  spawn site and must fail, not succeed.
* **Checking "not `Blocked(EndpointReceive)`" is not enough either.** The write does not merely
  wake a blocked receiver — it overwrites the entry point, stack, ASID and register context of
  **whatever task already holds that TID**. A `Runnable` or `Running` victim is corrupted just as
  thoroughly, it simply is not an ownership problem. The precondition is *absence*, not
  *not-endpoint-blocked*.

Enforcing all five would move these nine sites CAN → CANNOT and shrink the eventual arbitration
set from 21 to 12. That is a separate increment; recording the exact transitions here is the
point of the matrix.

##### E.6 The resulting owner sets

| set | sites | intended `WaiterOwner` | disposition |
|---|---|---|---|
| endpoint delivery, direct IPC | `sr_commit_blocked_receiver_split` | `DirectRequest` (NR6) / `DirectReply` (NR7) | claim → consume on delivery, restore on rollback |
| endpoint delivery, legacy + shared region | `wake_tid_to_runnable` (via `wake_waiter_for_endpoint`), `sr_wake_receiver_split`, `wake_tid_to_runnable_split` (via `complete_blocked_waiter_delivery_split`), `apply_cross_cpu_wake_task` (endpoint-origin form only) | `LegacyDelivery` | claim → consume; key rebuilt from the slot **before** the claim, since these take by index today |
| ordinary deadline scan | `process_ipc_timeout_deadlines` | `OrdinaryTimeout` | claim → consume on fire, restore on loss; requires the ipc-first reorder |
| already-terminal, translation undecided | `rt_commit_receiver_runnable` (Timeout **and** PeerDeath) | **none yet** — see E.1; not `OrdinaryTimeout` | E.1 prerequisite |
| teardown | `exit_task`, `restart_task`, `mark_task_dead`, `reap_faulted_task_noalloc_cleanup` | `Teardown` | claim → cancel; retire paired with `clear_ipc_waiters_for_tid` |
| rollback, not delivery | `wake_tid_to_runnable` (via `recv_block_unwind_race`, and via `notification_recv_blocking`'s unpublished unwind), `direct_dispatch_rollback_split` | **none** | assert no slot armed; never claim |
| **must refuse, never claim** | `signal_notification`, `wake_destroyed_notification_waiter` | `Notification` — **retracted**, see E.2 | exact notification identity, then refuse |
| **production-enforced precondition, not a claim** | the nine group-3 scheduler/lifecycle sites | **none** | E.5 transitions |

#### Status

* helper-only, **zero production callers**
* `WAITER_OWNER_CENSUS_COMPLETE` — **yes** (0 UNPROVEN of 37)
* `WAITER_OWNERSHIP_EXCLUSIVE` — **no** (21 CAN paths, none arbitrating)
* x86 direct production default — **OFF** on every architecture
* NR6/NR7 waiter claim position — **unchanged** (single late claim)
* canonical 199D — **OPEN**
* current ledger — **39 / 7 / 46** (no cell moves)
* RISC-V links/status — unchanged (link 1 ABSENT; 2, 3, 7, 9 present; 4, 5, 6, 8, 10 absent;
  `RISCV_REMOTE_WAKE=D`; `RISCV_199D_READINESS=case_b`; coordinate 23 OPEN)
* **no new live cell**

---

### 6.1.35 WA3A — production-enforced scheduler/lifecycle transition barriers

The first WA3 increment that changes **production executable code**. Scope is exactly the nine
Group-3 CAN sites from §6.1.34 E.5. Waiter ownership is still wired into nothing, NR6/NR7 claim
position is unchanged, and no predicate, timeout, notification, teardown, RISC-V link, seal or
ledger policy moved.

#### A. The barrier

`src/kernel/task_transition.rs` is a new production module: a typed, **release-build**,
fail-closed transition primitive. `debug_assert` was explicitly rejected — it compiles out of
release kernels, which is exactly where the proof has to hold.

| transition | from → to | used by |
|---|---|---|
| `DispatchIncoming` | `Runnable → Running` | `dispatch_next_task`, both yields' incoming, the D6 seam |
| `ContinueCurrent` | `Running → Running` | the queue-neutral continuation (see below) |
| `PreemptOutgoing` | `Running → Runnable` | both yields' outgoing |
| `PreemptOutgoingIdle` | `Runnable → Runnable`, **`IDLE_TID` only** | idle, see D |
| `RollbackDispatchedIncoming` | `Running → Runnable` | `direct_dispatch_rollback_split` |
| `FaultRunningCurrent` | `Running → Faulted` | `fault_current_task_with_fault` |

There is no "set status" escape hatch. Refusals are typed (`TaskMissing`,
`IncarnationMismatch{observed}`, `WrongStatus{observed}`, `NotIdleTask`) and **write no field of
the TCB**, so a refusal is observationally identical to never having called. Where the caller
knows which incarnation it means it passes `expect_asid`, and a recycled numeric TID under a
different address space is refused before the status is even read.

`the_barrier_is_the_only_writer_for_the_group3_cohort` pins that the module contains exactly one
`tcb.status =` write, that it writes only `transition.resulting()`, that no `debug_assert!` or
`cfg(debug…)` gates it, and that none of the eight barriered functions writes `tcb.status`
directly any more.

**One honest widening.** `PriorityScheduler::dispatch_next` returns the existing `current`
*without* dequeuing whenever one is set and is not idle, so a dispatch site legitimately sees
either `Runnable → Running` (a real dequeue) or `Running → Running` (a continuation), and cannot
tell them apart from outside. Both are accepted; every other status — `Blocked(_)` above all, and
also `Faulted`, `Exited`, `Dead` — is refused. `ContinueCurrent` is a separate typed variant
precisely so the idempotent case cannot launder a non-`Running` task into `Running`.

#### B. No partial scheduler/TCB commit

Each path is resolved by one of the three permitted shapes, never by "a status check after an
irreversible scheduler mutation":

| path | shape | detail |
|---|---|---|
| `yield_current` / `yield_current_to` **outgoing** | **(1) validate before either mutation** | the outgoing transition is the first mutation in the function; a refusal returns before `on_preempt_current_cpu`, so `current` is untouched and nothing is enqueued |
| `fault_current_task_with_fault` | **(1) validate before either mutation** | the `Running`-and-current precondition is evaluated at rank 2 *before* `block_current_cpu` (rank 1), which is not undone below. A second check confirms the scheduler blocked out exactly the validated victim |
| `dispatch_next_task`, both yields' **incoming** | **(3) exact rollback** | the rank-1 dequeue already ran, so a refusal calls `preempt_reenqueue_current_cpu` — the existing inverse of `dispatch_next_on` — and only when a real dequeue happened (`outgoing != incoming`) |
| `d6_genuine_mark_running_via_task_seam` | **(3) exact rollback** | the seam now takes `cpu`, returns `bool`, and performs `preempt_reenqueue_only_on` itself on refusal, so the invariant is restored regardless of caller |
| `direct_dispatch_rollback_split` | **(2) typed transaction** | the task half must succeed as `RollbackDispatchedIncoming` before the scheduler half runs; if it is refused, the scheduler half is **skipped** — re-enqueuing a task this transaction does not own could displace a live `current` |
| `spawn_user_task_from_image` | **(1) validate before either mutation** | see C |

On refusal, in every case: no task is lost from a run queue (the dequeue is undone, or never
happened); no blocked task becomes current; no second task becomes current on a CPU; outgoing and
incoming statuses are unchanged; and CPU affinity / current ownership are coherent.
`a_blocked_receiver_cannot_be_dispatched_running` and
`the_d6_seam_refuses_a_blocked_incoming_and_rolls_the_dequeue_back` assert the run-queue length
and the `current` slot explicitly.

**No new scheduler primitive was needed** — `preempt_reenqueue_only_on` / `preempt_reenqueue_
current_cpu` already existed as the exact inverse of the dequeue — and **no new broad-lock
acquisition and no task(2) → scheduler(1) inversion** was introduced: every barrier call runs
inside a rank-2 acquisition the site already held, and every rollback runs in a separate rank-1
acquisition.

All eleven `d6_genuine_mark_running_via_task_seam` call sites (x86_64, AArch64 and RISC-V trap
drains) were updated to consume the `bool` and skip the resume on refusal.

#### C. Spawn must be fresh — **HARD-STOP**

The absence gate was implemented, and then **reverted**, because it is not satisfiable by the
current boot sequence. `src/arch/x86_64/boot.rs:633-638` (and its AArch64/RISC-V twins) calls

```rust
kernel.register_task_with_class(RING3_SUPERVISOR_TID, TaskClass::SystemServer)?;
kernel.register_task_with_class(RING3_PM_SERVER_TID,   TaskClass::SystemServer)?;
kernel.register_task_with_class(RING3_INIT_SERVER_TID, TaskClass::SystemServer)?;
```

**before** the corresponding `spawn_user_task_from_image` calls, so the boot capability grants
have a cnode and a kernel stack to target. With the gate in place, an ordinary `-smp 1` boot
refuses its own supervisor:

```text
SPAWN_REFUSED_TID_PRESENT tid=2 reason=destination_not_absent
failed to bootstrap first user task: TaskTableFull
```

That is live evidence from `scripts/qemu-x86_64-core-smoke.sh`, not a hosted inference.

> **Method note.** The first core-smoke run of this increment reported PASS against a **stale
> prebuilt** `build-x86_64/kernel_boot.elf` — the smoke script boots artifacts and does not
> rebuild. Rebuilding via `scripts/build-qemu-x86_64-artifacts.sh` and re-running is what exposed
> the refusal. Every live result below is from a genuinely rebuilt kernel.

**No weaker predicate was substituted.** "Not `Blocked(EndpointReceive)`" would still permit
overwriting a live `Runnable` or `Running` task's register context, entry point, stack, ASID,
scheduler membership, startup capabilities and process ownership — the precondition is *absence*
or nothing. Making it absence requires restructuring the register → grant → spawn sequence across
three architectures, which is outside this increment's stated scope and is not live-verifiable
for AArch64 here (no `qemu-system-aarch64`).

`spawn_user_task_from_image` therefore stays **CAN**, and the finding is pinned rather than
narrated:

* `spawn_still_overwrites_a_present_tid_pending_the_boot_sequence_repair` asserts the current
  behaviour — a present, endpoint-blocked TID is accepted and overwritten — so a future fix is
  detected rather than assumed;
* `the_barrier_is_the_only_writer_for_the_group3_cohort` pins that the gate is genuinely reverted
  (not silently retained), that no weaker predicate replaced it, and that x86 boot still
  registers before spawning — so the hard-stop is **falsifiable**: change the boot sequence and
  the guard fails, and the site can be re-derived.

The remaining eight Group-3 sites are enforced as described in A and B. **CAN 21 → 13**, not 12.

#### D. Idle and special paths

The hosted suite found a real invariant break while this was being built: **the idle task
(`TID 0`) is `current` while `Runnable`.** The rank-1 scheduler makes it current without any
mark-running step, so preempting it out is `Runnable → Runnable`, not `Running → Runnable`.

Rather than weaken `PreemptOutgoing`, that case gets its **own** transition,
`PreemptOutgoingIdle`, which the primitive refuses for any TID other than `IDLE_TID` with a typed
`NotIdleTask`. `the_idle_branch_does_not_admit_an_ordinary_runnable_current_task` drives an
ordinary task into the same `current`-and-`Runnable` state through a raw rank-1 preempt and
asserts the yield is still refused. `IDLE_TID` is documented as the same TID
`PriorityScheduler::dispatch_next` special-cases.

#### E. The recomputed census

Eight sites no longer write `tcb.status` at all; the ninth (spawn) keeps its unguarded write, per
the C hard-stop. The census is recomputed, not edited: it covers **29 remaining raw writes + 8
barriered sites = 37**, and `every_status_writer_is_classified_by_its_enclosing_function` derives
that sum from the fingerprint table and `WA3A_BARRIER_SITES` together.

| class | sites |
|---|---|
| CAN | 13 |
| CANNOT | 15 |
| INTO_BLOCKED | 7 |
| FRESH_CONSTRUCTOR | 1 |
| NON_PRODUCTION | 1 |
| UNPROVEN | 0 |

`WAITER_OWNER_CENSUS_COMPLETE=yes` and `WAITER_OWNERSHIP_EXCLUSIVE=no` both stand. The remaining
**13** CAN paths are the eight endpoint-delivery owners, four teardown paths of §6.1.34 E.6, and
`spawn_user_task_from_image` pending the C repair. The rest of Group 3 is out of the arbitration
set.

#### F. Mutation results

Nine mutations survive the C hard-stop (M4, the spawn gate, went with it). Each removes one
production check, and all nine fail a **named** behavioural test:

| # | mutation | caught by |
|---|---|---|
| M1 | barrier drops the from-status check | 10 tests |
| M2 | barrier drops the incarnation check | `a_stale_incarnation_cannot_move_a_replacement_task` |
| M3 | idle branch admits an ordinary task | `the_idle_branch_does_not_admit_an_ordinary_runnable_current_task` |
| M5 | dispatch barrier → unconditional write | `a_blocked_receiver_cannot_be_dispatched_running` |
| M6 | yield-outgoing barrier → unconditional write | `a_blocked_receiver_cannot_be_yielded_to_runnable` |
| M7 | fault pre-validation removed | `the_fault_path_refuses_a_non_running_victim` |
| M8 | D6 seam drops the exact scheduler rollback | `the_d6_seam_refuses_a_blocked_incoming_and_rolls_the_dequeue_back` |
| M9 | rollback barrier → unconditional write | `a_stale_rollback_plan_cannot_alter_a_replacement_incarnation` |
| M10 | dispatch refusal skips the scheduler rollback | `a_blocked_receiver_cannot_be_dispatched_running` |

#### Status

* production executable code — **changed** (this is not a documentation increment)
* eight of nine Group-3 sites — **production-refused**; `spawn_user_task_from_image`
  **hard-stopped** (C), pinned, and left CAN
* CAN — **21 → 13**
* new broad-lock acquisitions — **none**; no task(2) → scheduler(1) inversion
* helper waiter ownership — still **zero production callers**
* `WAITER_OWNER_CENSUS_COMPLETE` — **yes**; `WAITER_OWNERSHIP_EXCLUSIVE` — **no**
* x86 direct production default — **OFF** on every architecture
* NR6/NR7 waiter claim position — **unchanged**
* canonical 199D — **OPEN**; ledger — **39 / 7 / 46**; RISC-V — unchanged
* **no new live cell**

---

### 6.1.36 WA3A-R2-SEAL — the final combined production repair for WA3A

WA3A-R1 typed the dispatch provenance and the rollback identity, and in doing so introduced a
torn state of its own. This increment repairs that and five related gaps. It changes production
executable code on all three architectures. Waiter ownership is still wired into nothing, the
spawn hard-stop of §6.1.35 C is untouched, and no predicate, timeout, notification, teardown,
seal, ledger entry or canonical stage status moved.

#### A. Identity availability is part of the same rank-2 decision

**The defect this repairs, in full.** In WA3A-R1 the mark seam did this:

1. `ContinuedCurrent { tid: T }` for a non-idle `Running` current — a legal `Running → Running`
   transition, which **succeeded**;
2. `DispatchMarkToken::new` then refused, because a user task with no ASID has no exact
   incarnation to name;
3. the common failure branch performed `RollbackDispatchedIncoming`, moving `T` back
   `Running → Runnable`;
4. `undo_dispatch_selection(ContinuedCurrent)` correctly mutated **no** scheduler state — a
   continuation removed no runqueue entry, so there is nothing to undo.

The result was `current = T` while `status(T) = Runnable`: the CPU believes `T` is running, the
task table says it is merely runnable, and nothing in the system can tell which is right. The
"rollback" was the corruption.

The repair is structural rather than a reordered branch: identity resolution moved **inside the
same rank-2 acquisition** as the transition, and **strictly before** it
(`MarkedIncarnation::resolve`, then `apply_dispatch_transition`). A non-idle task with no ASID
now refuses with the TCB untouched, so `undo_dispatch_selection` has only the scheduler step to
undo — and for a continuation that step is, correctly, nothing.

| selection | refusal outcome | task status | `current` | run queue |
|---|---|---|---|---|
| `ContinuedCurrent { T }` | `RefusedNoSchedulerChange` | unchanged (`Running`) | unchanged (`T`) | unchanged |
| `Dequeued { T }` | `RefusedRolledBack` | unchanged (`Runnable`) | cleared | `T` restored **once** |
| `Idle` | `Idle` | — | — | — |

Pinned by `an_asid_less_continued_current_is_refused_with_zero_mutation` and
`an_asid_less_dequeued_incoming_is_refused_and_restored_exactly_once`.

#### B. Typed provenance through the in-lock Group-3 cohort

WA3A-R1 typed the five **off-lock** seams and left the three **in-lock** ones reconstructing
`let dequeued = outgoing_tid != Some(tid);`. That reconstruction is not merely inelegant — it is
wrong, and the counterexample is ordinary:

> A lone task yields. `on_preempt` re-enqueues it and then genuinely dequeues it again. The
> outgoing task and the incoming task are the same task, so every reconstruction says "not
> dequeued" — and a refusal would then skip the re-enqueue and **lose the only runnable task**.

`KernelState` gained the provenance-preserving forms `local_dispatch_step_split_selection`,
`on_preempt_current_cpu_selection` and `on_preempt_prefer_current_cpu_selection` (the legacy
`Option<u64>` functions are now thin wrappers, so there is still exactly one queue-manipulating
body each). All three in-lock Group-3 sites now commit through **one** shared barrier,
`commit_dispatch_selection_in_lock`, and undo through `undo_dispatch_selection_in_lock`.

That also removed a second, quieter reconstruction: the old sites tried `DispatchIncoming` and
fell back to `ContinueCurrent`, which *infers* the transition from which one happens to succeed —
and would launder a double-queued `Running` task through the dequeue path. The transition is now
chosen by provenance alone.

**One honest consequence.** Making the transition exact exposed that the idle/bootstrap task's
status is not governed by the ordinary dispatch contract at all: boot leaves `TID 0` `Running`
and re-dequeues it, while a later queue-neutral step finds it `Runnable`. Rather than weaken
`DispatchIncoming` or `ContinueCurrent`, each got an idle-only twin —
`RedispatchIdleAlreadyRunning` (`Running → Running`) and `ContinueCurrentIdle`
(`Runnable → Runnable`) — refused for every TID but `IDLE_TID`, joining `PreemptOutgoingIdle`
from §6.1.35 D. `apply_dispatch_transition` carries the fallback in one place, so the in-lock and
off-lock commits cannot drift on which statuses idle may hold.

`no_group3_caller_reconstructs_a_dequeued_bool` pins that no production Group-3 caller contains
`let dequeued =`, `outgoing_tid != Some(tid)` or `incoming.is_some()`. It caught two survivals in
this increment's own work, and both were repaired rather than exempted:

* the `scheduler_context_switches` counter compared outgoing to incoming. That is a genuinely
  different question — "did the resumed task change?", not "was the queue advanced?" — so it
  moved into the named `note_context_switch_if_task_changed` helper and is pinned to exactly
  that one site, where the comment says why it is not provenance;
* the `result=` field of `D6_GENUINE_MUT_DISPATCH_STEP_SPLIT` and both
  `D2_*_GENUINE_DISPATCH_STEP_SPLIT` markers was formatted from `Option::is_some`. The emitted
  text is unchanged (the smoke gates pin `result=switch`), but the field is now read off the
  typed `DispatchSelection`, so there is no second source of truth about what the dispatch did.

#### C. Only dequeue authority may undo a dequeue

`direct_dispatch_rollback_split` used to accept any `DispatchMarkToken`. A `ContinuedCurrent`
mark removed no runqueue entry, so using it to "undo a dequeue" would enqueue the **current**
task — which for a `Blocked(EndpointReceive)` current is exactly the unarbitrated wake Stage 199D
exists to prevent.

It now takes a `DequeuedDispatchMarkToken`, a sealed newtype whose only constructor is
`DispatchMarkToken::into_dequeued_authority` — `Some` only when the provenance is a genuine
dequeue **of that very TID**. Presenting a continuation is not a refused call at the mutation
site; it is **unrepresentable**.
`a_continued_current_mark_is_not_dequeue_rollback_authority` mints a real successful
`ContinuedCurrent` mark, shows the narrowing yields `None`, and asserts status, `current`,
register context and queue count are byte-for-byte unchanged — plus that the narrowing is the
only constructor.

#### D. The token's CPU is scheduler-authenticated

The off-lock seams mutated `sched.current_cpu` while the token recorded the trap `cpu` the caller
supplied. Nothing checked they agreed, so a caller could stamp an unverified CPU into rollback
authority — and a rollback would then re-enqueue on, and clear `current` of, the wrong core.

The seams now authenticate the requested CPU against the authoritative dispatch CPU **before any
mutation** and return a `CpuDispatch`, which binds the selection to the CPU that produced it. On
mismatch nothing is dequeued and a `RefusedCpuMismatch` is returned (`DISPATCH_STEP_REFUSED_CPU_MISMATCH`).
`d6_genuine_mark_running_via_task_seam` consequently takes **no `cpu` argument at all**: there is
nothing left for a caller to get wrong. `a_mismatched_cpu_refuses_before_any_mutation_and_mints_no_token`
proves zero mutation and no token; `the_mark_seam_cannot_be_handed_an_unverified_cpu` pins that
the guard precedes the dequeue in all five seams.

#### E. `RefusedTorn` is unignorable

`DispatchMarkOutcome::may_resume()` collapsed `RefusedRolledBack`, `RefusedNoSchedulerChange` and
`RefusedTorn` into one `false`. It is **removed**. Every one of the eleven production consumers
on x86_64, AArch64 and RISC-V now matches all five outcomes explicitly, each with its own
evidence marker, and `RefusedTorn` routes to `dispatch_torn_fatal(cpu, tid, site) -> !`.

A torn dispatch means the rank-1 scheduler and the rank-2 task table disagree about who is
running. Resuming a frame, running ordinary fallback dispatch, entering WFI/HLT as though
`current` were clear, or returning to userspace would each run an arbitrary frame under an
arbitrary address space, so the fatal is the only correct disposition.

The pure mapping is `DispatchMarkOutcome::disposition()`, which is total and **injective on the
refusals** — `ResumeIncoming`, `SettleIdle`, `DeclineDequeueUndone`, `DeclineSchedulerUntouched`,
`Fatal` — so there is no value two different refusals share.
`every_mark_outcome_has_its_own_disposition` checks the mapping and the injectivity;
`every_architecture_caller_matches_all_five_outcomes_and_torn_is_fatal` counts the consumers per
arch file and asserts each of the five arms, and `dispatch_torn_fatal`, appears exactly once per
consumer.

#### F. The post-mark resume uses the token's exact identity

After `Marked(token)` the AArch64 direct-dispatch resume re-resolved the task by numeric TID for
ASID activation, saved-context/TLS restore and the pending-completion take. A replacement
incarnation that reused the TID would therefore have **its** address space activated and **its**
context copied into the outgoing frame.

`direct_dispatch_resume_incoming` now takes the `DispatchMarkToken`, and each of
`direct_dispatch_activate_asid_split`, `direct_dispatch_restore_context_split` and
`direct_dispatch_take_completion_split` resolves on the exact `{tid, asid}` pair the mark
recorded. A mismatch refuses (`AARCH64_DIRECT_DISPATCH_IDENTITY_REFUSED`) and the caller takes its
rollback/fatal path. `the_post_mark_resume_refuses_a_replacement_incarnation` runs the required
counterexample: mark A `{tid = T, asid = A}`, replace the TCB with B `{tid = T, asid = B}`,
then show nothing is activated, B's context is never handed back, and B is byte-for-byte
unchanged.

#### Census

Unchanged in every class. Three rows moved file, because the in-lock dispatch mark is now one
shared commit rather than three copies: `exec_state.rs` drops from 10 to 7 sites and
`scheduler_state.rs` rises from 1 to 4, with `commit_dispatch_selection_in_lock` carrying 3
`Cannot` sites. **29 remaining raw writes + 8 barriered sites = 37**, and
**CAN 13 / CANNOT 15 / INTO_BLOCKED 7 / FRESH_CONSTRUCTOR 1 / NON_PRODUCTION 1 / UNPROVEN 0**.

#### Status

* production executable code — **changed**, on all three architectures
* the WA3A-R1 torn `current = T` / `status(T) = Runnable` state — **eliminated**, mutation-free
* provenance reconstruction in the Group-3 cohort — **none remaining**
* dequeue rollback authority — **sealed**; a continuation cannot express it
* token CPU — **scheduler-authenticated**; the mark seam takes no `cpu`
* `RefusedTorn` — **fatal at every one of the eleven callers**
* post-mark resume — **exact-incarnation** on every step
* census — **13 / 15 / 7 / 1 / 1 / 0**, unchanged
* new broad-lock acquisitions — **none**; no task(2) → scheduler(1) inversion
* helper waiter ownership — still **zero production callers**
* `WAITER_OWNER_CENSUS_COMPLETE` — **yes**; `WAITER_OWNERSHIP_EXCLUSIVE` — **no**
* direct production default — **OFF**; NR6/NR7 claim position — **unchanged**
* canonical 199D — **OPEN**; ledger — **39 / 7 / 46**; **no new live cell**

WA3A is sealed. The next increment is the one-shot `ReservedUnstarted → LiveSpawned` TCB
protocol, which closes the final Group-3 CAN site and moves CAN 13 → 12.

---

### 6.1.37 WA3B — the one-shot spawn reservation/consumption protocol

Closes the last Group-3 `CAN` site, `spawn_user_task_from_image`, and with it the §6.1.35 C
hard-stop. Production executable code changes on all three architectures. Waiter ownership is
still wired into nothing.

#### A. What was actually wrong

Spawn's only authorization was that `register_task_with_class` is **idempotent**: handed a TID
that already had a live TCB it returned `Ok(())`, and the spawn then overwrote that task's
register context, entry point, stack, ASID, thread group and scheduler membership. A
`Blocked(EndpointReceive)` receiver was as overwritable as an idle one.

WA3A's obvious repair — "the destination TID must be absent" — was implemented and reverted,
because it is genuinely incompatible with bootstrap: all three architectures register the
supervisor / PM / init TIDs *before* spawning onto them, so the boot capability grants have a
destination CNode. The gate refused the kernel's own supervisor on an ordinary boot
(`SPAWN_REFUSED_TID_PRESENT tid=2`).

The resolution is not a better predicate. It is that "provisioned" and "live" were the same
thing, and they should not be.

#### B. The reservation lifecycle

```text
  ReservedUnstarted --claim--> Spawning --commit--> LiveSpawned (Runnable)
                         ^                 |
                         +-----restore-----+   (spawn failed; same incarnation)
                         |
                    cancel (setup failed before spawn) --> gone
```

`TaskStatus::Reserved` is a genuinely non-live status, and choosing a **status variant** rather
than a side field is what makes the invariants hold rather than be asserted: every existing site
that allow-lists statuses now refuses reservations automatically. `wake_tid_to_runnable` already
gated on `Blocked|Runnable|Running`, so ordinary wake refuses a reservation with no edit at all;
the cross-CPU wake path gained an explicit `SkippedReserved`; the reap path refuses it as
non-terminal. Only two exhaustive `TaskStatus` matches existed in the kernel, which is why the
blast radius was small enough for this to be the right representation.

| invariant | how it is enforced |
|---|---|
| not `Runnable`/`Running`/`Blocked` | a distinct status variant |
| cannot be enqueued | `refuse_enqueue_of_spawn_reservation` on both enqueue seams — the run queue carries bare TIDs, so the enqueue seam is the only possible choke point |
| cannot be dispatched | it can never be enqueued, and `DispatchIncoming` requires `Runnable` |
| cannot be woken | `Reserved` is outside every wake path's allow-list |
| cannot block / publish a waiter | blocking is reachable only for the *current* task, and it can never become current |
| owns pre-spawn resources | the reservation reuses the SAME capacity / CNode-slot / class / kernel-context provisioning as ordinary registration |

**Process identity.** `task_cnode` resolves a task's CNode through `thread_group_id`, so
`ThreadControlBlock::reserved` sets it to the OWNING process from the moment the TCB exists.
Storing `process_pid` in the reservation record while leaving `thread_group_id` defaulted to the
TID would have left the pre-spawn grants resolving to the wrong CNode —
`a_reservation_resolves_its_process_cnode_before_spawn` pins both halves.

#### C. Exact identity

`SpawnReservationToken` has private fields and no public constructor; the only way to hold one is
to have created the reservation. It carries `{tid, generation, class, process_pid}`, and the
generation comes from a monotonic kernel counter that is **never derived from the TID** — so a
token minted for an earlier occupant of numeric TID `T` cannot authorize a later occupant.
`claim_for_spawn` validates all four plus the phase atomically under one rank-2 acquisition,
before any spawn-specific mutation.

#### D. Failed spawn restores the exact baseline

"All fallible work completes before any TCB mutation" is **not** achievable here, and the audit
should say why rather than assert the convenient version: spawn binds the incoming ASID before
the fallible stack allocation and user-memory copy, because the x86_64 kernel switch-frame retry
and the stack allocator both need the target address space bound.

So WA3B takes the other permitted proof. `claim_for_spawn` captures a `SpawnBaseline` — status,
thread group, ASID, user entry, user stack top, register context, TLS pointer, CPU affinity — and
a failed spawn replays every one of them. After an ordinary returned error the reservation is
observationally identical to the pre-claim reservation: no stale ASID, no partial live identity,
nothing enqueued, and the caller's token is exactly as valid as it was.
`the_baseline_replay_restores_every_field_the_spawn_body_may_write` dirties each field and
asserts the whole TCB comes back byte-for-byte.

VM and capability cleanup on a failed spawn is **unchanged** and remains a pre-existing gap; this
stage does not make it worse and deliberately does not open it.

#### E. Cancellation

`cancel_spawn_reservation(token)` covers setup failing *before* spawn is invoked. It validates
read-only first, so a stale token, a token naming a replacement occupant, a `Spawning`
reservation and a live task are all refused with zero mutation. On success it releases the kernel
context and removes the TCB through the EXISTING cleanup primitives (`release_kernel_context`,
then the no-alloc process-CNode reap, which itself only proceeds when no other thread owns the
process). After cancellation the token names nothing.

#### F. The converted caller closure

Every production caller reserves, or consumes a reservation made earlier:

| file | callers | shape |
|---|---|---|
| `src/arch/x86_64/boot.rs` | 3 | reserve → grant → consume |
| `src/arch/aarch64/boot.rs` | 3 | reserve → grant → consume |
| `src/arch/riscv64/boot.rs` | 3 | reserve → grant → consume |
| `src/kernel/syscall/process.rs` | 4 | reserve immediately before spawn |

**13 production callers, not the 18 previously counted** — the earlier figure included six
`#[cfg(test)]` call sites. `the_production_spawn_caller_closure_is_pinned` recomputes the set
mechanically and fails if it changes; test callers go through an explicitly test-only
`reserve_and_spawn_user_task_from_image_for_test` convenience, which still goes through the real
reservation path.

#### G. Census — 38, not 37

The two movements this stage predicted hold exactly:

| class | before | after |
|---|---|---|
| CAN | 13 | **12** |
| CANNOT | 15 | **16** |
| INTO_BLOCKED | 7 | 7 |
| FRESH_CONSTRUCTOR | 1 | **2** |
| NON_PRODUCTION | 1 | 1 |
| UNPROVEN | 0 | 0 |
| **total** | 37 | **38** |

The total moved because `ThreadControlBlock::reserved` is a genuinely new status writer that did
not exist before. It is classified `FRESH_CONSTRUCTOR` alongside `new`: it fills a slot that was
`None`, so it can wake nothing — and unlike `new` it starts *not* runnable. Forcing the total
back to 37 would have meant hiding either it or spawn's departure from the raw-write set, which
is exactly what the census exists to prevent. `spawn_user_task_from_image` now writes no status
at all; it is tracked as a reservation-barriered site, the same way WA3A's eight are tracked as
transition-barriered.

Composition: **29 raw writes + 8 transition-barriered + 1 reservation-barriered = 38.**

`WAITER_OWNER_CENSUS_COMPLETE=yes` and `WAITER_OWNERSHIP_EXCLUSIVE=no` both stand.

#### Status

* production executable code — **changed**, on all three architectures
* bootstrap — **reserve → grant → consume** on x86_64, AArch64 and RISC-V
* spawn overwriting an arbitrary existing TCB — **impossible**; registration idempotence is no
  longer authorization anywhere
* stale tokens — cannot consume, cancel, or affect a reused TID
* reserved tasks — non-live, non-enqueueable, non-dispatchable, non-wakeable
* CAN **13 → 12**; CANNOT **15 → 16**; total **37 → 38** (disclosed above)
* new broad-lock acquisitions — **none**; no task(2) → scheduler(1) inversion
* helper waiter ownership — still **zero production callers**
* direct production default — **OFF**; canonical 199D — **OPEN**; ledger — **39 / 7 / 46**
* **no new live cell**

Spawn work stops here. The next stage is production endpoint-waiter ARM/RETIRE wiring, which
must create the first real production callers of the WA2A ownership primitive.

---

### 6.1.38 WA3C1 — generation-bearing waiter record, central removal, and the `destroy_endpoint` repair

WA3C set out to wire the WA2A ownership primitive into the live waiter lifecycle. It was **split**,
because the strict single-waiter publication that exact ownership requires turned out to conflict
with a semantic the kernel actively depends on. WA3C1 is the half that is independently correct
and independently useful; WA3C2 owns the semantic question.

#### A. Why the split — the proven blocker

Exact ownership needs strict publication: `arm_current` refuses an occupied ownership slot, so a
silent "last receiver wins" replacement would strand the previous blocked receiver with neither a
waiter nor an owner. Making publication strict produced a **reproducible hang** in
`vfs_file_grant_ro_relay_preserves_transferred_cap`. The same test passes in ~0.03 s at the
accepted base and ~0.08 s under WA3C1, so the hang is attributable to strict publication and
nothing else.

That is not an isolated test. Waiter replacement is *deliberately exercised* by a cohort:

| test | what it pins |
|---|---|
| `replacement_publishes_and_is_not_removable_by_stale_identity` | a replacement survives a stale identity clear |
| `waiter_replaced_by_other_tid_rejects_claim` | a claim against a replaced waiter is refused |
| `replacement_waiter_rolls_back_zero_wake` | replacement rollback wakes nobody |
| `replaced_restore_never_strands_never_clobbers` | restore neither strands nor clobbers |
| `d_reply_vs_endpoint_replacement_stale_claim_rejected` | reply-vs-endpoint replacement ordering |
| `c15_waiter_replacement_before_fire` | replacement before a timeout fires |
| `stage199d_delivery_projection_differential` (35 tests) | the delivery projection differential |

Replacement is therefore a **contract**, not an accident, and the relay, direct-request,
direct-reply and reply-timeout paths each build rollback behaviour on it. Deciding whether YARM
should keep it is a design question that must be answered from those contracts and from the relay
hang — not settled as a side effect of wiring ownership. WA3C1 changes none of it.

#### B. What WA3C1 actually changes

**The authoritative waiter record is generation-bearing.** `endpoint_waiters` stores
`EndpointWaiterRecord { receiver, wait_generation }` instead of a bare `ReceiverWaiterIdentity`.
The generation lives *in* the published record rather than in a parallel array, so the waiter and
its incarnation have one lifetime — there is no second field to update a moment later, or forget.
Narrow projections (`endpoint_waiter_identity`, `tid()`, `asid()`) keep the many `{tid, asid}`
callers off the storage layout.

**A fresh blocked-receive generation per real cycle.** `recv_block_phase_b_task` mints it with
`checked_add(1)` under task rank 2, in the same acquisition that marks the task `Blocked`, and it
is threaded through `RecvBlockPhasePlan` into Phase C — never re-read later by bare TID. Wrapping
would let a stale record compare equal to a newer one, which is the exact confusion the generation
exists to prevent, so exhaustion fails closed and the scheduler/task block is unwound coherently.
This is the only new publication failure WA3C1 introduces.

**One central removal body.** `remove_endpoint_waiter_at` owns the three things that must happen
exactly once per departing waiter — slot clear, direct-ack lease release, census unlink — and
`take_endpoint_waiter`, `clear_endpoint_waiter_if_identity` and
`clear_endpoint_waiters_for_identity` all delegate to it. `remove_endpoint_waiter_exact` is added
for callers that already hold the record, so the generation is not discarded where it is known.
The direct-ack lease key is deliberately **unchanged** — WA3C1 changes the waiter record, not the
lease contract.

#### C. Two real production defects fixed

1. **Displacement leaked a direct-ack lease.** `set_endpoint_waiter` replaced the record without
   releasing the displaced waiter's lease. A replaced waiter is a departing waiter; its lease now
   retires with it.
2. **`destroy_endpoint` bypassed the waiter lifecycle entirely.** It did
   `ipc.endpoint_waiters[endpoint_idx] = None;` — a raw slot write — and then advanced
   `endpoint_generations`. So it never released the lease and never unlinked the census, and the
   leak was *permanent*, because the lease is keyed on the generation the next line advanced past.
   It now removes through the central lifecycle while the OLD generation is still authoritative,
   and only then advances.

#### D. The stranded receiver

The same function also discarded a parked receiver without waking it, leaving it
`Blocked(EndpointReceive)` on an endpoint that no longer existed, with nothing that could ever
wake it. WA3C1 snapshots the complete record under IPC rank 3, releases the lock, and wakes the
receiver **only** if `{tid, asid, wait_generation, Blocked(EndpointReceive)}` all still match.

This makes `destroy_endpoint` a **new production caller of `wake_tid_to_runnable`** — recorded in
the pinned caller set rather than suppressed. It is safe because it is exact in every dimension: a
replacement task that reused the TID under a different ASID is refused by the ASID compare; a
receiver that already completed is refused by the status compare; and a receiver that has since
re-blocked under a newer generation is refused by the generation compare. No numeric-TID-only
resurrection is possible.

#### E. Ownership remains dormant

Production callers of all six ownership operations — `arm_current`, `claim`, `consume`, `cancel`,
`restore`, `retire_current` — remain **zero**, pinned by guard. The record WA3C1 introduces is the
representation a future `WaiterKey` will be derived from, but nothing derives one yet.

#### Census

Recomputed mechanically and **unchanged**: **CAN 12 / CANNOT 16 / INTO_BLOCKED 7 /
FRESH_CONSTRUCTOR 2 / NON_PRODUCTION 1 / UNPROVEN 0, total 38.** The generation write is
`tcb.blocked_recv_generation`, not a `TaskStatus` write, so it introduces no new status authority.
The one census-relevant movement is the new `wake_tid_to_runnable` caller above.

#### Status

* production executable code — **changed**
* waiter representation — **generation-bearing**
* last-receiver-wins — **preserved**; the replacement cohort passes unchanged
* waiter removal — **centralized**; lease + census settled exactly once
* displacement lease leak — **fixed**
* `destroy_endpoint` raw clear / lease leak / census drift / stranded receiver — **fixed**
* ownership ARM / RETIRE / CLAIM / settle production callers — **0**
* `WAITER_OWNER_CENSUS_COMPLETE` — **yes**; `WAITER_OWNERSHIP_EXCLUSIVE` — **no**
* direct production default — **OFF**; canonical 199D — **OPEN**; ledger — **39 / 7 / 46**
* **no new live cell**

WA3C2 begins with the semantic investigation: keep waiter replacement, or move to strict
single-waiter publication — decided from the relay hang and the DirectRequest / DirectReply /
reply-timeout replacement contracts, before ownership ARM/RETIRE is made live.

---


## 7. Method and limits

* The census is textual over the source tree at `757993b`, with whole-file test modules
  (`tests.rs`) and post-`#[cfg(test)] mod tests {` regions excluded, and comment-only lines
  excluded. `LOCK_ORDER_LAST_RANK.with(…)` was manually excluded as a `thread_local!`
  false positive.
* Live-evidence rows cite seals recorded in commit messages and stage reports; **no QEMU
  was run for this audit**, so every live claim is inherited, not re-verified. Rows marked
  "not earned" / "0 live cells" are the ones where the inherited record explicitly refuses
  the seal.
* Hosted evidence was re-executed for this audit (§0) and is first-hand.
* Canonical stage identities in §3 are assigned by this audit and are **not** the
  historical labels. The mapping is one-directional: canonical → historical evidence.

---

## 8. Related canonical documents

| Topic | Owner |
|-------|-------|
| Canonical stages + roadmap | `doc/KERNEL_UNLOCKING.md` |
| Lock architecture + broad-lock census | `doc/KERNEL_LOCKING.md` |
| IPC / reply / timeout / ServerDies state | `doc/IPC.md` |
| Active syscall contracts | `doc/SYSCALL_ABI.md` |
| Hosted / live validation rules | `doc/KERNEL_TEST_RULES.md` |
| Current verified state + blockers | `doc/STATUS.md` |
| Accepted seals + milestones | `doc/PROJECT_HISTORY.md` |
| Per-architecture return / scheduling / live proof | `doc/ARCH_X86_64.md`, `doc/ARCH_AARCH64.md`, `doc/ARCH_RISCV64.md` |
| Document ownership | `doc/DOCUMENTATION_MAP.md` |


### 203C-XFR / 199G-B3 — x86_64 queue-advance first resume, and NR 5 off the terminal dispatcher. DELIVERED. CENSUS-DELTA 0.

**`IpcRecvTimeout` (NR 5) now blocks, switches and resumes off the broad lock on all three
architectures. NR 5 terminal edges 3 → 0. The census remains 2 / 0 / 2, so this is CENSUS-DELTA 0
— the prerequisite 199G/U9 named.**

**The receive ABI model is corrected by live evidence.** NR 5 is not inherently register-only.
`handle_ipc_recv_result_with_empty_error` — NR 5's own immediate-success owner — computes
`recv_v2_meta_written = meta_ptr != 0 && meta_len >= IPC_RECV_META_V2_ENCODED_LEN` from syscall
arguments 4/5 and writes the 40-byte metadata struct, with `ret0 = 0`, whenever a buffer is
supplied. `RecvRequest::from_ipc_recv_timeout` hard-codes `RecvMetaTarget::None`, but that is a
planning artifact that never reaches a writeback, and the live `yarm-user-rt::ipc_recv_with_deadline`
wrapper always supplies a metadata buffer and reads the struct back. The blocked contract now reads
the SAME predicate the immediate contract reads, in the broad handler and in the pre-lock route
alike, so a receive that parks is owed exactly what the same arguments would have been owed had a
message been waiting. `RecvAbiVariant` therefore names a PROJECTION SHAPE, not a syscall number:
`RecvV2` is the metadata-carrying projection and `LegacyTimeout` the register-only one, and NR 5
selects between them from its caller's own contract. Both projections are tested; live evidence
truthfully reports `recv_v2 > 0` and `register_only = 0`, because every current userspace caller
supplies a metadata buffer.

**The x86_64 blocker was an admission screen asking the wrong question.** `queue_advance_admit_split`
screened an `ExactTokenResume` candidate on `kernel_context.initialized`, with a comment asserting
that a never-run task "takes the FIRST-RESUME TRAMPOLINE — which is the stash path". Both halves are
contradicted by the source. That trampoline (`yarm_kernel_thread_switch_trampoline`,
`FIRST_RESUME_STASH`) is the KERNEL-THREAD `switch_frames` first resume and switches back to the
outgoing task; it is not how any user task enters ring 3. And production user tasks never get an
initialized kernel context at all — only `BOOTSTRAP_FIRST_USER_TID` and `BOOTSTRAP_SUPERVISOR_TID`
do, as a Stage-119 D6 proof arrangement, which is exactly why `build_dispatch_switch_plan_locked`
records "context switching for these tasks happens entirely via trap-frame restore; switch_frames is
not called". The screen therefore refused every service task in the system and admitted only tid 1
and tid 2. Measured: NR 5 was refused `IncomingUnavailable` 2/2 on the core profile and 38/38 on the
reply-timeout and fat-block profiles, while NR 2 committed 61 times in the same boot because its
candidate happened to be tid 1 or tid 2.

**No new startup convention was built.** x86_64 has owned a first-resume convention since long
before this stage: `write_task_gprs_to_saved_regs` selects between delivering a never-run task's
startup ABI through the System V argument registers (rdi, rsi, rdx, rcx, r8, r9) and restoring a
resumed task's GPR snapshot verbatim, on every broad-lock task switch, and
`flush_trap_context_to_iret_frame` then patches rip/rsp/rflags before `iretq`. 203C-XFR lifts the
predicate that owner already used onto `UserRegisterContext::is_first_resume_shape`, so ADMISSION can
ask the same question; the arch writeback now calls it rather than keeping a second copy.

**One policy owner, one apply owner.** `classify_incoming_resume_convention` returns `ExactToken`
for a committed continuation, `X86FirstResume` for a never-run task with a complete seeded startup
snapshot — bound ASID, non-zero entry and stack, task id in `arg0`, zero GPR file, unconsumed
one-shot latch — and a refusal otherwise. Every refusal is raised at admission, before any mutation,
which is what keeps the post-dequeue `d2_resume_refused_fatal` unreachable. The
`StashedKernelSwitch` arm is untouched, and the classifier does not fork by architecture, so AArch64
and RISC-V keep the admitted set `asid.is_some()` gave them. Admission classifies the peeked
candidate; because a higher-priority wake can displace it before the authoritative dequeue,
`x86_post_lock_resume_marked_incoming` re-asks the same owner about the task actually selected and
consumes the one-shot startup latch in the same rank-2 acquisition. A refusal there is the existing
`Context` refusal with its existing exact rollback — never reinterpreted as a first resume. No new
refusal variant, no fabricated identity or dispatch token, and no first-resume logic in trap entry.

**A second live defect, on RISC-V.** The bridge captured the outgoing user context for a committed
queue advance from `futex_wait_dispatch_outgoing` alone, which is empty when the route published the
D2-RECV deferral — so a committed NR 5 logged `outgoing=<none> captured=0`, the parked receiver kept
a saved context still describing its trapping `ecall`, and the later exact-token resume re-entered at
the wrong pc and took an instruction page fault (`arch_code=0xc`), hanging the boot. It now takes the
identity from whichever deferral the route actually published; the two are mutually exclusive within
one trap, and `d2_recv_dispatch_outgoing` is the same accessor the bridge's own D2-recv drain reads.
x86_64 and AArch64 need no such capture and did not get one: `syscall` saves the address of the
instruction AFTER the trap in RCX, so their saved `rip` is already past the syscall.

**Live evidence, all three architectures green.** x86_64 core: `IncomingUnavailable` 2 → **0**,
`IPC_RECV_BLOCK_SPLIT_DONE` 3 → **5**, and two never-run tasks entered ring 3 through the new
classification (`X86_QUEUE_ADVANCE_FIRST_RESUME tid=3 entry=0x4020f0 sp=0x7fffff7fff68 arg0=3`,
`tid=1 entry=0x4023d0 arg0=1`), with the blocked receiver later resumed by the D2-recv drain and
issuing its next receive. x86_64 reply-timeout: `IncomingUnavailable` 38 → **0**, split commits
61 → **99**, 38 first resumes. x86_64 fat-block: green. Zero refused resumes, zero panics, zero
double faults, zero unknown traps, zero fail-closed settlements, zero page faults, zero syscall
refaults. AArch64 core: green, NR 5 commits, 2 first-resume admissions. RISC-V core: green, 75 NR 5
split commits all `captured=1`, 75 `U8_RECV_TIMEOUT_SETTLED arch=riscv64 broad_lock=0`.

**Pre-existing, exact-base-deferred.** `qemu-ipc-reply-timeout-x86_64-retirement-smoke.sh` remains
red with the already-established **byte-identical 5/5 signature**, compared line-for-line against an
isolated `612339b` worktree. It is not target evidence and is neither caused nor repaired here.

**Unchanged.** Lock-rank order, the D3 unmap-before-ACK-before-reclaim fence, terminal-fault routing,
COW, demand PageFault, Spawn/Fork/Exit, endpoint creation, the futex features, RPi5 and WA3C2 waiter
ownership are untouched. No new syscall, ABI lane, cap slot, script, workload, selector, marker
family or generic seam file. NR 2 and FutexWait keep their admission semantics and still route
through the one `queue_advance_select_step_split` selection owner; NR 2 is deliberately still not on
the RISC-V whitelist. NR 1 (`IpcSend`) is untouched. **The census remains 2 / 0 / 2** — both terminal
acquisition sites keep residual classes, so neither is retired, and ***U9 remains OPEN.***

### U9-QA — the off-lock queue-advancing dispatch prerequisite. DELIVERED. CENSUS-DELTA 0.

**U9-QA prerequisite DELIVERED. U9-QA — CENSUS-DELTA 0 prerequisite.** U9-QA builds the
transaction a terminal dispatcher would need in order to be retired, and wires the consumers whose
evidence qualifies. It removes no acquisition: the census stays **2 / 0 / 2**, because residual
fallback classes still reach both terminal acquisitions. **Only the two terminal dispatchers
remain counted** — `trap_entry.rs` Phase-2 dispatch and its RISC-V counterpart.

**One queue-advance owner — scope stated exactly.**
`SharedKernel::queue_advance_select_step_split` is the single off-lock selection implementation
**for the U9-QA queue-advance consumers**: it takes rank 1 once, authenticates the trap CPU
against the authoritative dispatch CPU before any mutation, and calls the same
`Scheduler::dispatch_next_selection_on` the broad path calls. Three consumers delegate to it —
`futex_wait_dispatch_step_mut`, `yield_dispatch_step_mut` and `queue_advance_commit_split` — and
none performs a dequeue of its own.

This is NOT a tree-wide claim, and the difference matters. Three pre-existing per-class seams —
`d6_genuine_local_dispatch_step_mut`, `d2_recv_dispatch_step_mut` and `d2_send_dispatch_step_mut`
— still call `dispatch_next_selection_on` inline, each with its own live-proof guards; U9-QA did
not touch them, and unifying them is separate work. The deferred
`local_dispatch_step_split_selection` in `scheduler_state.rs` likewise remains not live-wired. `queue_advance_admit_split` / `queue_advance_commit_split`
are the admit/commit halves: every refusal is raised before the first mutation, and the commit
cannot refuse.

**The apply convention is explicit.** `QueueAdvanceApply` distinguishes `StashedKernelSwitch`
(the Stage 117 plan stash, x86_64/AArch64 only) from `ExactTokenResume` (what the FutexWait,
Yield and D2 drains actually do on all three architectures). The two stash-specific refusals are
scoped to the stash convention; scoping them is what let RISC-V in. The resumability screen is
per-convention and per-architecture: only x86_64 requires a restorable saved context, because a
never-run task there takes the first-resume trampoline — which is the stash path.

**Delivered consumers.**

| Consumer | Architectures | Route |
|---|---|---|
| FutexWait (NR 9) | x86_64, AArch64, RISC-V | PRE-LOCK: publishes its block off the broad lock, returns `QueueAdvanceCommitted`, skips the broad dispatcher, settles through its existing deferral/drain |
| Timer preemption (Yield) | x86_64, AArch64, RISC-V | selection unified onto the one owner; the advance was already off-lock via Stage 192B |

The pre-lock split seam answers with three meanings — `NotHandled`, `Complete(..)`,
`QueueAdvanceCommitted` — and the third is what makes a switching class expressible: falling back
would re-execute the syscall on an already-blocked task, and early-returning would return through
the parked caller's own frame. `TrapPathWindow` is the single owner of the trap-path-active
window on both the shared and RISC-V bridges.

**The RISC-V restore was PRE-EXISTING and REUSED, not newly built.** It was NOT written by
U9-QA: `direct_dispatch_resume_incoming` and the `riscv64/boot.rs` bridge write-back are its
PRE-EXISTING, live-proven owners, and U9-QA fixed admission rather than restoration: the first does
SATP activation, exact saved-context apply and exact parked-completion consumption; the second is
the one frame writer and the ONE async-preemption tag consumer, selecting exactly one of the four
resume conventions. U9-QA fixed ADMISSION, not restoration. Writing a second restore would have
recreated the two-consumer ambiguity canonical 199E-R2 measured (407 tags published, 407 consumed
at the wrong seam, 0 of 187 switching write-backs authorized).

**FutexWait parks no blocked-syscall completion.** Its result is written into the outgoing frame
before the switch, so there is nothing for a resume boundary to consume for that class.

**NOT retired, and why.**

* **Timer entry — WIP-9 was selection-owner unification rather than timer retirement.**
  `TimerInterrupt` entry REMAINS BROAD: the tick, the IPC timeout collector and ten diagnostic
  hooks still run inside the broad arm. Five of the ten hooks have no other call site, so
  returning early for a non-preempting tick would silently stop them running. Claim/ack and
  re-arm are *not* blockers — `hal_adapters` already exposes them lock-free. **No
  timer-preemption dequeue was witnessed live**: `YIELD_DISPATCH_DEQUEUE_OK` is 0 in all three
  core smokes, so no timer-preemption live claim is made.

  **CORRECTION, recorded by U9-TM.** This bullet originally named a second blocker: that
  `process_ipc_timeout_deadlines` had "no split twin (~210 lines across ranks 2/3/1)". **That
  claim was false.** The function owns zero timeout classes. Its body begins with an
  unconditional `continue;` above an `#[allow(unreachable_code)]`, because U7 and canonical 199E
  had already retired all three IPC timeout classes off-lock to `run_due_ipc_timeout_work` ->
  `collect_due_ipc_timeout_work` -> `drain_{reply,send,recv}_timeout_post_work`, driven post-lock
  from both trap wrappers. The surviving body is a preserved unreachable no-op, not live work.
  The original claim was made from the signature and header comment without reading the body;
  the correct reading is recorded here so no later increment re-derives the phantom blocker.
* **`Unknown` user exception.** No live witness on any architecture. Not delivered.
* **Terminal user PageFault.** A live witness exists (AArch64 core smoke: user read at `0x0`,
  `PAGE_FAULT_UNHANDLED` -> fault report -> replacement). It is still NOT routed: terminality
  cannot be classified before mutation, because the classification IS the recovery attempt —
  `try_handle_cow_fault` and `try_handle_demand_page_fault` both take `&mut self` and mutate as
  part of deciding. A pure predicate would need demand-region decomposition or a COW primitive,
  both out of scope.
* **Blocking IpcRecv.** Gated behind a task-fault delivery that did not ship; not inspected.

***U9 remains OPEN*** and direct-IpcCall production remains OFF
(`ipccall_direct_production_enabled()` is `const false`).

**Still deferred, unchanged by this prerequisite:** futex requeue, `WAIT_BITSET` and priority
inheritance; recoverable demand/COW PageFault VM decomposition; timer-timeout decomposition;
Spawn/Fork/Exit; RPi5; WA3C2; and direct-IpcCall production. No stage status changes merely
because this prerequisite was delivered — U9-QA is CENSUS-DELTA 0, so the canonical stage
arithmetic is unchanged.

### U9-TM — the default off-lock TimerInterrupt checkpoint. DELIVERED. CENSUS-DELTA 0.

**U9-TM default timer checkpoint: DELIVERED. U9-TM — CENSUS-DELTA 0 prerequisite.** What is
DELIVERED is the checkpoint, not the objective, and the two must not be conflated. U9-TM's
objective was to remove `TimerInterrupt` as a reason either terminal dispatcher remains
reachable; that objective is NOT met, because two residual classes still enter the broad arm.
What the checkpoint delivers is this: with all five timer-only proof knobs off — the default
production configuration — a non-preempting `TimerInterrupt` executes its tick and the production
timeout work entirely off-lock, with exact timer completion. Two residual classes still enter the
unchanged broad timer arm, so the census stays **2 / 0 / 2** and only the two terminal
dispatchers remain counted.

**The timeout collector was already retired — the blocker was phantom.**
`process_ipc_timeout_deadlines` owns **zero** timeout classes. Its body opens with an
unconditional `continue;` above an `#[allow(unreachable_code)]`: U7 and canonical 199E had
already moved all three IPC timeout classes off-lock to `run_due_ipc_timeout_work` ->
`collect_due_ipc_timeout_work` -> `drain_{reply,send,recv}_timeout_post_work`, driven post-lock
from both trap wrappers. The surviving body is a preserved unreachable no-op. No second collector
was written and no settled timeout semantics were reimplemented; the off-lock pipeline is
delegated to as-is. The earlier "~210 lines across ranks 2/3/1" blocker recorded under U9-QA was
a misreading of the signature and header comment without the body, and is corrected above.

**The five timer-only proof hooks are NOT relocated. This is a temporary proof-mode fallback.**
By explicit decision, this increment relocates none of them. Instead `timer_proof_hooks_armed()`
pins all five knob terms — `cap_cnode_enabled`, `fault_delivery_enabled`,
`spawn_lifecycle_enabled`, `global_state_enabled`, `smp_ready_enabled` — and their exact
negations. If **any** knob is armed, the split timer route refuses **before claim, tick or any
other mutation** and the unchanged broad timer arm runs, attributed on the wire as
`TIMER_SPLIT_REFUSED cpu=<n> reason=proof_hooks_armed`. A source-discovering guard fails the
hosted suite if a sixth timer-only hook is added without extending the gate, so a new hook
cannot silently bypass the refusal. **All five proof profiles are marker-identical to the U9-QA
base `6a21e07`** (cap_cnode 20/232, fault_delivery 13/13, spawn_lifecycle 11/82, global_state
10/13, smp_ready 28/29 — `diff` clean on every one), so the fallback is exact rather than
approximate. Relocating the hooks remains open work; until it lands, this is proof-mode
fallback, not TimerInterrupt retirement.

**The rank-1 split tick — delivered by TM1.** TM1 is the increment that built this tick
transaction; TM2 wired the route that consumes it. `Timer::would_preempt_next()` is a pure predicate
(`ticks_remaining == 1`) that mutates nothing.
`SharedKernel::scheduler_tick_if_no_switch_split_mut(cpu)` takes rank 1 alone, asks the predicate
**before** `tick_and_check()`, and returns `None` without having ticked when the next tick would
preempt. A `debug_assert` pins that the taken branch never observes `should_preempt`.

**One indivisible timer completion.** For a committed tick the split route owns the tick, IRQ
acknowledgement and the re-arm together, in that order — the rank-1 tick, then
`acknowledge_interrupt`, then `program_timer_deadline` with the same deadline constant the broad
arm passes — and attests `TIMER_SPLIT_TICK_OK cpu=<n> tick=<t> preempt=0 rearm=1`. Both calls are
the same free functions `Hal::acknowledge_interrupt` and `Hal::program_timer_deadline` delegate
to. On RISC-V the single SBI `set_timer` both clears the pending condition and programs the next
deadline: it IS the completion, and there is no separate end-of-interrupt. The broad arm never
re-executes any of the three for a committed tick.

**`PostWorkCommitted` — a fourth disposition, and why it was required.** `Complete(..)` would have
skipped the post-lock drain, and `QueueAdvanceCommitted` carries publication semantics a
non-preempting tick does not have. So the pre-lock split seam now answers with four meanings —
`NotHandled`, `Complete(..)`, `QueueAdvanceCommitted`, `PostWorkCommitted`. Under
`PostWorkCommitted` the broad dispatcher is skipped but control falls through to the single
existing drain, so production timeout work still runs. **The branch discriminator is the typed
disposition — never a nonempty stash.** Both bridges gate on
`queue_advance_committed || post_work_committed`; the shared bridge attributes the skip as
`QUEUE_ADVANCE_BROAD_DISPATCH_SKIPPED cpu=<n> reason=timer_post_work_committed`, while the RISC-V
bridge emits that marker only for the publication case, so its timer skip carries no marker of
its own — which is why the RISC-V row below records no broad-skip count. `TrapPathWindow` remains
the single owner of the trap-path-active window on both bridges.

**Live evidence — head of `wip/u9-timer-entry`.**

| Profile | Split ticks | Broad skipped | Refused (proof) | Refused (would-preempt) | Broad `SCHED_TICK` |
|---|---|---|---|---|---|
| x86_64 core | 73 | 73 | 0 | 0 | 0 |
| aarch64 core | 3 | 3 | 0 | 0 | 0 |
| riscv64 core | 1370 | — | 0 | 117 | 4 |

Each of the five knob profiles shows 71–74 proof refusals, 0 split ticks and the broad arm
running.

**NOT retired, and why.**

* **Preempting ticks remain broad — no live evidence exists.** Zero `preempt=1` across 77
  recorded profiles: **no existing profile live-witnesses a timer-driven dequeue**, so there is
  no evidence on which to retire the preempting tick. Rather than manufacture a workload,
  selector or marker to produce one, a would-preempt tick is refused **atomically before
  mutation** and takes the unchanged broad route
  (`TIMER_SPLIT_REFUSED cpu=<n> reason=would_preempt`). RISC-V records 117 such refusals, so the
  refusing branch is itself live-exercised even though the preempting tick is not retired.
* **Proof-knob ticks remain broad**, per the decision above.

**`TimerInterrupt` is therefore NOT fully retired** while either fallback remains, and neither
terminal acquisition loses a reason to exist: the runtime census is unchanged at **2 / 0 / 2**.
***U9 remains OPEN*** and direct-IpcCall production remains OFF
(`ipccall_direct_production_enabled()` is `const false`).

**Still deferred, unchanged by this prerequisite:** futex requeue, `WAIT_BITSET` and priority
inheritance; recoverable demand/COW PageFault VM decomposition; timer-timeout decomposition;
Spawn/Fork/Exit; RPi5; WA3C2; and direct-IpcCall production. No stage status changes merely
because this prerequisite was delivered — U9-TM is CENSUS-DELTA 0, so the canonical stage
arithmetic is unchanged.

### U9-PF — PageFault classification and the witnessed routing matrix. PARTIAL / FOUNDATION. CENSUS-DELTA 0.

**U9-PF classification prerequisite: PARTIAL / FOUNDATION. U9-PF — CENSUS-DELTA 0
prerequisite.** Delivered: the §1 derivation, the pure Phase-A classification, the single
routing-matrix owner and the §7 demand blocker record. **NO PageFault production route is
retired.** Nothing has been moved off the terminal broad dispatchers — the two witnessed transactions
themselves are NOT built — so the census stays **2 / 0 / 2** and both terminal acquisitions keep
every reason they had. The derivation is recorded because it overturns three premises that later
increments would otherwise re-derive.

**Where PageFault is handled today.** One arm, `KernelState::handle_trap_entry`'s
`TrapEvent::PageFault(fault)` in `fault_state.rs`, reached only inside the broad dispatcher. It
attempts COW first (write faults only), then demand, then falls through to
`PAGE_FAULT_UNHANDLED` + `fault_current_task_for_fault`.

**FINDING 1 — the recovery verdicts ARE purely classifiable; U9-QA's blocker was overstated.**
U9-QA recorded that terminal PageFault could not be routed because "terminality cannot be
classified before mutation, because the classification IS the recovery attempt". That is **too
strong**. Both verdict predicates are `&self` and mutate nothing:

| Predicate | Signature | Purity |
|---|---|---|
| `is_cow_page` | `(&self, Asid, VirtAddr) -> bool` | pure read of `memory.cow_pages` |
| `fault_addr_in_demand_backed_region` | `(&self, tid, addr) -> bool` | pure read of brk bounds + `user_stack_top` |

Every `Ok(false)` decline in **both** `try_handle_cow_fault` and `try_handle_demand_page_fault`
is reached **before that function's first mutation**. The `&mut self` on each is required for the
RECOVERY, not for the VERDICT. A pure Phase-A classifier is therefore extractable.

**FINDING 2 — but a demand attempt that returns `Ok(true)` can still route terminal.** After
`try_handle_demand_page_fault` returns true — having allocated a frame, mapped a page, repaired
intermediate PTEs and flushed the TLB — the caller re-verifies with `pte_ok && hw_demand_ok`. If
that verification fails, control **falls through to `PAGE_FAULT_UNHANDLED` and terminates the
task**. So "recovery attempted" is not "recovery succeeded", and any split demand route must
treat a true return as a COMMITTED-MUTATION state whose terminal settlement is
`QueueAdvanceCommitted` — never a broad fallback.

**FINDING 3 — the demand-page class has NO live witness on any architecture.** Measured at base
`adcf229` with fresh matched artifacts:

| Class | x86_64 | AArch64 | RISC-V |
|---|---|---|---|
| COW, `path=private_copy` | **2** (`VM_COW=1` profile) | 0 | 0 |
| COW, `path=already_writable` | 0 | 0 | 0 |
| Demand page | **0** | **0** | **0** |
| Terminal user PageFault | 0 | **1** (core profile) | 0 |

The x86_64 COW witness is the full transaction — `VM_COW_PHASE_METADATA` →
`VM_COW_PHASE_FRAME_ALLOC` → `VM_COW_PHASE_PT_UPDATE` → `VM_COW_PHASE_TLB_FLUSH` →
`VM_COW_DONE path=private_copy` → `PAGE_FAULT_HANDLED_COW` — twice, in ASIDs 1 and 13. The
AArch64 witness is the mandatory one: `PAGE_FAULT_ENTRY tid=1 addr=0x0 access=Read` →
`PAGE_FAULT_UNHANDLED`, exactly once. The plain x86_64 core, RISC-V core, `FAULT_DELIVERY` and
`SPAWN_LIFECYCLE` profiles produce **zero** page faults of any class.

**Consequent scope bound.** Under the standing rule that an architecture lacking an existing
witness keeps its route unchanged rather than having proof manufactured:

* COW is routable on **x86_64 only**;
* terminal user PageFault is routable on **AArch64 only**;
* the demand-page transaction is **not routable anywhere** — it cannot be live-proven, so §3's
  transaction would ship unwitnessed;
* RISC-V has no routable PageFault class at all, and decodes only load (13) and store (15) page
  faults — it has no `Execute` PageFault class.

**FINDING 4 — the fault-delivery proof hook does not use the fault transactions.**
`maybe_run_fault_delivery_proof` builds a **synthetic** identity (`tid=0xF17E0001`,
`addr=0xDEAD0000`) and a **scratch endpoint**, then exercises the report encode and send. It calls
`try_handle_cow_fault`, `try_handle_demand_page_fault`, `is_cow_page` and
`fault_addr_in_demand_backed_region` **zero** times. Its only fault-owner call is
`fault_current_task()`. So converting it "to use the new owner-local fault transactions" is
founded only for the TERMINAL transition; there is no demand or COW recovery in it to convert,
and relocating it cannot be justified by that premise alone.

**Other recorded facts.** `FaultInfo` carries `{addr, access}` only — **no user/kernel origin
bit** — and the PageFault arm performs no origin test; the sole kernel-space guard is
`page >= KERNEL_SPACE_BASE` inside the demand handler. `try_handle_cow_fault` carries exactly
three revoke obligations (`resolve_phys`, `copy_frame`, `remap` failures), all currently through
broad `revoke_capability_in_cnode`. The demand handler's `alloc_anonymous_memory_object()?`
followed by `map_user_page_in_asid_with_caps(...)?` has **no revoke on the map failure path**.

**Delivered: the pure Phase-A classification.** `KernelState::classify_page_fault_split(&self,
cpu, FaultInfo)` yields `PageFaultClass` — `CowCandidate`, `DemandCandidate`,
`TerminallyUnhandled`, `KernelOrAbsentTask` — plus `PageFaultFacts { cpu, tid, asid, page,
access, mapping_present, mapping_writable, cow_marked, demand_region }`. It takes `&self`, so
PTE, task, capability and refcount mutation is not expressible and no allocation can occur, and
it reproduces the broad arm's ORDER exactly (COW first and only for writes, then the demand
screen, then the terminal fall-through) so split and broad can never disagree about a fault's
class. `CpuId` is an explicit parameter; there is no ambient `current_cpu` read.

**Identity.** `ThreadControlBlock` carries NO per-task incarnation counter — only per-purpose
generations (`blocked_recv`, `blocked_send`, `async_preempt`, `reply_record`). The authoritative
fault coordinate is therefore `{tid, asid}`, exactly as both existing handlers use it: a reused
numeric TID in a fresh address space carries a different ASID. No new generation field was
invented, and no privilege-origin bit was invented either.

**Delivered: the routing matrix, in one evaluator.** `page_fault_route_for(arch, class)` takes
architecture as a parameter rather than reading `cfg!`, so the matrix is exhaustively testable
for all three ports from the hosted suite:

| Architecture | Class | Route |
|---|---|---|
| x86_64 | `CowCandidate` | `SplitCow` (2 live witnesses at base) |
| AArch64 | `TerminallyUnhandled` | `SplitTerminal` (1 live witness at base) |
| any | `DemandCandidate` | **`Broad`** — zero witnesses anywhere |
| all other pairs | — | `Broad` |

**Both witnessed classes still execute on the unchanged broad path.** The matrix names the route
each would take once its transaction exists; it does not move either today. The x86_64 COW
witness (`VM_COW=1`, 2 × `path=private_copy`) and the AArch64 terminal witness (tid 1, read at
`0x0`) both still enter the terminal broad dispatcher exactly as they did at base `adcf229`, and
the broad `TrapEvent::PageFault` arm is byte-unchanged — the U9-PF diff is purely additive, with
zero removed production lines. No PageFault production route is retired by this prerequisite.

**NOT delivered, and what remains.** The `SplitCow` and `SplitTerminal` transactions are declared
in the matrix but not yet wired: no fault takes either route today. Building them requires a
split fault-report emitter and a split fault-policy read, which do not exist yet — the other
seams they need (`block_current_on_cpu_split`, `with_task_tcbs_split_mut`, `with_ipc_split_mut`,
and the U9-QA queue-advance owner) already do. Until both transactions ship and are live-proven,
`TimerInterrupt`'s fault-delivery proof hook is NOT relocated and the timer broad-proof blockers
remain **five**, unchanged.

**§7 — the demand-page blocker, pinned as an UNRESOLVED prerequisite.** Demand recovery is not
implemented and no demand route is claimed. Two guards hold the line: every demand candidate is
asserted to stay `Broad` on every architecture, and the missing rollback is pinned directly. The
second guard is deliberately written to FAIL if the rollback is ever repaired, instructing the
author to replace it with a positive rollback assertion — it records an open prerequisite rather
than freezing the leak as desired behaviour. A future demand increment must FIRST provide a live
witness AND repair that rollback; no demand-page safety or retirement claim is made here.

***U9 remains OPEN*** and direct-IpcCall production remains OFF
(`ipccall_direct_production_enabled()` is `const false`). No stage status changes: U9-PF is
CENSUS-DELTA 0 and no route was delivered, so the canonical stage arithmetic is unchanged.

### U9-FT — the terminal-fault trace and the owner-local policy read. PARTIAL / FOUNDATION. CENSUS-DELTA 0.

**U9-FT — CENSUS-DELTA 0 prerequisite.** Delivered: the §1 end-to-end trace of the live AArch64
terminal-fault transaction, and the §2 owner-local FaultPolicy read. **NO fault route is wired**
— no PageFault takes a split route, the census stays **2 / 0 / 2**, and the timer proof blockers
remain **five**. The trace is recorded because it overturns two premises and exposes one
structural blocker that governs all remaining U9-FT work.

**The witness, traced from a live capture at base `f5c6a9a`.** `PAGE_FAULT_ENTRY tid=1 addr=0x0
access=Read rip=0x40307c` → `PAGE_FAULT_UNHANDLED` → `TASK_FAULT_CURRENT` →
`TASK_FAULT_REPORT_TARGET tid=1 endpoint=3 generation=1` →
`TASK_FAULT_REPORT_SENDER tid=1 sender_tid=0 opcode=0 len=17` →
`TASK_FAULT_REPORT_ENQUEUE_OK tid=1 endpoint=3 queued=1 woke=0` → `TASK_FAULT_REPORT_SENT
target=supervisor` → `D6_DISPATCH_SPLIT_BEGIN` → `D6_LOCAL_DISPATCH cpu=0 tid=Some(2)` →
`SCHED_DISPATCH_NEXT chosen_tid=2` → TTBR0 switch to `asid=2`.

**Report publication and the task transition are NOT transactionally atomic today.**
`emit_fault_report_for_fault` returns `()` and **swallows every failure** — missing route, stale
endpoint, message-build failure and enqueue failure all log and return. The task transition then
proceeds regardless. The two are sequential and independent, made mutually exclusive only by the
broad lock. Source therefore dictates the report-first shape; a rollback-on-report-failure
ordering would introduce behaviour the kernel has never had.

**"No report without a terminal transition" is FALSE in source.** The report is emitted BEFORE
the policy check, so a `NotifyAndContinue` task receives a report and then resumes. That branch is
API-reachable (`set_fault_policy`, `fault_policy_override`) but **not production-reachable**: the
default is `KillTask` and the only production override written is also `KillTask`. The branch is
preserved and the invariant cannot be enforced as stated without changing behaviour.

**The witness delivers BUFFERED, not to a waiter** — `waiters=0`, `queued` 0 → 1, `woke=0`. There
is no receiver wake on this path at all, so "receiver wake exactly once" is vacuous here and must
not be asserted as an observed event.

**CORRECTION to U9-QA.** It records that `local_dispatch_step_split_selection` "remains not
live-wired". **That is false.** It is called from `dispatch_next_task` (`exec_state.rs`) and from
`scheduler_state.rs`, and it is the selection step this witness actually uses — the
`D6_DISPATCH_SPLIT_BEGIN` / `D6_LOCAL_DISPATCH` markers above are emitted by it. The x86_64-only
D6 deferral branch is a different mechanism and is not what AArch64 takes. Wiring U9-QA into the
terminal route therefore **replaces a live-proven selection step** rather than filling a gap.

**Delivered: the owner-local FaultPolicy read.** `read_terminal_fault_policy_split(&self, tid)`
yields a NAMED `TerminalFaultPolicySnapshot { tid, asid, status, policy, target }`, with
`FaultReportTarget { endpoint_idx, generation, via_fault_handler, waiters_before, queued_before }`
and typed refusals `{ NoCurrentTask, NotCurrentTask, TaskNotFound }` raised before the first
domain acquisition. It **delegates to the existing `effective_fault_policy_for`**, so there is
exactly one FaultPolicy implementation and both routes read it. It takes **no `CpuId`**, because
terminal fault policy is CPU-independent in source. It fabricates **no generation** — the only
generation carried is the endpoint's, read from the IPC owner. Ranks: task (2), fault (8), IPC (3),
acquired sequentially, with a guard proving the rank-2 read encloses neither of the others.

**THE STRUCTURAL BLOCKER for everything remaining.** `classify_page_fault_split` (U9-PF) and
`read_terminal_fault_policy_split` (U9-FT) are both `&self` methods **on `KernelState`**, so they
are callable only while the broad lock is held. Off-lock code can never obtain a `&KernelState`:
the `with_*_split*` seams deliberately derive raw FIELD pointers via `addr_of!`/`addr_of_mut!`
without forming a reference to the whole `KernelState`, and every off-lock read in the tree is a
`SharedKernel` method built on those seams. Both readers are therefore correct, mutation-free and
usable by the broad path — but **not yet callable from the pre-lock split seam**. Before any
terminal route can be wired, each needs a `SharedKernel` twin built on
`with_task_tcbs_split_mut`, `with_vm_user_spaces_split_mut`, `with_memory_split_mut` and
`with_ipc_split_mut`. Their types, ordering, policy delegation and guards transfer unchanged; only
the receiver and the seam calls differ.

**Still to build, in order:** the two `SharedKernel` twins; the split report emitter (all its
seams exist — `with_ipc_split_mut` for the rank-3 enqueue and `wake_tid_to_runnable_split` for the
wake); the reservation/atomicity state machine; the composed terminal transaction; the AArch64
wiring and its live chain; and only then the fault-delivery proof-hook relocation.

**Unchanged by this prerequisite.** x86_64 COW remains unwired and broad; demand paging remains
blocked on a live witness and exact map-failure rollback; the fault-delivery timer proof hook
remains broad, so the timer proof blockers remain **five**. The census remains **2 / 0 / 2**.
***U9 remains OPEN*** and direct-IpcCall production remains OFF
(`ipccall_direct_production_enabled()` is `const false`). U9-FT is CENSUS-DELTA 0, so the
canonical stage arithmetic is unchanged.

### U9-FT2 — off-lock fault snapshots. PARTIAL / FOUNDATION. CENSUS-DELTA 0.

**U9-FT2 — CENSUS-DELTA 0 prerequisite.** Delivered: the off-lock PageFault classification twin,
the off-lock terminal FaultPolicy twin, and five extracted single-owner rules. This **resolves the
structural blocker recorded at `fb30b74`** — classification and policy are now reachable from
pre-lock `SharedKernel` code. **No fault route is wired**: no PageFault takes a split route, the
census stays **2 / 0 / 2**, and the timer proof blockers remain **five**.

**Five rules, five owners, both forms delegating.** Each rule is a pure free function that the
broad and off-lock forms both call, which is what makes them mechanically equivalent rather than
merely similar:

| Owner | Rule |
|---|---|
| `evaluate_page_fault_class` | COW-for-write → demand screen → terminal fall-through |
| `evaluate_demand_backed_region` | brk range, or the stack-growth window below `user_stack_top` |
| `page_fault_addr_is_kernel_space` | the kernel/fallback boundary, checked before any VM read |
| `evaluate_fault_policy` | task override wins, else the kernel default |
| `evaluate_fault_report_route` | fault-handler endpoint preferred, supervisor as fallback |

Guards assert that neither classification form names `CowCandidate`, `DemandCandidate` or
`TerminallyUnhandled` in its own body, and that the broad gatherers no longer inline the demand
window or the override-then-default rule. The evaluator is checked exhaustively over all **48**
combinations of access × present × writable × COW × demand against an independently restated rule.

**`SharedKernel::classify_page_fault_shared(cpu, fault)`.** Rank order, each acquisition taken and
released separately and none nested: scheduler (1) for the explicit-CPU current task, task (2) for
`{asid, user_stack_top}`, VM (5) for the mapping, memory (6) for the COW mark and brk bounds.
Because the acquisitions are separate, **both identity coordinates are re-read at the end and
compared**; a change is the typed refusal `SharedPageFaultRefusal::IdentityChanged`, raised before
any classification is produced. The broad form needs no such check because it holds the broad lock
throughout.

**`SharedKernel::read_terminal_fault_policy_shared(cpu, tid, asid)`.** The caller supplies the
exact `{tid, asid}` it classified against and the twin refuses if either moved. Ranks: scheduler
(1), task (2) for `{asid, status, override}` in one acquisition, fault (8) for the default policy
and route, IPC (3) for the endpoint generation and queue state. `CpuId` is a parameter only
because the current-task check needs it — **the policy itself takes no CPU**, exactly as in the
broad form. No generation is fabricated: the endpoint generation is read from the IPC owner, and
`{tid, asid}` remains the task coordinate because `ThreadControlBlock` still has no incarnation
counter.

**THE NEXT EXACT BLOCKER — the direct-waiter report path.** The existing emitter has **two**
delivery outcomes, and both must be preserved:

* **Buffered** — no blocked waiter, so the report is enqueued and `woke=0`. This is what the live
  AArch64 witness produces (`waiters=0`, `queued` 0 → 1, `woke=0`), and it is entirely valid.
* **DeliveredToWaiter** — a blocked receiver exists, so the report is written back into the
  waiter's buffer, the endpoint waiter is cleared and the waiter is woken.

The buffered half is buildable off-lock today. The direct-waiter half is **not**: its message
write-back is `complete_blocked_recv_for_waiter`, which takes `&mut KernelState` and has no split
twin. `SharedKernel::complete_blocked_waiter_delivery_split` covers only the clear-and-wake half
(ranks 3 → 2 → 1) and carries no message, and it has no production caller today. A split emitter
must therefore either gain a write-back twin, or refuse the waiter case with a typed pre-publication
refusal and leave it broad — the bounded option, parallel to how U9-TM handled would-preempt ticks.

**Unchanged by this prerequisite.** x86_64 COW remains unwired and broad; AArch64 terminal
PageFault remains broad; demand paging remains blocked on a live witness and exact map-failure
rollback; the fault-delivery timer proof hook remains broad, so the timer proof blockers remain
**five**. Report publication and the task transition remain non-atomic, and "no report without a
terminal transition" remains false in source — neither was "repaired" during decomposition. The
census remains **2 / 0 / 2**. ***U9 remains OPEN*** and direct-IpcCall production remains OFF
(`ipccall_direct_production_enabled()` is `const false`). U9-FT2 is CENSUS-DELTA 0, so the
canonical stage arithmetic is unchanged.

### U9-FT3 — buffered fault-report emission and the terminal transition. PARTIAL / FOUNDATION. CENSUS-DELTA 0.

**U9-FT3 — CENSUS-DELTA 0 prerequisite.** Delivered: the buffered-only split fault-report emitter
and the split terminal task transition. The AArch64 route was **built, wired, live-tested and then
REVERTED** — the live witness exposed a real defect, recorded below. **No fault route is wired**;
the census stays **2 / 0 / 2** and the timer proof blockers remain **five**.

**The buffered-only contract.** `admit_buffered_fault_report_shared` yields `BufferedEligible`,
`WaiterPresent`, `BufferFull`, `EndpointStale` or `NoRoute`; only the first may proceed split.
The waiter check is deliberately **conservative**: any present waiter declines, without consulting
`is_task_recv_v2_blocked`. The broad emitter takes its direct-delivery branch only when a waiter is
*both* present *and* recv-v2 blocked, so declining on mere presence declines a strict superset —
always safe, because the fault simply returns to the unchanged broad emitter, which then makes the
finer distinction itself.

**The waiter race is closed.** A waiter can arrive between preflight and commit, so
`commit_buffered_fault_report_shared` revalidates generation, waiter absence **and** capacity under
the **same rank-3 acquisition that enqueues**, with nothing between the last check and the send. A
waiter arriving after preflight can therefore neither receive a buffered report nor be skipped: the
commit refuses before publishing, and broad fallback stays legal because nothing was published.
The payload is encoded outside the lock by the same `SupervisorFaultReportWire::encode` the broad
emitter uses — identical 17-byte wire. `woke` is always false, which is a **valid** outcome here,
not a degraded one.

**The terminal transition** mirrors the broad ordering step for step: validate the victim and the
exact `{tid, asid}` at rank 2 *before* the irreversible scheduler mutation, capture the outgoing
context, admit the advance, clear `current` at rank 1, verify the scheduler removed the task that
was validated, apply `FaultRunningCurrent` once, then advance through the **U9-QA owner** — no
second selection policy is created. Non-atomicity is **preserved, not repaired**: a refusal leaves
the already-published report published, exactly as the broad path does.

**`block_current_on_cpu_split` lost its `x86_64` cfg gate.** Its body is architecture-neutral — it
validates the CPU and runs the scheduler's own `block_current_on(cpu)` under rank 1. The gate
reflected where the U3 caller happened to live, not where the transaction is sound.

**THE LIVE DEFECT that stopped the wiring.** With the AArch64 route wired, the live witness
published correctly — exactly one report, `endpoint=3 generation=1 queued=1 woke=0`, no duplicate —
and the transition reported `TERMINAL_FAULT_SPLIT_COMMITTED cpu=0 tid=1 captured=1`. But it
committed with **`replacement=None`**, and the trap then **returned to the faulting instruction**:
`PAGE_FAULT_ENTRY tid=18446744073709551615 addr=0x0 access=Read rip=0x40307c` recurred with no
current task, failing as `AARCH64_TRAP_DISPATCH_RESULT err=Syscall(Internal)`. Two coupled causes:

1. **Ordering.** `queue_advance_admit_split` was called while the faulting task was still
   `current` and `queue_advance_commit_split` after `current` was cleared. That is not the
   ordering the U9-QA transaction was built for, and it selected nothing.
2. **The resume half is missing.** `QueueAdvanceCommitted` alone does not put the incoming task on
   the CPU. `ExactTokenResume` requires a post-lock drain keyed to a published deferral — the kind
   FutexWait publishes. The terminal route publishes none, so even a correct `Switch` would not be
   applied.

**The AArch64 core smoke exits 0 in spite of this.** Its fatal patterns did not catch a resumed
faulting PC on a fault-delivery route. Any future attempt must assert the witness chain
positively — replacement selected, replacement reaching EL0, and `PAGE_FAULT_ENTRY` occurring
exactly once — rather than relying on the smoke's exit status.

**Unchanged.** Waiter delivery remains broad pending a split blocked-receive write-back; x86_64 COW
remains unwired and broad; demand paging remains blocked on a live witness and exact map-failure
rollback; the fault-delivery timer proof hook remains broad, so the timer proof blockers remain
**five**. The census remains **2 / 0 / 2**. ***U9 remains OPEN*** and direct-IpcCall production
remains OFF (`ipccall_direct_production_enabled()` is `const false`). U9-FT3 is CENSUS-DELTA 0, so
the canonical stage arithmetic is unchanged.

### U9-FT4 — the AArch64 terminal PageFault route. DELIVERED. CENSUS-DELTA 0.

**U9-FT4 — CENSUS-DELTA 0 prerequisite.** The witnessed AArch64 terminal user PageFault now
completes end to end — buffered report, terminal transition, queue selection and exact
replacement-context application — **without entering the terminal broad dispatcher**. The census
stays **2 / 0 / 2**: this retires one class on one architecture, not an acquisition.

**The FT3 defect and its fix.** FT3 returned `QueueAdvanceCommitted` while performing the queue
advance itself. It selected nothing (`replacement=None`) and nothing applied an incoming context,
so the faulting PC resumed. The fix is topological:

* the **route** reserves the existing per-CPU deferral **before any publication**;
* the **transition** no longer advances the queue at all;
* the **existing post-lock drain** consumes the deferral once, selects through
  `queue_advance_select_step_split`, and applies the exact incoming context.

`QueueAdvanceCommitted` is now returned **only** with a reserved deferral, which is what makes the
incoming apply structurally guaranteed rather than hoped for. No second drain was created.

**Ordering, modelled on FutexWait.** classify → policy → buffered admission → U9-QA admission →
**reserve deferral** → capture outgoing → publish report → terminal transition →
`QueueAdvanceCommitted` → broad skipped → existing drain selects and applies. Any failure **before**
publication releases the reservation and falls back to the unchanged broad path. After publication
there is no broad fallback: a refused transition releases the reservation — the outgoing task is
not `Faulted`, so the drain would decline it and a held reservation would strand the CPU — and
settles `Complete`, leaving the report published exactly as broad semantics require.

**One drain, two admissible outgoing states.** The drain's reverify was **widened, not loosened**:
a FutexWait caller is `Blocked(Futex)`, a terminally faulted task is `Faulted`. Both mean the
outgoing task is off the CPU and an advance is owed, so they share one drain. Each predicate stays
exact, and a guard pins that neither leaks into the other.
`block_current_on_cpu_split` lost its `x86_64` cfg gate (architecture-neutral body), and the
duplicate outgoing-context capture was removed from the transition — the route owns it.

**Live witness — asserted positively.**

| Marker | Count |
|---|---|
| `PAGE_FAULT_ENTRY tid=1 addr=0x0 access=Read` | 1 |
| `PAGE_FAULT_UNHANDLED tid=1 addr=0x0 access=Read` | 1 |
| `TASK_FAULT_REPORT_TARGET tid=1 endpoint=3 generation=1` | 1 |
| `TASK_FAULT_REPORT_ENQUEUE_OK … queued=1 woke=0` | 1 |
| `TERMINAL_FAULT_SPLIT_COMMITTED cpu=0 tid=1 captured=1 advance=deferred` | 1 |
| `QUEUE_ADVANCING_DISPATCH_DEFERRED reason=terminal_fault_switch_required` | 1 |
| `QUEUE_ADVANCE_BROAD_DISPATCH_SKIPPED cpu=0 reason=terminal_fault_committed` | 1 |
| `QUEUE_ADVANCING_DISPATCH_DEQUEUE_OK cpu=0 tid=2` | 1 |
| `AARCH64_FUTEX_WAIT_DISPATCH_TTBR0_OK tid=2 asid=2` | 1 |
| `AARCH64_FUTEX_WAIT_DISPATCH_FRAME_OK tid=2` | 1 |
| `AARCH64_FUTEX_WAIT_DISPATCH_DONE result=ok` | 1 |
| ownerless re-fault / refusal / fail-closed / `NO_INCOMING` | **0** |

Buffered delivery with `woke=0` is the correct and valid outcome here. The AArch64 smoke now
asserts this chain **positively**, in 18 checks. That matters: the FT3 attempt **exited 0** while
the faulting PC resumed, so fatal-pattern absence is demonstrably insufficient. A negative control
confirms the new assertions reject the FT3 log — it carries 1 ownerless re-fault (guard requires 0)
and 0 queue selections (requires 1).

**The fault-delivery timer proof hook is NOT relocated, and the timer proof blockers remain FIVE.**
Its publication IS buffered-eligible — the live profile shows `FAULT_DELIVERY_QUEUE_BEGIN` →
`FAULT_DELIVERY_QUEUE_OK` with no `DIRECT_RECV` markers — so that half would qualify. But the hook
as a whole cannot leave the broad lock: it builds its scratch endpoint with `create_endpoint`,
which mints send/recv capabilities into the current CNode (rank 4) and has no split twin, and it
tears those capabilities down the same way. Relocating only its publication would not let
`fault_delivery_enabled()` come out of `timer_proof_hooks_armed()`, because the rest still needs
the broad lock. Its live profile is also x86_64-only; the AArch64 smoke has no `FAULT_DELIVERY`
knob at all. It is therefore left broad, and this did not block the AArch64 delivery.

**Unchanged.** Waiter delivery remains broad pending a split blocked-receive write-back; x86_64 COW
remains broad and its witness is intact (`VM_COW=1`: `COW_BEGIN=2 DONE=2 HANDLED_COW=2`, zero
terminal-split markers); demand paging remains blocked on a live witness and exact map-failure
rollback. The census remains **2 / 0 / 2** — both terminal acquisitions keep every other reason
they had. ***U9 remains OPEN*** and direct-IpcCall production remains OFF
(`ipccall_direct_production_enabled()` is `const false`). U9-FT4 is CENSUS-DELTA 0, so the
canonical stage arithmetic is unchanged.

### U9-RX — the blocked-receive writeback twin. FOUNDATION. CENSUS-DELTA 0.

**U9-RX — CENSUS-DELTA 0 prerequisite.** The derivation overturns this cohort's premise: **the
SharedKernel twin of `complete_blocked_recv_for_waiter` already exists**, was delivered by earlier
cohorts, and is already the production path. No twin was built, because building one would have
been a second recv implementation. Neither optional arm is routed — both lack the evidence their
own rule requires. The census stays **2 / 0 / 2**.

**The twin exists, decomposed by cap class rather than as one function.**
`DispatchPostWork::BlockedWaiter{Plain,OrdinaryCap,ReplyCap,SharedRegion}Delivery`, each with its
own snapshot type and an off-lock executor, together implement the required phase order: a rank-3
exact waiter/message claim into a snapshot, locks released, the user payload and meta copied
through `copy_to_user_split` (VM rank 5 + memory rank 6), caps materialized through the existing
split owners (`materialize_reply_cap_split`, `materialize_ordinary_cap_split`,
`materialize_received_message_cap_routed_with_delegation_split`), and the completion/wake half
through the single owner `complete_blocked_waiter_delivery_split` at ranks 3 → 2 → 1.

**Rollback is per class and off-lock.** The ordinary-cap class rolls back through
`rollback_materialized_recv_cap_no_vm_split`; the reply-cap class through
`rollback_minted_cap_split`, because a reply cap carries a delegation link and a global
`waiter_cap_id` the ordinary teardown does not touch. Neither re-enters the broad lock. The
`with_cpu` mentions inside those executors are **prose** describing the retired broad re-entry —
the code calls the split owners.

**It is the production path, not a parallel one.** Measured live at this head:

| Profile | off-lock `kind=blocked_waiter` | broad `IPC_RECV_BLOCKED_COMPLETE` | rollbacks |
|---|---|---|---|
| x86_64 core | **682** | **0** | 0 |
| AArch64 core | **6** | **0** | 0 |

688 blocked-waiter deliveries completed off the broad lock and **zero** through the broad
completion. The broad `complete_blocked_recv_for_waiter` is retained and unmodified, and a guard
pins that no off-lock path calls it.

**Arm A — fault-report waiter delivery — NOT routed, for want of a witness.** A fault report
reaching a *blocked waiter* has **zero** live witnesses: every recorded profile shows
`TASK_FAULT_REPORT_QUEUE_STATE_BEFORE … waiters=0` and zero
`TASK_FAULT_REPORT_BLOCKED_WAITER_FOUND`. Under the standing rule that an arm without existing
live evidence stays broad rather than having proof manufactured, it stays broad — and the U9-FT4
terminal route continues to decline a present waiter outright (`reason=waiter_present`). A guard
fails if this arm is wired without a witness.

**Arm B — blocking IpcRecv — NOT routed.** `SplitEligibleSyscall::IpcRecvKernelTask` still returns
`None`, so the *blocking* receive (park and switch away) stays on the broad path; only the
already-queued case is split. Blocking itself IS witnessed — 114 `IPC_RECV_BLOCKED_STATE_SAVE` on
x86_64 and 3 on AArch64 — so the reachability exists; what does not exist yet is the
admit → reserve-deferral → publish-waiter → `QueueAdvanceCommitted` route, on the U9-FT4 model.
That is the next increment, and it is a route, not a twin.

**Unchanged.** Waiter-delivery fault reports, COW and demand all remain broad; the AArch64
terminal PageFault route delivered by U9-FT4 is intact (18 positive assertions, 0 errors). The
census remains **2 / 0 / 2**. ***U9 remains OPEN*** and direct-IpcCall production remains OFF
(`ipccall_direct_production_enabled()` is `const false`). U9-RX is CENSUS-DELTA 0, so the canonical
stage arithmetic is unchanged.

### U9-RX2 — the recv-waiter publish policy, and the blocking-entry blocker. FOUNDATION. CENSUS-DELTA 0.

**U9-RX2 — CENSUS-DELTA 0 prerequisite.** Delivered: the restoration of the U9-RX guards, and the
extraction of the single recv-waiter publish policy both forms now share. **The blocking IpcRecv
entry is NOT routed** — the derivation identified a forced ordering constraint whose unwind has no
off-lock owner. The census stays **2 / 0 / 2**.

**CORRECTION — the U9-RX guards were lost before their commit.** During U9-RX the clippy
comparison ran `git checkout -q d0d0a1e -- src/` and then `git checkout -q HEAD -- src/` while the
eight new guards were still uncommitted; `HEAD` was the branch tip, which did not yet contain them,
so the restore silently reverted them. `d2f27dc` therefore shipped the U9-RX **documentation
without its guards**, and the claim that the twin "is now pinned by guard" was false as delivered.
The documentation findings are unaffected — they were derived by reading source and remain true.
The guards are restored, and the work is now committed before any base-comparison checkout.

**ONE recv-waiter publish policy.** `publish_recv_waiter_locked(ipc, endpoint_idx, record,
recv_cap)` owns the atomic queue-recheck and last-receiver-wins publish, performed entirely inside
a caller-supplied rank-3 critical section. `KernelState::publish_recv_waiter_live` delegates to it
and contributes only the broad acquisition; an off-lock twin can run the identical body through
`with_ipc_split_mut` without re-deriving anything. Last-receiver-wins replacement is preserved
deliberately, `D2_RECV_WAITER_DISPLACED` included — whether YARM should keep replacement is WA3C2's
question. The Stage 193B send-plain oracle coordination push stays inside the same rank-3 section,
immediately after the `endpoint_waiters` write, so it remains atomic with the publish.

**THE BLOCKER — the blocking entry needs an off-lock unwind that does not exist.** The canonical
blocking sequence is already decomposed into three named phases with an unwind:
`recv_block_phase_a_scheduler` (rank 1, block current), `recv_block_phase_b_task` (rank 2, mark
`Blocked(EndpointReceive)`), `recv_block_phase_c_ipc_publish` (rank 3, atomic recheck + publish),
and `recv_block_unwind_race` for the `QueueNonEmpty` branch. A standing guard,
`stage111_d2_seam_helper_only_fence_not_live_wired_from_d2_path`, fences these as helper-only
because "D-NEXT-1 PR-A landed the phase-split refactor but deferred the genuine
bypass-the-global-lock wiring".

That ordering is **forced, not incidental**: the task must be `Blocked` before the waiter becomes
visible, or a racing sender can find a published waiter that is still `Running` and attempt direct
delivery to it. The publish therefore cannot be moved ahead of the block to make the
`QueueNonEmpty` branch mutation-free — so the split route must be able to **undo the rank-1 block**
when the recheck finds a message. All four phases are `&mut KernelState` methods, and no off-lock
counterpart of `recv_block_unwind_race` exists. Building the route without one would risk leaving a
receiver `Blocked` with no waiter — a hang, on a path the x86_64 core profile exercises 114 times
per boot.

**What the next increment needs, in order:** a `SharedKernel` twin of each of the three phases
(the rank-1 and rank-2 halves have existing seams — `block_current_on_cpu_split` and
`with_task_tcbs_split_mut`; the rank-3 half now has its policy owner), an off-lock
`recv_block_unwind_race` twin, and only then the admit → reserve-deferral → publish →
`QueueAdvanceCommitted` route on the U9-FT4 model. The four-class completion transaction remains
the sole completion/writeback owner and needs nothing further.

**Unchanged.** Blocking IpcRecv stays broad on all three architectures; fault-report waiter
delivery stays broad for want of any live witness; COW and demand are untouched; the U9-FT4 AArch64
terminal route is intact. The census remains **2 / 0 / 2**. ***U9 remains OPEN*** and direct-IpcCall
production remains OFF (`ipccall_direct_production_enabled()` is `const false`). U9-RX2 is
CENSUS-DELTA 0, so the canonical stage arithmetic is unchanged.

### U9-RX3 — the off-lock receive-block unwind, and the genuine blocking-IpcRecv route. CENSUS-DELTA 0.

**U9-RX3 — the blocker U9-RX2 recorded is retired.** Delivered: the four `SharedKernel`
receive-block phase twins, and the pre-lock blocking `IpcRecv` route they made possible. The route
is **live-witnessed on x86_64**; AArch64 and RISC-V keep the unchanged broad entry, each for a
recorded reason. The census stays **2 / 0 / 2**.

**THE ORDERING IS FORCED BY SOURCE, NOT CHOSEN.** `block_current_on_receive_with_deadline` runs
scheduler(1) → task(2) → ipc(3), and the comment above it says why the publish may not be hoisted
ahead of the block: a sender that observes a published waiter must also observe a `Blocked` TCB, or
it will attempt direct delivery to a task that is still `Running`. So the `QueueNonEmpty` recheck
cannot be made mutation-free, and any pre-lock route must be able to **undo the rank-1 block**.
That is the whole reason the unwind twin had to exist before the route could.

**The four twins**, in `src/runtime.rs`. `recv_block_phase_a_split(cpu, expected_tid)` blocks the
current task and returns its ASID, refusing if a different task was current than the one the route
classified. `recv_block_phase_b_split(tid, recv_cap, deadline, state)` mints the fresh blocked-recv
generation in the SAME rank-2 acquisition that marks the task `Blocked(EndpointReceive)` — checked
advancement, so a wrap fails closed rather than letting a stale record compare equal.
`recv_block_phase_c_split` drives `publish_recv_waiter_locked`, the ONE publish policy U9-RX2
extracted, so the split and broad routes cannot drift. `recv_block_unwind_race_split(cpu, tid)` is
the exact inverse: rank 2 clears the blocked-recv state, deadline and timeout flag and restores
`Runnable`, then rank 1 re-enqueues and makes the task current again, so the broad fallback can
re-run its syscall on a task the scheduler still holds.

**THE ROUTE.** `try_split_blocking_ipc_recv_into_frame` is the SECOND switching pre-lock class, and
it is dispatched before the non-switching whitelist for the reason FutexWait is: that whitelist's
contract is that every class on it may be early-returned through the caller's own frame, and a
blocking receive may not. Its steps are ordered so the last thing that can decline precedes the
first thing that mutates — NR and architecture, the publication gates, the ABI (`recv-v2` only,
decoded through the same canonical `RecvRequest` builder the broad entry uses), the capability, the
would-block read, admission, and only then the reservation and the three phases.

**IT CREATES NO SECOND DRAIN.** Blocking recv already owns a deferral/drain topology —
`d2_recv_dispatch_try_defer` published by the in-lock entry, consumed by the shared trap-entry
drain that re-verifies `Blocked(EndpointReceive)`, selects, marks Running and resumes. The route
publishes into that same one. The reservation is taken BEFORE any publication, so a reservation
failure stays a pre-mutation refusal; holding it is what makes the incoming apply structurally
guaranteed, which is precisely what U9-FT3 got wrong and U9-FT4 fixed.

**The would-block read is conservative, and deliberately so.** The broad entry answers "would this
block?" by *attempting* the take and observing `None`; a pre-lock route cannot, because the attempt
is the mutation. `recv_would_block_split_read` asks the structural question instead, in ONE rank-3
acquisition: live generation, `Buffered` mode, empty queue, no sender waiter, no receive waiter.
Any other shape falls back. A wrong `true` would block a receiver that had a message — a hang; a
wrong `false` costs one fallback.

**THE `QueueNonEmpty` RACE IS NOW REACHABLE.** The broad entry documents that branch as
unreachable, and under the serialized broad lock it is: Phases A/B/C run inside one
`&mut KernelState` borrow, so no sender can interleave. The pre-lock route removes that
serialization. The branch runs the inverse, releases the reservation and falls back, and it is
proven by a hosted test that forces the interleaving by hand
(`u9rx3_forced_publish_race_unwinds_the_block_completely`) rather than by the absence of a marker
— a regression here is a hang, not a wrong value.

**LIVE, x86_64.** One trap, end to end: `IPC_RECV_ENTER tid=3 cap=65536` → `SCHED_BLOCK tid=3` →
`D2_RECV_WAITER_TASK_BLOCKED tid=3 wait_gen=1` → `D2_RECV_WAITER_PUBLISHED tid=3` →
`IPC_RECV_BLOCK_REGISTER endpoint=0 tid=3` → `QUEUE_ADVANCING_DISPATCH_DEFERRED
reason=blocking_recv_switch_required` → `nr=2 result=queue_advance_committed` →
`QUEUE_ADVANCE_BROAD_DISPATCH_SKIPPED reason=publication_committed` →
`D2_RECV_GENUINE_DISPATCH_REVERIFY_OK tid=3` → `result=switch incoming=1`. Zero
`IPC_RECV_BLOCK_SPLIT_FAILED_CLOSED`, zero race unwinds, boot continues.

**WHY AArch64 IS NOT ROUTED — a live finding, not caution.** The route body is
architecture-neutral, and admitting NR 2 into `pre_split_import_syscall_abi` does make it fire
correctly there: measured, the block publishes, the deferral is reserved, and the existing D2-recv
drain resumes the replacement cleanly. But the import is not selective — it makes NR 2 visible to
the WHOLE pre-lock dispatcher, and the Stage 32B queued-plain split recv is reached first. On
AArch64 that route then services PM's receive and PM answers `PM_RECV_DECODE_FAIL opcode=0
reply_cap=4294967295`: the split writeback delivers the message without its reply cap, PM never
replies, and the caller (tid 2) stays blocked on endpoint 5 for the rest of the boot — the U9-FT4
terminal-fault witness then selects tid 3 instead of tid 2 because tid 2 is no longer runnable.
**The same `PM_RECV_DECODE_FAIL` is already present on x86_64**, where that route has always been
live. So this is a PRE-EXISTING defect in the queued-plain split writeback, and importing NR 2
would newly impose it on a second architecture. The import was measured, the regression was seen,
and it was reverted; fixing that writeback is its own increment with its own proof. RISC-V is
excluded for want of a live witness, not for a structural reason — its D2-recv drain is the same
shape.

**Two Stage 115 fences re-derived, narrowed rather than weakened.**
`stage115_d2_blocking_recv_orchestrator_still_calls_with_cpu` carried two claims in one assertion:
that the broad orchestrator is never called from `syscall_split.rs`, and by implication that no
pre-lock blocking route exists. The second is retired by this increment and is not restated; the
first is unchanged and still load-bearing, because that orchestrator takes `&mut KernelState` and
calling it pre-lock would alias the storage the split seams project raw pointers into.
`stage115_d2_task_seam_not_called_from_d2_blocking_path` guarded exactly the premise that changed,
so it now pins the invariant that made the wiring admissible: the route reaches the task domain
ONLY through `SharedKernel` twins, never a `&mut KernelState` method.

**Unchanged.** Blocking IpcRecv stays broad on AArch64 and RISC-V, and on x86_64 for every case the
route declines — legacy (non-`recv-v2`) receives, a non-empty endpoint, a parked sender, an
existing waiter, an armed acknowledgement gate. Fault-report waiter delivery stays broad for want
of any live witness; COW and demand are untouched; the U9-FT4 AArch64 terminal route is intact. The
four-class completion transaction remains the sole completion/writeback owner. The census remains
**2 / 0 / 2**. ***U9 remains OPEN*** and direct-IpcCall production remains OFF
(`ipccall_direct_production_enabled()` is `const false`). U9-RX3 is CENSUS-DELTA 0, so the canonical
stage arithmetic is unchanged.

### U9-RX4 — the reply-cap writeback repair, and AArch64 blocking IpcRecv. CENSUS-DELTA 0.

**U9-RX4 — the AArch64 blocker U9-RX3 recorded is retired by fixing it, not by working around
it.** Delivered: the repair of the Stage-32B queued-plain split receive, and the AArch64 NR 2 ABI
import and U9-RX3 routing it was holding back. The census stays **2 / 0 / 2**.

**THE BUG WAS TWO DIVERGENCES IN ONE WRITEBACK OWNER.** Both live on the queued-plain boundary
executor, `execute_user_asid_plain_v2_writeback_boundary`, and both made a split receive deliver
something a broad receive would not:

1. **The reply cap was discarded.** Stage 193F surfaced an ORDINARY materialized cap in the
   recv-v2 meta and deliberately kept hiding a REPLY cap; Stage 193G then froze that carve-out as
   a contract, on the stated belief that "reply-cap meta visibility must not change". Phase A had
   already minted the receiver-local cap and recorded its one-shot reply record — the writeback
   simply wrote `NO_TRANSFER_CAP` with no flags over it. Userspace decoded
   `IpcRecvMetaV2.reply_cap` as `u32::MAX`.
2. **The receiver-visible framing was lost.** The broad receives open with
   `project_recv_delivery`, described there as the "canonical receiver-visible projection (single
   rule, shared with every other delivery path)": it strips the two-byte inline opcode prefix the
   `ipc_send`/`ipc_call` helpers prepend, so the receiver observes the APPLICATION opcode. This
   executor read `msg.opcode` and `msg.as_slice()` raw.

**WHAT IT COST, LIVE.** The same message the broad path delivers as `opcode=12 len=8
reply_cap=Some(65538)` arrived as `opcode=0 len=10 reply_cap=None`. PM answered
`PM_RECV_DECODE_FAIL opcode=0 reply_cap=4294967295`, never replied, and its caller — tid 2 — was
left blocked on endpoint 5 for the whole boot; the minted reply cap sat orphaned in PM's cnode
with no CapId ever exposed, which is the same orphaning 193F had fixed for ordinary caps. On
x86_64 this had been visible in every core boot for as long as that route had been live. It is
also exactly why U9-RX3 measured the AArch64 NR 2 import, saw the regression it would import, and
reverted.

**THE FIX IS TWO CALLS, TO OWNERS THE BROAD PATHS ALREADY USE.** `recv_meta_cap_projection` is
new, pure, and lives beside the recv-v2 codec; it answers which cap id and which `recv_meta_flags`
a receiver is told about. The two halves of that answer come from different places — the FLAGS are
a property of the message, the CAP ID a property of the receiver's cnode — which is precisely why
a writeback that special-cases a class gets it wrong. The broad blocked-waiter completion, which
had always derived it correctly, now calls the same projection, so a divergence between what a
broad and a split receive tell userspace is no longer expressible. `project_recv_delivery` already
existed and is simply applied.

**Nothing about the plain class changes.** Both projections are the IDENTITY for a plain message
— the framing predicate is `opcode == OPCODE_INLINE && (FLAG_REPLY_CAP | FLAG_CAP_TRANSFER)`, and
a plain message has no materialized cap — so that class copies exactly the bytes it copied before,
from the same slice, with the same `NO_TRANSFER_CAP` and no flags. There is no ABI change and no
layout change; the frozen 40-byte frame is untouched. `u32::MAX` survives if and only if there is
genuinely no cap: userspace maps the id to `None` before it consults the flags, so a flag set with
no cap still decodes to "no cap", which is what must happen when materialization declined. The
frame's reported payload length is now the length that was actually copied. The ordinary-cap and
shared-region paths are unchanged, and the rollback routing is untouched — reply caps still tear
down through the exact ordered reply transaction, every other class through the phased split
composition.

**AARCH64 IS NOW ROUTED.** With the precondition met, `pre_split_import_syscall_abi` admits NR 2 —
the same one-line admission NR 9 carries, for the same reason. The import is what makes NR 2
visible to the pre-lock dispatcher; it admits nothing by itself, and what the class needs from the
architecture it demonstrably has: the shared D2-recv drain has settled AArch64 blocking-recv
resumes live since U4 widened it there.

**THE MANDATORY AArch64 CHAIN, WITNESSED.** `PM_RECV_GOT_MSG opcode=12 len=8
reply_cap=Some(65538)` → `PM_LIFECYCLE_QUERY_RECV tid=2` → `PM_LIFECYCLE_QUERY_REPLY tid=2
found=1` → `IPC_REPLY_OBJECT_OK tid=3 cap=65538 reply_index=0 generation=1` → both one-shot sides
fast-revoked exactly once (`ok=true`) → `IPC_REPLY_WAKE_CALLER tid=2`. The blocking route publishes
and defers twice, the broad dispatcher is skipped, and the existing D2-recv drain resumes the
replacement. **The U9-FT4 terminal-fault witness selects tid 2 again** — all eighteen assertions
pass — because tid 2 is no longer stranded. Zero `reply_cap=4294967295`, zero `PM_RECV_DECODE_FAIL`,
zero duplicate reply, zero rollback, zero fail-closed. x86_64 shows the identical chain.

**RISC-V remains BROAD, and it is not a policy choice.** Its boot is healthy and PM decodes and
replies there exactly as elsewhere, but it takes zero pre-lock NR 2 dispatches and publishes zero
blocking-recv split blocks — there is no live witness of the route on that architecture to qualify
it, so it keeps the unchanged broad entry.

**Two guards re-derived, one of them inverted.** `reply_cap_meta_visibility_unchanged` asserted the
defect verbatim — it required that the split writeback "keep hiding reply caps from the meta". It is
not weakened but inverted to the true requirement, because the 193G conclusion it enforced was
contradicted by live evidence rather than by argument: hiding the cap did not preserve a contract,
it broke the one the receiver depends on. `recv_v2_writeback_encodes_materialized_cap` pinned the
exact `match` 193F had written, whose guard encoded the same carve-out; it now states its claim
over behaviour instead of over an implementation. The U9-RX3 guard that pinned the AArch64
exclusion now pins the admission and the dependency that keeps it sound.

**Both existing core smoke scripts gain a positive U9-RX4 block** — no new script and no new marker
family. Asserting positively is not ceremony here: the defect was invisible to fatal-pattern
matching for as long as it existed, and the smoke exited 0 throughout. The block is a real gate:
run against the pre-fix log it fails five of its assertions, three required-once patterns at zero
and two required-zero patterns at one.

**Unchanged.** Blocking IpcRecv stays broad on RISC-V and on both routed architectures for every
case the route declines. Fault-report waiter delivery stays broad; COW and demand are untouched;
the U9-FT4 AArch64 terminal route is intact and re-verified. WA3C2's replacement question, endpoint
creation, Spawn/Fork/Exit, the futex features and RPi5 are untouched. The census remains
**2 / 0 / 2**. ***U9 remains OPEN*** and direct-IpcCall production remains OFF
(`ipccall_direct_production_enabled()` is `const false`). U9-RX4 is CENSUS-DELTA 0, so the canonical
stage arithmetic is unchanged.

### U9-COW2 — the restored COW witness, and the routed x86_64 private-copy recovery. CENSUS-DELTA 0.

**U9-COW2 — the witness was restored first, the broad handler was qualified against it, and only
then was the route wired.** The census stays **2 / 0 / 2**.

**CORRECTION — earlier sections claim a live COW witness that had ceased to exist.** U9-PF
recorded "2 × `path=private_copy`" under `VM_COW=1` at base `adcf229`, and every increment since
repeated that the witness was "intact". Measured at `11d6ba4` with fresh matched artifacts and
`VM_COW=1`: `VM_COW_FORK_BEGIN=0`, `VM_COW_FAULT_BEGIN=0`, `VM_COW_DONE=0`,
`PAGE_FAULT_HANDLED_COW=0`, `PAGE_FAULT_ENTRY=0` — **zero page faults of any class**. Statements
that `11d6ba4` supplied a COW witness were false, and the routing matrix's `SplitCow` row rested
on evidence that had lapsed. This section supersedes them; the earlier text is left in place as
the historical record of what was believed at the time.

**WHY IT LAPSED — unreachability, not removal.** The only shipped caller of Fork (NR 12) is
`run_ipc_recv_proof_sender_wake`, dispatched roughly 640 lines into init's service chain. On
x86_64 init blocks first at `INIT_SPAWN_V5_REPLY_RECV_BEGIN`, waiting on PM's reply to its
SpawnV5 request, and the system quiesces with only the supervisor runnable. Fork is therefore
never invoked, no page is ever COW-cloned, and no COW fault can occur. The core smoke tolerates
that state as a `[warn] service entry warnings` condition rather than a failure.

**AND WHY NOBODY NOTICED.** Every assertion in the Stage-172 `VM_COW` block was guarded by
`if log_has_pattern "VM_COW_FAULT_BEGIN"`. A boot producing zero forks and zero COW faults passed
the *identical* gate as one producing a correct witness. The profile was not weakly verified — it
was verified vacuously, and it exited 0 throughout.

**THE WITNESS, RESTORED WHERE IT CAN ACTUALLY RUN.** `run_vm_cow_fork_witness_early` sits beside
`dispatch_aarch64_unlocking_oracle_early`, which was itself relocated ahead of the SpawnV5 chain
for precisely this reason — "they were never reached and their live acceptance evidence could not
be produced". It is gated on startup slot 13, the sender-wake selector `VM_COW=1` turns on, and
is a strict no-op otherwise: no fork, no writes, not one extra syscall on an ordinary boot.

It seeds one page-aligned page of init's own BSS (making it resident and writable *before* the
clone write-protects it — a never-faulted lazy page would take a DEMAND fault, not a COW one),
calls the existing `fork_raw()`, has parent and child write **distinct values to the same virtual
address**, verifies isolation from userspace, and exits the child through the existing NR 16.
**No new script, syscall, ABI lane, marker family or userspace binary**: it reuses
`IPC_RECV_PROOF_SENDER_WAKE_FORK_*` and `FORK_PROOF_*`. Nothing in fork, ELF, scheduler, VM,
capability or syscall semantics is altered to make it pass.

**THE GATE IS NOW MANDATORY.** With the selector on, the smoke FAILS on zero fork transactions,
zero COW faults, zero `path=private_copy`, disagreeing `BEGIN`/`DONE`/`HANDLED` counts, or a
missing userspace isolation check. Conditionality survives only on the selector itself.

**BROAD-PATH QUALIFICATION FIRST — three consecutive runs, unchanged handler.** Identical every
time: exactly one fork transaction (`FORK_BEGIN` = `FORK_DONE` = 1); `FAULT_BEGIN` = `DONE` =
`HANDLED_COW` = 4, all four `path=private_copy`; ASID 1 (parent, tid 1) and ASID 5 (child, tid
10000), at `0x464000` and the stack; parent wrote `0xa1`, child `0xc2`, at the **same** VA, each
observing only its own; zero unhandled, panic, double fault, `VM_COW_FAIL`, refcount underflow,
writable-shared alias, stale cap or capability exhaustion. The witness executes the production
Fork syscall from a real userspace process and is recovered by ordinary broad PageFault handling —
nothing kernel-synthetic. The recovery is the historical shape plus the stack page.

**THE OBSERVED BROAD ORDER became the audit reference**, rather than the attempt's own description
of itself: `FAULT_BEGIN` → `PHASE_METADATA writable=0` → `PHASE_FRAME_ALLOC new_pa` →
`PHASE_PT_UPDATE` → `VM_TLB_LOCAL_FLUSH` → `VM_TLB_SHOOTDOWN_DEFERRED reason=smp_not_live` →
`VM_TLB_SHOOTDOWN_PREP_DONE` → `PHASE_TLB_FLUSH` → `VM_COW_DONE path=private_copy` →
`PAGE_FAULT_HANDLED_COW`.

**THE TRANSACTION.** `cow_recover_private_copy_split` revalidates the cnode, that the mapping is
still present and still NOT writable, that the page is still COW-marked, and that `{cpu, tid,
asid}` is still the incarnation that was classified — all before the first mutation, so every
`Refused*` outcome is safe to hand back to the broad arm. Then: one frame (rank 6) → the object
slot through `create_memory_object_slot_locked` (rank 6) → the cap through
`mint_capability_with_memory_ref_split` into the **exact faulting task's** cnode (rank 6 then 4)
→ the broad path's rights-and-object resolution against that exact task → the page copy with no
lock held → `map_page`, whose arch backend writes the PTE and then invalidates locally, so
replacement precedes invalidation by construction → the refcount transition and COW-mark clear in
ONE rank-6 acquisition → the generation-matched shootdown with **no domain lock held** → and the
old frame's reclaim **only after the acknowledgement**. No two domain locks are held at once.

**ONE OWNER PER EFFECT.** The rank-6 object-slot policy — capacity screen, id allocation, slot
install, the three initial refcounts — and the per-kind rights rule are each stated once and
driven by BOTH creators. A private-copy COW frame created with different starting refcounts than
every other anonymous object is the kind of divergence that surfaces later as a leak rather than
as a failure.

**FAIL-CLOSED IS NOT DECLINE.** The outcome is deliberately three-way. `Refused*` mutated nothing
and may fall back. `FailedClosed*` allocated a frame, so it may NOT — the broad arm would allocate
a second one for a fault it never saw declined — and it carries the EXACT `KernelError` the broad
arm produces at that same step, so the trap the caller finally reports is the one it would have
reported anyway. All five post-allocation failure arms run one shared inverse.

**ROUTED, x86_64 ONLY.** Admission goes through the existing pure classifier and routing matrix:
an x86_64 user WRITE fault classified `CowCandidate` on a present, non-writable page. The
`already_writable` arm — a bare mark clear, with zero live witnesses — stays broad. Demand and
terminal PageFault are untouched, AArch64 and RISC-V are unchanged, and no shipped profile
produces a COW private-copy witness on either.

**LIVE, FIVE CONSECUTIVE FRESH BOOTS.** Identical every run: 1 fork; 4 faults; 4
`path=private_copy`; 4 `PAGE_FAULT_HANDLED_COW`; **4 `VM_COW_SPLIT_COMMITTED`, all `acked=1`**; 4
`QUEUE_ADVANCE_BROAD_DISPATCH_SKIPPED reason=cow_recovered`; 0 refusals; 0 fail-closed; isolation
OK for both roles. Across all five: **0 `PF_PROOF_COW_HANDLE_OK`** — the broad handler's own
success marker, meaning zero broad COW recovery for the routed faults — and 0 unhandled, panic,
double fault, `VM_COW_FAIL`, refcount underflow, writable-shared alias, shootdown failure, stale
cap or unacknowledged shootdown. Parent and child share `old_pa` per VA and each receives a
distinct `new_pa`: the private copy, observed.

**THE BROAD-VERSUS-SPLIT MARKER DELTA, and every difference explained.** `FAULT_BEGIN`,
`VM_COW_DONE path=private_copy`, `PAGE_FAULT_HANDLED_COW` and the isolation checks are UNCHANGED
at 4/4/4/2. Three markers move, all of them expected: `PF_PROOF_COW_HANDLE_OK` 4 → 0 and
`VM_TLB_SHOOTDOWN_PREP_DONE` 4 → 0, because the broad handler no longer runs for these faults;
`VM_TLB_SHOOTDOWN_DEFERRED` 5 → 1, because the four COW deferrals are replaced by real
acknowledged shootdowns and the one survivor belongs to an unrelated unmap. Two appear:
`VM_COW_SPLIT_COMMITTED` and `reason=cow_recovered`, 0 → 4 each.

**Two guards re-derived, neither weakened.** `both_bridges_skip_the_broad_arm_on_post_work` now
ENUMERATES every legal broad-skip arm per bridge instead of counting to two: a recovered COW fault
is a third legal reason and is neither of the others — it publishes no deferral, so it is not a
queue advance, and owes no architecture tail work, so it is not post-work — so it carries its own
`cow_recovered` reason, and the guard additionally pins that RISC-V must NOT carry it. The smoke's
shootdown gate keeps its claim and widens what satisfies it: a local flush must still account for
the remote shootdown, but the broad owner accounts by DEFERRING and the split owner by PERFORMING
it, and requiring the deferral marker specifically would fail the owner doing the stronger thing.

**Unchanged.** Demand PageFault stays broad and unchanged, and the guard recording its missing
live witness and its map-failure rollback prerequisite is intact. Terminal-fault routing is
untouched and the U9-FT4 AArch64 witness still passes. AArch64 and RISC-V take no COW route.
Blocking IpcRecv, fault-report delivery, WA3C2, endpoint creation, Spawn/Fork, the futex features
and RPi5 are untouched. **The census remains 2 / 0 / 2** — both terminal acquisition sites remain
reachable by their residual classes, so neither is retired. ***U9 remains OPEN*** and
direct-IpcCall production remains OFF (`ipccall_direct_production_enabled()` is `const false`).
U9-COW2 is CENSUS-DELTA 0, so the canonical stage arithmetic is unchanged.
### 199D-WA3C2 — authoritative endpoint-waiter ownership, and the x86_64 direct-IPC production default. CENSUS-DELTA 0.

**199D-WA3C2 — `WAITER_OWNERSHIP_EXCLUSIVE=yes` now holds, and `ipccall_direct_production_enabled()`
is `cfg!(target_arch = "x86_64")` instead of `const false`.** The census stays **2 / 0 / 2**.

**What WA1-GATE was protecting against.** Stage 199D-WA1-GATE set the direct-IPC production
default to an unconditional `false` because the endpoint receive-waiter table was not exclusive.
The direct NR6/NR7 transactions publish the reply record, the provisional server-local reply cap
and the receiver's user memory BEFORE claiming the endpoint waiter — and the claim *removes* the
waiter. Between that removal and the transaction's settle, the waiter table says "nobody is
waiting on this endpoint" while an in-flight transaction is still going to deliver into, and wake,
that exact incarnation. Nothing recorded the window, so a second receiver could publish into the
endpoint and become the target of a wake it never earned.

**The wiring is structural, not scattered.** WA2A-R2 shipped `waiter_ownership.rs` with zero
production callers. WA3C2 wires it inside the two functions that are already the single publish
point and the single clear point of the authoritative waiter table —
`IpcSubsystem::publish_endpoint_waiter` and `IpcSubsystem::remove_endpoint_waiter_at`. That is the
same argument `release_direct_ack_lease` and the waiter census already make in those two bodies: a
new removal or publication path inherits ownership for free and cannot forget it. ARM and RETIRE
therefore have production callers on **every** waiter lifecycle edge — publication,
last-receiver-wins replacement, legacy delivery, ordinary and reply timeout, notification wake,
endpoint destruction and task death — without one scattered call. CLAIM, CONSUME, CANCEL and
RESTORE are the explicit half, used where an owner must hold an incarnation across a rank-3
release: the off-lock NR6/NR7 transactions and the shared-region finalizer claim through
`SharedKernel::sr_claim_endpoint_waiter_split`, which now takes a `WaiterOwner` and mints the
token before removing the waiter.

**The exclusivity, and why `arm_current` was not weakened.** A claim keeps the ownership slot
occupied for the whole off-lock window. `arm_current` refuses an occupied slot, so a publication
that would take the endpoint out from under a live claim is REFUSED —
`PublishWaiterOutcome::WaiterOwnershipBusy`, with the waiter table, the direct-ack lease and the
waiter census all exactly as found. The refusal is decided in a pre-flight
(`waiter_ownership_publication_admits`) that asks the ownership SLOT rather than the displaced
record, because the common conflict is precisely the one with no displaced record to look at: an
empty waiter slot whose incarnation an owner is still driving.
`block_current_on_receive_with_deadline` is the ONE owner of the busy policy — it reverses ranks 2
and 1 and answers `WouldBlock`. It is deliberately not the `QueueNonEmpty` answer, which means "a
message is waiting, dequeue it now"; here the queue is empty, and returning that would send the
recv loop back for a dequeue that finds nothing and re-blocks into the same claim. The window is
bounded by the OWNER's settle, which happens on that transaction's own commit or rollback and
never depends on the refused receiver making progress, so the retry cannot livelock against
itself.

**The displaced-receiver defect is repaired, and last-receiver-wins is preserved.**
`publish_recv_waiter_locked` used to log `D2_RECV_WAITER_DISPLACED` and DROP the displaced record,
leaving the old receiver blocked with neither a waiter nor an owner. Replacement still happens;
what changed is that the departing incarnation now reaches a terminal ownership state under a named
owner first — CLAIM(`WaiterOwner::Teardown`) → CANCEL → RETIRE → ARM(new). Claiming first is what
makes the transition exclusive: if a direct transaction already owns the departing incarnation the
claim is refused and the whole displacement is refused with it, rather than raced. CANCEL rather
than CONSUME, because a displaced receiver was abandoned, not delivered to.

> **Superseded by IPC-DISPLACE1 (2026-11-09).** The transition above ended the departing
> incarnation's *ownership*, but not the task: the replaced receiver stayed
> `Blocked(EndpointReceive)` with no record, so delivery and destroy could never reach it. A
> different receiver is now refused (`ReceiverAlreadyWaiting`, answered `QueueFull`) with zero
> mutation, and only the same receiver's newer wait supersedes its own record; see `doc/IPC.md`
> §8.7.

**Terminal balance, and the leak WA3C2 closes.** Every claim site now settles on every terminal
arm. Two arms previously wrote `let _ = claim;` — the direct request's `ServerGone` and the direct
reply's `CallerGone` — which correctly left the waiter removed but LEAKED the ownership slot,
wedging that endpoint index against the replacement task about to receive on it. Both now CANCEL.
`the_ownership_primitive_has_production_callers` censuses this from source: one claim site per
transaction body, settles counted per body (request 3, reply 6, shared-region finalizer 4), and
`let _ = claim;` forbidden outright. A recycled endpoint index is handled too:
`waiter_ownership_retire_superseded` reclaims a slot naming a superseded endpoint generation,
which no exact key could ever retire — without it a destroyed-and-recreated endpoint would refuse
every future receiver.

**The gate is removed, and the default is unconfined.** `ipccall_direct_production_enabled()` is
`cfg!(target_arch = "x86_64")`. Because that term is `true` on x86_64, every consumer —
`ipccall_direct_admission_enabled`, `ipccall_direct_publication_enabled` and both
`*_endpoint_admitted` predicates — short-circuits before consulting any oracle endpoint or knob.
Ordinary production endpoints are admitted; the oracle's provisioned index has no special status
and the predicate never reads it. The existing selectors still START their workloads; they no
longer decide admission. `ordinary_production_reaches_direct_nr6_and_nr7_on_x86_64` checks this
behaviourally with NO selector armed, across four arbitrary endpoint indices, and
`no_branch_silently_restores_the_production_default` pins that the predicate's whole body is the
architecture test with no `||`, `&&`, `load(`, `enabled()`, `oracle`, `proof` or `feature = ` term
in it. `true` on x86_64 only — AArch64 and RISC-V keep the legacy path until their own profiles
qualify, which is a scope statement, not a gate to re-open.

**The blocked-recv acknowledgement had to become reachable from the split route, or the default
would have retired it.** The off-lock blocking-IpcRecv route delivered by U9-RX3/RX4 yielded the
whole receive whenever `ipccall_direct_publication_enabled()` was true, because the NR6/NR7
acknowledgements could only be published from the broad blocked-recv arm. With the production
default on, that yield would have fired on every x86_64 boot and silently retired a delivered
route. The two publication bodies are therefore now shared —
`publish_ipccall_direct_blocked_server_ack_with` / `publish_ipcreply_direct_blocked_caller_ack_with`,
parameterised by the receiver ASID and the live-waiter read — so the broad arm and the split route
run the identical reserve → verify → commit sequence instead of one re-deriving it. The split route
publishes its own acknowledgements from the same fully-committed recv-v2 point. What still needs a
broad `&KernelState` stays on the wrappers: the `..._SMP_SERVER_BLOCKED` / `..._SMP_CALLER_BLOCKED`
markers, which re-verify runqueue absence and home-CPU placement against authoritative broad state.
While any direct proof/oracle selector is armed the route yields exactly as it did at `894cc5a`;
that policy has one named owner, `blocked_recv_split_route_yields_to_broad_arm()`, and it is
deliberately not an admission question, so the split dispatcher's admission logic still carries no
proof-gate term. On AArch64 the yield is unchanged in full, because that oracle's live round-trip
depends on blocked-recv work this route does not reproduce.

**Live acceptance.** A default x86_64 core boot with NO direct-oracle feature and NO knob:
`IPC_DIRECT_PATH_COUNTERS phase=settled dir=nr6 attempts=2 eligible=2 declined_pre_txn=1
completed=1 failed=0 legacy_fallback=0 balanced=1` and `IPC_DIRECT_ACK_COUNTERS phase=settled
dir=nr6 reserve=1 commit=1 consume=1 cancel=0 live=0 high_watermark=1` — an ordinary production
direct NR6 completed off-lock on a production endpoint, with **zero live records at quiescence**
and every fuse at zero; the split blocking-IpcRecv route stayed live alongside it
(`IPC_RECV_BLOCK_SPLIT_DONE` n=3). `qemu-x86_64-ap-cross-cpu-reply-smoke.sh` five consecutive
times, each `STAGE_199_IPCREPLY_DIRECT_SMP_REPLY_USER_SEAL … sender_cpu=1 receiver_cpu=0
cross_cpu=1 saved_resume=1 ring3_payload_read=1 ring3_metadata_read=1 duplicate_replies_refused=1
result=ok` and `STAGE_199_IPCCALL_REPLY_DIRECT_SMP_SEAL … cross_cpu_request=1 cross_cpu_reply=1
request_copies=1 reply_copies=1 server_wakes=1 caller_wakes=1 duplicate_deliveries=0
duplicate_replies=0 result=ok`. The AP cross-CPU request, user-consume and saved-return profiles,
`qemu-x86_64-ap-recv-v2-block-smoke.sh`, `qemu-ipccall-reply-direct-x86_64-smoke.sh` and
`qemu-ipccall-direct-x86_64-smp-request-smoke.sh` all pass. AArch64 and RISC-V core smokes pass, as
do `qemu-ipccall-reply-direct-aarch64-smoke.sh`, `qemu-ipccall-reply-direct-riscv64-smoke.sh` and
`qemu-shared-region-direct-riscv64-smoke.sh`.

**Pre-existing failures, measured at `894cc5a` and unchanged here.** Four profiles are red at
base and at head with **byte-identical failure sets**, compared line-for-line out of an isolated
`894cc5a` worktree: `qemu-shared-region-direct-x86_64-smoke.sh`,
`qemu-shared-region-direct-aarch64-smoke.sh` (9 failures each side),
`qemu-ipc-reply-timeout-x86_64-retirement-smoke.sh` (5 each side) and
`qemu-x86-exit-current-task-smoke.sh` (40 each side). None is caused or worsened by WA3C2, and
none is repaired by it.

**Unchanged.** The lock-rank order, the D3 unmap-before-ACK-before-reclaim fence, terminal-fault
routing, the COW route delivered by U9-COW2, demand PageFault, Spawn/Fork/Exit, endpoint creation,
the futex features and RPi5 are all untouched. `arm_current` is not weakened, no new syscall, ABI
lane, cap slot, script, selector, workload or marker family is introduced, and the ownership table
remains rank-3 co-located with module-private methods reachable only through the typed
`IpcSubsystem::waiter_ownership_*` surface. **The census remains 2 / 0 / 2** — both terminal
acquisition sites keep residual classes, so neither is retired. ***U9 remains OPEN.*** WA3C2 is
CENSUS-DELTA 0, so the canonical stage arithmetic is unchanged; it is the prerequisite 199G/U9
named, and it is now met.

## 199D-DW2 / 199G-C5C — the shared trap bridge never saved the entering task's context (WIP; NOT delivered)

**The defect.** `arch/trap_entry.rs::handle_trap_entry_shared` — the bridge x86_64 and AArch64
actually run — never saved the entering task's register context to its TCB before dispatching,
although the raw x86_64 bridge in `arch/x86_64/trap.rs:714` does exactly that and documents it as
essential: the IPC blocking path does not call `sync_current_thread_from_frame`, so without it a
task that blocks through the broad handler keeps whatever context an earlier trap left behind. A
second cell of the same defect sat on the `QueueAdvanceCommitted` arm, which read the parked
identity from `futex_wait_dispatch_outgoing` alone; a blocking receive or send publishes the
D2-RECV / D2-SEND deferrals instead, so that call returned `None` and captured nothing. The RISC-V
bridge took the second fix in 199G-B §2; this is the shared x86_64/AArch64 cell of both.

**Why it was silent.** Only a delivery that RETURNS a value through the blocked syscall can see it.
PM blocked in `ipc_recv` with a TCB context stale from its previous `ipc_reply` trap
(`g0=7 arg0=65538` — the IpcReply syscall number and the reply cap). The direct NR 6 request wrote
its payload and metadata into PM's buffers and woke it; PM resumed at the return address of that
earlier reply and re-executed the receive against an empty endpoint queue, because a direct
delivery enqueues nothing. A legacy send survived only by accident — it leaves the message in the
queue for the re-executed receive to find. Proven pre-existing at `5680287` with byte-identical
last `USER_LOG` and counters `attempts=2 eligible=2 declined_pre_txn=1 completed=1
legacy_fallback=0`.

**Causality, measured.** After the two-part repair, x86_64 PM receives the request
(`PM_RECV_GOT_MSG opcode=11 len=48 reply_cap=Some(131074) sender_tid=1`), spawns
(`PM_SPAWN_CAP_RESULT ok=1`, ×3), replies (`PM_SPAWN_V5_CAP_REPLY`), init decodes
(`INIT_SPAWN_V5_REPLY_RECV_OK`, ×8), service-entry MISSING is 0 and the NR 1 route reports
`IPC_SEND_SPLIT_DONE … result=direct_delivery`. Three consecutive runs of each of four x86_64
cells (default, recv-proof, send-plain oracle, send-enqueue oracle) are byte-identical in every
counter, with zero panics and zero faults. The `blocked_recv_state` residue noted earlier is a
real, separate divergence from the legacy path's contract, but it was NOT shown causal and was
NOT changed.

**NR 1 status.** x86_64 and RISC-V positively exercise NR 1 live — x86_64 shows plain delivery,
ordinary-cap direct delivery and buffered enqueue all reaching the split route
(`result=direct_delivery` ×2, `result=enqueued` ×3 across the cells); RISC-V shows one
`result=direct_delivery`. All six `stage199gc4_nr1_terminal_edges` guards pass, hosted is
5037/0/2, the census is unchanged at **2 / 0 / 2**, and all three freestanding builds are clean.

**Why this is NOT delivered.** AArch64 still has no NR 1 witness, and the blocker is neither NR 1
nor a profile-composition question. Its core smoke's own U9-FT4 witness *requires* the terminal
fault it asserts, so the "fault proof" and the "service chain" are not separable by any existing
knob: the fault IS the service chain failing. init's `IpcCall` to PM enters
(`IPC_CALL_BEGIN tid=1`), performs the split delivery and wakes PM, and then never completes —
no `IPC_CALL_SENT_OR_QUEUED tid=1` is ever emitted — and init faults reading 0x0 at `rip=0x4030e4`
inside `spawn_v5_cap`, before its first `INIT_SPAWN_V5_REPLY_RECV_BEGIN`. This is byte-identical at
`c399e13`: `IPC_CALL_BEGIN`=2, `IPC_CALL_SENT_OR_QUEUED`=1 (tid 2 only), one
`PAGE_FAULT_ENTRY tid=1 addr=0x0`. The repair advances the chain (PM messages 1 → 2, spawns
0 → 1) but does not reach it. Repairing it is a separate owner and a separate qualification, so
per the standing rule the WIP is retained and **main is unchanged**.

**Two other pre-existing red cells, newly diagnosable.** The send-ordinary-cap and
send-reply-cap oracles previously never ran at all on x86_64 (only their `_SET`/`_COORD_OK`
markers appeared). With the chain alive they now run and fail at `Fork`:
`FORK_COW_FAIL reason=cap_full kernel_error=CapabilityFull syscall_code=255`, at `step=register`,
with `reserved_cnode_slots=6664` against `max_total_cnode_slots=262144` — so not the aggregate
slot budget but the child cspace-slot `Vec`, whose backing PT frame pool has drained from 186 free
frames to 5 because the service chain now legitimately populates 13 live tasks each reserving a
512-slot cnode. The first fork in the boot succeeds; the second does not. This is a capacity
consequence of the system working, not a defect in Fork or in NR 1, and it is outside this
change's owner set. The x86_64 ordinary-cap NR 1 class is witnessed anyway, through the production
service chain rather than through its oracle.

## 199E-A64CALL / 199G-C5D — the AArch64 TLS lane addressed x15, and NR 1 is now live on all three architectures (WIP; NOT delivered)

**The defect.** `REG_X18_TLS` was `15`. The AArch64 vector glue fills `user_gprs` with a straight
`for idx in 0..31 { lane[idx] = frame.gprs[idx] }` over x0..x30, so lane N *is* xN: a lane of 15
addressed **x15**, not x18. Every return to EL0 therefore wrote `tls.unwrap_or(0)` over the user's
live x15 — and TLS is unset for these tasks, so that meant zeroing it — while x18, the register
the constant is named for and the one the whole TLS design targets, was never written at all.

**Why it was silent.** It only bites when userspace keeps a live value in x15 across a syscall.
init's `spawn_v5_cap` does: LLVM parks a pointer in x15 across the `svc`, and the very next
instruction, `ldr x8, [x15]`, faulted reading 0x0 at `rip=0x4030e4`. Measured at the boundary:
the entering vector frame carried `x15=0x4648a8` into the IpcCall and the departing frame carried
`x15=0x0` back out, with x14 and ELR intact — the snapshot was correct and only the AArch64
writeback was wrong, so the repair is confined to that owner. Writing lane 18 is sound only
because the AArch64 **userspace** target now builds with `+reserve-x18`; the rebuilt init went
from 124 x18 references to 0. The kernel target is deliberately untouched — its own register
allocation has no bearing on the user context it restores.

**Correcting an earlier record.** The 199D-DW2 entry above states that init's `IpcCall` "never
completes — no `IPC_CALL_SENT_OR_QUEUED tid=1` is ever emitted". That inference was wrong. The
`Ok(true)` split-delivery arm of `handle_ipc_call` returns success *without* emitting that marker,
so the call did complete; the fault came after a correct return, on the clobbered x15. The
observation was accurate, the conclusion drawn from it was not.

**Result.** The AArch64 service chain runs for the first time and now matches x86_64 exactly:
`PM_RECV_GOT_MSG` 9, `PM_SPAWN_CAP_RESULT` 3, `INIT_SPAWN_V5_REPLY_RECV_OK` 8, service-entry
MISSING 0, zero faults — identical across three consecutive runs. **NR 1 is now positively
exercised on all three architectures**: AArch64 shows `IPC_SEND_SPLIT_DONE … result=direct_delivery`
in the default cell, and its plain-send and enqueue-send oracle cells produce the same shape as
x86_64's (plain: 2 direct + 2 enqueued; enqueue: 1 direct + 3 enqueued), both cells exiting 0 with
zero blockers. x86_64 and RISC-V core smokes are green with one `direct_delivery` each. Hosted is
5039/0/2, the census is unchanged at **2 / 0 / 2**, and all six `stage199gc4_nr1_terminal_edges`
guards pass.

**U9-FT4 got a real trigger.** The fault that witness observed was never armed by anything — it
*was* the defect above. Repairing it removed the only terminal fault any AArch64 profile produced.
Rather than weaken or drop the witness, and with explicit authorization to override the
no-new-selector rule, it was given a deliberate trigger: default-off
`yarm.aarch64_terminal_fault_oracle=1`, init startup slot-5 selector 21 (1–8 and 20 were taken,
and it is written only when slot 5 is still free), and one init arm that takes a single
intentional unhandled read at 0x0, placed before the SpawnV5 chain so the replacement the queue
advance selects is still the supervisor (tid 2). The smoke's U9-FT4 block is unchanged byte for
byte and still fully positive; it is gated behind `TERMINAL_FAULT_ORACLE=1` so it runs in its own
cell. All 17 assertions pass there, three consecutive runs. The old init fault is NOT service-chain
behaviour and is not described as such anywhere.

**Why this is NOT delivered.** The AArch64 *default* cell still exits 1, on one newly reachable
line: `supervisor.srv control recv error: WrongObject`, four times, after which the supervisor
logs and continues (five `SUPERVISOR_EVENT_LOOP_TICK` follow) and the boot reaches clean terminal
idle. It is localized: the supervisor's `ipc_recv_with_deadline` BLOCKS, and on resume nothing
encodes its completion, because on AArch64 `recv_completion` is consumed only under
`#[cfg(feature = "ipc-reply-timeout-oracle-core")]`. With no completion consumed the restore path
falls through to the argument mirror, so x0 comes back holding the endpoint cap (65539) with
`meta.status` still `u64::MAX`, and the aarch64/riscv64 user-rt rule
`if ret.ret0 != 0 && meta.status == u64::MAX` decodes that as `WrongObject`. A timed receive that
returns *without* blocking is unaffected — the error convention encodes `TimedOut` correctly and
user-rt maps it to `Ok(None)` — which is why both oracle cells, where the receive never blocks,
are clean, and why x86_64 (0 occurrences) and RISC-V (0 occurrences, and no `WrongObject` in its
blocker list at all) never show it. This is NOT the benign cross-arch lifecycle self-query the
`BLOCKER_EXCLUDE_REGEX` already tolerates: that one is `SUPERVISOR_LIFECYCLE_QUERY_ERR` and occurs
zero times here. Repairing it means promoting a feature-gated reply-timeout path into production —
the consumer also calls `maybe_emit_reply_timeout_class_retired()` — which is a separate promotion
with its own qualification and exactly the broadening this pass is told not to do. It is therefore
recorded, not excluded and not guessed at, and main is unchanged.

## 199E-A64RC / 199G-C5E — the AArch64 blocked-receive completion was published but never consumable, and NR 1 is delivered

**The defect.** The producer was never gated. `publish_blocked_recv_timeout_result_with_identity`
parks a generation-bearing `BlockedSyscallCompletion` on every port and every build, and its own
doc states the contract: x86_64 and RISC-V additionally install an equivalent saved result at
publication time and never consume the record, while **AArch64 "must NOT write a result register"**
there — its resume boundary mirrors `arg0..arg5` into `x0..x5` — and so "consumes it at its resume
boundary". The drain that feeds it is production-live too: U7 removed the feature gate from
`run_due_ipc_timeout_work`, which the shared trap entry calls unconditionally.

Only the AArch64 **consumer** was still compiled behind `ipc-reply-timeout-oracle-core`. So a
default build published a completion that port could never apply: the argument mirror put the
receive's own arguments back into `x0..x5`, and user-rt read `x0` (the endpoint cap, 65539) with
`meta.status` still `u64::MAX` and, by the aarch64/riscv64 rule
`if ret.ret0 != 0 && meta.status == u64::MAX`, decoded a spurious `WrongObject`. That is the
`supervisor.srv control recv error: WrongObject` the default AArch64 boot failed on — four times
per boot, on a receive that genuinely blocked. A timed receive that returns *without* blocking was
never affected, which is why both NR 1 oracle cells were already clean and why x86_64 and RISC-V
never showed it.

**The repair, mechanism separated from telemetry.** Both AArch64 resume boundaries — the in-lock
writer and the post-lock `direct_dispatch_resume_incoming_core` — now consume the recv completion
unconditionally, exactly as their blocked-SEND siblings already did, and
`direct_dispatch_take_completion_split` is ungated for the same reason.
`maybe_emit_reply_timeout_class_retired` stays gated at both sites: it is the reply-timeout proof's
attestation, not the completion mechanism. `encode_blocked_send_completion` became
`encode_blocked_completion_result` — the recv class had been open-coding the identical two writes
at each boundary, so there is now one completion-apply owner for both classes.

**Scope, corrected by live evidence.** Ungating `ThreadRestoreFacts::recv_completion` outright was
too wide: its take runs in `take_thread_restore_facts`, which both callers of the SHARED bridge
reach, so x86_64 began consuming a record it never had. For x86_64 and RISC-V that take is a pure
side effect — it clears the record along with `ipc_timeout_fired` and `blocked_recv_state` — and
the x86_64 server-death profile changed failure sets, gaining the forbidden
`IPC_SERVER_DEATH_WRONG_SERVER_IDENTITY` and `IPC_SERVER_DEATH_WRONG_RECORD_GENERATION`. The scope
is now `any(feature = "ipc-reply-timeout-oracle-core", target_arch = "aarch64")`: AArch64 takes it
in both feature states, every other port keeps exactly the behaviour it had. RISC-V's own consumer
is untouched and still gated.

**Live result.** The AArch64 default cell is green, three consecutive runs, with `WrongObject` 0
(was 4) and 8–9 `AARCH64_BLOCKED_SYSCALL_COMPLETION_CONSUMED` — the consumer applying real
completions — while the service chain is unchanged at PM 9 messages / 3 spawns, init 8 replies,
service-entry MISSING 0, zero faults and zero panics. All three core profiles exit 0 with one
`IPC_SEND_SPLIT_DONE` each; the plain and enqueue NR 1 cells on x86_64 and AArch64 each show 4
(2 direct + 2 enqueued, and 1 direct + 3 enqueued). The U9-FT4 deliberate-fault cell is
independently green, all 17 assertions. Hosted 5046/0/2, census **2 / 0 / 2**, all six NR 1
terminal-edge guards green, clippy 0 errors (647 vs 637 warnings at base, all of kinds already
present there), and all three freestanding builds clean.

**Pre-existing red, recorded honestly and NOT claimed green.** The three reply-timeout retirement
profiles fail identically at `5680287`, at `7e240e5` and here — the oracle workload never arms, so
every marker count is 0 (the script's "consumed more than once" line is a `!= 1` check reporting
0, not a duplicate). The three server-death profiles are red at base too; RISC-V's failure set is
byte-identical to base, and **x86_64's failure set changed** — the whole
`IPC_SERVER_DEATH_*` chain that was "required marker missing" at base now runs, and surfaces the
two forbidden wrong-identity/wrong-generation markers plus two ordering failures. That change is
byte-identical to `7e240e5`, i.e. it predates this pass and traces to the 199D-DW2 shared-bridge
context capture making the scenario reachable at all. It is a real signal about the server-death
path, it is outside this pass's owner set, and it needs its own increment; it is recorded here
rather than excluded or explained away.

## 199D-SD §1 — the server-death "wrong identity/generation" is not an arbitration race: the terminal cell is never armed in production (WIP; NOT delivered)

**What the failure actually is.** The x86_64 server-death profile reports
`IPC_SERVER_DEATH_WRONG_SERVER_IDENTITY armed_tid=0 armed_asid=0 item_tid=10009 item_asid=1
record_index=41` and `IPC_SERVER_DEATH_WRONG_RECORD_GENERATION armed_generation=0
item_generation=1`, then `outcome=stale_identity caller_wakes=0`. The armed side is **all zeros**,
which is the DEFAULT identity of an unarmed `reply_terminal_ownership` cell — not a competing
owner. The published item is not stale: the drain's own generation pre-check passed
(`reply_cap_generations[41] == Some(1)`, so it never reported `stale_record`) and the exiting
incarnation `{tid 10009, asid 1}` is exactly the one `take_server_reply_link` detached the link
from. Nothing raced. There was simply nothing armed to claim against, so the blocked caller is
never woken with `ServerGone`: `caller_wakes=0`, `PeerDeath winners=0`.

**Why nothing is armed.** `arm_reply_terminal` has exactly one production caller,
`arm_production_reply_deadline`, and that function has exactly one call site —
`block_current_on_receive_with_deadline` in `kernel/boot/ipc_state.rs`, the **in-lock** blocking
receive. But NR 2 / NR 5 blocking receives are serviced by the **pre-lock split route**,
`try_split_blocking_ipc_recv_into_frame` in `kernel/syscall_split.rs`, which publishes its own
`IPC_RECV_BLOCK_REGISTER` and never arms anything. Both markers appear 118 times in one boot
because the two are paired per receive, which is what made the in-lock owner look reachable.
Temporary instrumentation inside `arm_production_reply_deadline` settled it: **0 invocations**
across an entire boot with 118 blocking receives.

**A second consequence of the same root cause.** The same dead function also owns production
reply-deadline registration, so `IPC_REPLY_TIMEOUT_ARMED` is **0** for a whole boot. Production
reply/call timeout registration is not running either — the terminal arming and the deadline
registration were both stranded when the blocking receive moved to the pre-lock route. The
`doc/KERNEL_UNLOCKING.md` 199E claim that "reply/call timeout registration is now ORDINARY
production code (`arm_production_reply_deadline`, ungated)" is true of the code but not of its
reachability on any port that takes the split route.

**Also recorded, and NOT a defect.** `IPC_SERVER_DEATH_DUPLICATE_TRANSITION class=deferred_reserved
count=2` and the two "marker out of order" failures come from the boot-global transition counter
and ordering stamps seeing an unrelated earlier server exit (tid 10000, ~6000 lines before the
witnessed scenario). They became visible only because the service chain now spawns and exits more
servers. The audit is boot-scoped where the witness is scenario-scoped.

**State.** One checkpoint is on WIP: `arm_production_reply_deadline` now separates ARMING from
DEADLINE REGISTRATION, so a caller that blocks on a reply receive without a finite timeout still
arms its terminal cell. That is necessary and correct, and it is **inert until the split route
calls it** — the in-lock owner it lives in is unreachable in production. Completing the repair
means giving the pre-lock route the same transaction through split seams, which is genuinely
multi-domain: the token check and the committed-blocked check read TCBs (task rank 2) while the
record lookup, terminal cell and deadline store are IPC rank 3. That is a real rank-ordered
transaction, not a wrapper, and it was not attempted here rather than risk a half-verified one.
NR 6 / NR 7 portability to AArch64 and RISC-V was not started. Main is unchanged.

## 199E-ARM — the split receive route now arms the reply terminal; server death settles (WIP; NOT delivered)

**What was wired.** `arm_reply_terminal_for_committed_block_locked` is the arming policy and it is
rank 3 only — everything it reads and writes lives in `IpcSubsystem`. It runs inside the SAME
`with_ipc_split_mut` scope that publishes the endpoint waiter, so a committed reply wait and its
terminal owner become visible together and there is no window in which a committed wait exists
with no owner to claim it. It arms only on a successful publish (a refused publish unwinds the
block), only for a genuine reply/call wait (a live `Available` reply record naming this exact
`{caller_tid, caller_asid}` at this exact reply endpoint, so ordinary receives and NR 2 / NR 5
timeout semantics are untouched), and regardless of any deadline — the cell is the single
authority for reply, timeout, peer death, caller exit and endpoint destruction, and only one of
those is a timeout. An identity already armed exactly is left alone rather than re-armed, because
`arm` bumps the cell epoch and would invalidate a deadline token keyed on the old one.

**Live result — server death now settles.** The witnessed scenario arms with the exact identity
and the drain wins:

```
IPC_REPLY_TERMINAL_ARMED_SPLIT caller_tid=1 caller_asid=1 record_index=0 record_generation=18
                               replier_tid=10009 blocked_recv_generation=17 finite_deadline=1
IPC_SERVER_DEATH_TERMINAL_CLAIM terminal=PeerDeath result=won record_index=0 record_generation=18
                                caller_tid=1 caller_asid=1 broad_lock=0
IPC_SERVER_DEATH_COMPLETION_COMMITTED code=10 caller_tid=1 caller_asid=1 runnable=1 result=ok
IPC_SERVER_DEATH_CALLER_ENQUEUED caller_tid=1 caller_asid=1 enqueues=1 result=ok
IPC_SERVER_DEATH_OK arch=x86_64 terminal=PeerDeath death_result=ServerDied caller_wakes=1
                    reply_aliases_invalid=1 reply_copies=0 result=ok
IPC_SERVER_DEATH_DRAIN outcome=Woken record_index=0 record_generation=18 result=ok
```

`IPC_SERVER_DEATH_WRONG_SERVER_IDENTITY` and `IPC_SERVER_DEATH_WRONG_RECORD_GENERATION` are gone,
and the blocked caller receives `ServerGone` exactly once. The profile's failure count falls from
15 to 3.

**The three that remain, and why they are one cause.** The finite-deadline STORE registration is
still dead: it additionally writes the caller's TCB (`reply_timeout_token`, `reply_timeout_clock`),
which is rank 2, so it cannot ride the rank-3 publish scope the way the arm does. That single gap
explains all three:

* `IPC_SERVER_DEATH_RECORD_LEAK detached=0 peer_death_winners=1` — the audit compares
  `LinkDetached` against `PeerDeathWinner`, and the `LinkDetached` counter is scoped by
  `arm_server_dies_link_scope`, which is called from `register_reply_receive_deadline`. With that
  registration dead the scope is never armed, so the detach is never counted while the winner is.
  It is a counting asymmetry, not an actual leaked record — the drain reports `outcome=Woken` and
  `reply_aliases_invalid=1 reply_copies=0`.
* the two `marker out of order` failures — boot-global ordering stamps observing an unrelated
  earlier server exit (tid 10000, ~6000 lines before the witnessed scenario), as already recorded.

**Next step, precisely.** The deadline half is a 2 → 3 → 2 sequence with compensation: rank 3
reserves the token (`arm_deadline_token` is itself IpcState-only), rank 2 publishes the handle into
the caller's TCB, and a rank-3 release compensates if that publish fails. No two domains are ever
held together. Until it lands, `IPC_REPLY_TIMEOUT_ARMED` stays 0 and §4's finite-timeout
requirement is unmet, so this is NOT delivered and NR 6 / NR 7 portability was not started. Main is
unchanged.

---

## DIRECT3-CAP-FINAL — capability-bearing direct replies, and NR6/NR7 on all three architectures

Production NR7 no longer reaches the broad dispatcher on any architecture.

### The ledger, three consecutive clean runs per architecture

| | total NR7 | blocked plain | blocked cap-bearing | queued | broad/legacy | refused pre-lock |
|---|---|---|---|---|---|---|
| x86_64  | 54 | 42 | 10 | 2 | **0** | 0 |
| AArch64 | 54 | 42 | 10 | 2 | **0** | 0 |
| RISC-V  | 54 | 41 | 10 | 2 | **0** | 1 |

`settled=10 restored=0 CapabilityFull=0 link failures=0 terminal losses=0 panic=0` on every run.
RISC-V's boot deterministically loses one reply to its own reply deadline; that reply is refused
pre-lock rather than entering the broad dispatcher to be refused there (see the residual matrix).

### The capability lane

The ten cap-bearing replies are one class: MemoryObject initramfs file-slice grants relayed
`tid 3 → VFS backend → initramfs server`, every one delivered through the `ordinary_cap`
materialization class to a committed-blocked caller. Rights verified at both relay hops
(`dst_rights=5 expected_rights=5 rights_ok=1`), object identity `match=1`. No DmaRegion,
shared-region or pin path is exercised, and none is claimed live.

The lane composes existing owners only — the transfer-envelope stash, the blocked-waiter
ordinary-cap producer and executor, the materialize/rollback seams, and the reply's own terminal,
authority, record and reverse-link owners. The full producer preference chain is retained so a
future class lands correctly rather than silently.

**Materialization cannot happen under the syscall, so the reply does not settle there.**
`ReplyTerminalContinuation` carries the exact reply-record identity, the `TerminalOwner` the
syscall won and deliberately did not settle, the one-shot authority identities and both
incarnations through `DispatchPostWork`. The executor then orders:

```
materialize → payload + meta copy
  ├─ failure → roll the minted cap fully back, then restore RETRYABLE reply ownership:
  │            terminal released at the SAME epoch, record back to Available, one-shot unspent
  └─ success → consume the record (THE one-shot barrier) → reclaim the reply authority
               → commit the terminal → close the reverse link → release the slot
               → complete and wake exactly once
```

Nothing is consumed, revoked, committed or released before the last step that may still require a
retry, and there is no broad fallback after any consuming step.

### Residual terminal-dispatch matrix (source-recomputed)

| edge | x86_64 | AArch64 | RISC-V |
|---|---|---|---|
| NR6 production terminal edges | 0 | 0 | 0 |
| NR7 production terminal edges | 0 | 0 | 0 |
| NR7 deterministic refusal (spent authority) | pre-lock | pre-lock | pre-lock |
| broad-lock census (`with_cpu / with_broad / TOTAL`) | 2 / 0 / 2 | 2 / 0 / 2 | 2 / 0 / 2 |

The census is unchanged at **2 / 0 / 2**. Both terminal acquisitions still exist, so **U9 remains
OPEN**: this increment empties the NR6/NR7 population that reached them, it does not delete them.

### Known red, unchanged and not weakened

The x86_64 reply-timeout retirement profile is red at `a3aa7cb` and remains red. Its first failure —
`oracle-identity ARMED count != 1 (got 0) for caller_tid=1` — reproduces identically at base; the
oracle never arms its identity cell, so it creates no reply-wins race. Four of base's five failures
are now fixed and the seal moved `timeout_wins=0 → 1`, with `reply_wins=0` unchanged. The oracle is
neither weakened, conditionalized nor deleted.

## U9-MO2 — backing-aware MemoryObject reclaim, and NR 28 off the terminal dispatchers

Production `CreateInitramfsFileSliceMo` (NR 28) no longer reaches the broad dispatcher on any
architecture. **NR 28 terminal edges 3 → 0.** The census is unchanged at **2 / 0 / 2**, so this is
CENSUS-DELTA 0.

### The obstacle was never the mint

Stage 191C excluded NR 28 from the split whitelist under the heading "capability-minting classes
stay global-lock-only". That heading named the wrong property. The mint was never what blocked the
class; the **unclassified backing** was. `MemoryObject` had two kinds and one reclaim rule, and the
rule was `free_frame(object.phys)` with no reference to the kind:

- for an `Anonymous` object that is right in direction but **under-frees**: it returns one page of
  a multi-page extent;
- for an `InitramfsFileSlice` — whose `phys` lies **inside the boot initrd blob** — it is not a
  leak but **corruption**: it inserts memory the object never owned into the allocator's free
  list, from where it is handed out again while the initrd is still mapped and still being read.

So an off-lock NR 28 route had no exact compensation to call for a failed mint. §1–§3 supplied one.

### §1 — one exhaustive backing rule

`MemoryBacking { AllocatorOwned, Borrowed }` with `MemoryObjectKind::backing()` a total `match` —
no wildcard arm, so a future kind **fails compilation until it is classified**. Both existing kinds
are derived from source, not assumed: `Anonymous` is `AllocatorOwned` (its `phys` comes from
`alloc_contiguous`); `InitramfsFileSlice` is `Borrowed` (its `phys` is the containing page of an
extent inside the immutable boot initrd, which no allocator ever handed out).

### §2/§3 — one release owner, and a transactional broad creator

`release_memory_object_slot_locked` is the single reclaim owner. It applies the rule, and for an
`AllocatorOwned` object returns the **exact extent** (`free_contiguous(phys, len / PAGE_SIZE)`),
repairing the multi-page under-free at the same time. All four reclaim sites route through it.
`create_memory_object_with_len_and_kind` became transactional: a failed mint releases the object it
had already installed through that same owner and propagates the original error, instead of
orphaning a registry slot.

### §4 — the route, and the three gates

`create_initramfs_file_slice_mo_split` composes existing owners only — the pure geometry rule
(extracted so the broad creator and the route compute the same object from the same inputs), the
rank-6 slot installer, the rank-6/rank-4 mint, and the backing-aware release owner — in rank order,
in disjoint (never nested) critical sections.

The pre-lock route's disposition is exhaustive by construction:

```
pre-mutation   PM/SystemServer gate, name bounds, user copy, UTF-8, prefix strip,
               CPIO lookup, empty-file check, offset derivation, cspace resolve
               → may still return None (unchanged broad fallback)
── first mutation: the object slot ────────────────────────────────────────────
post-mutation  success → set_ok(0, cap_id, file_len)
               failure → object released through the backing-aware owner,
                         mint's own refcount already rolled back,
                         caller sees the EXACT error the broad handler would return
               → never None
```

A post-mutation fallback is forbidden because it would let the broad handler build a **second**
object for a request it never saw refused.

Each architecture's gate is named rather than inferred, because an admission that stops at the
classifier while the arch ingress still zeroes `nr` is not an edge closed, it is an edge hidden:

| edge | gate | before | after |
|---|---|---|---|
| x86_64  | number-only classifier + dispatch arm (ABI already in frame) | broad | pre-lock |
| AArch64 | pre-split ABI import in `trap_entry.rs`, unconditional | broad | pre-lock |
| RISC-V  | `split_eligible` whitelist in `riscv64/trap.rs` | broad | pre-lock |

### Guards repointed, not relaxed

Four guards named NR 28 as permanently locked. Each was re-derived with its reason recorded:

- **`stage191c non_selected_classes_remain_locked`** — the list's heading was corrected to what the
  seam actually cannot serve (blocking, task-switching, page-table mutation), and a companion guard
  pins the mint exemption at **exactly one class wide**: no other minting or mapping class rides in
  on NR 28's admission.
- **`stage191e split_whitelist_unchanged_no_new_class`** — the candidate seam never owned the
  whitelist's contents; NR 28's admission came from §4 and is pinned by §4's own guards.
- **`stage199d feature_off_remains_marker_clean`** — this one was a **latent defect, not a bound**.
  It sliced a fixed 500 characters of the RISC-V whitelist, so once a member carried a comment the
  window stopped covering the tail of the expression, and a newly admitted NR could satisfy the
  "nothing else was added" count while escaping the membership assertions entirely. Widened to the
  whole `split_eligible` expression (`;` to `;`), as the sibling NR 5 guard already does, and the
  literal-NR count re-derived 5 → 6.
- **`stage29_whitelist_exhaustive`** — an exhaustive sweep of the whole NR space, widened by
  exactly one NR.

### §5 — qualification

**Hosted failure injection, every phase.** Each phase of the transaction is driven to failure and
the kernel checked for the three things a partial transaction would leave behind — an orphan
`MemoryObject` slot, a published capability, or a frame-allocator free list that moved:

| injected failure | phase | typed error | objects | caps | free list |
|---|---|---|---|---|---|
| zero-length file | pure geometry | `Vm(Misaligned)` | unchanged | unchanged | unchanged |
| range past end of initrd | pure geometry | `WrongObject` | unchanged | unchanged | unchanged |
| `offset + len` overflow | pure geometry | `WrongObject` | unchanged | unchanged | unchanged |
| MemoryObject table full | at first mutation | `MemoryObjectFull` | unchanged | unchanged | unchanged |
| destination cspace full | **after** the mutation | `CapabilityFull` | **rolled back** | unchanged | unchanged |
| cspace not provisioned | **after** the mutation | `TaskMissing` | **rolled back** | unchanged | unchanged |

The two post-mutation rows are the ones that matter, and each is proved to have genuinely reached
the rollback: `next_memory_object_id` advanced, so an object really was installed and then
compensated rather than the call short-circuiting before the mutation. A retry after a rolled-back
attempt then succeeds — the operational meaning of "compensated" is that the kernel can still serve
the request, not merely that it has not obviously corrupted itself. The success control pins the
exact unrounded extent in the kind, `Borrowed` backing, the containing-page physical base, the
one-page rounding of `7 + 100`, and `READ | MAP` with **no `WRITE`**. A separate test drives the
broad creator and the split transaction with the same inputs and asserts they produce the identical
kind, length and physical base.

**Live: three fresh clean boots per architecture.**

| | NR 28 calls | served pre-lock | **broad** | borrowed backing | distinct objects / caps | compensated failures |
|---|---|---|---|---|---|---|
| x86_64  | 5 / 5 / 5 | 5 / 5 / 5 | **0** | 5 / 5 / 5 | 5 / 5 | 0 |
| AArch64 | 1 / 1 / 1 | 1 / 1 / 1 | **0** | 1 / 1 / 1 | 1 / 1 | 0 |
| RISC-V  | 5 / 5 / 5 | 5 / 5 / 5 | **0** | 5 / 5 / 5 | 5 / 5 | 0 |

AArch64 issues **one** NR 28 rather than five. **The explanation originally given here — that
this was "a boot-depth fact about the workload, not a route fact" — was wrong, and the A64-DEPTH
work that followed found the real cause.** The AArch64 boot was genuinely shallower, but not
because of the workload: U9-MO2 §4 added NR 28 to the AArch64 ABI *import* list without adding it
to the finalize *writeback* gate, so the kernel did the work and discarded the return. Userspace
resumed with `x0` still holding its own `arg0`, decoded that as an error, and stopped before the
SpawnV5 chain. Measured at the two commits: `2aab8b7` boots fully (`PM_ELF_ZC_DONE`=5,
`SPAWN_FROM_MO_ENTER`=5) and `14db9ee` reaches 0/0.

The NR 28 evidence in the table above is still accurate — the one call AArch64 issued was served
pre-lock with `broad = 0` — but it was not the whole picture, because the evaluator counted only
kernel-side markers and so scored `result=ok` for a syscall whose *return* never arrived. That is
the second lesson recorded here: an edge claim needs the return, not just the work. The writeback
gate is now keyed on WHY finalize was called (`SplitFinalizeReason`) rather than on a syscall-number
allowlist a future class must remember to join, and both defects are repaired and qualified —
three consecutive green AArch64 exit-oracle, default-core and FT4 runs.

The AArch64 column is the three consecutive clean boots taken **after** the U9-RX4 witness repair
below; six were run in total and all six are green, one of which exercised the timeout branch that
had been misreported. The three boots taken before the repair carried identical NR 28 evidence —
`ok=1 split_ok=1 broad=0 borrowed=1` on every one — and the single smoke failure among them was the
witness, not the kernel.
`broad` is derived, not assumed — the broad handler and the pre-lock route both emit
`CREATE_INITRAMFS_FILE_SLICE_MO_OK`, and only the pre-lock route additionally emits
`..._SPLIT_OK`, so `broad = ok − split_ok`. The same evaluator run against the **pre-pass** boot log
reports `ok=5 split_ok=0 broad=5`, which is both the live "before" state of the 3 → 0 claim and the
proof that the evaluator is not vacuous.

**End to end, the borrowed object survives its whole life.** All five x86_64 objects are relayed to
PM as capability-bearing direct replies and consumed by `SpawnFromMemoryObject`: zero
`SPAWN_FROM_MO_WRONG_CAP`, zero `SPAWN_FROM_MO_BOUNDS_ERR`, five ELF parses, five
`PM_ELF_ZC_DONE` with non-zero `zc_pages` — the initrd extent is still intact and still mapped
*from the initrd*. Had the old unconditional `free_frame` handed those pages to the allocator, this
is precisely where it would surface. Zero `PMEM_ALLOC_PT_POOL_BUG`, zero double-frees, zero panics.

### The U9-RX4 witness had a second owner it did not know about

An AArch64 boot that lost the reply/timeout race failed the witness with
`a reply attempted after the timeout must be refused (refusals=0)`. The refusal had happened:

```
IPC_REPLY_TIMEOUT_OK arch=aarch64 terminal=Timeout timeout_result=TimedOut
                     caller_wakes=1 reply_aliases_invalid=1 late_reply_successes=0
IPCREPLY_DIRECT_REFUSED_PRE_LOCK record_index=0 record_generation=1 replier_tid=3
                     terminal=Settled reply_copies=0 caller_wakes=0 mutations=0
                     err=WrongObject result=ok
```

Since DIRECT3-CAP-FINAL §7 a spent-authority reply is refused **pre-lock** with the identical typed
error, rather than entering the broad dispatcher to be refused there. Two changes from the same
programme were never reconciled: both the U9-RX4 evaluator and the boot-blocker scanner knew only
the legacy `IPC_REPLY_FAIL … err=WrongObject` spelling, so a refusal that **happened** was reported
as a refusal that **did not**. It surfaced only now because the reply usually wins the race, and the
runs that first exercised the arm all won.

Neither fix weakens anything. The refusal is still required, and it is now additionally required to
be **inert** (`reply_copies=0 caller_wakes=0 mutations=0`) — a check the old form could not perform
at all, and which distinguishes a refusal from a partial reply wearing a refusal's marker. The
scanner exclusion is narrower than the legacy one beside it for the same reason. The evaluator's
self-test grows from 2 accepted / 8 rejected to **3 accepted / 10 rejected**: the pre-lock refusal
is accepted; a non-inert one and one naming a different record are rejected. Replayed against the
three saved logs, the two reply-wins still accept and the timeout-win now accepts. The four-tick
deadline, the workload and every causal assertion are untouched.

### Residual terminal-dispatch matrix (source-recomputed)

| edge | x86_64 | AArch64 | RISC-V |
|---|---|---|---|
| NR 28 production terminal edges | 0 | 0 | 0 |
| NR 28 broad-handler fallback (pre-mutation refusals) | retained | retained | retained |
| NR 6 / NR 7 production terminal edges | 0 | 0 | 0 |
| broad-lock census (`with_cpu / with_broad / TOTAL`) | 2 / 0 / 2 | 2 / 0 / 2 | 2 / 0 / 2 |

The census is unchanged at **2 / 0 / 2**. Both terminal acquisitions still exist, so **U9 remains
OPEN**: this increment empties the NR 28 population that reached them, it does not delete them.
`Spawn` / `Fork` / `Exit` remain broad, and no syscall or userspace ABI changed.

### What this does NOT claim

- No DmaRegion, shared-region or pin path is exercised or classified beyond the two kinds that
  exist. The rule is exhaustive over `MemoryObjectKind` **as it is**; a third kind fails
  compilation until someone classifies it, which is the point.
- The mint exemption is one class wide. `SpawnFromMemoryObject`, `VmAnonMap`, `TransferRelease`
  and the endpoint/notification constructors are still broad-lock-only and are guarded as such:
  NR 28's admission rests on its object's backing being borrowed, and nothing else inherits it.

## U9-SPAWN1 — one enqueue owner, NR 11 off the terminal dispatchers, and a spawn compensation ledger

Base `origin/main = 14db9ee`. Census `2 / 0 / 2` before and after. U9 remains OPEN.

### SP-1 — the task-enqueue owner

Eleven separate transcriptions of "put this task on a run queue" existed. They agreed today, which
is exactly why they were dangerous: nothing made them agree tomorrow. `src/kernel/task_enqueue.rs`
now states the policy once — reservation refusal, driver-affinity pin, class→priority, affinity
read, and the `SmpScheduler` primitives that own queue selection and the duplicate-enqueue refusal
— and the broad and split paths both delegate. Task-domain locks are released before the enqueue
and rank 1 is strictly last, so the plan is computed under rank 2 and committed under rank 1 with
neither held across the other.

### SP-2 — NR 11 terminal edges 3 → 0

`src/kernel/boot/spawn_thread_core.rs` owns the thread-incarnation lifecycle: TID allocation delta,
argument validation, parent facts, registration, initialization, TLS slot claim, and the exact
`unregister` that undoes a registration. The split route validates, allocates, registers and
initializes under rank 2, releases it, applies the TID cursor delta at rank 10, enqueues at rank 1
through SP-1, and returns through the nonswitching disposition. There is no `NotHandled` after any
mutation: everything that can still decline runs before the first one.

The same owner repaired a pre-existing broad-path leak. `spawn_user_thread` registered the
incarnation and then called `enqueue_task` with a bare `?`; a failed enqueue left a registered,
never-scheduled TCB behind for the life of the boot. Both paths now compensate through
`unregister_thread_incarnation_locked`.

Live witness, three consecutive fresh boots per architecture, scored by
`scripts/nr11-spawn-thread-oracle-eval.sh`:

| | `split_ok` | `broad` | `split_fail` | `bad_args` | `undone` | `tid_match` |
|---|---|---|---|---|---|---|
| x86_64  | 1 | 0 | 0 | 0 | 0 | 1 |
| AArch64 | 1 | 0 | 0 | 0 | 0 | 1 |
| RISC-V  | 1 | 0 | 0 | 0 | 0 | 1 |

`broad` is derived rather than observed: userspace saw a spawn succeed, so exactly one of the two
routes served it, and every success the split route did not claim was served broad.

### A64-DEPTH — the AArch64 witness, and why it did not exist

Two defects, both introduced by earlier work in this programme, both found only when the AArch64
NR 11 witness refused to appear.

**The writeback gate.** U9-MO2 §4 added NR 28 to the AArch64 ABI *import* list and not to the
finalize *writeback* gate. The kernel did the work and discarded the return; userspace resumed with
`x0` still holding its own `arg0` and decoded that as `Internal`. Measured: `2aab8b7` boots fully
(`PM_ELF_ZC_DONE`=5, `SPAWN_FROM_MO_ENTER`=5), `14db9ee` reaches 0/0. The gate is now keyed on WHY
finalize was called — a `SplitFinalizeReason` of `CompletedInThisTrap` commits unconditionally; the
pre-existing NR allowlist survives only for `PublishedTransition`, where it means something. A
syscall-number allowlist on a writeback path is a second admission surface that every future class
must remember to join, and forgetting it discards the result in total silence.

**The slot-5 collision.** Startup slot 5 is a mutually exclusive oracle selector: init reads one
value and runs exactly one scenario. 199E-A64CALL gave the terminal-fault oracle the bare literal
21; Stage 200D-0C1 gave 21 to the AArch64 `ExitCurrentTask` oracle through `exit_current_task_abi`,
which documents 20/21/22 as the reserved exit block. Nothing tied the two assignments together. The
kernel's `init_args[5] == 0` guard prevented a double *write* but could not help init tell them
apart, and init's terminal-fault arm is checked first and diverges — so the AArch64 exit oracle was
unreachable from the day it landed, and its profile failed in a way that looked like a hang inside
`spawn_thread`. `crates/yarm-ipc-abi/src/terminal_fault_oracle_abi.rs` is now the single owner of
that selector at 23; both ends encode and decode through it, and it asserts it cannot collide with
the exit block. The terminal-fault oracle moved rather than the exit oracle because the exit block
is a sealed, documented, three-architecture range whose x86_64 member had already shipped, whereas
this selector had no owner at all.

The witness counter itself was also wrong, and that is worth recording separately: it required the
marker name and `disposable_tid=` to be adjacent, which RISC-V's `arch=riscv64` field breaks, so a
healthy RISC-V boot scored `user_spawn_ok=0 broad=-1`. It is now a committed script whose
`--self-test` re-derives every marker spelling from the userspace source that emits them.

### SP-3 — the spawn transaction's provisional-resource ledger

All four image-loading spawn syscalls acquired the same resources in the same order and returned
through a bare `?` at every step. The arms were not equal:

| failing step | leaked |
|---|---|
| ELF load | one address space and its partially installed mappings |
| reservation | + two endpoints, four capabilities, one parent delegation |
| commit | + the reservation itself |

The last row could not be fixed locally. `spawn_user_task_from_image` is transactional *about the
reservation* — on failure it restores the same incarnation to `ReservedUnstarted` so the caller's
token stays valid — and no caller ever used that. The reserved TCB, its class slot, its kernel
stack and its process CNode stayed occupied for the rest of the boot.

`src/kernel/syscall/spawn_image_txn.rs` is the one place a spawn syscall commits and the one place
its failure unwinds. Resources are released in reverse acquisition order, each through its actual
owner:

| resource class | actual owner |
|---|---|
| task reservation; task/process records | `cancel_spawn_reservation` |
| ASID; ELF mappings; their frames; MemoryObject backing | `destroy_user_address_space_by_asid` |
| endpoints | `destroy_endpoint` |
| capabilities and their delegations | `revoke_capability_in_cnode`, whose cascade removes the copy delegated into the parent's cspace — so the ledger records only the root |

The reservation moves to the front, ahead of the first provisional address space. Nothing becomes
reachable by doing so: a reservation is `TaskStatus::Reserved` and cannot be dispatched, enqueued,
woken, blocked, joined or published as a waiter. The commit stays last, and it is the only step
that publishes a reachable task.

**Two findings from the failure-injection proofs.** Neither was in the audit that preceded them,
and both came from running the real owner against real failures rather than from reading it.

1. `create_user_address_space` returns *two* resources, not one: the ASID, and a MAP/READ/WRITE
   capability over it minted into the caller's cspace. Every handler discarded that as
   `_aspace_cap`, and `destroy_user_address_space_by_asid` does not own it. A failed spawn leaked a
   capability on **every** arm, including the earliest. It is now a ledger row; capacity is 9.

2. `destroy_user_address_space_by_asid` reclaims a drained mapping through `note_mapping_removed`
   and `reclaim_memory_object_for_phys`, both MemoryObject-scoped. A page the ELF loader took
   straight from the frame allocator has no MemoryObject, so nothing returns it: **one frame is
   lost per address-space teardown, spawn or not.** This is not the ledger's failure — the ledger
   calls the correct owner and the owner is incomplete — and it is proved pre-existing by a bare
   create / load / destroy cycle with no spawn, reservation, endpoint or transaction in it, which
   loses exactly the same frame three times running. Repairing it means teaching teardown which
   drained frames are allocator-owned and which are borrowed; the zero-copy initramfs grants are
   borrowed, and freeing those would hand the boot initrd's own frames to the allocator. That is a
   backing-ownership repair of its own, and it is the natural successor to U9-MO2.

Two success-path facts were found and deliberately left alone, because changing either would alter
capability numbering that userspace depends on: the reply endpoint's send capability is minted and
discarded on every successful spawn, and cspaces never shrink.

Eleven hosted proofs, none of them using a debug hook — each phase is failed by arranging the
condition that actually makes it fail (an exhausted ASID pool, a malformed image, an entry point of
zero), so what is proved is the production owner and not a test-only branch through it.

### SP-4 — NR 23 is NOT routed. Hard stop, and the exact boundary

The first blocker is precise: **a process spawn creates a NEW process CNode, and no rank-4 owner
can do that off the broad lock.** `ensure_cnode_space_with_slots` and `set_process_cnode_for_pid`
have no split variant and no presence in `src/runtime.rs` at all.

This is the same boundary SP-2 stopped at deliberately, approached from the other side. The NR 11
route is admissible *because* a thread joins its parent's existing process CNode — its pre-mutation
gate reads `task_cnode_split(parent_tid)` and declines outright if the CNode is absent, precisely
so it never has to create one. NR 23 always creates one.

Six of NR 23's seven steps have no rank-local owner today:

| phase | ranks | split owner |
|---|---|---|
| reservation | 2 task + 4 capability | none |
| address space | 5 VM + 4 capability | none |
| image load | 5 VM + 6 memory | none |
| endpoints | 3 IPC + 4 capability | none |
| parent delegation | 4 capability | none |
| commit | 4 → 2 → 5 → 2 → 1 | only the rank-1 enqueue (SP-1) and `copy_to_user` |

Building the remainder is a subsystem, not a slice, so no NR 23 route was written: nothing was left
half-built, and no broad fallback after a reservation was introduced. NR 16, NR 23, NR 26, NR 29,
Fork and ExitCurrentTask all remain broad.

## U9-ASPACE1 — the teardown frame leak, and a dead syscall number

Base `origin/main = 8b4e1b2`. Census `2 / 0 / 2` before and after. U9 remains OPEN.

### §1 — the exact leak, and its owning inverse

SP-3's failure injection recorded a frame that never came back and characterised it as "the
loader's, not the ledger's". This is that repair, and the diagnosis was done in frame IDENTITIES
rather than free counts — a count says a frame went missing, an identity says which one and what
it was for.

**The leak.** `destroy_user_address_space_by_asid` reclaimed each drained page through
`note_mapping_removed` and `reclaim_memory_object_for_phys`. Both are MemoryObject-scoped: they
find the object whose `phys` matches and act on its refcount. A page no MemoryObject described was
reclaimed by nothing. That is the ordinary case: `alloc_user_data_frame` takes a bare frame from
the allocator and registers no object, so every ELF `PT_LOAD` page has this shape. One frame lost
per such page, per address-space teardown, for the life of the boot.

**Classified.** Mapped ELF/user backing. Not page-table backing — the PT pool is a separate
allocator seeded from a disjoint slice, and `alloc_user_data_frame` panics if the main allocator
ever returns a PT-pool page. Not address-space metadata — the ASID slot was already freed
correctly. Not capability/refcount state — SP-3 gave the address-space capability an owner.

**The inverse.** `release_unreferenced_user_frame`, called once per drained page from inside the
teardown owner, after the MemoryObject reclaim has had its say. Three conditions, each asked of an
authority that already existed:

| condition | authority | why |
|---|---|---|
| no MemoryObject describes the frame | `memory_objects` | otherwise the frame is the MemoryObject lifecycle's to release, and a still-referenced object keeps its page |
| no live address space still maps it | `AddressSpaceManager::any_mapping_for_phys` | COW children, shared regions and aliased grants map one frame from several spaces; the dying space is already out of the registry, so this answers about everyone else, and the last to drop it frees it |
| the allocator issued it | `PhysicalFrameAllocator::free_frame` | it refuses any frame it has no tracking slot for, and `AlreadyFree` means "not mine" |

`any_mapping_for_phys` had zero callers before this — written for exactly this question and never
asked, the same pattern as `cancel_spawn_reservation` and `retain_frame`.

**Why the third condition is exact.** `Bootstrap::init_state_into` sanitizes every reserved range
out of the boot regions BEFORE seeding the allocator, and seeds the page-table pool from a strictly
disjoint slice. `reserve_frame` — the one way to track a frame the allocator did not issue — has no
production caller. So the main allocator's inventory is by construction nothing but user-data
frames it handed out, and a borrowed initramfs page is not in it and never was.

**What was tried and rejected.** `is_pa_reserved` / `is_pa_in_pt_pool` look like the obvious guard.
They read process-global registries that are never reset, so in a test binary that builds many
kernels one kernel's ranges answer another kernel's question — the first draft passed alone and
failed in the full suite for exactly that reason. In production they add nothing over the third
condition. A guard now pins both halves: the release must not consult them, and the
sanitize-before-seed invariant that makes the allocator sufficient must hold.

**Proofs.** One cycle returns every frame it took, by identity. Eight repeated cycles stay at the
baseline. A partial load restores it. A live address space keeps every frame it owns while a
neighbour is destroyed, and the two hold provably disjoint frames. An aliased frame is released by
the SECOND space to drop it, not the first. Repeated teardown is refused and moves nothing.

**SP-3 requalified.** Its baseline gained a MemoryObject column, so all six provisional-resource
classes are compared: reservation and task/process records, ASID, ELF mappings and backing,
MemoryObject/refcount state, endpoints, and installed/delegated capabilities. The frame carve-out
is gone and the failed-commit arm asserts full baseline equality, three attempts running.

### §2 — NR 24 retained, NR 26 retired

| | production caller | live dispatches | verdict |
|---|---|---|---|
| NR 24 `SpawnProcessFromUserBuf` | `pm_vfs_spawn_inline`, as the fallback when the NR 29 grant path returns `Unsupported` | 0 in the default boot (the grant path succeeds) | **RETAINED** — a live error-recovery path is a dependency whether or not the happy path exercises it |
| NR 26 `SpawnFromInitramfsFile` | none; the wrapper `spawn_from_initramfs_file` was never called | 0 on every architecture | **REMOVED** |

The search covered kernel decode and dispatch, the userspace runtime wrapper, every production
caller, raw numeric `raw_syscall(26, ..)`, shipped userspace sources, scripts, tests, docs and the
ABI contract. Every binary in the initramfs is a cargo build product of this workspace — the
staging script copies compiler output and there are no prebuilt blobs — so the source search is
exhaustive, and the live boots confirm it: `KSPAWN_FROM_CPIO` is 0 everywhere.

**The one claimed dependency was false.** `doc/SYSCALL_ABI.md` and `doc/PROCESS_AND_SPAWN.md` both
said PM used NR 26 "for image IDs >= 4 through `pm_vfs_spawn_inline`". That function calls NR 24.
The docs described a design that had already moved, and both are corrected.

**The number stays reserved.** `RETIRED_SYSCALL_NUMBERS` lists 26 and 27, which corrects an earlier
note calling NR 27 "reusable by a future syscall". A numeric ABI cannot tell a caller that a number
changed meaning: anything still naming a retired number would silently receive a new and unrelated
operation instead of an error. One table entry against a wrong call that looks like a success.

**Refused before the broad dispatcher.** An undecodable number normally falls through to the
terminal broad acquisition, which decodes it again under the whole kernel to produce the same
error. For a retired number that is worse than pointless — the retirement would ADD terminal broad
work for every caller still naming it. The answer is a fixed-table lookup needing no lock, so the
split dispatcher gives it: `SYSCALL_RETIRED_REFUSED`, then `InvalidNumber`, terminally, pre-lock.
This fixes NR 27's behaviour too. Census is unchanged — this removes broad work, it does not add a
route.

**What moved rather than died.** NR 26's handler carried the Stage 175 `SPAWN_LIFECYCLE_*`
request-side markers, and NR 26 was the only caller that set the transaction's `lifecycle_markers`
flag, so retiring it would have made the whole default-off diagnostic dead code. It instruments a
SPAWN, not a syscall number, and NR 23 performs the same four steps, so the markers moved there.

### §3 — the AArch64 depth question, closed

| | NR 23 | NR 29 enter / ok | `PM_ELF_ZC_DONE` | ramfs | ext4 | panics |
|---|---|---|---|---|---|---|
| x86_64  | 3 | 5 / 5 | 5 | 1 | 2 | 0 |
| AArch64 | 3 | 5 / 5 | 5 | 1 | 2 | 0 |
| RISC-V  | 3 | 5 / 5 | 5 | 1 | 2 | 0 |

Three fresh runs each, identical every time. **AArch64 witnesses NR 29 and is no longer shallower**;
there is no remaining missing service transition to name. The shallowness was the NR 28 writeback
defect, and repairing it restored the whole chain — no workload was manufactured and nothing was
routed to obtain this.

The artifact integrity gate earned its keep here. The first build after §2 failed on all three
architectures because `RETIRED_SYSCALL_NUMBERS` embedded the removed class names as runtime
strings, and the gate greps a fresh kernel for exactly those names as staleness evidence.
Weakening it would have disabled it permanently for the classes it exists to catch, so the strings
moved into comments and the gate learned the newly retired name instead.

### The next missing owner for a live process-spawn route

Unchanged by this work, and still the blocker SP-4 stopped at: **a process spawn creates a NEW
process CNode, and no rank-4 owner can do that off the broad lock.**
`ensure_cnode_space_with_slots` and `set_process_cnode_for_pid` have no split variant and no
presence in `src/runtime.rs`. NR 11 is routed precisely because a thread joins its parent's
EXISTING CNode and declines before mutating when it is absent; NR 23 always creates one.

## U9-SPAWN-IC1 — rank-local endpoint and capability provisioning

Base `origin/main = a9e7c58`. Census `2 / 0 / 2` before and after. U9 remains OPEN.

### §1 — the identity ledger

Traced from the shared NR 23 / NR 29 transaction's endpoint and capability phases (a 105-method
transitive closure). Every resource the transaction creates or delegates, by exact identity:

| resource | identity | owner rank | externally visible when |
|---|---|---|---|
| endpoint incarnation | `(index, generation)` in `endpoints[index]` / `endpoint_generations[index]`, mode `Buffered`, depth 8 | IPC 3 | a capability naming that incarnation reaches an invokable cspace |
| send capability | `CapId` in the SPAWNER's CNode, object `Endpoint{index, generation}`, rights `SEND` | capability 4 | the mint |
| receive capability | same CNode and object, rights `RECEIVE` | capability 4 | the mint |
| parent delegation | `SEND` capability in the PARENT's CNode + a `DelegatedCapabilityLink` | capability 4 | the mint into the parent's cspace |
| child delegations | `RECEIVE` caps into the CHILD's CNode | capability 4 | after the commit — not this pass's |

Exact inverse of each: revoke the capability through the capability owner (which cascades to
delegated descendants), then remove the endpoint incarnation — only if it is still that incarnation
and still unpublished.

The identities the transaction needs from task rank 2 — the spawner's CNode, and both cnodes in a
delegation — are snapshotted before any rank-3 or rank-4 owner is acquired. The old code reached
the spawner's CNode through `current_task_cnode()` from *inside* the mint: an ambient task-rank read
taken while deciding a capability-rank action.

### §2 — one endpoint+capability transaction

`create_endpoint_with_mode` installed the endpoint under rank 3, released rank 3, then minted under
rank 4. Its own comment stated the reason:

> Capability minting happens outside the lock (capability rank 4 > ipc rank 3).

That reasoning is correct about ORDER and was resolved by giving up ATOMICITY. A `CapabilityFull`
on either mint returned an error with the endpoint already installed — named by nothing, removed by
nobody — and the spawn ledger could not compensate, because it only learns the endpoint index on
success.

Rank 3 then rank 4 is not an inversion; it is the legal order.
[`KernelState::with_ipc_then_capability_mut`] takes them that way, and
`provision_service_endpoint_locked` performs all four steps inside:

1. validate the exact target CNode identity and capacity (reached by the first mint through
   `ensure_cnode_space_locked`, so a CNode that cannot be created or grown fails before any
   capability exists);
2. allocate the endpoint incarnation — free slot, generation bump, object install;
3. mint `SEND` then `RECEIVE`, both naming `(index, generation)`;
4. return the identity-bearing token.

Any failure restores state before the owners are released, in reverse: minted capabilities removed,
endpoint slot cleared, **and the generation put back to its entry value**. That last part is the
one easy to get wrong — leaving it bumped would be "safe" but would consume an incarnation on every
failure, drifting the very census this transaction is measured against.

**Identities, not indices.** The ledger's `Endpoint(usize)` was not an identity. Endpoint slots are
recycled, so a stale unwind naming a reused index would have destroyed a REPLACEMENT endpoint
belonging to someone else. It now carries the whole grant, and
`remove_unpublished_endpoint_locked` checks four things before clearing a slot: the incarnation
still matches, no receiver waits on it, no sender is parked on it, and no IRQ routes to it. A
provisional endpoint from a failed spawn satisfies all four by construction. If any fails it
returns `Stale` or `Published` without mutating — both correct, inert answers.

Destroying a LIVE endpoint is deliberately NOT rank-local and cannot be: `destroy_endpoint` wakes a
stranded receiver (scheduler 1 + task 2) and settles orphaned senders' transfer envelopes (memory
6). That work is real, stays where it is, and is owed only by a published endpoint.

### §3 — the capability-only delegation owner

`grant_capability_task_to_task_with_rights` is now three pieces in rank order:

* **rank 2** — both tasks' cnodes, snapshotted;
* **rank 3** — the object-liveness check it always performed through `capability_object_live`
  (which reads endpoint/notification/reply generations), kept AHEAD of rank 4 so the order is
  2 → 3 → 4 and never 4 → 3;
* **rank 4** — `delegate_capability_locked`, which re-validates both cspaces and the source OBJECT
  under the lock (refusing a slot recycled between snapshot and lock), derives through
  `Capability::derive` so the minted rights are exactly the intersection and never more, mints, and
  records the delegation link — rolling the mint back if the link table is full.

The MemoryObject capability refcount that `mint_capability_in_cnode` applied inline is memory rank
6, so the rank-4 body does not touch it: the token records whether it is owed and the broad wrapper
applies it once rank 4 releases. `release_delegation_grant_locked` is its exact inverse and refuses
unless the destination slot still holds the object the token recorded — which is what stops a stale
rollback from revoking an unrelated recycled capability.

### §4 — the provisional-ASID correction

`ProvisionalSpawnResource::AddressSpace` names an address space that was never published to a TCB.
The variant is constructed at exactly one site, right after `provision_spawn_image`, and that
remains true at every point the ledger can unwind — including after a FAILED commit, because
`spawn_user_task_from_image` restores the same incarnation through `restore_after_failed_spawn`,
whose `SpawnBaseline` captures and replays `tcb.asid`.

The release does not take that on trust. It re-checks the TCB table and only then uses
`destroy_unresident_address_space_locked`; a carrier found there is a contract violation, and the
release emits `SPAWN_LEDGER_ASID_STILL_BOUND` and falls back to the live teardown rather than
skipping a shootdown that might be owed. A guard asserts the two cases use different owners, that
the decision is made from live state, and that the loud fallback exists — so they cannot be
conflated.

Consequence: a failure sweep past `MAX_ADDRESS_SPACES` consumes zero retired-ASID slots, which the
hosted proof exercises for 3 × `MAX_ADDRESS_SPACES` cycles.

### §5 — production integration, injection, and the oracle correction

The broad transaction's phase 4 uses `provision_service_endpoint` and records the grant; phase 5
uses `delegate_capability` and records ITS grant too, rather than relying on the send capability's
revoke cascade to remove the parent copy as a side effect. `MAX_PROVISIONAL_SPAWN_RESOURCES` drops
9 → 6: each endpoint's three entries become one grant, and the delegation gains one.

Fourteen proofs. Seven structural, seven by injection across eleven columns compared by identity —
task table, live endpoint set, the full generation vector, waiter count, the caller's cnode
occupancy, total cnode occupancy, delegation links, MemoryObject count and total cap refcount,
address spaces, free frames:

* a mint failure leaves NO stranded endpoint, and consumes NO generation — the exact defect;
* the SECOND mint failing takes the first capability back with it;
* a completed grant and its release return every resource column, while the incarnation counter
  correctly advances (a real create and a real destroy must advance it, or a stale capability could
  resolve against the next occupant);
* **a stale grant does not destroy the replacement in its recycled slot** — the proof an index-only
  entry could not express;
* a PUBLISHED endpoint is refused by the unpublished removal;
* a delegation's release is exact, inert on repeat, and refuses a slot re-minted to a different
  object;
* the whole ledger, every class at once, released in reverse order.

Live, three fresh runs per architecture on freshly built artifacts:

| | x86_64 | AArch64 | RISC-V |
|---|---|---|---|
| oracle | 49 ok / 0 fail ×3 | 20 ok / 0 fail ×3 | **passes** ×3 |
| NR 23 / NR 29 provisionings | 3 / 5 | 3 / 5 | 3 / 5 |
| `SPAWN_IMAGE_PROVISIONED` / `PM_ELF_ZC_DONE` | 8 / 5 | 8 / 5 | 8 / 5 |
| `SPAWN_EP_TXN_OK` / `_FAIL` | 22 / 0 | 22 / 0 | 22 / 0 |
| ledger unwinds, delegation releases, stale sources | 0 / 0 / 0 | 0 | 0 |
| panics, faults | 0 | 0 | 0 |

**The RISC-V oracle correction.** U9-SPAWN-VM2 identified the smoke's unaccounted split-dispatch
syscall as NR 1 (`IpcSend`) taking the `PostWorkCommitted` disposition — the U6 blocking-send
lifecycle doing exactly what Stage 199G-C4 §2 built it to do, on an allow-list that was never
widened when that class landed. This pass changes the EXPECTATION only: NR 1 joins the list, and a
companion check pins every NR 1 line to `result=post_work_committed`, so admitting the class did not
admit an early-returning send. No kernel source was touched for it, and the hosted mirror of the
guard additionally asserts that the RISC-V wrapper really owns that disposition — so the widened
expectation describes existing behavior rather than licensing new behavior. The RISC-V core smoke
passes for the first time since that class landed.

### What is rank-local now, and what is next

All seven of U9-SPAWN2 §3's phases now have rank-local bodies:

| phase | body | ranks |
|---|---|---|
| `create_user_address_space` | `create_address_space_locked` | VM 5 |
| `load_elf_pt_load_segments` | `load_elf_pt_load_segments_locked` | VM 5 + memory 6 |
| `load_elf_with_mo_zero_copy` | `load_elf_with_mo_zero_copy_locked` | VM 5 + memory 6 |
| `allocate_user_stack_in_asid` | `allocate_user_stack_locked` | VM 5 + memory 6 |
| `create_endpoint` | `provision_service_endpoint_locked` | IPC 3 + capability 4 |
| `grant_capability_task_to_task_with_rights` | `delegate_capability_locked` | capability 4 |
| `provision_default_kernel_context` | — | task 2 |

**The next missing owner is the last one: `provision_default_kernel_context`, at task rank 2** — the
kernel stack and context a reserved incarnation gets. It is reached from
`reserve_task_for_spawn_with_class`, which U9-SPAWN2 §2 already gave a rank-4 CNode transaction; what
remains is a rank-2 body taking `&mut [Option<ThreadControlBlock>]` and the class table, over which
the reservation becomes an acquisition wrapper.

Note that having rank-local bodies for all seven phases is NOT the same as being able to route
NR 23 or NR 29 off the broad lock. The phases span ranks 2, 3, 4, 5 and 6, and a spawn must hold
them in a single consistent order across the whole transaction — the reservation before the address
space, the address space before the endpoints, the endpoints before the commit — while today each
phase acquires and releases its own owners. Composing them is the next design question, and this
pass deliberately routed neither syscall.

## U9-SPAWN-VM2 — the rank-local VM/image body

Base `origin/main = c091878`. Census `2 / 0 / 2` before and after. U9 remains OPEN.

### §1 — the audit, and the two boundaries it found

U9-SPAWN-VM1 made image provisioning one owner with one rollback, but that owner took
`&mut KernelState`. "Which ranks does it touch" was therefore a question answered by tracing
callees, and the answer could change without anyone noticing.

The transitive callee closure of the whole image path is 42 `KernelState` methods. Mechanically
scanning it for domain accessors below VM rank 5 returns exactly two:

| reach | from | rank |
|---|---|---|
| `mint_capability_for_current_context` → `current_task_cnode`, `mint_capability_in_cnode` | `create_user_address_space` | task 2 + capability 4 |
| `online_cpu_bitmap`, `wake_only_cpu_bitmap`, `submit_cross_cpu_work` | `destroy_user_address_space_by_asid` | scheduler 1 + SMP mailbox |

Everything else — `alloc_user_data_frame`, `release_unreferenced_user_frame`,
`map_user_page_in_asid_raw`, both ELF loaders, `copy_to_user` and its
`validate_user_access_for_asid` / `write_user_byte` halves, `allocate_user_stack_in_asid`, the COW
page set, the MemoryObject map and pin refcounts — was already VM(5) + memory(6) only. The arch
page-table backend reached from these takes the page-table frame pool's own leaf lock, which sits
outside the rank ladder and is already taken from rank-5 paths today.

So the refactor is expressible, and `src/kernel/boot/vm_image_locked.rs` expresses it. Thirteen
bodies, each taking `&mut AddressSpaceManager` and/or `&mut MemorySubsystem` and nothing else:

| body | was |
|---|---|
| `create_address_space_locked` | the VM half of `create_user_address_space` |
| `drain_address_space_locked` / `reclaim_drained_mappings_locked` | the two halves of the teardown |
| `destroy_unresident_address_space_locked` | new: the never-resident inverse |
| `alloc_user_data_frame_locked` | `alloc_user_data_frame` |
| `release_unreferenced_user_frame_locked` | `release_unreferenced_user_frame` (U9-ASPACE1's four conditions, verbatim) |
| `map_user_page_in_asid_raw_locked` | `map_user_page_in_asid_raw` |
| `validate_user_access_for_asid_locked`, `write_user_byte_locked`, `copy_to_user_locked` | `copy_to_user` and its halves, both cfg variants |
| `allocate_user_stack_locked` | `allocate_user_stack_in_asid` |
| `load_elf_pt_load_segments_locked`, `load_elf_with_mo_zero_copy_locked` | in `exec_state.rs`, beside the private ELF readers they use |

Every broad `KernelState` method that held one of these is now a one-line delegation. That
direction is the point: the broad path executes the same instructions, so there is no second copy
to drift. `KernelState::with_vm_then_memory_mut` is the composition seam and fixes the order at
VM(5) → memory(6) in exactly one place; a guard asserts no other file in the kernel takes both
domain locks itself.

Two broad methods became dead and were removed rather than banked:
`KernelState::release_unreferenced_user_frame` and `clear_cow_pages_for_asid`.

**No `SharedKernel` split wrapper was added.** §1 permits one only if a real pre-lock production
caller uses it in this pass; there is none, so there is none — `runtime.rs` is untouched.

### §2 — the capability leaves the critical section

`provision_image_locked` returns a `ProvisionToken` carrying the ASID, entry, stack top, page
counts and the initrd window — and no capability, which is what makes "no rank-4 operation while
rank 5/6 is held" structural rather than a convention.

The broad wrapper then:

1. provisions under VM+memory;
2. releases both (the closure returns);
3. mints the address-space capability through the capability owner, with nothing held;
4. on a mint failure, reacquires VM+memory and rolls the exact token back;
5. returns the existing `ImageProvision`.

Step 4 propagates the MINT's own error, unchanged. That matters for the syscall result: the caller
sees the capability error it would have seen anyway, not a VM error invented by the rollback.

`create_user_address_space` keeps its combined contract for its other callers, and gained the same
discipline — on a mint failure it destroys the address space it just created instead of leaking it.

### §3 — the invariants, proved structurally

Seven guards (`u9spawnvm2_rank_local_body`). Structural because the claim is "this code CANNOT do
X", and a passing run only shows it did not do X that time:

* **No lower rank.** The layer acquires no lock and names no lower-rank accessor. The only
  `KernelState::` items it uses are `*_locked` bodies plus two associated functions the guard
  proves receiver-free — `pte_allows_user_access` (per-ISA page-table bit decode) and
  `phys_to_direct_map_ptr` (link-time constants). A new name appearing there fails the guard.
* **No `self` at all** in the provisioner body or either ELF loader.
* **No shootdown**, and none possible: the never-resident destroy passes an empty pending-CPU set,
  and `vm.rs` really does return before the retired-ASID insert on an empty set — asserted against
  `vm.rs`, not assumed. The LIVE teardown keeps its shootdown, because its ASID can be resident.
* **VM before memory**, in one seam, and nowhere else in the kernel.
* **No capability operation inside any `with_vm_then_memory_mut` closure**, matched kernel-wide by
  brace depth rather than a guessed window; plus the token is capability-free.
* **The ASID is never exposed.** The layer never writes `tcb.asid`, never enqueues, and every
  fallible phase after the address space exists routes to the one rollback.
* **Borrowed backing is never freed.** The release goes through the general allocator only, which
  declines frames it never issued — which is what covers initramfs pages.

The first draft of these guards tripped on three of its own doc comments; they now read
comment-stripped source.

Rollback order is unchanged and is what draining an address space naturally produces: stack and
guard page, initrd window and ELF segments unmapped together (releasing the arch page-table pages
behind them) → the frames and MemoryObject references those mappings held → the address-space
registry entry → the ASID. Capability cleanup is separate, in the broad wrapper, where the
capability lives.

### §4 — failure injection at every boundary

Five proofs (`u9spawnvm2_provision_failure_injection`), each checking nine columns by identity
rather than as a total, because a total can be restored by two errors cancelling: task table, VM
registry size AND the exact live-ASID set, installed mappings, general allocator, page-table frame
pool, MemoryObject count AND total map refcount, and the caller's CNode.

* **Frame exhaustion at every allocation position, on ONE kernel.** VM1's sweep needed a fresh
  kernel per position because its rollback went through the LIVE teardown and consumed a
  retired-ASID slot each time. The never-resident destroy takes none, so every iteration now starts
  from the baseline the previous rollback restored and drift accumulates instead of being reset
  away.
* **The capability mint** — the boundary VM1 could not have, because it minted before the image
  existed. The caller's CNode is exhausted through the production owner; the whole provisioned
  image comes back and the mint's own typed error propagates. Repeated three more times.
* **A refused image moves no column at all** — stronger than restoration, and the reason the pure
  plan runs first.
* **Stale rollback is refused, not repeated**, and 3 × `MAX_ADDRESS_SPACES` provision/rollback
  cycles run without exhausting anything.
* **The page-table pool is consumed and returned exactly.** This column turned out to have reach
  even under `hosted-dev` — the shadow page tables still allocate hierarchy pages from the pool —
  which was worth measuring rather than assuming.

Live, three fresh runs per architecture on freshly built artifacts:

| | x86_64 | AArch64 | RISC-V |
|---|---|---|---|
| runs | 3 | 3 | 3 |
| NR 23 provisionings | 3 | 3 | 3 |
| NR 29 provisionings / `PM_ELF_ZC_DONE` | 5 / 5 | 5 / 5 | 5 / 5 |
| `SPAWN_IMAGE_PROVISIONED` | 8 | 8 | 8 |
| service chain | complete, once each | complete | complete |
| `SPAWN_IMAGE_UNWOUND` / `ASPACE_CREATE_CAP_MINT_FAIL` | 0 / 0 | 0 / 0 | 0 / 0 |
| panics, faults | 0 | 0 | 0 |
| oracle result | 49 ok / 0 fail ×3 | 20 ok / 0 fail ×3 | the pre-existing `[fail]` only |

x86_64's marker NAME SET is identical to `c091878`. The histogram differs only in idle-loop
counters (`D6_LOCAL_DISPATCH_SEAM_*`, `SCHED_ENTER_IDLE_HLT`, `TIMER_SPLIT_TICK_OK`,
`YARM_LOCK_SPLIT_STAGE2B`) — and two runs of the SAME head binary differ by the same magnitude in
exactly those counters, so it is how many idle iterations fit before the QEMU timeout, not an
effect of the change. Clippy's diagnostic histogram is byte-identical to the base.

### The pre-existing RISC-V split-dispatch finding

Investigated, identified, and deliberately not fixed. The RISC-V core smoke asserts that its split
dispatcher services only NR 15, 10, 9 and 5, and the totals have been one over the sum of those
four for some time. The unaccounted line is the same on every run:

```
YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=1 cpu=0 result=post_work_committed finalized=1
```

**NR 1 is `IpcSend`**, exactly once per boot, taking the `PostWorkCommitted` disposition — the U6
blocking-send lifecycle (Stage 199G-C4 §2, `src/arch/riscv64/trap.rs`) doing precisely what it was
built to do. The smoke's allow-list predates that class landing on RISC-V and was never widened.
The oracle is stale, not the kernel. Widening an oracle is a deliberate act with its own
justification and evidence, and it is not this pass's scope.

### What is rank-local now, and what is next

Of U9-SPAWN2 §3's seven phases, four now have rank-local bodies taking their subsystems
explicitly: `create_user_address_space` (as `create_address_space_locked`),
`load_elf_pt_load_segments`, `load_elf_with_mo_zero_copy` and `allocate_user_stack_in_asid` — plus
the teardown that inverts them. Three remain broad-only: `create_endpoint` (IPC 3 + capability 4),
`grant_capability_task_to_task_with_rights` (capability 4) and `provision_default_kernel_context`
(task 2).

**The next missing spawn subsystem** is therefore the endpoint/capability half: a rank-local
endpoint creator taking `&mut IpcSubsystem` and `&mut CapabilitySubsystem` in rank order (3 then
4), over which the transaction's phase 4 becomes an acquisition wrapper the same way phase 2/3 did
here. `grant_capability_task_to_task_with_rights` is capability-only and looks like the smaller
sibling of the same extraction; `provision_default_kernel_context` is task-rank and independent.

A separate finding, recorded rather than acted on: the spawn ledger's
`ProvisionalSpawnResource::AddressSpace` release still goes through the LIVE teardown, so a spawn
that fails AFTER provisioning (an endpoint or commit failure) still consumes a retired-ASID slot
even though its ASID is equally never-resident. That is pre-existing and bounded in practice — a
failed spawn is already boot-fatal — but it is the same defect class this pass removed from the
provisioner's own rollback, and it is the natural first thing to fix when that ledger is next
touched.

## U9-SPAWN-VM1 — the off-lock process image provisioner

Base `origin/main = f40ec35`. Census `2 / 0 / 2` before and after. U9 remains OPEN.

### §1 — the provision ledger, and the non-residency proof

Provisioning a process image was four separately-failing steps spread over two files:

| step | owner before | failure arm before |
|---|---|---|
| create the address space, mint its capability | `create_user_address_space` | ledger unwind (SP-3) |
| load the ELF | `load_elf_pt_load_segments` / `load_elf_with_mo_zero_copy` | ledger unwind (SP-3) |
| map NR 23's initrd window | `map_boot_initrd_window` in the transaction | tolerated, by policy |
| allocate the user stack | `allocate_user_stack_with_guard`, INSIDE `spawn_image_after_claim` | **none** |

The last row is the defect. The stack was allocated past the reservation claim, inside the commit,
so a stack-allocation failure could not be rolled back — it returned an error from a step the
ledger no longer covered.

Everything a provisioning owns, by exact identity: the ASID and its `AddressSpace` registry slot;
the MAP/READ/WRITE capability naming it, minted into the CALLER's cspace; every PT_LOAD page and
its backing frame; every zero-copy initramfs grant and its `MemoryObject`; the page-table pages
installed for them; the read-only initrd window's pages; the stack's pages and its guard page. The
result facts are the entry, the stack top, and the zero-copy/copied page counts. TLS is not a
provisioning fact — `set_thread_tls_base` is a separate NR 11 concern and no image spawn sets one.

**The hard-stop condition is CLEARED.** Rollback owes no TLB shootdown, and this is established
from source:

1. `live_cpu_bitmap_for_asid` defines residency as
   `current_tid_on_cpu(cpu).and_then(task_asid) == Some(asid)` for some online, non-wake-only CPU.
2. A task carries an ASID only through `tcb.asid = Some(..)`. Every site: two inside
   `spawn_image_after_claim` (the COMMIT, after the provisioner has returned), one AP bring-up, one
   shared-region client ASID, one fork COW child, and `bind_task_asid` whose only callers are tests.
3. `AddressSpaceManager::allocate_asid` returns a candidate only when `!asid_in_use(candidate)`,
   which excludes live AND retired-but-unacknowledged ASIDs.

So between `create_user_address_space` and the commit no TCB carries this ASID, therefore no CPU is
running with it, therefore the shootdown target set is empty. The child is `ReservedUnstarted`
throughout — it cannot be dispatched, so it cannot make its own ASID resident either.

### §2 — one transaction, one rollback

`src/kernel/boot/spawn_image_provision.rs`. Phases in order: **plan** (pure — validate the ELF and
compute its extents while nothing is owned) → **address space** → **load**, through the image-source
adapter → **initrd window** (NR 23 only, tolerated) → **stack** → **token**.

`ImageSource` is the only axis NR 23 and NR 29 differ on: where immutable image bytes come from and
which loader reads them. Everything after that is shared and stated once.

The plan's admission is deliberately IDENTICAL to `load_elf_pt_load_segments`' own gate — ELF64
magic and class, a non-empty program-header table of legal entry size lying inside the image, and
per-PT_LOAD `p_filesz <= p_memsz` with a file range inside the image and no overflowing address
arithmetic. A second EVALUATION of the same rules, not a second policy: an image the plan refuses is
one the loader would have refused a few hundred instructions later, holding an address space. The
one check only the plan can make is the extent bound, because the loader discovers extents as it
maps them — a PT_LOAD span reaching into kernel space is refused before one page of it is installed.
`p_flags` stay the loader's to interpret and `e_entry` is recorded as a fact rather than judged.

Rollback order is the exact reverse of acquisition:

1. **the address-space capability**, through `revoke_capability_in_cnode`. It lives in the CALLER's
   cspace, so `destroy_user_address_space_by_asid` does not and cannot reach it — the leak SP-3
   found on every arm.
2. **the address space**, through the repaired U9-ASPACE1 teardown owner. One call drains every
   mapping installed in the ASID, reclaims MemoryObject-backed frames through the U9-MO2
   backing-aware lifecycle, returns plain user backing to the allocator via
   `release_unreferenced_user_frame`, frees the page-table pages and retires the ASID.

No unmapping, frame-freeing or stack-layout policy is duplicated. Inertness is structural: a revoke
of an absent capability returns `InvalidCapability` and a destroy of an absent ASID returns an
error; both are logged and neither mutates.

`allocate_user_stack_with_guard(tid, pages)` became a thin lookup over
`allocate_user_stack_in_asid(asid, tid, pages)`, which carries the unchanged layout, guard page,
overlap refusal and resolve probe. The provisioner needs a stack in an address space no task carries
yet, and duplicating the layout to get one was not an option.

**Production delegation, not a banked helper.** `run_image_spawn_transaction` — the one transaction
both NR 23 and NR 29 already route through — replaces its address-space and load phases with a
single `provision_spawn_image` call, and `spawn_image_after_claim` consumes
`UserImageSpec::provisioned_stack_top` instead of allocating its own. The nine architecture
bring-up sites take the `None` default and allocate exactly as before.

### §3 — failure injection and the marker comparison

`u9spawnvm1_provision_rollback`, 5 proofs. Every column is checked by identity, not as a total:
tasks, address spaces, free frames, MemoryObjects, endpoints, spawner cspace slots, installed
mappings.

* **Malformed images** — truncated, bad magic, ELFCLASS32, no program headers, out-of-bounds and
  undersized header table, `p_filesz > p_memsz`, extent overflow, and a segment reaching into kernel
  space. Each is refused with kernel state **never moved**, not merely restored, because the plan is
  pure. That is a stronger statement than a rollback, and it is why the plan runs first.
* **Frame exhaustion at every allocation position** — the allocator is held down to exactly `n`
  allocatable frames for every `n` from zero up to one short of a successful spawn, so the
  exhaustion lands on a different allocation each time (an ELF page, a page-table page, a stack
  page, the guard page). Each restores the baseline exactly, and each is repeated twice more to
  prove the rollback is repeatable and a stale one inert.
* **Publication failure** — the commit refuses, and the ledger gives back the image AND the stack.
* **Stack consumption** — the commit consumes the provisioned stack; re-running the TID-keyed
  allocator over the same slot is refused, which is exactly why it must not allocate again.
* **ASID non-residency** — no task carries the child's ASID across a rolled-back spawn, and the
  provisioner's code contains no `tcb.asid` binding.

Each sweep position gets a fresh kernel on purpose: the retired-ASID array is `MAX_ADDRESS_SPACES`
deep and drains only on CPU acknowledgement, which nothing in a hosted fixture does, so past that
many teardowns `destroy_and_collect_mappings` correctly refuses with `VmError::Full`. That is a
documented limit of the deferred shootdown-ACK mechanism, not a leak — and a shared kernel would
have measured it instead of the rollback.

Live, all three architectures, freshly built artifacts:

| | x86_64 | AArch64 | RISC-V |
|---|---|---|---|
| `SPAWN_IMAGE_PROVISIONED` (3 NR 23 + 5 NR 29) | 8 | 8 | 8 |
| `PM_ELF_ZC_DONE` | 5 | 5 | 5 |
| service entries | all present, once each | all present, once each | all present, once each |
| panics | 0 | 0 | 0 |
| result stream vs `f40ec35` | identical (49 ok, 0 fail) | identical (20 ok, 0 fail) | identical, incl. the same pre-existing `[fail]` |
| marker NAME SET vs `f40ec35` | +`SPAWN_IMAGE_PROVISIONED` only | +`SPAWN_IMAGE_PROVISIONED` only | +`SPAWN_IMAGE_PROVISIONED` only |

Three deliberate differences, and nothing else:

1. **`SPAWN_IMAGE_PROVISIONED`** is new — one line per provisioning, naming the ASID, entry, stack
   top, extents and zero-copy counts.
2. **The spawn block moved as a unit.** `KSPAWN_ASID_OK` / `KSPAWN_LOAD_OK` now follow the stack
   markers instead of straddling them, because the stack is allocated before the provisioner
   returns. The multiset of marker names is unchanged; only their order is.
3. **The default-off Stage 175 `SPAWN_LIFECYCLE_*` markers** are all emitted after the provisioning
   rather than bracketing its steps, keeping their exact spellings and relative order, since the
   phases they name now happen inside one call.

Two apparent differences that are NOT attributable, and were checked rather than assumed: the
`*_FUTEX_WAIT_DISPATCH_*` vs `*_FUTEX_WAIT_POST_LOCK_IDLE_*` marker set on AArch64 and RISC-V is
run-to-run nondeterminism on whether a replacement task is runnable at the moment of the single
`FutexWait` — three RISC-V runs of the SAME head binary produced the dispatch path twice and the
idle path once, and the baseline produced both across its runs. And a truncated `RISCV_T` token is
the log line QEMU was killed mid-write on at the timeout.

### What this retires, and what it does not

Of U9-SPAWN2 §3's seven phases, three — `create_user_address_space`, `load_elf_*` and
`allocate_user_stack_*` — now have **one owner with one rollback** instead of three independent
ones. That is the consolidation half of the "off-lock VM address-space provisioner" that §3 named
as the next exact residual owner.

It is **not** the rank-local half. `provision_spawn_image` takes `&mut KernelState`, not `&mut`
its subsystem, because the owners it consolidates have no rank-local form — and a seam built over
the broad state would be dormant API with no caller, which the directive forbids and which
U9-SPAWN2 §3 already refused once. So the phase table's verdict stands: none of the seven has a
rank-local owner, and its guard still asserts so.

**The next missing spawn subsystem** is therefore the same one, narrowed: a rank-local VM
address-space/ELF-load/user-stack owner taking `&mut VmSubsystem` and `&mut MemorySubsystem`
in that rank order, over which `provision_spawn_image` becomes an acquisition wrapper. Its shape is
now fully determined — the phases, their order, their rollback and their non-residency proof are all
settled and production-exercised; what remains is splitting `map_user_page_in_asid_raw`,
`alloc_user_data_frame` and the address-space create/destroy pair into rank-local bodies.

## U9-SPAWN2 — the byte-copy spawn fallback, the process-CNode transaction, and the NR 23 stop

Base `origin/main = 63b1706`. Census `2 / 0 / 2` before and after. U9 remains OPEN.

### §1 — the fallback, removed at its root

`pm_vfs_spawn_inline` carved image 13 out of the mandatory zero-copy grant path and read the whole
image through VFS into a user buffer for `SpawnProcessFromUserBuf` (NR 24). The carve-out's own
runtime diagnostic named the cause: the kernel's image path table had no entry for image 13, so
NR 29 could not spawn it. That is an omission, not a policy — so the repair is the table entry,
not a deleted branch.

| | before | after |
|---|---|---|
| `SUPERVISOR_CRASH_RESTART_BASELINE` | `result=ok` | `result=ok` |
| `PM_VFS_SPAWN_RESULT` (NR 24 calls) | 4 | **0** |
| `kernel-path-table-lacks-image13` | 4 | **0** |
| `SPAWN_FROM_MO_ENTER` / `_OK` | 5 / 5 | **9 / 9** |
| `PM_ELF_ZC_DONE` | 5 | **9** |
| panics | 0 | 0 |

The four byte-copy spawns became four grant spawns and the oracle's verdict is unchanged
(`fault_observed=1 supervisor_notified=1 restart_observed=1 stale_reply_objects=0`). Default core
smokes are untouched on all three architectures.

What replaces the fallback is one typed `ProcessManagerError::Unsupported` with the existing
`PM_ELF_ZC_REQUIRED_FAIL` / `BOOT_FATAL_ZC_ELF_LOAD_FAILED` diagnostics. No second syscall, no
retry, and nothing to unwind: the refusal sits before any resource is requested.

NR 24 then had zero production callers and was retired like 26 and 27 — number permanently
reserved, invocation refused pre-lock. Four things died with it: PM's `pm_read_all_via_vfs`, the
`kernel_spawn_policy_image_id_for_vfs_spawn` remap that existed only to give the byte-copy route a
kernel-recognised image id, its constant, and the kernel's 128 KB `VFS_ELF_STAGING` static buffer,
whose only two users were the two retired byte-copy syscalls.

The guard U9-ASPACE1 §2 left behind is what forced this to be an audit rather than an assumption:
it pinned PM as the caller retaining NR 24, so removing that caller broke the build and demanded a
re-audit instead of a quiet deletion.

### §2 — one process-CNode transaction

Two mutations that must both happen or neither — create the CNode space, associate it with the
owning PID — were two independent rank-4 entries. A `TaskTableFull` from the association left a
space provisioned for a process that did not exist, and nothing removed it.

They are now one rank-4 acquisition. That is the mechanism, and it is what makes the guarantees
real: no observer can see a space belonging to nobody or an association naming a space that was
never created, because the intermediate state has no observer rather than a brief one. The PID is
a field of the request, taken from the caller's spawn arguments — no ambient `current_tid()`
fallback, nothing fabricated.

`ProcessCNodeGrant` records what was created, because "undo this" is not "remove the CNode": a
thread joining its parent's process creates nothing, so its compensation removes nothing. A stale
grant naming a CNode that now belongs to another process is refused. Capabilities minted into the
space afterwards are deliberately not owned here — they belong to the spawn ledger's
`revoke_capability_in_cnode`.

The broad reservation delegates to it and compensates on every later failure, including the
kernel-context provisioning failure that previously left both the reservation slot and the CNode
behind.

**Correction to SP-4.** Its blocker note said `ensure_cnode_space_with_slots` and
`set_process_cnode_for_pid` "have no split variant and no presence in `runtime.rs`". The first
half was wrong: `ensure_cnode_space_locked` already existed as a rank-4-only owner with an
off-lock entry (`ensure_cnode_space_split`). The audit had grepped for the BROAD wrapper's name.
Only the PID association genuinely lacked a rank-local sibling, which is why §2 is a bounded
extraction rather than a subsystem.

### §3 — the live NR 23 / NR 29 route: HARD STOP

Recomputed after §2. Seven phases remain, and **none** has a rank-local owner — no `_locked`
sibling taking its subsystem, no split entry:

| phase | ranks | rank-local owner |
|---|---|---|
| `create_user_address_space` | VM 5 + capability 4 | none |
| `load_elf_pt_load_segments` | VM 5 + memory 6 | none |
| `load_elf_with_mo_zero_copy` | VM 5 + memory 6 | none |
| `allocate_user_stack_with_guard` | VM 5 | none |
| `create_endpoint` | IPC 3 + capability 4 | none |
| `grant_capability_task_to_task_with_rights` | capability 4 | none |
| `provision_default_kernel_context` | task 2 | none |

They group into **four** genuinely new subsystems: an off-lock VM address-space / ELF-load /
user-stack provisioner (with its frame allocation, page-table mutation and shootdown ordering),
off-lock endpoint creation, off-lock cross-cspace delegation, and off-lock task
reservation/commit. The stop condition was more than one.

So the route was not started, and nothing was banked for it: the §2 split wrappers written in
anticipation were removed rather than left as dormant API with no caller. A guard asserts they
stay absent, and another asserts each of the seven phases still lacks a rank-local owner — so when
one grows the shape §2's transaction has, the phase table gets recomputed instead of this note
going stale.

### The next exact residual owner

An **off-lock VM address-space provisioner**: one rank-local owner able to create an address
space, load an image into it and allocate its user stack, taking `&mut` its subsystem so an
acquisition wrapper can drive it from either side. It is the largest of the four and gates three
of the seven phases; the other three subsystems are smaller but none is a bounded extraction of
existing policy today.
