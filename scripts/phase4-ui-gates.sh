#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan

# Phase 4 — UI. The obligation each test stands for is in doc/PHASE_GATES.md §6.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib/verified-tests.sh"

# Preserve the original syscall determinism precondition covered by phase4.
verified_cases yarm lib \
  kernel::syscall::tests::transfer_send_without_waiter_returns_would_block

# The last test replaces legacy_scoped_ui_modules_are_include_only_shims: the shim tree is gone, and
# what remains owed is that the scoped implementation does not reach back to the old namespace.
verified_cases yarm-ui-servers lib \
  ui::display::service::tests::boot_marker_is_stable \
  ui::display::service::tests::display_tracks_modeset_and_present \
  ui::compositor::service::tests::compositor_replay_is_deterministic \
  ui::shell::service::tests::shell_session_counter_increments \
  tests::scoped_ui_impl_does_not_delegate_back_to_legacy_ui_namespace

echo "[ok] phase4 ui gates passed"
