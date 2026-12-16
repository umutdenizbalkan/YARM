#!/bin/bash
# IPC-LEASE1 Q2 Phase B (live), one lane per invocation, each lane in its own detached worktree.
# Usage: phaseB.sh <candidate-sha> <lane>   lanes: x86 arm rv1 rv2 nc
set -u
C=$1; LANE=$2; SP=/tmp/claude-0/s/237139476283/scratchpad; OUT=$SP/q2-out/B; WT=$SP/q2/wtB-$LANE
mkdir -p $OUT
cd /home/user/YARM
[[ -d $WT ]] || git worktree add --detach $WT $C >/dev/null 2>&1
cd $WT; git checkout -q --detach $C; git checkout -q -- .
unset CARGO_TARGET_DIR
step(){ n=$1; shift; s=$(date +%s); echo "=== $n [$(git rev-parse --short=12 HEAD) porcelain=$(git status --porcelain | wc -l)]: $* (start $(date +%T))" >> $OUT/summary.txt
  "$@" > $OUT/$n.log 2>&1; rc=$?; echo "$n rc=$rc secs=$(( $(date +%s)-s ))" >> $OUT/summary.txt; echo "$n rc=$rc secs=$(( $(date +%s)-s ))" >> $OUT/STATUS-$LANE; }
core(){ a=$1; case $a in x86_64) k=build-x86_64/kernel_boot.elf;; aarch64) k=build-aarch64/yarm-aarch64.bin;; riscv64) k=build-riscv64/yarm-riscv64.bin;; esac
  step S_core_strict_smp2_$a env QEMU_SMOKE_STRICT=1 KERNEL_IMAGE=$k INITRAMFS_IMAGE=build-$a/initramfs-core.cpio QEMU_SMP=2 LOGFILE=$OUT/S_core_$a.boot.log SMOKE_LOG=$OUT/S_core_$a.smoke.log TIMEOUT_SECS=900 scripts/qemu-$a-core-smoke.sh; }
perf(){ a=$1; p=$2; n=$3; step ${n}_strict_smp2_$a env QEMU_SMOKE_STRICT=1 TIMEOUT_SECS=14400 LOGDIR=$OUT/${n}_$a scripts/qemu-vfs-perf-smoke.sh $a 2 $p; }
wit(){ a=$1; step W_lease1_$a env LOGDIR=$OUT/W_lease1_$a scripts/qemu-ipc-lease1-witness-smoke.sh $a 2; }
case $LANE in
  x86)
    step B_core_x86_64 scripts/build-qemu-x86_64-artifacts.sh
    step B1_smp1_x86_64 env QEMU_SMP=1 LOGFILE=$OUT/B1_smp1_x86_64.boot.log SMOKE_LOG=$OUT/B1_smp1_x86_64.smoke.log ./scripts/qemu-x86_64-core-smoke.sh
    core x86_64; perf x86_64 sync-settle T_settle; perf x86_64 sync-verbose P2_verbose; wit x86_64 ;;
  arm)
    step B_core_aarch64 scripts/build-qemu-aarch64-artifacts.sh
    core aarch64; perf aarch64 sync-settle T_settle; perf aarch64 sync-verbose P2_verbose; wit aarch64 ;;
  rv1)
    step B_core_riscv64 scripts/build-qemu-riscv64-artifacts.sh
    core riscv64; perf riscv64 sync-settle T_settle; wit riscv64 ;;
  rv2)
    perf riscv64 sync-verbose P2_verbose ;;
  nc)
    python3 -I $SP/nc/apply.py NC1 $WT > $OUT/N_live_NC1.apply.log 2>&1 && git diff > $OUT/N_live_NC1.patch
    step N_live_NC1_x86_64 env LOGDIR=$OUT/N_live_NC1_x86_64 scripts/qemu-ipc-lease1-witness-smoke.sh x86_64 2
    git checkout -q -- . ;;
esac
echo DONE >> $OUT/STATUS-$LANE
