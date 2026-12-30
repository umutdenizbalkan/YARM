#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
# [PATCH=file] saturation.sh COMMIT QROOT NAME ARCH... : the live full-run-queue witness, one port after the other, in a tree of its own.
# See PREDECLARATION-3.md. Output: QROOT/NAME. It starts when the three boot lanes are done.
set -u
C=$1; Q=$2; N=$3; shift 3; T=$(cd "$(dirname "$0")" && pwd); TREE=$Q/tree-$N; S=$Q/$N/summary.txt
[ -e "$Q/$N" ] || [ -e "$TREE" ] && { echo exists; exit 1; }
until [ "$(cat "$Q"/out/summary-*-boots.txt | grep -c ^ARCH_DONE)" = 3 ]; do sleep 5; done
mkdir -p "$Q/$N"; git -C "${REPO:-/home/user/YARM}" worktree add -q --detach "$TREE" "$C" && cd "$TREE" || exit 1; unset CARGO_TARGET_DIR
[ -z "${PATCH:-}" ] || git apply "$PATCH" || exit 1   # PREDECLARATION-4: the witness itself does not build
kills(){ dmesg | grep -c 'Killed process'; }
echo "SOURCE head=$(git rev-parse HEAD) dirty=$(git status --porcelain | wc -l) start=$(date -u +%FT%TZ)" >"$S"
for A in "$@"; do O=$Q/$N/$A/sched-time; mkdir -p "$O"; k0=$(kills); t=$(date +%s)
  LOGDIR=$O scripts/qemu-sched-time-witness-smoke.sh $A 2 >"$O.runner" 2>&1; rc=$?; mv "$O.runner" "$O/runner.txt"
  l=$(python3 -I "$T/lines.py" collect "$O")
  echo "STEP arch=$A name=sched-time rc=$rc secs=$(( $(date +%s)-t )) killed_for_memory=$(( $(kills)-k0 )) $l lost=$(grep -ac PRINTK_RECORDS_LOST "$O/boot.log") :: $(tail -1 "$O/runner.txt")" >>"$S"; done
echo "DONE dirty=$(git status --porcelain | wc -l) end=$(date -u +%FT%TZ)" >>"$S"
