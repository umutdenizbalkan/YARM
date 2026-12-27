#!/usr/bin/env bash
# Proves that T_settle's images are the same bytes at two candidates: rebuilds them at the new one, in
# the same worktree path (paths reach debug strings), and compares with the bindings the boots recorded.
# usage: carry.sh <lane worktree the boots used> <new candidate> <dir holding T_settle_*/> <outdir>
set -u; WT=$1 C=$2 OLD=$3 OUT=$4; mkdir -p "$OUT"; cd "$WT" || exit 2; git checkout -q --detach "$C" || exit 2
bad=0
for a in x86_64 aarch64 riscv64; do
  F=$(sed -n 's/^features=\([^ ]*\).*/\1/p' "$OLD/T_settle_$a/features.txt")
  BOOTSTRAP_FEATURE_ARGS="--no-default-features --features $F" ARTIFACTS_STRICT=1 scripts/build-qemu-$a-artifacts.sh >"$OUT/build-$a.log" 2>&1; rc=$?
  for k in kernel initramfs; do
    f=$(grep -o " $k=[^ ]*" "$OLD/T_settle_$a/artifact-binding.txt" | head -1 | cut -d= -f2)
    o=$(grep -o "${k}_sha256=[0-9a-f]*" "$OLD/T_settle_$a/artifact-binding.txt" | head -1 | cut -d= -f2)
    n=$(sha256sum "$f" | cut -d' ' -f1); [ "$rc" = 0 ] && [ -n "$o" ] && [ "$o" = "$n" ] && v=identical || { v=DIFFERENT; bad=1; }
    echo "$a $k build_rc=$rc $v old=$o new=$n"
  done
done | tee "$OUT/CARRY.txt"
echo "head=$(git rev-parse HEAD) porcelain=$(git status --porcelain | wc -l)" >>"$OUT/CARRY.txt"
! grep -q DIFFERENT "$OUT/CARRY.txt" && [ "$(grep -c identical "$OUT/CARRY.txt")" = 6 ]
