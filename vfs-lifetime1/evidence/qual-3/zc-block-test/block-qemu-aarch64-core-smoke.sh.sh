ZC_FAIL_TOTAL=$(tr '\r' '\n' <"$LOGFILE" | { rg -a "PM_ELF_ZC_FAIL" 2>/dev/null || true; } \
| { if [[ -n "${WITNESS_ZC_FAIL_EXCLUDE_REGEX:-}" ]]; then rg -a -v -e "$WITNESS_ZC_FAIL_EXCLUDE_REGEX" || true; else cat; fi; } \
| wc -l)
if [[ -n "${WITNESS_ZC_FAIL_EXCLUDE_REGEX:-}" ]]; then
echo "[info] Phase 3B: PM_ELF_ZC_FAIL lines excused by the witness: $(tr '\r' '\n' <"$LOGFILE" | rg -a -c -e "$WITNESS_ZC_FAIL_EXCLUDE_REGEX" 2>/dev/null || echo 0)"
fi
if [[ "$ZC_FAIL_TOTAL" -eq 0 ]]; then
echo "[ok] Phase 3B: PM_ELF_ZC_FAIL count=0"
else
echo "[error] Phase 3B: PM_ELF_ZC_FAIL count=${ZC_FAIL_TOTAL} (ZC loader errors detected)"
echo STRICT_EXIT
fi
