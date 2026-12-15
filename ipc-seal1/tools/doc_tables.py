#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""IPC-SEAL1 — the audit's per-boot tables (markdown), generated from sample/*.json.

usage: doc_tables.py <sample-dir> > tables.md
"""
import glob
import json
import os
import sys

COND = [("terminals_balance", "term"), ("eligibility_balances", "elig"), ("completed_positive", "done>0"),
        ("no_confinement_decline", "conf"), ("no_fallback_after_terminal", "fb"),
        ("reserve_resolves", "r=c+x"), ("no_orphaned_lease", "orphan"),
        ("terminals_mutually_exclusive", "excl"), ("watermark_bounded", "hwm"), ("fuses_clear", "fuses"),
        ("no_broad_entry", "broad")]


def label(i):
    return i.replace("hist_st1_", "ST1 ").replace("hist_vs1_", "VS1 ").replace("q4_", "q4 ").replace("q5_", "q5 ")


def main():
    d = sys.argv[1]
    js = {os.path.basename(f)[:-5]: json.load(open(f)) for f in glob.glob(os.path.join(d, "*.json"))}
    order = sorted(js, key=lambda i: (i.startswith("hist"), i.split("_", 1)[1] if not i.startswith("hist") else i))
    print("| boot | dir | " + " | ".join(c[1] for c in COND) + " | first failing | seal |")
    print("|---|---|" + "---|" * len(COND) + "---|---|")
    missing = []
    for i in order:
        s = js[i]["seal"]
        seal = s["seal"]
        sealtxt = (f"`{seal['nr6_ok']}/{seal['nr7_ok']}/{seal['census_ok']}` {seal['result']}"
                   if isinstance(seal, dict) else "absent")
        for dr in ("nr6", "nr7"):
            x = s["directions"].get(dr, {})
            if x.get("status") != "present":
                missing.append(i)
                break
            c, a, f = x["counters"], x["ack"], x["fuses"]
            fp = x["flags_printed"]
            cells = []
            for key, _ in COND:
                v = fp[key]
                val = ""
                if key == "terminals_balance" and v == 0:
                    over = sum(int(c[k]) for k in ("preflight", "pre_txn", "completed", "failed", "fallback")) - int(c["attempts"])
                    val = f" (+{over})"
                if key == "no_orphaned_lease" and v == 0:
                    val = f" (+{x['lease_excess']})"
                if key == "fuses_clear" and v == 0:
                    val = " (" + ",".join(f"{k}={vv}" for k, vv in f.items()
                                          if k not in ("dir", "spent_probes") and vv != "0") + ")"
                cells.append(("**0**" if v == 0 else str(v)) + val)
            ff = x["first_failing_condition"] or "—"
            print(f"| {label(i)} | {dr} | " + " | ".join(cells) + f" | {ff} | {sealtxt if dr == 'nr6' else ''} |")
    print()
    print("No attestation (console-quiet; `KCONSOLE_MODE mode=quiet`): " + ", ".join(label(i) for i in sorted(set(missing))) + ".")
    print()
    # raw numbers for the failing families
    print("| boot | dir | attempts | completed | failed | preflight | arbitrated | reserve | commit | consume | release | rel_after_consume | cancel | live | excess | consume−rac | TO_BUFFERED (RecordFull/WouldBlock) | CLAIM_LOST | REFUSED_PRE_LOCK answer/edge | OVERWRITE_FUSE |")
    print("|---|---|" + "---|" * 18)
    for i in order:
        s = js[i]["seal"]
        rt = s["routes"]
        for dr in ("nr6", "nr7"):
            x = s["directions"].get(dr, {})
            if x.get("status") != "present":
                continue
            if all(v == 1 for v in x["flags_printed"].values()):
                continue
            c, a = x["counters"], x["ack"]
            tbr = s["to_buffered_reasons"]
            tb = f"{rt.get('IPCCALL_DIRECT_TO_BUFFERED', 0)} ({tbr.get('Some(RecordFull)', 0)}/{tbr.get('Some(WouldBlock)', 0)})" if dr == "nr6" else "—"
            print(f"| {label(i)} | {dr} | {c['attempts']} | {c['completed']} | {c['failed']} | {c['preflight']} | {c['arbitrated']} | "
                  f"{a['reserve']} | {a['commit']} | {a['consume']} | {a['release']} | {a['rel_after_consume']} | {a['cancel']} | {a['live']} | "
                  f"{x['lease_excess']} | {x['consume_minus_rel_after_consume']} | {tb} | "
                  f"{rt.get('IPCCALL_DIRECT_RECEIVE_CLAIM_LOST', 0) if dr == 'nr6' else '—'} | "
                  f"{rt.get('IPCREPLY_DIRECT_REFUSED_PRE_LOCK:answer', 0)}/{rt.get('IPCREPLY_DIRECT_REFUSED_PRE_LOCK:edge', 0) if dr == 'nr7' else '—'} | "
                  f"{rt.get('IPCCALL_DIRECT_ACK_OVERWRITE_FUSE', 0) if dr == 'nr6' else rt.get('IPCREPLY_DIRECT_ACK_OVERWRITE_FUSE', 0)} |")
    print()
    # route / U6 / terminal-claim summary
    print("| boot | IPCCALL_PARK_SPLIT_PUBLISHED | U6 committed / reply-authority reclaimed | TERMINAL_CLAIM commit settled=1 | other TERMINAL_CLAIM | CAP_SETTLED committed=1 |")
    print("|---|---|---|---|---|---|")
    for i in order:
        rt = js[i]["seal"]["routes"]
        other = sum(v for k, v in rt.items() if k.startswith("TERMINAL_CLAIM") and k != "TERMINAL_CLAIM resolution=commit settled=1 result=ok")
        print(f"| {label(i)} | {rt.get('IPCCALL_PARK_SPLIT_PUBLISHED', 0)} | {rt.get('U6_BLOCKING_SEND_COMMITTED', 0)} / "
              f"{rt.get('U6_BLOCKING_SEND_REPLY_AUTHORITY_RECLAIMED', 0)} | "
              f"{rt.get('TERMINAL_CLAIM resolution=commit settled=1 result=ok', 0)} | {other} | {rt.get('CAP_SETTLED terminal_committed=1', 0)} |")


if __name__ == "__main__":
    main()
