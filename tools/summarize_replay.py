#!/usr/bin/env python3
"""IPC-D2-SETTLE1 — summarize replay.jsonl against corpus.tsv: verdict matrix, every changed blob
(verdict / findings / wording-only / attribution) with its paths and exact message deltas, crashes,
race and terminal-route totals, and the named boots.  usage: summarize_replay.py corpus.tsv replay.jsonl"""
import collections, json, sys

rows = [l.split("\t") for l in open(sys.argv[1]).read().splitlines()[1:]]
paths = collections.defaultdict(list)
for b, c, p, blob, size, sha in rows:
    paths[blob].append(f"{b}:{p}")
res = {}
for l in open(sys.argv[2]):
    r = json.loads(l)
    res[r["blob"]] = r
print(f"corpus rows={len(rows)} unique_blobs={len(paths)} replayed={len(res)} "
      f"missing={len(set(paths) - set(res))}")
sha_bad = [b for b in res if res[b].get("sha256") != next(x[5] for x in rows if x[3] == b)]
print(f"sha256 mismatches vs corpus.tsv: {len(sha_bad)}")
err = [b for b, r in res.items() if "error" in r or any(str(r.get(t, {}).get("verdict", "")).startswith("crash")
                                                        for t in ("baseline", "candidate"))]
print(f"errors/crashes: {len(err)}", *[f"\n  {b} {res[b].get('error') or (res[b]['baseline'].get('error'), res[b]['candidate'].get('error'))}" for b in err])
mat = collections.Counter((r["baseline"]["verdict"], r["candidate"]["verdict"]) for r in res.values() if "baseline" in r)
print("verdict matrix (baseline -> candidate), unique blobs:")
for (a, b), n in sorted(mat.items()):
    print(f"  {a:>10} -> {b:<10} {n}")
withr = [r for r in res.values() if r.get("candidate", {}).get("races")]
print(f"blobs with >=1 race: {len(withr)}; races: {sum(len(r['candidate']['races']) for r in withr)}")
term = collections.Counter(e.get("terminal", "(none)") for r in withr for e in r["candidate"]["races"])
print("candidate race terminals:", dict(sorted(term.items())))
rec = collections.Counter((t, sum(1 for e in r[t]["races"] if e.get("recovered"))) for r in withr for t in ("baseline", "candidate"))
print("recovered races: baseline=%d candidate=%d" % (
    sum(sum(1 for e in r["baseline"]["races"] if e.get("recovered")) for r in withr),
    sum(sum(1 for e in r["candidate"]["races"] if e.get("recovered")) for r in withr)))
for kind in ("verdict", "messages", "attribution", "wording_only"):
    ch = [b for b, r in res.items() if r.get("changed", {}).get(kind)]
    print(f"\nchanged[{kind}]: {len(ch)}")
    for b in ch:
        r = res[b]
        print(f"  blob {b} sha256 {r['sha256']} lines={r['lines']}")
        for p in paths[b]:
            print(f"    {p}")
        print(f"    baseline : {r['baseline']['summary']}")
        print(f"    candidate: {r['candidate']['summary']}")
        if kind in ("verdict", "messages"):
            B = r["baseline"]["defects"] + ["U|" + m for m in r["baseline"]["unverified"]]
            C = r["candidate"]["defects"] + ["U|" + m for m in r["candidate"]["unverified"]]
            for m in [m for m in B if m not in C][:6]:
                print(f"    - {m[:300]}")
            for m in [m for m in C if m not in B][:6]:
                print(f"    + {m[:300]}")
        if kind == "attribution":
            for eb, ec in zip(r["baseline"]["races"], r["candidate"]["races"]):
                sb = {k: v for k, v in eb.items() if k not in ("terminal", "commit_line")}
                sc = {k: v for k, v in ec.items() if k not in ("terminal", "commit_line")}
                if sb != sc:
                    print(f"    race line {eb['line']}: baseline {sb} -> candidate {ec}")
        if kind == "wording_only":
            print(f"    defects={len(r['candidate']['defects'])} unverified={len(r['candidate']['unverified'])}; "
                  "all differences are the ', routes [...]' suffix")
