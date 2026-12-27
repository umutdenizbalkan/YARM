# shellcheck shell=bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
#
# CI-RESTORE1: ripgrep for gate scripts, with its three answers kept apart.
#
# `if rg …; then fail` reads "no match" (1), "rg is not installed" (127) and "cannot read the file"
# (2) as the same clean result, so a gate without its tool or its input passes. These helpers
# return only 0 (match) or 1 (no match). Anything else ends the script, by name.
#
# Call them in the script's own shell: `if search …`, `search … || …`. Inside `$( … )`, `<( … )` or a
# pipeline the exit would only end that subshell; use `search_lines VAR …` to capture matches.

search_die() {
  echo "[fail] $*"
  exit 2
}

# search_require_tool: rg must exist and run.
search_require_tool() {
  command -v rg >/dev/null 2>&1 || search_die "SEARCH-TOOL: rg (ripgrep) is not installed"
  rg --version >/dev/null 2>&1 || search_die "SEARCH-TOOL: rg (ripgrep) does not run"
}

# search_require_file FILE…: each input is a readable, non-empty regular file.
search_require_file() {
  local f
  for f in "$@"; do
    [[ -f "$f" ]] || search_die "SEARCH-INPUT: missing file: $f"
    [[ -r "$f" ]] || search_die "SEARCH-INPUT: unreadable file: $f"
    [[ -s "$f" ]] || search_die "SEARCH-INPUT: empty file: $f"
  done
}

# search_lines VAR RG-ARG…: put the matching lines in VAR; 0 = match, 1 = no match.
# `-a`: a source with a NUL in a string literal is still text, never a skipped "binary file".
search_lines() {
  local -n search_out_ref=$1
  shift
  local search_rc=0
  search_out_ref="$(rg -a -n "$@" 2>&1)" || search_rc=$?
  case "$search_rc" in
    0 | 1) return "$search_rc" ;;
    *) search_die "SEARCH-ERROR: rg exited $search_rc for: rg -a -n $*"$'\n'"$search_out_ref" ;;
  esac
}

# search RG-ARG…: 0 = match, 1 = no match; the matches are left in SEARCH_LINES.
search() {
  search_lines SEARCH_LINES "$@"
}

search_require_tool
