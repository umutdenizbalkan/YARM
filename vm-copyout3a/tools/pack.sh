#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
# pack.sh FINAL E : the judged outputs into the evidence, logs compressed. Left out: copies of boot.log (smoke, norm) and build trees.
F=$1; E=$2; mkdir -p $E/results/suites $E/results/controls $E/results/hosted-single
one(){ f=$1; F=$2; E=$3; d=$E/live/$(dirname "$f"); mkdir -p "$d"; case $f in *.log) gzip -9nc "$F/$f" >"$d/$(basename "$f").gz";; *) cp "$F/$f" "$d/";; esac; }; export -f one
(cd $F && find x86_64 aarch64 riscv64 -type f -size -400M ! -path '*/build/*' ! -name 'smoke.log' ! -name '*norm.log' ! -name '*.elf' ! -name '*.bin' ! -name '*.cpio') | xargs -P 4 -I{} bash -c 'one "$@"' _ {} $F $E
cp $F/summary-*.txt $F/guards*.txt $F/guard-park*.txt $F/guard-d2*.txt $F/suites.txt $F/kills.txt $F/all-done.txt $E/results/
for f in $F/suites/*.txt; do gzip -9nc $f >$E/results/suites/$(basename $f).gz; done
cp $F/hosted-controls/summary.txt $E/results/controls/; for f in $F/hosted-controls/*.[0-9].log; do gzip -9nc $f >$E/results/controls/$(basename $f).gz; done
cp $F/hosted-single/summary.txt $E/results/hosted-single/; for f in $F/hosted-single/*.log; do gzip -9nc $f >$E/results/hosted-single/$(basename $f).gz; done; du -sh $E
