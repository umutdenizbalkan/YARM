#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
#
# CI-RESTORE1: provision and verify ripgrep. Hosted runners do not ship it, and every job starts on
# a clean one, so each job whose steps or scripts call `rg` runs this first. (Jobs that run
# scripts/ci/provision-nofp-tools.sh get ripgrep there; it calls this script to verify it.)
#
#   scripts/ci/provision-ripgrep.sh                install (apt) if absent, then verify
#   scripts/ci/provision-ripgrep.sh --no-install   verify what is installed
#
# Verification runs the found `rg` on known input: a match (exit 0), no match (exit 1) and an
# unreadable target (exit 2 or more) must be three different answers.
set -euo pipefail

if [[ "${1:-}" != "--no-install" ]] && ! command -v rg >/dev/null 2>&1; then
  sudo apt-get update
  sudo apt-get install -y --no-install-recommends ripgrep
fi

if ! command -v rg >/dev/null 2>&1; then
  echo "[fail] SEARCH-TOOL: rg (ripgrep) is not installed"
  exit 1
fi

probe="$(mktemp -d)"
trap 'rm -rf "$probe"' EXIT
printf 'needle\n' >"$probe/f"
hit=0; rg -n needle "$probe/f" >/dev/null || hit=$?
miss=0; rg -n absent "$probe/f" >/dev/null || miss=$?
err=0; rg -n needle "$probe/missing" >/dev/null 2>&1 || err=$?
if (( hit != 0 || miss != 1 || err < 2 )); then
  echo "[fail] SEARCH-TOOL: rg misbehaves (match=$hit no-match=$miss error=$err, expected 0, 1, >=2)"
  exit 1
fi
echo "[ok] SEARCH-TOOL: $(command -v rg) $(rg --version | head -n 1)"
