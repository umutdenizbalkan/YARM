#!/usr/bin/env bash
# SHA-256 manifest of every tracked evidence file except the manifest itself (and Git metadata).
# usage (from the evidence worktree): tools/build_manifest.sh > MANIFEST.sha256
set -euo pipefail
git ls-files | grep -vx 'MANIFEST.sha256' | LC_ALL=C sort | while IFS= read -r f; do sha256sum -- "$f"; done
