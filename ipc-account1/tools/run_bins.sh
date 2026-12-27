#!/usr/bin/env bash
# Every bin and integration test binary of the root package, each --test-threads=1, N at a time.
# usage (from the worktree): run_bins.sh <outdir> <N>
set -u; OUT=$1 N=$2; mkdir -p "$OUT"
cargo test --bins --test '*' --no-run --message-format=json 2>"$OUT/build.log" | python3 -c '
import json,sys
for l in sys.stdin:
    try: d=json.loads(l)
    except ValueError: continue
    if d.get("executable") and d.get("profile",{}).get("test"): print(d["executable"])' >"$OUT/bins.txt"
n=$(wc -l <"$OUT/bins.txt"); [ "$n" -gt 0 ] || { echo "ZERO binaries"; exit 2; }
export OUT CARGO_MANIFEST_DIR=$PWD
xargs -a "$OUT/bins.txt" -P "$N" -I{} bash -c 'b=$(basename {}); {} --test-threads=1 >"$OUT/$b.log" 2>&1; echo $? >"$OUT/$b.rc"'
cat "$OUT"/*.log | grep -aE '^test result' | awk -v n="$n" '{p+=$4;f+=$6;i+=$8} END{print "binaries="n" reported="NR" passed="p" failed="f" ignored="i; exit !(NR==n && f==0 && p>0)}'; rc=$?
grep -L '^0$' "$OUT"/*.rc; exit $rc
