#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan

set -euo pipefail

source "$(dirname "${BASH_SOURCE[0]}")/lib/verified-tests.sh"

if [[ "${1:-}" == "--fs-runtime-entrypoint" ]]; then
  verified_cases yarm-fs-servers lib tests::fs_server_bin_parity_guard_covers_expected_entrypoints
  cargo check -q -p yarm-fs-servers --bins
  echo "[ok] fs runtime-entrypoint boundary checks passed"
  exit 0
fi

if [[ "${1:-}" == "--driver-runtime-entrypoint" ]]; then
  verified_cases yarm-driver-servers lib tests::driver_server_bin_parity_guard_covers_expected_entrypoints
  cargo check -q -p yarm-driver-servers --bins
  echo "[ok] driver runtime-entrypoint boundary checks passed"
  exit 0
fi

if [[ "${1:-}" == "--network-runtime-entrypoint" ]]; then
  verified_cases yarm-network-servers lib tests::network_server_bin_parity_guard_covers_expected_entrypoints
  cargo check -q -p yarm-network-servers --bins
  echo "[ok] network runtime-entrypoint boundary checks passed"
  exit 0
fi

if [[ "${1:-}" == "--ui-runtime-entrypoint" ]]; then
  verified_cases yarm-ui-servers lib tests::ui_server_bin_parity_guard_covers_expected_entrypoints
  cargo check -q -p yarm-ui-servers --bins
  echo "[ok] ui runtime-entrypoint boundary checks passed"
  exit 0
fi

python3 scripts/check-crate-graph-boundary.py
bash scripts/check-service-arch-boundary.sh
bash scripts/check-boundary-milestone-freeze.sh
bash scripts/check-tid-allocation-policy.sh

# Structural compile checks for extracted server packages.
for pkg in \
  yarm-control-plane-servers \
  yarm-fs-servers \
  yarm-network-servers \
  yarm-driver-servers \
  yarm-ui-servers
  do
  cargo check -q -p "$pkg"
done

cargo check -q -p yarm-compat-servers --features posix-compat

echo "[ok] phase5 boundary gates passed"
