#!/usr/bin/env python3
"""IPC-ACCOUNT1 — recompute the seal's identities from the captured console fields.

usage: account_scan.py --self-test
       account_scan.py --kind lease|refusal|core --d2 <d2 checker verdict file> [--json out] <boot log[.gz]>

It trusts no printed verdict flag: every identity is recomputed from the counters and then compared
with the flag the kernel printed for it. Exactly one seal is expected; a required line that is
missing, repeated, unparsable or inconsistent is a failure, never a pass.

ACCOUNT rules (gating):
  PRESENT   each required line appears exactly once per direction, with every field
  TERMINALS attempts = preflight + pre_txn + completed + failed + fallback, and terminals=1
  LEASES    reserve + restores = consume + release + cancel + live, and no_orphan=1
  EDGES     terminal_edges = (reserve + restores == consume + release + cancel)
  RESERVE   reserve = commit + cancel, and reserve_resolves=1
  CENSUS    eligible = live_leases = live (sampled), every mismatch 0, bijection ok
  HANDOFF   every hand-off line parses; known rearm/reason; the hand-offs printed before the seal
            whose rearm=rearmed number exactly the sealed NR 6 `restores` (a shortfall is accepted,
            and reported, only when the D2 checker says this console lost records, and <= 3)
  FUSES     endpoint_live, capacity, stale_generation, foreign_waiter, duplicate_consume are 0;
            exclusive=1, watermark_ok=1
  BROAD     broad_entries = fallback = not_admitted = 0
  D2        the unchanged checker's verdict is ok
  COVERAGE  lease: NR 6 restores > 0 and > 0 rearmed hand-offs
            refusal: NR 7 preflight > 0 and >= 1 reason-carrying pre-lock refusal before the seal
Reported, not gating here: not_committed, duplicate_release, release-anomaly markers, nr6_ok, nr7_ok
and the full seal.
"""
import argparse, collections, gzip, json, re, sys

P = "IPC_DIRECT_PRODUCTION_"
REQ = {
    P + "QUIESCENT": "attempts completed failed preflight pre_txn fallback not_admitted transfer_cap arbitrated broad_entries",
    P + "QUIESCENT_FLAGS": "terminals eligibility completed_gt0 no_confinement no_late_fallback no_broad_entry result",
    P + "ACK_QUIESCENT": "reserve commit consume release rel_after_consume cancel live spent high_watermark capacity",
    P + "ACK_RESTORES": "restores",
    P + "ACK_FLAGS": "live_zero reserve_resolves no_orphan terminal_edges exclusive watermark_ok fuses_clear",
    P + "ACK_FUSES": "capacity endpoint_live stale_generation foreign_waiter not_committed duplicate_consume duplicate_release spent_probes",
    "IPC_DIRECT_WAITER_CENSUS": "waiters_current waiters_high_watermark ack_capacity eligible live_leases receive_mismatch",
    "IPC_DIRECT_WAITER_BIJECTION": "waiters_without_lease leases_without_waiter identity_mismatch generation_mismatch duplicate_incarnation result",
}
SEAL = P + "QUIESCENT_SEAL"
HAND = "IPCCALL_DIRECT_TO_BUFFERED"
REASONS = {"WouldBlock", "LeaseNotClaimed", "CallerGone", "SendEndpoint", "ReplyEndpoint", "EndpointGenerationChanged",
           "ReverseLinkUnavailable", "RecordFull", "ServerCnodeMissing", "MintFailed"}
HAND_RE = re.compile(HAND + r" tid=(\d+) endpoint=(\d+) endpoint_generation=(\d+) rearm=(rearmed|refused|none) reason=Some\((\w+)(\(.*\))?\) result=ok$")
GATING_FUSES = ("endpoint_live", "capacity", "stale_generation", "foreign_waiter", "duplicate_consume")


def lines_of(path):
    with (gzip.open if path.endswith(".gz") else open)(path, "rb") as fh:
        for raw in fh:
            for part in raw.rstrip(b"\n").split(b"\r"):
                yield part.decode("utf-8", "replace")


def scan(lines, kind, d2):
    got, fails, notes = collections.defaultdict(list), [], []
    hand, early, refusals, early_ref, anomalies, seals = collections.Counter(), collections.Counter(), collections.Counter(), 0, collections.Counter(), []
    sealed = False                       # the NR 6 lease line has been printed
    fail = lambda rule, msg: fails.append(f"{rule}: {msg}")
    for line in lines:
        if "IPC" not in line:
            continue
        w = line.split(" ", 1)[0]
        if w in REQ:
            kv = dict(x.split("=", 1) for x in line.split()[1:] if "=" in x)
            got[w, kv.get("dir")].append(kv)
            sealed |= w == P + "ACK_QUIESCENT" and kv.get("dir") == "nr6"
        elif w == SEAL:
            seals.append(dict(x.split("=", 1) for x in line.split()[1:] if "=" in x))
        elif HAND in line:
            m = HAND_RE.search(line)
            if not m or m[5] not in REASONS:
                fail("HANDOFF", f"unparsable: {line[:200]!r}")
                continue
            hand[m[5], m[4]] += 1
            if not sealed:
                early[m[4]] += 1
        elif "IPCREPLY_DIRECT_REFUSED_PRE_LOCK" in line:
            m = re.search(r" reason=(\w+) err=(\w+)", line)
            refusals[(m[1] + "/" + m[2]) if m else "terminal_or_dead_record"] += 1
            early_ref += bool(m) and not sealed
        elif "IPC_DIRECT_ACK_RELEASE_ANOMALY" in line:
            kv = dict(x.split("=", 1) for x in line.split() if "=" in x)
            anomalies[f"{kv.get('store')}:{kv.get('class')}"] += 1
    if len(seals) != 1:
        fail("PRESENT", f"{SEAL} appears {len(seals)} times")
    dirs = {}
    for d in ("nr6", "nr7"):
        v = {}
        for tag, names in REQ.items():
            rows = got[tag, d]
            if len(rows) != 1:
                fail("PRESENT", f"{tag} dir={d} appears {len(rows)} times")
                continue
            for n in names.split():
                x = rows[0].get(n)
                if x is None or (n != "result" and not x.isdigit()):
                    fail("PRESENT", f"{tag} dir={d} field {n}={x!r}")
                else:
                    v[tag, n] = x if n == "result" else int(x)
        if len(v) != sum(len(n.split()) for n in REQ.values()):
            continue
        q = lambda n: v[P + "QUIESCENT", n]
        a = lambda n: v[P + "ACK_QUIESCENT", n]
        f = lambda n: v[P + "ACK_FLAGS", n]
        c = lambda n: v["IPC_DIRECT_WAITER_CENSUS", n]
        b = lambda n: v["IPC_DIRECT_WAITER_BIJECTION", n]
        restores = v[P + "ACK_RESTORES", "restores"]
        over = q("preflight") + q("pre_txn") + q("completed") + q("failed") + q("fallback") - q("attempts")
        if over or v[P + "QUIESCENT_FLAGS", "terminals"] != 1:
            fail("TERMINALS", f"{d} over={over} terminals={v[P + 'QUIESCENT_FLAGS', 'terminals']}")
        spent = a("consume") + a("release") + a("cancel")
        excess = spent + a("live") - a("reserve") - restores
        if excess or f("no_orphan") != 1:
            fail("LEASES", f"{d} excess={excess} no_orphan={f('no_orphan')}")
        if f("terminal_edges") != int(a("reserve") + restores == spent):
            fail("EDGES", f"{d} terminal_edges={f('terminal_edges')} disagrees with the fields")
        if a("reserve") != a("commit") + a("cancel") or f("reserve_resolves") != 1:
            fail("RESERVE", f"{d} reserve={a('reserve')} commit={a('commit')} cancel={a('cancel')}")
        bad = [n for n in ("waiters_without_lease", "leases_without_waiter", "identity_mismatch", "generation_mismatch", "duplicate_incarnation") if b(n)]
        if bad or c("receive_mismatch") or b("result") != "ok" or not c("eligible") == c("live_leases") == a("live"):
            fail("CENSUS", f"{d} eligible={c('eligible')} live_leases={c('live_leases')} live={a('live')} receive_mismatch={c('receive_mismatch')} bad={bad}")
        fuses = {n: v[P + "ACK_FUSES", n] for n in REQ[P + "ACK_FUSES"].split() if n != "spent_probes" and v[P + "ACK_FUSES", n]}
        if any(n in fuses for n in GATING_FUSES) or f("exclusive") != 1 or f("watermark_ok") != 1:
            fail("FUSES", f"{d} {fuses} exclusive={f('exclusive')} watermark_ok={f('watermark_ok')}")
        if q("broad_entries") or q("fallback") or q("not_admitted"):
            fail("BROAD", f"{d} broad={q('broad_entries')} fallback={q('fallback')} not_admitted={q('not_admitted')}")
        dirs[d] = dict(attempts=q("attempts"), preflight=q("preflight"), pre_txn=q("pre_txn"), completed=q("completed"), failed=q("failed"),
                       fallback=q("fallback"), reserve=a("reserve"), restores=restores, commit=a("commit"), consume=a("consume"), release=a("release"),
                       rel_after_consume=a("rel_after_consume"), cancel=a("cancel"), live=a("live"), eligible=c("eligible"), fuses=fuses,
                       excess_without_restores=excess + restores, result=v[P + "QUIESCENT_FLAGS", "result"])
    lost = bool(re.search(r"lost_records=[1-9]", d2))
    if not re.search(r"D2_PUBLISH_RACE_CHECK verdict=ok\b", d2):
        fail("D2", f"verdict {d2.strip()[-200:]!r}")
    if "nr6" in dirs:
        short = dirs["nr6"]["restores"] - early["rearmed"]
        if short and not (lost and 0 < short <= 3):
            fail("HANDOFF", f"{early['rearmed']} rearmed lines before the seal, restores={dirs['nr6']['restores']}")
        elif short:
            notes.append(f"{short} hand-off line(s) missing from a console that lost records")
        if kind == "lease" and not (dirs["nr6"]["restores"] and early["rearmed"]):
            fail("COVERAGE", "no restore was exercised")
    if kind == "refusal" and not (early_ref and dirs.get("nr7", {}).get("preflight")):
        fail("COVERAGE", "no NR 7 preflight refusal before the seal")
    if anomalies or any(x["fuses"] for x in dirs.values()):
        notes.append("release anomalies / non-gating fuses present, see fields")
    s = seals[0] if seals else {}
    return dict(account="fail" if fails else "ok", fails=fails, notes=notes, directions=dirs,
                handoffs={f"{r}/{k}": n for (r, k), n in sorted(hand.items())}, handoffs_before_seal=dict(early),
                nr7_refusals=dict(refusals), nr7_reason_refusals_before_seal=early_ref, release_anomalies=dict(anomalies),
                nr6_ok=s.get("nr6_ok"), nr7_ok=s.get("nr7_ok"), census_ok=s.get("census_ok"), full_seal=s.get("result"))


def sample(rearmed=2, refused=1, restores=None, pre=1, live=3):
    out = [f"{HAND} tid=9 endpoint=10 endpoint_generation=1 rearm=rearmed reason=Some(ReverseLinkUnavailable) result=ok"] * rearmed
    out += [f"{HAND} tid=9 endpoint=10 endpoint_generation=1 rearm=refused reason=Some(WouldBlock) result=ok"] * refused
    out += ["IPCREPLY_DIRECT_REFUSED_PRE_LOCK record_index=1 record_generation=1 replier_tid=3 reason=reply_cap err=InvalidCapability reply_copies=0"] * pre
    for d in ("nr6", "nr7"):
        r = (rearmed if restores is None else restores) if d == "nr6" else 0
        k = rearmed if d == "nr6" else 0
        p = pre if d == "nr7" else 0
        out += [f"{P}QUIESCENT dir={d} attempts={10 + p} completed=9 failed=1 preflight={p} pre_txn=0 fallback=0 not_admitted=0 transfer_cap=0 arbitrated=0 broad_entries=0",
                f"{P}QUIESCENT_FLAGS dir={d} terminals=1 eligibility=1 completed_gt0=1 no_confinement=1 no_late_fallback=1 no_broad_entry=1 result=ok",
                f"{P}ACK_QUIESCENT dir={d} reserve=20 commit=19 consume={9 + k} release=7 rel_after_consume=9 cancel=1 live={live} spent=1 high_watermark=4 capacity=256",
                f"{P}ACK_RESTORES dir={d} restores={r}",
                f"{P}ACK_FLAGS dir={d} live_zero=0 reserve_resolves=1 no_orphan=1 terminal_edges=0 exclusive=1 watermark_ok=1 fuses_clear=1",
                f"{P}ACK_FUSES dir={d} capacity=0 endpoint_live=0 stale_generation=0 foreign_waiter=0 not_committed=0 duplicate_consume=0 duplicate_release=0 spent_probes=0"]
    for d in ("nr6", "nr7"):
        out += [f"IPC_DIRECT_WAITER_CENSUS dir={d} waiters_current=3 waiters_high_watermark=4 ack_capacity=256 eligible=3 live_leases=3 receive_mismatch=0",
                f"IPC_DIRECT_WAITER_BIJECTION dir={d} waiters_without_lease=0 leases_without_waiter=0 identity_mismatch=0 generation_mismatch=0 duplicate_incarnation=0 result=ok"]
    return out + [f"{SEAL} nr6_ok=1 nr7_ok=1 census_ok=1 result=ok"]


def self_test():
    ok = "D2_PUBLISH_RACE_CHECK verdict=ok lost_records=0"
    edit = lambda old, new, n=1: [x.replace(old, new, 1) if (old in x and (n := n - 1) >= 0) else x for x in sample()]

    def swap(tag, d, old, new):
        out, hits = [], 0
        for x in sample():
            if x.startswith(f"{tag} dir={d} "):
                assert old in x, (tag, old)
                x, hits = x.replace(old, new), hits + 1
            out.append(x)
        assert hits == 1
        return out
    Q, A, F, U = P + "QUIESCENT", P + "ACK_QUIESCENT", P + "ACK_FLAGS", P + "ACK_FUSES"
    cases = [("clean lease", sample(), "lease", ok, None), ("clean refusal", sample(), "refusal", ok, None),
             ("no restore, core", sample(0, 0), "core", ok, None),
             ("no restore exercised", sample(0, 0), "lease", ok, "COVERAGE"), ("no refusal", sample(pre=0), "refusal", ok, "COVERAGE"),
             ("omitted credit", sample(restores=1), "lease", ok, "HANDOFF LEASES"), ("extra credit", sample(restores=3), "lease", ok, "HANDOFF LEASES"),
             ("refused line called rearmed", edit("rearm=refused", "rearm=rearmed"), "lease", ok, "HANDOFF"),
             ("old line format", edit(" rearm=rearmed", ""), "lease", ok, "HANDOFF"),
             ("truncated line", edit(" result=ok", " resu"), "lease", ok, "HANDOFF"),
             ("lost line, console intact", sample()[1:], "lease", ok, "HANDOFF"),
             ("lost line, console lossy", sample()[1:], "lease", "D2_PUBLISH_RACE_CHECK verdict=ok lost_records=1", None),
             ("double charge", swap(Q, "nr7", "failed=1", "failed=2"), "refusal", ok, "TERMINALS"),
             ("printed flag disagrees", swap(F, "nr6", "no_orphan=1", "no_orphan=0"), "lease", ok, "LEASES"),
             ("edges flag disagrees", swap(F, "nr6", "terminal_edges=0", "terminal_edges=1"), "lease", ok, "EDGES"),
             ("reservation unresolved", swap(A, "nr6", "commit=19", "commit=18"), "lease", ok, "RESERVE"),
             ("aggregate-balanced census", swap("IPC_DIRECT_WAITER_BIJECTION", "nr6", "leases_without_waiter=0", "leases_without_waiter=1"), "lease", ok, "CENSUS"),
             ("overwrite fuse", swap(U, "nr6", "endpoint_live=0", "endpoint_live=1"), "lease", ok, "FUSES"),
             ("not_committed is reported only", swap(U, "nr6", "not_committed=0", "not_committed=1"), "lease", ok, None),
             ("duplicate_release is reported only", swap(U, "nr7", "duplicate_release=0", "duplicate_release=1"), "lease", ok, None),
             ("broad entry", swap(Q, "nr6", "broad_entries=0", "broad_entries=1"), "lease", ok, "BROAD"),
             ("D2 fail", sample(), "lease", "D2_PUBLISH_RACE_CHECK verdict=fail lost_records=0", "D2"), ("D2 absent", sample(), "lease", "", "D2"),
             ("no restores line", [x for x in sample() if "RESTORES dir=nr6" not in x], "lease", ok, "PRESENT"),
             ("two seals", sample() + sample()[-1:], "lease", ok, "PRESENT")]
    bad = 0
    for name, lines, kind, d2, want in cases:
        r = scan(lines, kind, d2)
        rules = {x.split(":")[0] for x in r["fails"]}
        good = (not rules) if want is None else rules == set(want.split())
        bad += not good
        print(("ok   " if good else "WRONG"), name, sorted(rules) or "-")
    print(f"ACCOUNT_SCAN_SELF_TEST cases={len(cases)} wrong={bad} result={'fail' if bad else 'ok'}")
    return bool(bad)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("--kind", choices=("lease", "refusal", "core"))
    ap.add_argument("--d2"), ap.add_argument("--json"), ap.add_argument("log", nargs="?")
    o = ap.parse_args()
    if o.self_test:
        return self_test()
    if not (o.kind and o.d2 and o.log):
        ap.error("--kind, --d2 and a log are required")
    r = scan(lines_of(o.log), o.kind, open(o.d2, errors="replace").read())
    text = json.dumps(r, indent=1)
    if o.json:
        open(o.json, "w").write(text + "\n")
    print(text)
    print(f"ACCOUNT_SCAN kind={o.kind} account={r['account']} nr6_ok={r['nr6_ok']} nr7_ok={r['nr7_ok']} full_seal={r['full_seal']}")
    return r["account"] != "ok"


if __name__ == "__main__":
    sys.exit(main())
