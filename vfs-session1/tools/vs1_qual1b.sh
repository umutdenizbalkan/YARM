#!/usr/bin/env bash
# VFS-SESSION1 qual-1b: the synchronous-router control rerun live under the grader-only fix 3b.
# qual-1 graded nc-sync-router with the grader at 97975533, whose PROGRESS folding did not cover
# the delegated-session checks blocked behind held A (see qual-1/N_nc-sync-router_x86_64/
# DISPOSITION.txt). C here is 74eabe56 = 97975533 + scripts/grade-vfs-perf.py only. Same step
# function, strictness, timeouts and smoke as qual-1's vs1_qual.sh; one step at a time.
set -u
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
C=${C:?candidate}
RUN=${RUN:?run name}
O=$S/vs1-evidence/$RUN
W=$S/vs1-q
SUM=$O/summary.txt
mkdir -p $O
squeeze() { find "$O" -mindepth "${1:-2}" -type f -size +5M ! -name '*.gz' -exec gzip -1 {} \; ; return 0; }
step() {
  local name=$1; shift
  local por; por=$(git -C $W status --porcelain | grep -v '^?? doc/YARM_' | wc -l)
  echo "=== $name [$(git -C $W rev-parse --short=12 HEAD) porcelain=$por]: $* (start $(date -u +%H:%M:%S))" >> $SUM
  local t0=$SECONDS
  ( cd $W && "$@" ) > $O/$name.log 2>&1
  local rc=$?
  echo "$name rc=$rc secs=$((SECONDS - t0)) free=$(df -h /tmp | awk 'NR==2{print $4}')" >> $SUM
  squeeze 2
}
STRICT="env -u CARGO_TARGET_DIR QEMU_SMOKE_STRICT=1"
echo "vs1 qual $RUN start $(date -u +%FT%TZ) C=$C runner=$(sha256sum $0 | cut -c1-16)" >> $SUM
git -C $W checkout -q --detach $C || { echo "cannot check out $C" >> $SUM; exit 1; }
[[ "$(git -C $W status --porcelain | grep -v '^?? doc/YARM_' | wc -l)" == 0 ]] || { echo "candidate worktree not clean" >> $SUM; exit 1; }
echo "candidate tree $(git -C $W rev-parse HEAD^{tree}) parent $(git -C $W rev-parse HEAD^)" >> $SUM
step X_scope bash -c "git diff --stat 97975533 $C; git diff --name-only 97975533 $C"
step H6_perf_grader_self_test python3 -I scripts/grade-vfs-perf.py --self-test
for t in x86_64 aarch64 riscv64; do
  case $t in x86_64|aarch64) TW=2400;; riscv64) TW=4800;; esac
  step N_nc-sync-router_strict_smp2_$t $STRICT TIMEOUT_SECS=$TW LOGDIR=$O/N_nc-sync-router_$t scripts/qemu-vfs-perf-smoke.sh $t 2 nc-sync-router
done
echo "vs1 qual $RUN done $(date -u +%FT%TZ)" >> $SUM
