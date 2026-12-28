#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""single_edits.py GRADER LOG [--expect-old]: the thirteen single edits of VM-COW-LIFETIME1 (T1),
each on a fresh copy of the archived three-CPU log. Every edit must hit exactly one line. Prints
what GRADER says about each. With --expect-old: the first eleven pass and the last two fail; without
it: all are rejected, by ORDER, and none by an exception."""
import importlib.util, re, sys
from pathlib import Path

spec = importlib.util.spec_from_file_location("grader", sys.argv[1])
g = importlib.util.module_from_spec(spec); spec.loader.exec_module(g)
log, old = Path(sys.argv[2]).read_text(errors="replace"), "--expect-old" in sys.argv
S, T, VA = 10011, 10012, "0x3a680000"
COPY = rf"^VM_COW_SPLIT_COMMITTED cpu=2 tid={T} asid=1 va={VA} .*$"
TFAULT = rf"^VS2_STORE_FAULT tid={T} cpu=2 asid=1 va={VA} hold=12 outcome=committed$"
SFAULT = rf"^VS2_STORE_FAULT tid={S} cpu=1 asid=1 va={VA} hold=12 outcome=overtaken$"


def line(pattern, a, b):
    """Replace a by b, once, in the one line that matches."""
    def edit(text):
        hits = [m for m in re.finditer(pattern, text, re.M)]
        assert len(hits) == 1, (pattern, len(hits))
        m = hits[0]; assert m.group(0).count(a) == 1, (m.group(0), a)
        return text[:m.start()] + m.group(0).replace(a, b) + text[m.end():]
    return edit


def move(text):
    f = re.findall(rf"^VS2_FENCED tid={T} .*hold=12 .*\n", text, re.M); assert len(f) == 1
    text = text.replace(f[0], "")
    m = re.findall(TFAULT.rstrip("$") + r"\n", text, re.M); assert len(m) == 1
    return text.replace(m[0], m[0] + f[0])


def drop(text):
    out, n = re.subn(TFAULT.rstrip("$") + r"\n", "", text, flags=re.M); assert n == 1
    return out


EDITS = [
    ("T's copy: acked=0", line(COPY, "acked=1", "acked=0")),
    ("T's copy: asid=99", line(COPY, "asid=1 ", "asid=99 ")),
    ("T's copy: cpu=0", line(COPY, "cpu=2", "cpu=0")),
    ("T's fault: asid=99", line(TFAULT, "asid=1 ", "asid=99 ")),
    ("S's outcome: already_writable", line(SFAULT, "overtaken", "already_writable")),
    ("S's fault: hold=11", line(SFAULT, "hold=12", "hold=11")),
    ("T's fault: two outcomes", line(TFAULT, "outcome=committed", "outcome=overtaken outcome=committed")),
    ("early unwind: reservation_restored=0", line(r"^FORK_TXN_UNWOUND child_tid=10032 .*$", "reservation_restored=1", "reservation_restored=0")),
    ("late unwind: task_removed=0", line(r"^FORK_TXN_UNWOUND_PUBLISHED child_tid=10034 .*$", "task_removed=1", "task_removed=0")),
    ("T's invalidation after its copy", move),
    ("the late hold has the early one's number", line(r"^VS2_ORDER_HOLD id=11 .*$", "id=11 ", "id=10 ")),
    ("hold 12 ended by its bound", line(r"^VS2_ORDER_HOLD id=12 .*$", "end=observed", "end=bound")),
    ("T's fault is missing", drop),
]
bad = 0
assert not (f := g.grade(log, 0, "x86_64", 3)), f
print("original: pass")
for n, (why, edit) in enumerate(EDITS):
    text = edit(log)
    assert text != log
    fails = g.grade(text, 0, "x86_64", 3)
    ok = bool(fails) == (n >= 11) if old else bool(fails) and {r for r, _ in fails} <= {"ORDER", "FIELDS"}
    bad += not ok
    print(f"{n + 1:2} {'as expected' if ok else 'WRONG':11} {'rejected' if fails else 'passed':8} {why}: "
          + "; ".join(f"{r}: {w[:170]}" for r, w in fails[:3]))
print(f"SINGLE_EDITS n={len(EDITS)} wrong={bad}"); sys.exit(bad != 0)
