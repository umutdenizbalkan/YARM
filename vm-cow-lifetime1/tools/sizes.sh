#!/bin/bash
# sizes: release kernel of base and candidate for each port with stack sizes. usage: sizes.sh BASE_TREE CAND_TREE OUT
# OUT must be new: cargo takes a reused build directory for fresh when a tree is older than its last build.
[ -e "$3" ] && { echo "exists: $3"; exit 1; }
mkdir -p "$3"; cd "$3" || exit 1; O=$PWD; export CARGO_BUILD_JOBS=2
one(){ local l=$1 d=$2 a=$3 T P N Z=(-Z build-std=core,alloc,compiler_builtins,panic_abort)
 case $a in x86_64) T=targets/x86_64-yarm-none.json; P=x86-none; Z+=(-Z json-target-spec); N=x86_64-yarm-none;;
  aarch64) T=targets/aarch64-yarm-none.json; P=aarch64-none; Z+=(-Z json-target-spec); N=aarch64-yarm-none;;
  riscv64) T=riscv64gc-unknown-none-elf; P=release; N=$T;; esac
 (cd $d && CARGO_TARGET_DIR=$O/t-$l cargo build --target $T --profile $P --no-default-features -p yarm --bin kernel_boot "${Z[@]}" --config "target.$N.rustflags=[\"-Zemit-stack-sizes\"]") >$l-$a.log 2>&1; echo "$l $a rc=$?" >>done.txt
 local K=t-$l/$N/$P/kernel_boot; echo "$a $l $(size $K | tail -1 | awk '{print "text="$1,"data="$2,"bss="$3}')" >>sizes.txt
 llvm-readobj --stack-sizes --demangle $K 2>/dev/null | python3 -I -c "
import sys,re
for f,s in re.findall(r'Functions: \[(.*?)\]\s*Size: (0x[0-9A-Fa-f]+)',sys.stdin.read()): print(int(s,16),re.sub(r'::h[0-9a-f]{16}','',f))" | sort >$l.$a.stack; }
(for a in x86_64 aarch64 riscv64; do one base $1 $a; done) & (for a in x86_64 aarch64 riscv64; do one cand $2 $a; done) & wait; echo ALL >>done.txt
