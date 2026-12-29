#!/bin/bash
# pack.sh QOUT E : the qualification's outputs into the evidence, logs compressed
Q=$1; E=$2; mkdir -p $E/live $E/results/suites $E/results/controls
for a in x86_64 aarch64 riscv64; do (cd $Q/$a && find . -type f) | while read -r f; do d=$E/live/$a/$(dirname "$f"); mkdir -p "$d"; case $f in *.log) gzip -9nc "$Q/$a/$f" >"$d/$(basename "$f").gz";; *) cp "$Q/$a/$f" "$d/";; esac; done; done
cp $Q/summary-*.txt $Q/guards.txt $Q/guards-done.txt $Q/suites.txt $Q/all-done.txt $E/results/; for f in $Q/suites/*.txt; do gzip -9nc $f >$E/results/suites/$(basename $f).gz; done
cat $Q/hosted-controls/summary.txt $Q/hosted-controls-2/summary.txt >$E/results/controls/summary.txt
for f in $Q/hosted-controls*/*.[0-9].log; do gzip -9nc $f >$E/results/controls/$(basename $f).gz; done; du -sh $E
