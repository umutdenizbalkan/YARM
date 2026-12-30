#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
# qualify_arch.sh ARCH CANDIDATE QROOT [boots|settle] : one port's qualification boots, in a fresh worktree and a
# fresh build directory. Every step runs once; a failure is recorded and the next step still runs.
set -u
T=$(cd "$(dirname "$0")" && pwd)
ARCH=$1; CAND=$2; Q=$3; PART=${4:-boots}; TREE=$Q/tree-$ARCH-$PART; OUT=$Q/out/$ARCH
[ -e "$TREE" ] && { echo "tree exists: $TREE"; exit 1; }
mkdir -p "$OUT"; S=$Q/out/summary-$ARCH-$PART.txt
git -C "${REPO:-/home/user/YARM}" worktree add -q --detach "$TREE" "$CAND" || exit 1
cd "$TREE" || exit 1; unset CARGO_TARGET_DIR   # each tree builds in its own target/, where the IPC witnesses look
kills(){ dmesg | grep -c 'Killed process'; }
step(){ local n=$1; shift; mkdir -p "$OUT/$n"; local t=$(date +%s) k0=$(kills)
  "$@" >"$OUT/$n.runner" 2>&1; local rc=$?; mkdir -p "$OUT/$n"; mv "$OUT/$n.runner" "$OUT/$n/runner.txt"   # a script may empty its LOGDIR
  local lines=$(python3 -I "$T/lines.py" collect "$OUT/$n")
  echo "STEP arch=$ARCH name=$n rc=$rc secs=$(( $(date +%s)-t )) killed_for_memory=$(( $(kills)-k0 )) $lines :: $(grep -a . "$OUT/$n/runner.txt" | tail -1 | cut -c1-200)" >>"$S"; }
echo "SOURCE arch=$ARCH head=$(git rev-parse HEAD) dirty=$(git status --porcelain | wc -l) start=$(date -u +%FT%TZ)" >"$S"
B=build-$ARCH
keep(){ mkdir -p "$OUT/$1"; sha256sum $B/*.elf $B/*.bin $B/*.cpio >"$OUT/$1/sha256.txt" 2>/dev/null; }
if [ "$PART" = settle ]; then   # logs of 0.3 GB, read several times over: with 9 GB free, x86_64 and AArch64 in turn
  [ "$ARCH" = riscv64 ] || { exec 9>"$Q/settle.lock"; flock 9; }
  for _ in $(seq 180); do [ "$(awk '/MemAvailable/{print int($2/1048576)}' /proc/meminfo)" -ge 9 ] && break; sleep 10; done
  awk '/MemAvailable/{print "MEMORY free_gb=" int($2/1048576)}' /proc/meminfo >>"$S"
  step settle env LOGDIR="$OUT/settle" TIMEOUT_SECS=4500 scripts/qemu-vfs-perf-smoke.sh $ARCH 2 sync-settle; keep settle
  gzip -9n "$OUT/settle/core-smoke.log"; rm -f "$OUT"/settle/smoke.log "$OUT"/settle/*norm.log   # copies of boot.log
else
step build-default scripts/build-qemu-$ARCH-artifacts.sh; keep build-default
if [ "$ARCH" = x86_64 ]; then
  step core-smp1 env QEMU_SMP=1 LOGFILE="$OUT/core-smp1/boot.log" scripts/qemu-x86_64-core-smoke.sh
fi
if [ "$ARCH" != riscv64 ]; then
  step optional-fs env QEMU_SMOKE_STRICT=1 TIMEOUT_SECS=120 LOGFILE="$OUT/optional-fs/boot.log" scripts/qemu-$ARCH-optional-fs-smoke.sh
fi
step vm-shared2 env QEMU_SMOKE_STRICT=1 LOGDIR="$OUT/vm-shared2" TIMEOUT_SECS=600 scripts/qemu-vm-shared2-witness-smoke.sh $ARCH 2; keep vm-shared2
if [ "$ARCH" = x86_64 ]; then   # the same images, with the third thread's CPU
  step vm-shared2-smp3 env SKIP_BUILD=1 QEMU_SMOKE_STRICT=1 LOGDIR="$OUT/vm-shared2-smp3" TIMEOUT_SECS=600 scripts/qemu-vm-shared2-witness-smoke.sh $ARCH 3; keep vm-shared2-smp3
fi
step vm-copyout3 env QEMU_SMOKE_STRICT=1 LOGDIR="$OUT/vm-copyout3" TIMEOUT_SECS=600 scripts/qemu-vm-copyout3-witness-smoke.sh $ARCH 2; keep vm-copyout3
step queued-cap env LOGDIR="$OUT/queued-cap" scripts/qemu-ipc-residual1-queued-cap-witness-smoke.sh $ARCH; keep queued-cap
step park env LOGDIR="$OUT/park" scripts/qemu-ipc-residual2-park-witness-smoke.sh $ARCH; keep park
if [ "$ARCH" = x86_64 ]; then
  step lease1 env LOGDIR="$OUT/lease1" scripts/qemu-ipc-lease1-witness-smoke.sh $ARCH 2; keep lease1
fi
if [ "$ARCH" = riscv64 ]; then
  step d2-settle env LOGDIR="$OUT/d2-settle" scripts/qemu-riscv64-d2-settle-witness-smoke.sh; keep d2-settle
fi
step ring-quiet env LOGDIR="$OUT/ring-quiet" scripts/qemu-vfs-perf-smoke.sh $ARCH 2 ring-quiet; keep ring-quiet
if [ "$ARCH" = x86_64 ]; then
  step storage env QEMU_SMOKE_STRICT=1 LOGDIR="$OUT/storage" scripts/qemu-storage-transport-witness-smoke.sh $ARCH 2; keep storage
fi
step sched-lock1 env ARCH=$ARCH SMP=2 LOGDIR="$OUT/sched-lock1" scripts/qemu-sched-lock1-witness-smoke.sh
step displace1 env LOGDIR="$OUT/displace1" scripts/qemu-ipc-displace1-witness-smoke.sh $ARCH; keep displace1
if [ "$ARCH" = x86_64 ]; then   # its own script refuses a counter line whose counts are all zero, on the base too (ATTEMPTS.md)
  cp "$T/rt-x86.sh" scripts/zz-reply-timeout.sh; step reply-timeout env LOGDIR="$OUT/reply-timeout" bash scripts/zz-reply-timeout.sh; rm -f scripts/zz-reply-timeout.sh
else
  step reply-timeout env LOGDIR="$OUT/reply-timeout" scripts/qemu-ipc-reply-timeout-$ARCH-retirement-smoke.sh
fi
step server-dies env LOGDIR="$OUT/server-dies" scripts/qemu-$ARCH-server-dies-smoke.sh
D=$T/../controls
case $ARCH in
 x86_64) step live-control "$T/live_control.sh" $ARCH $CAND "$Q/tree-live-$ARCH" "$D/not_ready_is_an_error.patch" "$OUT/live-control" 180;;
 riscv64) step live-control "$T/live_control.sh" $ARCH $CAND "$Q/tree-live-$ARCH" "$D/inferred_claim.patch" "$OUT/live-control" 150;;
esac
fi
echo "ARCH_DONE arch=$ARCH dirty=$(git status --porcelain | wc -l) end=$(date -u +%FT%TZ)" >>"$S"
