#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
# qualify_hosted.sh CANDIDATE QROOT : guards, the affected crates' suites and the hosted controls, in fresh worktrees and
# build directories, one build at a time. The yarm suites run in CI on the same commit.
set -u
CAND=$1; Q=$2; R=${REPO:-/home/user/YARM}; T=$(cd "$(dirname "$0")" && pwd); O=$Q/out
for d in tree-hosted tree-hctl target-hosted target-hctl; do [ -e "$Q/$d" ] && { echo "$d exists"; exit 1; }; done
mkdir -p "$O/suites" "$O/hosted-controls"
git -C "$R" worktree add -q --detach "$Q/tree-hosted" "$CAND" && git -C "$R" worktree add -q --detach "$Q/tree-hctl" "$CAND" || exit 1
cd "$Q/tree-hosted" || exit 1; export CARGO_TARGET_DIR=$Q/target-hosted CARGO_INCREMENTAL=0
guard(){ local n=$1; shift; "$@" >"$O/guard-$n.txt" 2>&1; echo "GUARD $n rc=$?" >>"$O/guards.txt"; }
for g in check-contract-doc-enforcement check-current-contracts check-roadmap-readiness check-ci-workflow-enforcement check-kernel-arch-boundary check-service-arch-boundary check-service-domain-ownership check-tid-allocation-policy; do guard $g scripts/$g.sh; done
guard park-grader-self-test python3 -I scripts/grade-ipc-residual2-park-witness.py --self-test
guard parked-grader-self-test python3 -I scripts/grade-vm-copyout3-witness.py --self-test
guard d2-checker-self-test python3 -I scripts/check-d2-publish-race.py --self-test scripts/fixtures/d2-publish-race/*
for p in yarm-user-rt:user-rt yarm-ipc-abi:ipc-abi yarm-fs-servers:fs yarm-driver-servers:driver yarm-control-plane-servers:control-plane; do
  I=(); [ "$p" = yarm-fs-servers:fs ] && I=(--ignored-list "$T/fs-ignored.txt")
  python3 -I scripts/ci/verified-tests.py suite --package ${p%%:*} "${I[@]}" >"$O/suites/${p##*:}.txt" 2>&1; echo "SUITE ${p##*:} rc=$?" >>"$O/suites.txt"; done
rm -rf "$Q/target-hosted"
"$T/hosted_control.sh" "$Q/tree-hctl" "$Q/target-hctl" "$O/hosted-controls" none $(cut -d' ' -f1 "$T/../controls/expected.txt")
rm -rf "$Q/target-hctl"
echo "HOSTED_ALL_DONE dirty=$(git status --porcelain | wc -l)/$(git -C "$Q/tree-hctl" status --porcelain | wc -l) $(date -u +%FT%TZ)" >>"$O/guards-done.txt"
