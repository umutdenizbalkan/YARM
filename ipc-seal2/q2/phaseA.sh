#!/usr/bin/env bash
# IPC-SEAL2 Q2 phase A: the cheap gates and the controls, once, on clean detached candidate worktrees.
# usage: phaseA.sh <repo> <candidate> <workdir> <outdir>
set -u; REPO=$1 C=$2 W=$3 OUT=$4; HERE=$(cd "$(dirname "$0")" && pwd); E=$HERE/..
mkdir -p "$W" "$OUT/nc"; : >"$OUT/STATUS"; export RUST_MIN_STACK=67108864; unset CARGO_TARGET_DIR
for w in A NC; do [ -d "$W/$w" ] || git -C "$REPO" worktree add -q --detach "$W/$w" "$C"; git -C "$W/$w" checkout -q --detach "$C"; done
step() { local n=$1 s rc; shift; s=$(date +%s); (cd "$W/A" && "$@") >"$OUT/$n.log" 2>&1; rc=$?
  echo "$n rc=$rc secs=$(($(date +%s)-s)) head=$(git -C "$W/A" rev-parse --short=12 HEAD) porcelain=$(git -C "$W/A" status --porcelain | wc -l)" >>"$OUT/STATUS"; }
V="python3 -I scripts/ci/verified-tests.py"
step A1_suite $V suite --package yarm --ignored-list scripts/ci/ignored-tests.txt
step A2_suite_posix $V suite --package yarm --features posix-compat --ignored-list scripts/ci/ignored-tests.txt
step A3_control_plane $V suite --package yarm-control-plane-servers --target lib
( step A4_d2_self_test bash -c 'python3 -I scripts/check-d2-publish-race.py --self-test scripts/fixtures/d2-publish-race/*.txt' ) &
( for g in check-current-contracts check-contract-doc-enforcement check-kernel-arch-boundary check-service-arch-boundary check-service-domain-ownership check-tid-allocation-policy check-proc-vfs-codec-freeze; do step A5_$g bash scripts/$g.sh; done ) &
( step A6_fmt cargo fmt --all -- --check
  for g in grade-vfs-perf grade-vfs-ring grade-vfs-fd-witness grade-vfs-lifetime-witness grade-ipc-lease1-witness lib/ipc-seal-summary; do step A7_$(basename $g) python3 -I scripts/$g.py --self-test; done
  step A7_seal2_scan python3 -I "$E/tools/seal2_scan.py" --self-test ) &
wait
# Focused selection, read from the verified suite: every needle must select tests, all ok.
for t in ipc_lease1::seal2:: direct_ipc_seal:: direct_ack_store:: direct_ack_census:: direct_ipc_counters:: ipc_lease1::account1:: ipc_lease1:: u6 blocking_send ipccall_direct ipcreply_direct quiescent; do
  echo "$t ok=$(grep -aE "^test .*$t.* \.\.\. ok" "$OUT/A1_suite.log" | wc -l) notok=$(grep -aE "^test .*$t.* \.\.\. (FAILED|ignored)" "$OUT/A1_suite.log" | wc -l)"
done >"$OUT/A8_focused.txt"
# Controls: the mutation compiles, its named test runs alone and fails, with the intended text.
python3 -I "$E/nc/make.py" --list | while IFS=$'\t' read -r n kind test text; do
  git -C "$W/NC" checkout -q -- .
  python3 -I "$E/nc/make.py" "$W/NC" "$n" || { echo "$n verdict=APPLY_FAILED"; continue; }
  git -C "$W/NC" diff >"$OUT/nc/$n.patch"
  (cd "$W/NC" && cargo test --lib -- --exact "$test") >"$OUT/nc/$n.log" 2>&1
  p=$(sed -n '/panicked at/,/note: run with/p' "$OUT/nc/$n.log")
  if grep -q '^test result: FAILED. 0 passed; 1 failed' "$OUT/nc/$n.log" && grep -qF -- "$text" <<<"$p"; then v=DETECTED; else v=NOT_DETECTED; fi
  sed -i '/^warning/,/^$/d' "$OUT/nc/$n.log"; tail -n 40 "$OUT/nc/$n.log" >"$OUT/nc/$n.tail" && mv "$OUT/nc/$n.tail" "$OUT/nc/$n.log"
  echo "$n kind=$kind verdict=$v test=$test"
done >"$OUT/NC_STATUS"
git -C "$W/NC" checkout -q -- .
echo DONE >>"$OUT/STATUS"
