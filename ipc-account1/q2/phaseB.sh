#!/usr/bin/env bash
# IPC-ACCOUNT1 Q2 phase B: the live matrix. Two of these run at once, each with its own worktree, and
# take jobs from one queue, longest first. A job runs exactly once, whatever its verdict.
# env: JOBS overrides the queue, DEST the evidence directory under q2/ (default B)
# usage: phaseB.sh <repo> <candidate> <lane worktree> <outdir> <evidence worktree>
set -u; REPO=$1 C=$2 WT=$3 OUT=$4 EV=$5; HERE=$(cd "$(dirname "$0")" && pwd); TOOLS=$HERE/../tools
JOBS=${JOBS:-"P2_verbose:riscv64 T_settle:riscv64 T_settle:x86_64 T_settle:aarch64 P2_verbose:aarch64 P2_verbose:x86_64 W_life:riscv64 W_fd:riscv64 W_life:x86_64 W_fd:x86_64 W_life:aarch64 W_fd:aarch64 SMP1_core:x86_64"}
DEST=${DEST:-B}
mkdir -p "$OUT/claims"; [ -d "$WT" ] || git -C "$REPO" worktree add -q --detach "$WT" "$C"
cd "$WT" || exit 2; git checkout -q --detach "$C"
for j in $JOBS; do
  p=${j%:*} a=${j#*:} n=${p}_$a; mkdir "$OUT/claims/$n" 2>/dev/null || continue
  D=$OUT/$n; mkdir -p "$D"; s=$(date +%s)
  echo "$n start=$(date -u +%FT%TZ) lane=$(basename "$WT") head=$(git rev-parse HEAD) porcelain=$(git status --porcelain | wc -l)" >"$D/run.txt"
  FD=600 LIFE=600; [ "$a" = riscv64 ] && FD=1800 LIFE=1200
  case $p in
    P2_verbose) k=lease;   env QEMU_SMOKE_STRICT=1 LOGDIR="$D" TIMEOUT_SECS=14400 scripts/qemu-vfs-perf-smoke.sh "$a" 2 sync-verbose ;;
    T_settle)   k=lease;   env QEMU_SMOKE_STRICT=1 LOGDIR="$D" TIMEOUT_SECS=14400 scripts/qemu-vfs-perf-smoke.sh "$a" 2 sync-settle ;;
    W_fd)       k=refusal; env QEMU_SMOKE_STRICT=1 LOGDIR="$D" TIMEOUT_SECS=$FD scripts/qemu-vfs-fd-witness-smoke.sh "$a" 2 wide ;;
    W_life)     k=refusal; env QEMU_SMOKE_STRICT=1 LOGDIR="$D" TIMEOUT_SECS=$LIFE scripts/qemu-vfs-lifetime-witness-smoke.sh "$a" 2 witness ;;
    SMP1_core)  k=core;    scripts/build-qemu-x86_64-artifacts.sh >"$D/build.log" 2>&1 && env QEMU_SMP=1 LOGFILE="$D/boot.log" SMOKE_LOG="$D/smoke.log" scripts/qemu-x86_64-core-smoke.sh ;;
  esac >"$D/wrapper.log" 2>&1
  rc=$?; secs=$(($(date +%s)-s))
  [ -s "$D/boot.norm.log" ] || tr '\r' '\n' <"$D/boot.log" >"$D/boot.norm.log"
  python3 -I scripts/check-d2-publish-race.py "$D/boot.norm.log" >"$D/d2.txt" 2>&1
  python3 -I "$TOOLS/account_scan.py" --kind $k --d2 "$D/d2.txt" --json "$D/account.json" "$D/boot.norm.log" >"$D/account.txt" 2>&1; arc=$?
  # The raw serial log is kept whole; boot.norm.log is `tr '\r' '\n'` of it.
  sha256sum "$D/boot.log" | sed "s|$D/||" >"$D/boot.log.sha256"; gzip -9n "$D/boot.log"; rm -f "$D/boot.norm.log" "$D/rootfs-init.bin"
  for f in "$D"/smoke.log "$D"/core-smoke.log "$D"/build.log; do [ -f "$f" ] && { tail -c 20000 "$f" >"${f%.log}.tail.txt"; rm -f "$f"; }; done
  echo "$n wrapper_rc=$rc account_rc=$arc secs=$secs $(tail -1 "$D/account.txt") $(grep -m1 D2_PUBLISH_RACE_CHECK "$D/d2.txt")" | tee -a "$OUT/STATUS" >>"$D/run.txt"
  ( flock 9; mkdir -p "$EV/ipc-account1/q2/$DEST"; cp -r "$D" "$OUT/STATUS" "$EV/ipc-account1/q2/$DEST/"; cd "$EV" && git add -A "ipc-account1/q2/$DEST" && git commit -qm "IPC-ACCOUNT1 evidence: Q2 $n

Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>
Claude-Session: https://claude.ai/code/session_013nXqPmWivtheGu46JLNzLV" && for t in 1 2 3 4; do git push -q origin wip/ipc-account1-evidence && break; sleep $((t*4)); done ) 9>"$OUT/push.lock" >>"$OUT/push.log" 2>&1
done
echo "LANE_DONE $(basename "$WT") $(date -u +%FT%TZ)" >>"$OUT/STATUS"
