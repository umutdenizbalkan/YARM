#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# VFS-FORK1 Q2 targeted qualification runner (predeclared-q2-2026-12-15.txt).
# One step at a time in a clean detached worktree at the candidate C; every step's output goes to
# its own log; summary.txt records command, rc and seconds; after each step the run directory is
# copied to the evidence branch, committed and pushed (a failed push is recorded and retried by
# the next step). Nothing is rerun in place; a failed step stays failed. Live steps are STRICT
# (QEMU_SMOKE_STRICT=1) and SMP2, each image built from C by the step that boots it.
# PHASE=A (hosted), B (live), AB (both; B runs whatever A's results).
S=/tmp/claude-0/s/237139476283/scratchpad
C=${C:?candidate}
RUN=${RUN:?run name}
PHASE=${PHASE:-AB}
O=$S/vf1-evidence/$RUN
W=$S/vf1-q
E=$S/vf1-ev
SUM=$O/summary.txt
mkdir -p $O
squeeze() { find "$O" -mindepth 2 -type f -size +5M ! -name '*.gz' -exec gzip -1 {} \; ; return 0; }
preserve() {
  local dst=$E/vfs-fork1/evidence/$RUN
  mkdir -p $dst
  ( cd $O && find . -type f | while read -r f; do
      [[ -f "$dst/$f" && ! "$f" -nt "$dst/$f" ]] && continue
      mkdir -p "$dst/$(dirname "$f")"
      if (( $(stat -c %s "$f") > 95*1024*1024 )); then
        echo "too large, not kept: $f $(stat -c %s "$f") $(sha256sum "$f" | cut -c1-64)" > "$dst/$f.NOTE.txt"
      else cp -p "$f" "$dst/$f"; fi
    done )
  git -C $E add -A vfs-fork1/evidence/$RUN >/dev/null 2>&1
  git -C $E -c user.name=Claude -c user.email=noreply@anthropic.com commit -q -m "VFS-FORK1 $RUN: $1

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>
Claude-Session: https://claude.ai/code/session_01QLpmtT4bLN2gX3DCKAXYp8" >/dev/null 2>&1
  local i ok=0
  for i in 1 2 3 4; do git -C $E push -q origin wip/vfs-fork1-evidence >/dev/null 2>&1 && { ok=1; break; }; sleep $((2**i)); done
  echo "preserve after: $1 pushed=$ok head=$(git -C $E rev-parse --short HEAD)" >> $SUM
}
step() {
  local name=$1; shift
  local por; por=$(git -C $W status --porcelain | wc -l)
  echo "=== $name [$(git -C $W rev-parse --short=12 HEAD) porcelain=$por]: $* (start $(date -u +%H:%M:%S))" >> $SUM
  local t0=$SECONDS
  ( cd $W && "$@" ) > $O/$name.log 2>&1
  local rc=$?
  echo "$name rc=$rc secs=$((SECONDS - t0)) free=$(df -h /tmp | awk 'NR==2{print $4}')" >> $SUM
  squeeze
  preserve "$name rc=$rc"
}
CT="env -u CARGO_TARGET_DIR cargo test"
STRICT="env -u CARGO_TARGET_DIR QEMU_SMOKE_STRICT=1"
echo "vf1 $RUN phase=$PHASE start $(date -u +%FT%TZ) C=$C runner=$(sha256sum $0 | cut -c1-16)" >> $SUM
git -C $W checkout -q --detach $C || { echo "cannot check out $C" >> $SUM; exit 1; }
[[ "$(git -C $W status --porcelain | wc -l)" == 0 ]] || { echo "candidate worktree not clean" >> $SUM; exit 1; }
echo "candidate $(git -C $W rev-parse HEAD) tree $(git -C $W rev-parse HEAD^{tree})" >> $SUM

if [[ "$PHASE" == *A* ]]; then
step X_scope bash -c "git diff --stat 65c0d18 $C | tail -3; git diff --name-only 65c0d18 $C"
step H1_fmt cargo fmt --all -- --check
step G1_contract_gate bash scripts/check-current-contracts.sh
step G2_doc_enforcement_abi bash scripts/check-contract-doc-enforcement.sh
step G3_proc_vfs_codec_freeze bash scripts/check-proc-vfs-codec-freeze.sh
step G4_service_arch_boundary bash scripts/check-service-arch-boundary.sh
step G5_service_domain_ownership bash scripts/check-service-domain-ownership.sh
step G6_kernel_arch_boundary bash scripts/check-kernel-arch-boundary.sh
step G7_tid_allocation_policy bash scripts/check-tid-allocation-policy.sh
step G8_shell_syntax bash -c 'for f in scripts/qemu-riscv64-core-smoke.sh scripts/qemu-x86_64-core-smoke.sh scripts/qemu-aarch64-core-smoke.sh scripts/qemu-vfs-perf-smoke.sh scripts/qemu-vfs-fd-witness-smoke.sh scripts/qemu-vfs-mount-witness-smoke.sh scripts/qemu-vfs-lifetime-witness-smoke.sh scripts/qemu-storage-transport-witness-smoke.sh; do bash -n $f && echo "ok $f" || { echo "BAD $f"; exit 1; }; done'
step H2_hosted_lib $CT -q --lib -- --test-threads=1
step H2_kernel_fork_cow $CT --lib -- --test-threads=1 fork cow
step H3_integration $CT -q --tests --no-fail-fast -- --test-threads=1
step H4_user_rt_lib $CT -q -p yarm-user-rt --lib
step H4_user_rt_fork_epoch $CT -p yarm-user-rt --test fork_epoch
step H4_user_rt_reply_settlement $CT -q -p yarm-user-rt --test reply_settlement
step H4_user_rt_unwind $CT -q -p yarm-user-rt --test startup_slots_guard_unwind
step H4_fs_servers_lib $CT -q -p yarm-fs-servers --lib
step H4_fs_servers_perf $CT -q -p yarm-fs-servers --lib --features vfs-perf-witness -- --test-threads=1
step H4_fs_servers_ring $CT -q -p yarm-fs-servers --lib --features vfs-perf-witness,vfs-ring-witness -- --test-threads=1
step H4_fs_servers_fork_e2e $CT -p yarm-fs-servers --lib --features vfs-perf-witness,vfs-ring-witness -- --test-threads=1 ring_e2e::fork_
step H4_driver_servers_lib $CT -q -p yarm-driver-servers --lib
step H4_driver_servers_witness $CT -q -p yarm-driver-servers --lib --features storage-transport-witness
step H4_crate_control_plane $CT -q -p yarm-control-plane-servers --lib --no-fail-fast
step H4_check_control_plane_features bash -c 'for f in "" vfs-request-trace vfs-perf-witness vfs-perf-witness,vfs-request-trace vfs-perf-witness,vfs-perf-nc-wrong-bytes vfs-perf-witness,vfs-nc-sync-router vfs-perf-witness,vfs-session-nc-relay vfs-perf-witness,vfs-session-nc-wrong-bytes vfs-perf-witness,vfs-ring-witness vfs-perf-witness,vfs-ring-witness,vfs-ring-nc-bell-per-op vfs-perf-witness,nr6-settle-witness vfs-perf-witness,nr6-settle-witness,nc-nr6-waiter-refuse vfs-perf-witness,nr6-settle-witness,nc-f3-direct-unclaimed vfs-perf-witness,nr6-settle-witness,nc-nr6-settle-unrelated vfs-perf-witness,vfs-ring-witness,vfs-fork-nc-window vfs-perf-witness,vfs-ring-witness,vfs-fork-nc-data-window vfs-perf-witness,vfs-ring-witness,vfs-fork-nc-ctrl-window; do echo "features=[$f]"; env -u CARGO_TARGET_DIR cargo check -q -p yarm-control-plane-servers ${f:+--features $f} || exit 1; done'
step H5_test_vfs_perf_scope $CT -q --test vfs_perf_scope
step H5_test_console_quiet_scope $CT -q --test vs1_console_quiet_scope
step H6_ring_grader_self_test python3 -I scripts/grade-vfs-ring.py --self-test
step H6_perf_grader_self_test python3 -I scripts/grade-vfs-perf.py --self-test
step X3_cross_target bash -c 'export CARGO_TARGET_DIR=$PWD/target-cross; for t in x86_64 aarch64 riscv64; do for fs in vfs-perf-witness,vfs-ring-witness,console-quiet vfs-perf-witness,vfs-ring-witness,console-quiet,vfs-fork-nc-window,vfs-fork-nc-data-window,vfs-fork-nc-ctrl-window vfs-perf-witness,console-quiet; do out=$(cargo check --target targets/$t-yarm-user-none.json -Z build-std=core,alloc,compiler_builtins,panic_abort -Z json-target-spec -p yarm-fs-servers -p yarm-control-plane-servers -p yarm-driver-servers --no-default-features --features $fs --bins 2>&1); echo "$out" | grep -E "^error" -A6; echo "$t [$fs] errors=$(echo "$out" | grep -c "^error")"; done; done'
step HC1_fs_nc_fork_window $CT -q -p yarm-fs-servers --lib --no-fail-fast --features vfs-perf-witness,vfs-ring-witness,vfs-fork-nc-window -- --test-threads=1 ring_e2e
step HC1_rt_nc_fork_window $CT -q -p yarm-user-rt --test fork_epoch --features nc-fork-window
step HC2_fs_nc_fork_data_window $CT -q -p yarm-fs-servers --lib --no-fail-fast --features vfs-perf-witness,vfs-ring-witness,vfs-fork-nc-data-window -- --test-threads=1 ring_e2e
step HC2_rt_nc_fork_data_window $CT -q -p yarm-user-rt --test fork_epoch --features nc-fork-data-window
step HC3_fs_nc_fork_ctrl_window $CT -q -p yarm-fs-servers --lib --no-fail-fast --features vfs-perf-witness,vfs-ring-witness,vfs-fork-nc-ctrl-window -- --test-threads=1 ring_e2e
step HC3_rt_nc_fork_ctrl_window $CT -q -p yarm-user-rt --test fork_epoch --features nc-fork-ctrl-window
rm -rf $W/target-cross
fi

if [[ "$PHASE" == *B* ]]; then
for t in x86_64 aarch64 riscv64; do
  step R_quiet_strict_smp2_$t $STRICT TIMEOUT_SECS=2400 LOGDIR=$O/R_quiet_$t scripts/qemu-vfs-perf-smoke.sh $t 2 ring-quiet
done
step N_nc-fork-window_strict_smp2_aarch64 $STRICT TIMEOUT_SECS=2400 LOGDIR=$O/N_nc-fork-window_aarch64 scripts/qemu-vfs-perf-smoke.sh aarch64 2 nc-fork-window
step S_sync_quiet_strict_smp2_x86_64 $STRICT TIMEOUT_SECS=2400 LOGDIR=$O/S_sync_quiet_x86_64 scripts/qemu-vfs-perf-smoke.sh x86_64 2 sync-quiet
fi
python3 -I $E/vfs-fork1/scripts/vf1_verdict.py $O > $O/VERDICT.txt 2>&1
echo "verdict rc=$? $(tail -1 $O/VERDICT.txt)" >> $SUM
preserve "verdict"
echo "vf1 $RUN phase=$PHASE end $(date -u +%FT%TZ)" >> $SUM
