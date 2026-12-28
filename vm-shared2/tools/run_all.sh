#!/bin/bash
# run_all.sh CANDIDATE QROOT : the whole local qualification. Each port has one lane (its boots, then
# its controls); the hosted lane runs beside them.
set -u
CAND=$1; Q=$2; T=$(cd "$(dirname "$0")" && pwd); R=${REPO:-/home/user/YARM}; mkdir -p "$Q/out/controls"
lane(){ local a=$1; shift; "$T/qualify_arch.sh" "$a" "$CAND" "$Q"
  git -C "$R" worktree add -q --detach "$Q/tree-ctl-$a" "$CAND"
  T=240 "$T/live_control.sh" "$Q/tree-ctl-$a" "$Q/target-ctl-$a" "$Q/out/controls" "$a" "$@"; }
C="child_maps:L2 child_cap:L4 write_protect:L1 run_head:L1 no_queue_check:L5 bare_cap:L5"
lane x86_64 $C & lane aarch64 $C decode:RETURN & lane riscv64 $C decode:RETURN &
"$T/qualify_hosted.sh" "$CAND" "$Q" &
wait; echo "ALL_DONE $(date -u +%FT%TZ)" >"$Q/out/all-done.txt"
