#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
# usage: qualify.sh OUT CANDIDATE_WORKTREE PROBE_WORKTREE CANDIDATE BUILD_ROOT
set -uo pipefail
OUT=$1 CW=$2 PW=$3 CAND=$4 BUILD=$5
BASE=efc8d1c8d386d3dea4fe18e2c3a416798a3cd84d
HERE=$(cd "$(dirname "$0")/.." && pwd)
for d in cand srv probe; do [ ! -e "$BUILD/$d" ] || { echo "build directory $BUILD/$d must not exist"; exit 2; }; done
mkdir -p "$OUT"; export RUST_MIN_STACK=67108864 CARGO_TERM_COLOR=never
[ "$(git -C "$CW" rev-parse HEAD)" = "$CAND" ] && [ -z "$(git -C "$CW" status --porcelain)" ] || { echo "candidate tree"; exit 2; }
[ "$(git -C "$PW" rev-parse HEAD)" = "$BASE" ] && git -C "$PW" diff | cmp -s - "$HERE/probes/probes.patch" || { echo "probe tree"; exit 2; }
step(){ local n=$1 want=$2; shift 2; local t=$SECONDS; "$@" > "$OUT/$n.log" 2>&1; local rc=$?
  echo "STEP $n rc=$rc want=$want seconds=$((SECONDS-t)) $([ $rc = "$want" ] && echo ok || echo FAIL)" >> "$OUT/steps.txt"; }
vt(){ python3 -I scripts/ci/verified-tests.py "$@"; }
names(){ grep -v '^#' "$HERE/scripts/$1"; }
: > "$OUT/steps.txt"
step Q1-doc 0 python3 -I "$HERE/scripts/check-doc.py" "$CW" $BASE "$CAND"
step Q1-control-anchor 1 python3 -I "$HERE/scripts/check-doc.py" "$CW" $BASE "$CAND" --mutate anchor
step Q1-control-scope 1 python3 -I "$HERE/scripts/check-doc.py" "$CW" $BASE "$CAND" --mutate scope
step Q2-model 0 python3 -I "$HERE/model/vm_model.py" "$OUT/model.json"
step Q2-model-again 0 python3 -I "$HERE/model/vm_model.py" "$OUT/model2.json"
step Q2-deterministic 0 cmp "$OUT/model.json" "$OUT/model2.json"
cd "$CW"
step Q3-contract-docs 0 scripts/check-contract-doc-enforcement.sh
step Q3-roadmap 0 scripts/check-roadmap-readiness.sh
( export CARGO_TARGET_DIR=$BUILD/cand
  step Q3-doc-guards 0 vt suite --package yarm --target test:doc_fragmentation_guard --target test:broad_lock_census_guard
  # shellcheck disable=SC2046
  step Q4-doc-readers 0 vt cases --package yarm --target lib $(names tests-doc-readers.txt)
  # shellcheck disable=SC2046
  step Q4-kernel 0 vt cases --package yarm --target lib $(names tests-kernel.txt) ) &
( export CARGO_TARGET_DIR=$BUILD/srv
  step Q4-runtime 0 vt suite --package yarm-user-rt --target test:fork_epoch
  # shellcheck disable=SC2046
  step Q4-ring 0 vt cases --package yarm-fs-servers --target lib $(names tests-ring.txt)
  # shellcheck disable=SC2046
  step Q4-storage 0 vt cases --package yarm-driver-servers --target lib $(names tests-storage.txt) ) &
( cd "$PW"; export CARGO_TARGET_DIR=$BUILD/probe
  # shellcheck disable=SC2046
  step Q5-probes 0 python3 -I "$CW/scripts/ci/verified-tests.py" cases --package yarm --target lib $(names tests-probes.txt)
  step Q5-probe-lines 0 cargo test --lib vms_probe -- --nocapture --test-threads=1 ) &
wait
# Every test binary must come from the tree it is meant to test (attempt 1 ran a copied build).
step Q6-provenance 0 python3 -I "$HERE/scripts/provenance.py" "$CW" "$PW" "$BUILD/cand" "$BUILD/srv" "$BUILD/probe"
step Q6-control-swapped 1 python3 -I "$HERE/scripts/provenance.py" "$PW" "$CW" "$BUILD/cand" "$BUILD/srv" "$BUILD/probe"
echo "SUMMARY steps=$(grep -c ^STEP "$OUT/steps.txt") failed=$(grep -c FAIL "$OUT/steps.txt") seconds=$SECONDS" | tee "$OUT/summary.txt"
grep -h '^VERIFIED_TESTS\|^MODEL\|^DOC_CHECK\|^PROVENANCE' "$OUT"/*.log | tee -a "$OUT/summary.txt"
grep -hao 'VMS_PROBE.*' "$OUT/Q5-probe-lines.log" | tee -a "$OUT/summary.txt"
! grep -q FAIL "$OUT/steps.txt" && [ "$(wc -l < "$OUT/steps.txt")" = 18 ]
