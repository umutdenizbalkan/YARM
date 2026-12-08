#!/usr/bin/env bash
# Dev (not qualification): VS1-K2 repair, live lifetime witness per port + one x86 benchmark boot.
set -u
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
W=$S/vs1-q; R=$S/vs1-runs; C=3424e9fc
git -C $W checkout -q --detach $C || exit 1
L=$R/k2dev.log; echo "k2dev start $(date -u +%FT%TZ) C=$(git -C $W rev-parse --short=12 HEAD)" >> $L
run() { local n=$1; shift; local t0=$SECONDS; ( cd $W && "$@" ) > $R/$n.out 2>&1; echo "$n rc=$? secs=$((SECONDS-t0))" >> $L;
  find $R/$n -type f -size +5M ! -name '*.gz' -exec gzip -1 {} \; 2>/dev/null; }
for t in x86_64 aarch64 riscv64; do
  run k2dev-$t-W_life env -u CARGO_TARGET_DIR QEMU_SMOKE_STRICT=1 TIMEOUT_SECS=1200 LOGDIR=$R/k2dev-$t-W_life scripts/qemu-vfs-lifetime-witness-smoke.sh $t 2 witness
done
run k2dev-x86_64-sync-quiet env -u CARGO_TARGET_DIR QEMU_SMOKE_STRICT=1 TIMEOUT_SECS=2400 LOGDIR=$R/k2dev-x86_64-sync-quiet scripts/qemu-vfs-perf-smoke.sh x86_64 2 sync-quiet
echo "k2dev done $(date -u +%FT%TZ)" >> $L
