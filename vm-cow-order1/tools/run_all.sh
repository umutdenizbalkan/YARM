#!/bin/bash
# run_all.sh CANDIDATE QROOT : the whole local qualification. Each port has one lane (its boots, then,
# on x86_64, the live control); the hosted lane runs beside them.
set -u
CAND=$1; Q=$2; T=$(cd "$(dirname "$0")" && pwd); R=${REPO:-/home/user/YARM}; mkdir -p "$Q/out/controls"
lane(){ local a=$1; shift; "$T/qualify_arch.sh" "$a" "$CAND" "$Q"
  [ $# = 0 ] && return
  git -C "$R" worktree add -q --detach "$Q/tree-ctl-$a" "$CAND"
  for spec in "$@"; do T=240 SMP=${spec%%/*} "$T/live_control.sh" "$Q/tree-ctl-$a" "$Q/target-ctl-$a" "$Q/out/controls" "$a" "${spec#*/}"; done; }
lane x86_64 3/no_fence:ORDER 2/undo_shared:ORDER 2/forks_in_turn:ORDER & lane aarch64 & lane riscv64 &
"$T/qualify_hosted.sh" "$CAND" "$Q" &
wait; echo "ALL_DONE $(date -u +%FT%TZ)" >"$Q/out/all-done.txt"
