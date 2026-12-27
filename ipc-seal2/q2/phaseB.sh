#!/usr/bin/env bash
# IPC-SEAL2 Q2 phase B: the live matrix. Two lanes run at once, each with its own worktree, and take
# jobs from one queue, longest first. A job runs exactly once, whatever its verdict.
# env: JOBS overrides the queue; DEST the directory under q2/ (default B)
# usage: phaseB.sh <repo> <candidate> <lane worktree> <outdir> <evidence worktree>
set -u; REPO=$1 C=$2 WT=$3 OUT=$4 EV=$5; HERE=$(cd "$(dirname "$0")" && pwd); TOOLS=$HERE/../tools
JOBS=${JOBS:-"T_settle:riscv64 T_settle:x86_64 T_settle:aarch64 P2_verbose:x86_64 Q_quiet:riscv64 W_life:x86_64 Q_quiet:x86_64 Q_quiet:aarch64 SMP1_core:x86_64"}
DEST=${DEST:-B}; unset CARGO_TARGET_DIR
mkdir -p "$OUT/claims"; [ -d "$WT" ] || git -C "$REPO" worktree add -q --detach "$WT" "$C"
cd "$WT" || exit 2; git checkout -q --detach "$C"
for j in $JOBS; do
  p=${j%:*} a=${j#*:} n=${p}_$a; mkdir "$OUT/claims/$n" 2>/dev/null || continue
  D=$OUT/$n; mkdir -p "$D"; s=$(date +%s)
  echo "$n start=$(date -u +%FT%TZ) lane=$(basename "$WT") head=$(git rev-parse HEAD) porcelain=$(git status --porcelain | wc -l)" >"$D/run.txt"
  case $p in
    T_settle)   k=lease;   env QEMU_SMOKE_STRICT=1 LOGDIR="$D" TIMEOUT_SECS=7200 scripts/qemu-vfs-perf-smoke.sh "$a" 2 sync-settle ;;
    P2_verbose) k=lease;   env QEMU_SMOKE_STRICT=1 LOGDIR="$D" TIMEOUT_SECS=7200 scripts/qemu-vfs-perf-smoke.sh "$a" 2 sync-verbose ;;
    Q_quiet)    k=quiet;   env QEMU_SMOKE_STRICT=1 LOGDIR="$D" TIMEOUT_SECS=7200 scripts/qemu-vfs-perf-smoke.sh "$a" 2 sync-quiet ;;
    W_life)     k=refusal; env QEMU_SMOKE_STRICT=1 LOGDIR="$D" TIMEOUT_SECS=600 scripts/qemu-vfs-lifetime-witness-smoke.sh "$a" 2 witness ;;
    SMP1_core)  k=core;    scripts/build-qemu-x86_64-artifacts.sh >"$D/build.log" 2>&1 && env QEMU_SMP=1 LOGFILE="$D/boot.log" SMOKE_LOG="$D/smoke.log" scripts/qemu-x86_64-core-smoke.sh ;;
  esac >"$D/wrapper.log" 2>&1
  rc=$?; secs=$(($(date +%s)-s))
  [ -s "$D/boot.norm.log" ] || tr '\r' '\n' <"$D/boot.log" >"$D/boot.norm.log"
  if [ $k = quiet ]; then
    echo "D2 not applicable: a quiet console prints none of its lines" >"$D/d2.txt"
    python3 -I "$TOOLS/seal2_scan.py" --quiet --json "$D/seal.json" "$D/boot.norm.log" >"$D/seal.txt" 2>&1; arc=$?
  else
    python3 -I scripts/check-d2-publish-race.py "$D/boot.norm.log" >"$D/d2.txt" 2>&1
    python3 -I "$TOOLS/seal2_scan.py" --kind $k --d2 "$D/d2.txt" --json "$D/seal.json" "$D/boot.norm.log" >"$D/seal.txt" 2>&1; arc=$?
  fi
  python3 -I scripts/lib/ipc-seal-summary.py "$D/boot.norm.log" >"$D/summary.txt" 2>&1; src=$?
  # The raw serial log is kept whole; boot.norm.log is `tr '\r' '\n'` of it.
  (cd "$D" && sha256sum boot.log >boot.log.sha256); gzip -9n "$D/boot.log"; rm -f "$D/boot.norm.log" "$D/rootfs-init.bin"
  for f in "$D"/smoke.log "$D"/core-smoke.log "$D"/build.log; do [ -f "$f" ] && { tail -c 20000 "$f" >"${f%.log}.tail.txt"; rm -f "$f"; }; done
  echo "$n wrapper_rc=$rc independent_rc=$arc summary_rc=$src secs=$secs $(tail -1 "$D/seal.txt") $(grep -m1 D2_PUBLISH_RACE_CHECK "$D/d2.txt")" | tee -a "$OUT/STATUS" >>"$D/run.txt"
  ( flock 9; mkdir -p "$EV/ipc-seal2/q2/$DEST"; cp -r "$D" "$OUT/STATUS" "$EV/ipc-seal2/q2/$DEST/"; cd "$EV" && git add -A "ipc-seal2/q2/$DEST" && git commit -qm "IPC-SEAL2 evidence: Q2 $n

Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>
Claude-Session: https://claude.ai/code/session_013nXqPpGyXTJVgd94quwRuz" && for t in 1 2 3 4; do git push -q origin wip/ipc-seal2-evidence && break; sleep $((t*4)); done ) 9>"$OUT/push.lock" >>"$OUT/push.log" 2>&1
done
echo "LANE_DONE $(basename "$WT") $(date -u +%FT%TZ)" >>"$OUT/STATUS"
