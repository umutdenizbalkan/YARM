#!/bin/bash
until grep -q DONE /tmp/claude-0/s/237139476283/scratchpad/q2-out/NC/STATUS 2>/dev/null; do sleep 20; done
cd /home/user/YARM
/tmp/claude-0/s/237139476283/scratchpad/q2/phaseB.sh 0e2bdbe71dd3b09ca9fb683bc3962c3113be999f x86 > /tmp/claude-0/s/237139476283/scratchpad/q2-out/lane-x86.out 2>&1 &
sleep 30
( /tmp/claude-0/s/237139476283/scratchpad/q2/phaseB.sh 0e2bdbe71dd3b09ca9fb683bc3962c3113be999f arm > /tmp/claude-0/s/237139476283/scratchpad/q2-out/lane-arm.out 2>&1; /tmp/claude-0/s/237139476283/scratchpad/q2/phaseB.sh 0e2bdbe71dd3b09ca9fb683bc3962c3113be999f nc > /tmp/claude-0/s/237139476283/scratchpad/q2-out/lane-nc.out 2>&1 ) &
wait
