#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# IPC-SEAL1 Q1 — runs every predeclared check (Q1-PREDECLARATION.md) exactly once.
# usage: q1.sh <repo-with-archives> <candidate-tree> <evidence-dir> <cargo-target-dir> <baseline>
set -u
REPO=$1; CAND=$2; EV=$3; TGT=$4; BASE=$5
OUT=$EV/q1; mkdir -p "$OUT"
T0=$(date +%s)
rc_all=0
step() { echo "=== $1 $(date -u +%H:%M:%S)"; }
res() { echo "$1 $2 $3" | tee -a "$OUT/RESULTS.txt"; [ "$2" = PASS ] || rc_all=1; }
: > "$OUT/RESULTS.txt"
echo "candidate=$(git -C "$CAND" rev-parse HEAD) baseline=$BASE" | tee "$OUT/IDENTITY.txt"

step Q1.1
ok=1; summ=""
for f in direct_ack_store direct_ipc_counters direct_ack_census terminal_ownership direct_disposition direct_eligibility; do
  (cd "$CAND" && env CARGO_TARGET_DIR="$TGT" cargo test -q --lib -- --test-threads=1 "$f") > "$OUT/H_$f.log" 2>&1
  r=$?; line=$(grep -E "^test result:" "$OUT/H_$f.log" | tail -1)
  n=$(echo "$line" | sed -nE 's/.* ([0-9]+) passed.*/\1/p')
  summ="$summ $f:rc=$r:passed=${n:-0}"
  { [ $r -eq 0 ] && [ "${n:-0}" -ge 1 ] && echo "$line" | grep -q "test result: ok"; } || ok=0
done
res Q1.1 $([ $ok = 1 ] && echo PASS || echo FAIL) "$summ"

step Q1.2
(cd "$CAND" && env CARGO_TARGET_DIR="$TGT" cargo test -q --test d2_publish_race_checker) > "$OUT/H_d2_integration.log" 2>&1; r1=$?
(cd "$CAND" && python3 -I scripts/check-d2-publish-race.py --self-test scripts/fixtures/d2-publish-race/*.txt) > "$OUT/H_d2_self_test.log" 2>&1; r2=$?
res Q1.2 $([ $r1 = 0 ] && [ $r2 = 0 ] && grep -q "result=ok" "$OUT/H_d2_self_test.log" && echo PASS || echo FAIL) \
  "integration_rc=$r1 self_test_rc=$r2 $(tail -1 "$OUT/H_d2_self_test.log")"

step Q1.3-Q1.5
python3 -I "$EV/tools/run_sample.py" "$REPO" "$EV/sample.tsv" "$OUT/sample" > "$OUT/sample.log" 2>&1
python3 -I "$EV/tools/table.py" "$OUT/sample" > "$OUT/TABLE.tsv"
python3 -I "$EV/tools/d2_controls.py" "$CAND" "$OUT/S6_CONTROLS.tsv" > "$OUT/d2_controls.log" 2>&1
python3 -I "$EV/tools/q1_check.py" "$OUT/sample" "$OUT/S6_CONTROLS.tsv" "$EV/sample.tsv" > "$OUT/q1_check.log" 2>&1
while read -r id verdict rest; do res "$id" "$verdict" "$rest"; done < "$OUT/q1_check.log"

step Q1.6
python3 -I "$EV/tools/ack_model.py" > "$OUT/ack_model.log" 2>&1; r=$?
m4=$(grep "M4_release_before_restore" "$OUT/ack_model.log")
m2=$(grep "M2_recordfull" "$OUT/ack_model.log")
ok=0
[ $r = 0 ] && echo "$m2" | grep -q "excess=1.consume-rac=1" && echo "$m4" | grep -q "endpoint_live=1" \
  && echo "$m4" | grep -q "stale_descriptor=1" && ok=1
res Q1.6 $([ $ok = 1 ] && echo PASS || echo FAIL) "$(tail -1 "$OUT/ack_model.log")"

step Q1.7
changed=$(git -C "$CAND" diff --name-only "$BASE" HEAD | sort | tr '\n' ' ')
untracked=$(git -C "$REPO" status --porcelain --untracked-files=all | sort | tr '\n' ' ')
want_u="?? doc/YARM_BUGS_AND_LESSONS.md ?? doc/YARM_CHATGPT_RECONCILIATION.md ?? doc/YARM_DEVELOPMENT_HISTORY.md ?? doc/YARM_KERNEL_UNLOCK_HISTORY.md ?? doc/YARM_MASTER_CONTEXT_SEED.md ?? doc/YARM_RECOVERY_SOURCES.md ?? doc/YARM_STAGE_LEDGER.md "
res Q1.7 $([ "$changed" = "doc/IPC_SEAL_AUDIT.md doc/KERNEL_UNLOCKING.md " ] && [ "$untracked" = "$want_u" ] && echo PASS || echo FAIL) \
  "changed=[$changed] untracked=[$untracked]"

echo "Q1 secs=$(( $(date +%s) - T0 )) result=$([ $rc_all = 0 ] && echo PASS || echo FAIL)" | tee -a "$OUT/RESULTS.txt"
exit $rc_all
