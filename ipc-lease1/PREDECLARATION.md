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
