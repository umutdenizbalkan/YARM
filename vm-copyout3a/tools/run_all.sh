#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
# run_all.sh CANDIDATE QROOT : the whole local qualification. Each port has one lane, RISC-V's
# settlement its own beside them; the other two follow the boots of their port. One lane is the hosted part.
set -u
CAND=$1; Q=$2; T=$(cd "$(dirname "$0")" && pwd); R=${REPO:-/home/user/YARM}; mkdir -p "$Q/out"
"$T/qualify_arch.sh" riscv64 "$CAND" "$Q" settle &
"$T/qualify_hosted.sh" "$CAND" "$Q" &
for a in x86_64 aarch64 riscv64; do (
  "$T/qualify_arch.sh" $a "$CAND" "$Q" boots
  rm -rf "$Q"/tree-$a-boots/target "$Q"/tree-live-$a/target   # build output is kept in memory
  [ $a = riscv64 ] || "$T/qualify_arch.sh" $a "$CAND" "$Q" settle ) & done
wait; echo "ALL_DONE $(date -u +%FT%TZ)" >"$Q/out/all-done.txt"
