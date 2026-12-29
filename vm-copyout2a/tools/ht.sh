#!/bin/bash
# ht.sh TREE OUT TARGET FILTER... : build once, then run each filter as a process of its own
T=$1; O=$2; D=$3; shift 3; [ -e $O ] && exit 9; mkdir -p $O; cd $T
CARGO_TARGET_DIR=$D cargo test --lib --no-run >$O/build.txt 2>&1 || { echo build-failed >$O/done.txt; exit 1; }
B=$(grep -a 'Executable' $O/build.txt | sed 's/.*(\(.*\))/\1/'); cp $B $O/tests.bin; echo built >$O/built.txt; export RUST_MIN_STACK=33554432
printf '%s\n' "$@" | xargs -P 4 -I{} sh -c 'n=$(echo {} | tr -c "a-z0-9_\n" _); timeout 900 '$O'/tests.bin {} --test-threads=2 >'$O'/log-$n.txt 2>&1; echo "{} rc=$? $(grep -a "^test result" '$O'/log-$n.txt)" >>'$O'/summary.txt'
echo done >$O/done.txt
