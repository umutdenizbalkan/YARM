#!/bin/bash
# Count the rollback markers in every live boot log of Phase B (informational + R1 verdict).
OUT=/tmp/claude-0/s/237139476283/scratchpad/rbq-out/B
for f in $(find $OUT -name '*.gz' | sort) $(find $OUT -name 'boot*.log' -o -name '*.boot.log' | sort); do
  printf '%s' "${f#$OUT/}"
  for m in IPC_DIRECT_REQUEST_RECORD_RECLAIM_REFUSED IPC_DIRECT_REQUEST_ENQUEUE_REJECTED IPC_DIRECT_REQUEST_ENQUEUE_UNRECONCILED IPC_SERVER_REPLY_LINK_REGISTER_FAIL IPCCALL_DIRECT_SPLIT_OK; do
    n=$(zgrep -a -c "$m" $f 2>/dev/null || grep -a -c "$m" $f); printf ' %s=%s' ${m#IPC_} $n; done; echo
done
