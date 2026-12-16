#!/bin/bash
# Re-run Phase B steps interrupted by container reclaim. Usage: resume.sh <cand> <queue>
set -u; C=$1; Q=$2; SP=/tmp/claude-0/s/237139476283/scratchpad; OUT=$SP/q2-out/B; unset CARGO_TARGET_DIR
go(){ LANE=$1; cd $SP/q2/wtB-$LANE; git checkout -q --detach $C; git checkout -q -- .; }
step(){ n=$1; shift; s=$(date +%s); echo "=== $n [$(git rev-parse --short=12 HEAD) porcelain=$(git status --porcelain | wc -l)]: $* (start $(date +%T))" >> $OUT/summary.txt
  "$@" > $OUT/$n.log 2>&1; rc=$?; echo "$n rc=$rc secs=$(( $(date +%s)-s ))" >> $OUT/summary.txt; echo "$n rc=$rc secs=$(( $(date +%s)-s ))" >> $OUT/STATUS-R$Q; }
perf(){ a=$1; p=$2; n=$3; step ${n}_strict_smp2_$a env QEMU_SMOKE_STRICT=1 TIMEOUT_SECS=14400 LOGDIR=$OUT/${n}_$a scripts/qemu-vfs-perf-smoke.sh $a 2 $p; }
wit(){ a=$1; step W_lease1_$a env LOGDIR=$OUT/W_lease1_$a scripts/qemu-ipc-lease1-witness-smoke.sh $a 2; }
case $Q in
 1) go x86
    step B_core_x86_64_timer_witness env ARTIFACTS_STRICT=1 BOOTSTRAP_FEATURE_ARGS="--no-default-features --features timer-contract-witness" scripts/build-qemu-x86_64-artifacts.sh
    step S_core_strict_smp2_x86_64_r2 env QEMU_SMOKE_STRICT=1 KERNEL_IMAGE=build-x86_64/kernel_boot.elf INITRAMFS_IMAGE=build-x86_64/initramfs-core.cpio QEMU_SMP=2 LOGFILE=$OUT/S_core_x86_64_r2.boot.log SMOKE_LOG=$OUT/S_core_x86_64_r2.smoke.log TIMEOUT_SECS=900 scripts/qemu-x86_64-core-smoke.sh
    wit x86_64; perf x86_64 sync-verbose P2_verbose
    go arm; wit aarch64; perf aarch64 sync-verbose P2_verbose
    go nc; python3 -I $SP/nc/apply.py NC1 $SP/q2/wtB-nc > $OUT/N_live_NC1.apply.log 2>&1 && git diff > $OUT/N_live_NC1.patch
    step N_live_NC1_x86_64 env LOGDIR=$OUT/N_live_NC1_x86_64 scripts/qemu-ipc-lease1-witness-smoke.sh x86_64 2
    git checkout -q -- . ;;
 2) go rv1; wit riscv64; perf riscv64 sync-settle T_settle
    go rv2; perf riscv64 sync-verbose P2_verbose ;;
esac
echo DONE >> $OUT/STATUS-R$Q
