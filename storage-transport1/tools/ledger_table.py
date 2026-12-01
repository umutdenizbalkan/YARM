#!/usr/bin/env python3
"""Tabulate the STORAGE-TRANSPORT1 witness ledger: for each ST1_CHECKPOINT, the last ST1_LEDGER of
init before it, and the CNode occupancy lines that follow that ledger line (init, the first and
second blkcache, the first and second block service). Usage: ledger_table.py boot.norm.log"""
import re
import sys


def kv(line):
    return dict(re.findall(r"(\w+)=([^\s]+)", line))


def main(path):
    lines = open(path, errors="replace").read().splitlines()
    tids = {}
    for l in lines:
        for key, pat in (("bc1", "INIT_BLKCACHE_SPAWN_V5_CALL_RETURN"),
                         ("vb1", "INIT_VIRTIO_BLK_SPAWN_V5_CALL_RETURN")):
            if pat in l and key not in tids:
                tids[key] = kv(l).get("child_tid")
        if "ST1_BACKEND_REPLACE " in l and "vb2" not in tids:
            tids["vb2"] = kv(l).get("new_tid")
        if "ST1_CACHE_REPLACE " in l and "bc2" not in tids:
            tids["bc2"] = kv(l).get("new_tid")
    cols = ["objects", "pages", "cap_refs", "map_refs", "transfer_mappings", "free_frames"]
    who = [("init", "1"), ("blkcache", tids.get("bc1")), ("block svc", tids.get("vb1")),
           ("blkcache 2", tids.get("bc2")), ("block svc 2", tids.get("vb2"))]
    print("| checkpoint | " + " | ".join(cols) + " | " + " | ".join(w for w, _ in who) + " |")
    print("|" + "---|" * (1 + len(cols) + len(who)))
    last = None
    for i, l in enumerate(lines):
        if "ST1_LEDGER event=" in l and " tid=1 " in l:
            last = i
        m = re.search(r"msg=ST1_CHECKPOINT tag=(\w+)", l)
        if m and last is not None:
            led = kv(lines[last])
            ev = led.get("event")
            occ = {}
            for l2 in lines[last + 1:i]:
                if l2.startswith("ST1_LEDGER_CNODE") and f"event={ev} " in l2:
                    k = kv(l2)
                    occ.setdefault(k.get("pid"), k.get("occupied"))
            row = [led.get(c, "?") for c in cols] + [occ.get(t, "-") if t else "-" for _, t in who]
            print(f"| {m.group(1)} | " + " | ".join(row) + " |")
    print(f"\n(tids: {tids})")


if __name__ == "__main__":
    main(sys.argv[1])
