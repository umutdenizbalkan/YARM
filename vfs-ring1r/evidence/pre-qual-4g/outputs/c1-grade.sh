#!/usr/bin/env bash
# usage: grade.sh REPO LOG BINDING_LINE  — the census + registration obligation, as the census test runs them
set -uo pipefail
REPO=$1 LOG=$2 BIND=$3
SMOKE="$REPO/scripts/qemu-riscv64-core-smoke.sh"
body_c=$(awk '/^riscv64_split_census\(\) \{/{p=1} /^# END riscv64_split_census/{p=0} p' "$SMOKE")
body_r=$(awk '/^riscv64_registration_obligation\(\) \{/{p=1} /^# END riscv64_registration_obligation/{p=0} p' "$SMOKE")
for call in riscv64_split_census riscv64_registration_obligation; do
  body=$body_c; [[ $call == riscv64_registration_obligation ]] && body=$body_r
  bash -c "set -euo pipefail
$body
failures=0
TERMINAL_FAULT_ORACLE=0
RISCV_WORKLOAD=vfs-perf-witness
rv_binding_out='$BIND'
RV_SCRIPT_DIR=$REPO/scripts
riscv_service_chain_owed=1
$call \"\$1\"
echo \"FAILURES[$call]=\$failures\"" graded "$LOG" 2>&1
done
