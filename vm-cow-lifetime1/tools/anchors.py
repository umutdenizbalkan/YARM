"""usage: anchors.py TREE [--fix] : every row of doc/VM_SHARED_DESIGN.md §12 names a line that holds its text."""
import re, sys
t = sys.argv[1]; p = f"{t}/doc/VM_SHARED_DESIGN.md"; s = open(p).read(); bad = n = 0; out = []
for l in s.split("\n"):
    if re.match(r"\| A\d+ ", l):
        n += 1
        i, loc, x = [c.strip().strip("`") for c in l.strip().strip("|").split(" | ")]
        f, k = loc.rsplit(":", 1); L = open(f"{t}/{f}").read().split("\n")
        if x not in L[int(k) - 1]:
            bad += 1; c = [q + 1 for q, y in enumerate(L) if x in y]
            print(i, loc, "->", c); l = l.replace(f"{f}:{k}`", f"{f}:{min(c, key=lambda q: abs(q - int(k)))}`")
    out.append(l)
if "--fix" in sys.argv: open(p, "w").write("\n".join(out))
print(f"ANCHORS rows={n} stale={bad} result={'ok' if not bad else 'fail'}"); sys.exit(bool(bad))
