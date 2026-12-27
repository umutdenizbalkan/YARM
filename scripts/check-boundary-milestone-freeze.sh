#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan

set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib/search.sh"

BOUNDARY_DOC=${BOUNDARY_DOC:-doc/MICROKERNEL_BOUNDARY.md}
# Pass 4 (2026-06-15): KERNEL_STATUS.md was consolidated into
# doc/PHASE_GATES.md §1; the literal "PR-BND-6 pass C landed" string is
# preserved verbatim there.
KERNEL_STATUS_DOC=${KERNEL_STATUS_DOC:-doc/PHASE_GATES.md}

if [[ ! -f "$BOUNDARY_DOC" ]]; then
  echo "[fail] boundary milestone document missing: $BOUNDARY_DOC"
  exit 1
fi

if [[ ! -f "$KERNEL_STATUS_DOC" ]]; then
  echo "[fail] kernel status document missing: $KERNEL_STATUS_DOC"
  exit 1
fi

search_require_file "$BOUNDARY_DOC" "$KERNEL_STATUS_DOC"

if ! search "## Boundary milestone status" "$BOUNDARY_DOC"; then
  echo "[fail] boundary milestone status section missing in $BOUNDARY_DOC"
  exit 1
fi

if ! search "✅ \*\*COMPLETE\*\*" "$BOUNDARY_DOC"; then
  echo "[fail] boundary milestone completion marker missing in $BOUNDARY_DOC"
  exit 1
fi

if ! search "PR-BND-6 pass C landed" "$KERNEL_STATUS_DOC"; then
  echo "[fail] $KERNEL_STATUS_DOC must record PR-BND-6 pass C landed"
  exit 1
fi

echo "[ok] boundary milestone freeze checks passed"
