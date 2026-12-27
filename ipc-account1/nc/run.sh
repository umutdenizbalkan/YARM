#!/usr/bin/env bash
# usage: run.sh <repo> <candidate> <worktree> <outdir> <NC>...   Each control on a clean candidate worktree.
set -u; REPO=$1 C=$2 WT=$3 OUT=$4; shift 4; HERE=$(cd "$(dirname "$0")" && pwd); mkdir -p "$OUT"
[ -d "$WT" ] || git -C "$REPO" worktree add -q --detach "$WT" "$C"
export RUST_MIN_STACK=16777216
for n in "$@"; do
  git -C "$WT" checkout -q --detach "$C"; git -C "$WT" checkout -q -- .
  python3 -I "$HERE/make.py" "$WT" "$n" || { echo "$n APPLY_FAILED"; continue; }
  git -C "$WT" diff > "$OUT/$n.patch"
  (cd "$WT" && cargo test --lib account1 -- --test-threads=1 > "$OUT/$n.log" 2>&1); rc=$?
  { echo "$n rc=$rc $(grep -a '^test result' "$OUT/$n.log")"; sed -n '/^failures:$/,$p' "$OUT/$n.log" | grep -aE "^    kernel|panicked at|^assertion|^one terminal|: one terminal|^  left|^ right" | sort -u; } > "$OUT/$n.summary"
done
git -C "$WT" checkout -q -- .
