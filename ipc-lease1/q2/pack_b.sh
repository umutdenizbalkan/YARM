#!/bin/bash
# Package Phase B step outputs into the evidence tree. Usage: pack_b.sh <src-B-dir> <dest-dir> <step>...
set -u; SRC=$1; DST=$2; shift 2; mkdir -p $DST
for n in "$@"; do
  d=$SRC/$n; o=$DST/$n; mkdir -p $o
  if [[ -d $d ]]; then
    for f in artifact-binding.txt sha256.txt grade.txt grade-perf.txt grader-self-test.txt core-smoke.rc features.txt trace-binary.txt stop.txt; do [[ -f $d/$f ]] && cp $d/$f $o/; done
    [[ -f $d/core-smoke.log ]] && tail -c 20000 $d/core-smoke.log > $o/core-smoke.tail.txt
    [[ -f $d/smoke.log ]] && tail -c 20000 $d/smoke.log > $o/smoke.tail.txt
    if [[ -f $d/boot.norm.log ]]; then gzip -9c $d/boot.norm.log > $o/boot.norm.log.gz; elif [[ -f $d/boot.log ]]; then tr -d '\r' < $d/boot.log | gzip -9c > $o/boot.norm.log.gz; fi
  fi
done
