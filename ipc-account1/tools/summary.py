#!/usr/bin/env python3
"""One table row per boot from <dir>/<job>/{account.json,run.txt}. usage: summary.py <dir>/<job>..."""
import json, os, re, sys
print("| Boot | head | rc wrapper/scan | s | restores nr6/nr7 | excess without restores | hand-offs | nr7 preflight/failed | not_committed nr6/nr7 | duplicate_release nr6/nr7 | nr6_ok nr7_ok seal | D2 |")
print("|" + "---|" * 12)
for p in sys.argv[1:]:
    d = json.load(open(p + "/account.json")); r = open(p + "/run.txt").read(); q, y = d["directions"]["nr6"], d["directions"]["nr7"]
    g = lambda k: re.search(k + r"=(\S+)", r).group(1)
    d2 = open(p + "/d2.txt").read(); f = lambda v, k: v["fuses"].get(k, 0)
    h = " ".join(f"{k}={v}" for k, v in sorted(d["handoffs"].items())) or "0"
    print("| " + " | ".join(map(str, [os.path.basename(p), g("head")[:8], g("wrapper_rc") + "/" + g("account_rc"), g("secs"), f"{q['restores']}/{y['restores']}",
        f"{q['excess_without_restores']}/{y['excess_without_restores']}", h, f"{y['preflight']}/{y['failed']}", f"{f(q,'not_committed')}/{f(y,'not_committed')}",
        f"{f(q,'duplicate_release')}/{f(y,'duplicate_release')}", f"{d['nr6_ok']} {d['nr7_ok']} {d['full_seal']}",
        re.search(r"verdict=(\w+) races=\d+", d2).group(0) + (" lost" if "lost_records=1" in d2 else "")])) + " |")
