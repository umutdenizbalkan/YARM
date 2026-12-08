#!/usr/bin/env python3
"""VFS-SESSION1 C-2 path comparison: pool the graded direct-session sections of benchmark boots.

Usage: vs1-direct-report.py samples.json...   (written by grade-vfs-perf.py, quiet boots)

Written after qual-1 started, while its boots ran; it computes only the quantities predeclared for
C-2 (relay vs inline vs registered amortized vs registered per operation; 103/104/105/512/4096/8192
bytes; 32 iterations each) and the separately accounted OPEN and direct-op latencies. Inputs are
the grader's samples.json: per boot and method/size it holds the sample count, p50/p99 (nearest
rank over that boot's 32 samples), ops/s over the boot's window, and per-op requests, IPC payload
bytes, copies and map calls. Pooling: ops/s and bytes/s are total operations (bytes) over the sum
of the boots' windows; p50 and p99 are reported as the range of the per-boot values (the raw
per-sample latencies are not logged for the sweep). Per-op counters are reported as a range when
boots differ. Every number is a QEMU measurement on the guest's CLOCK_MONOTONIC.
"""
import json
import sys

METHODS = ["relay", "inline", "reg_amortized", "reg_unamortized"]


def rng(v, scale=1.0, fmt="{:.0f}"):
    lo, hi = min(v) / scale, max(v) / scale
    return fmt.format(lo) if lo == hi else f"{fmt.format(lo)}–{fmt.format(hi)}"


def main(paths):
    by_arch = {}
    for p in paths:
        d = json.load(open(p))
        if d.get("console_mode") != "quiet":
            print(f"skip {p}: console_mode={d.get('console_mode')}", file=sys.stderr)
            continue
        by_arch.setdefault(d["arch"], []).append((p, d))
    for arch, boots in sorted(by_arch.items()):
        print(f"\n### {arch} — {len(boots)} quiet boots: " + ", ".join(p.split('/')[-2] for p, _ in boots))
        print("\n| size | method | boots | samples | ops/s (pooled; per-boot range) | bytes/s | p50 µs (per-boot range) "
              "| p99 µs | requests/op | IPC payload B/op | copies B/op | map calls/op |")
        print("|---|---|---|---|---|---|---|---|---|---|---|---|")
        cells = {}
        for _, d in boots:
            for s in d["direct"]["sweep"]:
                cells.setdefault((s["size"], s["method"]), []).append(s)
        for size in sorted({k[0] for k in cells}):
            for m in METHODS:
                v = cells.get((size, m))
                if not v:
                    continue
                n = sum(s["samples"] for s in v)
                win = sum(s["samples"] / s["ops_per_s"] for s in v)
                ok = sum(s["ok"] for s in v)
                assert ok == n, (arch, size, m, ok, n)
                print(f"| {size} | {m} | {len(v)} | {n} | {n / win:.0f} ({rng([s['ops_per_s'] for s in v])}) "
                      f"| {n * size / win:.0f} | {rng([s['p50_ns'] for s in v], 1e3)} | {rng([s['p99_ns'] for s in v], 1e3)} "
                      f"| {rng([s['req_per_op'] for s in v], fmt='{:g}')} | {rng([s['payload_per_op'] for s in v], fmt='{:g}')} "
                      f"| {rng([s['copy_per_op'] for s in v], fmt='{:g}')} | {rng([s['maps_per_op'] for s in v], fmt='{:g}')} |")
        print("\nSeparately accounted (one each per boot; per-boot range, µs):")
        opens = []
        for p, _ in boots:
            for line in open(p.rsplit("/", 1)[0] + "/boot.norm.log", errors="replace"):
                if "msg=VS1_D_OPEN " in line:
                    opens.append(int(line.split("lat=")[1].split()[0]))
        print(f"- OPEN through VFS to a delegated session (VS1_D_OPEN lat): {rng(opens, 1e3)} over {len(opens)} boots")
        ops = {}
        for _, d in boots:
            for o in d["direct"]["ops"]:
                ops.setdefault(o["tag"], []).append(o)
        for tag, v in ops.items():
            print(f"- warm {tag}: n={v[0]['n']} bytes, {rng([o['lat'] for o in v], 1e3)} µs; requests {rng([o['req'] for o in v], fmt='{:g}')}, "
                  f"IPC payload {rng([o['pay'] for o in v], fmt='{:g}')} B, copies {rng([o['copy'] for o in v], fmt='{:g}')} B, "
                  f"map calls {rng([o['maps'] for o in v], fmt='{:g}')}")
        be = [d["direct"]["backend"] for _, d in boots]
        print(f"- backend: steady-state map calls {rng([b['d_maps_steady'] for b in be], fmt='{:g}')}, "
              f"registration map calls {rng([b['d_maps_reg'] for b in be], fmt='{:g}')}")
        print("- registration cost: reg_unamortized − reg_amortized at equal size (table above); teardown: the CLOSE phase "
              "(vfs-perf-report.py k=close) and VS1_D_END closed/released_windows")


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
