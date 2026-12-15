#!/usr/bin/env bash
# RISCV-CENSUS2 Q1 runner: steps 1-5 of Q1-PREDECLARATION.md; raw output in $Q.
set -uo pipefail
SP=/tmp/claude-0/s/237139476283/scratchpad; Q=$SP/rc2-q1; CAND=a8221de
cd $SP/rc2 || exit 9
[ "$(git rev-parse --short=7 HEAD)" = "$CAND" ] && git diff --quiet HEAD || { echo "Q1_ABORT tree is not $CAND"; exit 9; }
echo "Q1_START $(date -u +%FT%TZ) head=$(git rev-parse HEAD)"
CARGO_TARGET_DIR=$SP/rc2-target cargo test -q --test riscv_split_census >$Q/step1-cargo.txt 2>&1; echo "STEP1 rc=$? $(grep -E '^test result' $Q/step1-cargo.txt)"
python3 -I scripts/riscv64-workload-obligations.py --self-test >$Q/step2-selftest.txt 2>&1; echo "STEP2 rc=$? $(tail -1 $Q/step2-selftest.txt)"
{
  bash -n scripts/qemu-riscv64-core-smoke.sh && echo "bash-n smoke ok"
  bash -n scripts/riscv64-census-replay.sh && echo "bash-n replay ok"
  python3 -m py_compile scripts/riscv64_census.py scripts/riscv64-workload-obligations.py && echo "py_compile ok"
  rustfmt --edition 2024 --check tests/riscv_split_census.rs && echo "rustfmt ok"
  echo "--- changed files"; git diff --name-only abe8963 $CAND
  bad=$(git diff --name-only abe8963 $CAND | grep -v -x -E 'scripts/riscv64_census\.py|scripts/riscv64-census-replay\.sh|scripts/riscv64-workload-obligations\.py|scripts/qemu-riscv64-core-smoke\.sh|scripts/fixtures/riscv-workload/(storage-transport-witness|vfs-perf-witness|vfs-perf-settle-witness|vfs-perf-refuse-control)\.txt|tests/riscv_split_census\.rs')
  [ -z "$bad" ] && echo "guard scope ok" || echo "guard scope FAIL: $bad"
  for f in storage-transport-witness vfs-perf-witness vfs-perf-settle-witness vfs-perf-refuse-control; do
    python3 -I - <(git show abe8963:scripts/fixtures/riscv-workload/$f.txt) <(git show $CAND:scripts/fixtures/riscv-workload/$f.txt) $f <<'PY'
import sys
old = open(sys.argv[1]).read().splitlines(); new = open(sys.argv[2]).read().splitlines()
it = iter(new); ok = all(any(l == m for m in it) for l in old)
print(f"fixture {sys.argv[3]} old={len(old)} new={len(new)} subsequence={'ok' if ok else 'FAIL'}")
PY
  done
} >$Q/step3-guards.txt 2>&1; echo "STEP3 $(grep -c -E 'ok$' $Q/step3-guards.txt) ok-lines, FAIL-lines=$(grep -c FAIL $Q/step3-guards.txt)"
rm -rf $SP/rc2-q1/tree && mkdir -p $SP/rc2-q1/tree && git archive $CAND scripts | tar -x -C $SP/rc2-q1/tree
cd /home/user/YARM && TMPDIR=$SP GITDIR=/home/user/YARM $SP/rc2-q1/tree/scripts/riscv64-census-replay.sh -j 4 $SP/rc2-q1/tree $SP/rc2-ev/riscv-census2/JOBS.txt $SP/rc2-q1/replay >$Q/step5-replay.log 2>&1
echo "STEP5 rc=$? $(tail -1 $Q/step5-replay.log)"
echo "Q1_DONE $(date -u +%FT%TZ)"
