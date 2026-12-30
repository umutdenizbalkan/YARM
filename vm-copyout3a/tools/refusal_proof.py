#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""Prove that verdict.py refuses what earlier verdicts let through. usage: refusal_proof.py STEP_659 ARCHIVE_LIVE
STEP_659: the output of a real RISC-V settlement smoke of b623e0fb on its archived boot (its exit status is 0).
ARCHIVE_LIVE: vm-copyout3/live. Its settlement steps are given to verdict.py as they are, and with one thing wrong."""
import os, re, shutil, subprocess, sys, tempfile
import lines
HERE = os.path.dirname(os.path.abspath(__file__)); step, live = sys.argv[1:3]
bad = 0
def judge(what, arch, src, change, want):
    global bad
    with tempfile.TemporaryDirectory() as t:
        d = f"{t}/{arch}/settle"; shutil.copytree(src, d)
        change(d); subprocess.run([sys.executable, f"{HERE}/lines.py", "collect", d], check=True, stdout=subprocess.DEVNULL)
        out = subprocess.run([sys.executable, f"{HERE}/verdict.py", t, "0" * 40], capture_output=True, text=True).stdout
    got = {n: bool(re.search(rf"^ok   {arch} settle {n}\b", out, re.M)) for n in want}
    assert all(re.search(rf"^(ok  |FAIL) {arch} settle {n}\b", out, re.M) for n in got), out[-2000:]
    right = all(got[k] == v for k, v in want.items()); bad += not right
    note = [l for l in out.splitlines() if l.startswith("FAIL") and f" {arch} settle " in l and any(n in l and n in want for n in got)]
    print("ok  " if right else "BAD ", what, "::", " | ".join(x[:260] for x in note))
def edit(name, a, b):
    def f(d):
        s = open(f"{d}/{name}").read(); assert re.search(a, s, re.M); open(f"{d}/{name}", "w").write(re.sub(a, b, s, flags=re.M))
    return f
def nothing(d): pass
def drop_lines(d):   # the printed failures are gone, the census result is left
    p = f"{d}/core-smoke.log"; s = open(p, errors="replace").read(); open(p, "w").write("".join(l for l in s.splitlines(True) if not l.startswith("[fail]")))
rc = open(f"{step}/core-smoke.rc").read().strip(); assert rc == "0", rc
judge("the withdrawn case: inner smoke exit 0, 659 census failures", "riscv64", step, nothing, {"failure lines": False, "census": False})
judge("the same without its [fail] lines", "riscv64", step, drop_lines, {"failure lines": True, "census": False})
for a, k, dbg in (("x86_64", r"build-x86_64/kernel_boot\.elf", r"build-x86_64/kernel_boot\.debug\.elf"), ("aarch64", r"build-aarch64/yarm-aarch64\.bin", r"build-aarch64/yarm-aarch64\.elf"), ("riscv64", r"build-riscv64/yarm-riscv64\.bin", r"build-riscv64/yarm-riscv64\.elf")):
    src = f"{live}/{a}/settle"
    judge(f"{a} archived settlement images", a, src, nothing, {"images": True})
    judge(f"{a} another kernel", a, src, edit("sha256.txt", rf"^\w{{8}}(\w+  {k})$", r"00000000\1"), {"images": False})
    judge(f"{a} no kernel", a, src, edit("sha256.txt", rf"^\w+  {k}\n", ""), {"images": False})
    judge(f"{a} no debug image", a, src, edit("sha256.txt", rf"^\w+  {dbg}\n", ""), {"images": False})
    judge(f"{a} another initramfs", a, src, edit("sha256.txt", r"^\w{8}(\w+  \S+\.cpio)$", r"00000000\1"), {"images": False})
judge("x86_64 another debug image", "x86_64", f"{live}/x86_64/settle", edit("sha256.txt", r"^\w{8}(\w+  build-x86_64/kernel_boot\.debug\.elf)$", r"00000000\1"), {"images": False})
print(f"REFUSAL_PROOF wrong={bad} result={'fail' if bad else 'ok'}"); sys.exit(bool(bad))
