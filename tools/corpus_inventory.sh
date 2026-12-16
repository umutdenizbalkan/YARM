#!/usr/bin/env bash
# IPC-D2-SETTLE1 — the replay corpus: every .log / .log.gz blob on the named evidence branches,
# at the commits given (immutable), with the raw blob's git id and SHA-256. One row per path.
# usage: corpus_inventory.sh REPO BRANCH=COMMIT ...  > corpus.tsv
set -euo pipefail
repo=$1; shift
printf 'branch\tcommit\tpath\tblob\tbytes\tsha256\n'
for spec in "$@"; do
  b=${spec%%=*}; c=${spec#*=}
  git -C "$repo" ls-tree -r -l "$c" | awk -F'\t' '{split($1,m," "); print m[3]"\t"m[4]"\t"$2}' |
    grep -E $'\t[^\t]*\\.log(\\.gz)?$' | sort -t$'\t' -k3 |
    while IFS=$'\t' read -r blob size path; do
      sha=$(git -C "$repo" cat-file blob "$blob" | sha256sum | cut -d' ' -f1)
      printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$b" "$c" "$path" "$blob" "$size" "$sha"
    done
done
