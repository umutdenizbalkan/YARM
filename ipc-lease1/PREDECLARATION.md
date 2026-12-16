# IPC-LEASE1 — Q2 predeclaration

Written and pushed before any qualifying run. Nothing here is changed after a result is known. A
failed run is recorded with its disposition. It is not replaced by a rerun.

## Refs

- Baseline: `3b26ef59` (remote `claude/yarm-kernel-unlock-u0-f2zh8p`).
- Work branch: `wip/ipc-lease1`.
  - C1 `3ec72987`: regression tests. They fail on the baseline: `baseline/H_full_on_3ec72987.log`.
  - C2 `82682ab9`: retire a consumed acknowledgement when its receive is removed.
  - C3 `83d679e2`: bind acknowledgements to the receive generation.
  - C4: live witness and its runner and grader. Its SHA is recorded in `CANDIDATE.txt` before Phase B starts.
  - C5: documentation (IPC contract, KERNEL_UNLOCKING record). Written after qualification. Docs only.
    Phase A guards are re-run on C5, and `git diff --stat C4 C5` must touch only `doc/`.
- **Candidate for qualification: C4 = `0e2bdbe7`.** Every live image is built fresh from a clean checkout of C4.

## Defect and repair

- **Defect (IPC-SF01).**
  1. A consumed acknowledgement could be restored after its receive was removed.
  2. A stale NR 6/NR 7 descriptor could then claim, or write into, a later receive by the same
     server.
- **C2.** Waiter removal moves a `Consumed` publication to the new terminal state `Retired`, and
  `restore` accepts only `Consumed`. Retirement is therefore permanent, in either race order.
- **C3.**
  - Every publication carries the receive generation it was published for.
  - Publication is verified against the live waiter record.
  - NR 6/NR 7 take the F3 claim at that exact receive generation.
  - Destinations come from the claimed receive's own state.
  - Restore predicates are receive-exact.
  - The census counts lease/receive mismatches.

## Phase A — hosted

Each step is graded by its exit status. A test runs single-threaded (`--test-threads=1`), because the
direct stores are global.

| Step | Command | Pass |
|---|---|---|
| A1 | `cargo test -q --lib -- --test-threads=1` | All pass except the pre-existing `bl5b4_riscv_terminal_fault_service_obligation::the_cell_derives_and_fails_by_name_rather_than_exempting` (fails identically on `3b26ef59`) |
| A2 | `cargo test -q --lib -- --test-threads=1 ipc_lease1` and `lease1_` (store) | All pass |
| A3 | Focused modules: `direct_ack_store`, `direct_ack_census`, `direct_ipc_counters`, `direct_eligibility`, `direct_disposition`, `terminal_ownership`, `ipccall_direct`, `ipcreply_direct` | All pass |
| A4 | `cargo test -q --tests` (integration), including `--test d2_publish_race_checker` | All pass |
| A5 | `python3 -I scripts/check-d2-publish-race.py --self-test scripts/fixtures/d2-publish-race/*.txt` | rc 0 |
| A6 | Guards: `scripts/check-current-contracts.sh`, `check-contract-doc-enforcement.sh`, `check-kernel-arch-boundary.sh`, `check-service-arch-boundary.sh`, `check-service-domain-ownership.sh`, `check-tid-allocation-policy.sh`, `check-proc-vfs-codec-freeze.sh`; `cargo fmt --check` | rc 0 (a guard that fails identically on `3b26ef59` is recorded, not counted as a regression) |
| A7 | Builds: `scripts/build-qemu-{x86_64,aarch64,riscv64}-artifacts.sh` (production features) | rc 0 |
| A8 | `python3 -I scripts/grade-ipc-lease1-witness.py --self-test`: the archived passing fixture (a real aarch64 dev boot's witness lines, `scripts/fixtures/ipc-lease1-witness/pass-aarch64.txt`) passes, and each of 14 one-rule mutations is rejected with that rule's failure text | rc 0, `failures=0` |
| A9 | Crates: `cargo test -q -p yarm-user-rt --lib`, `-p yarm-control-plane-servers --lib --no-fail-fast`, `-p yarm-ipc-abi --lib`, `-p yarm-driver-servers --lib`, `-p yarm-fs-servers --lib`; `cargo check -q -p yarm-control-plane-servers` with features `""`, `ipc-lease1-witness`, `vfs-perf-witness,nr6-settle-witness` | rc 0 (a crate test failing identically on `3b26ef59` is recorded, not counted) |

### Negative controls (hosted)

- Each control is one source patch, applied in its own `git worktree` checked out from **C4**. The
  patches are archived as `nc/NCn.patch`.
- A control passes only when the named tests FAIL, each on the assertion the control targets. A
  control that fails to compile, or fails a different assertion, is a failed control.

| NC | Patch | Must fail |
|---|---|---|
| NC1 | `release_inner`, `SLOT_CONSUMED` arm: do not move to `Retired` (pre-C2 behaviour: count `releases_after_consume`, leave `Consumed`) | `direct_ack_store::…lease1_release_after_consume_permanently_forbids_restore`; `ipc_lease1::lease1_retired_receive_ack_is_not_resurrected_by_a_delayed_restore`; `ipc_lease1::lease1_cancelled_receive_ack_is_retired_not_restored` |
| NC2 | `endpoint_waiter_receive_is_split_read` and `claim_endpoint_receive_locked` ignore the wait generation (identity only) | `ipc_lease1::lease1_stale_descriptor_cannot_claim_a_later_receive_into_the_same_buffers`; `ipc_lease1::lease1_nr7_stale_descriptor_cannot_claim_a_later_receive_into_the_same_buffers` |
| NC3 | `DirectAckStore::restore` always returns `false` | `ipc_lease1::lease1_retryable_rollback_restores_the_live_receive_lease`; `ipc_lease1::lease1_post_waiter_claim_rollback_restores_the_live_receive_lease` |
| NC4 | `DirectAckStore::restore` ignores `seq` (any `Consumed` publication in the slot) | `direct_ack_store::…lease1_stale_operations_never_touch_a_reused_slot` |

## Phase B — live (fresh images from C4, strict where stated)

- Every boot is a fresh build. Raw logs stay outside the conversation, and the evidence branch keeps
  `boot.norm.log` (gzip), the grade, the artifact binding and SHA-256 hashes.
- Every core smoke grades D2 unconditionally (`scripts/check-d2-publish-race.py`).

| Step | Command | Pass |
|---|---|---|
| B1 | `QEMU_SMP=1 ./scripts/qemu-x86_64-core-smoke.sh` after `scripts/build-qemu-x86_64-artifacts.sh` | rc 0 |
| B2 ×3 | `QEMU_SMOKE_STRICT=1 QEMU_SMP=2 KERNEL_IMAGE=… INITRAMFS_IMAGE=… TIMEOUT_SECS=900 scripts/qemu-<arch>-core-smoke.sh` | rc 0 |
| B3 ×3 | `QEMU_SMOKE_STRICT=1 TIMEOUT_SECS=14400 LOGDIR=… scripts/qemu-vfs-perf-smoke.sh <arch> 2 sync-settle` (T_settle) | rc 0 |
| B4 ×3 | `QEMU_SMOKE_STRICT=1 TIMEOUT_SECS=14400 LOGDIR=… scripts/qemu-vfs-perf-smoke.sh <arch> 2 sync-verbose` (P2_verbose) | rc 0 |
| B5 ×3 | `LOGDIR=… scripts/qemu-ipc-lease1-witness-smoke.sh <arch> 2` | `IPC_LEASE1_WITNESS_VERDICT … result=ok` (rules below) |
| B6 | Live NC: the NC1 patch on C4, `scripts/qemu-ipc-lease1-witness-smoke.sh x86_64 2` | The grader FAILS, and fails on receive A's publication rule: `A_ENDED` shows `delayed_restore=rearmed` (the delayed restore resurrects A), or B's publication is refused (`endpoint_live_refusals>0` / bound). Any other first failure is a failed control. |

### B5 witness rules (`scripts/grade-ipc-lease1-witness.py`)

**Image and placement**
- Witness image only. The kernel is built with `<arch>-ipccall-direct-oracle,ipc-lease1-witness`, and
  init with `ipc-lease1-witness`. `yarm.ipc_lease1_witness=1`. Production images do not contain the
  module.
- Two CPUs. The server S and sender T are homed on CPU 1, and the caller C on CPU 0. All three are
  init's threads, homed once at NR 11 creation.

**Each of 4 stale rounds has exactly one window, in which:**
- The two producers are C (NR 6 request X) and T (NR 1 PLAIN). The trap gate consumed A's
  acknowledgement (`rgen_a`, `seq_a`).
- T's delivery wins receive A. `IPCL1_WITNESS_S_A` shows sender = T, payload PLAIN, page image exact.
- A's publication is `retired`, and a replay of the delayed restore is `refused` (`A_ENDED`).
- Receive B publishes with `rgen_b > rgen_a`, `seq_b ≠ seq_a`, different payload and meta buffers,
  and `endpoint_live_refusals=0`.
- The stale drain then delivers nothing (`delivered=0`). B's lease is intact, and S is still blocked
  in B.
- X arrives in B, from C, with opcode `0x4C31`. A's 64 payload bytes and 40 meta bytes are
  unchanged, and the rest of the page keeps its sentinel `0xA5`.
- C receives the server's reply.
- Every window opens with the server on another CPU (`server_home ≠ cpu`). No window is skipped or
  ends on its bound.

**Final round and closing**
- One ordinary direct request (DONE) is delivered directly (`SEAL delivered=1`).
- The seal shows the witness endpoint's lease spent (`ep_live=0`) and `endpoint_live=0` (the overwrite
  fuse never fired). The request and reply censuses are `ok`, with `receive_mismatch=0`.
- No stray message on either endpoint.
- The core smoke accepts the boot (D2 included).
- There is no FAIL line, panic, store capacity marker or split-dispatch fallback.

## IPC-SF05 evidence (reported, never graded away)

From every Phase B boot that prints them, report:
- `IPC_DIRECT_PRODUCTION_ACK_FUSES` (`duplicate_release`, `not_committed`, `endpoint_live`);
- the `IPC_DIRECT_ACK_RELEASE_ANOMALY` markers (at most 8 per store per boot), with their classes:
  - `committed_other_receive`: a release met a newer committed publication;
  - `spent_other_receive`: a release met a spent slot of another receive;
  - `duplicate_same_receive` / `duplicate_other_receive`: duplicate release;
  - `not_committed`: a release after a refused or never-committed reservation.

`duplicate_release` is not suppressed. `not_committed` is not reclassified as harmless. A repair in
this stage is limited to the same defect. Any other class is recorded as an open finding.

## Acceptance (stage)

All of A1–A8, NC1–NC4, B1–B6 pass. In addition:
- no stale overwrite;
- `endpoint_live=0` in the targeted witnesses;
- no stale-generation delivery and no misplaced write;
- no double release or double consume;
- every cap, waiter and acknowledgement accounted for, with an exact waiter census;
- D2 clean;
- exactly-once delivery;
- parked servers keep their leases.

No script, grader, D2 rule or assertion is weakened. If any step fails, the stage is not delivered:
work and evidence are pushed, and dev stays at `3b26ef59`.

## Wall time

Target 20–90 minutes. Archived riscv64 T_settle and P2_verbose boots alone took 57–113 min each
(VFS-RING1 qual-1 and qual-5). Jobs run in parallel, in separate detached worktrees of C4 so that no
two jobs share a build directory. The total is reported exactly.

The runners are archived as `q2/phaseA.sh`, `q2/nc.sh`, `q2/phaseB.sh` and `nc/apply.py`. Schedule:

1. Phase B lanes `rv1` (B_core, S_core, T_settle, witness) and `rv2` (P2_verbose), alongside Phase A
   and then the hosted NCs.
2. When Phase A and the NCs finish: lanes `x86` (B_core, B1, S_core, T_settle, P2_verbose, witness)
   and `arm` (B_core, S_core, T_settle, P2_verbose, witness), then lane `nc` (B6).

Each step records `rc`, seconds, HEAD and porcelain in `summary.txt`.

## Addendum 1 — seal acceptance against known accounting discrepancies (§11)

Written at 2026-12-16T06:41:03Z, after the qualification lanes started and before any Phase B step was
graded. At this time only `B_core_riscv64` had finished (a build, rc 0), and no boot had completed.
The addendum adds acceptance rules and does not relax any rule above. It is pushed before any
result is read.

IPC-SF02 and IPC-SF03 are known accounting defects and are not repaired here. In any Phase B boot
that prints the production seal, they are told apart from ownership failures as follows.

**IPC-SF02: restores are missing from the lease identity.**
- Let `d = reserve − (consume + release + cancel + live)` per store, from
  `IPC_DIRECT_PRODUCTION_ACK_QUIESCENT`.
- A successful restore re-arms a consumed publication. `consume` stays counted and `live` rises,
  so each restore contributes −1. A `Consumed → Retired` retirement changes neither.
- So `d ≤ 0` is the SF02 shape and is recorded, not counted as an ownership failure.
- `d > 0` is a reservation that no terminal accounts for. That is an ownership failure, and it
  fails the stage.

**IPC-SF03: an NR 7 preflight refusal is charged to both preflight and failed.**
- An NR 7 `terminals_balance` over-count equal to the boot's count of
  `IPCREPLY_DIRECT_REFUSED_PRE_LOCK … reason=` lines is the SF03 shape, as in IPC-SEAL1 Q1.4b.
- Any other NR 6 or NR 7 terminal imbalance is a new failure.

**Fuses.**
- Every nonzero `endpoint_live`, `duplicate_release`, `not_committed`, `stale_generation`,
  `foreign_waiter`, `duplicate_consume` or crossed-terminal value in any Phase B boot is
  investigated on its own, using the `IPC_DIRECT_ACK_RELEASE_ANOMALY` markers (endpoint, waiter,
  receive generation, slot sequence). Each one gets a written disposition.
- A fuse attributable to stale ownership fails the stage. That covers:
  - any `endpoint_live` refusal;
  - `committed_other_receive` or `spent_other_receive` on a receive that a direct transaction
    still held;
  - a consume of a publication whose receive had ended.
- A fuse shown to be outside the ownership defect is recorded as an IPC-SF05 finding for the next
  stage. It is never silently excused.
- `endpoint_live=0` remains mandatory in the targeted witnesses (B5).

**Census.** Where a seal prints waiter-census lines, the census must be exact. A
`receive_mismatch` greater than 0 is an ownership failure.

**Not required.** §13.3 optional-FS strict smoke does not apply. The diff's only init change is the
cfg-gated witness dispatch, and production service spawn order, mounts and SpawnV5 are untouched.
`git diff 3b26ef59 0e2bdbe7 --stat` is archived as `q2/DIFFSTAT.txt`.

**Coverage map for §6 (A–O).**

| Item | Tests |
|---|---|
| A, B, H | `lease1_normal_direct_request_and_reply_bind_to_their_receives` |
| C, both orders | `lease1_retired_receive_ack_is_not_resurrected_by_a_delayed_restore`, `lease1_restore_before_the_removal_is_ended_by_the_removal`; store `lease1_release_after_consume_permanently_forbids_restore`, `lease1_restore_before_release_rearms_then_retires_exactly_once` |
| D, K | `lease1_retryable_rollback_restores_the_live_receive_lease`, `lease1_post_waiter_claim_rollback_restores_the_live_receive_lease` |
| E, F, G, byte level | `lease1_stale_inflight_descriptor_never_writes_or_claims_the_next_receive` (A 64 B / B 48 B, distinct metadata, `0xA5` sentinel page, whole-page guard, exactly-once, a later direct request), `lease1_stale_descriptor_cannot_claim_a_later_receive_into_the_same_buffers` |
| I, J | store `lease1_stale_operations_never_touch_a_reused_slot` (slot and endpoint reuse); pre-existing `endpoint_generation_change_rejected`, `u9fw_a_replacement_incarnation_is_refused_with_nothing_written` |
| L | `lease1_cancelled_receive_ack_is_retired_not_restored` |
| M | pre-existing `payload_copy_fault_rolls_back`, `metadata_copy_fault_rolls_back` (the lease is restored for the still-blocked receive); `lease1_nr6_destination_not_the_receives_own_declines_untouched` |
| N | `lease1_nr7_stale_inflight_descriptor_never_writes_or_claims_the_next_receive`, `lease1_nr7_stale_descriptor_cannot_claim_a_later_receive_into_the_same_buffers`, `lease1_nr7_destination_not_the_receives_own_declines_untouched` |
| O | `lease1_census_binds_each_lease_to_its_receive`; store anomaly and marker tests |

## Addendum 2 — qual-2 on C5 `7aa2ea31` (written before any qual-2 step runs)

qual-1 on C4 failed (`q2/B-qual1/DISPOSITIONS.md`):
- D2 S6 on T_settle aarch64: a committed queued reply that the checker does not recognize. Not an
  ownership failure.
- An ownership failure on T_settle x86_64: `endpoint_live=1` in both stores. The publication's
  verify and commit were not in one IPC-lock section.

C5 repairs the second. Nothing above is relaxed. qual-2 re-runs the whole of Phase A, the hosted
NCs and Phase B on C5.

**Candidate.** C5 `7aa2ea3160176a41378f85197b347d0dabad1fda` = C4 plus the publication repair.
- `git diff --stat 0e2bdbe7 7aa2ea31` touches `src/kernel/boot/mod.rs`, `boot/tests.rs`,
  `direct_ack_store.rs`, `syscall_split.rs` and `runtime.rs` only.
- The docs commit follows qualification. Phase A guards are re-run on it, and its diff must be
  `doc/` only.

**Phase A on C5.** A1–A9 as declared, in a clean detached worktree. A2's filter `lease1_` now
selects 16 `ipc_lease1` tests and 7 store tests. All must pass.

**Hosted NCs.** NC1–NC4 as declared, plus NC5. They run one at a time in one detached worktree at
C5, which is reset between controls; `nc/apply2.py` applies them.

| NC | Patch | Must fail |
|---|---|---|
| NC5 | C4's publication: verify in one IPC-lock section, commit after leaving it (both bodies) | `lease1_a_removal_cannot_land_between_the_publication_check_and_its_commit` on "no acknowledgement is claimable for a receive that no longer exists", and its NR 7 twin on "no reply acknowledgement is claimable for a receive that no longer exists" |

**Phase B on C5.** B1–B6 with the same commands and rules. In addition:
- The strict x86_64 core smoke runs on artifacts built with `timer-contract-witness` (the qual-1 D1
  correction). B1 runs on the default build first.
- Schedule, at most two boots at a time:
  - lane `rv` (B_core, S_core, T_settle, P2_verbose, witness on riscv64) starts with Phase A;
  - lane `xa` (x86_64: B_core, B1, the timer-witness build, S_core, T_settle, P2_verbose, witness;
    then aarch64: B_core, S_core, T_settle, P2_verbose, witness; then the live NC1) starts when
    Phase A and the hosted NCs finish.
- A step with no verdict because of infrastructure (container reclaim, an exhausted disk allowance)
  is re-run, and both attempts are recorded. A step with a verdict is never re-run to replace it.
- Every Phase B boot is scanned with `q2/seal_scan.py`.
  - `endpoint_live` must be 0 in every boot (Addendum 1).
  - Every `not_committed`, `duplicate_release` and release-anomaly marker is listed with its class
    and a written disposition.
- If D2 S6 again reports a raced queued call answered by a committed queued reply, the step fails
  and so does qual-2. The checker is not changed in this stage.

**Acceptance.** Exactly as declared ("Acceptance (stage)" and Addendum 1), on C5.
