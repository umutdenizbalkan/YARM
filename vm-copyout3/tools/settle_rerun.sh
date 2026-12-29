#!/bin/bash
# settle_rerun.sh ARCH CANDIDATE QROOT SECS : the settlement boot alone, in the qualification's own clean tree, into QROOT/out2. See PREDECLARATION-2.md.
set -u
ARCH=$1; CAND=$2; Q=$3; OUT=$Q/out2/$ARCH/settle; S=$Q/out2/summary-$ARCH.txt
[ -e "$OUT" ] && exit 1; mkdir -p "$OUT"; cd "$Q/tree-$ARCH" || exit 1; unset CARGO_TARGET_DIR
[ "$(git rev-parse HEAD)" = "$CAND" ] && [ -z "$(git status --porcelain)" ] || { echo "tree is not the candidate"; exit 1; }
kills(){ dmesg | grep -c 'Killed process'; }
k0=$(kills); t=$(date +%s); echo "SOURCE arch=$ARCH head=$CAND dirty=0 start=$(date -u +%FT%TZ)" >"$S"
LOGDIR="$OUT" TIMEOUT_SECS=$4 scripts/qemu-vfs-perf-smoke.sh $ARCH 2 sync-settle >"$Q/out2/$ARCH.runner" 2>&1; rc=$?
mkdir -p "$OUT"; mv "$Q/out2/$ARCH.runner" "$OUT/runner.txt"; sha256sum build-$ARCH/*.elf build-$ARCH/*.bin build-$ARCH/*.cpio >"$OUT/sha256.txt" 2>/dev/null
grep -a '^\[fail\]\|^\[error\]' "$OUT/core-smoke.log" >"$OUT/core-smoke-errors.txt"; rm -f "$OUT"/{smoke,core-smoke}.log "$OUT"/*norm.log
echo "STEP arch=$ARCH name=settle rc=$rc secs=$(( $(date +%s)-t )) killed_for_memory=$(( $(kills)-k0 )) :: $(grep -a . "$OUT/runner.txt" | tail -1)" >>"$S"
echo "ARCH_DONE arch=$ARCH dirty=$(git status --porcelain | wc -l) end=$(date -u +%FT%TZ)" >>"$S"
