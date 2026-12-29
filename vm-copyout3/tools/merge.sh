#!/bin/bash
# merge.sh QROOT : QROOT/final = the first run, with the settlement step of the two repeated ports in place of theirs. Links only.
set -eu
Q=$1; F=$Q/final; mkdir "$F"
for e in "$Q"/out/*; do n=$(basename "$e"); case $n in x86_64|riscv64|summary-x86_64.txt|summary-riscv64.txt) ;; *) ln -s "$e" "$F/$n";; esac; done
for a in x86_64 riscv64; do mkdir "$F/$a"
  for e in "$Q/out/$a"/*; do n=$(basename "$e"); [ "$n" = settle ] || ln -s "$e" "$F/$a/$n"; done
  ln -s "$Q/out2/$a/settle" "$F/$a/settle"
  awk 'NR==FNR{if(/name=settle /)r=$0;next} /name=settle /{$0=r} {print}' "$Q/out2/summary-$a.txt" "$Q/out/summary-$a.txt" >"$F/summary-$a.txt"
done
