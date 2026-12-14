#!/usr/bin/env bash
# VFS-RING1 RECOVERY qual-4 runner: vr1r_qual3.sh (qual-3's runner) with these changes, nothing else:
# (1) H5_startup_query_evidence, the hosted tests of commit seventeen's tracked startup query
#     (kernel::startup_query_evidence, kernel::terminal_ownership);
# (2) xtrace notes: after each step, a grading shell's xtrace (`smoke.log`, `*.smoke.log`) over
#     95 MB is replaced by a NOTE beside it (bytes, sha256, its last 40 lines) instead of being
#     split into parts (an x86_64 perf step's xtrace is about 4 GB); the boot, normalized boot,
#     core-smoke and grade logs are kept as before;
# (3) V_<step>_<arch>: reads only; each perf witness and control step's verdict by
#     qual4_step_verdict.py (CORE on verbose images, the intended rule, CONTROL, and on riscv64 the
#     settle thread's one exit), right after the step;
# (4) L_pm_late_P1_quiet_<arch>: reads only; the PM late-reply replay of P1_quiet's boot
#     (scripts/lib/pm-late-reply.py --self-test BOOT), labelling the path exercised or unexercised.
# Every other step command is byte-identical to qual-3's. qual-3's header follows.
# VFS-RING1 RECOVERY qual-3 runner: vr1r_qual2.sh (qual-2's runner) with these changes, nothing else:
# (1) H5_settle_probe, the claimed-receiver probe's hosted tests (kernel::nr6_settle_witness);
# (2) H6_pm_late_self_test, the shared PM_LATE module's self-test (scripts/lib/pm-late-reply.py);
# (3) H4_check_control_plane_features also checks vfs-perf-witness,nr6-settle-witness,nc-nr6-settle-unrelated;
# (4) G8_shell_syntax also checks the storage witness smoke;
# (5) the live step N_nc-sync-settle-unrelated_strict_smp2_<arch> (perf-smoke profile
#     nc-sync-settle-unrelated, TIMEOUT_SECS=$TS) right after N_nc-sync-settle-refuse.
# Every other step command is byte-identical to qual-2's. qual-2's header follows.
# VFS-RING1 RECOVERY qual-2 runner: vr1r_qual.sh (qual-1's runner) with these changes, nothing else:
# (1) SELECT: when set, only the steps named in it run (phase A: the hosted steps and gates; phase
# C: the live steps that need a fresh verdict); (2) H5_lock_census, the focused hand-rolled-lock
# census; (3) H4_user_rt_unwind, the startup-slot guard's panic-unwind test (sixth commit);
# (4) H4_user_rt_reply_settlement, the settled-reply policy tests; (5) H5_reply_scope, the
# no-discarded-reply source guard (seventh commit). Every other step command and every live step is
# byte-identical to qual-1's. Original header follows.
# VFS-RING1 RECOVERY qualification of candidate C (committed; parent chain 1a8aceb6 -> ecdc4ed9,
# ABI v16). Adapted from VFS-RING1's vr1_qual.sh (same conventions). Rebuilt 2026-12-09 after a
# container replacement, from that runner and the recorded transformations; every finished step is
# also committed and pushed to the evidence branch (preserve), so a replacement costs at most the
# step in progress. Steps run in order, one at a time (no other load runs while a measurement boots);
# every log is kept and nothing is rerun in place. Every live step is STRICT (QEMU_SMOKE_STRICT=1)
# and SMP2; each image is built from C by the step that boots it, which records the bound
# kernel/initramfs hashes beside its logs. After each live step, files over 5 MB in its directory
# are gzipped in place (gzip -1, lossless; the x86_64 core smoke's xtrace is ~0.9 GB per boot).
set -u
S=/tmp/claude-0/s/237139476283/scratchpad
C=${C:?candidate}
RUN=${RUN:?run name}
MODE=${MODE:-qual}
FROM=${FROM:-X}
ONLY_ARCH=${ONLY_ARCH:-}
ARCHS=${ARCHS:-x86_64 aarch64 riscv64}
SKIP_HOSTED=${SKIP_HOSTED:-0}
O=$S/vr1r-evidence/$RUN
W=$S/vr1r-q
T=$S/vr1r-ev/vfs-ring1r/scripts
E=$S/vr1r-ev
SUM=$O/summary.txt
mkdir -p $O
BASE=$(git -C $W rev-parse 1a8aceb6)
started=0
skip() { [[ $started == 1 ]] && return 1; [[ "$1" == "$FROM"* ]] && { started=1; return 1; }; return 0; }
# gzip finished steps' large files: only inside step directories (depth >= 2) unless asked.
squeeze() { find "$O" -mindepth "${1:-2}" -type f -size +5M ! -name '*.gz' -exec gzip -1 {} \; ; return 0; }
# Copy the run directory into the evidence branch (files over 95 MB, even compressed, are split into
# 90 MB parts: GitHub's file limit), commit and push it, retrying; a failed push is recorded and the
# next step retries it. Runs between steps only.
preserve() {
  local dst=$E/vfs-ring1r/evidence/$RUN
  mkdir -p $dst
  ( cd $O && find . -type f ! -name '*.part-*' | while read -r f; do
      [[ -f "$dst/$f" && ! "$f" -nt "$dst/$f" ]] && continue
      mkdir -p "$dst/$(dirname "$f")"
      if (( $(stat -c %s "$f") > 95*1024*1024 )); then
        rm -f "$dst/$f".part-*; split -b 90m -d "$f" "$dst/$f.part-"; sha256sum "$f" | sed "s#  .*#  $(basename "$f")#" > "$dst/$f.sha256"
      else cp -p "$f" "$dst/$f"; fi
    done )
  git -C $E add -A vfs-ring1r/evidence/$RUN >/dev/null 2>&1
  git -C $E -c user.name=Claude -c user.email=noreply@anthropic.com commit -q -m "VFS-RING1 recovery $RUN: $1

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>
Claude-Session: https://claude.ai/code/session_01QLpmtT4bLN2gX3DCKAXYp8" >/dev/null 2>&1
  local i ok=0
  for i in 1 2 3 4; do git -C $E push -q origin wip/vfs-ring1r-evidence >/dev/null 2>&1 && { ok=1; break; }; sleep $((2**i)); done
  echo "preserve after: $1 pushed=$ok head=$(git -C $E rev-parse --short HEAD)" >> $SUM
}
# qual-4: a grading shell's xtrace over 95 MB becomes a NOTE (bytes, sha256, last 40 lines).
xtrace_notes() {
  find "$O" -type f \( -name smoke.log -o -name '*.smoke.log' \) -size +95M | while read -r f; do
    { echo "xtrace not kept (qual-4 runner change 2): $f"; echo "bytes $(stat -c %s "$f")";
      echo "sha256 $(sha256sum "$f" | cut -c1-64)"; echo "--- last 40 lines ---"; tail -n 40 "$f"; } \
      > "${f%.log}-log-NOTE.txt" && rm -f "$f"
  done
  return 0
}
step() {
  local name=$1; shift
  skip $name && return 0
  if [[ -n "${SELECT:-}" && " $SELECT " != *" $name "* ]]; then return 0; fi
  local por; por=$(git -C $W status --porcelain | grep -v '^?? doc/YARM_' | wc -l)
  echo "=== $name [$(git -C $W rev-parse --short=12 HEAD) porcelain=$por]: $* (start $(date -u +%H:%M:%S))" >> $SUM
  local t0=$SECONDS
  ( cd $W && "$@" ) > $O/$name.log 2>&1
  local rc=$?
  echo "$name rc=$rc secs=$((SECONDS - t0)) free=$(df -h /tmp | awk 'NR==2{print $4}')" >> $SUM
  xtrace_notes
  squeeze 2
  preserve "$name rc=$rc"
}
CT="env -u CARGO_TARGET_DIR cargo test -q"
STRICT="env -u CARGO_TARGET_DIR QEMU_SMOKE_STRICT=1"
echo "vr1r qual $RUN mode=$MODE start $(date -u +%FT%TZ) C=$C BASE=$BASE FROM=$FROM ONLY_ARCH=${ONLY_ARCH:-all} ARCHS=$ARCHS runner=$(sha256sum $0 | cut -c1-16)" >> $SUM
git -C $W checkout -q --detach $C || { echo "cannot check out $C" >> $SUM; exit 1; }
[[ "$(git -C $W status --porcelain | grep -v '^?? doc/YARM_' | wc -l)" == 0 ]] || { echo "candidate worktree not clean" >> $SUM; exit 1; }
echo "candidate tree $(git -C $W rev-parse HEAD^{tree}) parent $(git -C $W rev-parse HEAD^)" >> $SUM


if [[ -z "$ONLY_ARCH" && "$SKIP_HOSTED" != 1 ]]; then
# ── scope ──
step X_scope bash -c "git diff --stat $BASE $C | tail -3; git diff --name-only $BASE $C"
# ── hosted ──
step H1_fmt cargo fmt --all -- --check
step H2_hosted_lib env -u CARGO_TARGET_DIR cargo test -q --lib -- --test-threads=1
step H3_integration env -u CARGO_TARGET_DIR cargo test -q --tests --no-fail-fast -- --test-threads=1
step H4_crate_user_rt $CT -p yarm-user-rt --lib
# qual-2: the startup-slot guard across a panic unwind (its own test binary), and the focused census
step H4_user_rt_unwind $CT -p yarm-user-rt --test startup_slots_guard_unwind
step H5_lock_census $CT --test kthread_plain_lock_scope
# qual-2: the settled-reply policy (its own test binary) and the no-discarded-reply source guard
step H4_user_rt_reply_settlement $CT -p yarm-user-rt --test reply_settlement
step H5_reply_scope $CT --test server_reply_settlement_scope
# VFS-RING1 recovery: the startup-slot tests under parallel execution, 500 runs each, 0 failures
step H7_slot_stress_user_rt bash $T/vr1r_slot_stress.sh yarm-user-rt yarm_user_rt startup 3 500
step H7_slot_stress_fs_servers bash $T/vr1r_slot_stress.sh yarm-fs-servers yarm_fs_servers build_runtime_backend 4 500
step H4_crate_fs_servers $CT -p yarm-fs-servers --lib
step H4_crate_fs_servers_perf $CT -p yarm-fs-servers --lib --features vfs-perf-witness -- --test-threads=1
step H4_crate_fs_servers_nogen $CT -p yarm-fs-servers --lib --features vfs-session-nc-no-generation -- --test-threads=1 regio
step H4_crate_fs_servers_ring $CT -p yarm-fs-servers --lib --features vfs-perf-witness,vfs-ring-witness -- --test-threads=1
step H4_crate_fs_servers_settle $CT -p yarm-fs-servers --lib --features vfs-perf-witness,nr6-settle-witness -- --test-threads=1
# the hosted controls: each must FAIL exactly its named tests (rc != 0 expected; RESULT lists them)
step H4C_lost_wake_expect_fail $CT -p yarm-fs-servers --lib --features vfs-ring-nc-lost-wake -- --test-threads=1 ring_tests
step H4C_drop_cqe_expect_fail $CT -p yarm-fs-servers --lib --features vfs-ring-nc-drop-cqe -- --test-threads=1 ring_tests
step H4C_dup_cqe_expect_fail $CT -p yarm-fs-servers --lib --features vfs-ring-nc-dup-cqe -- --test-threads=1 ring_tests
# VR1-F2: the hosted control — the pre-repair settlement policy must FAIL exactly the six
# settlement cases (rc != 0 expected; the verdict lists them)
step H2C_nc_waiter_refuse_expect_fail env -u CARGO_TARGET_DIR cargo test -q --lib --features nc-nr6-waiter-refuse -- --test-threads=1 vr1_f2_
# F3: the hosted control — the pre-F3 direct route (no receive claim) must FAIL the four ordering
# and rollback cases and the source guard, and pass the restore-mechanics case
step H2C_nc_f3_direct_unclaimed_expect_fail env -u CARGO_TARGET_DIR cargo test -q --lib --features nc-f3-direct-unclaimed -- --test-threads=1 f3_
step H4_crate_ipc_abi $CT -p yarm-ipc-abi --lib
step H4_crate_driver_servers $CT -p yarm-driver-servers --lib
step H4_crate_driver_servers_witness $CT -p yarm-driver-servers --lib --features storage-transport-witness
step H4_crate_control_plane $CT -p yarm-control-plane-servers --lib --no-fail-fast
step H4_check_control_plane_features bash -c 'for f in "" vfs-request-trace vfs-perf-witness vfs-perf-witness,vfs-request-trace vfs-perf-witness,vfs-perf-nc-wrong-bytes vfs-perf-witness,vfs-nc-sync-router vfs-perf-witness,vfs-session-nc-relay vfs-perf-witness,vfs-session-nc-wrong-bytes vfs-perf-witness,vfs-ring-witness vfs-perf-witness,vfs-ring-witness,vfs-ring-nc-bell-per-op vfs-perf-witness,nr6-settle-witness vfs-perf-witness,nr6-settle-witness,nc-nr6-waiter-refuse vfs-perf-witness,nr6-settle-witness,nc-f3-direct-unclaimed vfs-perf-witness,nr6-settle-witness,nc-nr6-settle-unrelated; do echo "features=[$f]"; env -u CARGO_TARGET_DIR cargo check -q -p yarm-control-plane-servers ${f:+--features $f} || exit 1; done'
step H5_test_vfs_perf_scope $CT --test vfs_perf_scope
step H5_test_console_quiet_scope $CT --test vs1_console_quiet_scope
step H5_test_riscv_census $CT --test riscv_split_census
step H5_test_d2_checker $CT --test d2_publish_race_checker
step H5_test_aarch64_reply_grader $CT --test aarch64_reply_grader
step H5_focused_guards $CT --lib -- --test-threads=1 u6_ stage196a r04_consumer stage199d_runqueue_withdrawal reap stage29_whitelist syscall_abi
step H5_vs1_kernel_repairs $CT --lib -- --test-threads=1 vs1_k1 vs1_k2 cap_relinquish u3_ordinary_cap_sender_wake
step H5_vr1_f2_settlement $CT --lib -- --test-threads=1 vr1_f2_ u9_ipc_residual2 stage199gc4_reply_cap_delivery_policy stage199d_delivery_projection_differential
step H5_f3_receive_claim $CT --lib -- --test-threads=1 f3_ stage199a2b2d stage199gc4 u3_ordinary_cap_sender_wake
# qual-3: the claimed-receiver probe's state machine (commits eight and eleven to fifteen)
step H5_settle_probe $CT --lib -- --test-threads=1 nr6_settle_witness
# qual-4: the supervisor's tracked startup query (commit seventeen)
step H5_startup_query_evidence $CT --lib -- --test-threads=1 startup_query_evidence terminal_ownership
step H6_ring_grader_self_test python3 -I scripts/grade-vfs-ring.py --self-test
step H6_perf_grader_self_test python3 -I scripts/grade-vfs-perf.py --self-test
step H6_perf_report_self_test python3 -I scripts/vfs-perf-report.py --self-test
step H6_helper_self_test python3 -I scripts/riscv64-workload-obligations.py --self-test
step H6_checker_self_test bash -c "python3 -I scripts/check-d2-publish-race.py --self-test scripts/fixtures/d2-publish-race/*.txt"
step H6_storage_grader_self_test python3 -I scripts/grade-storage-transport-witness.py --self-test
step H6_lifetime_grader_self_test python3 -I scripts/grade-vfs-lifetime-witness.py --self-test
step H6_grader_self_test_fd python3 -I scripts/grade-vfs-fd-witness.py --self-test
step H6_grader_self_test_mount python3 -I scripts/grade-vfs-mount-witness.py --self-test
step H6_grader_self_test_correct python3 -I scripts/grade-vfs-correct-witness.py --self-test
# qual-3: the shared PM_LATE accounting (tenth commit)
step H6_pm_late_self_test python3 -I scripts/lib/pm-late-reply.py --self-test
step G1_contract_gate bash scripts/check-current-contracts.sh
step G2_doc_enforcement_abi bash scripts/check-contract-doc-enforcement.sh
step G3_proc_vfs_codec_freeze bash scripts/check-proc-vfs-codec-freeze.sh
step G4_service_arch_boundary bash scripts/check-service-arch-boundary.sh
step G5_service_domain_ownership bash scripts/check-service-domain-ownership.sh
step G6_kernel_arch_boundary bash scripts/check-kernel-arch-boundary.sh
step G7_tid_allocation_policy bash scripts/check-tid-allocation-policy.sh
step G8_shell_syntax bash -c 'for f in scripts/qemu-riscv64-core-smoke.sh scripts/qemu-x86_64-core-smoke.sh scripts/qemu-aarch64-core-smoke.sh scripts/qemu-vfs-perf-smoke.sh scripts/qemu-vfs-fd-witness-smoke.sh scripts/qemu-vfs-mount-witness-smoke.sh scripts/qemu-vfs-lifetime-witness-smoke.sh scripts/qemu-storage-transport-witness-smoke.sh; do bash -n $f && echo "ok $f" || { echo "BAD $f"; exit 1; }; done'
fi

# ── live, strict SMP2, per architecture ──
for t in ${ONLY_ARCH:-$ARCHS}; do
  case $t in
    x86_64) K=build-x86_64/kernel_boot.elf; SM=scripts/qemu-x86_64-core-smoke.sh; TC=900; TW=2400; TS=7200;;
    aarch64) K=build-aarch64/yarm-aarch64.bin; SM=scripts/qemu-aarch64-core-smoke.sh; TC=900; TW=2400; TS=7200;;
    riscv64) K=build-riscv64/yarm-riscv64.bin; SM=scripts/qemu-riscv64-core-smoke.sh; TC=900; TW=14400; TS=14400;;
  esac
  # default image: the ordinary boot (core, D2, census).
  if [[ $t == x86_64 ]]; then
    step B_core_$t env -u CARGO_TARGET_DIR ARTIFACTS_STRICT=1 BOOTSTRAP_FEATURE_ARGS="--no-default-features --features timer-contract-witness" scripts/build-qemu-$t-artifacts.sh
  else
    step B_core_$t env -u CARGO_TARGET_DIR scripts/build-qemu-$t-artifacts.sh
  fi
  step S_core_strict_smp2_$t $STRICT KERNEL_IMAGE=$K INITRAMFS_IMAGE=build-$t/initramfs-core.cpio QEMU_SMP=2 LOGFILE=$O/S_core_$t.boot.log SMOKE_LOG=$O/S_core_$t.smoke.log TIMEOUT_SECS=$TC $SM
  step S_core_identity_$t bash -c "sha256sum $K build-$t/initramfs-core.cpio $O/S_core_$t.boot.log*"
  squeeze 1
  # VFS-RING1: the queue-pair witness, quiet (the measurement) / verbose (instrumented: core, D2) /
  # quiet, then the controls on every port
  step R1_quiet_strict_smp2_$t $STRICT TIMEOUT_SECS=$TW LOGDIR=$O/R1_quiet_$t scripts/qemu-vfs-perf-smoke.sh $t 2 ring-quiet
  step R2_verbose_strict_smp2_$t $STRICT TIMEOUT_SECS=$TW LOGDIR=$O/R2_verbose_$t scripts/qemu-vfs-perf-smoke.sh $t 2 ring-verbose
  step R3_quiet_strict_smp2_$t $STRICT TIMEOUT_SECS=$TW LOGDIR=$O/R3_quiet_$t scripts/qemu-vfs-perf-smoke.sh $t 2 ring-quiet
  for c in nc-ring-lost-wake nc-ring-drop-cqe nc-ring-dup-cqe nc-ring-bell-per-op; do
    step N_${c}_strict_smp2_$t $STRICT TIMEOUT_SECS=$TW LOGDIR=$O/N_${c}_$t scripts/qemu-vfs-perf-smoke.sh $t 2 $c
    case $c in nc-ring-lost-wake) r=WAKE;; nc-ring-drop-cqe|nc-ring-dup-cqe) r=EXACT;; nc-ring-bell-per-op) r=COALESCE;; esac
    step V_N_${c}_$t python3 -I $T/qual4_step_verdict.py $O/N_${c}_$t control:$r
  done
  # VFS-SESSION1's acceptance (PROGRESS: a healthy mount progresses while another is held or
  # full; DIRECT: direct client-backend I/O, no VFS payload forwards), quiet and verbose
  step P1_quiet_strict_smp2_$t $STRICT TIMEOUT_SECS=$TW LOGDIR=$O/P1_quiet_$t scripts/qemu-vfs-perf-smoke.sh $t 2 sync-quiet
  step L_pm_late_P1_quiet_$t bash -c "f=\$(ls $O/P1_quiet_$t/boot.log* | head -1); zcat -f \$f > $O/P1_quiet_$t.pml.tmp; python3 -I scripts/lib/pm-late-reply.py --self-test $O/P1_quiet_$t.pml.tmp; r=\$?; rm -f $O/P1_quiet_$t.pml.tmp; exit \$r"
  step P2_verbose_strict_smp2_$t $STRICT TIMEOUT_SECS=$TW LOGDIR=$O/P2_verbose_$t scripts/qemu-vfs-perf-smoke.sh $t 2 sync-verbose
  # VR1-F2 + F3: the directed settlement witness (SETTLE: both disputed states caught and settled,
  # no refusal) and its control with the pre-repair refusal (must fail SETTLE)
  step T_settle_strict_smp2_$t $STRICT TIMEOUT_SECS=$TS LOGDIR=$O/T_settle_$t scripts/qemu-vfs-perf-smoke.sh $t 2 sync-settle
  step N_nc-sync-settle-refuse_strict_smp2_$t $STRICT TIMEOUT_SECS=$TS LOGDIR=$O/N_nc-sync-settle-refuse_$t scripts/qemu-vfs-perf-smoke.sh $t 2 nc-sync-settle-refuse
  # qual-3: the unrelated-settlement control (must fail SETTLE on its own signature, never CONTROL)
  step N_nc-sync-settle-unrelated_strict_smp2_$t $STRICT TIMEOUT_SECS=$TS LOGDIR=$O/N_nc-sync-settle-unrelated_$t scripts/qemu-vfs-perf-smoke.sh $t 2 nc-sync-settle-unrelated
  # qual-4: each settle step's verdict, read from its directory (CORE cleared, intended rule only)
  step V_T_settle_$t python3 -I $T/qual4_step_verdict.py $O/T_settle_$t witness
  step V_N_nc-sync-settle-refuse_$t python3 -I $T/qual4_step_verdict.py $O/N_nc-sync-settle-refuse_$t control:SETTLE
  step V_N_nc-sync-settle-unrelated_$t python3 -I $T/qual4_step_verdict.py $O/N_nc-sync-settle-unrelated_$t control-alone:SETTLE
  # reads only: the predeclared abandon-window check of the witness boot against its control
  step D_settle_abandon_$t python3 -I $T/settle_abandon_check.py $O/T_settle_$t $O/N_nc-sync-settle-refuse_$t
  # reads only: VFS's /ram lane placement and the settlement counts of the three verbose boots
  for d in P2_verbose T_settle N_nc-sync-settle-refuse; do
    step L_${d}_$t bash -c "f=\$(ls $O/${d}_$t/boot.log* | head -1); zcat -f \$f > $O/${d}_$t.lane.tmp; python3 -I $T/lane_home.py $O/${d}_$t.lane.tmp; grep -a -c 'IPCCALL_QUEUED_SPLIT_SETTLED' $O/${d}_$t.lane.tmp; grep -a -o -E 'IPCCALL_QUEUED_SPLIT_SETTLED .*found=[a-z_]+ outcome=[a-z]+|NR6_SETTLE_WITNESS_HOLD kind=[a-z]+ .*result=[a-z]+|IPCCALL_QUEUED_SPLIT_REFUSED reason=[a-z_]+|IPCCALL_DELIVER_SPLIT_(REFUSED reason=[a-z_]+|CLAIM_LOST)|IPCCALL_DIRECT_RECEIVE_CLAIM_LOST|IPC_SEND_SPLIT_CLAIM_LOST|ENDPOINT_WAKE_LEFT_TO_CLAIMANT' $O/${d}_$t.lane.tmp | sed -E 's/ (tid|n|endpoint|woken|wait_gen)=[0-9]+//g' | sort | uniq -c; rm -f $O/${d}_$t.lane.tmp"
  done
  # regressions: storage transport, file-grant survival and reclamation, fd isolation and the
  # 300-byte read, the 192-byte mount read and the driver_manager launch
  step W_st1_strict_smp2_$t $STRICT TIMEOUT_SECS=1200 LOGDIR=$O/W_st1_$t scripts/qemu-storage-transport-witness-smoke.sh $t 2 witness
  step W_life_strict_smp2_$t $STRICT TIMEOUT_SECS=1200 LOGDIR=$O/W_life_$t scripts/qemu-vfs-lifetime-witness-smoke.sh $t 2 witness
  step W_fd_strict_smp2_$t $STRICT TIMEOUT_SECS=1800 LOGDIR=$O/W_fd_$t scripts/qemu-vfs-fd-witness-smoke.sh $t 2 wide
  step W_1b_strict_smp2_$t $STRICT TIMEOUT_SECS=1500 LOGDIR=$O/W_1b_$t scripts/qemu-vfs-mount-witness-smoke.sh $t 2 wide
  squeeze 1
done
echo "vr1r qual $RUN done $(date -u +%FT%TZ)" >> $SUM
