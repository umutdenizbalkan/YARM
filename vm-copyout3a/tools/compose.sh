#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
# compose.sh QROOT : QROOT/final = the first run, with the replacements of PREDECLARATION-2 to -5 and nothing else.
set -eu
Q=$1; F=$Q/final; [ -e "$F" ] && { echo exists; exit 1; }
cp -al "$Q/out" "$F"; for f in "$F"/summary-*.txt; do cp "$f" "$f.t"; mv "$f.t" "$f"; done
[ "$(grep -h ' rc=[1-9]' "$F"/summary-*.txt | awk '{print $2 $3}' | sort | tr '\n' ' ')" = "arch=aarch64name=sched-lock1 arch=aarch64name=vm-shared2 arch=riscv64name=sched-lock1 arch=x86_64name=sched-lock1 " ] || { echo "other steps failed"; exit 1; }
rm -rf "$F/aarch64/vm-shared2" "$F"/*/sched-lock1*; cp -al "$Q/out2/aarch64/vm-shared2" "$F/aarch64/"
sed -i '/name=sched-lock1 /d' "$F"/summary-*-boots.txt; sed -i '/name=vm-shared2 /d' "$F/summary-aarch64-boots.txt"
grep ^STEP "$Q/out2/summary.txt" >>"$F/summary-aarch64-boots.txt"
for a in x86_64 aarch64 riscv64; do cp -al "$Q/sat2/$a/sched-time" "$F/$a/"; grep "^STEP arch=$a " "$Q/sat2/summary.txt" >>"$F/summary-$a-boots.txt"; done
cp "$Q/out2/summary.txt" "$F/summary-repeat.txt"; cp "$Q/sat2/summary.txt" "$F/summary-saturation.txt"
mkdir "$F/hosted-single"; cp "$Q"/single/none.*.log "$Q/single/summary.txt" "$F/hosted-single/"
rm -rf "$F/x86_64/settle"; cp -al "$Q/again/out/x86_64/settle" "$F/x86_64/"; cp "$Q/again/out/summary-x86_64-settle.txt" "$F/"
dmesg -T | grep -a 'Killed process' >"$F/kills.txt"
