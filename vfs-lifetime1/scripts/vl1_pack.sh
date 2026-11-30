#!/usr/bin/env bash
# Assemble the VFS-LIFETIME1 evidence pack (wip/vfs-lifetime1-evidence) from the scratch evidence.
# Files over 1 MB are gzipped (gzip -9n). Derived boot.norm.log, rootfs-init.bin and empty *.out
# files are kept out, with their hashes in OMITTED.sha256. MANIFEST.sha256 lists every kept file.
set -euo pipefail
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
P=${P:?pack dir}
D=$P/vfs-lifetime1
rm -rf "$D"
mkdir -p "$D/evidence" "$D/scripts" "$D/tools"
cp "$S/refs_before_vl1.txt" "$D/refs_before.txt"
cp "$S/vl1-evidence/vl1_qual.sh" "$D/scripts/vl1_qual.sh"
cp "$S/vl1-pack.sh" "$D/scripts/vl1_pack.sh"
cp "$S"/vl1-tools/*.py "$D/tools/"
cp "$S/vl1-evidence/predeclared.sha" "$D/evidence/predeclared.sha"
# baseline and dev, already packed in vl1-evtree
cp -r "$S/vl1-evtree/baseline" "$D/evidence/baseline"
cp -r "$S/vl1-evtree/dev" "$D/evidence/dev"
cp "$S/vl1-evtree/qual/base-control-plane-crate-tests.txt" "$D/evidence/base-control-plane-crate-tests.txt"
cp "$S/vl1-evidence/record-commit-tests.txt" "$D/evidence/record-commit-tests.txt"
cp "$S/vl1-baseline-instrumentation.patch" "$D/evidence/baseline/vl1-baseline-instrumentation.patch" 2>/dev/null || true
: > "$D/OMITTED.sha256.tmp"
for q in qual-1 qual-2 qual-3 qual-4 qual-5; do
  src="$S/vl1-evidence/$q"
  dst="$D/evidence/$q"
  mkdir -p "$dst"
  (cd "$src" && find . -type f | sort) | while read -r f; do
    rel=${f#./}
    base=$(basename "$rel")
    if [[ "$base" == boot.norm.log || "$base" == rootfs-init.bin || ( "$base" == *.out && ! -s "$src/$rel" ) ]]; then
      (cd "$S/vl1-evidence" && sha256sum "$q/$rel") >> "$D/OMITTED.sha256.tmp"
      continue
    fi
    mkdir -p "$dst/$(dirname "$rel")"
    if [[ $(stat -c %s "$src/$rel") -gt 1048576 ]]; then
      gzip -9n -c "$src/$rel" > "$dst/$rel.gz"
    else
      cp "$src/$rel" "$dst/$rel"
    fi
  done
done
sed -i "s#  qual-#  evidence/qual-#" "$D/OMITTED.sha256.tmp"
mv "$D/OMITTED.sha256.tmp" "$D/OMITTED.sha256"
[[ -f "$P/README.md" ]] && cp "$P/README.md" "$D/README.md"
(cd "$D" && find . -type f ! -name MANIFEST.sha256 | sed 's#^\./##' | sort | xargs sha256sum > MANIFEST.sha256)
(cd "$D" && sha256sum -c --quiet MANIFEST.sha256) && echo "pack ok: $(wc -l < "$D/MANIFEST.sha256") files, $(du -sh "$D" | cut -f1)"
