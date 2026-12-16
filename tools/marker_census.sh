#!/usr/bin/env bash
# IPC-D2-SETTLE1 — per unique corpus blob: counts of the S6 terminal markers by status (streamed).
# usage: marker_census.sh REPO corpus.tsv > census.tsv
repo=$1; corpus=$2
printf 'blob\tdirect_commit_settled1\tdirect_commit_settled0\tdirect_release\tcap_committed1\tcap_committed0\tqueued_reply_ok\n'
tail -n +2 "$corpus" | awk -F'\t' '!s[$4]++{print $4"\t"$3}' | while IFS=$'\t' read -r blob path; do
  if [[ $path == *.gz ]]; then cmd="zcat"; else cmd="cat"; fi
  git -C "$repo" cat-file blob "$blob" | $cmd | LC_ALL=C awk -v b="$blob" '
    /IPCREPLY_DIRECT_TERMINAL_CLAIM/ { if (/resolution=commit settled=1/) a++; else if (/resolution=commit settled=0/) r++; else if (/resolution=release/) l++ }
    /IPC_REPLY_DIRECT_CAP_SETTLED/ { if (/terminal_committed=1/) c1++; else if (/terminal_committed=0/) c0++ }
    /IPC_REPLY_QUEUED_SPLIT_OK/ { q++ }
    END { printf "%s\t%d\t%d\t%d\t%d\t%d\t%d\n", b, a, r, l, c1, c0, q }'
done
