#!/bin/bash
# suite.sh TREE OUT : guards, then the whole yarm suite
cd $1; mkdir -p $2; rm -f $2/guards.txt
for g in check-contract-doc-enforcement.sh check-current-contracts.sh check-roadmap-readiness.sh check-ci-workflow-enforcement.sh check-kernel-arch-boundary.sh check-service-arch-boundary.sh check-service-domain-ownership.sh check-tid-allocation-policy.sh; do
  scripts/$g >$2/$g.txt 2>&1; echo "GUARD $g rc=$?" >>$2/guards.txt; done
CARGO_TARGET_DIR=/home/user/build/vc1/hosted-suite python3 -I scripts/ci/verified-tests.py suite --package yarm --ignored-list scripts/ci/ignored-tests.txt >$2/suite.txt 2>&1; echo "SUITE rc=$?" >>$2/guards.txt
