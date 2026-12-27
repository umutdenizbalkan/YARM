#!/usr/bin/env bash
# IPC-ACCOUNT1 Q2 phase A: the cheap gates, once, on a clean detached candidate worktree.
# usage: phaseA.sh <repo> <candidate> <baseline> <workdir> <outdir>
set -u; REPO=$1 C=$2 BASE=$3 W=$4 OUT=$5; HERE=$(cd "$(dirname "$0")" && pwd); TOOLS=$HERE/../tools
mkdir -p "$W" "$OUT"; : >"$OUT/STATUS"; export RUST_MIN_STACK=16777216
wt() { [ -d "$W/$1" ] || git -C "$REPO" worktree add -q --detach "$W/$1" "$2"; git -C "$W/$1" checkout -q --detach "$2"; }
wt cand "$C"; wt base "$BASE"
step() { local n=$1 d=$2 s rc; shift 2; s=$(date +%s); (cd "$W/$d" && "$@") >"$OUT/$n.log" 2>&1; rc=$?
  echo "$n rc=$rc secs=$(($(date +%s)-s)) head=$(git -C "$W/$d" rev-parse --short=12 HEAD) porcelain=$(git -C "$W/$d" status --porcelain | wc -l)" >>"$OUT/STATUS"; }
CR="-p yarm-user-rt -p yarm-ipc-abi -p yarm-driver-servers -p yarm-fs-servers -p yarm-control-plane-servers"
step A0_build cand cargo test --no-run --lib --bins --test '*'
step A0_build_crates cand cargo test --no-run --lib $CR
step A1_lib cand bash "$TOOLS/shard_lib.sh" "$W/cand" "$OUT/A1" 4
(
for t in account1_ rollback1 ipc_lease1 direct_ack_store direct_ack_census direct_ipc_counters direct_eligibility direct_disposition terminal_ownership ipccall_direct reply_direct direct_reply reply_record reply_cap server_death server_reply_link lock_order; do
  echo "$t selected=$(grep -c "$t" "$OUT/A1/all.txt") ok=$(grep -aE "^test .*$t.* \.\.\. ok" "$OUT/A1/results.txt" | wc -l) notok=$(grep -aE "^test .*$t.* \.\.\. (FAILED|ignored)" "$OUT/A1/results.txt" | wc -l)"
done ) >"$OUT/A2_focused_counts.txt"
( step A4_integration cand cargo test --bins --test '*' --no-fail-fast -- --test-threads=1 ) &
( step A5_d2_self_test cand bash -c 'python3 -I scripts/check-d2-publish-race.py --self-test scripts/fixtures/d2-publish-race/*.txt'
  for g in check-current-contracts check-contract-doc-enforcement check-kernel-arch-boundary check-service-arch-boundary check-service-domain-ownership check-tid-allocation-policy check-proc-vfs-codec-freeze; do step A6_$g cand bash scripts/$g.sh; done
  step A6_fmt cand cargo fmt --all -- --check
  for g in grade-vfs-perf grade-vfs-fd-witness grade-vfs-correct-witness grade-vfs-lifetime-witness grade-ipc-lease1-witness; do step A8_$g cand python3 -I scripts/$g.py --self-test; done
  step A8_account_scan cand python3 -I "$TOOLS/account_scan.py" --self-test ) &
wait
step A9_crates cand cargo test --lib --no-fail-fast $CR
# the inherited failures, by exact name, on the clean baseline
step A0_base_bl5b4 base cargo test --lib -- --test-threads=1 the_cell_derives_and_fails_by_name_rather_than_exempting
step A0_base_control_plane base cargo test -p yarm-control-plane-servers --lib --no-fail-fast -- sup_l5b_crash_test_binary_and_staging_are_test_gated sup_l6b_runtime_handoff_markers_and_guardrails_are_wired
echo DONE >>"$OUT/STATUS"
