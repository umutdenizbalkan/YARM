#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
#
# Service domain ownership: which server domain may use which other domain's internals.
# The policy and its exceptions are in scripts/check-service-domain-ownership.py (CI-RESTORE1: the
# domains are the extracted crates/yarm-*-servers; the src/services/* tree this script used to scan
# is retired, and a scan of a missing directory read as clean).
set -euo pipefail
exec python3 -I "$(dirname "${BASH_SOURCE[0]}")/check-service-domain-ownership.py" "$@"
