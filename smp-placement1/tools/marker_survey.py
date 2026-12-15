#!/usr/bin/env python3
# SMP-PLACEMENT1: count, per marker name, the lines carrying a CPU-ish field in one boot log
# (read from stdin, gz handled by the caller). Prints the top markers and their cpu= value spread.
import re, sys, collections
CPU = re.compile(r"\b(cpu|target_cpu|chosen_cpu|home|cpu_id|hart)=(\d+)")
NAME = re.compile(r"^(?:USER_LOG tid=\d+ msg=)?([A-Z][A-Z0-9_]{3,})")
cnt = collections.Counter(); spread = collections.defaultdict(collections.Counter)
for line in sys.stdin.buffer:
    x = line.decode("utf-8", "replace")
    m = CPU.findall(x)
    if not m:
        continue
    n = NAME.match(x)
    name = n.group(1) if n else "?"
    cnt[name] += 1
    for k, v in m[:2]:
        spread[name][f"{k}={v}"] += 1
for name, c in cnt.most_common(int(sys.argv[1]) if len(sys.argv) > 1 else 40):
    print(f"{c:8d} {name:48s} {dict(spread[name].most_common(6))}")
