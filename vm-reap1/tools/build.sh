#!/bin/bash
# build kernel_boot for one tree/arch: $1=tree label $2=dir $3=arch
set -u
cd $2; export CARGO_TARGET_DIR=/home/user/build/vr1/size/$1; export CARGO_BUILD_JOBS=2
Z=(-Z build-std=core,alloc,compiler_builtins,panic_abort)
case $3 in
 x86_64) T=targets/x86_64-yarm-none.json; P=x86-none; Z+=(-Z json-target-spec); N=x86_64-yarm-none;;
 aarch64) T=targets/aarch64-yarm-none.json; P=aarch64-none; Z+=(-Z json-target-spec); N=aarch64-yarm-none;;
 riscv64) T=riscv64gc-unknown-none-elf; P=release; N=$T;;
esac
cargo build --target $T --profile $P --no-default-features -p yarm --bin kernel_boot "${Z[@]}" --config "target.$N.rustflags=[\"-Zemit-stack-sizes\"]" >/home/user/build/vr1/size/size-$1-$3.log 2>&1
echo "$1 $3 rc=$?" >> /home/user/build/vr1/size/size.done
