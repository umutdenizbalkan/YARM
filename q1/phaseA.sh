#!/bin/bash
# IPC-ROLLBACK1 Q1 Phase A (hosted) on a clean detached worktree of the candidate.
# Usage: phaseA.sh <candidate-sha> <baseline-sha>
set -u
C=$1; BASE=$2; SP=/tmp/claude-0/s/237139476283/scratchpad; OUT=$SP/rbq-out/A; WT=$SP/q2/wtA
mkdir -p $OUT; : > $OUT/STATUS
cd /home/user/YARM
[[ -d $WT ]] || git worktree add --detach $WT $C >/dev/null 2>&1
cd $WT; git fetch -q origin wip/ipc-rollback1 2>/dev/null; git checkout -q --detach $C; git checkout -q -- .
export CARGO_TARGET_DIR=$SP/q2/targetA
step(){ n=$1; shift; s=$(date +%s); "$@" > $OUT/$n.log 2>&1; rc=$?; echo "$n rc=$rc secs=$(( $(date +%s)-s )) head=$(git rev-parse --short=12 HEAD) porcelain=$(git status --porcelain | wc -l)" >> $OUT/STATUS; }
T1="--test-threads=1"
step A1_lib cargo test -q --lib -- $T1
step A2_rollback1 cargo test -q --lib -- $T1 rollback1_
step A2_lease1_hosted cargo test -q --lib -- $T1 ipc_lease1
step A2_lease1_store cargo test -q --lib -- $T1 direct_ack_store::tests::lease1_
for m in direct_ack_store direct_ack_census direct_ipc_counters direct_eligibility direct_disposition terminal_ownership ipccall_direct reply_direct direct_reply reply_record reply_cap server_death exit_txn server_reply_link lock_order scheduler; do
  step A3_$m cargo test -q --lib -- $T1 $m
done
step A4_integration cargo test -q --tests --no-fail-fast -- $T1
step A4_d2_checker cargo test -q --test d2_publish_race_checker
step A5_d2_self_test bash -c 'python3 -I scripts/check-d2-publish-race.py --self-test scripts/fixtures/d2-publish-race/*.txt'
for g in check-current-contracts check-contract-doc-enforcement check-kernel-arch-boundary check-service-arch-boundary check-service-domain-ownership check-tid-allocation-policy check-proc-vfs-codec-freeze; do
  step A6_$g bash scripts/$g.sh
done
step A6_fmt cargo fmt --all -- --check
step A8_grader_self_test python3 -I scripts/grade-ipc-lease1-witness.py --self-test
step A9_user_rt cargo test -q -p yarm-user-rt --lib
step A9_control_plane cargo test -q -p yarm-control-plane-servers --lib --no-fail-fast
step A9_ipc_abi cargo test -q -p yarm-ipc-abi --lib
step A9_driver_servers cargo test -q -p yarm-driver-servers --lib
step A9_fs_servers cargo test -q -p yarm-fs-servers --lib
step A9_cp_features bash -c 'for f in "" ipc-lease1-witness vfs-perf-witness,nr6-settle-witness; do echo "features=[$f]"; cargo check -q -p yarm-control-plane-servers ${f:+--features $f} || exit 1; done'
# A0 — the three inherited hosted failures, re-run on the clean BASELINE.
BW=$SP/q2/wtBASE; cd $BW && git checkout -q --detach $BASE && git checkout -q -- .
export CARGO_TARGET_DIR=$SP/q2/targetNC
step A0_base_lib_bl5b4 cargo test -q --lib -- $T1 bl5b4_riscv_terminal_fault_service_obligation::the_cell_derives_and_fails_by_name_rather_than_exempting
step A0_base_control_plane cargo test -q -p yarm-control-plane-servers --lib --no-fail-fast -- sup_l5b_crash_test_binary_and_staging_are_test_gated sup_l6b_runtime_handoff_markers_and_guardrails_are_wired
echo DONE >> $OUT/STATUS
