#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan

# Phase 3 — networking. The obligation each test stands for is in doc/PHASE_GATES.md §5.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib/verified-tests.sh"

verified_cases yarm lib \
  kernel::syscall::tests::transfer_send_without_waiter_returns_would_block

verified_cases yarm-network-servers lib \
  network::netmgr::service::tests::netmgr_link_state_and_generation_checks \
  network::netmgr::service::tests::netmgr_link_down_route_returns_link_down \
  network::tcpip::service::tests::tcpip_valid_plan_returns_route_device_ttl_and_mtu \
  network::tcpip::service::tests::tcpip_no_route_returns_no_route \
  network::tcpip::service::tests::tcpip_link_down_route_returns_link_down \
  network::dns::service::tests::query_without_server_is_not_configured \
  network::dns::service::tests::configure_server_then_query_returns_no_answer \
  network::dhcp::service::tests::configure_start_and_stop_are_deterministic \
  network::dhcp::service::tests::poll_and_get_lease_return_no_lease_without_injection \
  network::socket::service::tests::socket_create_and_close_transitions_state \
  network::socket::service::tests::datagram_loopback_connect_send_and_recv

# Cross-service bootstrap and link-flap recovery.
verified_cases yarm-network-servers test:network_recovery \
  network_bootstrap_flow_routes_only_after_link_up \
  repeated_link_flaps_drop_then_recover_routes_and_keep_sockets

echo "[ok] phase3 network gates passed"
