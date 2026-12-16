#!/bin/bash
# IPC-LEASE1 hosted negative controls, each in its own worktree of the candidate.
# Usage: nc.sh <candidate-sha>   (sequential; one shared target dir, rebuilt per control)
set -u
C=$1; SP=/tmp/claude-0/s/237139476283/scratchpad; OUT=$SP/q2-out/NC
mkdir -p $OUT; : > $OUT/STATUS
export CARGO_TARGET_DIR=$SP/q2/targetNC
declare -A TESTS=(
  [NC1]="direct_ack_store::tests::lease1_release_after_consume_permanently_forbids_restore ipc_lease1::lease1_retired_receive_ack_is_not_resurrected_by_a_delayed_restore ipc_lease1::lease1_cancelled_receive_ack_is_retired_not_restored"
  [NC2]="ipc_lease1::lease1_stale_descriptor_cannot_claim_a_later_receive_into_the_same_buffers ipc_lease1::lease1_nr7_stale_descriptor_cannot_claim_a_later_receive_into_the_same_buffers"
  [NC3]="ipc_lease1::lease1_retryable_rollback_restores_the_live_receive_lease ipc_lease1::lease1_post_waiter_claim_rollback_restores_the_live_receive_lease"
  [NC4]="direct_ack_store::tests::lease1_stale_operations_never_touch_a_reused_slot"
)
for nc in NC1 NC2 NC3 NC4; do
  WT=$SP/q2/wt$nc
  cd /home/user/YARM; [[ -d $WT ]] || git worktree add --detach $WT $C >/dev/null 2>&1
  cd $WT; git checkout -q --detach $C; git checkout -q -- .
  python3 -I $SP/nc/apply.py $nc $WT > $OUT/$nc.apply.log 2>&1 || { echo "$nc apply_failed" >> $OUT/STATUS; continue; }
  git diff > $OUT/$nc.patch
  for t in ${TESTS[$nc]}; do
    n=${t##*::}
    cargo test -q --lib -- --test-threads=1 --exact "$(cargo test -q --lib -- --list 2>/dev/null | grep -E ": test$" | sed 's/: test$//' | grep -E "(^|::)${t}$" | head -1)" > $OUT/$nc.$n.log 2>&1
    rc=$?
    echo "$nc $t rc=$rc" >> $OUT/STATUS
  done
  git checkout -q -- .
done
echo DONE >> $OUT/STATUS
