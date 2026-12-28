#!/bin/bash
# hosted_control.sh TREE TARGETDIR OUTDIR CONTROL...  : apply each patch, run the private-copy tests (cow_order, cow_lifetime),
# record the failing tests and their assertions. "none" runs the unpatched tree.
set -u
TREE=$1; export CARGO_TARGET_DIR=$2; OUT=$3; shift 3; P=$(cd "$(dirname "$0")/../controls" && pwd); mkdir -p "$OUT"; cd "$TREE"
for c in "$@"; do
  git diff --quiet || { echo "tree not clean before $c"; exit 1; }
  [ "$c" = none ] || git apply "$P/$c.patch" || { echo "$c does not apply"; exit 1; }
  T=(-p yarm --lib -- cow_order_tests cow_lifetime_tests)
  cargo test "${T[@]}" >"$OUT/$c.log" 2>&1; rc=$?
  git checkout -q -- .
  echo "HOSTED control=$c rc=$rc $(grep -a '^test result' "$OUT/$c.log" | tail -1) :: $(grep -a '^test .*\.\.\. FAILED' "$OUT/$c.log" | awk '{print $2}' | sed 's/.*:://' | sort | tr '\n' ' ')" | tee -a "$OUT/summary.txt"
done
echo HOSTED_DONE >>"$OUT/summary.txt"
