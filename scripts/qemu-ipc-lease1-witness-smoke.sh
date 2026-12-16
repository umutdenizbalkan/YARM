#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
#
# IPC-LEASE1 — the LIVE acknowledgement-ownership witness, per architecture.
#
# Usage: scripts/qemu-ipc-lease1-witness-smoke.sh [x86_64|aarch64|riscv64] [smp]
#
# One clean boot of a witness image (never a production build): the kernel with the direct-IpcCall
# oracle's provisioning and `ipc-lease1-witness`, init with its cell (selector 19). Three of init's
# threads, homed by the kernel (server and sender on CPU 1, caller on CPU 0), play IPC-SF01:
#
#   S  recv-v2 into A            -> A's acknowledgement published
#   C  NR 6 request X            -> the trap gate consumes A's ack; the drain is held (the window)
#   T  NR 1 PLAIN                -> wins receive A; the window sees A end, reads A's publication
#                                   state and replays the delayed restore, which must refuse
#   S  recv-v2 into B            -> B's acknowledgement published; the window closes
#   C  the stale drain resumes   -> must not deliver or touch B's lease; X is queued and S
#                                   receives it into B
#
# for ROUNDS rounds, then one ordinary direct request whose drain prints the kernel's seal. Needs
# two CPUs. The verdict comes from scripts/grade-ipc-lease1-witness.py. Raw serial log, normalized
# log and grader output are kept in $LOGDIR.
set -uo pipefail
cd "$(dirname "$0")/.."

ARCH=${1:-x86_64}
SMP=${2:-${QEMU_SMP:-2}}
case "$ARCH" in
  x86_64)
    ORACLE=x86-ipccall-direct-oracle; KNOB=yarm.x86_64_ipccall_direct_oracle=1
    BUILD_SCRIPT=scripts/build-qemu-x86_64-artifacts.sh
    SMOKE=scripts/qemu-x86_64-core-smoke.sh
    INITRAMFS_IMAGE=build-x86_64/initramfs-core.cpio
    DEST=build-x86_64/kernel_boot.elf
    NEEDS_OBJCOPY=0
    ;;
  aarch64)
    ORACLE=aarch64-ipccall-direct-oracle; KNOB=yarm.aarch64_ipccall_direct_oracle=1
    BUILD_SCRIPT=scripts/build-qemu-aarch64-artifacts.sh
    SMOKE=scripts/qemu-aarch64-core-smoke.sh
    INITRAMFS_IMAGE=build-aarch64/initramfs-core.cpio
    DEST=build-aarch64/yarm-aarch64.bin
    NEEDS_OBJCOPY=1
    ;;
  riscv64)
    ORACLE=riscv-ipccall-direct-oracle; KNOB=yarm.riscv_ipccall_direct_oracle=1
    BUILD_SCRIPT=scripts/build-qemu-riscv64-artifacts.sh
    SMOKE=scripts/qemu-riscv64-core-smoke.sh
    INITRAMFS_IMAGE=build-riscv64/initramfs-core.cpio
    DEST=build-riscv64/yarm-riscv64.bin
    NEEDS_OBJCOPY=1
    ;;
  *) echo "[ipc-lease1-witness][fail] unknown arch: $ARCH"; exit 1 ;;
esac

WITNESS_FEATURE=ipc-lease1-witness
FEATURE="$ORACLE,$WITNESS_FEATURE"
LOGDIR=${LOGDIR:-/tmp/ipc-lease1-witness-$ARCH-smp$SMP}
TIMEOUT_SECS=${TIMEOUT_SECS:-240}
ROUNDS=${ROUNDS:-4}
mkdir -p "$LOGDIR"
BOOT_LOG="$LOGDIR/boot.log"

fail=0
note() { echo "[ipc-lease1-witness] $*"; }
die()  { echo "[ipc-lease1-witness][fail] $*"; fail=1; }

if [[ "${SKIP_BUILD:-0}" != 1 ]]; then
  note "building base $ARCH artifacts with $WITNESS_FEATURE"
  BOOTSTRAP_FEATURE_ARGS="--no-default-features --features $WITNESS_FEATURE" \
    "$BUILD_SCRIPT" >"$LOGDIR/build.log" 2>&1 || die "base artifact build failed"

  note "rebuilding kernel_boot with $FEATURE"
  source scripts/lib/artifact-binding.sh
  if (( NEEDS_OBJCOPY )); then
    artifact_build_kernel "$ARCH" "--no-default-features --features $FEATURE" "${DEST%.bin}.elf" "$DEST" \
      >"$LOGDIR/kbuild.log" 2>&1 || die "feature kernel build failed"
  else
    artifact_build_kernel "$ARCH" "--no-default-features --features $FEATURE" "$DEST" \
      >"$LOGDIR/kbuild.log" 2>&1 || die "feature kernel build failed"
  fi
fi
if (( fail )); then
  echo "IPC_LEASE1_WITNESS_VERDICT arch=$ARCH smp=$SMP result=fail reason=build"
  exit 1
fi

note "booting QEMU -smp $SMP with yarm.ipc_lease1_witness=1"
env \
  KERNEL_IMAGE="$DEST" \
  ARTIFACT_REQUIRE="kernel=$FEATURE initramfs=$WITNESS_FEATURE" \
  INITRAMFS_IMAGE="$INITRAMFS_IMAGE" \
  KERNEL_CMDLINE="console=ttyS0 rdinit=/init $KNOB yarm.ipc_lease1_witness=1" \
  QEMU_SMP="$SMP" \
  LOGFILE="$BOOT_LOG" \
  SMOKE_LOG="$LOGDIR/smoke.log" \
  TIMEOUT_SECS="$TIMEOUT_SECS" \
  YARM_MODE_ISOLATION=0 \
  TERMINAL_IDLE_MARKER="IPCL1_WITNESS_DONE" \
  "$SMOKE" >"$LOGDIR/core-smoke.log" 2>&1
core_rc=$?
echo "$core_rc" >"$LOGDIR/core-smoke.rc"
grep -a -m1 'ARTIFACT_BINDING' "$LOGDIR/core-smoke.log" >"$LOGDIR/artifact-binding.txt" 2>/dev/null || true

[[ -s "$BOOT_LOG" ]] || { echo "IPC_LEASE1_WITNESS_VERDICT arch=$ARCH smp=$SMP result=fail reason=no_boot_log"; exit 1; }
NORM="$LOGDIR/boot.norm.log"
tr '\r' '\n' <"$BOOT_LOG" >"$NORM"
sha256sum "$BOOT_LOG" "$DEST" "$INITRAMFS_IMAGE" >"$LOGDIR/sha256.txt" 2>/dev/null || true

python3 -I scripts/grade-ipc-lease1-witness.py --self-test >"$LOGDIR/grader-self-test.txt" \
  || { echo "IPC_LEASE1_WITNESS_VERDICT arch=$ARCH smp=$SMP result=fail reason=grader_self_test"; exit 1; }
python3 -I scripts/grade-ipc-lease1-witness.py --arch "$ARCH" --smp "$SMP" --rounds "$ROUNDS" \
  --core-rc "$core_rc" "$NORM" | tee "$LOGDIR/grade.txt"
exit "${PIPESTATUS[0]}"
