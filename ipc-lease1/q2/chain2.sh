#!/bin/bash
# qual-2 schedule: lane rv with Phase A, then the hosted NCs, then lane xa.
SP=/tmp/claude-0/s/237139476283/scratchpad; C=7aa2ea3160176a41378f85197b347d0dabad1fda
date -u +%FT%TZ > $SP/q2-out/START2
$SP/q2/phaseB2.sh $C rv > $SP/q2-out/lane2-rv.out 2>&1 &
$SP/q2/phaseA2.sh $C > $SP/q2-out/phaseA2.out 2>&1
$SP/q2/nc2.sh $C > $SP/q2-out/nc2.out 2>&1
$SP/q2/phaseB2.sh $C xa > $SP/q2-out/lane2-xa.out 2>&1
wait
date -u +%FT%TZ > $SP/q2-out/END2
