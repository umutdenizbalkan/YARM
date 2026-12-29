#!/bin/bash
# qualify_hosted.sh CANDIDATE QROOT : guards, the affected crates' suites and the hosted controls, in
# fresh worktrees and fresh build directories. The yarm suites run in CI on the same commit.
set -u
CAND=$1; Q=$2; R=${REPO:-/home/user/YARM}; T=$(cd "$(dirname "$0")" && pwd)
for d in tree-hosted tree-hctl tree-hctl2 target-hosted target-hctl target-hctl2; do [ -e "$Q/$d" ] && { echo "$d exists"; exit 1; }; done
mkdir -p "$Q/out/suites" "$Q/out/hosted-controls"
git -C "$R" worktree add -q --detach "$Q/tree-hosted" "$CAND" && git -C "$R" worktree add -q --detach "$Q/tree-hctl" "$CAND" && git -C "$R" worktree add -q --detach "$Q/tree-hctl2" "$CAND" || exit 1
"$T/hosted_control.sh" "$Q/tree-hctl" "$Q/target-hctl" "$Q/out/hosted-controls" none inferred_claim claim_not_returned no_wake_on_give_back deadline_takes_a_claimed_receive outputs_apart shared_page_refused record_not_asked &
cd "$Q/tree-hosted" || exit 1
for g in check-contract-doc-enforcement.sh check-current-contracts.sh check-roadmap-readiness.sh check-ci-workflow-enforcement.sh check-kernel-arch-boundary.sh check-service-arch-boundary.sh check-service-domain-ownership.sh check-tid-allocation-policy.sh; do
  scripts/$g >"$Q/out/guard.tmp" 2>&1; echo "GUARD $g rc=$?" >>"$Q/out/guards.txt"; done
python3 -I scripts/grade-ipc-residual2-park-witness.py --self-test >"$Q/out/park-self-test.txt" 2>&1; echo "GUARD park-grader-self-test rc=$?" >>"$Q/out/guards.txt"
python3 -I scripts/grade-vm-copyout3-witness.py --self-test >"$Q/out/parked-self-test.txt" 2>&1; echo "GUARD parked-grader-self-test rc=$?" >>"$Q/out/guards.txt"
python3 -I scripts/check-d2-publish-race.py --self-test scripts/fixtures/d2-publish-race/* >"$Q/out/guard.tmp" 2>&1; echo "GUARD check-d2-publish-race rc=$?" >>"$Q/out/guards.txt"
export CARGO_TARGET_DIR=$Q/target-hosted
for p in yarm-user-rt:user-rt yarm-ipc-abi:ipc-abi yarm-fs-servers:fs yarm-driver-servers:driver; do
  I=(); [ "$p" = yarm-fs-servers:fs ] && I=(--ignored-list "$T/fs-ignored.txt")
  python3 -I scripts/ci/verified-tests.py suite --package ${p%%:*} "${I[@]}" >"$Q/out/suites/${p##*:}.txt" 2>&1; echo "SUITE ${p##*:} rc=$?" >>"$Q/out/suites.txt"; done
wait; rm -rf "$Q/target-hosted" "$Q/target-hctl"   # build output is kept in memory: one set at a time
"$T/hosted_control.sh" "$Q/tree-hctl2" "$Q/target-hctl2" "$Q/out/hosted-controls-2" no_slot_rule unanswered_ignored not_ready_is_an_error resident_root_trusted live_frame_wins capability_first read_ends_the_thread completed_without_the_deadline fork_too_late
wait
echo "HOSTED_ALL_DONE dirty=$(git status --porcelain | wc -l)/$(git -C "$Q/tree-hctl" status --porcelain | wc -l) $(date -u +%FT%TZ)" >>"$Q/out/guards-done.txt"
