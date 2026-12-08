#!/usr/bin/env bash
# VFS-RING1 dev boots: one at a time, each logged; nothing is rerun in place.
set -u
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
W=$S/vr1-dev
TAG=${TAG:?tag}
cd $W
for spec in "$@"; do
  arch=${spec%%:*}; prof=${spec#*:}
  name=$TAG-$arch-$prof
  t0=$SECONDS
  env -u CARGO_TARGET_DIR QEMU_SMOKE_STRICT=1 TIMEOUT_SECS=2400 LOGDIR=$S/vr1-runs/$name \
    scripts/qemu-vfs-perf-smoke.sh $arch 2 $prof > $S/vr1-runs/$name.out 2>&1
  echo "$name rc=$? secs=$((SECONDS - t0)) $(tail -1 $S/vr1-runs/$name.out)"
done
echo DEVSEQ_DONE
