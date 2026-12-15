#!/usr/bin/env bash
# usage: replay_one.sh GITDIR REF DIR OUTDIR — replay one archived riscv64 boot (DIR in REF, with its
# boot.log(.gz) and artifact-binding.txt) through the C4 and C5 census + registration obligation.
set -uo pipefail
G=$1 REF=$2 D=$3 OUT=$4
SP=/tmp/claude-0/s/237139476283/scratchpad
label=$(echo "$REF:$D" | sed 's|[/:]|__|g')
T=$(mktemp -d "$SP/notes/c19/tmp.XXXXXX"); trap 'rm -rf "$T"' EXIT
f=$(git -C "$G" ls-tree --name-only "$REF" "$D/" | grep -E '/boot\.log(\.gz)?$' | head -1)
git -C "$G" show "$REF:$D/artifact-binding.txt" > "$T/binding.txt" 2>/dev/null
case $f in *.gz) git -C "$G" show "$REF:$f" > "$T/boot.log.gz"; src=$T/boot.log.gz;; *) git -C "$G" show "$REF:$f" > "$T/boot.log"; src=$T/boot.log;; esac
sha=$( (case $src in *.gz) zcat "$src";; *) cat "$src";; esac) | sha256sum | cut -c1-16)
feat=$(grep -m1 -o 'kernel_features=[^ ]*' "$T/binding.txt")
{
  echo "BOOT $REF:$D boot_sha256_16=$sha $feat"
  for c in c4 c5; do
    TMPDIR=$T $SP/notes/c19/replay.sh $SP/notes/c19/$c "$src" "$T/binding.txt" 2>&1 | sed "s/^/$c /" | cut -c1-400
  done
} > "$OUT/$label.txt"
