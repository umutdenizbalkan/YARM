#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""What a run printed about itself, whatever its exit status was.
usage: lines.py collect STEPDIR        write STEPDIR/lines.txt and STEPDIR/bindings.txt (before large logs are deleted)
       lines.py known ARCHIVE_LIVE     print known-lines.tsv from the archived, accepted boots of an earlier qualification
A failure line is `[fail]`, `[error]` or STOP-SHIP at the start of a line of anything but a boot or build log, and the
lines below `BAD / BOOT BLOCKERS found:`. scripts/qemu-riscv64-core-smoke.sh prints such lines and can still exit 0."""
import glob, gzip, os, re, sys
SKIP = re.compile(r"(boot|build|kbuild|stage|run-b|tw|rw|norm|boot-.*|.*norm|kbuild-.*|build-.*)\.log(\.gz)?$")
START = re.compile(r"^(\[fail\]|\[error\]|.*STOP-SHIP)")
def read(p):   # line by line: a settlement log read whole took 5 GB and was killed (PREDECLARATION-5.md)
    with (gzip.open(p, "rt", errors="replace", newline="\n") if p.endswith(".gz") else open(p, errors="replace", newline="\n")) as f:
        for l in f:
            yield from l.rstrip("\n").split("\r")
def texts(d):
    for p in sorted(glob.glob(f"{d}/*")):
        n = os.path.basename(p)
        if os.path.isfile(p) and re.search(r"\.(txt|log)(\.gz)?$", n) and not SKIP.match(n) and n not in ("lines.txt", "bindings.txt", "applied.patch"):
            yield n, read(p)
def failures(d):
    out = []
    for n, t in texts(d):
        below = False
        for l in t:
            if START.match(l):
                out.append(f"{n}: {l[:400]}"); below = "BOOT BLOCKERS found" in l
            elif below and re.match(r"^\d+:", l):
                out.append(f"{n}: BLOCKER {l.split(':', 1)[1][:400]}")
            else:
                below = False
    return out
def normal(line):
    "The same finding in another boot: numbers, hashes and directories vary, the words do not."
    line = re.sub(r"^\S+?: ", "", line)
    line = re.sub(r"/\S*/", "/", line)
    return re.sub(r"0x[0-9a-f]+|\d+", "N", line)
def bindings(d):
    return sorted({l for _, t in texts(d) for l in t if l.startswith("ARTIFACT_BINDING ")})
if __name__ == "__main__":
    if sys.argv[1] == "collect":
        d = sys.argv[2]; f = failures(d); b = bindings(d)
        open(f"{d}/lines.txt", "w").write("".join(x + "\n" for x in f)); open(f"{d}/bindings.txt", "w").write("".join(x + "\n" for x in b))
        print(f"LINES failures={len(f)} bindings={len(b)}")
    else:
        seen = set()
        for d in sorted(glob.glob(f"{sys.argv[2]}/*/*/")):
            a, s = d.rstrip("/").split("/")[-2:]
            if s in ("live-control", "settle"): continue
            seen |= {(a, s, normal(x)) for x in failures(d)}
        for r in sorted(seen): print("\t".join(r))
