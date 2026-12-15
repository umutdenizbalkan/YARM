#!/bin/bash
# VFS-FORK1 baseline reproduction: ring-quiet strict SMP2 on x86_64 with the forkwin witness case,
# baseline runtime (no repair). Expected: r_forkwin check fails (stale WRITE/READ accepted).
cd /tmp/claude-0/s/237139476283/scratchpad/vf1 || exit 1
O=/tmp/claude-0/s/237139476283/scratchpad/vf1-evidence/precheck-${1:-x86_64}
mkdir -p $O
git rev-parse HEAD > $O/head.txt; git status --short > $O/worktree-status.txt; git diff > $O/worktree.diff
start=$(date +%s)
env -u CARGO_TARGET_DIR QEMU_SMOKE_STRICT=1 TIMEOUT_SECS=600 LOGDIR=$O/R_quiet scripts/qemu-vfs-perf-smoke.sh ${1:-x86_64} 2 ring-quiet > $O/smoke.out 2>&1
echo "rc=$? secs=$(( $(date +%s)-start ))" > $O/rc.txt
