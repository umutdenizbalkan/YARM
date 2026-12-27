#!/usr/bin/env bash
# IPC-SEAL2 Q2 A8, attempt 2: each focused filter's tests, listed from the candidate's own lib binary and
# run by name, one process per test. A filter that selects nothing fails.
# env: FILTERS overrides the list
# usage: phaseA8.sh <worktree at the candidate> <outdir>
set -u; cd "$1" || exit 2; OUT=$2; mkdir -p "$OUT"; export RUST_MIN_STACK=67108864; unset CARGO_TARGET_DIR
BIN=$(cargo test --lib --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json,sys
print([d["executable"] for l in sys.stdin if l.startswith("{") for d in [json.loads(l)] if d.get("executable") and d.get("profile",{}).get("test")][-1])')
bad=0; : >"$OUT/A8_focused.txt"
for t in ${FILTERS:-ipc_lease1::seal2:: direct_ipc_seal:: direct_ack_store:: direct_ack_census:: direct_ipc_counters:: ipc_lease1::account1:: ipc_lease1:: u6 blocking_send ipccall_direct ipcreply_direct quiescent}; do
  mapfile -t names < <("$BIN" --list --format terse "$t" | sed -n 's/: test$//p')
  if (( ${#names[@]} )); then
    r=$(python3 -I scripts/ci/verified-tests.py cases --package yarm --target lib "${names[@]}" 2>&1 | grep '^VERIFIED_TESTS')
  else r="no test selected result=fail"; fi
  [[ "$r" == *" result=ok" ]] || bad=1
  echo "$t $r" >>"$OUT/A8_focused.txt"
done
echo "A8 head=$(git rev-parse HEAD) porcelain=$(git status --porcelain | wc -l) result=$([ $bad = 0 ] && echo ok || echo fail)" | tee -a "$OUT/A8_focused.txt"
