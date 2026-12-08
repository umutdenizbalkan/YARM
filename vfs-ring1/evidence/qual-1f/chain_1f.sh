#!/usr/bin/env bash
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
E=$S/vr1-evidence
until grep -q '^vr1 qual qual-1z done' $E/qual-1z/summary.txt 2>/dev/null; do sleep 30; done
while pgrep -f 'chain_1x_1z.sh|vr1_qual1z.sh' >/dev/null; do sleep 10; done
echo "chain: qual-1f start $(date -u +%FT%TZ)" >> $E/chain.log
bash $E/qual-1f/vr1_qual1f.sh >> $E/chain.log 2>&1
echo "chain: qual-1f done $(date -u +%FT%TZ)" >> $E/chain.log
