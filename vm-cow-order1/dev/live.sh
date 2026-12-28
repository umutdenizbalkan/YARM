#!/bin/bash
# live.sh TREE ARCH OUT : dev run of the witness
cd $1; mkdir -p $3; export CARGO_TARGET_DIR=/home/user/build/vc1/live-$2; T0=$(date +%s)
QEMU_SMOKE_STRICT=1 LOGDIR=$3 TIMEOUT_SECS=420 scripts/qemu-vm-shared2-witness-smoke.sh $2 ${SMP:-2} >$3/runner.txt 2>&1; echo "rc=$? secs=$(( $(date +%s)-T0 ))" >$3/done.txt
