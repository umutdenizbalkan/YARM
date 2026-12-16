#!/usr/bin/env python3
"""IPC-D2-SETTLE1 — replay every corpus blob through the baseline and the candidate D2 checker.

Each unique blob is streamed from git (`git cat-file blob`, gunzipped when .gz) — never written to
disk — and given to both checkers' check_text. One JSON line per blob: both verdicts, summaries,
rule-tagged messages and per-race attribution (race line, receiver, record, recovered; the
candidate's terminal and commit_line), plus whether anything differs.

usage: replay.py REPO BASELINE.py CANDIDATE.py corpus.tsv OUT.jsonl [JOBS]
"""
import gzip, hashlib, importlib.util, json, re, subprocess, sys
from multiprocessing import Pool

REPO, BASE, CAND = sys.argv[1], sys.argv[2], sys.argv[3]
ROUTES = re.compile(r", routes \[[^\]]*\]\)")


def load(path, name):
    spec = importlib.util.spec_from_file_location(name, path)
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


def view(rep, summary):
    return {
        "verdict": rep.verdict(), "summary": summary(rep),
        "defects": rep.defects, "unverified": rep.unverified, "lost": bool(rep.lost),
        "races": [{k: (list(v) if isinstance(v, tuple) else v) for k, v in e.items()
                   if k in ("line", "receiver", "route", "record", "recovered", "terminal", "commit_line",
                            "sender")} for e in rep.events],
    }


def run(item):
    blob, path = item
    raw = subprocess.run(["git", "-C", REPO, "cat-file", "blob", blob], check=True, capture_output=True).stdout
    sha = hashlib.sha256(raw).hexdigest()
    try:
        data = gzip.decompress(raw) if path.endswith(".gz") else raw
    except Exception as e:  # noqa: BLE001
        return {"blob": blob, "sha256": sha, "error": f"decompress: {e}"}
    text = data.decode("utf-8", errors="replace")
    out = {"blob": blob, "sha256": sha, "lines": text.count("\n")}
    for tag, m in (("baseline", B), ("candidate", C)):
        try:
            out[tag] = view(m.check_text(text), m.summary)
        except Exception as e:  # noqa: BLE001
            out[tag] = {"verdict": f"crash:{type(e).__name__}", "error": str(e)[:400]}
    b, c = out["baseline"], out["candidate"]
    strip = lambda r: [{k: v for k, v in e.items() if k not in ("terminal", "commit_line")} for e in r.get("races", [])]
    # The candidate appends the routes of a duplicate commit to S6's "committed N times (lines
    # [...])" message; that suffix is wording. Any other difference in a message is a finding.
    norm = lambda r: [ROUTES.sub(")", m) for m in r.get("defects", []) + ["U|" + m for m in r.get("unverified", [])]]
    raw = lambda r: r.get("defects", []) + ["U|" + m for m in r.get("unverified", [])]
    out["changed"] = {
        "verdict": b.get("verdict") != c.get("verdict"),
        "messages": norm(b) != norm(c),
        "wording_only": norm(b) == norm(c) and raw(b) != raw(c),
        "attribution": strip(b) != strip(c),
    }
    return out


def init():
    global B, C
    B, C = load(BASE, "baseline"), load(CAND, "candidate")


if __name__ == "__main__":
    corpus, outp = sys.argv[4], sys.argv[5]
    jobs = int(sys.argv[6]) if len(sys.argv) > 6 else 4
    seen, items = set(), []
    for row in open(corpus).read().splitlines()[1:]:
        f = row.split("\t")
        if f[3] not in seen:
            seen.add(f[3]); items.append((f[3], f[2]))
    with Pool(jobs, initializer=init) as pool, open(outp, "w") as o:
        for n, r in enumerate(pool.imap_unordered(run, items, chunksize=1), 1):
            o.write(json.dumps(r, sort_keys=True) + "\n"); o.flush()
            if n % 100 == 0:
                print(f"replayed {n}/{len(items)}", file=sys.stderr, flush=True)
    print(f"REPLAY_DONE blobs={len(items)}", file=sys.stderr)
