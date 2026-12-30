#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
#
# VM-SHARED2 — the LIVE fork-exclusion witness (doc/VM_SHARED_DESIGN.md §8.1, L1-L9), per
# architecture: init as the client, a fork child of init as the backend, a sibling thread on the
# other CPU, and one fork child per case. Between L7 and L8, VM-REAP1: a process that dies owning more
# than 32 distinct memory objects, twice, and the accounting of every process teardown in the cell.
# Between L6 and L7, VM-COPYOUT1: seven NR 18 into copy-on-write pages, two of them on CPU 1 while a fork
# is held on CPU 0, each asked once. After that, VM-COW-ORDER1: a store by a sibling, and two whole
# forks by it, inside a fork that is held on CPU 0; the two then fail. With smp=3 (x86_64) a third
# thread also stores through a translation from before the fork while the sibling's copy is in hand.
# Then VM-COPYOUT2: sixteen NR 2 and NR 5 into copy-on-write pages, two of them on CPU 1 while a fork is
# held on CPU 0, each made once and each owed its own message.
#
# Usage: scripts/qemu-vm-shared2-witness-smoke.sh [x86_64|aarch64|riscv64] [smp]
#
# One clean boot with every package built with `vm-shared2-witness`, graded twice: by the core smoke
# of that architecture and by scripts/grade-vm-shared2-witness.py. EXPECT_RULE=<rule> is for a
# negative control, whose one-change patch is applied to the tree beforehand: the run then passes
# only when the grader fails, and fails that rule. Logs are never edited: a failed run stays failed.
set -uo pipefail
cd "$(dirname "$0")/.."

ARCH=${1:-x86_64}
SMP=${2:-${QEMU_SMP:-2}}
EXPECT_RULE=${EXPECT_RULE:-}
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
  *) echo "[vm-shared2-witness][fail] unknown arch: $ARCH"; exit 1 ;;
esac

# scripts/qemu-vm-copyout3-witness-smoke.sh runs this script for its own image and grader.
WITNESS=${WITNESS:-vm-shared2-witness}
FEATURES=$WITNESS
GRADER=scripts/grade-$WITNESS.py
# A strict x86_64 core smoke grades the timer-contract witness, so a strict x86_64 witness run
# builds it too (IPC-D2-RULE1).
if [[ "${QEMU_SMOKE_STRICT:-0}" == "1" && "$ARCH" == "x86_64" ]]; then
  FEATURES="$FEATURES,timer-contract-witness"
fi
LOGDIR=${LOGDIR:-/tmp/$WITNESS-$ARCH-smp$SMP}
TIMEOUT_SECS=${TIMEOUT_SECS:-900}
mkdir -p "$LOGDIR"
BOOT_LOG="$LOGDIR/boot.log"
NAME=${WITNESS//-/_}
SEAL="${NAME^^}_SMOKE arch=$ARCH smp=$SMP expect_rule=${EXPECT_RULE:-none}"
note() { echo "[$WITNESS] $*"; }

python3 -I "$GRADER" --self-test >"$LOGDIR/self-test.txt" 2>&1 \
  || { echo "$SEAL result=fail reason=grader_self_test"; exit 1; }

if [[ "${SKIP_BUILD:-0}" != 1 ]]; then
  note "building $ARCH artifacts with $FEATURES"
  if ! BOOTSTRAP_FEATURE_ARGS="--no-default-features --features $FEATURES" \
    "$BUILD_SCRIPT" >"$LOGDIR/build.log" 2>&1; then
    echo "$SEAL result=fail reason=build"
    exit 1
  fi
fi

# What this witness does on purpose that a core smoke's generic scan for error names would flag:
# children ask NR 9 about the twelve excluded addresses, which their address spaces do not map
# (`UserMemoryFault`), and L7 injects one refused publication (`WrongObject`). The pattern names
# those addresses and that one unwind and nothing wider, and the grader's INJECTED rule requires
# each of these lines in exactly the number, and by the tasks, the cases cause. The kernel cuts a log
# line at its buffer's end, which can take the last letters of that unwind's closing word. L9's unhandled fault
# is not in it: only the RISC-V smoke rejects that marker, and its census owes exactly that one.
INJECTED='FUTEX_WAIT_SPLIT_DONE tid=100[0-9][0-9] addr=(973078528|974131200|974135296|974139392|974143488|976224256|976232448|976240640|976248832|978321408|978845696|978849792) result=value_check err=UserMemoryFault cpu=[0-2]$|FORK_TXN_UNWOUND child_tid=100[0-9][0-9] phase=publish err=WrongObject delegations_released=[0-9]+ clone_rollback=Some\(Restored \{ child_runs: [0-9]+, wp_runs: [0-9]+ \}\) reservation_restored=1 reservation_canc(e|el|ell|elle|elled)$'

# The last row of the parked witness sends a capability to a receiver whose process has no free slot. The kernel says so in
# one line, which that grader requires exactly once, for exactly that wait.
if [[ "$WITNESS" == vm-copyout3-witness ]]; then
  INJECTED="$INJECTED"'|PARKED_DELIVERY_REFUSED cpu=0 waiter_tid=100[0-9][0-9] endpoint=[0-9]+ wait_gen=[0-9]+ class=blocked_waiter_ordinary_cap why=NotReady\(CapabilityFull\)$'
fi

# As in the storage transport witness: x86_64 and RISC-V run QEMU to TIMEOUT_SECS, so a watcher
# stops this boot's QEMU once the witness is done and says so in stop.txt. AArch64 stops on
# TERMINAL_IDLE_MARKER itself.
STOP_AFTER=${STOP_AFTER_DONE_SECS:-15}
watcher_pid=
if [[ "$ARCH" != "aarch64" && "$STOP_AFTER" != "0" ]]; then
  rm -f "$LOGDIR/stop.txt"
  (
    until [[ -f "$BOOT_LOG" ]] && grep -a -q 'VS2_DONE' "$BOOT_LOG"; do sleep 1; done
    sleep "$STOP_AFTER"
    for pid in $(pgrep -f "qemu-system-$ARCH .*-kernel $DEST" || true); do
      [[ "$(readlink "/proc/$pid/cwd")" == "$PWD" ]] || continue
      echo "stopped qemu pid=$pid ${STOP_AFTER}s after VS2_DONE at $(date -u +%FT%TZ)" >>"$LOGDIR/stop.txt"
      kill "$pid"
    done
  ) &
  watcher_pid=$!
fi
rm -f "$BOOT_LOG"
note "booting QEMU -smp $SMP"
env \
  KERNEL_IMAGE="$DEST" \
  ARTIFACT_REQUIRE="kernel=$FEATURES initramfs=$FEATURES" \
  INITRAMFS_IMAGE="$INITRAMFS_IMAGE" \
  QEMU_SMP="$SMP" \
  LOGFILE="$BOOT_LOG" \
  SMOKE_LOG="$LOGDIR/smoke.log" \
  TIMEOUT_SECS="$TIMEOUT_SECS" \
  TERMINAL_IDLE_MARKER="VS2_DONE" \
  WITNESS_BLOCKER_EXCLUDE_REGEX="$INJECTED" \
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

python3 -I "$GRADER" --arch "$ARCH" --smp "$SMP" --core-rc "$core_rc" \
  "$NORM" | tee "$LOGDIR/grade.txt"
rc=${PIPESTATUS[0]}
if [[ -z "$EXPECT_RULE" ]]; then
  (( rc == 0 )) && { echo "$SEAL result=ok"; exit 0; }
  echo "$SEAL result=fail grade_rc=$rc"
  exit 1
fi
if (( rc != 0 )) && grep -q "^\[fail\] $EXPECT_RULE:" "$LOGDIR/grade.txt"; then
  echo "$SEAL result=ok control_detected=1"
  exit 0
fi
echo "$SEAL result=fail control_detected=0 grade_rc=$rc"
exit 1
