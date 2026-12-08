#!/usr/bin/env bash
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
E=$S/vr1-evidence
until grep -q '^vr1 qual qual-1r1 done' $E/qual-1r1/summary.txt; do sleep 30; done
while pgrep -f 'vr1-evidence/qual-1/vr1_qual.sh' >/dev/null; do sleep 10; done
echo "chain: qual-1x start $(date -u +%FT%TZ)" >> $E/chain.log
bash $E/qual-1x/vr1_qual1x.sh >> $E/chain.log 2>&1
echo "chain: qual-1z start $(date -u +%FT%TZ)" >> $E/chain.log
bash $E/qual-1z/vr1_qual1z.sh >> $E/chain.log 2>&1
echo "chain: done $(date -u +%FT%TZ)" >> $E/chain.log
