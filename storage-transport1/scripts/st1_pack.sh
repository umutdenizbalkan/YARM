#!/usr/bin/env bash
# Assemble the STORAGE-TRANSPORT1 evidence pack (wip/storage-transport1-evidence) from the scratch
# evidence. Adapted from VFS-LIFETIME1's vl1_pack.sh. Files over 1 MB are gzipped (gzip -9n).
# Derived boot.norm.log files and empty *.out files are kept out, with their hashes in
# OMITTED.sha256. MANIFEST.sha256 lists every kept file.
set -euo pipefail
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
P=${P:?pack dir}
QUALS=${QUALS:?qualification run names, space separated}
D=$P/storage-transport1
rm -rf "$D"
mkdir -p "$D/evidence" "$D/scripts" "$D/tools" "$D/notes"
cp "$S/refs_now_st1.txt" "$D/refs_before.txt"
cp "$S/st1-tools/st1_qual.sh" "$D/scripts/st1_qual.sh"
# The runner qualification runs 1-3 used (qual-4 added the witness-feature crate step).
cp "$S/st1-tools/st1_qual.sh.qual3" "$D/scripts/st1_qual.qual1-3.sh"
cp "$S/st1-tools/st1_pack.sh" "$D/scripts/st1_pack.sh"
cp "$S/st1-tools/extract_fixture.py" "$S/st1-tools/ledger_table.py" "$S/st1-tools/qscan.py" "$D/tools/"
cp "$S/st1-evidence/predeclared.sha" "$D/evidence/predeclared.sha"
cp "$S/st1-evidence/base-control-plane-crate-tests.txt" "$S/st1-evidence/fs-servers-flake.txt" "$D/evidence/"
[[ -f "$S/st1-evidence/record-commit-tests.txt" ]] && cp "$S/st1-evidence/record-commit-tests.txt" "$D/evidence/"
cp -r "$S/st1-evidence/replay" "$D/evidence/replay"
cp -r "$S/st1-evidence/mutation" "$D/evidence/mutation"
cp "$S/st1-design.md" "$D/notes/design.md"
for m in st1-commit-msg.txt st1-commit2-msg.txt st1-commit3-msg.txt st1-commit4-msg.txt st1-commit5-msg.txt st1-commit6-msg.txt; do cp "$S/$m" "$D/notes/$m"; done
: > "$D/OMITTED.sha256.tmp"
copy_tree() { # <src root> <name> <dst>
  local root=$1 name=$2 dst=$3 src="$1/$2"
  mkdir -p "$dst"
  (cd "$src" && find . -type f | sort) | while read -r f; do
    rel=${f#./}
    base=$(basename "$rel")
    if [[ "$base" == boot.norm.log || ( "$base" == *.out && ! -s "$src/$rel" ) ]]; then
      (cd "$root" && sha256sum "$name/$rel") >> "$D/OMITTED.sha256.tmp"
      continue
    fi
    mkdir -p "$dst/$(dirname "$rel")"
    if [[ $(stat -c %s "$src/$rel") -gt 1048576 ]]; then
      gzip -9n -c "$src/$rel" > "$dst/$rel.gz"
    else
      cp "$src/$rel" "$dst/$rel"
    fi
  done
}
for q in $QUALS; do
  copy_tree "$S/st1-evidence" "$q" "$D/evidence/$q"
  [[ -f "$S/st1-evidence/$q.runner.out" ]] && cp "$S/st1-evidence/$q.runner.out" "$D/evidence/"
done
for r in "$S"/st1-runs/*/; do
  n=$(basename "$r")
  copy_tree "$S/st1-runs" "$n" "$D/evidence/dev/$n"
done
# Normalized logs removed from scratch for disk space, their hashes recorded first (same format).
if [[ -f "$S/st1-evidence/prerecorded-norm.sha256" ]]; then
  while read -r h f; do
    grep -q "  $f\$" "$D/OMITTED.sha256.tmp" || echo "$h  $f" >> "$D/OMITTED.sha256.tmp"
  done < "$S/st1-evidence/prerecorded-norm.sha256"
fi
sed -i -E "s#  (qual-[0-9]+b?/)#  evidence/\1#; s#  (dev[a-z0-9_-]*/)#  evidence/dev/\1#" "$D/OMITTED.sha256.tmp"
sort -k2 "$D/OMITTED.sha256.tmp" > "$D/OMITTED.sha256"; rm "$D/OMITTED.sha256.tmp"
[[ -f "$P/README.md" ]] && cp "$P/README.md" "$D/README.md"
(cd "$D" && find . -type f ! -name MANIFEST.sha256 | sed 's#^\./##' | LC_ALL=C sort | xargs -d '\n' sha256sum > MANIFEST.sha256)
(cd "$D" && sha256sum -c --quiet MANIFEST.sha256) && echo "pack ok: $(wc -l < "$D/MANIFEST.sha256") files, $(du -sh "$D" | cut -f1)"
