#!/usr/bin/env python3
"""IPC-SEAL2 — recompute the whole direct-IPC seal from the captured console fields.

usage: seal2_scan.py --self-test
       seal2_scan.py --kind lease|refusal|core --d2 <verdict file> [--json out] <boot log[.gz]>
       seal2_scan.py --quiet <boot log[.gz]>

Independent of the kernel: no printed flag, class judgement or verdict is trusted. The unchanged
IPC-ACCOUNT1 checker (account_scan.py, beside this file) first recomputes its own rules, prefixed
`A.`; the rules below add what it only reported.

  PRESENT   each IPC-SEAL2 line appears once per direction with every field; one summary
  CLASSES   not_committed and duplicate_release equal the sums of their classes, exactly
  FATAL     every violation class is 0 (the list is this file's, not the kernel's)
  PENDING   interruptions = cancelled-after-removal + committed-after-removal, the latter 0, and
            cancelled <= cancel: every removal that met a reservation ended in its cancellation
  MARKERS   the markers printed before the seal, per direction and class, never exceed the class's
            count; printed + unprinted = the counted removals; at most 8 benign printed
  TRAFFIC   completed > 0 in both directions
  FLAGS     every printed flag equals the one recomputed here, both `result=`s and the seal line too
  SUMMARY   each field of IPC_DIRECT_SEAL_SUMMARY equals the one recomputed from the verbose lines
  VERDICT   the recomputed seal is ok

`--quiet`: a quiet boot carries only the summary, so only its internal consistency and its explicit
clean verdict are checked; there is nothing independent to recompute.
"""
import argparse, collections, importlib.util, json, os, re, sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
_s = importlib.util.spec_from_file_location("account_scan", os.path.join(HERE, "account_scan.py"))
base = importlib.util.module_from_spec(_s)
_s.loader.exec_module(base)
P = base.P
NEW = {
    P + "ACK_BENIGN": "probe_reserved rsv_same rsv_other rsv_unstamped dup_other dup_other_waiter spent_other unprinted",
    P + "ACK_FATAL": "entitled_reserved dup_same committed_other later unbound_reserved unbound_released",
    P + "ACK_INTERRUPTED": "interruptions cancelled committed",
}
CLASS = {"reserved_same_receive": "rsv_same", "reserved_other_receive": "rsv_other", "reserved_unestablished": "rsv_unstamped",
         "duplicate_other_receive": "dup_other", "duplicate_other_waiter": "dup_other_waiter", "spent_other_receive": "spent_other",
         "duplicate_same_receive": "dup_same", "committed_other_receive": "committed_other", "later_receive": "later",
         "unbound_reserved": "unbound_reserved", "unbound_released": "unbound_released"}
BENIGN_REMOVALS = ("rsv_same", "rsv_other", "rsv_unstamped", "dup_other", "dup_other_waiter", "spent_other")
SUM = "IPC_DIRECT_SEAL_SUMMARY"
SUM_RE = re.compile(SUM + r" v=1 result=(\w+) why=([0-9a-f]{3}) prod=([01]) cpus=(\d+) samples=(\d+) nr6=([0-9a-f]{3}) nr7=([0-9a-f]{3}) "
                    r"census=(..) fatal=(\d+)/(\d+) benign=(\d+)/(\d+) live=(\d+)/(\d+) end=1$")


def rows(lines):
    got, marks, seals, sums, sealed = collections.defaultdict(list), collections.Counter(), [], [], False
    for l in lines:
        if "IPC_DIRECT_" not in l:
            continue
        w = l.split(" ", 1)[0]
        kv = dict(x.split("=", 1) for x in l.split()[1:] if "=" in x)
        if w == base.SEAL:
            seals.append(kv)
        elif SUM in l:
            sums.append(l[l.index(SUM):].rstrip())
        elif w == "IPC_DIRECT_ACK_RELEASE_ANOMALY":
            if not sealed:
                marks[kv.get("store"), CLASS.get(kv.get("class"), "?")] += 1
        elif w in NEW or w in base.REQ:
            sealed |= w == P + "QUIESCENT"
            got[w, kv.get("dir")].append(kv)
    return got, marks, seals, sums


def scan(lines, kind, d2):
    lines = list(lines)
    old = base.scan(lines, kind, d2)
    fails = ["A." + x for x in old["fails"]]
    fail = lambda rule, msg: fails.append(f"{rule}: {msg}")
    got, marks, seals, sums = rows(lines)
    if len(sums) != 1:
        fail("PRESENT", f"{SUM} appears {len(sums)} times")
    if len(seals) != 1:
        fail("PRESENT", f"{base.SEAL} appears {len(seals)} times")
    out, mask, benign, fatal, census, live = {}, {}, {}, {}, {}, {}
    for d in ("nr6", "nr7"):
        v, whole = {}, True
        for tag, names in {**base.REQ, **NEW}.items():
            r = got[tag, d]
            if len(r) != 1:
                fail("PRESENT", f"{tag} dir={d} appears {len(r)} times")
                whole = False
                continue
            for n in names.split():
                x = r[0].get(n)
                if x is None or (n != "result" and not x.isdigit()):
                    fail("PRESENT", f"{tag} dir={d} field {n}={x!r}")
                    whole = False
                else:
                    v[tag, n] = x if n == "result" else int(x)
        if not whole:
            continue
        q, a, fu, fl, qf, be, fa, it = (lambda n, t=t: v[P + t, n] for t in (
            "QUIESCENT", "ACK_QUIESCENT", "ACK_FUSES", "ACK_FLAGS", "QUIESCENT_FLAGS", "ACK_BENIGN", "ACK_FATAL", "ACK_INTERRUPTED"))
        cs, bj = (lambda n: v["IPC_DIRECT_WAITER_CENSUS", n]), (lambda n: v["IPC_DIRECT_WAITER_BIJECTION", n])
        restores = v[P + "ACK_RESTORES", "restores"]
        nc = be("probe_reserved") + be("rsv_same") + be("rsv_other") + be("rsv_unstamped") + fa("entitled_reserved") + fa("unbound_reserved")
        dr = be("dup_other") + be("dup_other_waiter") + fa("dup_same") + fa("unbound_released")
        if (nc, dr) != (fu("not_committed"), fu("duplicate_release")):
            fail("CLASSES", f"{d} classes sum to {nc}/{dr}, totals {fu('not_committed')}/{fu('duplicate_release')}")
        bad = {n: fa(n) for n in NEW[P + "ACK_FATAL"].split() if fa(n)}
        if bad:
            fail("FATAL", f"{d} {bad}")
        if it("interruptions") != it("cancelled") + it("committed") or it("committed") or it("cancelled") > a("cancel"):
            fail("PENDING", f"{d} interruptions={it('interruptions')} cancelled={it('cancelled')} committed={it('committed')} cancel={a('cancel')}")
        printed = {c: n for (s, c), n in marks.items() if s == {"nr6": "request", "nr7": "reply"}[d]}
        over = {c: n for c, n in printed.items() if n > (be(c) if c in BENIGN_REMOVALS else fa(c) if c != "?" else 0)}
        removals = sum(be(c) for c in BENIGN_REMOVALS) + sum(fa(c) for c in fa_removals())
        shown = sum(printed.values())
        if over or shown + be("unprinted") != removals or sum(printed.get(c, 0) for c in BENIGN_REMOVALS) > 8:
            fail("MARKERS", f"{d} printed={printed} unprinted={be('unprinted')} removals={removals}")
        if not q("completed"):
            fail("TRAFFIC", f"{d} completed=0")
        spent = a("consume") + a("release") + a("cancel")
        flags = dict(
            terminals=q("attempts") == q("preflight") + q("pre_txn") + q("completed") + q("failed") + q("fallback"),
            completed_gt0=q("completed") > 0, no_confinement=q("not_admitted") == 0, no_late_fallback=q("fallback") == 0,
            reserve_resolves=a("reserve") == a("commit") + a("cancel"),
            no_orphan=a("reserve") + restores == spent + a("live"),
            watermark_ok=a("high_watermark") <= a("capacity"),
            fuses_clear=not (fu("capacity") or fu("endpoint_live") or fu("stale_generation") or fu("foreign_waiter")
                             or fu("duplicate_consume") or bad or it("committed")),
            no_broad_entry=q("broad_entries") == 0)
        # Two inputs are printed as flags only (eligible attempts, crossed terminals).
        flags["eligibility"], flags["exclusive"] = qf("eligibility") == 1, fl("exclusive") == 1
        for n, want in flags.items():
            tag = "QUIESCENT_FLAGS" if n in NEWQ else "ACK_FLAGS"
            if v[P + tag, n] != int(want):
                fail("FLAGS", f"{d} {n}={v[P + tag, n]}, recomputed {int(want)}")
        order = ("terminals eligibility completed_gt0 no_confinement no_late_fallback reserve_resolves no_orphan "
                 "exclusive watermark_ok fuses_clear no_broad_entry").split()
        mask[d] = sum(1 << i for i, n in enumerate(order) if flags[n])
        if (qf("result") == "ok") != (mask[d] == 0x7FF):
            fail("FLAGS", f"{d} result={qf('result')}, recomputed mask {mask[d]:03x}")
        census[d] = not any(bj(n) for n in ("waiters_without_lease", "leases_without_waiter", "identity_mismatch", "generation_mismatch",
                                            "duplicate_incarnation")) and not cs("receive_mismatch")
        census[d] = census[d] and cs("eligible") == cs("live_leases") == a("live")
        benign[d], fatal[d], live[d] = sum(be(c) for c in BENIGN_REMOVALS) + be("probe_reserved"), sum(bad.values()) + it("committed"), a("live")
        out[d] = dict(old["directions"].get(d, {}), not_committed=fu("not_committed"), duplicate_release=fu("duplicate_release"),
                      benign={n: be(n) for n in NEW[P + "ACK_BENIGN"].split() if be(n)}, fatal=bad, interruptions=it("interruptions"),
                      cancelled_after_removal=it("cancelled"), markers=printed, mask=f"{mask[d]:03x}")
    clean = len(out) == 2 and all(m == 0x7FF for m in mask.values()) and all(census.values())
    if len(out) == 2:
        s = seals[0] if seals else {}
        want = dict(nr6_ok=str(int(mask["nr6"] == 0x7FF)), nr7_ok=str(int(mask["nr7"] == 0x7FF)), census_ok=str(int(all(census.values()))),
                    result="ok" if clean else "fail")
        if s != want:
            fail("FLAGS", f"the seal says {s}, recomputed {want}")
        m = SUM_RE.match(sums[0]) if len(sums) == 1 else None
        if len(sums) == 1 and not m:
            fail("SUMMARY", f"unparsable {sums[0]!r}")
        elif m:
            cap = lambda n: str(min(n, 999999999))
            exp = ("ok" if clean else "fail", f"{mask['nr6']:03x}", f"{mask['nr7']:03x}", "".join(str(int(census[d])) for d in ("nr6", "nr7")),
                   *(cap(x[d]) for x in (fatal, benign, live) for d in ("nr6", "nr7")))
            said = (m[1], m[6], m[7], m[8], *m.groups()[8:])
            if said != exp or m[3] != "1" or (clean and m[2] != "000"):
                fail("SUMMARY", f"says {sums[0]!r}, recomputed {exp}")
    if not clean:
        fail("VERDICT", "the recomputed seal is not clean")
    return dict(independent="fail" if fails else "ok", fails=fails, notes=old["notes"], directions=out, summary=sums[0] if len(sums) == 1 else None,
                handoffs=old["handoffs"], nr7_refusals=old["nr7_refusals"], full_seal=(seals[0].get("result") if seals else None))


NEWQ = "terminals eligibility completed_gt0 no_confinement no_late_fallback no_broad_entry".split()


def fa_removals():
    return "dup_same committed_other later unbound_reserved unbound_released".split()


def quiet(lines):
    lines = list(lines)
    fails, sums = [], [l[l.index(SUM):].rstrip() for l in lines if SUM in l]
    if sum("KCONSOLE_MODE mode=quiet" in l for l in lines) != 1:
        fails.append("QUIET: the boot does not prove a quiet console")
    if any(l.startswith(P) or "IPC_DIRECT_WAITER_" in l for l in lines):
        fails.append("QUIET: verbose seal lines are present")
    m = SUM_RE.match(sums[0]) if len(sums) == 1 else None
    if not m:
        fails.append(f"PRESENT: {len(sums)} summaries, parsed={bool(m)}")
    elif (m[1], m[2], m[3], m[6], m[7], m[8], m[9], m[10]) != ("ok", "000", "1", "7ff", "7ff", "11", "0", "0"):
        fails.append(f"VERDICT: {sums[0]}")
    return dict(independent="fail" if fails else "ok", fails=fails, summary=sums[0] if len(sums) == 1 else None, full_seal=m[1] if m else None)


def sample():
    out = [x.replace("not_committed=0", "not_committed=3").replace("duplicate_release=0", "duplicate_release=2") for x in base.sample()]
    i = next(i for i, x in enumerate(out) if x.startswith(P + "QUIESCENT "))
    pre = []
    for st in ("request", "reply"):
        pre += [f"IPC_DIRECT_ACK_RELEASE_ANOMALY store={st} class={c} ep=1 egen=1 seq=0 slot_tid=1 slot_rgen=1 tid=1 rgen=2"
                for c in ["reserved_same_receive"] + ["duplicate_other_receive"] * 2 + ["spent_other_receive"] * 5]
    post = []
    for d in ("nr6", "nr7"):
        post += [f"{P}ACK_BENIGN dir={d} probe_reserved=2 rsv_same=1 rsv_other=0 rsv_unstamped=0 dup_other=2 dup_other_waiter=0 spent_other=9 unprinted=4",
                 f"{P}ACK_FATAL dir={d} entitled_reserved=0 dup_same=0 committed_other=0 later=0 unbound_reserved=0 unbound_released=0",
                 f"{P}ACK_INTERRUPTED dir={d} interruptions=1 cancelled=1 committed=0"]
    return out[:i] + pre + out[i:-1] + post + out[-1:] + [
        f"{SUM} v=1 result=ok why=000 prod=1 cpus=2 samples=1 nr6=7ff nr7=7ff census=11 fatal=0/0 benign=14/14 live=3/3 end=1"]


def self_test():
    ok = "D2_PUBLISH_RACE_CHECK verdict=ok lost_records=0"

    def swap(tag, d, old, new, src=None):
        out, hits = [], 0
        for x in src or sample():
            if x.startswith(tag) and (d is None or f"dir={d} " in x):
                assert old in x, (tag, old, x)
                x, hits = x.replace(old, new, 1), hits + 1
            out.append(x)
        assert hits == 1, (tag, hits)
        return out
    U, F, T, I = P + "ACK_FUSES", P + "ACK_FLAGS", P + "ACK_FATAL", P + "ACK_INTERRUPTED"
    B, C = P + "ACK_BENIGN", "IPC_DIRECT_WAITER_"
    drop = lambda t: [x for x in sample() if not x.startswith(t)]
    # (name, log, rules that must be among the failures; None = clean)
    cases = [("clean, with benign races", sample(), None),
             ("a true duplicate the kernel sealed over", swap(U, "nr7", "duplicate_release=2", "duplicate_release=3", swap(T, "nr7", "dup_same=0", "dup_same=1")), "FATAL FLAGS SUMMARY VERDICT"),
             ("a committed-other the kernel sealed over", swap(T, "nr6", "committed_other=0", "committed_other=1"), "FATAL FLAGS VERDICT"),
             ("committed after removal", swap(I, "nr6", "cancelled=1 committed=0", "cancelled=0 committed=1"), "PENDING FLAGS VERDICT"),
             ("an interruption never resolved", swap(I, "nr7", "interruptions=1", "interruptions=2"), "PENDING"),
             ("an event of no class", swap(U, "nr6", "not_committed=3", "not_committed=4"), "CLASSES"),
             ("a subtracted event", swap(U, "nr6", "duplicate_release=2", "duplicate_release=1"), "CLASSES"),
             ("suppressed detail hidden", swap(B, "nr6", "unprinted=4", "unprinted=0"), "MARKERS"),
             ("a marker of an uncounted class", [x.replace("class=reserved_same_receive", "class=later_receive") for x in sample()], "MARKERS"),
             ("endpoint_live fuse", swap(U, "nr6", "endpoint_live=0", "endpoint_live=1"), "A.FUSES FLAGS VERDICT"),
             ("flag flipped", swap(F, "nr6", "fuses_clear=1", "fuses_clear=0"), "FLAGS"),
             ("seal line flipped", swap(base.SEAL, None, "result=ok", "result=fail"), "FLAGS"),
             ("lost + extra lease, totals equal", swap(C + "BIJECTION", "nr6", "waiters_without_lease=0 leases_without_waiter=0", "waiters_without_lease=1 leases_without_waiter=1"), "A.CENSUS VERDICT"),
             ("summary disagrees", swap(SUM, None, "benign=14/14", "benign=14/13"), "SUMMARY"),
             ("summary claims ok over a failure", swap(P + "QUIESCENT ", "nr6", "broad_entries=0", "broad_entries=1"), "A.BROAD FLAGS SUMMARY VERDICT"),
             ("summary clipped", swap(SUM, None, " end=1", " en"), "SUMMARY"),
             ("summary missing", drop(SUM), "PRESENT"), ("summary twice", sample() + sample()[-1:], "PRESENT"),
             ("no fatal line", drop(T + " dir=nr6"), "PRESENT VERDICT"), ("no census", drop(C), "PRESENT VERDICT"),
             ("a failed terminal", swap(P + "QUIESCENT ", "nr7", "failed=1", "failed=2"), "A.TERMINALS FLAGS VERDICT")]
    wrong = 0
    for name, log, want in cases:
        got = {x.split(":")[0] for x in scan(log, "lease", ok)["fails"]}
        good = not got if want is None else set(want.split()) <= got
        wrong += not good
        print("ok   " if good else "WRONG", name, sorted(got) or "-")
    s, k = sample()[-1], "KCONSOLE_MODE mode=quiet"
    for name, log, good in (("quiet clean", [k, s], True), ("quiet without a summary", [k], False), ("two", [k, s, s], False),
                            ("not quiet", [s], False), ("quiet fail", [k, s.replace("result=ok why=000", "result=fail why=001")], False),
                            ("quiet inconclusive", [k, s.replace("result=ok why=000", "result=inconclusive why=080")], False),
                            ("quiet clipped", [k, s[:-1]], False), ("verbose lines in a quiet boot", [k, sample()[-2], s], False)):
        right = (quiet(log)["independent"] == "ok") == good
        wrong += not right
        print("ok   " if right else "WRONG", name)
    print(f"SEAL2_SCAN_SELF_TEST cases={len(cases) + 8} wrong={wrong} result={'fail' if wrong else 'ok'}")
    return bool(wrong)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--self-test", action="store_true"), ap.add_argument("--quiet", action="store_true")
    ap.add_argument("--kind", choices=("lease", "refusal", "core")), ap.add_argument("--d2"), ap.add_argument("--json"), ap.add_argument("log", nargs="?")
    o = ap.parse_args()
    if o.self_test:
        return self_test()
    if not o.log or not (o.quiet or (o.kind and o.d2)):
        ap.error("a log and --quiet, or --kind and --d2, are required")
    r = quiet(base.lines_of(o.log)) if o.quiet else scan(base.lines_of(o.log), o.kind, open(o.d2, errors="replace").read())
    text = json.dumps(r, indent=1)
    if o.json:
        open(o.json, "w").write(text + "\n")
    print(text)
    print(f"SEAL2_SCAN kind={'quiet' if o.quiet else o.kind} independent={r['independent']} full_seal={r['full_seal']}")
    return r["independent"] != "ok"


if __name__ == "__main__":
    sys.exit(main())
