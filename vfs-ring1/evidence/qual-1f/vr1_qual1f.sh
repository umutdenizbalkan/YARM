#!/usr/bin/env bash
# VFS-RING1 qual-1f: follow-up to qual-1r1 W_fd_strict_smp2_riscv64 (rc=1, retired-set census:
# one NR 6 split delivery by the fd witness's fork child). The same step at the candidate, as a
# new named run with the same command and bound. Runs after qual-1z has finished, alone on the host.
set -u
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
RUN=qual-1f
O=$S/vr1-evidence/$RUN
W=$S/vr1-q
SUM=$O/summary.txt
mkdir -p $O
echo "vr1 qual $RUN start $(date -u +%FT%TZ) runner=$(sha256sum $0 | cut -c1-16)" >> $SUM
[[ "$(git -C $W rev-parse --short=8 HEAD)" == f97d5c88 ]] || { echo "candidate worktree not at f97d5c88" >> $SUM; exit 1; }
[[ "$(git -C $W status --porcelain | grep -v '^?? doc/YARM_' | wc -l)" == 0 ]] || { echo "$W not clean" >> $SUM; exit 1; }
step() {
  local name=$1 dir=$2; shift 2
  echo "=== $name [$(git -C $dir rev-parse --short=12 HEAD)]: $* (start $(date -u +%H:%M:%S))" >> $SUM
  local t0=$SECONDS
  ( cd $dir && "$@" ) > $O/$name.log 2>&1
  echo "$name rc=$? secs=$((SECONDS - t0)) free=$(df -h --output=avail $S | tail -1 | tr -d ' ')" >> $SUM
}
step F1_W_fd_strict_smp2_riscv64 $W env -u CARGO_TARGET_DIR QEMU_SMOKE_STRICT=1 TIMEOUT_SECS=1800 LOGDIR=$O/F1_W_fd_riscv64 scripts/qemu-vfs-fd-witness-smoke.sh riscv64 2 wide
L=$O/F1_W_fd_riscv64
echo "F1 census: $(grep -a -h -E 'outside the retired set|qemu-riscv64-core-smoke' $L/core-smoke.log 2>/dev/null | tr '\n' ' ') nr6_split=$(grep -a -c 'YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=6 ' $L/boot.log 2>/dev/null) deliver_split=$(grep -a -c 'IPCCALL_DELIVER_SPLIT_OK' $L/boot.log 2>/dev/null)" >> $SUM
find "$O" -mindepth 2 -type f -size +5M ! -name '*.gz' -exec gzip -1 {} \;
echo "vr1 qual $RUN done $(date -u +%FT%TZ)" >> $SUM
