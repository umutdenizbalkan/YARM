#!/usr/bin/env bash
# Run a libtest binary's whole suite as N processes, each --test-threads=1 (the direct-ack stores and
# dispatch cells are process-global, so processes isolate exactly as a serial run does).
# usage: shard_lib.sh <worktree> <outdir> <shards> [filter]
set -uo pipefail
WT=$1; OUT=$2; N=${3:-4}; FILTER=${4:-}
mkdir -p "$OUT"; cd "$WT" || exit 2
BIN=$(cargo test --lib --no-run --message-format=json 2>"$OUT/build.log" | python3 -c '
import json,sys
b=None
for l in sys.stdin:
    try: d=json.loads(l)
    except ValueError: continue
    if d.get("executable") and d.get("profile",{}).get("test"): b=d["executable"]
print(b or "")')
[ -x "$BIN" ] || { echo "no test binary"; tail -20 "$OUT/build.log"; exit 2; }
export RUST_MIN_STACK=16777216 CARGO_MANIFEST_DIR="$WT"
"$BIN" --list --format terse $FILTER 2>/dev/null | sed -n 's/: test$//p' >"$OUT/all.txt"
total=$(wc -l <"$OUT/all.txt"); [ "$total" -gt 0 ] || { echo "ZERO tests selected"; exit 2; }
C=$((N*6)); [ "$C" -le "$total" ] || C=1            # chunks; N workers take them in turn
for i in $(seq 0 $((C-1))); do awk -v n="$C" -v i="$i" 'NR%n==i' "$OUT/all.txt" >"$OUT/shard$i.txt"; done
export BIN OUT
seq 0 $((C-1)) | xargs -P "$N" -I{} bash -c 'xargs -a "$OUT/shard{}.txt" -d "\n" -s 2000000 -n 100000 "$BIN" --test-threads=1 --exact >"$OUT/shard{}.log" 2>&1; echo $? >"$OUT/shard{}.rc"'
cat "$OUT"/shard*.log | grep -aE '^test .* \.\.\. ' >"$OUT/results.txt" || true
cat "$OUT"/shard*.log | grep -aE '^test result' >"$OUT/summaries.txt"
python3 - "$OUT" "$total" <<'P'
import re,sys
s=open(sys.argv[1]+'/summaries.txt').read(); t=int(sys.argv[2])
g=lambda k:sum(map(int,re.findall(r'(\d+) '+k,s)))
p,f,i=g('passed'),g('failed'),g('ignored')
import glob
names=set()
for x in glob.glob(sys.argv[1]+'/shard*.log'):
    b=open(x,errors='replace').read()
    for m in re.finditer(r'\nfailures:\n((?:    \S+\n)+)',b): names|={l.strip() for l in m.group(1).splitlines()}
print(f'selected={t} passed={p} failed={f} ignored={i} accounted={int(p+f+i==t)}')
for n in sorted(names): print('FAILED',n)
P
