#!/usr/bin/env bash
# Dev (not qualification): the rest of k2dev2 (interrupted by a container restart) at C, before qual-2.
set -u
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
W=$S/vs1-q; R=$S/vs1-runs; C=2d2b71ea; L=$R/k2dev3.log
git -C $W checkout -q --detach $C || { echo "cannot check out" >> $L; exit 1; }
echo "k2dev3 start $(date -u +%FT%TZ) C=$(git -C $W rev-parse --short=12 HEAD)" >> $L
run() { local n=$1; shift; local t0=$SECONDS; ( cd $W && "$@" ) > $R/$n.out 2>&1; echo "$n rc=$? secs=$((SECONDS-t0)) free=$(df -h /tmp | awk 'NR==2{print $4}')" >> $L;
  find $R/$n -type f -size +5M ! -name '*.gz' -exec gzip -1 {} \; 2>/dev/null; }
ST="env -u CARGO_TARGET_DIR QEMU_SMOKE_STRICT=1"
for c in nc-f16-leak nc-direct-relay; do
  run k2dev3-aarch64-$c $ST TIMEOUT_SECS=2400 LOGDIR=$R/k2dev3-aarch64-$c scripts/qemu-vfs-perf-smoke.sh aarch64 2 $c
done
t=riscv64; TW=4800
run k2dev3-$t-W_life $ST TIMEOUT_SECS=1200 LOGDIR=$R/k2dev3-$t-W_life scripts/qemu-vfs-lifetime-witness-smoke.sh $t 2 witness
run k2dev3-$t-W_fd $ST TIMEOUT_SECS=1800 LOGDIR=$R/k2dev3-$t-W_fd scripts/qemu-vfs-fd-witness-smoke.sh $t 2 wide
run k2dev3-$t-W_st1 $ST TIMEOUT_SECS=1200 LOGDIR=$R/k2dev3-$t-W_st1 scripts/qemu-storage-transport-witness-smoke.sh $t 2 witness
run k2dev3-$t-W_1b $ST TIMEOUT_SECS=1500 LOGDIR=$R/k2dev3-$t-W_1b scripts/qemu-vfs-mount-witness-smoke.sh $t 2 wide
for c in nc-sync-router nc-f16-leak nc-direct-relay; do
  run k2dev3-$t-$c $ST TIMEOUT_SECS=$TW LOGDIR=$R/k2dev3-$t-$c scripts/qemu-vfs-perf-smoke.sh $t 2 $c
done
echo "k2dev3 done $(date -u +%FT%TZ)" >> $L
