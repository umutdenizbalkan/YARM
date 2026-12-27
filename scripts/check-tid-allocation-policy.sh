#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan

set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib/verified-tests.sh"

verified_cases yarm lib \
  kernel::boot::tests::allocate_thread_id_enforces_dynamic_tid_gap_floor \
  kernel::boot::tests::allocate_thread_id_wraps_to_dynamic_floor_after_u64_max \
  kernel::boot::tests::tid_allocation_telemetry_tracks_repairs_allocations_and_wraps \
  kernel::boot::tests::dynamic_tid_classification_is_stable_across_wrap_boundaries

echo "[ok] TID allocation policy gates passed"
