#!/usr/bin/env bash
# VFS-PERF1 supplementary (post hoc, outside the pre-declared plan): x86_64 only, back to back,
# A(bench) / C(off) / C(on) / A(bench), to tell host drift from an image difference after base-2's
# x86_64 boot ran faster than qual-1's off boots. Strict SMP2, same smoke and settings as qual/base.
set -u
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
W=$S/vp1-wt; O=$S/vp1-evidence/sup-1; SUM=$O/summary.txt; mkdir -p $O
A=9d31d82f2adff5d790d79af965edfecf4b2a5df4; C=931a71d12068f4b5da53f5facd641946866e2f9f
echo "vp1 sup sup-1 start $(date -u +%FT%TZ) A=$A C=$C runner=$(sha256sum $0 | cut -c1-16)" >> $SUM
run() { local name=$1 commit=$2 prof=$3
  git -C $W checkout -q --detach $commit || { echo "checkout $commit failed" >> $SUM; exit 1; }
  echo "=== $name [$(git -C $W rev-parse --short=12 HEAD) porcelain=$(git -C $W status --porcelain | grep -v '^?? doc/YARM_' | wc -l)] profile=$prof (start $(date -u +%H:%M:%S))" >> $SUM
  local t0=$SECONDS
  ( cd $W && env -u CARGO_TARGET_DIR QEMU_SMOKE_STRICT=1 TIMEOUT_SECS=1500 LOGDIR=$O/$name scripts/qemu-vfs-perf-smoke.sh x86_64 2 $prof ) > $O/$name.log 2>&1
  echo "$name rc=$? secs=$((SECONDS - t0)) free=$(df -h /tmp | awk 'NR==2{print $4}')" >> $SUM
  find $O -mindepth 2 -type f -size +5M ! -name '*.gz' -exec gzip -1 {} \;
}
run S1_base_x86_64 $A bench
run S2_off_x86_64 $C off
run S3_on_x86_64 $C on
run S4_base_x86_64 $A bench
git -C $W checkout -q wip/vfs-perf1
echo "vp1 sup sup-1 done $(date -u +%FT%TZ)" >> $SUM
