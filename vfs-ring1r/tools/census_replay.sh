#!/usr/bin/env bash
# usage: replay.sh REPO LOG(.gz) BINDING_FILE — the RISC-V census + registration obligation of REPO's
# core smoke over one archived boot, with the workload derived from its own verified binding.
set -uo pipefail
REPO=$1 SRC=$2 BFILE=$3
BIND=$(grep -m1 '^ARTIFACT_BINDING ' "$BFILE")
W=$(python3 -I "$REPO/scripts/riscv64-workload-obligations.py" profile --binding "$BIND" | sed -n 's/^RISCV_WORKLOAD profile=//p')
[[ -n $W ]] || { echo "REPLAY no-profile"; exit 2; }
TMP=$(mktemp -d "${TMPDIR:-/tmp}/replay.XXXXXX"); trap 'rm -rf "$TMP"' EXIT
LOG=$TMP/boot.log
case $SRC in *.gz) zcat "$SRC" > "$LOG";; *) cp "$SRC" "$LOG";; esac
SMOKE="$REPO/scripts/qemu-riscv64-core-smoke.sh"
body_c=$(awk '/^riscv64_split_census\(\) \{/{p=1} /^# END riscv64_split_census/{p=0} p' "$SMOKE")
body_r=$(awk '/^riscv64_registration_obligation\(\) \{/{p=1} /^# END riscv64_registration_obligation/{p=0} p' "$SMOKE")
echo "REPLAY workload=$W"
for call in riscv64_split_census riscv64_registration_obligation; do
  body=$body_c; [[ $call == riscv64_registration_obligation ]] && body=$body_r
  BIND="$BIND" bash -c "set -euo pipefail
$body
failures=0
TERMINAL_FAULT_ORACLE=0
RISCV_WORKLOAD=$W
rv_binding_out=\$BIND
RV_SCRIPT_DIR=$REPO/scripts
riscv_service_chain_owed=1
$call \"\$1\"
echo \"FAILURES[$call]=\$failures\"" graded "$LOG" 2>&1 | grep -a -E '^\[fail\]|^RISCV_WORKLOAD_OBLIGATIONS|^FAILURES|census'
done
