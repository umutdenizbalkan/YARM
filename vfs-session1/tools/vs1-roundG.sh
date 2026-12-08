#!/bin/bash
# Round G: the final candidate tree (2e both halves + 2f + C3), strict SMP2.
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
cd $S/vs1-c3
run(){ # name arch profile skipbuild
  local d=$S/vs1-runs/$1
  SKIP_BUILD=$4 QEMU_SMOKE_STRICT=1 TIMEOUT_SECS=${5:-900} LOGDIR=$d scripts/qemu-vfs-perf-smoke.sh $2 2 $3 > $d.out 2>&1
  local b=""; [ -s $d/boot.log ] && b=$(tr -d '\r' < $d/boot.log)
  echo "$1 $(grep -a VFS_PERF_SMOKE $d.out | tail -1 | cut -c1-110) startup=$(echo "$b" | grep -ac 'VP1_PHASE_BEGIN r=0 k=statx n=1') recv_fail=$(echo "$b" | grep -ac VFS_BACKEND_REPLY_RECV_FAIL) malformed=$(echo "$b" | grep -ac VFS_BACKEND_COMPLETION_MALFORMED) core=$(cat $d/core-smoke.rc 2>/dev/null)"
  [ -f $d/boot.log ] && gzip -f $d/boot.log
}
run G0-x86_64-sync-quiet x86_64 sync-quiet ""
for i in 1 2 3; do run G$i-x86_64-sync-quiet x86_64 sync-quiet 1; done
run G4-aarch64-sync-quiet aarch64 sync-quiet "" 2400
run G5-riscv64-sync-quiet riscv64 sync-quiet "" 4800
echo ROUND_G_DONE
