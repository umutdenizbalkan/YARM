# shellcheck shell=bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
#
# CI-RESTORE1: targeted test gates name the exact tests they promise, and prove each one ran.
# `cargo test NAME` succeeds when NAME matches nothing, so no gate may filter with it directly
# (scripts/check-ci-workflow-enforcement.sh rejects that).
#
#   verified_cases PACKAGE TARGET TEST…     (TARGET: lib or test:NAME)

VERIFIED_TESTS_PY="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/ci/verified-tests.py"

verified_cases() {
  local package=$1 target=$2
  shift 2
  python3 -I "$VERIFIED_TESTS_PY" cases --package "$package" --target "$target" "$@"
}
