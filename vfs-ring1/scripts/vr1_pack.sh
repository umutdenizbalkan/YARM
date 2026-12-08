#!/usr/bin/env bash
# Assemble the VFS-RING1 evidence pack (wip/vfs-ring1-evidence) from the scratch evidence.
# Adapted from VFS-PERF1's vp1_pack.sh. Files over 1 MB are gzipped (gzip -9n).
# Derived boot.norm.log files, the x86_64 core smoke's shell xtrace over 20 MB and empty *.out
# files are kept out, with their hashes in OMITTED.sha256. MANIFEST.sha256 lists every kept file.
set -euo pipefail
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
P=${P:?pack dir}
QUALS=${QUALS:?qualification run names, space separated}
D=$P/vfs-ring1
rm -rf "$D"
mkdir -p "$D/evidence" "$D/scripts" "$D/tools" "$D/notes"
cp "$S/refs_before_vr1.txt" "$D/refs_before.txt"
cp "$S/vr1-tools/"*.sh "$S/vr1-tools/"*.py "$D/scripts/" 2>/dev/null || true
cp "$S/vr1-record-final.md" "$D/notes/record.md"
for f in "$S"/vr1-evidence/*.md "$S"/vr1-evidence/*.txt "$S"/vr1-evidence/chain.log "$S"/vr1-evidence/chain.out "$S"/vr1-evidence/REMOVED_FOR_SPACE.sha256; do [[ -f "$f" ]] && cp "$f" "$D/evidence/"; done
for m in "$S"/vr1-*msg.txt; do [[ -f "$m" ]] && cp "$m" "$D/notes/"; done
: > "$D/OMITTED.sha256.tmp"
copy_one() { # <root> <rel path under root> <dst file>
  local root=$1 rel=$2 dst=$3 base
  base=$(basename "$rel")
  local big_xtrace=0
  [[ ( "$base" == smoke.log || "$base" == smoke.log.gz || "$base" == *.smoke.log || "$base" == *.smoke.log.gz ) \
     && $(stat -c %s "$root/$rel") -gt 20971520 ]] && big_xtrace=1
  if [[ "$base" == boot.norm.log || "$base" == boot.norm.log.gz || $big_xtrace == 1 || ( "$base" == *.out && ! -s "$root/$rel" ) ]]; then
    (cd "$root" && sha256sum "$rel") >> "$D/OMITTED.sha256.tmp"
    return
  fi
  mkdir -p "$(dirname "$dst")"
  if [[ "$rel" != *.gz && $(stat -c %s "$root/$rel") -gt 1048576 ]]; then
    gzip -9n -c "$root/$rel" > "$dst.gz"
  else
    cp "$root/$rel" "$dst"
  fi
}
copy_tree() { # <src root> <name> <dst>
  local root=$1 name=$2 dst=$3
  (cd "$root" && find "$name" -type f | sort) | while read -r rel; do
    copy_one "$root" "$rel" "$dst/${rel#"$name"/}"
  done
}
for q in $QUALS; do
  copy_tree "$S/vr1-evidence" "$q" "$D/evidence/$q"
  [[ -f "$S/vr1-evidence/$q.runner.out" ]] && copy_one "$S/vr1-evidence" "$q.runner.out" "$D/evidence/$q.runner.out"
done
# Dev runs: every run directory and every top-level marker/output file (.out, .aborted, .hang, ...).
(cd "$S/vr1-runs" && find . -mindepth 1 -maxdepth 1 | sort) | while read -r e; do
  n=${e#./}
  if [[ -d "$S/vr1-runs/$n" ]]; then
    copy_tree "$S/vr1-runs" "$n" "$D/evidence/dev/$n"
  else
    copy_one "$S/vr1-runs" "$n" "$D/evidence/dev/$n"
  fi
done
sed -i -E "s#  (qual-[0-9]+[a-z0-9]*[/.])#  evidence/\1#; t; s#  ([^ ]+)\$#  evidence/dev/\1#" "$D/OMITTED.sha256.tmp"
# x86_64 core-smoke xtraces removed from scratch for disk space during qual-3, hashed before removal.
if [[ -f "$S/vr1-evidence/REMOVED_FOR_SPACE.sha256" ]]; then
  sed -E "s#  vr1-evidence/#  evidence/#; s#  vr1-runs/#  evidence/dev/#" "$S/vr1-evidence/REMOVED_FOR_SPACE.sha256" >> "$D/OMITTED.sha256.tmp"
fi
sort -k2 "$D/OMITTED.sha256.tmp" > "$D/OMITTED.sha256"; rm "$D/OMITTED.sha256.tmp"
[[ -f "$P/README.md" ]] && cp "$P/README.md" "$D/README.md"
(cd "$D" && find . -type f ! -name MANIFEST.sha256 | sed 's#^\./##' | LC_ALL=C sort | xargs -d '\n' sha256sum > MANIFEST.sha256)
(cd "$D" && sha256sum -c --quiet MANIFEST.sha256) && echo "pack ok: $(wc -l < "$D/MANIFEST.sha256") files, $(du -sh "$D" | cut -f1)"
