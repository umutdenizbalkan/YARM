#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""IPC-SEAL1 Q1.3 / Q1.4a-c / Q1.5 — the predeclared pass conditions, evaluated over the outputs.

usage: q1_check.py <sample-dir> <d2-controls.tsv> <sample.tsv>
"""
import glob
import json
import os
import sys


def main():
    sdir, d2tsv, sample = sys.argv[1:4]
    res = {}
    ids = [l.split("\t")[0] for l in open(sample) if l.strip() and not l.startswith("#")]
    js = {os.path.basename(f)[:-5]: json.load(open(f)) for f in glob.glob(os.path.join(sdir, "*.json"))}

    # Q1.3
    bad = []
    for i in ids:
        r = js.get(i)
        if r is None or r["rc"] != 0:
            bad.append(f"{i}:no_result")
            continue
        s = r["seal"]
        if s["truncated_records"]:
            bad.append(f"{i}:truncated")
        quiet = any(k.startswith("KCONSOLE_MODE mode=quiet") for k in s["routes"])
        for d, x in s["directions"].items():
            if x.get("status") != "present":
                if not quiet:
                    bad.append(f"{i}:{d}:missing_not_quiet")
                continue
            if any(v is False for v in x["recomputed_agrees"].values()):
                bad.append(f"{i}:{d}:flag_disagrees")
    res["Q1.3"] = (not bad, f"boots={len(ids)} results={sum(1 for i in ids if i in js)} problems={bad}")

    # Q1.4a / b / c
    a_bad, b_bad, c_bad = [], [], []
    a_fail = b_fail = c_fail = 0
    for i in ids:
        s = js[i]["seal"]
        rt = s["routes"]
        x6 = s["directions"].get("nr6", {})
        if x6.get("status") == "present":
            ex, cr = x6["lease_excess"], x6["consume_minus_rel_after_consume"]
            tb = rt.get("IPCCALL_DIRECT_TO_BUFFERED", 0)
            if x6["flags_printed"]["no_orphaned_lease"] == 0:
                a_fail += 1
                if not (ex > 0 and abs(ex - cr) <= 1 and ex <= tb):
                    a_bad.append(f"{i}:excess={ex},cr={cr},tb={tb}")
            elif ex != 0:
                a_bad.append(f"{i}:passing_with_excess={ex}")
        x7 = s["directions"].get("nr7", {})
        if x7.get("status") == "present":
            c = {k: int(v) for k, v in x7["counters"].items() if k != "dir"}
            over = c["preflight"] + c["pre_txn"] + c["completed"] + c["failed"] + c["fallback"] - c["attempts"]
            ans = rt.get("IPCREPLY_DIRECT_REFUSED_PRE_LOCK:answer", 0)
            b_fail += x7["flags_printed"]["terminals_balance"] == 0
            if over != ans:
                b_bad.append(f"{i}:over={over},answer_markers={ans}")
        for d in ("nr6", "nr7"):
            x = s["directions"].get(d, {})
            if x.get("status") == "present" and x["flags_printed"]["fuses_clear"] == 0:
                c_fail += 1
                named = {k: v for k, v in x["fuses"].items()
                         if k not in ("dir", "spent_probes") and v != "0"}
                if not named:
                    c_bad.append(f"{i}:{d}:no_named_fuse")
    res["Q1.4a"] = (not a_bad and a_fail > 0, f"failing_boots={a_fail} problems={a_bad}")
    res["Q1.4b"] = (not b_bad and b_fail > 0, f"failing_boots={b_fail} problems={b_bad}")
    res["Q1.4c"] = (not c_bad and c_fail > 0, f"fuse_failures={c_fail} problems={c_bad}")

    # Q1.5
    rows = [l.rstrip("\n").split("\t") for l in open(d2tsv)][1:]
    want = {"C1_commit_unsettled(settled=1->0)", "C2_settled_missing", "C3_settled_malformed(settled=x)",
            "C8_commit_unsettled_result_fail", "C9_unsettled_commit_plus_settled_commit"}
    plain = sorted({r[0] for r in rows if r[1].startswith("C1_")})
    problems = []
    for fx in sorted({r[0] for r in rows}):
        gaps = {r[1] for r in rows if r[0] == fx and r[5]}
        if fx in plain and gaps != want:
            problems.append(f"{fx}:{sorted(gaps)}")
        if fx not in plain and gaps:
            problems.append(f"{fx}:cap_gaps={sorted(gaps)}")
    res["Q1.5"] = (not problems and len(plain) == 3, f"plain_fixtures={plain} problems={problems}")

    allok = True
    for k, (ok, why) in res.items():
        allok &= ok
        print(f"{k} {'PASS' if ok else 'FAIL'} {why}")
    return 0 if allok else 1


if __name__ == "__main__":
    sys.exit(main())
