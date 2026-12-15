#!/bin/bash
# survey_one.sh REF DIR OUTDIR: filtered census-relevant lines of one archived boot.
G=${GITDIR:-.}; REF=$1 D=$2 OUT=$3
label=$(echo "${REF:0:7}:$D" | sed 's|[/:]|__|g')
f=$(git -C $G ls-tree --name-only "$REF" "$D/" | grep -E '/boot\.log(\.gz)?$' | head -1)
{ case $f in *.gz) git -C $G show "$REF:$f" | zcat;; *) git -C $G show "$REF:$f";; esac; } | tr '\r' '\n' | \
 grep -a -E '^(IPCCALL_|SPAWN_THREAD_SPLIT_OK|SPAWN_FROM_MO_OK|YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=(6|12|16|31|29|23) |EXIT_TASK_|FORK_TXN|RISCV_SPLIT_FINALIZE_OK|REPLY_CAP_RANK_SEAM_BEGIN|DISPATCH_POST_WORK_FAIL|QUEUE_ADVANCING_DISPATCH_DEFERRED reason=exit)|USER_LOG tid=[0-9]+ msg=(VFS_SRV_ENTRY|VFS_LANE_START|VFS_MOUNT_LANE|VP1_|VS1_|VR1_|VC1C_|VL1_|ST1_|INIT_RAMFS_SPAWN_OK|INIT_BLKCACHE_SPAWN_V5_CALL_RETURN|RAMFS_SRV|PM_ST1|VF1_)' > $OUT/$label.txt
