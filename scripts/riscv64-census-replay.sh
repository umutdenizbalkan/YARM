#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# RISCV-CENSUS2 — replay archived RISC-V boots through a RISC-V core smoke's census offline.
#
#   riscv64-census-replay.sh [-j N] TREE JOBS OUT
#
# TREE  a directory holding the `scripts/` of the checker revision to replay, e.g.
#         mkdir -p /tmp/t && git archive REV scripts | tar -x -C /tmp/t
# JOBS  one archived boot per line: `REF DIR` — DIR, in the evidence commit REF of this repository
#       (or of $GITDIR), holds the boot's own `boot.log` or `boot.log.gz` and `artifact-binding.txt`.
#       Blank lines and `#` comments are ignored.
# OUT   per-boot results OUT/<label>.txt and the summary OUT/TABLE.tsv (label, ref, dir, workload,
#       census failures, registration failures, failing rules, seconds, peak RSS in KiB).
#
# Each boot is graded exactly as the smoke grades it, with TREE's own code: the workload comes from
# the boot's own verified binding (TREE's `riscv64-workload-obligations.py profile`), never from the
# caller; `riscv64_split_census` and `riscv64_registration_obligation` are extracted from TREE's
# `qemu-riscv64-core-smoke.sh` and run on the boot's log. Logs are streamed out of git into one
# temporary file per boot, removed when that boot is done; nothing is extracted permanently.
set -uo pipefail
J=4
if [[ ${1:-} == -j ]]; then J=$2; shift 2; fi
if (( $# != 3 )); then sed -n '3,20p' "$0"; exit 2; fi
TREE=$(cd "$1" && pwd) JOBS=$2 OUT=$3
GITDIR=${GITDIR:-$(git rev-parse --show-toplevel)}
mkdir -p "$OUT"
[[ -f $TREE/scripts/qemu-riscv64-core-smoke.sh && -f $TREE/scripts/riscv64-workload-obligations.py ]] || {
  echo "riscv64-census-replay: $TREE has no scripts/ census tree" >&2; exit 2; }

one() { # REF DIR
  local ref=$1 d=$2 label tmp f bind w body_c body_r call body rc
  label=$(printf '%s:%s' "${ref:0:12}" "$d" | sed 's|[/:]|__|g')
  tmp=$(mktemp -d "${TMPDIR:-/tmp}/rv-replay.XXXXXX")
  {
    echo "REPLAY_BOOT ref=$ref dir=$d"
    f=$(git -C "$GITDIR" ls-tree --name-only "$ref" "$d/" | grep -E '/boot\.log(\.gz)?$' | head -1)
    bind=$(git -C "$GITDIR" show "$ref:$d/artifact-binding.txt" 2>/dev/null | grep -m1 '^ARTIFACT_BINDING ' || true)
    if [[ -z $f || -z $bind ]]; then
      echo "REPLAY_RESULT workload=- census=- registration=- rules=NO_EVIDENCE secs=0 maxrss_kb=0"
    else
      case $f in
        *.gz) git -C "$GITDIR" show "$ref:$f" | gzip -dc >"$tmp/boot.log" ;;
        *) git -C "$GITDIR" show "$ref:$f" >"$tmp/boot.log" ;;
      esac
      echo "REPLAY_LOG sha256_16=$(sha256sum "$tmp/boot.log" | cut -c1-16) bytes=$(stat -c %s "$tmp/boot.log")"
      w=$(python3 -I "$TREE/scripts/riscv64-workload-obligations.py" profile --binding "$bind" | sed -n 's/^RISCV_WORKLOAD profile=//p')
      if [[ -z $w ]]; then
        echo "REPLAY_RESULT workload=- census=- registration=- rules=NO_PROFILE secs=0 maxrss_kb=0"
      else
        body_c=$(awk '/^riscv64_split_census\(\) \{/{p=1} /^# END riscv64_split_census/{p=0} p' "$TREE/scripts/qemu-riscv64-core-smoke.sh")
        body_r=$(awk '/^riscv64_registration_obligation\(\) \{/{p=1} /^# END riscv64_registration_obligation/{p=0} p' "$TREE/scripts/qemu-riscv64-core-smoke.sh")
        for call in riscv64_split_census riscv64_registration_obligation; do
          body=$body_c; [[ $call == riscv64_registration_obligation ]] && body=$body_r
          echo "REPLAY_CALL $call"
          BIND=$bind python3 -I -c '
import resource, subprocess, sys, time
t = time.time()
r = subprocess.run(sys.argv[1:])
print(f"REPLAY_COST secs={time.time() - t:.2f} maxrss_kb={resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss}", flush=True)
sys.exit(r.returncode)' bash -c "set -euo pipefail
$body
failures=0
TERMINAL_FAULT_ORACLE=0
RISCV_WORKLOAD=$w
rv_binding_out=\$BIND
RV_SCRIPT_DIR=$TREE/scripts
riscv_service_chain_owed=1
$call \"\$1\"
echo \"FAILURES=\$failures\"" replay "$tmp/boot.log" 2>&1 | grep -a -E '^\[fail\]|^\[info\] RISCV-STRICT1|^RISCV_WORKLOAD|^FAILURES=|^REPLAY_COST' | cut -c1-600
        done
      fi
    fi
  } >"$OUT/$label.txt" 2>&1
  rm -rf "$tmp"
}
export -f one
export TREE GITDIR OUT
grep -v -E '^\s*(#|$)' "$JOBS" | xargs -P "$J" -L1 bash -c 'one "$0" "$1"'

# Summary table, one row per boot.
python3 -I - "$OUT" <<'PY'
import os, re, sys
out = sys.argv[1]
SHELL_RULES = (("outside the retired set", "RETIRED_SET"), ("SpawnFromMemoryObject split count", "NR29_COUNT"),
               ("SpawnFromMemoryObject split serviced", "NR29_DISPOSITION"), ("SpawnProcess split", "NR23"),
               ("required marker missing: VFS_MOUNT_REGISTER_RAMFS_OK", "REGISTRATION"),
               ("unknown workload", "UNKNOWN_WORKLOAD"), ("Yield split", "NR0"), ("IpcRecvTimeout", "NR5"),
               ("FutexWait", "NR9"), ("ClockNanosleep", "NR20"), ("IpcSend", "NR1"), ("no IpcRecv", "NR2"),
               ("RISC-V workload:", "PROFILE"))
rows = ["label\tref\tdir\tworkload\tcensus\tregistration\trules\tsecs\tmaxrss_kb"]
for fn in sorted(os.listdir(out)):
    if not fn.endswith(".txt"):
        continue
    text = open(os.path.join(out, fn), errors="replace").read()
    m = re.search(r"REPLAY_BOOT ref=(\S+) dir=(\S+)", text)
    res = re.search(r"REPLAY_RESULT (.*)", text)
    if res:
        f = dict(re.findall(r"(\w+)=(\S+)", res.group(1)))
        rows.append("\t".join([fn[:-4], m.group(1), m.group(2), f["workload"], "-", "-", f["rules"], "0", "0"]))
        continue
    w = (re.search(r"RISCV_WORKLOAD_OBLIGATIONS workload=(\S+)", text) or re.search(r"workload=(\S+)", text))
    parts = text.split("REPLAY_CALL ")
    fails = {}
    rules = set()
    secs = maxrss = 0.0
    for p in parts[1:]:
        call = p.split("\n", 1)[0].strip()
        n = re.search(r"^FAILURES=(\d+)", p, re.M)
        fails[call] = n.group(1) if n else "?"
        for c in re.finditer(r"REPLAY_COST secs=([\d.]+) maxrss_kb=(\d+)", p):
            secs += float(c.group(1)); maxrss = max(maxrss, float(c.group(2)))
        for line in p.splitlines():
            if not line.startswith("[fail]"):
                continue
            o = re.match(r"\[fail\] RISC-V \S+ obligation: ([A-Z0-9_/]+):", line)
            if o:
                rules.add(o.group(1))
                continue
            for pat, tag in SHELL_RULES:
                if pat in line:
                    rules.add(tag)
                    break
    wl = re.search(r"\[info\] RISCV-STRICT1: workload=(\S+)", text)
    rows.append("\t".join([fn[:-4], m.group(1), m.group(2), wl.group(1) if wl else (w.group(1) if w else "?"),
                           fails.get("riscv64_split_census", "?"), fails.get("riscv64_registration_obligation", "?"),
                           ",".join(sorted(rules)) or "-", f"{secs:.2f}", str(int(maxrss))]))
open(os.path.join(out, "TABLE.tsv"), "w").write("\n".join(rows) + "\n")
print(f"RISCV_CENSUS_REPLAY boots={len(rows) - 1} table={os.path.join(out, 'TABLE.tsv')}")
PY
