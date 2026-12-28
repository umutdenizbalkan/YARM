#!/bin/bash
# t.sh TREE OUT [FILTER]: build the lib tests of TREE and run FILTER
cd $1; mkdir -p $2; CARGO_TARGET_DIR=${TD:-/home/user/build/vc1/hosted} cargo test --lib --no-run >$2/build.txt 2>&1 || { grep -A12 '^error' $2/build.txt | head -${N:-60}; exit 1; }
B=$(grep -a 'Executable' $2/build.txt | sed 's/.*(\(.*\))/\1/'); case $B in /*) ;; *) B=$1/$B;; esac; cp $B $2/tests.bin
RUST_MIN_STACK=33554432 timeout 100 $2/tests.bin ${3:-clock_copyout_tests} --test-threads=4 >$2/log.txt 2>&1; echo rc=$?
grep -a 'panicked' -A2 $2/log.txt | grep -av "^thread 'kernel\|^join\|^--" | cut -c1-240 | head -${N:-40}; grep -a '^test .*FAILED\|test result' $2/log.txt
