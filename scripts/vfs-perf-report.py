#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""VFS-PERF1 — pool graded benchmark boots into the paired comparison.

Usage: vfs-perf-report.py [--markdown] samples.json...   (each written by grade-vfs-perf.py)
       vfs-perf-report.py --self-test

Groups the boots by (arch, VFS trace mode, kernel console mode) and, per operation kind (STATX,
READ, OPEN and CLOSE, the bracket calibration CAL) and client count, pools every raw
sample: operations/s (all operations over the sum of the phase windows), bytes/s, p50 and p99
latency (nearest rank) with the sample count, the per-boot spread of operations/s, VFS's NR 15
calls and IPC legs per completed operation, and console lines per operation. The blocking
repetitions are pooled per group. Every number is a QEMU measurement on the guest's
CLOCK_MONOTONIC; nothing here is converted to hardware time.
"""
import json
import sys


def pct(v, p):
    if not v:
        return None
    s = sorted(v)
    return s[max(1, -(-p * len(s) // 100)) - 1]


def pool(boots):
    groups = {}
    for b in boots:
        groups.setdefault((b.get("arch"), b.get("trace_mode"), b.get("console_mode") or "none"),
                          []).append(b)
    out = []
    for (arch, mode, console), bs in sorted(groups.items(), key=lambda x: tuple(map(str, x[0]))):
        for k in ("statx", "read", "open", "close", "cal"):
            src = "open" if k == "close" else k
            for n in (1, 3):
                ph = [p for b in bs for p in b["phases"] if p["k"] == src and p["n"] == n]
                if not ph:
                    continue
                lat = [v for p in ph for v in (p.get("samples2_ns", []) if k == "close" else p["samples_ns"])]
                ops = sum(p["ops"] for p in ph)
                win = sum(p["window_ns"] for p in ph)
                req = sum(p["vfs"]["vfs_req"] for p in ph)
                per_boot = []
                for b in bs:
                    bp = [p for p in b["phases"] if p["k"] == src and p["n"] == n]
                    w = sum(p["window_ns"] for p in bp)
                    if w:
                        per_boot.append(sum(p["ops"] for p in bp) / (w / 1e9))
                per = lambda key: sum(p["vfs"][key] for p in ph) / req if req else 0.0
                out.append(dict(
                    arch=arch, trace=mode, console=console, k=k, n=n, boots=len(bs), samples=len(lat),
                    ops_per_s=ops / (win / 1e9) if win else 0.0,
                    ops_per_s_min=min(per_boot) if per_boot else 0.0,
                    ops_per_s_max=max(per_boot) if per_boot else 0.0,
                    bytes_per_s=sum(p["bytes"] for p in ph) / (win / 1e9) if win else 0.0,
                    p50_us=pct(lat, 50) / 1e3, p99_us=pct(lat, 99) / 1e3,
                    nr15_per_op=per("vfs_nr15"), nr6_per_op=per("vfs_nr6"),
                    recv_per_op=per("vfs_recv"), nr7_per_op=per("vfs_nr7"),
                    sess_per_op=per("vfs_sess"), live_per_op=per("vfs_live"),
                    console_per_op=sum(p.get("console_lines", 0) for p in ph) / req if req else 0.0,
                    user_per_op=sum(p.get("user_lines", 0) for p in ph) / req if req else 0.0,
                    suppressed_per_op=(sum(p.get("suppressed") or 0 for p in ph) / req) if req else 0.0))
        blocks = [x for b in bs for x in b["blocks"]]
        if blocks:
            out.append(dict(
                arch=arch, trace=mode, console=console, k="block", n=len(blocks), boots=len(bs),
                blocked=sum(x["b_after_release"] for x in blocks),
                b_wait_ms=[round(x["b_wait_ns"] / 1e6, 1) for x in blocks],
                b_after_release_ms=[round(x["b_done_minus_release_ns"] / 1e6, 1) for x in blocks],
                unloaded_ms=[round(x["unloaded_ns"] / 1e6, 1) for x in blocks]))
    return out


def render(rows, markdown):
    if markdown:
        print("| arch | trace | console | op | clients | boots | samples | ops/s (boot min–max) | bytes/s | "
              "p50 µs | p99 µs | VFS NR 15/op | NR 6/op | recv/op | NR 7/op | NR 21 sess/op | "
              "NR 21 live/op | console lines/op | suppressed/op |")
        print("|" + "---|" * 19)
    for r in rows:
        if r["k"] == "block":
            continue
        if markdown:
            print(f"| {r['arch']} | {r['trace']} | {r['console']} | {r['k']} | {r['n']} | {r['boots']} | {r['samples']} | "
                  f"{r['ops_per_s']:.1f} ({r['ops_per_s_min']:.1f}–{r['ops_per_s_max']:.1f}) | "
                  f"{r['bytes_per_s']:.0f} | {r['p50_us']:.0f} | {r['p99_us']:.0f} | {r['nr15_per_op']:.3f} | "
                  f"{r['nr6_per_op']:.3f} | {r['recv_per_op']:.3f} | {r['nr7_per_op']:.3f} | "
                  f"{r['sess_per_op']:.3f} | {r['live_per_op']:.3f} | {r['console_per_op']:.1f} | "
                  f"{r['suppressed_per_op']:.1f} |")
        else:
            print(" ".join(f"{k}={v:.3f}" if isinstance(v, float) else f"{k}={v}" for k, v in r.items()))
    for r in rows:
        if r["k"] != "block":
            continue
        print(f"{'' if not markdown else '- '}block {r['arch']} trace={r['trace']} console={r['console']} reps={r['n']} "
              f"boots={r['boots']} b_completed_after_release={r['blocked']}/{r['n']} "
              f"b_wait_ms={r['b_wait_ms']} b_done_after_release_ms={r['b_after_release_ms']} "
              f"unloaded_ms={r['unloaded_ms']}")


def self_test():
    ph = lambda k, n, lat, win: dict(k=k, n=n, ops=len(lat), window_ns=win, samples_ns=lat, bytes=0,
                                     vfs=dict(vfs_req=len(lat), vfs_nr15=0, vfs_nr6=len(lat),
                                              vfs_recv=len(lat), vfs_nr7=len(lat), vfs_sess=len(lat),
                                              vfs_live=0), console_lines=10 * len(lat), user_lines=0)
    blk = dict(b_after_release=1, b_wait_ns=5e8, b_done_minus_release_ns=3e7, unloaded_ns=2e7)
    a = dict(arch="x86_64", trace_mode="off", phases=[ph("statx", 1, [1000, 2000, 3000, 4000], 10 ** 9)],
             blocks=[blk])
    b = dict(arch="x86_64", trace_mode="off", phases=[ph("statx", 1, [5000] * 4, 2 * 10 ** 9)], blocks=[blk])
    rows = pool([a, b])
    st = [r for r in rows if r["k"] == "statx"][0]
    assert st["samples"] == 8 and st["boots"] == 2
    assert abs(st["ops_per_s"] - 8 / 3) < 1e-9, st
    assert st["ops_per_s_min"] == 2.0 and st["ops_per_s_max"] == 4.0
    assert st["p50_us"] == 4.0 and st["p99_us"] == 5.0
    assert st["console_per_op"] == 10.0 and st["nr6_per_op"] == 1.0
    bl = [r for r in rows if r["k"] == "block"][0]
    assert bl["blocked"] == 2 and bl["n"] == 2
    print("vfs-perf-report self-test ok")


def main(argv):
    if argv[:1] == ["--self-test"]:
        self_test()
        return 0
    md = "--markdown" in argv
    paths = [a for a in argv if a != "--markdown"]
    if not paths:
        print(__doc__)
        return 2
    boots = [json.load(open(p)) for p in paths]
    render(pool(boots), md)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
