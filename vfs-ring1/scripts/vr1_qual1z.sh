#!/usr/bin/env bash
# VFS-RING1 qual-1z: follow-up to qual-1r1 P2_verbose_strict_smp2_riscv64 (rc=1, 9000 s bound).
# Z1: placement probe — RISC-V sync-verbose boots alternating base ecdc4ed9 / candidate f97d5c88,
#     PAIRS pairs, each bounded at PROBE_SECS (the benchmark cannot finish: the rc is recorded, not
#     graded); lane_home.py reads VFS lane 1's home CPU from each log.
# Z2: the candidate's RISC-V sync-verbose P2 again, unchanged command and 9000 s bound.
# Runs after qual-1r1 and qual-1x have finished, alone on the host.
set -u
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
RUN=qual-1z
O=$S/vr1-evidence/$RUN
W=$S/vr1-q
B=$S/vr1-base
PAIRS=${PAIRS:-6}
PROBE_SECS=${PROBE_SECS:-240}
LH="python3 -I $O/lane_home.py"
SUM=$O/summary.txt
mkdir -p $O
echo "vr1 qual $RUN start $(date -u +%FT%TZ) PAIRS=$PAIRS PROBE_SECS=$PROBE_SECS runner=$(sha256sum $0 | cut -c1-16)" >> $SUM
[[ "$(git -C $W rev-parse --short=8 HEAD)" == f97d5c88 ]] || { echo "candidate worktree not at f97d5c88" >> $SUM; exit 1; }
[[ "$(git -C $B rev-parse --short=8 HEAD)" == ecdc4ed9 ]] || { echo "base worktree not at ecdc4ed9" >> $SUM; exit 1; }
for d in $W $B; do
  [[ "$(git -C $d status --porcelain | grep -v '^?? doc/YARM_' | wc -l)" == 0 ]] || { echo "$d not clean" >> $SUM; exit 1; }
done
squeeze() { find "$O" -mindepth 2 -type f -size +5M ! -name '*.gz' -exec gzip -1 {} \; ; return 0; }
step() {
  local name=$1 dir=$2; shift 2
  echo "=== $name [$(git -C $dir rev-parse --short=12 HEAD)]: $* (start $(date -u +%H:%M:%S))" >> $SUM
  local t0=$SECONDS
  ( cd $dir && "$@" ) > $O/$name.log 2>&1
  echo "$name rc=$? secs=$((SECONDS - t0))" >> $SUM
}
probe() {  # name dir skip_build
  local name=$1 dir=$2 sb=$3
  step $name $dir env -u CARGO_TARGET_DIR SKIP_BUILD=$sb QEMU_SMOKE_STRICT=1 TIMEOUT_SECS=$PROBE_SECS LOGDIR=$O/$name scripts/qemu-vfs-perf-smoke.sh riscv64 2 sync-verbose
  echo "$name $($LH --head 400000 $O/$name/boot.log)" >> $SUM
  squeeze
}
# ── Z1: placement probe, alternating (base first in odd pairs, candidate first in even) ──
for i in $(seq 1 $PAIRS); do
  sb=1; [[ $i == 1 ]] && sb=0
  if (( i % 2 )); then
    probe Z1_base_$i $B $sb; probe Z1_cand_$i $W $sb
  else
    probe Z1_cand_$i $W $sb; probe Z1_base_$i $B $sb
  fi
done
# ── Z2: the candidate's P2 again (rebuilds the image from the candidate, as qual-1r1 did) ──
step Z2_P2_verbose_strict_smp2_riscv64 $W env -u CARGO_TARGET_DIR QEMU_SMOKE_STRICT=1 TIMEOUT_SECS=9000 LOGDIR=$O/Z2_P2_verbose_riscv64 scripts/qemu-vfs-perf-smoke.sh riscv64 2 sync-verbose
echo "Z2_P2_verbose_strict_smp2_riscv64 $($LH $O/Z2_P2_verbose_riscv64/boot.log)" >> $SUM
squeeze
echo "vr1 qual $RUN done $(date -u +%FT%TZ)" >> $SUM
