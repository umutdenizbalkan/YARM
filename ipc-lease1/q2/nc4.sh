#!/bin/bash
SP=/tmp/claude-0/s/237139476283/scratchpad; OUT=$SP/q2-out/NC; WT=$SP/q2/wtNC4; export CARGO_TARGET_DIR=$SP/q2/targetNC
cd $WT; git checkout -q -- .; git rev-parse HEAD > $OUT/NC4.head
python3 -I $SP/nc/apply.py NC4 $WT > $OUT/NC4.apply.log 2>&1 || { echo "NC4 apply_failed(attempt2)" >> $OUT/STATUS; exit 1; }
git diff > $OUT/NC4.patch
cargo test -q --lib -- --test-threads=1 --exact kernel::direct_ack_store::tests::lease1_stale_operations_never_touch_a_reused_slot > $OUT/NC4.lease1_stale_operations_never_touch_a_reused_slot.log 2>&1
echo "NC4(attempt2) direct_ack_store::tests::lease1_stale_operations_never_touch_a_reused_slot rc=$?" >> $OUT/STATUS
git checkout -q -- .
