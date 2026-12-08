#!/usr/bin/env bash
# Dev (not qualification): AArch64 benchmark images at C (3g), after k2dev3. A verbose image's core
# smoke is graded: the live check of the abandoned-caller exclusion and its REFUSED bound.
set -u
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
W=$S/vs1-q; R=$S/vs1-runs; C=9f8227ed; L=$R/k2dev4.log
until grep -q "^k2dev3 done" $R/k2dev3.log 2>/dev/null; do sleep 20; done
git -C $W checkout -q --detach $C || { echo "cannot check out" >> $L; exit 1; }
echo "k2dev4 start $(date -u +%FT%TZ) C=$(git -C $W rev-parse --short=12 HEAD)" >> $L
run() { local n=$1; shift; local t0=$SECONDS; ( cd $W && "$@" ) > $R/$n.out 2>&1; echo "$n rc=$? secs=$((SECONDS-t0)) free=$(df -h /tmp | awk 'NR==2{print $4}')" >> $L;
  find $R/$n -type f -size +5M ! -name '*.gz' -exec gzip -1 {} \; 2>/dev/null; }
ST="env -u CARGO_TARGET_DIR QEMU_SMOKE_STRICT=1"
for p in sync-verbose sync-quiet; do
  run k2dev4-aarch64-$p $ST TIMEOUT_SECS=2400 LOGDIR=$R/k2dev4-aarch64-$p scripts/qemu-vfs-perf-smoke.sh aarch64 2 $p
done
echo "k2dev4 done $(date -u +%FT%TZ)" >> $L
