#!/usr/bin/env bash
# VFS-LIFETIME1 baseline: 16644365 + instrumentation-only patch (vl1-baseline-instrumentation.patch).
set -u
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
W=$S/vl1-base-wt; O=$S/vl1-baseline
cd $W
echo "baseline start $(date -u +%FT%TZ) head=$(git rev-parse HEAD) patch=$(sha256sum $S/vl1-baseline-instrumentation.patch | cut -c1-64)" >> $O/summary.txt
for t in riscv64 x86_64 aarch64; do
  case $t in
    x86_64) K=build-x86_64/kernel_boot.elf; SM=scripts/qemu-x86_64-core-smoke.sh;;
    aarch64) K=build-aarch64/yarm-aarch64.bin; SM=scripts/qemu-aarch64-core-smoke.sh;;
    riscv64) K=build-riscv64/yarm-riscv64.bin; SM=scripts/qemu-riscv64-core-smoke.sh;;
  esac
  d=$O/$t; mkdir -p $d
  env -u CARGO_TARGET_DIR BOOTSTRAP_FEATURE_ARGS="--no-default-features --features vfs-lifetime-witness" scripts/build-qemu-$t-artifacts.sh > $d/build.log 2>&1; echo "$t build rc=$?" >> $O/summary.txt
  env -u CARGO_TARGET_DIR KERNEL_IMAGE=$K INITRAMFS_IMAGE=build-$t/initramfs-core.cpio QEMU_SMP=2 LOGFILE=$d/boot.log SMOKE_LOG=$d/smoke.log TIMEOUT_SECS=600 TERMINAL_IDLE_MARKER=VL1_WITNESS_DONE ARTIFACT_REQUIRE="kernel=vfs-lifetime-witness initramfs=vfs-lifetime-witness" $SM > $d/core-smoke.log 2>&1; echo "$t smoke rc=$?" >> $O/summary.txt
  sha256sum $K build-$t/initramfs-core.cpio $d/boot.log > $d/sha256.txt
  rm -rf target/x86_64-yarm-none target/aarch64-yarm-none target/riscv64-yarm-none target/x86_64-yarm-user-none target/aarch64-yarm-user-none target/riscv64-yarm-user-none target/riscv64gc-unknown-none-elf
done
echo "baseline done $(date -u +%FT%TZ)" >> $O/summary.txt
