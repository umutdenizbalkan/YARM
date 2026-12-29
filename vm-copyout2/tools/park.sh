#!/bin/bash
# park.sh TREE OUT : the addendum of PREDECLARATION.md. TREE is clean at the candidate; each port builds into its own directories.
cd "$1" || exit 1; O=$2; [ -e "$O" ] && exit 9; mkdir -p "$O"
echo "SOURCE head=$(git rev-parse HEAD) dirty=$(git status --porcelain | wc -l) start=$(date -u +%FT%TZ)" >"$O/summary.txt"
one(){ local a=$1; mkdir -p "$O/$a"; LOGDIR=$O/$a scripts/qemu-ipc-residual2-park-witness-smoke.sh "$a" >"$O/$a/runner.txt" 2>&1; local rc=$?
  echo "PARK arch=$a rc=$rc after_commit=$(grep -a -c 'IPC_RECV_V2_SENDER_WAKE_ORDER_OK .*phase=after_commit' "$O/$a/boot.log") before_writeback=$(grep -a -c 'IPC_RECV_V2_SENDER_WAKE_ORDER_OK .*phase=before_writeback' "$O/$a/boot.log") :: $(grep -a . "$O/$a/runner.txt" | tail -n 1 | cut -c1-200)" >>"$O/summary.txt"; }
for a in x86_64 aarch64 riscv64; do one $a & done; wait; echo "PARK_DONE dirty=$(git status --porcelain | wc -l) $(date -u +%FT%TZ)" >>"$O/summary.txt"
