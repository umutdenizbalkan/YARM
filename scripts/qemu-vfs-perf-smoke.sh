#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
#
# VFS-PERF1 — the LIVE VFS benchmark, per architecture: what an ordinary client pays to use the
# resident synchronous VFS, and whether a held backend blocks a healthy mount (finding F12).
#
# Usage: scripts/qemu-vfs-perf-smoke.sh [x86_64|aarch64|riscv64] [smp] [profile]
#   profile  bench             (default) graded by scripts/grade-vfs-perf.py
#            nc-wrong-bytes    ramfs corrupts every 37th READ completion and the clients stop
#                              checking bytes, so they report success; the grader's BYTES rule
#                              must fail
#
# One clean boot with every package built with `vfs-perf-witness` (and the control's feature).
# init (init/vfs_perf_witness.rs) spawns a second ramfs (mount B, /ram/b/) and three client
# processes (ramfs_srv in its client role, see ramfs/perf_witness.rs), runs the fixed workload and
# the blocking repetitions, and seals with VP1_SEAL. The images of every profile differ only by
# the profile's own feature. Logs are never edited: a failed run stays failed.
set -uo pipefail
cd "$(dirname "$0")/.."

ARCH=${1:-x86_64}
SMP=${2:-${QEMU_SMP:-2}}
PROFILE=${3:-bench}
case "$ARCH" in
  x86_64)
    BUILD_SCRIPT=scripts/build-qemu-x86_64-artifacts.sh
    SMOKE=scripts/qemu-x86_64-core-smoke.sh
    INITRAMFS_IMAGE=build-x86_64/initramfs-core.cpio
    DEST=build-x86_64/kernel_boot.elf
    ;;
  aarch64)
    BUILD_SCRIPT=scripts/build-qemu-aarch64-artifacts.sh
    SMOKE=scripts/qemu-aarch64-core-smoke.sh
    INITRAMFS_IMAGE=build-aarch64/initramfs-core.cpio
    DEST=build-aarch64/yarm-aarch64.bin
    ;;
  riscv64)
    BUILD_SCRIPT=scripts/build-qemu-riscv64-artifacts.sh
    SMOKE=scripts/qemu-riscv64-core-smoke.sh
    INITRAMFS_IMAGE=build-riscv64/initramfs-core.cpio
    DEST=build-riscv64/yarm-riscv64.bin
    ;;
  *) echo "[vfs-perf][fail] unknown arch: $ARCH"; exit 1 ;;
esac

case "$PROFILE" in
  bench)          FEATURES=vfs-perf-witness; EXPECT_RULE= ;;
  nc-wrong-bytes) FEATURES=vfs-perf-witness,vfs-perf-nc-wrong-bytes; EXPECT_RULE=BYTES ;;
  *) echo "[vfs-perf][fail] unknown profile: $PROFILE"; exit 1 ;;
esac
# A strict x86_64 core smoke grades the timer-contract witness, so a strict x86_64 run builds it
# too (IPC-D2-RULE1), in every profile alike.
if [[ "${QEMU_SMOKE_STRICT:-0}" == "1" && "$ARCH" == "x86_64" ]]; then
  FEATURES="$FEATURES,timer-contract-witness"
fi
LOGDIR=${LOGDIR:-/tmp/vfs-perf-$ARCH-smp$SMP-$PROFILE}
TIMEOUT_SECS=${TIMEOUT_SECS:-900}
mkdir -p "$LOGDIR"
BOOT_LOG="$LOGDIR/boot.log"

fail=0
note() { echo "[vfs-perf] $*"; }
die()  { echo "[vfs-perf][fail] $*"; fail=1; }
SEAL="VFS_PERF_SMOKE arch=$ARCH smp=$SMP profile=$PROFILE"

if [[ "${SKIP_BUILD:-0}" != 1 ]]; then
  note "building $ARCH artifacts with $FEATURES"
  BOOTSTRAP_FEATURE_ARGS="--no-default-features --features $FEATURES" \
    "$BUILD_SCRIPT" >"$LOGDIR/build.log" 2>&1 || die "artifact build failed"
fi
if (( fail )); then
  echo "$SEAL result=fail reason=build"
  exit 1
fi
echo "features=$FEATURES" >"$LOGDIR/features.txt"

# The x86_64 and RISC-V core smokes run QEMU to TIMEOUT_SECS; a watcher stops this boot's QEMU
# VP1_STOP_AFTER_SEAL_SECS after VP1_SEAL reaches the log, and says so in stop.txt. AArch64 stops
# on TERMINAL_IDLE_MARKER itself.
STOP_AFTER=${VP1_STOP_AFTER_SEAL_SECS:-30}
watcher_pid=
if [[ "$ARCH" != "aarch64" && "$STOP_AFTER" != "0" ]]; then
  rm -f "$LOGDIR/stop.txt"
  (
    until [[ -f "$BOOT_LOG" ]] && grep -a -q 'VP1_SEAL' "$BOOT_LOG"; do sleep 2; done
    sleep "$STOP_AFTER"
    for pid in $(pgrep -f "qemu-system-$ARCH .*-kernel $DEST" || true); do
      [[ "$(readlink "/proc/$pid/cwd")" == "$PWD" ]] || continue
      echo "stopped qemu pid=$pid ${STOP_AFTER}s after VP1_SEAL at $(date -u +%FT%TZ)" >>"$LOGDIR/stop.txt"
      kill "$pid"
    done
  ) &
  watcher_pid=$!
fi
note "booting QEMU -smp $SMP"
env \
  KERNEL_IMAGE="$DEST" \
  ARTIFACT_REQUIRE="kernel=$FEATURES initramfs=$FEATURES" \
  INITRAMFS_IMAGE="$INITRAMFS_IMAGE" \
  QEMU_SMP="$SMP" \
  LOGFILE="$BOOT_LOG" \
  SMOKE_LOG="$LOGDIR/smoke.log" \
  TIMEOUT_SECS="$TIMEOUT_SECS" \
  TERMINAL_IDLE_MARKER="VP1_SEAL" \
  WITNESS_EXTRA_INSTANCES="11=4" \
  "$SMOKE" >"$LOGDIR/core-smoke.log" 2>&1
core_rc=$?
[[ -n "$watcher_pid" ]] && kill "$watcher_pid" 2>/dev/null
echo "$core_rc" >"$LOGDIR/core-smoke.rc"
[[ -f "$LOGDIR/stop.txt" ]] && note "$(cat "$LOGDIR/stop.txt")"
grep -a -m1 'ARTIFACT_BINDING' "$LOGDIR/core-smoke.log" >"$LOGDIR/artifact-binding.txt" 2>/dev/null || true

[[ -s "$BOOT_LOG" ]] || { echo "$SEAL result=fail reason=no_boot_log"; exit 1; }
NORM="$LOGDIR/boot.norm.log"
tr '\r' '\n' <"$BOOT_LOG" >"$NORM"
sha256sum "$BOOT_LOG" "$DEST" "$INITRAMFS_IMAGE" >"$LOGDIR/sha256.txt" 2>/dev/null || true

python3 -I scripts/grade-vfs-perf.py --self-test >/dev/null \
  || { echo "$SEAL result=fail reason=grader_self_test"; exit 1; }
python3 -I scripts/grade-vfs-perf.py --arch "$ARCH" --smp "$SMP" --core-rc "$core_rc" \
  --features "$FEATURES" --samples-out "$LOGDIR/samples.json" "$NORM" | tee "$LOGDIR/grade-perf.txt"
rc=${PIPESTATUS[0]}
if [[ -z "$EXPECT_RULE" ]]; then
  if (( rc == 0 )); then
    echo "$SEAL result=ok"
    exit 0
  fi
  echo "$SEAL result=fail grade_rc=$rc"
  exit 1
fi
# A negative control passes only when the grader fails, and fails for the rule it targets.
if (( rc != 0 )) && grep -q "^\[fail\] $EXPECT_RULE:" "$LOGDIR/grade-perf.txt"; then
  echo "$SEAL result=ok control_detected=1 rule=$EXPECT_RULE"
  exit 0
fi
echo "$SEAL result=fail control_detected=0 rule=$EXPECT_RULE grade_rc=$rc"
exit 1
