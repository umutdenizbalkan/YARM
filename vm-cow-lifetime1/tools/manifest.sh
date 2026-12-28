#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
# usage: manifest.sh write|check ROOT   (excludes Git metadata and the manifest itself)
set -euo pipefail
cd "$2"; M=vm-cow-lifetime1/MANIFEST.sha256
files(){ find . -type f -not -path './.git' -not -path './.git/*' -not -path "./$M" -print0 | LC_ALL=C sort -z; }
if [ "$1" = write ]; then files | xargs -0 sha256sum > "$M"; wc -l "$M"
else [ "$(files | tr -cd '\0' | wc -c)" = "$(wc -l < "$M")" ]; sha256sum -c --quiet "$M"; echo "MANIFEST files=$(wc -l < "$M") result=ok"; fi
