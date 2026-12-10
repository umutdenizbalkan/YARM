#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
#
# STORAGE-TRANSPORT1 — the LIVE registered sector transport witness (findings F09, F10, F11, F15),
# per architecture: client (init) → blkcache → the memory-backed block service, all resident.
#
# Usage: scripts/qemu-storage-transport-witness-smoke.sh [x86_64|aarch64|riscv64] [smp] [profile]
#   profile  witness            (default) graded by scripts/grade-storage-transport-witness.py
#            nc-poll-once       blkcache's backend exchange polls once and takes whatever arrives;
#                               the grader's F11 rule must fail
#            nc-cache-echo      blkcache absorbs registered writes; the WRITES rule must fail
#            nc-no-generation   registrations are not generation-checked; the REFUSE rule must fail
#
# One clean boot with every package built with `storage-transport-witness` (and the control's own
# feature). init (init/storage_transport_witness.rs) drives every step through the production
# processes, taking a kernel ledger checkpoint after each. It spawns one replacement block service
# (image 9) and one replacement blkcache (image 8), declared to the core smoke through
# WITNESS_EXTRA_INSTANCES; the grader requires exactly those two spawns. Logs are never edited: a
# failed run stays failed.
set -uo pipefail
cd "$(dirname "$0")/.."

ARCH=${1:-x86_64}
SMP=${2:-${QEMU_SMP:-2}}
PROFILE=${3:-witness}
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
  *) echo "[storage-transport-witness][fail] unknown arch: $ARCH"; exit 1 ;;
esac

case "$PROFILE" in
  witness)          FEATURES=storage-transport-witness; EXPECT_RULE= ;;
  nc-poll-once)     FEATURES=storage-transport-witness,storage-transport-nc-poll-once; EXPECT_RULE=F11 ;;
  nc-cache-echo)    FEATURES=storage-transport-witness,storage-transport-nc-cache-echo; EXPECT_RULE=WRITES ;;
  nc-no-generation) FEATURES=storage-transport-witness,storage-transport-nc-no-generation; EXPECT_RULE=REFUSE ;;
  *) echo "[storage-transport-witness][fail] unknown profile: $PROFILE"; exit 1 ;;
esac
# A strict x86_64 core smoke grades the timer-contract witness, so a strict x86_64 witness run
# builds it too (IPC-D2-RULE1).
if [[ "${QEMU_SMOKE_STRICT:-0}" == "1" && "$ARCH" == "x86_64" ]]; then
  FEATURES="$FEATURES,timer-contract-witness"
fi
LOGDIR=${LOGDIR:-/tmp/storage-transport-witness-$ARCH-smp$SMP-$PROFILE}
TIMEOUT_SECS=${TIMEOUT_SECS:-900}
mkdir -p "$LOGDIR"
BOOT_LOG="$LOGDIR/boot.log"

fail=0
note() { echo "[storage-transport-witness] $*"; }
die()  { echo "[storage-transport-witness][fail] $*"; fail=1; }
SEAL="STORAGE_TRANSPORT_WITNESS_SMOKE arch=$ARCH smp=$SMP profile=$PROFILE"

if [[ "${SKIP_BUILD:-0}" != 1 ]]; then
  note "building $ARCH artifacts with $FEATURES"
  BOOTSTRAP_FEATURE_ARGS="--no-default-features --features $FEATURES" \
    "$BUILD_SCRIPT" >"$LOGDIR/build.log" 2>&1 || die "artifact build failed"
fi
if (( fail )); then
  echo "$SEAL result=fail reason=build"
  exit 1
fi

# Lines this witness produces ON PURPOSE that a core smoke's generic scans flag (`WrongObject`),
# and nothing else; the grader's INJECTED rule requires each in exactly the count and identity the
# witness causes: the block services' four refused late replies (late, queue, backend replacement,
# owner exit), blkcache's one refused reply to the exited owner, and the kernel's pre-lock refusal
# of that reply (its caller is gone: IdentityMismatch; a refusal of a settled record is already
# excused by every core smoke), and the user runtime's companion line for each of the five refused
# replies (`settle_reply` logs every refused reply; the grader's COMPANION rule pairs each with its
# refusal, same TID and operation).
INJECTED='USER_LOG tid=[0-9]+ msg=VIRTIO_BLK_REPLY_REFUSED opcode=0x213 reply_cap=[0-9]+ err=WrongObject$'
INJECTED+='|USER_LOG tid=[0-9]+ msg=BLKCACHE_REPLY_REFUSED opcode=14 reply_cap=[0-9]+ err=WrongObject$'
INJECTED+='|USER_LOG tid=[0-9]+ msg=USER_RT_REPLY_SETTLED attempts=1 ok=0 err=Some\(WrongObject\)$'
INJECTED+='|IPCREPLY_DIRECT_REFUSED_PRE_LOCK record_index=[0-9]+ record_generation=[0-9]+ replier_tid=[0-9]+ terminal=IdentityMismatch reply_copies=0 caller_wakes=0 mutations=0 err=WrongObject result=ok$'
# VFS-RING1 recovery (tenth commit): the process manager's late reply to the supervisor's startup
# lifecycle query, zero or one per boot on every port (every riscv64 boot measured: the query's
# short bounded receive times out first). Its settled-reply line is excused above, its refusal here, only because the
# grader's PM_LATE rule (scripts/lib/pm-late-reply.py) accepts at most one, and only with its whole
# chain tied by record index and generation; the kernel's pre-lock refusal of that settled record
# is already excused by every core smoke.
INJECTED+='|USER_LOG tid=[0-9]+ msg=PM_REPLY_REFUSED opcode=12 err=WrongObject$'
INJECTED="${ST1_INJECTED_REGEX:-$INJECTED}"
# The x86_64 and RISC-V core smokes have no terminal-marker stop (they run QEMU to TIMEOUT_SECS;
# neither checks QEMU's exit status, which is reported only). Here a watcher stops this boot's QEMU
# ST1_STOP_AFTER_DONE_SECS after ST1_WITNESS_DONE reaches the log, and says so in stop.txt; the
# core smoke then grades the log as it does after a timeout. AArch64 stops on TERMINAL_IDLE_MARKER
# itself.
STOP_AFTER=${ST1_STOP_AFTER_DONE_SECS:-30}
watcher_pid=
if [[ "$ARCH" != "aarch64" && "$STOP_AFTER" != "0" ]]; then
  rm -f "$LOGDIR/stop.txt"
  (
    until [[ -f "$BOOT_LOG" ]] && grep -a -q 'ST1_WITNESS_DONE' "$BOOT_LOG"; do sleep 2; done
    sleep "$STOP_AFTER"
    for pid in $(pgrep -f "qemu-system-$ARCH .*-kernel $DEST" || true); do
      [[ "$(readlink "/proc/$pid/cwd")" == "$PWD" ]] || continue
      echo "stopped qemu pid=$pid ${STOP_AFTER}s after ST1_WITNESS_DONE at $(date -u +%FT%TZ)" >>"$LOGDIR/stop.txt"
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
  TERMINAL_IDLE_MARKER="ST1_WITNESS_DONE" \
  WITNESS_EXTRA_INSTANCES="8=1,9=1" \
  ${INJECTED:+WITNESS_BLOCKER_EXCLUDE_REGEX="$INJECTED"} \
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

python3 -I scripts/grade-storage-transport-witness.py --self-test >/dev/null \
  || { echo "$SEAL result=fail reason=grader_self_test"; exit 1; }
python3 -I scripts/grade-storage-transport-witness.py --arch "$ARCH" --smp "$SMP" --core-rc "$core_rc" \
  "$NORM" | tee "$LOGDIR/grade-storage.txt"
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
if (( rc != 0 )) && grep -q "^\[fail\] $EXPECT_RULE:" "$LOGDIR/grade-storage.txt"; then
  echo "$SEAL result=ok control_detected=1 rule=$EXPECT_RULE"
  exit 0
fi
echo "$SEAL result=fail control_detected=0 rule=$EXPECT_RULE grade_rc=$rc"
exit 1
