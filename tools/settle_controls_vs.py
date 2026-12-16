#!/usr/bin/env python3
"""IPC-D2-SETTLE1 — run the candidate checker's S6 settle controls (synthetic + per fixture) through
another checker's check_lines (the baseline at d6ef864c, or the candidate itself) and report, per
control, the intended verdict/rule/record and what that checker returned.

usage: settle_controls_vs.py CANDIDATE.py JUDGE.py FIXTURE...   (TSV on stdout)
"""
import importlib.util, sys


def load(path, name):
    spec = importlib.util.spec_from_file_location(name, path)
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


cand, judge = load(sys.argv[1], "cand"), load(sys.argv[2], "judge")
rows, ctx = [], {"src": "synthetic"}


def expect(lines, verdict, rule, why, rec=None, check=None):
    try:
        rep = judge.check_lines(lines)
        got = rep.verdict()
        msgs = rep.defects if verdict == "defect" else rep.unverified if verdict == "unverified" else []
        hit = [m for m in msgs if rule is None or m.startswith(rule + ":")]
        okk = got == verdict and (rule is None or bool(hit)) and \
            (rec is None or any(f"record {rec!r}" in m for m in hit)) and (check is None or bool(check(rep)))
        first = (rep.defects + rep.unverified)[:1]
    except Exception as e:  # noqa: BLE001
        got, okk, first = f"crash:{type(e).__name__}", False, [str(e)]
    rows.append((ctx["src"], why, verdict, rule or "-", repr(rec) if rec else "-", got,
                 "MATCH" if okk else "GAP", (first[0] if first else "")[:160]))

    class R:  # what settle_controls needs back from expect
        events = rep.events if not got.startswith("crash") else []
    return R


def safe(f, *a):
    try:
        f(*a)
    except Exception as e:  # noqa: BLE001  (a control's own post-check failed under this judge)
        rows.append((ctx["src"], f"post-check of the last control: {type(e).__name__}", "-", "-", "-", "-",
                     "GAP", str(e)[:160]))


safe(cand.settle_controls, cand._synthetic(), expect)
for p in sys.argv[3:]:
    ctx["src"] = p.rsplit("/", 1)[-1]
    base = [l for l in cand.norm(open(p, errors="replace").read()) if not l.startswith("#")]
    race = next(i for i, x in enumerate(base) if x.startswith("D2_PUBLISH_RACE_UNWIND"))
    enq = next(i for i in [*range(race, -1, -1), *range(race, len(base))]
               if base[i].startswith("IPCCALL_QUEUED_SPLIT_OK"))
    rec = (cand.kv(base[enq])["record_index"], cand.kv(base[enq])["record_generation"])
    cm = next(i for i, x in enumerate(base) if cand.is_commit(x) and
              f"record_index={rec[0]} record_generation={rec[1]} " in x)
    expect(base, "ok", None, "unmodified fixture")
    safe(cand.fixture_settle_controls, p, base, cm, rec, expect)
print("source\tcontrol\tintended\trule\trecord\tgot\tmatch\tfirst_message")
for r in rows:
    print("\t".join(r))
print(f"# controls={len(rows)} match={sum(r[6] == 'MATCH' for r in rows)} gap={sum(r[6] == 'GAP' for r in rows)}",
      file=sys.stderr)
