#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""usage: provenance.py CANDIDATE_TREE PROBE_TREE CAND_BUILD SRV_BUILD PROBE_BUILD
Test binaries of each build directory must embed their own tree's path and only that one, and the
yarm library test binary must hold the probes and the record exactly where they belong."""
import os
import subprocess
import sys

ct, pt, *builds = sys.argv[1:]
bad = seen = 0
for build, own, other, probes in ((builds[0], ct, pt, 0), (builds[1], ct, pt, None), (builds[2], pt, ct, 4)):
    libs = 0
    for d, _, fs in os.walk(build):
        for f in fs:
            p = os.path.join(d, f)
            stem = f.rsplit("-", 1)[0]
            if "." in f or "-" not in f or not os.access(p, os.X_OK) or "/out" not in d or "build_script" in f:
                continue
            data = open(p, "rb").read()
            if data[:4] != b"\x7fELF":
                continue
            seen += 1
            if other.encode() + b"/" in data or other.encode() + b"\0" in data:
                bad += 1
                print(f"FOREIGN {p}")
            if stem == "yarm" and probes is not None:
                names = subprocess.run([p, "--list"], capture_output=True, text=True).stdout
                n = names.count("::vms_probe_")
                record = "VM-SHARED1 — fork, shared memory".encode() in data
                libs += 1
                if n != probes or record != (probes == 0):
                    bad += 1
                    print(f"WRONG {p} probes={n} record={record}")
                if own.encode() not in data:
                    bad += 1
                    print(f"UNPROVEN {p}")
    if probes is not None and libs == 0:
        bad += 1
        print(f"NOLIB {build}")
print(f"PROVENANCE binaries={seen} result={'fail' if bad else 'ok'}")
sys.exit(bool(bad))
