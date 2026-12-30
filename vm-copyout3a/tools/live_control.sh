#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
# live_control.sh ARCH CANDIDATE TREE PATCH OUT SECS : the parked-delivery witness on a kernel with one change taken back.
# Passes only if the boot is graded and refused by the rule PARK.
A=$1; C=$2; T=$3; P=$4; O=$5; mkdir -p $O; [ -e $T ] && { echo "$T exists"; exit 1; }
git -C ${REPO:-/home/user/YARM} worktree add -q --detach $T $C && cd $T && git apply $P && git diff > $O/applied.patch || exit 1
unset CARGO_TARGET_DIR; LOGDIR=$O TIMEOUT_SECS=$6 scripts/qemu-vm-copyout3-witness-smoke.sh $A 2 > $O/smoke.txt 2>&1; rc=$?
g=$(grep -a '^VM_COPYOUT3_GRADE' $O/grade.txt | tail -1); grep -a 'fail] PARK' $O/grade.txt | head -3 | cut -c1-300
echo "LIVE_CONTROL patch=$(basename $P .patch) arch=$A smoke_rc=$rc :: $g"; [ $rc != 0 ] && [[ $g == *"result=fail"*PARK* ]]
