#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
#
# VFS-PERF1 — the LIVE VFS benchmark, per architecture: what an ordinary client pays to use the
# resident synchronous VFS, and whether a held backend blocks a healthy mount (finding F12).
#
# Usage: scripts/qemu-vfs-perf-smoke.sh [x86_64|aarch64|riscv64] [smp] [profile]
#   profile  off               (default) VFS's per-request trace compiled out; graded by
#                              scripts/grade-vfs-perf.py with --trace-expect off
#            on                the same image plus `vfs-request-trace`; --trace-expect on
#            nc-trace-leak     the `on` image graded as `off` (a trace accidentally enabled in an
#                              image meant to measure without it); the grader's TRACE rule must fail
#            nc-wrong-bytes    the `off` image plus `vfs-perf-nc-wrong-bytes`: ramfs corrupts every
#                              37th READ completion and the clients stop checking bytes, so they
#                              report success; the grader's BYTES rule must fail
#   VFS-SESSION1 (kernel console mode; VFS trace off in each):
#            sync-verbose      the synchronous VFS route, kernel console as in every other image
#                              (the `off` image); --console-expect verbose
#            sync-quiet        the same image plus `console-quiet`: the kernel's diagnostics are
#                              suppressed before formatting and counted; --console-expect quiet.
#                              The core smoke's kernel-marker checks cannot pass without those
#                              diagnostics, so its rc is recorded, not graded (the strict
#                              correctness boots and D2 run on instrumented images)
#            nc-console-leak   the sync-verbose image graded as quiet; the CONSOLE rule must fail
#   VFS-SESSION1 cross-mount progress (graded with --progress-expect; every profile above runs the
#   progress witness too: "sync" names the client's synchronous call THROUGH VFS, which VFS now
#   serves on per-mount lanes):
#            nc-sync-router    the sync-quiet image plus `vfs-nc-sync-router`: VFS never starts its
#                              lanes and serves every request on its dispatcher (the router before
#                              VFS-SESSION1); --progress-expect sync; the PROGRESS rule must fail,
#                              and nothing else (each progress run is still well-formed). Quiet, so
#                              it differs from sync-quiet only in the router; a verbose build also
#                              trips the core smoke's U9-RX4 guard on the exit round (Y's call is
#                              still queued at the blocked VFS when Y exits: the kernel fails VFS's
#                              later receive closed, IPC_RECV_CAP_MATERIALIZE_FAILED; see the record)
#            nc-f16-leak       the sync-verbose image plus `vfs-nc-f16-leak`: the kernel keeps the
#                              dead reply capability of every refused reply (F16 unrepaired); the
#                              abandon witness's F16 rule must fail
#   VFS-SESSION1 (3/3) — every profile also runs the delegated-session witness (--direct-expect
#   on); its controls, each the sync-quiet image plus one feature, must fail one rule and only it:
#            nc-direct-relay   `vfs-session-nc-relay`: the client's direct reads go through VFS
#                              (DIRECT: VFS took part)
#            nc-direct-bytes   `vfs-session-nc-wrong-bytes`: ramfs corrupts every inline READ's
#                              first byte (DIRECT: a byte check)
#            nc-direct-nogen   `vfs-session-nc-no-generation`: a retired window name is served
#                              (D_FAILURES: stale registration)
#   VFS-RING1 — the queue-pair witness (init/vr1_ring.rs instead of PERF1's and SESSION1's phases;
#   graded by scripts/grade-vfs-ring.py, not grade-vfs-perf.py):
#            ring-quiet        `vfs-perf-witness,vfs-ring-witness,console-quiet`: acceptance, races,
#                              lifetime, fork, owner exit, and the benchmark (2 rounds x 9 cells x
#                              ring/rpc, 256 ops each); its core smoke rc is recorded, not graded
#            ring-verbose      the same without `console-quiet` (the strict, instrumented image; the
#                              benchmark runs one short round); graded on the core smoke too
#            nc-ring-lost-wake ring-quiet + `vfs-ring-nc-lost-wake`: WAKE must fail
#            nc-ring-drop-cqe  ring-quiet + `vfs-ring-nc-drop-cqe`: EXACT must fail
#            nc-ring-dup-cqe   ring-quiet + `vfs-ring-nc-dup-cqe`: EXACT must fail
#            nc-ring-bell-per-op ring-quiet + `vfs-ring-nc-bell-per-op`: COALESCE must fail (bytes stay
#                              correct)
#   VFS-FORK1 — registered windows across fork (the ring witness's forkwin case; FORKWIN must fail):
#            nc-fork-window    ring-quiet + `vfs-fork-nc-window`: a pre-fork window's direct
#                              READ/WRITE is no longer refused
#            nc-fork-data-window ring-quiet + `vfs-fork-nc-data-window`: pre-fork data window on a
#                              fresh pool and ring
#            nc-fork-ctrl-window ring-quiet + `vfs-fork-nc-ctrl-window`: a new ring on a pre-fork
#                              control window
#
# Trace mode, proven per run: VFS's `VFS_REQUEST_TRACE mode=` line, VFS's own NR 15 counter over
# every phase, the per-request markers inside each phase, and the trace format strings present in
# the built vfs_server binary (trace-binary.txt). The paired off/on images differ only by
# `vfs-request-trace`: same kernel, fixture, workload and CPU count.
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
PROFILE=${3:-off}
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

CONSOLE=verbose
PROGRESS=lanes
DIRECT=on
RING=0
case "$PROFILE" in
  off)            FEATURES=vfs-perf-witness; TRACE=off; EXPECT_RULE= ;;
  on)             FEATURES=vfs-perf-witness,vfs-request-trace; TRACE=on; EXPECT_RULE= ;;
  nc-trace-leak)  FEATURES=vfs-perf-witness,vfs-request-trace; TRACE=off; EXPECT_RULE=TRACE ;;
  nc-wrong-bytes) FEATURES=vfs-perf-witness,vfs-perf-nc-wrong-bytes; TRACE=off; EXPECT_RULE=BYTES ;;
  sync-verbose)   FEATURES=vfs-perf-witness; TRACE=off; EXPECT_RULE= ;;
  sync-quiet)     FEATURES=vfs-perf-witness,console-quiet; TRACE=off; CONSOLE=quiet; EXPECT_RULE= ;;
  nc-console-leak) FEATURES=vfs-perf-witness; TRACE=off; CONSOLE=quiet; EXPECT_RULE=CONSOLE ;;
  nc-sync-router) FEATURES=vfs-perf-witness,console-quiet,vfs-nc-sync-router; TRACE=off; CONSOLE=quiet; PROGRESS=sync; EXPECT_RULE=PROGRESS ;;
  nc-f16-leak)    FEATURES=vfs-perf-witness,vfs-nc-f16-leak; TRACE=off; EXPECT_RULE=F16 ;;
  nc-direct-relay) FEATURES=vfs-perf-witness,console-quiet,vfs-session-nc-relay; TRACE=off; CONSOLE=quiet; EXPECT_RULE=DIRECT ;;
  nc-direct-bytes) FEATURES=vfs-perf-witness,console-quiet,vfs-session-nc-wrong-bytes; TRACE=off; CONSOLE=quiet; EXPECT_RULE=DIRECT ;;
  nc-direct-nogen) FEATURES=vfs-perf-witness,console-quiet,vfs-session-nc-no-generation; TRACE=off; CONSOLE=quiet; EXPECT_RULE=D_FAILURES ;;
  ring-quiet)     FEATURES=vfs-perf-witness,vfs-ring-witness,console-quiet; TRACE=off; CONSOLE=quiet; RING=1; EXPECT_RULE= ;;
  ring-verbose)   FEATURES=vfs-perf-witness,vfs-ring-witness; TRACE=off; RING=1; EXPECT_RULE= ;;
  nc-ring-lost-wake) FEATURES=vfs-perf-witness,vfs-ring-witness,console-quiet,vfs-ring-nc-lost-wake; TRACE=off; CONSOLE=quiet; RING=1; EXPECT_RULE=WAKE ;;
  nc-ring-drop-cqe) FEATURES=vfs-perf-witness,vfs-ring-witness,console-quiet,vfs-ring-nc-drop-cqe; TRACE=off; CONSOLE=quiet; RING=1; EXPECT_RULE=EXACT ;;
  nc-ring-dup-cqe) FEATURES=vfs-perf-witness,vfs-ring-witness,console-quiet,vfs-ring-nc-dup-cqe; TRACE=off; CONSOLE=quiet; RING=1; EXPECT_RULE=EXACT ;;
  nc-ring-bell-per-op) FEATURES=vfs-perf-witness,vfs-ring-witness,console-quiet,vfs-ring-nc-bell-per-op; TRACE=off; CONSOLE=quiet; RING=1; EXPECT_RULE=COALESCE ;;
  nc-fork-window) FEATURES=vfs-perf-witness,vfs-ring-witness,console-quiet,vfs-fork-nc-window; TRACE=off; CONSOLE=quiet; RING=1; EXPECT_RULE=FORKWIN ;;
  nc-fork-data-window) FEATURES=vfs-perf-witness,vfs-ring-witness,console-quiet,vfs-fork-nc-data-window; TRACE=off; CONSOLE=quiet; RING=1; EXPECT_RULE=FORKWIN ;;
  nc-fork-ctrl-window) FEATURES=vfs-perf-witness,vfs-ring-witness,console-quiet,vfs-fork-nc-ctrl-window; TRACE=off; CONSOLE=quiet; RING=1; EXPECT_RULE=FORKWIN ;;
  # VR1-F2 (VFS-RING1 recovery): the directed settlement witness (kernel `nr6-settle-witness`) on the
  # verbose benchmark — SETTLE requires both disputed states caught and settled, no refusal — and
  # its control with the pre-repair refusal (`nc-nr6-waiter-refuse`), which must fail SETTLE.
  sync-settle)    FEATURES=vfs-perf-witness,nr6-settle-witness; TRACE=off; EXPECT_RULE= ;;
  nc-sync-settle-refuse) FEATURES=vfs-perf-witness,nr6-settle-witness,nc-nr6-waiter-refuse; TRACE=off; EXPECT_RULE=SETTLE ;;
  # Its second control: the claimed-receiver probe's held claim is offered another call's
  # settlement and the paired caller is withheld (`nc-nr6-settle-unrelated`). The hold must stay
  # armed to its bound; only that signature fails SETTLE (anything else fails CONTROL: not detected).
  nc-sync-settle-unrelated) FEATURES=vfs-perf-witness,nr6-settle-witness,nc-nr6-settle-unrelated; TRACE=off; EXPECT_RULE=SETTLE ;;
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
echo "features=$FEATURES trace_expect=$TRACE console_expect=$CONSOLE progress_expect=$PROGRESS direct_expect=$DIRECT ring=$RING" >"$LOGDIR/features.txt"
# The built VFS binary's own evidence: how many per-request trace format strings it carries (0 when
# the trace is compiled out).
VFS_BIN="build-$ARCH/rootfs/sbin/vfs_server"
if [[ -f "$VFS_BIN" ]]; then
  trace_strings=$(grep -a -o -E 'VFS_(FORWARD_CALL op=|BACKEND_REPLY op=|RECV_GOT_MSG opcode=|ROUTE_LOOKUP path=|FD_OPEN tgid=)' "$VFS_BIN" | wc -l)
else
  trace_strings=-1
fi
echo "vfs_server=$VFS_BIN trace_format_strings=$trace_strings sha256=$(sha256sum "$VFS_BIN" 2>/dev/null | cut -c1-64)" >"$LOGDIR/trace-binary.txt"

# The x86_64 and RISC-V core smokes run QEMU to TIMEOUT_SECS; a watcher stops this boot's QEMU
# VP1_STOP_AFTER_SEAL_SECS after VP1_SEAL reaches the log, and says so in stop.txt. AArch64 stops
# on TERMINAL_IDLE_MARKER itself, and its core smoke bounds QEMU by IDLE_MAX_SECS (default 180 s,
# sized for the plain boot): it gets the same TIMEOUT_SECS bound as the other ports, so a verbose
# benchmark or control boot is not cut off while it still runs (VFS-SESSION1 dev boot
# k2dev2-aarch64-nc-f16-leak: stopped at 180 s mid-benchmark, status=124).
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
# Lines this image produces ON PURPOSE that the AArch64 core smoke's blocker scan flags (WrongObject,
# InvalidCapability), all consequences of the callers the progress witness abandons:
#   * VFS's late reply to each (the timeout and exit rounds, the direct witness's timed-out OPEN
#     handoff) is refused by the kernel, and VFS logs that twice (the runtime's settled reply and
#     VFS's own refusal);
#   * in the exit round, whose two callers exit before VFS answers, VFS's caller-session lookup for
#     each fails, and a late reply whose record the kernel already recycled is refused pre-lock
#     (terminal=IdentityMismatch).
# grade-vfs-perf.py's REFUSED rule requires every one from VFS's threads, exactly one refused reply
# per abandoned caller and one session failure per exited caller (inside the exit round) under
# lanes, so this exclusion cannot hide anything else.
REFUSED_LATE='USER_RT_REPLY_SETTLED attempts=1 ok=0 err=Some\(WrongObject\)$'
REFUSED_LATE+='|VFS_CLIENT_REPLY_REFUSED reply_cap=[0-9]+ err=WrongObject$'
REFUSED_LATE+='|VFS_CALLER_SESSION_FAIL reply_cap=[0-9]+ err=InvalidCapability$'
# VFS-RING1 recovery (tenth commit): the process manager's late reply to the supervisor's startup
# lifecycle query, zero or one per boot on every port (every riscv64 boot measured: the query's
# short bounded receive times out first). Its settled-reply line is excused above, its refusal here, only because the
# grader's PM_LATE rule (scripts/lib/pm-late-reply.py) accepts at most one, and only with its whole
# chain tied by record index and generation; the kernel's pre-lock refusal of that settled record
# is already excused by every core smoke.
REFUSED_LATE+='|PM_REPLY_REFUSED opcode=12 err=WrongObject$'
REFUSED_LATE+='|IPCREPLY_DIRECT_REFUSED_PRE_LOCK record_index=[0-9]+ record_generation=[0-9]+ replier_tid=[0-9]+ terminal=IdentityMismatch reply_copies=0 caller_wakes=0 mutations=0 err=WrongObject result=ok$'
# Extra image-11 (ramfs_srv) instances: mount B and three clients, plus the clients the witnesses
# let exit — SESSION1's two exit-round clients and its direct owner-exit client (6); VFS-RING1's
# one owner-exit client (5).
EXTRA_INSTANCES="11=6"
(( RING )) && EXTRA_INSTANCES="11=5"
note "booting QEMU -smp $SMP"
env \
  KERNEL_IMAGE="$DEST" \
  ARTIFACT_REQUIRE="kernel=$FEATURES initramfs=$FEATURES" \
  INITRAMFS_IMAGE="$INITRAMFS_IMAGE" \
  QEMU_SMP="$SMP" \
  LOGFILE="$BOOT_LOG" \
  SMOKE_LOG="$LOGDIR/smoke.log" \
  TIMEOUT_SECS="$TIMEOUT_SECS" \
  IDLE_MAX_SECS="$TIMEOUT_SECS" \
  TERMINAL_IDLE_MARKER="VP1_SEAL" \
  WITNESS_EXTRA_INSTANCES="$EXTRA_INSTANCES" \
  WITNESS_BLOCKER_EXCLUDE_REGEX="$REFUSED_LATE" \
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

# A quiet image prints none of the kernel diagnostics the core smoke checks: its rc is recorded
# (core-smoke.rc), not graded. Every other image is graded on it.
CORE_ARG=(--core-rc "$core_rc")
[[ "$FEATURES" == *console-quiet* ]] && CORE_ARG=()
if (( RING )); then
  python3 -I scripts/grade-vfs-ring.py --self-test >/dev/null \
    || { echo "$SEAL result=fail reason=grader_self_test"; exit 1; }
  python3 -I scripts/grade-vfs-ring.py --arch "$ARCH" --smp "$SMP" "${CORE_ARG[@]}" \
    --features "$FEATURES" --console-expect "$CONSOLE" \
    --samples-out "$LOGDIR/samples.json" "$NORM" | tee "$LOGDIR/grade-perf.txt"
  rc=${PIPESTATUS[0]}
else
python3 -I scripts/grade-vfs-perf.py --self-test >/dev/null \
  || { echo "$SEAL result=fail reason=grader_self_test"; exit 1; }
# IPC-SEAL2: every positive profile must carry one clean direct-IPC seal. A control states its own
# expected failure, so it is only held to a well-formed record.
IPC_SEAL=require
[[ -n "$EXPECT_RULE" ]] && IPC_SEAL=observe
python3 -I scripts/grade-vfs-perf.py --arch "$ARCH" --smp "$SMP" "${CORE_ARG[@]}" \
  --features "$FEATURES" --trace-expect "$TRACE" --console-expect "$CONSOLE" --progress-expect "$PROGRESS" --direct-expect "$DIRECT" \
  --binary-trace-strings "$trace_strings" --ipc-seal "$IPC_SEAL" \
  --samples-out "$LOGDIR/samples.json" "$NORM" | tee "$LOGDIR/grade-perf.txt"
rc=${PIPESTATUS[0]}
fi
if [[ -z "$EXPECT_RULE" ]]; then
  if (( rc == 0 )); then
    echo "$SEAL result=ok"
    exit 0
  fi
  echo "$SEAL result=fail grade_rc=$rc"
  exit 1
fi
# A negative control passes only when the grader fails, and fails for the rule it targets. The
# sync-router control must fail PROGRESS and nothing else (its progress runs are well-formed).
others=$(grep '^\[fail\] ' "$LOGDIR/grade-perf.txt" | grep -v "^\[fail\] $EXPECT_RULE:" | wc -l)
if [[ "$EXPECT_RULE" == PROGRESS ]] && (( others > 0 )); then
  echo "$SEAL result=fail control_detected=0 rule=$EXPECT_RULE other_failures=$others grade_rc=$rc"
  exit 1
fi
# A control whose own mechanism did not run is never a detection: the grader says so with CONTROL
# (VR1-F2: the unrelated-settlement control's probe must pair and hold before its signature counts).
if grep -q '^\[fail\] CONTROL:' "$LOGDIR/grade-perf.txt"; then
  echo "$SEAL result=fail control_detected=0 rule=$EXPECT_RULE control_not_run=1 grade_rc=$rc"
  exit 1
fi
if (( rc != 0 )) && grep -q "^\[fail\] $EXPECT_RULE:" "$LOGDIR/grade-perf.txt"; then
  echo "$SEAL result=ok control_detected=1 rule=$EXPECT_RULE"
  exit 0
fi
echo "$SEAL result=fail control_detected=0 rule=$EXPECT_RULE grade_rc=$rc"
exit 1
