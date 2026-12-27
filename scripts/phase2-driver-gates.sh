#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan

# Phase 2 — device driver servers. The obligation each test stands for is in doc/PHASE_GATES.md §4.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib/verified-tests.sh"

# Delegation, restart authority and teardown (kernel).
verified_cases yarm lib \
  kernel::boot::tests::checked_bundle_helper_validates_bundle_and_dma_window \
  kernel::boot::tests::checked_bundle_helper_refuses_an_unknown_server_and_an_unusable_window \
  kernel::boot::tests::redelegate_bundle_helper_revokes_old_caps_and_rejects_stale_bundle \
  kernel::boot::tests::delegation_checked_bundle_requires_redelegation_after_driver_restart \
  kernel::boot::tests::driver_restart_revokes_runtime_caps \
  kernel::boot::tests::restart_task_makes_task_runnable_with_new_token \
  kernel::syscall::tests::transfer_send_without_waiter_returns_would_block

# Restart denial escalation (the supervisor owns the threshold).
verified_cases yarm-control-plane-servers test:supervisor_restart_escalation \
  restart_denial_escalates_to_init_at_the_policy_threshold \
  restart_attempts_are_counted_per_window

# Driver services: routing, masking, backpressure, ordering.
verified_cases yarm-driver-servers lib \
  drivers::irqmux::service::tests::irqmux_enable_disable_mask_unmask_and_ack_require_owner \
  drivers::irqmux::service::tests::irqmux_fake_dispatch_behavior_is_unchanged_for_authorized_route \
  drivers::uart::service::tests::uart_backpressure_is_deterministic \
  drivers::virtio_net::service::tests::virtio_net_tx_queue_capacity_and_drain_are_exact \
  drivers::virtio_net::service::tests::virtio_net_rx_queue_capacity_drops_deterministically \
  drivers::virtio_net::service::tests::virtio_net_stats_and_clear_are_deterministic \
  drivers::virtio_gpu::service::tests::virtio_gpu_rejects_commit_before_modeset \
  drivers::input::service::tests::input_queue_overflow_and_drain_is_deterministic

echo "[ok] phase2 driver gates passed"
