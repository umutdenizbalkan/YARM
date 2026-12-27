#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0

set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib/search.sh"

bad=0

compat=".github/workflows/compat-gates.yml"
smoke=".github/workflows/core-qemu-smoke.yml"

for wf in "$compat" "$smoke"; do
  if [[ ! -f "$wf" ]]; then
    echo "[fail] missing workflow: $wf"
    bad=1
  fi
done

if [[ "$bad" -ne 0 ]]; then
  exit 1
fi

if ! search "pull_request:" "$compat"; then
  echo "[fail] compat-gates workflow must run on pull_request"
  bad=1
fi
if ! search "core-profile:" "$compat"; then
  echo "[fail] compat-gates workflow must include core-profile job"
  bad=1
fi
if ! search "posix-compat-profile:" "$compat"; then
  echo "[fail] compat-gates workflow must include posix-compat-profile job"
  bad=1
fi
if ! search "phase5-boundary-gates:" "$compat"; then
  echo "[fail] compat-gates workflow must include phase5-boundary-gates job"
  bad=1
fi
if ! search "tid-allocation-policy-gates:" "$compat"; then
  echo "[fail] compat-gates workflow must include tid-allocation-policy-gates job"
  bad=1
fi

if ! search "pull_request:" "$smoke"; then
  echo "[fail] core-qemu-smoke workflow must run on pull_request"
  bad=1
fi

smoke_jobs=0
for job in x86_64-core-smoke aarch64-core-smoke riscv64-core-smoke; do
  if search "^  ${job}:" "$smoke"; then
    smoke_jobs=$((smoke_jobs + 1))
  fi
done
if [[ "$smoke_jobs" -lt 1 ]]; then
  echo "[fail] core-qemu-smoke must include at least one architecture smoke job"
  bad=1
fi

if [[ "$bad" -ne 0 ]]; then
  exit 1
fi

# CI-RESTORE1: and no job may pass without checking anything (missing tool, empty test selection,
# failure hidden by a pipe).
python3 -I "$(dirname "${BASH_SOURCE[0]}")/ci/check-workflows.py"

echo "[ok] CI workflow enforcement checks passed"
