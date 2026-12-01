#!/usr/bin/env bash
# STORAGE-TRANSPORT1 qualification of candidate C (committed, parent chain from bae150be).
# Adapted from VFS-LIFETIME1's vl1_qual.sh. Steps run in order; every log is kept and nothing is
# rerun in place. Every live step is STRICT (QEMU_SMOKE_STRICT=1) and SMP2. Each image is built
# from C by the step that boots it, and the step records the bound kernel/initramfs hashes
# (artifact binding) beside its logs.
set -u
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
C=${C:?candidate}
RUN=${RUN:?run name}
FROM=${FROM:-X}
ONLY_ARCH=${ONLY_ARCH:-}
SKIP_HOSTED=${SKIP_HOSTED:-0}
O=$S/st1-evidence/$RUN
W=$S/st1-wt
SUM=$O/summary.txt
mkdir -p $O
BASE=$(git -C $W rev-parse bae150be)
started=0
skip() { [[ $started == 1 ]] && return 1; [[ "$1" == "$FROM"* ]] && { started=1; return 1; }; return 0; }
step() {
  local name=$1; shift
  skip $name && return 0
  local por; por=$(git -C $W status --porcelain | grep -v '^?? doc/YARM_' | wc -l)
  echo "=== $name [$(git -C $W rev-parse --short=12 HEAD) porcelain=$por]: $* (start $(date -u +%H:%M:%S))" >> $SUM
  local t0=$SECONDS
  ( cd $W && "$@" ) > $O/$name.log 2>&1
  local rc=$?
  echo "$name rc=$rc secs=$((SECONDS - t0)) free=$(df -h /tmp | awk 'NR==2{print $4}')" >> $SUM
}
freecross() { rm -rf $W/target/x86_64-yarm-none $W/target/aarch64-yarm-none $W/target/riscv64-yarm-none $W/target/x86_64-yarm-user-none $W/target/aarch64-yarm-user-none $W/target/riscv64-yarm-user-none $W/target/riscv64gc-unknown-none-elf; }
CT="env -u CARGO_TARGET_DIR cargo test -q"
STRICT="env -u CARGO_TARGET_DIR QEMU_SMOKE_STRICT=1"
echo "st1 qual $RUN start $(date -u +%FT%TZ) C=$C BASE=$BASE FROM=$FROM ONLY_ARCH=${ONLY_ARCH:-all} runner=$(sha256sum $0 | cut -c1-16)" >> $SUM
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
step H4_crate_fs_servers $CT -p yarm-fs-servers --lib
step H4_crate_ipc_abi $CT -p yarm-ipc-abi --lib
step H4_crate_driver_servers $CT -p yarm-driver-servers --lib
step H4_crate_driver_servers_witness $CT -p yarm-driver-servers --lib --features storage-transport-witness
step H4_crate_control_plane $CT -p yarm-control-plane-servers --lib --no-fail-fast
step H5_focused_storage_kernel $CT --lib -- --test-threads=1 storage_transport
step H5_focused_t42_send_completion $CT --lib -- --test-threads=1 t42_x86_64
step H5_focused_guards $CT --lib -- --test-threads=1 u6_ stage196a r04_consumer stage199d_runqueue_withdrawal reap stage29_whitelist syscall_abi
step H5_lock_order $CT --lib -- --test-threads=1 lock_order
step H5_test_riscv_census $CT --test riscv_split_census
step H5_test_broad_lock_census $CT --test broad_lock_census_guard
step H5_test_aarch64_reply_grader $CT --test aarch64_reply_grader
step H5_test_d2_checker $CT --test d2_publish_race_checker
step H6_storage_grader_self_test python3 -I scripts/grade-storage-transport-witness.py --self-test
step H6_helper_self_test python3 -I scripts/riscv64-workload-obligations.py --self-test
step H6_checker_self_test bash -c "python3 -I scripts/check-d2-publish-race.py --self-test scripts/fixtures/d2-publish-race/*.txt"
step H6_lifetime_grader_self_test python3 -I scripts/grade-vfs-lifetime-witness.py --self-test
step H6_grader_self_test_fd python3 -I scripts/grade-vfs-fd-witness.py --self-test
step H6_grader_self_test_mount python3 -I scripts/grade-vfs-mount-witness.py --self-test
step H6_grader_self_test_correct python3 -I scripts/grade-vfs-correct-witness.py --self-test
step H6_u9rx4_corpus bash -c 'd=$(mktemp -d) && python3 -I tests/fixtures/u9rx4/mkcases.py --out $d && source scripts/lib/u9rx4-terminal-eval.sh && u9rx4_selftest $d'
# hosted negative controls: each must FAIL the driver crate's transport tests (rc != 0 expected)
step H8_nc_poll_once_hosted $CT -p yarm-driver-servers --lib --features storage-transport-nc-poll-once
step H8_nc_cache_echo_hosted $CT -p yarm-driver-servers --lib --features storage-transport-nc-cache-echo
step H8_nc_no_generation_hosted $CT -p yarm-driver-servers --lib --features storage-transport-nc-no-generation
step G1_contract_gate bash scripts/check-current-contracts.sh
step G2_doc_enforcement_abi bash scripts/check-contract-doc-enforcement.sh
step G3_proc_vfs_codec_freeze bash scripts/check-proc-vfs-codec-freeze.sh
step G4_service_arch_boundary bash scripts/check-service-arch-boundary.sh
step G5_service_domain_ownership bash scripts/check-service-domain-ownership.sh
step G6_kernel_arch_boundary bash scripts/check-kernel-arch-boundary.sh
step G7_tid_allocation_policy bash scripts/check-tid-allocation-policy.sh
step G8_shell_syntax bash -c 'for f in scripts/qemu-riscv64-core-smoke.sh scripts/qemu-storage-transport-witness-smoke.sh scripts/lib/u9rx4-terminal-eval.sh scripts/check-contract-doc-enforcement.sh; do bash -n $f && echo "ok $f" || { echo "BAD $f"; exit 1; }; done'
fi

# ── live, strict SMP2, per architecture ──
for t in ${ONLY_ARCH:-x86_64 aarch64 riscv64}; do
  case $t in
    x86_64) K=build-x86_64/kernel_boot.elf; SM=scripts/qemu-x86_64-core-smoke.sh; TC=900; TW=900;;
    aarch64) K=build-aarch64/yarm-aarch64.bin; SM=scripts/qemu-aarch64-core-smoke.sh; TC=900; TW=900;;
    riscv64) K=build-riscv64/yarm-riscv64.bin; SM=scripts/qemu-riscv64-core-smoke.sh; TC=900; TW=1200;;
  esac
  # default image: the ordinary boot (grant-based launches of driver_manager and every gated
  # service, the D2 checker, the census); x86_64 strict needs the timer-contract witness initramfs.
  if [[ $t == x86_64 ]]; then
    step B_core_$t env -u CARGO_TARGET_DIR ARTIFACTS_STRICT=1 BOOTSTRAP_FEATURE_ARGS="--no-default-features --features timer-contract-witness" scripts/build-qemu-$t-artifacts.sh
  else
    step B_core_$t env -u CARGO_TARGET_DIR scripts/build-qemu-$t-artifacts.sh
  fi
  step S_core_strict_smp2_$t $STRICT KERNEL_IMAGE=$K INITRAMFS_IMAGE=build-$t/initramfs-core.cpio QEMU_SMP=2 LOGFILE=$O/S_core_$t.boot.log SMOKE_LOG=$O/S_core_$t.smoke.log TIMEOUT_SECS=$TC $SM
  step S_core_identity_$t bash -c "sha256sum $K build-$t/initramfs-core.cpio $O/S_core_$t.boot.log"
  # the storage transport witness and its three controls
  step W_st1_strict_smp2_$t $STRICT TIMEOUT_SECS=$TW LOGDIR=$O/W_st1_$t scripts/qemu-storage-transport-witness-smoke.sh $t 2 witness
  step N_poll_once_smp2_$t $STRICT TIMEOUT_SECS=$TW LOGDIR=$O/N_poll_once_$t scripts/qemu-storage-transport-witness-smoke.sh $t 2 nc-poll-once
  step N_cache_echo_smp2_$t $STRICT TIMEOUT_SECS=$TW LOGDIR=$O/N_cache_echo_$t scripts/qemu-storage-transport-witness-smoke.sh $t 2 nc-cache-echo
  step N_no_generation_smp2_$t $STRICT TIMEOUT_SECS=$TW LOGDIR=$O/N_no_generation_$t scripts/qemu-storage-transport-witness-smoke.sh $t 2 nc-no-generation
  # regressions: the VFS-LIFETIME1 witness (file-grant survival and reclamation), the fd witness
  # (the 300-byte inline read of VFS-CORRECT1A, fd isolation, the D2 checker) and the 1B mount
  # witness (the 192-byte authorized mount read)
  step W_life_strict_smp2_$t $STRICT TIMEOUT_SECS=$TW LOGDIR=$O/W_life_$t scripts/qemu-vfs-lifetime-witness-smoke.sh $t 2 witness
  step W_fd_strict_smp2_$t $STRICT TIMEOUT_SECS=1500 LOGDIR=$O/W_fd_$t scripts/qemu-vfs-fd-witness-smoke.sh $t 2 wide
  step W_1b_strict_smp2_$t $STRICT TIMEOUT_SECS=1200 LOGDIR=$O/W_1b_$t scripts/qemu-vfs-mount-witness-smoke.sh $t 2 wide
  freecross
done
echo "st1 qual $RUN done $(date -u +%FT%TZ)" >> $SUM
