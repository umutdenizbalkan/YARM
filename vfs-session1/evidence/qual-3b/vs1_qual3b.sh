#!/usr/bin/env bash
# VFS-SESSION1 qual-3b: the targeted qualification of 3l (candidate C) on top of qual-3/qual-3r1
# (candidate b1e2aa3e). 3l changes only init's fd witness (feature vfs-fd-witness), so qual-3b:
#   - shows the diff b1e2aa3e..C is exactly that file (X_scope_3l);
#   - reruns the hosted checks that compile or grade it;
#   - boots W_fd (strict, SMP2) on all three ports at C;
#   - rebuilds at C every other image qual-3/qual-3r1 booted and requires it byte-identical to the
#     hashes those boots recorded (I_identity, vs1_identity.sh).
# Same conventions as vs1_qual.sh: one step at a time, logs kept, nothing rerun in place.
set -u
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
C=${C:?candidate}
RUN=${RUN:-qual-3b}
FROM=${FROM:-X}
O=$S/vs1-evidence/$RUN
W=$S/vs1-q
SUM=$O/summary.txt
mkdir -p $O
PREV=b1e2aa3e
started=0
skip() { [[ $started == 1 ]] && return 1; [[ "$1" == "$FROM"* ]] && { started=1; return 1; }; return 0; }
squeeze() { find "$O" -mindepth "${1:-2}" -type f -size +5M ! -name '*.gz' -exec gzip -1 {} \; ; return 0; }
step() {
  local name=$1; shift
  skip $name && return 0
  local por; por=$(git -C $W status --porcelain | grep -v '^?? doc/YARM_' | wc -l)
  echo "=== $name [$(git -C $W rev-parse --short=12 HEAD) porcelain=$por]: $* (start $(date -u +%H:%M:%S))" >> $SUM
  local t0=$SECONDS
  ( cd $W && "$@" ) > $O/$name.log 2>&1
  local rc=$?
  echo "$name rc=$rc secs=$((SECONDS - t0)) free=$(df -h /tmp | awk 'NR==2{print $4}')" >> $SUM
  squeeze 2
}
CT="env -u CARGO_TARGET_DIR cargo test -q"
STRICT="env -u CARGO_TARGET_DIR QEMU_SMOKE_STRICT=1"
echo "vs1 $RUN start $(date -u +%FT%TZ) C=$C PREV=$PREV FROM=$FROM runner=$(sha256sum $0 | cut -c1-16)" >> $SUM
git -C $W checkout -q --detach $C || { echo "cannot check out $C" >> $SUM; exit 1; }
[[ "$(git -C $W status --porcelain | grep -v '^?? doc/YARM_' | wc -l)" == 0 ]] || { echo "candidate worktree not clean" >> $SUM; exit 1; }
echo "candidate tree $(git -C $W rev-parse HEAD^{tree}) parent $(git -C $W rev-parse HEAD^)" >> $SUM

step X_scope_3l bash -c "git diff --stat $PREV $C; test \"\$(git diff --name-only $PREV $C)\" = crates/yarm-control-plane-servers/src/control_plane/init/vfs_fd_witness.rs"
step H1_fmt cargo fmt --all -- --check
step H4_check_fd_witness bash -c 'for f in vfs-correct-witness,vfs-fd-witness,vfs-request-trace cap-gen-witness,vfs-correct-witness,vfs-fd-witness,vfs-request-trace; do echo "features=[$f]"; env -u CARGO_TARGET_DIR cargo check -q -p yarm-control-plane-servers --features $f || exit 1; done'
step H6_grader_self_test_fd python3 -I scripts/grade-vfs-fd-witness.py --self-test
step H6_grader_self_test_correct python3 -I scripts/grade-vfs-correct-witness.py --self-test
for t in riscv64 aarch64 x86_64; do
  step W_fd_strict_smp2_$t $STRICT TIMEOUT_SECS=1800 LOGDIR=$O/W_fd_$t scripts/qemu-vfs-fd-witness-smoke.sh $t 2 wide
done
step I_identity bash $O/vs1_identity.sh
echo "vs1 $RUN done $(date -u +%FT%TZ)" >> $SUM
