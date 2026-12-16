#!/usr/bin/env python3
"""IPC-LEASE1 Q2 — scan Phase B boots for the production seal under Addendum 1's rules.

Usage: seal_scan.py <boot-log>...   (plain or .gz)

Per boot and per direction it reports:
- d = reserve - (consume + release + cancel + live). d <= 0 is the IPC-SF02 shape; d > 0 is an
  unaccounted reservation (ownership failure).
- term = (preflight + pre_txn + completed + failed + fallback) - attempts, compared with the count
  of IPCREPLY_DIRECT_REFUSED_PRE_LOCK ... reason= lines (the IPC-SF03 shape for NR 7).
- the fuses, the release-anomaly markers (by class), and the waiter census and bijection.

The last occurrence of each line family is used: the seal is printed once, at the quiescent point.
Output is one line per boot and direction, plus OWNERSHIP_FAIL lines for any Addendum 1 failure.
"""
import gzip
import re
import sys


def kv(s):
    return dict(re.findall(r"(\w+)=([^\s]+)", s))


def lines_of(path):
    op = gzip.open if path.endswith(".gz") else open
    with op(path, "rb") as fh:
        for raw in fh:
            for part in raw.decode("utf-8", "replace").split("\r"):
                yield part.rstrip("\n")


def scan(path):
    last = {}
    anomalies = []
    pre_lock = 0
    for line in lines_of(path):
        for tag in ("IPC_DIRECT_PRODUCTION_QUIESCENT ", "IPC_DIRECT_PRODUCTION_ACK_QUIESCENT ",
                    "IPC_DIRECT_PRODUCTION_ACK_FUSES ", "IPC_DIRECT_WAITER_CENSUS ",
                    "IPC_DIRECT_WAITER_BIJECTION ", "IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL "):
            i = line.find(tag)
            if i >= 0:
                d = kv(line[i:])
                last[(tag.strip(), d.get("dir", "-"))] = d
        if "IPC_DIRECT_ACK_RELEASE_ANOMALY" in line:
            anomalies.append(kv(line[line.index("IPC_DIRECT_ACK_RELEASE_ANOMALY"):]))
        if "IPCREPLY_DIRECT_REFUSED_PRE_LOCK" in line and "reason=" in line:
            pre_lock += 1
    out, fails = [], []
    seal = last.get(("IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL", "-"))
    if not seal:
        out.append(f"{path} seal=absent anomalies={len(anomalies)} pre_lock_refusals={pre_lock}")
    for dr in ("nr6", "nr7"):
        q = last.get(("IPC_DIRECT_PRODUCTION_QUIESCENT", dr))
        a = last.get(("IPC_DIRECT_PRODUCTION_ACK_QUIESCENT", dr))
        f = last.get(("IPC_DIRECT_PRODUCTION_ACK_FUSES", dr))
        c = last.get(("IPC_DIRECT_WAITER_CENSUS", dr))
        b = last.get(("IPC_DIRECT_WAITER_BIJECTION", dr))
        if not (q or a or f):
            continue
        n = lambda d, k: int(d.get(k, 0)) if d else 0
        d = n(a, "reserve") - (n(a, "consume") + n(a, "release") + n(a, "cancel") + n(a, "live"))
        term = (n(q, "preflight") + n(q, "pre_txn") + n(q, "completed") + n(q, "failed")
                + n(q, "fallback")) - n(q, "attempts")
        fuses = {k: v for k, v in (f or {}).items() if k != "dir" and v != "0"}
        out.append(f"{path} dir={dr} d={d} term_over={term} pre_lock_refusals={pre_lock} "
                   f"fuses={fuses or '-'} census_mismatch={c.get('receive_mismatch', '?') if c else '-'} "
                   f"bijection={b.get('result', '?') if b else '-'}")
        if d > 0:
            fails.append(f"{dr} d={d}: an unaccounted reservation")
        if dr == "nr6" and term != 0:
            fails.append(f"nr6 terminal imbalance {term}")
        if dr == "nr7" and term not in (0, pre_lock):
            fails.append(f"nr7 terminal over-count {term} != pre-lock refusals {pre_lock}")
        if n(f, "endpoint_live"):
            fails.append(f"{dr} endpoint_live={n(f, 'endpoint_live')}")
        if c and c.get("receive_mismatch", "0") != "0":
            fails.append(f"{dr} receive_mismatch={c['receive_mismatch']}")
        if b and b.get("result") not in (None, "ok"):
            fails.append(f"{dr} bijection={b.get('result')}")
    classes = {}
    for x in anomalies:
        key = (x.get("store"), x.get("class"))
        classes[key] = classes.get(key, 0) + 1
    if anomalies:
        out.append(f"{path} anomaly_markers=" + ",".join(f"{s}:{c}={k}" for (s, c), k in sorted(classes.items())))
    for x in fails:
        out.append(f"{path} OWNERSHIP_FAIL {x}")
    return out, anomalies


def main():
    bad = 0
    for p in sys.argv[1:]:
        out, _ = scan(p)
        for line in out:
            print(line)
            bad += "OWNERSHIP_FAIL" in line
    print(f"SEAL_SCAN boots={len(sys.argv) - 1} ownership_failures={bad}")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
