#!/bin/bash
# IPC-LEASE1 qual-2 hosted negative controls NC1..NC5, one at a time in ONE worktree of the
# candidate, reset between controls. Usage: nc2.sh <candidate-sha>
set -u
C=$1; SP=/tmp/claude-0/s/237139476283/scratchpad; OUT=$SP/q2-out/NC2; WT=$SP/q2/wtNC
mkdir -p $OUT; : > $OUT/STATUS
export CARGO_TARGET_DIR=$SP/q2/targetNC
declare -A TESTS=(
  [NC1]="direct_ack_store::tests::lease1_release_after_consume_permanently_forbids_restore ipc_lease1::lease1_retired_receive_ack_is_not_resurrected_by_a_delayed_restore ipc_lease1::lease1_cancelled_receive_ack_is_retired_not_restored"
  [NC2]="ipc_lease1::lease1_stale_descriptor_cannot_claim_a_later_receive_into_the_same_buffers ipc_lease1::lease1_nr7_stale_descriptor_cannot_claim_a_later_receive_into_the_same_buffers"
  [NC3]="ipc_lease1::lease1_retryable_rollback_restores_the_live_receive_lease ipc_lease1::lease1_post_waiter_claim_rollback_restores_the_live_receive_lease"
  [NC4]="direct_ack_store::tests::lease1_stale_operations_never_touch_a_reused_slot"
  [NC5]="ipc_lease1::lease1_a_removal_cannot_land_between_the_publication_check_and_its_commit ipc_lease1::lease1_nr7_a_removal_cannot_land_between_the_publication_check_and_its_commit"
)
cd /home/user/YARM; [[ -d $WT ]] || git worktree add --detach $WT $C >/dev/null 2>&1
cd $WT
for nc in NC1 NC2 NC3 NC4 NC5; do
  git checkout -q --detach $C; git checkout -q -- .
  echo "$nc head=$(git rev-parse --short=12 HEAD) porcelain=$(git status --porcelain | wc -l)" >> $OUT/STATUS
  python3 -I $SP/nc/apply2.py $nc $WT > $OUT/$nc.apply.log 2>&1 || { echo "$nc apply_failed" >> $OUT/STATUS; continue; }
  git diff > $OUT/$nc.patch
  for t in ${TESTS[$nc]}; do
    n=${t##*::}
    full=$(cargo test -q --lib -- --list 2>/dev/null | grep -E ": test$" | sed 's/: test$//' | grep -E "(^|::)${t}$" | head -1)
    cargo test -q --lib -- --test-threads=1 --exact "$full" > $OUT/$nc.$n.log 2>&1
    echo "$nc $t rc=$? full=$full" >> $OUT/STATUS
  done
done
git checkout -q -- .
echo DONE >> $OUT/STATUS
