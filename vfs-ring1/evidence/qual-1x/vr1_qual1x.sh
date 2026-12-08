#!/usr/bin/env bash
# VFS-RING1 qual-1x: supplementary to qual-1/qual-1r1 for H4_crate_user_rt (rc=101, one failure:
# tests::startup_process_manager_caps_require_both_slots). Hosted only; runs after qual-1r1
# has finished, alone on the host. Nothing of qual-1 is rerun in place.
set -u
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
RUN=qual-1x
O=$S/vr1-evidence/$RUN
W=$S/vr1-q
B=$S/vr1-base
N=${N:-20}
T=tests::startup_process_manager_caps_require_both_slots
SUM=$O/summary.txt
mkdir -p $O
echo "vr1 qual $RUN start $(date -u +%FT%TZ) N=$N runner=$(sha256sum $0 | cut -c1-16)" >> $SUM
[[ "$(git -C $W rev-parse --short=8 HEAD)" == f97d5c88 ]] || { echo "candidate worktree not at f97d5c88" >> $SUM; exit 1; }
[[ -d $B ]] || git -C $W worktree add -q --detach $B ecdc4ed9 >> $SUM 2>&1
[[ "$(git -C $B rev-parse --short=8 HEAD)" == ecdc4ed9 ]] || { echo "base worktree not at ecdc4ed9" >> $SUM; exit 1; }
for d in $W $B; do
  [[ "$(git -C $d status --porcelain | grep -v '^?? doc/YARM_' | wc -l)" == 0 ]] || { echo "$d not clean" >> $SUM; exit 1; }
done
step() {
  local name=$1 dir=$2; shift 2
  echo "=== $name [$(git -C $dir rev-parse --short=12 HEAD)]: $* (start $(date -u +%H:%M:%S))" >> $SUM
  local t0=$SECONDS
  ( cd $dir && "$@" ) > $O/$name.log 2>&1
  echo "$name rc=$? secs=$((SECONDS - t0))" >> $SUM
}
CT="env -u CARGO_TARGET_DIR cargo test -q -p yarm-user-rt --lib"
# X1: the whole crate single-threaded at the candidate.
step X1_candidate_user_rt_single $W $CT -- --test-threads=1
# X2 / X3: the whole crate with the default (parallel) harness, N times, at the candidate and at
# the base; each repetition's failing tests are listed.
rep() { local i; for i in $(seq 1 $N); do echo "--- rep $i"; $CT 2>&1 | grep -E '^    [a-z_:]+$|^test result'; done; }
export -f rep; export CT N
step X2_candidate_user_rt_parallel_x$N $W bash -c rep
step X3_base_user_rt_parallel_x$N $B bash -c rep
for f in X2_candidate_user_rt_parallel_x$N X3_base_user_rt_parallel_x$N; do
  echo "$f: reps=$(grep -c '^test result' $O/$f.log) failed_reps=$(grep -c '^test result: FAILED' $O/$f.log) target=$(grep -c "^    $T\$" $O/$f.log) other=$(grep -E '^    [a-z_:]+$' $O/$f.log | grep -vc "^    $T\$")" >> $SUM
done
echo "vr1 qual $RUN done $(date -u +%FT%TZ)" >> $SUM
