#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""IPC-SEAL1 — the quiescent-attestation family of ONE boot log (stdin), recomputed.

Reads, in one streaming pass:
* every `IPC_DIRECT_PRODUCTION_*` line (QUIESCENT, _FLAGS, ACK_QUIESCENT, ACK_FLAGS, ACK_FUSES),
  `IPC_DIRECT_WAITER_CENSUS`, `IPC_DIRECT_WAITER_BIJECTION`, `IPC_DIRECT_PRODUCTION_DISABLED_SEAL*`
  and `IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL*` (the LAST occurrence of each kind per direction);
* route markers that explain lease re-arming: `IPCCALL_DIRECT_TO_BUFFERED` (with its `reason=`),
  `IPCCALL_DIRECT_SPLIT_OK`, `IPCCALL_DIRECT_RECEIVE_CLAIM_LOST`, `IPCREPLY_DIRECT_TO_*`;
* `INIT_IDLE_PARK_BEGIN` (the attestation trigger) and the final line (truncation check).

Then, per direction, every `QuiescentVerdict::ok()` condition is RECOMPUTED from the printed
numbers (src/kernel/direct_ipc_counters.rs:400-434) and compared with the printed flag, and the
lease identity `reserve == consume + release + cancel + live` is decomposed:
  excess = consume + release + cancel + live - reserve
  consume_without_release_after = consume - rel_after_consume
A record that is missing or lacks a field is reported as MISSING/TRUNCATED — never as clean.
"""
import collections
import json
import re
import sys

KV = re.compile(r"(\w+)=(\S+)")
FAMILY = ("IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL_SKIPPED", "IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL",
          "IPC_DIRECT_PRODUCTION_QUIESCENT_FLAGS", "IPC_DIRECT_PRODUCTION_QUIESCENT",
          "IPC_DIRECT_PRODUCTION_ACK_QUIESCENT", "IPC_DIRECT_PRODUCTION_ACK_FLAGS",
          "IPC_DIRECT_PRODUCTION_ACK_FUSES", "IPC_DIRECT_PRODUCTION_DISABLED_SEAL_SKIPPED",
          "IPC_DIRECT_PRODUCTION_DISABLED_SEAL", "IPC_DIRECT_WAITER_CENSUS",
          "IPC_DIRECT_WAITER_BIJECTION")
# Fields each record must carry in full (the emitters at direct_ipc_counters.rs:553-665).
REQUIRED = {
    "IPC_DIRECT_PRODUCTION_QUIESCENT": ["dir", "attempts", "completed", "failed", "preflight", "pre_txn",
                                        "fallback", "not_admitted", "transfer_cap", "arbitrated",
                                        "broad_entries"],
    "IPC_DIRECT_PRODUCTION_QUIESCENT_FLAGS": ["dir", "terminals", "eligibility", "completed_gt0",
                                              "no_confinement", "no_late_fallback", "no_broad_entry",
                                              "result"],
    "IPC_DIRECT_PRODUCTION_ACK_QUIESCENT": ["dir", "reserve", "commit", "consume", "release",
                                            "rel_after_consume", "cancel", "live", "spent",
                                            "high_watermark", "capacity"],
    "IPC_DIRECT_PRODUCTION_ACK_FLAGS": ["dir", "live_zero", "reserve_resolves", "no_orphan",
                                        "terminal_edges", "exclusive", "watermark_ok", "fuses_clear"],
    "IPC_DIRECT_PRODUCTION_ACK_FUSES": ["dir", "capacity", "endpoint_live", "stale_generation",
                                        "foreign_waiter", "not_committed", "duplicate_consume",
                                        "duplicate_release", "spent_probes"],
    "IPC_DIRECT_WAITER_CENSUS": ["dir", "waiters_current", "waiters_high_watermark", "ack_capacity",
                                 "eligible", "live_leases"],
    "IPC_DIRECT_WAITER_BIJECTION": ["dir", "waiters_without_lease", "leases_without_waiter",
                                    "identity_mismatch", "generation_mismatch",
                                    "duplicate_incarnation", "result"],
    "IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL": ["nr6_ok", "nr7_ok", "census_ok", "result"],
}
ROUTE = re.compile(r"(IPCCALL_DIRECT_TO_BUFFERED|IPCCALL_DIRECT_SPLIT_OK|IPCCALL_DIRECT_RECEIVE_CLAIM_LOST|"
                   r"IPCREPLY_DIRECT_TO_[A-Z_]+|IPCREPLY_DIRECT_SPLIT_OK|IPCCALL_QUEUED_[A-Z_]+|"
                   r"IPCCALL_DELIVER_SPLIT_[A-Z_]+|IPCCALL_PARK_SPLIT_[A-Z_]+|IPCREPLY_SPLIT_REFUSED|"
                   r"IPCREPLY_DIRECT_REFUSED_PRE_LOCK|IPCREPLY_DIRECT_TERMINAL_UNAVAILABLE|"
                   r"U6_BLOCKING_SEND_[A-Z_]+|IPC[A-Z]+_DIRECT_ACK_OVERWRITE_FUSE|IPC[A-Z]+_DIRECT_ACK_CAPACITY_REFUSED|KCONSOLE_MODE mode=[a-z]+)")


def main():
    recs = {}           # (name, dir) -> fields  (last occurrence wins)
    occurrences = collections.Counter()
    truncated = []
    routes = collections.Counter()
    to_buffered_reasons = collections.Counter()
    park_line = None
    lines = 0
    last = ""
    for raw in sys.stdin.buffer:
        lines += 1
        x = raw.decode("utf-8", "replace").rstrip("\r\n").replace("\r", "")
        last = x
        if "INIT_IDLE_PARK_BEGIN" in x and park_line is None:
            park_line = lines
        if x.startswith("IPCREPLY_DIRECT_TERMINAL_CLAIM"):
            t = dict(KV.findall(x))
            routes["TERMINAL_CLAIM resolution=%s settled=%s result=%s" % (t.get("resolution"), t.get("settled"), t.get("result"))] += 1
        elif x.startswith("IPC_REPLY_DIRECT_CAP_SETTLED"):
            t = dict(KV.findall(x))
            routes["CAP_SETTLED terminal_committed=%s" % t.get("terminal_committed")] += 1
        for m in ROUTE.finditer(x):
            routes[m.group(1)] += 1
            if m.group(1) == "IPCREPLY_DIRECT_REFUSED_PRE_LOCK":
                # syscall_split.rs:9712 (nr7_refuse_preflight's `answer`, which ALSO note_failed)
                # carries `reason=`; the deterministic edge at :8994 does not.
                routes["IPCREPLY_DIRECT_REFUSED_PRE_LOCK:" + ("answer" if " reason=" in x else "edge")] += 1
            if m.group(1) == "IPCCALL_DIRECT_TO_BUFFERED":
                r = re.search(r"reason=(Some\([A-Za-z]+\)|None|\S+)", x)
                to_buffered_reasons[r.group(1) if r else "?"] += 1
        if not x.startswith("IPC_DIRECT_"):
            continue
        name = next((n for n in FAMILY if x.startswith(n + " ") or x == n), None)
        if name is None:
            continue
        f = dict(KV.findall(x))
        f["_line"] = lines
        d = f.get("dir", "-")
        occurrences[(name, d)] += 1
        need = REQUIRED.get(name, [])
        missing = [k for k in need if k not in f]
        if missing:
            truncated.append({"record": name, "dir": d, "line": lines, "missing": missing})
        recs[(name, d)] = f

    def n(name, d, k):
        v = recs.get((name, d), {}).get(k)
        try:
            return int(v)
        except (TypeError, ValueError):
            return None

    directions = {}
    for d in ("nr6", "nr7"):
        q, fl = "IPC_DIRECT_PRODUCTION_QUIESCENT", "IPC_DIRECT_PRODUCTION_QUIESCENT_FLAGS"
        a, af, fu = ("IPC_DIRECT_PRODUCTION_ACK_QUIESCENT", "IPC_DIRECT_PRODUCTION_ACK_FLAGS",
                     "IPC_DIRECT_PRODUCTION_ACK_FUSES")
        if (q, d) not in recs or (a, d) not in recs:
            directions[d] = {"status": "MISSING"}
            continue
        g = lambda k: n(q, d, k)
        s = lambda k: n(a, d, k)
        fz = lambda k: n(fu, d, k)
        cond = {}
        terms = [g("preflight"), g("pre_txn"), g("completed"), g("failed"), g("fallback")]
        cond["terminals_balance"] = None if None in terms or g("attempts") is None else g("attempts") == sum(terms)
        # eligibility is not printed as raw `eligible` in the quiescent line; take the flag.
        cond["eligibility_balances"] = None
        cond["completed_positive"] = None if g("completed") is None else g("completed") > 0
        cond["no_confinement_decline"] = None if g("not_admitted") is None else g("not_admitted") == 0
        cond["no_fallback_after_terminal"] = None if g("fallback") is None else g("fallback") == 0
        cond["reserve_resolves"] = s("reserve") == s("commit") + s("cancel")
        cond["no_orphaned_lease"] = s("reserve") == s("consume") + s("release") + s("cancel") + s("live")
        cond["terminals_mutually_exclusive"] = None  # crossed count is not in the quiescent family
        cond["watermark_bounded"] = s("high_watermark") <= s("capacity")
        fuse_keys = ["capacity", "endpoint_live", "stale_generation", "foreign_waiter", "not_committed",
                     "duplicate_consume", "duplicate_release"]
        fv = [fz(k) for k in fuse_keys]
        cond["fuses_clear"] = None if None in fv else all(v == 0 for v in fv)
        cond["no_broad_entry"] = None if g("broad_entries") is None else g("broad_entries") == 0
        printed = {
            "terminals_balance": n(fl, d, "terminals"), "eligibility_balances": n(fl, d, "eligibility"),
            "completed_positive": n(fl, d, "completed_gt0"), "no_confinement_decline": n(fl, d, "no_confinement"),
            "no_fallback_after_terminal": n(fl, d, "no_late_fallback"), "reserve_resolves": n(af, d, "reserve_resolves"),
            "no_orphaned_lease": n(af, d, "no_orphan"), "terminals_mutually_exclusive": n(af, d, "exclusive"),
            "watermark_bounded": n(af, d, "watermark_ok"), "fuses_clear": n(af, d, "fuses_clear"),
            "no_broad_entry": n(fl, d, "no_broad_entry"),
        }
        agree = {k: (None if cond[k] is None or printed[k] is None else int(cond[k]) == printed[k]) for k in cond}
        first_fail = next((k for k in printed if printed[k] == 0), None)
        excess = s("consume") + s("release") + s("cancel") + s("live") - s("reserve")
        directions[d] = {
            "status": "present",
            "counters": {k: v for k, v in recs[(q, d)].items() if not k.startswith("_")},
            "ack": {k: v for k, v in recs[(a, d)].items() if not k.startswith("_")},
            "fuses": {k: v for k, v in recs.get((fu, d), {}).items() if not k.startswith("_")},
            "flags_printed": printed, "flags_recomputed": cond, "recomputed_agrees": agree,
            "flags_result": recs.get((fl, d), {}).get("result"),
            "first_failing_condition": first_fail,
            "lease_excess": excess,
            "consume_minus_rel_after_consume": s("consume") - s("rel_after_consume"),
        }
    seal = recs.get(("IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL", "-"))
    seal_skipped = recs.get(("IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL_SKIPPED", "-"))
    census = {d: {k: v for k, v in recs.get(("IPC_DIRECT_WAITER_BIJECTION", d), {}).items() if not k.startswith("_")}
              for d in ("nr6", "nr7")}
    census_n = {d: {k: v for k, v in recs.get(("IPC_DIRECT_WAITER_CENSUS", d), {}).items() if not k.startswith("_")}
                for d in ("nr6", "nr7")}
    dup = {f"{k[0]}:{k[1]}": c for k, c in occurrences.items() if c > 1}
    out = {
        "lines": lines,
        "final_line_prefix": last[:60],
        "init_idle_park_line": park_line,
        "seal": ({k: v for k, v in seal.items() if not k.startswith("_")} if seal else
                 ("SKIPPED " + json.dumps({k: v for k, v in seal_skipped.items() if not k.startswith("_")})
                  if seal_skipped else "MISSING")),
        "directions": directions,
        "census": census_n, "bijection": census,
        "routes": dict(routes), "to_buffered_reasons": dict(to_buffered_reasons),
        "truncated_records": truncated,
        "records_seen_more_than_once": dup,
    }
    json.dump(out, sys.stdout, indent=1)
    print()


if __name__ == "__main__":
    main()
