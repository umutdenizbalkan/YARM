#!/usr/bin/env bash
# VFS-RING1 recovery — run one crate's startup-slot tests N times in parallel from a once-built
# test binary; prints one line per failed run and a summary. Usage: PKG TARGET FILTER THREADS N
set -u
pkg=$1 target=$2 filter=$3 threads=$4 n=$5
bin=$(env -u CARGO_TARGET_DIR cargo test -q -p "$pkg" --lib --no-run --message-format=json 2>/dev/null \
  | python3 -I -c "import sys,json; [print(j['executable']) for j in map(json.loads,sys.stdin) if j.get('reason')=='compiler-artifact' and j.get('executable') and j['target']['name']=='$target']" | tail -1)
[[ -x "$bin" ]] || { echo "no test binary for $pkg"; exit 2; }
echo "binary $bin sha256 $(sha256sum "$bin" | cut -c1-64)"
tests=$("$bin" --list "$filter" 2>/dev/null | grep -c ': test$')
echo "filter=$filter tests=$tests threads=$threads runs=$n"
fails=0
for i in $(seq 1 "$n"); do
  out=$("$bin" -q "$filter" --test-threads="$threads" 2>&1) || { fails=$((fails+1)); echo "run $i FAILED: $(printf '%s\n' "$out" | grep -m2 -E 'panicked at|left:' | tr '\n' ' ')"; }
done
echo "SLOT_STRESS pkg=$pkg filter=$filter tests=$tests runs=$n failed=$fails"
(( fails == 0 && tests > 0 ))
