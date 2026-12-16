#!/bin/bash
SP=/tmp/claude-0/s/237139476283/scratchpad; O=$SP/q2-out/C6; cd $SP/q2/wtC6
export CARGO_TARGET_DIR=$SP/q2/targetA
echo "head=$(git rev-parse HEAD) porcelain=$(git status --porcelain | wc -l)" > $O/STATUS
step(){ n=$1; shift; s=$(date +%s); "$@" > $O/$n.log 2>&1; echo "$n rc=$? secs=$(( $(date +%s)-s ))" >> $O/STATUS; }
step A5_d2_self_test bash -c 'python3 -I scripts/check-d2-publish-race.py --self-test scripts/fixtures/d2-publish-race/*.txt'
for g in check-current-contracts check-contract-doc-enforcement check-kernel-arch-boundary check-service-arch-boundary check-service-domain-ownership check-tid-allocation-policy check-proc-vfs-codec-freeze; do step A6_$g bash scripts/$g.sh; done
step A6_fmt cargo fmt --all -- --check
step A8_grader_self_test python3 -I scripts/grade-ipc-lease1-witness.py --self-test
step A2_lease1_hosted cargo test --lib lease1_ -- --test-threads=1
echo DONE >> $O/STATUS
