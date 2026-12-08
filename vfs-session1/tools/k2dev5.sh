#!/usr/bin/env bash
# Dev (not qualification): the verbose time scale (3h) live: every port's verbose benchmark image,
# and the verbose RISC-V F16 control, with the RISC-V QEMU bound qual-2 will use.
set -u
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
W=$S/vs1-q; R=$S/vs1-runs; C=018e9af5; L=$R/k2dev5.log
git -C $W checkout -q --detach $C || { echo "cannot check out" >> $L; exit 1; }
echo "k2dev5 start $(date -u +%FT%TZ) C=$(git -C $W rev-parse --short=12 HEAD)" >> $L
run() { local n=$1; shift; local t0=$SECONDS; ( cd $W && "$@" ) > $R/$n.out 2>&1; echo "$n rc=$? secs=$((SECONDS-t0)) free=$(df -h /tmp | awk 'NR==2{print $4}')" >> $L;
  find $R/$n -type f -size +5M ! -name '*.gz' -exec gzip -1 {} \; 2>/dev/null; }
ST="env -u CARGO_TARGET_DIR QEMU_SMOKE_STRICT=1"
run k2dev5-riscv64-sync-verbose $ST TIMEOUT_SECS=9000 LOGDIR=$R/k2dev5-riscv64-sync-verbose scripts/qemu-vfs-perf-smoke.sh riscv64 2 sync-verbose
run k2dev5-aarch64-sync-verbose $ST TIMEOUT_SECS=2400 LOGDIR=$R/k2dev5-aarch64-sync-verbose scripts/qemu-vfs-perf-smoke.sh aarch64 2 sync-verbose
run k2dev5-x86_64-sync-verbose $ST TIMEOUT_SECS=2400 LOGDIR=$R/k2dev5-x86_64-sync-verbose scripts/qemu-vfs-perf-smoke.sh x86_64 2 sync-verbose
run k2dev5-riscv64-nc-f16-leak $ST TIMEOUT_SECS=9000 LOGDIR=$R/k2dev5-riscv64-nc-f16-leak scripts/qemu-vfs-perf-smoke.sh riscv64 2 nc-f16-leak
run k2dev5-riscv64-sync-quiet $ST TIMEOUT_SECS=9000 LOGDIR=$R/k2dev5-riscv64-sync-quiet scripts/qemu-vfs-perf-smoke.sh riscv64 2 sync-quiet
echo "k2dev5 done $(date -u +%FT%TZ)" >> $L
