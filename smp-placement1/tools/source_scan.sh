#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# SMP-PLACEMENT1 — the source-scan coverage of the audit (AI_AGENT_RULES §13.4).
# Usage: source_scan.sh <tree-at-4a5a5cc> <out-dir>
# Lists every site in src/ and crates/ that the audit's matrices had to account for. A site in a
# file or module that is test-only is tagged `test`, a feature-gated witness is tagged `witness`,
# and the rest `prod?`, which the audit then classified by reading the site.
set -euo pipefail
tree=$1
out=$2
mkdir -p "$out"
cd "$tree"

tag() {
  # file:line:text → tag<TAB>file:line<TAB>text
  awk -F: '{
    f=$1; l=$2; $1=""; $2=""; t=substr($0,3);
    k="prod?";
    if (f ~ /(^|\/)tests?(\/|\.rs$)|_tests?\.rs$|_tests\/|\/tests\.rs$|fixtures?\//) k="test";
    else if (f ~ /witness/) k="witness";
    printf "%s\t%s:%s\t%s\n", k, f, l, substr(t,1,160);
  }'
}

scan() {
  local name=$1 pattern=$2
  rg -n --no-heading -g '*.rs' "$pattern" src crates | tag | sort -k2,2V > "$out/$name.tsv" || true
  printf '%-26s total=%-4s prod?=%-4s witness=%-4s test=%s\n' "$name" \
    "$(wc -l < "$out/$name.tsv")" \
    "$(grep -c '^prod?' "$out/$name.tsv" || true)" \
    "$(grep -c '^witness' "$out/$name.tsv" || true)" \
    "$(grep -c '^test' "$out/$name.tsv" || true)"
}

{
  echo "# SMP-PLACEMENT1 source scan of $(git rev-parse --short HEAD 2>/dev/null || echo tree)"
  scan class_producers        'class: *(crate::kernel::task::)?TaskClass::(App|Driver|SystemServer)'
  scan class_matches          'TaskClass::(App|Driver|SystemServer)'
  scan enqueue_sites          '\.(enqueue_on_cpu|enqueue_balanced|enqueue_task_split|enqueue_on_cpu_split|enqueue_task|enqueue_woken_task|commit_enqueue_split)\('
  scan ap_admission           '(admit_ap_dispatch_split|admit_ap_pinned_dispatch_split|fn admit\(|AP_SCHED_ADMITTED)'
  scan home_writers           '(cpu_affinity *= *Some|cpu_affinity\.get_or_insert|fn bind_home_locked|fn fix_home_locked|fn set_task_home_cpu|fn smp_assign_task_home_cpu)'
  scan balanced_choice        '(balanced_choice_and_note|least_loaded\(|load_mirror\(|next_balance_cpu)'
  scan bootstrap_pin          '(should_pin|BOOTSTRAP_CPU_ID|bootstrap_cpu)'
  scan cpu_ceiling            '(PRODUCTION_CPU_CEILING|HANDOFF_SLOTS|QEMU_VIRT_HSM_SECONDARY_HART_LIMIT)'
  scan boot_params            '"yarm\.(sched_profile|sched_budget|sched_quantum_ticks|ap_user_dispatch|smp_ready|x86_ap_rust)'
  scan migration_words        '(fn (migrate|steal|rebalance)[a-z_]*|work_steal|load_balance\()'
  scan kthread_create         'kthread::create(_budgeted)?\('
} | tee "$out/SUMMARY.txt"
