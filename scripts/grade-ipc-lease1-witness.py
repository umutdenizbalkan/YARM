#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""IPC-LEASE1 — grade one live acknowledgement-ownership witness boot.

Input: the normalized serial log of a boot with `yarm.ipc_lease1_witness=1` (witness image).

The kernel's window lines and the cell's own lines are correlated by window, round and TID:

  placement   IPC_LEASE1_WITNESS_PLACE n=0..2 result=ok, naming the cell's S, C and T
  per stale round k (log order), exactly one window, opened by C for S:
    IPC_LEASE1_WITNESS_WINDOW_OPEN   caller=C server=S server_home != cpu, rgen_a, seq_a, A's buffers
    IPC_LEASE1_WITNESS_A_ENDED       a_state=retired delayed_restore=refused
    IPC_LEASE1_WITNESS_B_PUBLISHED   rgen_b > rgen_a, seq_b != seq_a, B's buffers != A's,
                                     endpoint_live_refusals=0
    IPC_LEASE1_WITNESS_STALE_RESULT  delivered=0 b_lease_intact=1 b_still_waiting=1
    IPCL1_WITNESS_T_SEND ok=1, IPCL1_WITNESS_S_A ok=1 (A: exactly PLAIN from T, page image exact)
    IPCL1_WITNESS_S_B ok=1 (B: exactly X from C, A unchanged, page image exact)
    IPCL1_WITNESS_C_REPLY ok=1, IPCL1_WITNESS_ROUND ok=1
  the final direct round: IPCL1_WITNESS_ROUND kind=direct ok=1, and the kernel's seal, printed
    after that request's own drain, IPC_LEASE1_WITNESS_SEAL delivered=1 ep_live=0 endpoint_live=0 census_req=ok census_rep=ok receive_mismatch=0
  IPCL1_WITNESS_DONE result=ok (no stray message on either endpoint), the core smoke accepted
  never: a skipped or bound-ended window, a FAIL line, a panic, a store-capacity or split-fallback
  marker.

duplicate_release, not_committed and the release-anomaly classes are REPORTED (IPC-SF05
evidence), never suppressed and never graded away.

Exit status 0 = sealed, 1 = not sealed.
"""
import argparse
import re
import sys


def kv(line):
    return dict(re.findall(r"(\w+)=([^\s]+)", line))


# --self-test: the archived passing witness lines (a real aarch64 boot's) must pass, and each
# mutation below, one rule broken, must fail with the named rule in its failure text.
FIXTURE = "scripts/fixtures/ipc-lease1-witness/pass-aarch64.txt"
def _swap(old, new):
    return lambda text: text.replace(old, new, 1) if old in text else None


def _b_reuses_a(text):
    first_a = re.search(r"payload_a=(0x[0-9a-f]+)", text).group(1)
    return re.sub(r"payload_b=0x[0-9a-f]+", f"payload_b={first_a}", text, count=1)


# (name, mutation, text the failure must contain)
MUTATIONS = [
    ("delayed restore re-armed", _swap("delayed_restore=refused", "delayed_restore=rearmed"),
     "retired and unrestorable"),
    ("A not retired", _swap("a_state=retired", "a_state=consumed"), "retired and unrestorable"),
    ("B met the fuse", _swap("endpoint_live_refusals=0", "endpoint_live_refusals=1"),
     "overwrite fuse"),
    ("B reuses A's buffers", _b_reuses_a, "B's buffers are A's"),
    ("stale delivery", _swap("delivered=0", "delivered=1"), "reached receive B"),
    ("B lease lost", _swap("b_lease_intact=1", "b_lease_intact=0"), "reached receive B"),
    ("A overwritten", _swap("S_B round=2 len=23 opcode=0x4c31 sender=10011 retries=0 page_ok=1 ok=1",
                            "S_B round=2 len=23 opcode=0x4c31 sender=10011 retries=0 page_ok=0 ok=0"),
     "IPCL1_WITNESS_S_B: rounds [2]"),
    ("lease left live", _swap("ep_live=0", "ep_live=1"), "seal ep_live=1"),
    ("fuse fired", _swap(" endpoint_live=0 ", " endpoint_live=2 "), "seal endpoint_live=2"),
    ("census", _swap("census_req=ok", "census_req=fail"), "seal census_req=fail"),
    ("final round queued", _swap("SEAL delivered=1", "SEAL delivered=0"), "seal delivered=0"),
    ("colocated", _swap("server_home=1", "server_home=0"), "shared the caller's CPU"),
    ("misplaced", _swap("PLACE n=1 tid=10011 want=0 home=0 result=ok",
                        "PLACE n=1 tid=10011 want=0 home=1 result=busy"), "not homed"),
    ("window cut", _swap("IPC_LEASE1_WITNESS_A_ENDED window=3",
                         "IPC_LEASE1_WITNESS_WINDOW_CLOSE end=bound phase=a_ended window=3"),
     "window 3 did not complete"),
]


def self_test():
    import os
    import subprocess
    import tempfile
    base = open(FIXTURE, encoding="utf-8").read()
    bad = 0

    def run(text):
        with tempfile.NamedTemporaryFile("w", suffix=".log", delete=False) as fh:
            fh.write(text)
        try:
            r = subprocess.run([sys.executable, "-I", __file__, "--arch", "fixture", fh.name],
                               capture_output=True, text=True)
        finally:
            os.unlink(fh.name)
        return r.returncode, r.stdout

    rc, out = run(base)
    if rc != 0:
        print(f"[self-test][fail] the passing fixture failed:\n{out}")
        bad += 1
    for name, mutate, want in MUTATIONS:
        text = mutate(base)
        if text is None or text == base:
            print(f"[self-test][fail] {name}: the mutation does not apply to the fixture")
            bad += 1
            continue
        rc, out = run(text)
        if rc == 0 or want not in out:
            print(f"[self-test][fail] {name}: rc={rc}, wanted {want!r}:\n{out}")
            bad += 1
    print(f"IPC_LEASE1_GRADER_SELF_TEST mutations={len(MUTATIONS)} failures={bad} "
          f"result={'ok' if bad == 0 else 'fail'}")
    return 1 if bad else 0


def main():
    if sys.argv[1:] == ["--self-test"]:
        return self_test()
    ap = argparse.ArgumentParser()
    ap.add_argument("log")
    ap.add_argument("--arch", required=True)
    ap.add_argument("--smp", type=int, default=2)
    ap.add_argument("--rounds", type=int, default=4)
    ap.add_argument("--core-rc", type=int, default=None)
    a = ap.parse_args()
    with open(a.log, "rb") as fh:
        lines = [l.decode("utf-8", "replace").rstrip("\n") for l in fh]
    fails = []

    def fail(m):
        fails.append(m)

    def find(tag):
        return [kv(l[l.index(tag):]) for l in lines if tag in l]

    begin = find("IPCL1_WITNESS_BEGIN")
    if len(begin) != 1:
        fail(f"expected one IPCL1_WITNESS_BEGIN, found {len(begin)}")
        return report(a, fails, {})
    s, c, t = begin[0]["s_tid"], begin[0]["c_tid"], begin[0]["t_tid"]
    place = {p["n"]: p for p in find("IPC_LEASE1_WITNESS_PLACE")}
    for n, tid in (("0", s), ("1", c), ("2", t)):
        p = place.get(n)
        if not p or p.get("tid") != tid or p.get("result") != "ok":
            fail(f"thread n={n} (tid {tid}) was not homed as planned: {p}")

    opens = find("IPC_LEASE1_WITNESS_WINDOW_OPEN")
    by_window = {}
    for tag in ("IPC_LEASE1_WITNESS_A_ENDED", "IPC_LEASE1_WITNESS_B_PUBLISHED",
                "IPC_LEASE1_WITNESS_STALE_RESULT", "IPC_LEASE1_WITNESS_WINDOW_CLOSE",
                "IPC_LEASE1_WITNESS_WINDOW_SKIPPED"):
        for d in find(tag):
            by_window.setdefault(d.get("window"), {}).setdefault(tag, []).append(d)
    if len(opens) != a.rounds:
        fail(f"expected {a.rounds} windows, found {len(opens)}")
    cross = 0
    for o in opens:
        w = o["window"]
        got = by_window.get(w, {})
        one = lambda tag: (got.get(tag) or [None])[0]
        if o.get("caller") != c or o.get("server") != s:
            fail(f"window {w} is not C's request to S: {o}")
        if o.get("server_home") == o.get("cpu"):
            fail(f"window {w}: the server shared the caller's CPU")
        else:
            cross += 1
        if got.get("IPC_LEASE1_WITNESS_WINDOW_SKIPPED") or got.get("IPC_LEASE1_WITNESS_WINDOW_CLOSE"):
            fail(f"window {w} did not complete: {got}")
            continue
        ae, bp, sr = one("IPC_LEASE1_WITNESS_A_ENDED"), one("IPC_LEASE1_WITNESS_B_PUBLISHED"), \
            one("IPC_LEASE1_WITNESS_STALE_RESULT")
        if not ae or ae.get("a_state") != "retired" or ae.get("delayed_restore") != "refused":
            fail(f"window {w}: receive A's publication was not retired and unrestorable: {ae}")
        if not bp:
            fail(f"window {w}: receive B never published")
        else:
            if int(bp["rgen_b"]) <= int(o["rgen_a"]) or bp["seq_b"] == o["seq_a"]:
                fail(f"window {w}: B is not a later, distinct receive: {o} {bp}")
            if bp.get("payload_b") == o.get("payload_a") or bp.get("meta_b") == o.get("meta_a"):
                fail(f"window {w}: B's buffers are A's")
            if bp.get("endpoint_live_refusals") != "0":
                fail(f"window {w}: B's publication met the overwrite fuse")
        if not sr or sr.get("delivered") != "0" or sr.get("b_lease_intact") != "1" \
                or sr.get("b_still_waiting") != "1":
            fail(f"window {w}: the stale operation reached receive B or its lease: {sr}")

    def per_round(tag, key="ok", want="1"):
        got = {d.get("round"): d for d in find(tag)}
        return got, [r for r in range(1, a.rounds + 1) if got.get(str(r), {}).get(key) != want]

    for tag in ("IPCL1_WITNESS_T_SEND", "IPCL1_WITNESS_S_A", "IPCL1_WITNESS_S_B",
                "IPCL1_WITNESS_C_REPLY", "IPCL1_WITNESS_ROUND"):
        _, bad = per_round(tag)
        if bad:
            fail(f"{tag}: rounds {bad} not ok")
    rounds, _ = per_round("IPCL1_WITNESS_ROUND")
    fin = rounds.get(str(a.rounds + 1), {})
    if fin.get("kind") != "direct" or fin.get("ok") != "1":
        fail(f"the final direct round failed: {fin}")
    sb, _ = per_round("IPCL1_WITNESS_S_B")
    b_retries = [sb.get(str(r), {}).get("retries", "?") for r in range(1, a.rounds + 1)]

    seal = find("IPC_LEASE1_WITNESS_SEAL")
    anomalies = find("IPC_LEASE1_WITNESS_ANOMALIES")
    if len(seal) != 1:
        fail(f"expected one kernel seal, found {len(seal)}")
        seal = [{}]
    sd = seal[0]
    for k, want in (("delivered", "1"), ("ep_live", "0"), ("endpoint_live", "0"), ("census_req", "ok"),
                    ("census_rep", "ok"), ("receive_mismatch", "0")):
        if sd.get(k) != want:
            fail(f"seal {k}={sd.get(k)} (want {want})")
    done = find("IPCL1_WITNESS_DONE")
    if len(done) != 1 or done[0].get("result") != "ok":
        fail(f"the cell did not finish ok: {done}")
    for bad in ("IPCL1_WITNESS_FAIL", "DIRECT_ACK_STORE_CAPACITY", "YARM_SPLIT_DISPATCH_FALLBACK",
                "KERNEL PANIC", "panicked at", "UNHANDLED"):
        hits = sum(1 for l in lines if bad in l)
        if hits:
            fail(f"{hits} line(s) with {bad}")
    if a.core_rc not in (None, 0):
        fail(f"the core smoke rejected this boot (rc={a.core_rc})")
    facts = {
        "s": s, "c": c, "t": t, "windows": len(opens), "cross_cpu_windows": cross,
        "b_retries": ",".join(b_retries),
        "duplicate_release": sd.get("duplicate_release", "?"),
        "not_committed": sd.get("not_committed", "?"),
        "anomalies": ";".join(f"{k}={v}" for k, v in (anomalies[0] if anomalies else {}).items()) or "-",
        "release_anomaly_markers": sum(1 for l in lines if "IPC_DIRECT_ACK_RELEASE_ANOMALY" in l),
    }
    return report(a, fails, facts)


def report(a, fails, facts):
    for f in fails:
        print(f"[ipc-lease1-grade][fail] {f}")
    extra = " ".join(f"{k}={v}" for k, v in facts.items())
    print(f"IPC_LEASE1_WITNESS_VERDICT arch={a.arch} smp={a.smp} rounds={a.rounds} {extra} "
          f"result={'fail' if fails else 'ok'}")
    return 1 if fails else 0


if __name__ == "__main__":
    sys.exit(main())
