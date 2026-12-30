#!/bin/bash
# hosted_control.sh TREE TARGETDIR OUTDIR CONTROL...  : apply each patch and run the tests that controls/expected.txt names for it,
# each in its own process. "none" runs the whole of the related test modules on the unpatched tree.
set -u
TREE=$1; export CARGO_TARGET_DIR=$2; OUT=$3; shift 3; P=$(cd "$(dirname "$0")/../controls" && pwd); mkdir -p "$OUT"; cd "$TREE" || exit 1
export RUST_MIN_STACK=33554432
for c in "$@"; do
  git diff --quiet || { echo "tree not clean before $c"; exit 1; }
  if [ "$c" = none ]; then W="${ONLY:-recv_copyout_tests cow_order_tests cow_lifetime_tests clock_copyout_tests direct_request_txn direct_reply_txn}"
  else git apply "$P/$c.patch" || { echo "$c does not apply"; exit 1; }; W=$(sed -n "s/^$c //p" "$P/expected.txt"); fi
  cargo test -p yarm --lib --no-run >"$OUT/$c.build.log" 2>&1; b=$?
  B=$(grep -a 'Executable' "$OUT/$c.build.log" | sed 's/.*(\(.*\))/\1/'); i=0
  if [ $b = 0 ]; then for w in $W; do i=$((i+1)); ( timeout 600 "$B" "$w" --test-threads=${THREADS:-2} >"$OUT/$c.$i.log" 2>&1; echo "RC=$?" >>"$OUT/$c.$i.log" ) & done; wait; fi
  git checkout -q -- .
  for n in $(seq $i); do l=$OUT/$c.$n.log
    echo "HOSTED control=$c part=$n $(tail -n 1 "$l") $(grep -a '^test result' "$l" | tail -n 1) :: $(grep -a '^test .*\.\.\. FAILED' "$l" | awk '{print $2}' | sed 's/.*:://' | sort | tr '\n' ' ')" | tee -a "$OUT/summary.txt"; done
  [ $b = 0 ] || echo "HOSTED control=$c build-failed" | tee -a "$OUT/summary.txt"
done
echo HOSTED_DONE >>"$OUT/summary.txt"
