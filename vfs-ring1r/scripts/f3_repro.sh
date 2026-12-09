#!/usr/bin/env bash
# VFS-RING1 recovery — the predeclared pre-fix reproduction of finding F3 at c960698e: the AArch64
# sync-settle witness, strict SMP2, TIMEOUT_SECS=5400, at most 3 attempts, stopping at the first
# recurrence. Each attempt's logs and disposition are committed and pushed to the evidence branch as
# soon as it finishes. One attempt at a time, alone on the host.
set -u
S=/tmp/claude-0/s/237139476283/scratchpad
W=$S/vr1r-repro            # a clean detached worktree at c960698e
E=$S/vr1r-ev
T=$E/vfs-ring1r/scripts
DST=$E/vfs-ring1r/evidence/repro-f3
mkdir -p $DST
[[ "$(git -C $W rev-parse HEAD)" == c960698e* ]] || { echo "worktree not at c960698e"; exit 1; }
for n in 1 2 3; do
  LOG=$S/repro-f3/attempt$n
  rm -rf $LOG; mkdir -p $LOG
  t0=$(date -u +%FT%TZ); s0=$SECONDS
  ( cd $W && env -u CARGO_TARGET_DIR QEMU_SMOKE_STRICT=1 TIMEOUT_SECS=5400 LOGDIR=$LOG \
      scripts/qemu-vfs-perf-smoke.sh aarch64 2 sync-settle ) > $LOG/runner.out 2>&1
  rc=$?
  verdict=$(python3 -I $T/f3_lost_delivery_check.py $LOG/boot.log)
  phases=$(grep -a -c 'VP1_PHASE_END' $LOG/boot.log 2>/dev/null)
  find $LOG -type f -size +1M ! -name '*.gz' -exec xz -6 -T2 {} \;
  mkdir -p $DST/attempt$n
  for f in $LOG/*; do
    if (( $(stat -c %s "$f") > 95*1024*1024 )); then split -b 90m -d "$f" "$DST/attempt$n/$(basename "$f").part-"; sha256sum "$f" > "$DST/attempt$n/$(basename "$f").sha256"
    else cp -p "$f" $DST/attempt$n/; fi
  done
  cat > $DST/attempt$n/DISPOSITION.txt <<EOT
attempt=$n commit=$(git -C $W rev-parse HEAD) started=$t0 secs=$((SECONDS - s0)) smoke_rc=$rc vp1_phases_ended=$phases
$verdict
EOT
  git -C $E add -A vfs-ring1r/evidence/repro-f3
  git -C $E -c user.name=Claude -c user.email=noreply@anthropic.com commit -q -m "VFS-RING1 recovery: F3 reproduction attempt $n ($verdict)

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>
Claude-Session: https://claude.ai/code/session_01QLpmtT4bLN2gX3DCKAXYp8"
  for i in 1 2 3 4; do git -C $E push -q origin wip/vfs-ring1r-evidence && break; sleep $((2**i)); done
  echo "attempt $n: rc=$rc $verdict pushed_head=$(git -C $E rev-parse --short HEAD)"
  case "$verdict" in *result=recurred*) break;; esac
done
