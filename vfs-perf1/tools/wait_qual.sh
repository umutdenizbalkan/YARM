#!/usr/bin/env bash
# wait for a vp1 run summary to finish, or to show an unexpected nonzero step, or low disk
SUM=$1; shift; ALLOW="$*"
while true; do
  grep -Eq '^vp1 (qual|sup) .* done ' $SUM && { echo DONE; tail -5 $SUM; exit 0; }
  bad=$(grep -E ' rc=[1-9]' $SUM | awk '{print $1}' | while read n; do [[ " $ALLOW " == *" $n "* ]] || echo $n; done)
  [[ -n "$bad" ]] && { echo "UNEXPECTED: $bad"; tail -5 $SUM; exit 1; }
  free=$(df --output=avail -B1M /tmp | tail -1); (( free < 1500 )) && { echo "LOW DISK ${free}M"; exit 2; }
  sleep 60
done
