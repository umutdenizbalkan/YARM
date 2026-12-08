#!/usr/bin/env bash
# Dev (not qualification): RISC-V benchmark images at C (3i census + 3j full-queue sampling), after
# k2dev5's AArch64 and x86_64 verbose boots; k2dev5's remaining RISC-V steps (older commit) are stopped.
set -u
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
W=$S/vs1-q; R=$S/vs1-runs; C=c290b5d6; L=$R/k2dev6.log
until grep -q "^k2dev5-x86_64-sync-verbose rc=" $R/k2dev5.log 2>/dev/null; do sleep 20; done
pkill -f vs1-tools/k2dev5.sh; sleep 2; pkill -f "qemu-system-riscv64" ; sleep 2
echo "k2dev5 STOPPED $(date -u +%FT%TZ) after its x86_64 verbose boot: its RISC-V steps were at 018e9af5, superseded by k2dev6 at $C" >> $R/k2dev5.log
git -C $W checkout -q --detach $C || { echo "cannot check out" >> $L; exit 1; }
echo "k2dev6 start $(date -u +%FT%TZ) C=$(git -C $W rev-parse --short=12 HEAD)" >> $L
run() { local n=$1; shift; local t0=$SECONDS; ( cd $W && "$@" ) > $R/$n.out 2>&1; echo "$n rc=$? secs=$((SECONDS-t0)) free=$(df -h /tmp | awk 'NR==2{print $4}')" >> $L;
  find $R/$n -type f -size +5M ! -name '*.gz' -exec gzip -1 {} \; 2>/dev/null; }
ST="env -u CARGO_TARGET_DIR QEMU_SMOKE_STRICT=1"
run k2dev6-riscv64-sync-verbose $ST TIMEOUT_SECS=9000 LOGDIR=$R/k2dev6-riscv64-sync-verbose scripts/qemu-vfs-perf-smoke.sh riscv64 2 sync-verbose
run k2dev6-riscv64-sync-quiet $ST TIMEOUT_SECS=9000 LOGDIR=$R/k2dev6-riscv64-sync-quiet scripts/qemu-vfs-perf-smoke.sh riscv64 2 sync-quiet
run k2dev6-riscv64-nc-f16-leak $ST TIMEOUT_SECS=9000 LOGDIR=$R/k2dev6-riscv64-nc-f16-leak scripts/qemu-vfs-perf-smoke.sh riscv64 2 nc-f16-leak
echo "k2dev6 done $(date -u +%FT%TZ)" >> $L
