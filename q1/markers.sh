#!/bin/bash
# Count the rollback markers in every live boot log of Phase B (R1 verdict + R2 informational).
OUT=/tmp/claude-0/s/237139476283/scratchpad/rbq-out/B
for f in $(find $OUT -name '*.gz' | sort); do
  printf '%s' "${f#$OUT/}"
  for m in IPC_DIRECT_REQUEST_RECORD_RECLAIM_REFUSED IPC_DIRECT_REQUEST_ENQUEUE_REJECTED IPC_DIRECT_REQUEST_ENQUEUE_UNRECONCILED IPC_SERVER_REPLY_LINK_REGISTER_FAIL IPCCALL_DIRECT_SPLIT_OK; do
    n=$(zcat $f | grep -a -c "$m"); printf ' %s=%s' $m $n; done; echo
done
