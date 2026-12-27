#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan

# Phase 4 — the UI runtime binary prints its boot marker.
#
# The program is the freestanding display_srv, run by scripts/ci/run-user-server.py: a hosted build
# discards `user_log!` text, so `cargo run` of it prints nothing. The run's own exit status is
# checked before its output: a pipe into `tee` would report tee's.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib/search.sh"

log="$(mktemp)"
trap 'rm -f "$log"' EXIT
rc=0
${UI_MARKER_COMMAND:-python3 -I scripts/ci/run-user-server.py --package yarm-ui-servers --bin display_srv} >"$log" || rc=$?
cat "$log"
if (( rc != 0 )); then
  echo "[fail] display_srv exited with status $rc"
  exit 1
fi
if ! search -x -F "USER_LOG [ui] boot-to-shell marker" "$log"; then
  echo "[fail] display_srv did not print its boot marker"
  exit 1
fi
echo "$SEARCH_LINES"
echo "[ok] phase4 ui boot marker observed"
