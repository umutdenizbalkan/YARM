#!/usr/bin/env python3
"""IPC-SEAL1 — one row per (boot, direction) from sample/*.json."""
import glob, json, os, sys
d = sys.argv[1] if len(sys.argv) > 1 else "sample"
print("\t".join("boot dir seal first_fail term elig fb broad excess cons-rac to_buf claim_lost live hwm spent rr cens_live cens_wait park_line lines trunc".split()))
for f in sorted(glob.glob(os.path.join(d, "*.json"))):
    r = json.load(open(f)); s = r.get("seal", {})
    seal = s.get("seal")
    sealtxt = seal.get("result") if isinstance(seal, dict) else str(seal)[:8]
    for dr in ("nr6", "nr7"):
        x = s.get("directions", {}).get(dr, {})
        if x.get("status") != "present":
            print("\t".join(map(str, [r["id"], dr, sealtxt, "MISSING"] + [""]*14 + [s.get("init_idle_park_line"), s.get("lines"), len(s.get("truncated_records", []))]))); continue
        c, a, fp = x["counters"], x["ack"], x["flags_printed"]
        cen = s.get("census", {}).get(dr, {})
        rt = s.get("routes", {})
        tb = rt.get("IPCCALL_DIRECT_TO_BUFFERED", 0) if dr == "nr6" else ""
        cl = rt.get("IPCCALL_DIRECT_RECEIVE_CLAIM_LOST", 0) if dr == "nr6" else ""
        print("\t".join(map(str, [r["id"], dr, sealtxt, x["first_failing_condition"], fp["terminals_balance"], fp["eligibility_balances"],
              c.get("fallback"), c.get("broad_entries"), x["lease_excess"], x["consume_minus_rel_after_consume"], tb, cl,
              a.get("live"), a.get("high_watermark"), a.get("spent"), fp["reserve_resolves"], cen.get("live_leases"), cen.get("waiters_current"),
              s.get("init_idle_park_line"), s.get("lines"), len(s.get("truncated_records", []))])))
