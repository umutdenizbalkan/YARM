#!/usr/bin/env bash
# Assemble the VFS-SESSION1 evidence pack (wip/vfs-session1-evidence) from the scratch evidence.
# Adapted from VFS-PERF1's vp1_pack.sh. Files over 1 MB are gzipped (gzip -9n).
# Derived boot.norm.log files, the x86_64 core smoke's shell xtrace over 20 MB and empty *.out
# files are kept out, with their hashes in OMITTED.sha256. MANIFEST.sha256 lists every kept file.
set -euo pipefail
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
P=${P:?pack dir}
QUALS=${QUALS:?qualification run names, space separated}
D=$P/vfs-session1
rm -rf "$D"
mkdir -p "$D/evidence" "$D/scripts" "$D/tools" "$D/notes"
cp "$S/refs_now_vs1.txt" "$D/refs_before.txt"
cp "$S/vs1-tools/vs1_qual.sh" "$S/vs1-tools/vs1_pack.sh" "$S/vs1-tools/predeclare-qual2.sh" \
   "$S/vs1-tools/predeclare-qual3.sh" "$S/vs1-tools/vs1_qual3b.sh" "$S/vs1-tools/vs1_identity.sh" "$D/scripts/"
cp "$S/vs1-tools/vs1-direct-report.py" "$S/vs1-tools/predeclared.template.txt" \
   "$S/vs1-tools/vs1-diag-watchdog.patch" "$S/vs1-tools/vs1_qual1b.sh" "$D/tools/"
for k in "$S"/vs1-tools/k2dev*.sh "$S/vs1-roundG.sh"; do [[ -f "$k" ]] && cp "$k" "$D/tools/"; done
cp "$S/vs1-record-final.md" "$D/notes/record.md"
for f in report-C1-qual-3.md report-C2-qual-3.md REMOVED_FOR_SPACE.sha256; do cp "$S/vs1-evidence/$f" "$D/evidence/"; done
cp "$S/d2-all.txt" "$D/evidence/d2-verdicts-qual-3.txt"
for m in "$S"/vs1-*msg.txt; do cp "$m" "$D/notes/"; done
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
  copy_tree "$S/vs1-evidence" "$q" "$D/evidence/$q"
  [[ -f "$S/vs1-evidence/$q.runner.out" ]] && copy_one "$S/vs1-evidence" "$q.runner.out" "$D/evidence/$q.runner.out"
done
# Dev runs: every run directory and every top-level marker/output file (.out, .aborted, .hang, ...).
(cd "$S/vs1-runs" && find . -mindepth 1 -maxdepth 1 | sort) | while read -r e; do
  n=${e#./}
  if [[ -d "$S/vs1-runs/$n" ]]; then
    copy_tree "$S/vs1-runs" "$n" "$D/evidence/dev/$n"
  else
    copy_one "$S/vs1-runs" "$n" "$D/evidence/dev/$n"
  fi
done
sed -i -E "s#  (qual-[0-9]+[a-z0-9]*[/.])#  evidence/\1#; t; s#  ([^ ]+)\$#  evidence/dev/\1#" "$D/OMITTED.sha256.tmp"
# x86_64 core-smoke xtraces removed from scratch for disk space during qual-3, hashed before removal.
if [[ -f "$S/vs1-evidence/REMOVED_FOR_SPACE.sha256" ]]; then
  sed -E "s#  vs1-evidence/#  evidence/#; s#  vs1-runs/#  evidence/dev/#" "$S/vs1-evidence/REMOVED_FOR_SPACE.sha256" >> "$D/OMITTED.sha256.tmp"
fi
sort -k2 "$D/OMITTED.sha256.tmp" > "$D/OMITTED.sha256"; rm "$D/OMITTED.sha256.tmp"
[[ -f "$P/README.md" ]] && cp "$P/README.md" "$D/README.md"
(cd "$D" && find . -type f ! -name MANIFEST.sha256 | sed 's#^\./##' | LC_ALL=C sort | xargs -d '\n' sha256sum > MANIFEST.sha256)
(cd "$D" && sha256sum -c --quiet MANIFEST.sha256) && echo "pack ok: $(wc -l < "$D/MANIFEST.sha256") files, $(du -sh "$D" | cut -f1)"
