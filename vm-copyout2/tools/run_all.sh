#!/bin/bash
# run_all.sh CANDIDATE QROOT : the whole local qualification. Each port has one lane; two hosted lanes
# run beside them.
set -u
CAND=$1; Q=$2; T=$(cd "$(dirname "$0")" && pwd); R=${REPO:-/home/user/YARM}; mkdir -p "$Q/out"
for a in x86_64 aarch64 riscv64; do "$T/qualify_arch.sh" "$a" "$CAND" "$Q" & done
"$T/qualify_hosted.sh" "$CAND" "$Q" &
wait; echo "ALL_DONE $(date -u +%FT%TZ)" >"$Q/out/all-done.txt"
