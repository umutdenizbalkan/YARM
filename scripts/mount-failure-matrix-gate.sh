#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan

# Mount fallback telemetry and the failure matrix, with and without the FAT fallback, on init's
# current mount plan (crates/yarm-control-plane-servers/tests/mount_failure_matrix.rs).
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib/verified-tests.sh"

verified_cases yarm-control-plane-servers test:mount_failure_matrix \
  deterministic_mount_fallback_telemetry_is_reported \
  mount_failure_matrix_without_fallback_fails_all_fail_points \
  mount_failure_matrix_with_fallback_recovers

echo "[ok] mount failure matrix gate passed"
