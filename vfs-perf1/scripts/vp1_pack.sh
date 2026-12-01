#!/usr/bin/env bash
# Assemble the VFS-PERF1 evidence pack (wip/vfs-perf1-evidence) from the scratch evidence.
# Adapted from STORAGE-TRANSPORT1's st1_pack.sh. Files over 1 MB are gzipped (gzip -9n).
# Derived boot.norm.log files and empty *.out files are kept out, with their hashes in
# OMITTED.sha256. MANIFEST.sha256 lists every kept file.
set -euo pipefail
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
P=${P:?pack dir}
QUALS=${QUALS:?qualification run names, space separated}
D=$P/vfs-perf1
rm -rf "$D"
mkdir -p "$D/evidence" "$D/scripts" "$D/tools" "$D/notes"
cp "$S/refs_now_vp1.txt" "$D/refs_before.txt"
cp "$S/vp1-tools/vp1_qual.sh" "$D/scripts/vp1_qual.sh"
cp "$S/vp1-tools/vp1_pack.sh" "$D/scripts/vp1_pack.sh"
cp "$S/vp1-tools/extract_fixture.py" "$S/vp1-tools/apply_gate.py" "$S/vp1-tools/vp1_table.py" "$S/vp1-tools/wait_qual.sh" "$D/tools/"
cp "$S/vp1-tools/vp1_sup.sh" "$D/scripts/vp1_sup.sh"
cp "$S/vp1-record.md" "$D/notes/record.md"
cp "$S/vp1-evidence/predeclared.txt" "$D/evidence/predeclared.txt"
for f in "$S"/vp1-evidence/*.txt "$S"/vp1-evidence/*.md "$S"/vp1-evidence/*.json; do
  [[ -f "$f" && "$(basename "$f")" != predeclared.txt ]] && cp "$f" "$D/evidence/"
done
for m in "$S"/vp1-commit*-msg.txt; do cp "$m" "$D/notes/"; done
: > "$D/OMITTED.sha256.tmp"
copy_tree() { # <src root> <name> <dst>
  local root=$1 name=$2 dst=$3 src="$1/$2"
  mkdir -p "$dst"
  (cd "$src" && find . -type f | sort) | while read -r f; do
    rel=${f#./}
    base=$(basename "$rel")
    # The x86_64 core smoke's shell xtrace (smoke.log) of a benchmark boot is ~0.9 GB: a
    # diagnostic of the smoke script itself, kept out (hash in OMITTED) when over 20 MB stored.
    big_xtrace=0
    [[ ( "$base" == smoke.log || "$base" == smoke.log.gz || "$base" == *.smoke.log || "$base" == *.smoke.log.gz ) && $(stat -c %s "$src/$rel") -gt 20971520 ]] && big_xtrace=1
    if [[ "$base" == boot.norm.log || "$base" == boot.norm.log.gz || $big_xtrace == 1 || ( "$base" == *.out && ! -s "$src/$rel" ) ]]; then
      (cd "$root" && sha256sum "$name/$rel") >> "$D/OMITTED.sha256.tmp"
      continue
    fi
    mkdir -p "$dst/$(dirname "$rel")"
    if [[ "$rel" != *.gz && $(stat -c %s "$src/$rel") -gt 1048576 ]]; then
      gzip -9n -c "$src/$rel" > "$dst/$rel.gz"
    else
      cp "$src/$rel" "$dst/$rel"
    fi
  done
}
for q in $QUALS; do
  copy_tree "$S/vp1-evidence" "$q" "$D/evidence/$q"
  [[ -f "$S/vp1-evidence/$q.runner.out" ]] && cp "$S/vp1-evidence/$q.runner.out" "$D/evidence/"
done
for r in "$S"/vp1-runs/*/; do
  n=$(basename "$r")
  copy_tree "$S/vp1-runs" "$n" "$D/evidence/dev/$n"
done
# Normalized logs removed from scratch for disk space, their hashes recorded first (same format).

sed -i -E "s#  ((qual|base|sup)-[0-9]+b?/|record/)#  evidence/\1#; s#  (dev[a-z0-9_-]*/)#  evidence/dev/\1#" "$D/OMITTED.sha256.tmp"
sort -k2 "$D/OMITTED.sha256.tmp" > "$D/OMITTED.sha256"; rm "$D/OMITTED.sha256.tmp"
[[ -f "$P/README.md" ]] && cp "$P/README.md" "$D/README.md"
(cd "$D" && find . -type f ! -name MANIFEST.sha256 | sed 's#^\./##' | LC_ALL=C sort | xargs -d '\n' sha256sum > MANIFEST.sha256)
(cd "$D" && sha256sum -c --quiet MANIFEST.sha256) && echo "pack ok: $(wc -l < "$D/MANIFEST.sha256") files, $(du -sh "$D" | cut -f1)"
