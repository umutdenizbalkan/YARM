#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""Scope and anchors of the proposal. usage: check-doc.py REPO BASE CANDIDATE [--mutate anchor|scope]"""
import re
import subprocess
import sys

repo, base, cand = sys.argv[1:4]
mutate = sys.argv[5] if len(sys.argv) > 5 else None
git = lambda *a: subprocess.run(["git", "-C", repo, *a], check=True, capture_output=True, text=True).stdout
ALLOWED = {"doc/VM_SHARED_DESIGN.md", "doc/KERNEL_UNLOCKING.md", "doc/DOCUMENTATION_MAP.md"}
bad = []
changed = git("diff", "--name-only", base, cand).split()
if mutate == "scope":
    changed.append("src/kernel/vm.rs")
bad += [f"SCOPE {p}" for p in changed if p not in ALLOWED]
if set(changed) - {"src/kernel/vm.rs"} != ALLOWED:
    bad.append(f"SCOPE expected exactly the three documents, got {changed}")
bad += [f"DELETES {l}" for l in git("diff", base, cand, "--", "doc/KERNEL_UNLOCKING.md", "doc/DOCUMENTATION_MAP.md")
        .splitlines() if l.startswith("-") and not l.startswith("---")]
bad += [f"PRIVATE {p}" for p in git("ls-tree", "-r", "--name-only", cand, "doc/").split() if p.startswith("doc/YARM_")]
if subprocess.run(["git", "-C", repo, "diff", "--check", base, cand]).returncode:
    bad.append("WHITESPACE")
doc = git("show", f"{cand}:doc/VM_SHARED_DESIGN.md")
rows = re.findall(r"^\| (A\d+) \| `([^`:]+):(\d+)` \| `(.+)` \|$", doc, re.M)
files = {}
for n, (aid, path, line, text) in enumerate(rows):
    src = files.setdefault(path, git("show", f"{base}:{path}").split("\n"))
    at = int(line) + (1 if mutate == "anchor" and n == 0 else 0)
    if text not in src[at - 1]:
        bad.append(f"ANCHOR {aid} {path}:{at} lacks {text!r}")
ids = [r[0] for r in rows]
if len(set(ids)) != len(ids) or len(ids) < 40:
    bad.append(f"ANCHOR count {len(ids)}")
used = set()
for a, b in re.findall(r"\bA(\d+)(?:–A(\d+))?", doc.split("## 12.")[0]):
    used |= set(range(int(a), int(b or a) + 1))
bad += [f"ANCHOR A{n} cited but not listed" for n in used if f"A{n}" not in ids]
callers = [("crates/yarm-fs-servers/src/fs/ramfs/session_witness.rs", 516),
           ("crates/yarm-fs-servers/src/fs/ramfs/session_ring_e2e.rs", 216),
           ("crates/yarm-user-rt/tests/fork_epoch.rs", 82)]
found = sorted((l.split(":")[1], int(l.split(":")[2])) for l in
               git("grep", "-nF", "Window::forged(", base, "--", "crates", "src", "tests").splitlines())
if found != sorted(callers):
    bad.append(f"FORGED callers {found}")
secs = set(re.findall(r"^#{2,3} (\d+(?:\.\d+)?)", doc, re.M))
for s in re.findall(r"(?<!`)§(\d+(?:\.\d+)?)", doc.replace("`doc/VFS.md` §3.8", "")):
    if s not in secs:
        bad.append(f"SECTION §{s} does not exist")
for b in bad:
    print(b)
print(f"DOC_CHECK files={len(changed)} anchors={len(rows)} cited={len(used)} callers={len(found)} "
      f"sections={len(secs)} result={'fail' if bad else 'ok'}")
sys.exit(bool(bad))
