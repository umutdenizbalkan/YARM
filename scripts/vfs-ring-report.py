#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""VFS-RING1 — the benchmark report: the queue pair against the warm registered direct RPC, from
the `samples.json` files scripts/grade-vfs-ring.py writes (one per quiet ring boot).

Usage: vfs-ring-report.py [--markdown] PORT=samples.json [PORT=samples.json ...]
(a port may be given several times, one per boot).

Per (port, size, depth, path), pooled over every round of every boot given:
  runs        number of runs (2 rounds x boots)
  ops/s       ops / wall time of each run (guest CLOCK_MONOTONIC), the median run and the
              min-max over runs (run-to-run variation)
  bytes/s     useful (byte-checked) bytes / wall time, median run
  p50 / p99   end-to-end latency over all pooled raw samples (nearest rank), with n
              ring: submission to the moment the client handled the completion (one clock read per
              reaped batch); rpc: one synchronous call (two clock reads around it)
  ipc/op      IPC calls per completed op (ring: doorbells + ring RPCs; rpc: one NR 6 each)
  ops/bell    completed ops per doorbell (ring)
  depth       in flight at each submission, mean (max) — the client's view
  ops/pass    entries the backend accepted per pass that accepted any (VR1_BENCH_B
              d_accepted / d_batches) — the depth the backend actually saw
  waits/op    the client's futex waits per op (ring)
Then, per (port, size, depth): ring/rpc ops/s ratio per interleaved round (min-max) and the
verdict: `faster` / `slower` when the two paths' run ranges do not overlap, else `within
variation`. Depth 1 is called out: a ring slower than the RPC there is a depth-1 regression.
"""
import json
import statistics
import sys


def pct(vals, q):
    if not vals:
        return 0
    s = sorted(vals)
    k = max(0, min(len(s) - 1, int(-(-q * len(s) // 100)) - 1))
    return s[k]


def load(args):
    runs = []
    for a in args:
        port, path = a.split("=", 1)
        with open(path) as fh:
            d = json.load(fh)
        for r in d["runs"]:
            r = dict(r)
            r["port"], r["boot"] = port, path
            runs.append(r)
    return runs


def fnum(r, k):
    return int(r.get(k, "0"))


def summarize(runs):
    cells = {}
    for r in runs:
        if r.get("st") != "0" or fnum(r, "ops") == 0:
            continue
        key = (r["port"], fnum(r, "z"), fnum(r, "d"), r["path"])
        cells.setdefault(key, []).append(r)
    rows = {}
    for key, rs in sorted(cells.items()):
        ops = sum(fnum(r, "ops") for r in rs)
        per_run = [fnum(r, "ops") / (fnum(r, "ns") / 1e9) for r in rs if fnum(r, "ns") > 0]
        bps = [fnum(r, "bytes") / (fnum(r, "ns") / 1e9) for r in rs if fnum(r, "ns") > 0]
        samples = [v for r in rs for v in r.get("samples", [])]
        bells = sum(fnum(r, "bells") for r in rs)
        rows[key] = dict(
            runs=len(rs),
            ops_s=statistics.median(per_run) if per_run else 0,
            ops_s_min=min(per_run) if per_run else 0,
            ops_s_max=max(per_run) if per_run else 0,
            bytes_s=statistics.median(bps) if bps else 0,
            p50=pct(samples, 50),
            p99=pct(samples, 99),
            n=len(samples),
            ipc_op=sum(fnum(r, "ipc") for r in rs) / ops,
            ops_bell=(ops / bells) if bells else float("inf"),
            depth=sum(fnum(r, "out_sum") for r in rs) / ops,
            depth_max=max(fnum(r, "out_max") for r in rs),
            waits_op=sum(fnum(r, "waits") for r in rs) / ops,
            per_pass=(sum(int(r.get("backend", {}).get("d_accepted", "0")) for r in rs)
                      / max(1, sum(int(r.get("backend", {}).get("d_batches", "0")) for r in rs))),
            per_round={(r["boot"], fnum(r, "round")): fnum(r, "ops") / (fnum(r, "ns") / 1e9) for r in rs if fnum(r, "ns")},
        )
    return rows


def main(argv):
    md = "--markdown" in argv
    args = [a for a in argv if a != "--markdown"]
    if not args:
        print(__doc__)
        return 2
    rows = summarize(load(args))
    out = []
    out.append("| port | bytes | depth | path | runs | ops/s (min-max) | bytes/s | p50 / p99 us (n) | ipc/op | ops/bell | depth (max) | ops/pass | waits/op |")
    out.append("|---|---|---|---|---|---|---|---|---|---|---|---|---|")
    for (port, z, d, path), r in rows.items():
        ob = "-" if path == "rpc" else ("inf" if r["ops_bell"] == float("inf") else f"{r['ops_bell']:.1f}")
        out.append(
            f"| {port} | {z} | {d} | {path} | {r['runs']} | {r['ops_s']:.0f} ({r['ops_s_min']:.0f}-{r['ops_s_max']:.0f}) "
            f"| {r['bytes_s']:.0f} | {r['p50'] / 1000:.0f} / {r['p99'] / 1000:.0f} ({r['n']}) | {r['ipc_op']:.3f} | {ob} "
            f"| {r['depth']:.1f} ({r['depth_max']}) | {'-' if path == 'rpc' else format(r['per_pass'], '.1f')} | {r['waits_op']:.2f} |")
    out.append("")
    out.append("| port | bytes | depth | ring/rpc ops/s per round (min-max) | verdict |")
    out.append("|---|---|---|---|---|")
    for (port, z, d, path), ring in rows.items():
        if path != "ring":
            continue
        rpc = rows.get((port, z, d, "rpc"))
        if not rpc:
            continue
        ratios = [ring["per_round"][k] / rpc["per_round"][k] for k in ring["per_round"] if k in rpc["per_round"]]
        if ring["ops_s_min"] > rpc["ops_s_max"]:
            verdict = "faster"
        elif ring["ops_s_max"] < rpc["ops_s_min"]:
            verdict = "slower" + (" (depth-1 regression)" if d == 1 else "")
        else:
            verdict = "within variation"
        rr = f"{min(ratios):.2f}-{max(ratios):.2f}" if ratios else "-"
        out.append(f"| {port} | {z} | {d} | {rr} | {verdict} |")
    print("\n".join(out))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
