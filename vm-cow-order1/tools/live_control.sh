#!/bin/bash
# live_control.sh TREE TARGETDIR OUTDIR ARCH CONTROL:RULE... : apply each patch, build the strict
# witness image, boot, grade; the runner passes only if the grader fails RULE. "none:" is the clean image.
set -u
TREE=$1; export CARGO_TARGET_DIR=$2; OUT=$3; ARCH=$4; shift 4; P=$(cd "$(dirname "$0")/../controls" && pwd); mkdir -p "$OUT"; cd "$TREE"
for spec in "$@"; do
  c=${spec%%:*}; rule=${spec#*:}; L="$OUT/$ARCH-smp${SMP:-2}-$c"; mkdir -p "$L"
  git diff --quiet || { echo "tree not clean before $c"; exit 1; }
  [ "$c" = none ] || git apply "$P/$c.patch" || { echo "$c does not apply"; exit 1; }
  { git rev-parse HEAD; git diff | sha256sum; } >"$L/source.txt"
  t0=$(date +%s)
  QEMU_SMOKE_STRICT=${STRICT:-1} EXPECT_RULE=$rule LOGDIR=$L TIMEOUT_SECS=${T:-420} scripts/qemu-vm-shared2-witness-smoke.sh "$ARCH" "${SMP:-2}" >"$L/runner.txt" 2>&1; rc=$?
  git checkout -q -- .
  echo "LIVE arch=$ARCH control=$c rule=${rule:-none} rc=$rc secs=$(( $(date +%s)-t0 )) $(grep -a -o 'rules_failed=.*' "$L/runner.txt" | head -1) $(tail -1 "$L/runner.txt" | grep -o 'result=.*')" | tee -a "$OUT/summary.txt"
done
echo "LIVE_DONE $ARCH" >>"$OUT/summary.txt"
