#!/usr/bin/env python3
"""VFS-RING1 recovery qual-4: one perf-smoke step's verdict, read from its saved step directory.

usage: qual4_step_verdict.py STEPDIR MODE
  MODE  witness              the grade passes with no failure at all
        control:RULE         the grade fails RULE and never CONTROL (the control's mechanism ran)
        control-alone:RULE   as control:RULE, and RULE is the only rule that fails

Every mode also applies:
  CORE  on a verbose-console image (features.txt console_expect=verbose) the core smoke must
        clear: core-smoke.rc is 0 and the grade has no `[fail] CORE:`. On a quiet-console image the
        perf smoke records the core smoke's rc without grading it (the core smoke's kernel-marker
        checks cannot pass on a quiet console); it is reported here, never graded.
  SETTLE_EXIT (riscv64, an image whose features carry nr6-settle-witness): init's one
        `VR1_SETTLE_PAIR_SECOND ... thread=T ... spawned=1`, and the core smoke's
        `RISCV_WORKLOAD_OBLIGATIONS workload=vfs-perf-witness result=ok ... settle_thread=T
        settle_witness=1` naming the same T.
Prints `QUAL4_STEP_VERDICT dir=... mode=... result=pass|fail` after one line per finding, and exits
0 on pass, 1 on fail, 2 on a usage error or a missing file.
"""
import gzip
import os
import re
import sys


def read(path):
    for p in (path, path + ".gz"):
        if os.path.exists(p):
            raw = gzip.open(p, "rb").read() if p.endswith(".gz") else open(p, "rb").read()
            return raw.decode("utf-8", "replace").replace("\r", "")
    return None


def verdict(d, mode):
    notes, bad = [], []
    feats_txt, grade = read(f"{d}/features.txt"), read(f"{d}/grade-perf.txt")
    if feats_txt is None or grade is None:
        return None, [f"missing features.txt or grade-perf.txt in {d}"]
    m = re.search(r"features=(\S+)", feats_txt)
    feats = set(m.group(1).split(",")) if m else set()
    verbose = "console_expect=verbose" in feats_txt
    fails = [l for l in grade.splitlines() if l.startswith("[fail] ")]
    rules = sorted({re.match(r"\[fail\] ([A-Z0-9_/]+):", l).group(1) if re.match(r"\[fail\] ([A-Z0-9_/]+):", l)
                    else "?" for l in fails})
    last = [l for l in grade.splitlines() if re.match(r"VFS_(PERF|RING)_GRADE ", l)]
    notes.append(f"grade: {last[-1] if last else 'no grade line'}; failing rules {rules}")

    rc = (read(f"{d}/core-smoke.rc") or "").strip()
    if verbose:
        if rc != "0" or "CORE" in rules:
            bad.append(f"CORE: verbose image, core-smoke.rc={rc or 'missing'}, grade CORE failure={'CORE' in rules}")
        else:
            notes.append("CORE: verbose image, core smoke rc=0, cleared")
    else:
        notes.append(f"CORE: quiet image, core smoke rc={rc or 'missing'} recorded, not graded")

    if mode == "witness":
        if fails or not last or "result=ok" not in last[-1]:
            bad.append(f"WITNESS: the grade did not pass cleanly ({len(fails)} failure lines)")
    else:
        kind, _, rule = mode.partition(":")
        if kind not in ("control", "control-alone") or not rule:
            return None, [f"bad mode {mode}"]
        if rule not in rules:
            bad.append(f"CONTROL: the intended rule {rule} did not fail")
        if "CONTROL" in rules:
            bad.append("CONTROL: the grade says the control's own mechanism did not run")
        if kind == "control-alone" and set(rules) - {rule}:
            bad.append(f"CONTROL: rules other than {rule} failed: {sorted(set(rules) - {rule})}")

    binding = read(f"{d}/artifact-binding.txt") or ""
    if "arch=riscv64" in binding and "nr6-settle-witness" in feats:
        boot = read(f"{d}/boot.log") or ""
        rec = [l for l in boot.splitlines() if l.startswith("USER_LOG tid=1 msg=VR1_SETTLE_PAIR_SECOND ")]
        t = re.search(r" thread=(\d+) spawned=1 ", rec[0]) if len(rec) == 1 else None
        core = read(f"{d}/core-smoke.log") or ""
        obl = [l for l in core.splitlines() if l.startswith("RISCV_WORKLOAD_OBLIGATIONS workload=vfs-perf-witness ")]
        if not t:
            bad.append(f"SETTLE_EXIT: {len(rec)} VR1_SETTLE_PAIR_SECOND records by init, none naming a spawned thread")
        elif len(obl) != 1 or "result=ok" not in obl[0] or f" settle_thread={t.group(1)} " not in obl[0] + " " \
                or " settle_witness=1" not in obl[0]:
            bad.append(f"SETTLE_EXIT: the core smoke's obligations {obl} do not owe and find thread {t.group(1)}'s exit")
        else:
            notes.append(f"SETTLE_EXIT: thread {t.group(1)}'s one exit owed and found ({obl[0]})")
    return not bad, notes + [f"[fail] {b}" for b in bad]


def main(argv):
    if len(argv) == 2:
        ok, lines = verdict(argv[0], argv[1])
        for l in lines:
            print(l)
        if ok is None:
            return 2
        print(f"QUAL4_STEP_VERDICT dir={argv[0]} mode={argv[1]} result={'pass' if ok else 'fail'}")
        return 0 if ok else 1
    print(__doc__)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
