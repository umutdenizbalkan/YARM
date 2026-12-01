#!/usr/bin/env python3
"""Record tables from vfs-perf-report.py's plain output (key=value rows)."""
import sys, re
rows = []
for line in open(sys.argv[1]):
    if line.startswith("block "):
        continue
    d = dict(kv.split("=", 1) for kv in line.split())
    rows.append(d)
key = lambda r: (r["arch"], r["k"], r["n"])
by = {}
for r in rows:
    by.setdefault(key(r), {})[r["trace"]] = r
print("| port | op | clients | mode | boots | samples | ops/s (per-boot range) | bytes/s | p50 ms | p99 ms | VFS NR 15/op | console lines/op |")
print("|---|---|---|---|---|---|---|---|---|---|---|---|")
for (a, k, n) in sorted(by, key=lambda x: (["x86_64", "aarch64", "riscv64"].index(x[0]), ["statx", "read"].index(x[1]), x[2])):
    for m in ("off", "on", "ungated"):
        r = by[(a, k, n)].get(m)
        if not r:
            continue
        f = lambda x: float(r[x])
        bps = f"{f('bytes_per_s'):.0f}" if k == "read" else "–"
        cl = f"{f('console_per_op'):.0f}" if m != "ungated" else "n/m"
        print(f"| {a} | {k.upper()} | {n} | {m if m!='ungated' else 'baseline (A)'} | {r['boots']} | {r['samples']} | "
              f"{f('ops_per_s'):.1f} ({f('ops_per_s_min'):.1f}–{f('ops_per_s_max'):.1f}) | {bps} | "
              f"{f('p50_us')/1e3:.1f} | {f('p99_us')/1e3:.1f} | {f('nr15_per_op'):.3f} | {cl} |")
