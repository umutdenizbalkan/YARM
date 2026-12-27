#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan

# Combined gate: network recovery behaviour, then the UI runtime binary's marker, both from the
# workspace crates that own them.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib/verified-tests.sh"

verified_cases yarm-network-servers lib \
  network::netmgr::service::tests::netmgr_link_state_and_generation_checks

verified_cases yarm-network-servers test:network_recovery \
  repeated_link_flaps_drop_then_recover_routes_and_keep_sockets

"$(dirname "${BASH_SOURCE[0]}")/phase4-ui-smoke-marker.sh"

echo "[ok] phase3/4 strict runtime gate passed"
