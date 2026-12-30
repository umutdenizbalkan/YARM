#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
# repeat_step.sh CANDIDATE QROOT : AArch64 `vm-shared2` once more, when ALL_DONE is written. See PREDECLARATION-2.md. Output: QROOT/out2
set -u
CAND=$1; Q=$2; T=$(cd "$(dirname "$0")" && pwd); A=aarch64; O=$Q/out2/$A/vm-shared2; TREE=$Q/tree-$A-repeat; S=$Q/out2/summary.txt
[ -e "$Q/out2" ] || [ -e "$TREE" ] && { echo exists; exit 1; }
until [ -e "$Q/out/all-done.txt" ]; do sleep 5; done
mkdir -p "$O"; git -C "${REPO:-/home/user/YARM}" worktree add -q --detach "$TREE" "$CAND" && cd "$TREE" || exit 1; unset CARGO_TARGET_DIR
kills(){ dmesg | grep -c 'Killed process'; }; k0=$(kills); t=$(date +%s)
echo "SOURCE arch=$A head=$(git rev-parse HEAD) dirty=$(git status --porcelain | wc -l) start=$(date -u +%FT%TZ)" >"$S"
QEMU_SMOKE_STRICT=1 LOGDIR=$O TIMEOUT_SECS=600 scripts/qemu-vm-shared2-witness-smoke.sh $A 2 >"$O.runner" 2>&1; rc=$?; mv "$O.runner" "$O/runner.txt"
sha256sum build-$A/*.elf build-$A/*.bin build-$A/*.cpio >"$O/sha256.txt"
l=$(python3 -I "$T/lines.py" collect "$O")
echo "STEP arch=$A name=vm-shared2 rc=$rc secs=$(( $(date +%s)-t )) killed_for_memory=$(( $(kills)-k0 )) $l :: $(tail -1 "$O/runner.txt")" >>"$S"
echo "RECORDS_LOST $(grep -ac PRINTK_RECORDS_LOST "$O/boot.log")" >>"$S"; echo "ARCH_DONE arch=$A dirty=$(git status --porcelain | wc -l) end=$(date -u +%FT%TZ)" >>"$S"
