#!/usr/bin/env python3
"""The process manager's late reply to the supervisor's startup lifecycle query — one shared
accounting check (VFS-RING1 recovery, tenth commit), used on every port by
grade-vfs-fd-witness.py (FAILREPLY), grade-vfs-lifetime-witness.py (INJECTED), grade-vfs-perf.py
(REFUSED) and grade-storage-transport-witness.py (COMPANION). Loaded by path (the graders run
under `python3 -I`).

Why. At startup the supervisor asks the process manager (PM) for its own lifecycle record with a
short bounded receive (SUP-L7G: SUPERVISOR_SHORT_RECV_TIMEOUT_TICKS). Where the PM answers after
that deadline (every riscv64 boot measured; no x86_64 or aarch64 one), the kernel ends the record
with Timeout, and the PM's late reply is refused pre-lock. Since the seventh commit the PM replies
through the user runtime's settled reply, which logs the refusal; before it the reply was dropped
silently. A boot carries ZERO or ONE such late reply.

The chain. One PM late reply is accepted, and its lines excused from a grader's own counts, only
when all of this holds — tied by record identity and by the TIDs the lines name, never by line
adjacency (kernel lines from two CPUs interleave in either order); only one task's own lines are
read in program order:
  S, the supervisor: exactly one `SUPERVISOR_LIFECYCLE_QUERY tid=S` from S, then from S exactly
     one `SUPERVISOR_LIFECYCLE_QUERY_TIMEOUT tid=S`, and no `SUPERVISOR_LIFECYCLE_FOUND`;
  P, the PM: `PM_RECV_GOT_MSG opcode=12 ... sender_tid=S` from P, then `PM_LIFECYCLE_QUERY_REPLY
     tid=S` from P, then exactly one P `USER_RT_REPLY_SETTLED attempts=1 ok=0
     err=Some(WrongObject)`, then `PM_REPLY_REFUSED opcode=12 err=WrongObject` from P, the only
     PM_REPLY_REFUSED in the boot;
  the kernel, for ONE record (R, G): exactly one `IPC_REPLY_TIMEOUT_COMPLETION_COMMITTED
     terminal=Timeout result=ok caller_tid=S record_index=R record_generation=G` (the record's
     single terminal: no IPCREPLY_DIRECT_TERMINAL_CLAIM of (R, G), no second Timeout commit), and
     exactly one `IPCREPLY_DIRECT_REFUSED_PRE_LOCK record_index=R record_generation=G
     replier_tid=P terminal=Settled reply_copies=0 caller_wakes=0 mutations=0 err=WrongObject
     result=ok` — the same index AND generation.
  the kernel's record evidence (seventeenth commit; printed on the quiet console too): exactly
     one `STARTUP_QUERY_RECORD_TRACKED caller_tid=S record_index=R record_generation=G` — the
     record the kernel tracked as the supervisor's startup query IS the chain's record — and, for
     that record, exactly two `STARTUP_QUERY_TERMINAL` events anywhere in the boot: `claimant=Timeout
     phase=claim result=won`, then `claimant=Timeout phase=commit result=ok`. Any other claim (won
     or lost, by any claimant), commit or release of the record, however late it is printed, is a
     competing or duplicate terminal event.
A PM_REPLY_REFUSED with any link missing, a second one, a second P companion inside the chain, a
refusal of another generation at the same index, or copies/wakes/mutations other than zero is a
problem the grader reports (rule PM_LATE).

The record evidence is checked in EVERY boot, with or without a refusal: a tracked or terminal
line with a missing or non-numeric identity field, an unknown claimant, phase or result, a second
tracked line, or a terminal line for a record other than the tracked one is a problem. Without a
refusal the tracked record's events must still be coherent (each won claim ends in exactly one
commit or retryable release, at most one commit, none refused); a lost claim there is reported,
not failed (a reply racing the deadline is legal when nothing was refused). A boot with no
PM_REPLY_REFUSED reports `unexercised` (the late-reply path was not exercised). With no PM_REPLY_REFUSED nothing is accepted, so any
PM companion line stays in the grader's own counts and fails them: a TID or a WrongObject alone
proves nothing.

API: account(lines) -> dict(lines=set of the accepted chain's line indices to excuse,
record=(R, G) or None, supervisor=S, pm=P, problems=[...], report="...", tracked=(S, R, G) or None,
events=[...]); evidence(lines) parses the record evidence alone. `--self-test` runs the cases
below; `--self-test LOG...` also replays each saved boot log (and, for one carrying an accepted
chain, its quiet-mode mutations).
"""
import re
import sys

USER = re.compile(r"USER_LOG tid=(\d+) msg=([A-Za-z0-9_]+)(.*)$")
KV = re.compile(r"(\w+)=(\S+)")
COMPANION = "attempts=1 ok=0 err=Some(WrongObject)"


def _kv(s):
    return dict(KV.findall(s))


def _kernel(lines, tag):
    """(index, fields) of kernel lines carrying `tag` (not inside a USER_LOG message)."""
    pat = re.compile(r"(?<![A-Za-z0-9_])" + tag + r" (.*)$")
    out = []
    for i, l in enumerate(lines):
        if "USER_LOG " in l:
            continue
        m = pat.search(l)
        if m:
            out.append((i, _kv(m.group(1))))
    return out


TRACKED = "STARTUP_QUERY_RECORD_TRACKED"
TERMINAL = "STARTUP_QUERY_TERMINAL"
NUM = re.compile(r"\d+$")
CLAIMANTS = ("Reply", "Timeout", "PeerDeath", "CallerExit", "EndpointGone")
PHASES = {"claim": ("won", "lost"), "commit": ("ok", "refused"), "release": ("ok", "refused")}
CHAIN_EVENTS = [("Timeout", "claim", "won"), ("Timeout", "commit", "ok")]


def _identity(tag, i, f, keys, prob):
    """Explicitly reject a missing or non-numeric identity field; True when all are present."""
    missing = [k for k in keys if k not in f]
    bad = [f"{k}={f[k]}" for k in keys if k in f and not NUM.match(f[k])]
    if missing:
        prob(f"{tag} (line {i}) is missing identity field(s) {missing}")
    if bad:
        prob(f"{tag} (line {i}) has malformed identity field(s) {bad}")
    return not missing and not bad


def evidence(lines):
    """The kernel's evidence for the supervisor's startup query record: dict(tracked=(caller, R, G)
    or None, events=[(line, claimant, phase, result)], problems=[...], mode=quiet|verbose|none)."""
    out = dict(tracked=None, events=[], problems=[], mode="none")
    prob = out["problems"].append
    modes = [f.get("mode") for _, f in _kernel(lines, "KCONSOLE_MODE")]
    out["mode"] = "quiet" if "quiet" in modes else (modes[0] if modes else "none")
    tracked = _kernel(lines, TRACKED)
    if len(tracked) > 1:
        prob(f"{len(tracked)} {TRACKED} lines (the kernel names exactly one record)")
    for i, f in tracked:
        if _identity(TRACKED, i, f, ("caller_tid", "record_index", "record_generation"), prob):
            out["tracked"] = out["tracked"] or (f["caller_tid"], f["record_index"], f["record_generation"])
    for i, f in _kernel(lines, TERMINAL):
        if not _identity(TERMINAL, i, f, ("record_index", "record_generation"), prob):
            continue
        c, ph, r = f.get("claimant"), f.get("phase"), f.get("result")
        if c not in CLAIMANTS or ph not in PHASES or r not in PHASES[ph]:
            prob(f"{TERMINAL} (line {i}) has claimant={c} phase={ph} result={r}")
            continue
        rec = (f["record_index"], f["record_generation"])
        if out["tracked"] is None:
            prob(f"{TERMINAL} (line {i}) for record {rec[0]}/{rec[1]}, but no record is tracked")
        elif rec != out["tracked"][1:]:
            prob(f"{TERMINAL} (line {i}) for record {rec[0]}/{rec[1]}, not the tracked "
                 f"{out['tracked'][1]}/{out['tracked'][2]}")
        else:
            out["events"].append((i, c, ph, r))
    return out


def _coherent(events, prob):
    """Without a refusal: each won claim ends in one commit or release, at most one commit, none
    refused. Returns the lost claims (reported, not failed)."""
    won = [c for _, c, ph, r in events if ph == "claim" and r == "won"]
    ends = [c for _, c, ph, r in events if ph in ("commit", "release") and r == "ok"]
    commits = [c for _, c, ph, r in events if ph == "commit" and r == "ok"]
    refused = [(c, ph) for _, c, ph, r in events if ph != "claim" and r == "refused"]
    if sorted(won) != sorted(ends) or len(commits) > 1 or refused:
        prob(f"the tracked record's terminal events are incoherent: {[e[1:] for e in events]}")
    return [c for _, c, ph, r in events if ph == "claim" and r == "lost"]


def account(lines):
    ev = evidence(lines)
    res = dict(lines=set(), record=None, supervisor=None, pm=None, problems=list(ev["problems"]),
               report="", tracked=ev["tracked"], events=ev["events"])
    prob = res["problems"].append
    res["report"] = _unexercised(ev, prob)
    user = []
    for i, l in enumerate(lines):
        m = USER.search(l)
        if m:
            user.append((i, m.group(1), m.group(2), m.group(3).strip(), _kv(m.group(3))))
    refused = [u for u in user if u[2] == "PM_REPLY_REFUSED"]
    if not refused:
        return res
    # A refusal: the chain's own, stricter rule replaces the coherence check.
    res["problems"] = list(ev["problems"])
    prob = res["problems"].append
    if len(refused) > 1:
        prob(f"{len(refused)} PM_REPLY_REFUSED lines (at most one: the late lifecycle reply)")
        res["report"] = "problem"
        return res
    ri, p, _, rtext, _ = refused[0]
    res["pm"] = p
    res["report"] = "problem"
    if rtext != "opcode=12 err=WrongObject":
        prob(f"PM_REPLY_REFUSED from {p} is `{rtext}` (want opcode=12 err=WrongObject)")
        return res
    mine = [u for u in user if u[1] == p and u[0] < ri]
    got = [u for u in mine if u[2] == "PM_RECV_GOT_MSG" and u[4].get("opcode") == "12"]
    if not got:
        prob(f"PM {p} received no lifecycle query (PM_RECV_GOT_MSG opcode=12) before its refusal")
        return res
    gi, s = got[-1][0], got[-1][4].get("sender_tid")
    res["supervisor"] = s
    rep = [u for u in mine if u[0] > gi and u[2] == "PM_LIFECYCLE_QUERY_REPLY" and u[4].get("tid") == s]
    if not rep:
        prob(f"PM {p} logged no PM_LIFECYCLE_QUERY_REPLY tid={s} after receiving the query")
        return res
    comp = [u for u in mine if u[0] > rep[-1][0] and u[2] == "USER_RT_REPLY_SETTLED"]
    if len(comp) != 1 or comp[0][3] != COMPANION:
        prob(f"PM {p} settled replies between its query reply and its refusal: "
             f"{[c[3] for c in comp]} (want exactly one `{COMPANION}`)")
        return res
    sup = [u for u in user if u[1] == s]
    q = [u for u in sup if u[2] == "SUPERVISOR_LIFECYCLE_QUERY" and u[4].get("tid") == s]
    t = [u for u in sup if u[2] == "SUPERVISOR_LIFECYCLE_QUERY_TIMEOUT" and u[4].get("tid") == s]
    found = [u for u in sup if u[2] == "SUPERVISOR_LIFECYCLE_FOUND"]
    if len(q) != 1 or len(t) != 1 or t[0][0] < q[0][0] or found:
        prob(f"supervisor {s}: {len(q)} lifecycle queries, {len(t)} timeouts (want one query, then one "
             f"timeout), {len(found)} found")
        return res
    timeouts = [(i, f) for i, f in _kernel(lines, "IPC_REPLY_TIMEOUT_COMPLETION_COMMITTED")
                if f.get("caller_tid") == s and f.get("terminal") == "Timeout" and f.get("result") == "ok"]
    recs = {(f.get("record_index"), f.get("record_generation")): i for i, f in timeouts}
    kref = [(i, f) for i, f in _kernel(lines, "IPCREPLY_DIRECT_REFUSED_PRE_LOCK")
            if f.get("replier_tid") == p and f.get("terminal") == "Settled"
            and (f.get("record_index"), f.get("record_generation")) in recs]
    if len(kref) != 1:
        prob(f"{len(kref)} pre-lock refusals by PM {p} of a record the kernel timed out for supervisor "
             f"{s} (timed out: {sorted(recs)}; want exactly one, same index and generation)")
        return res
    ki, kf = kref[0]
    rec = (kf.get("record_index"), kf.get("record_generation"))
    want = dict(reply_copies="0", caller_wakes="0", mutations="0", err="WrongObject", result="ok")
    bad = {k: kf.get(k) for k, v in want.items() if kf.get(k) != v}
    if bad:
        prob(f"the kernel's refusal of record {rec[0]}/{rec[1]}: {bad} (want {want})")
        return res
    same = lambda f: (f.get("record_index"), f.get("record_generation")) == rec
    all_to = [i for i, f in _kernel(lines, "IPC_REPLY_TIMEOUT_COMPLETION_COMMITTED") if same(f)]
    all_ref = [i for i, f in _kernel(lines, "IPCREPLY_DIRECT_REFUSED_PRE_LOCK") if same(f)]
    claims = [i for i, f in _kernel(lines, "IPCREPLY_DIRECT_TERMINAL_CLAIM") if same(f)]
    if len(all_to) != 1 or len(all_ref) != 1 or claims:
        prob(f"record {rec[0]}/{rec[1]}: {len(all_to)} Timeout commits, {len(all_ref)} pre-lock refusals, "
             f"{len(claims)} terminal claims (want 1, 1, 0)")
        return res
    # The kernel's own evidence for the record, by exact index and generation.
    t = ev["tracked"]
    if t is None:
        prob(f"no well-formed {TRACKED} line: the kernel did not name the supervisor's startup query "
             f"record (the chain's record is {rec[0]}/{rec[1]})")
        return res
    if t != (s, rec[0], rec[1]):
        prob(f"the kernel tracked caller {t[0]} record {t[1]}/{t[2]}; the chain is supervisor {s} "
             f"record {rec[0]}/{rec[1]}")
        return res
    got = [e[1:] for e in ev["events"]]
    if got != CHAIN_EVENTS:
        prob(f"record {rec[0]}/{rec[1]}: terminal events {got} (want exactly {CHAIN_EVENTS}: one "
             f"Timeout claim won, then its commit; no competing or duplicate event)")
        return res
    if res["problems"]:
        return res
    res.update(lines={comp[0][0], ri, ki}, record=rec,
               report=f"record={rec[0]}/{rec[1]} supervisor={s} pm={p} mode={ev['mode']} "
                      f"evidence=tracked")
    return res


def _unexercised(ev, prob):
    """The report of a boot without a PM refusal, after checking its tracked record's events."""
    t = ev["tracked"]
    if t is None:
        return f"unexercised (no PM refusal: late-reply path unexercised) tracked=none mode={ev['mode']}"
    lost = _coherent(ev["events"], prob)
    ends = [c for _, c, ph, r in ev["events"] if ph == "commit" and r == "ok"]
    return (f"unexercised (no PM refusal: late-reply path unexercised) tracked={t[1]}/{t[2]} "
            f"caller={t[0]} terminal={ends[0] if ends else 'none'} lost_claims={lost or 0} "
            f"mode={ev['mode']}")


# ── self-test ──────────────────────────────────────────────────────────────────────────────

VERBOSE_ONLY = ("IPCCALL_QUEUED_SPLIT_OK", "TIMER_SPLIT_TICK_OK", "IPCREPLY_DEAD_SLOT_RECLAIMED",
                "YARM_LOCK_SPLIT_STAGE2B")


def _terminal(r, g, claimant, phase, result):
    return (f"{TERMINAL} record_index={r} record_generation={g} claimant={claimant} phase={phase} "
            f"result={result}")


def _chain(r="0", g="1", s="2", p="3", quiet=False):
    """A complete chain, as qual-2d's riscv64 W_fd boot logged it (other lines in between), with
    the kernel's record evidence where the seventeenth commit prints it. `quiet`: only the lines a
    quiet console prints (user lines and the tracked record's evidence)."""
    c = [
        f"USER_LOG tid={s} msg=SUPERVISOR_LIFECYCLE_QUERY tid={s}",
        f"IPCCALL_QUEUED_SPLIT_OK tid={s} endpoint=0 endpoint_generation=1 reply_cap=4295032837 "
        f"record_index={r} record_generation={g} len=10 result=ok",
        f"{TRACKED} caller_tid={s} record_index={r} record_generation={g}",
        _terminal(r, g, "Timeout", "claim", "won"),
        _terminal(r, g, "Timeout", "commit", "ok"),
        f"IPC_REPLY_TIMEOUT_COMPLETION_COMMITTED arch=riscv64 terminal=Timeout result=ok caller_tid={s} "
        f"record_index={r} record_generation={g}",
        "TIMER_SPLIT_TICK_OK cpu=1 tick=22 preempt=0 rearm=1 current=0",
        f"USER_LOG tid={p} msg=PM_RECV_GOT_MSG opcode=12 len=8 reply_cap=Some(4295032834) "
        f"transferred_cap=None sender_tid={s}",
        f"USER_LOG tid={p} msg=PM_LIFECYCLE_QUERY_RECV tid={s}",
        f"USER_LOG tid={p} msg=PM_LIFECYCLE_QUERY_REPLY tid={s} found=1 image_id=1",
        f"IPCREPLY_DIRECT_REFUSED_PRE_LOCK record_index={r} record_generation={g} replier_tid={p} "
        "terminal=Settled reply_copies=0 caller_wakes=0 mutations=0 err=WrongObject result=ok",
        f"IPCREPLY_DEAD_SLOT_RECLAIMED route=split replier_tid={p} cap=4295032834 record_index={r} "
        f"record_generation={g}",
        "YARM_LOCK_SPLIT_STAGE2B path=scheduler_tick_now_split_read",
        f"USER_LOG tid={p} msg=USER_RT_REPLY_SETTLED {COMPANION}",
        f"USER_LOG tid={p} msg=PM_REPLY_REFUSED opcode=12 err=WrongObject",
        f"USER_LOG tid={s} msg=SUPERVISOR_LIFECYCLE_QUERY_TIMEOUT tid={s}",
    ]
    return [l for l in c if not l.startswith(VERBOSE_ONLY)] if quiet else c


def _at(c, needle):
    """The index of the one line of `c` containing `needle`."""
    hits = [i for i, l in enumerate(c) if needle in l]
    assert len(hits) == 1, (needle, hits)
    return hits[0]


def _replace(c, needle, new):
    c = list(c)
    i = _at(c, needle)
    if new is None:
        c.pop(i)
    else:
        c[i] = new
    return c


def variants(r="60", g="7", s="2", p="3"):
    """The cases every grader using this check runs on its own synthetic boot: name -> (lines,
    whether the boot must still pass with them added)."""
    c = _chain(r, g, s, p)
    q = _chain(r, g, s, p, quiet=True)
    g1 = str(int(g) + 1)
    wrong = _replace(c, "IPCREPLY_DIRECT_REFUSED_PRE_LOCK", _chain(r, g1, s, p)[_at(c, "PRE_LOCK")])
    refusal = f"USER_LOG tid={p} msg=PM_REPLY_REFUSED opcode=12 err=WrongObject"
    tracked = f"{TRACKED} caller_tid={s} record_index={r} record_generation={g}"
    return {
        "a complete chain": (c, True),
        "a wrong generation at the same index": (wrong, False),
        "a missing link (no Timeout commit)": (_replace(c, "IPC_REPLY_TIMEOUT_COMPLETION_COMMITTED", None), False),
        "an extra refusal": (c + [refusal], False),
        "a PM TID and WrongObject lines alone": ([f"USER_LOG tid={p} msg=USER_RT_REPLY_SETTLED {COMPANION}",
                                                 refusal], False),
        "quiet: a complete chain": (q, True),
        "quiet: the tracked line without its generation": (
            _replace(q, TRACKED, tracked.replace(f" record_generation={g}", "")), False),
        "quiet: the tracked line with a malformed index": (
            _replace(q, TRACKED, tracked.replace(f"record_index={r}", "record_index=0x3c")), False),
        "quiet: the kernel tracked a wrong generation": (
            _replace(q, TRACKED, tracked.replace(f"record_generation={g}", f"record_generation={g1}")), False),
        "quiet: a competing claim, printed late": (q + [_terminal(r, g, "Reply", "claim", "lost")], False),
        "quiet: a duplicate commit, printed late": (q + [_terminal(r, g, "Timeout", "commit", "ok")], False),
        "quiet: no tracked record": (_replace(q, TRACKED, None), False),
    }


def self_test():
    clean = ["boot", "USER_LOG tid=2 msg=SUPERVISOR_LIFECYCLE_QUERY tid=2",
             "USER_LOG tid=2 msg=SUPERVISOR_LIFECYCLE_FOUND tid=2 image_id=1 restart_supported=0",
             "IPCREPLY_DIRECT_TERMINAL_CLAIM record_index=0 record_generation=1 replier_tid=3 terminal=Reply "
             "resolution=commit"]
    r = account(clean)
    assert (r["lines"], r["problems"], r["record"]) == (set(), [], None), r
    assert r["report"].startswith("unexercised (no PM refusal: late-reply path unexercised) tracked=none"), r
    # A boot whose PM answered in time: the tracked record ends by Reply; a Timeout claim that lost
    # the race is reported, not failed.
    ok_reply = clean + [f"{TRACKED} caller_tid=2 record_index=0 record_generation=1",
                        _terminal(0, 1, "Reply", "claim", "won"), _terminal(0, 1, "Timeout", "claim", "lost"),
                        _terminal(0, 1, "Reply", "commit", "ok")]
    r = account(ok_reply)
    assert not r["problems"] and not r["lines"] and "terminal=Reply" in r["report"], r
    assert "lost_claims=['Timeout']" in r["report"] and r["report"].startswith("unexercised"), r
    # A retryable release then a re-claim is coherent.
    r = account(clean + [f"{TRACKED} caller_tid=2 record_index=0 record_generation=1",
                         _terminal(0, 1, "Reply", "claim", "won"), _terminal(0, 1, "Reply", "release", "ok"),
                         _terminal(0, 1, "Reply", "claim", "won"), _terminal(0, 1, "Reply", "commit", "ok")])
    assert not r["problems"], r
    for verbose in (True, False):
        full = ["boot"] + _chain(quiet=not verbose) + ["end"]
        if not verbose:
            full.insert(1, "KCONSOLE_MODE mode=quiet prb_slots=4096")
        r = account(full)
        assert not r["problems"] and r["record"] == ("0", "1") and len(r["lines"]) == 3, r
        assert r["report"].endswith(f"mode={'verbose' if verbose else 'quiet'} evidence=tracked") or verbose, r
        assert {full[i].split(" msg=")[-1].split(" ")[0] if "msg=" in full[i] else full[i].split(" ")[0]
                for i in r["lines"]} == {"USER_RT_REPLY_SETTLED", "PM_REPLY_REFUSED",
                                         "IPCREPLY_DIRECT_REFUSED_PRE_LOCK"}
    # Another port, other TIDs and record: the rule names no TID.
    r = account(_chain(r="5", g="9", s="7", p="4"))
    assert not r["problems"] and (r["record"], r["supervisor"], r["pm"]) == (("5", "9"), "7", "4"), r
    # Kernel lines from the other CPU printed in the other order; the supervisor's timeout first.
    c = _chain()
    a, b = _at(c, "IPC_REPLY_TIMEOUT_COMPLETION_COMMITTED"), _at(c, "PRE_LOCK")
    c[a], c[b] = c[b], c[a]
    c.insert(_at(c, "PM_RECV_GOT_MSG"), c.pop(_at(c, "SUPERVISOR_LIFECYCLE_QUERY_TIMEOUT")))
    r = account(c)
    assert not r["problems"] and r["record"] == ("0", "1"), r

    def bad(lines, why):
        r = account(lines)
        assert r["problems"] and not r["lines"], (why, r)

    ch = _chain()
    # A wrong generation at the same index (refusal of 0/2; the timeout committed 0/1).
    bad(_replace(ch, "PRE_LOCK", _chain(g="2")[_at(ch, "PRE_LOCK")]), "wrong generation")
    # Each missing link.
    for needle in ("msg=SUPERVISOR_LIFECYCLE_QUERY tid", "SUPERVISOR_LIFECYCLE_QUERY_TIMEOUT",
                   "IPC_REPLY_TIMEOUT_COMPLETION_COMMITTED", "PRE_LOCK", "PM_RECV_GOT_MSG",
                   "PM_LIFECYCLE_QUERY_REPLY", "USER_RT_REPLY_SETTLED", TRACKED, "phase=claim",
                   "phase=commit"):
        bad(_replace(ch, needle, None), f"missing {needle}")
    # PM_REPLY_REFUSED missing: nothing accepted, so the companion stays in the grader's counts.
    r = account(_replace(ch, "PM_REPLY_REFUSED", None))
    assert not r["lines"] and not r["problems"] and r["report"].startswith("unexercised"), r
    # Extra refusals and extra lines.
    bad(ch + ["USER_LOG tid=3 msg=PM_REPLY_REFUSED opcode=12 err=WrongObject"], "extra PM refusal")
    k = _at(ch, "PM_REPLY_REFUSED")
    bad(ch[:k] + [f"USER_LOG tid=3 msg=USER_RT_REPLY_SETTLED {COMPANION}"] + ch[k:],
        "extra companion inside the chain")
    bad(ch + [ch[_at(ch, "IPC_REPLY_TIMEOUT_COMPLETION_COMMITTED")]], "second Timeout commit")
    bad(ch + [ch[_at(ch, "PRE_LOCK")]], "second pre-lock refusal")
    bad(ch + ["IPCREPLY_DIRECT_TERMINAL_CLAIM record_index=0 record_generation=1 replier_tid=3 "
              "terminal=Reply resolution=commit"], "a terminal claim of the record")
    pre = ch[_at(ch, "PRE_LOCK")]
    for kk in ("reply_copies=0", "caller_wakes=0", "mutations=0"):
        bad(_replace(ch, "PRE_LOCK", pre.replace(kk, kk[:-1] + "1")), f"nonzero {kk}")
    bad(_replace(ch, "PM_REPLY_REFUSED", "USER_LOG tid=3 msg=PM_REPLY_REFUSED opcode=13 err=WrongObject"),
        "another opcode")
    bad(_replace(ch, "PRE_LOCK", pre.replace("replier_tid=3", "replier_tid=9")), "refused by another replier")
    to = ch[_at(ch, "IPC_REPLY_TIMEOUT_COMPLETION_COMMITTED")]
    bad(_replace(ch, "IPC_REPLY_TIMEOUT_COMPLETION_COMMITTED", to.replace("caller_tid=2", "caller_tid=8")),
        "timed out for another caller")
    bad(_replace(ch, "USER_RT_REPLY_SETTLED",
                 "USER_LOG tid=3 msg=USER_RT_REPLY_SETTLED attempts=2 ok=0 err=Some(WrongObject)"),
        "companion of another form")
    # A TID of 3 and WrongObject lines alone prove nothing.
    bad(["USER_LOG tid=3 msg=USER_RT_REPLY_SETTLED " + COMPANION,
         "USER_LOG tid=3 msg=PM_REPLY_REFUSED opcode=12 err=WrongObject"], "tid 3 and WrongObject alone")
    # The record evidence, on the quiet chain: every identity field missing or malformed in turn,
    # a tracked record of another caller, index or generation, a second tracked line, and every
    # competing or duplicate terminal event, wherever it is printed.
    q = ["KCONSOLE_MODE mode=quiet prb_slots=4096"] + _chain(quiet=True)
    tr = q[_at(q, TRACKED)]
    for f in ("caller_tid=2", "record_index=0", "record_generation=1"):
        bad(_replace(q, TRACKED, tr.replace(" " + f, "")), f"tracked line without {f}")
        bad(_replace(q, TRACKED, tr.replace(f, f + "x")), f"tracked line with malformed {f}")
        bad(_replace(q, TRACKED, tr.replace(f, f.split("=")[0] + "=")), f"tracked line with empty {f}")
    for f, other in (("caller_tid=2", "caller_tid=7"), ("record_index=0", "record_index=1"),
                     ("record_generation=1", "record_generation=2")):
        bad(_replace(q, TRACKED, tr.replace(f, other)), f"tracked {other}")
    bad(q + [tr.replace("record_index=0", "record_index=4")], "a second tracked line")
    cl = q[_at(q, "phase=claim")]
    for f in ("record_index=0", "record_generation=1"):
        bad(_replace(q, "phase=claim", cl.replace(" " + f, "")), f"terminal line without {f}")
        bad(_replace(q, "phase=claim", cl.replace(f, f.replace("=", "=-"))), f"terminal line malformed {f}")
    bad(_replace(q, "phase=claim", cl.replace("record_generation=1", "record_generation=2")),
        "terminal line for another generation")
    bad(_replace(q, "phase=claim", cl.replace("claimant=Timeout", "claimant=Bogus")), "unknown claimant")
    bad(_replace(q, "phase=claim", cl.replace("result=won", "result=maybe")), "unknown result")
    for claimant in CLAIMANTS:
        for phase, results in PHASES.items():
            for result in results:
                ev = _terminal(0, 1, claimant, phase, result)
                bad(q + [ev], f"late {claimant} {phase} {result}")
                bad(q[:_at(q, TRACKED) + 1] + [ev] + q[_at(q, TRACKED) + 1:],
                    f"early {claimant} {phase} {result}")
    # The commit printed before its claim.
    a, b = _at(q, "phase=claim"), _at(q, "phase=commit")
    swapped = list(q)
    swapped[a], swapped[b] = swapped[b], swapped[a]
    bad(swapped, "commit before claim")
    # Without a refusal, a malformed, stray or incoherent line is still a problem.
    for lines, why in (([tr, _terminal(0, 1, "Reply", "claim", "won"), _terminal(0, 1, "Reply", "commit", "ok"),
                         _terminal(0, 1, "Timeout", "commit", "ok")], "no refusal, a second commit"),
                       ([tr.replace(" record_generation=1", "")], "no refusal, missing generation"),
                       ([cl], "no refusal, terminal line with no tracked record"),
                       ([tr, tr], "no refusal, two tracked lines"),
                       ([tr, _terminal(0, 1, "Reply", "claim", "won")], "no refusal, a claim never ended"),
                       ([tr, _terminal(0, 1, "Reply", "claim", "won"), _terminal(0, 1, "Reply", "commit", "refused")],
                        "no refusal, a refused commit")):
        r = account(lines)
        assert r["problems"] and not r["lines"], (why, r)
    for why, (lines, ok) in variants().items():
        r = account(lines)
        assert (not r["problems"]) == ok and bool(r["lines"]) == ok, (why, r)
    print("pm-late-reply self-test ok")


def replay(path):
    """A saved boot log: no problem; one with an accepted chain also fails each quiet-mode
    mutation of its record evidence. Prints where the evidence falls relative to the benchmark
    brackets (`VP1_PHASE_BEGIN`/`VP1_PHASE_END`) and the console lines inside them."""
    with open(path, errors="replace") as fh:
        lines = fh.read().splitlines()
    r = account(lines)
    assert not r["problems"], (path, r["problems"])
    ev_lines = [i for i, l in enumerate(lines) if TRACKED in l or TERMINAL in l]
    for i in sorted(set(ev_lines) | set(r["lines"])):
        print(f"  evidence line {i + 1}: {lines[i][:160]}")
    begins = [i for i, l in enumerate(lines) if "VP1_PHASE_BEGIN" in l]
    ends = [i for i, l in enumerate(lines) if "VP1_PHASE_END" in l]
    if begins and ends:
        lo, hi = min(begins), max(ends)
        inside = [i for i in sorted(set(ev_lines) | set(r["lines"])) if lo < i < hi]
        window = sum(1 for b, e in zip(sorted(begins), sorted(ends)) for _ in range(b + 1, e))
        print(f"  brackets: first VP1_PHASE_BEGIN line {lo + 1}, last VP1_PHASE_END line {hi + 1}; "
              f"evidence lines inside them: {len(inside)}; console lines inside phase brackets: {window}")
    print(f"{path}: {r['report']}")
    if not r["lines"]:
        return
    t = r["tracked"]
    tr = _at(lines, TRACKED)
    cl = next(i for i, l in enumerate(lines) if TERMINAL in l and "phase=claim" in l)
    muts = {
        "tracked line without its generation": _replace(lines, TRACKED, lines[tr].replace(
            f" record_generation={t[2]}", "")),
        "tracked line with a malformed index": _replace(lines, TRACKED, lines[tr].replace(
            f"record_index={t[1]}", f"record_index={t[1]}x")),
        "tracked line naming a wrong generation": _replace(lines, TRACKED, lines[tr].replace(
            f"record_generation={t[2]}", f"record_generation={int(t[2]) + 1}")),
        "no tracked line": _replace(lines, TRACKED, None),
        "a competing claim, printed last": lines + [_terminal(t[1], t[2], "Reply", "claim", "lost")],
        "a duplicate commit, printed last": lines + [_terminal(t[1], t[2], "Timeout", "commit", "ok")],
        "the claim without its generation": lines[:cl] + [lines[cl].replace(
            f" record_generation={t[2]}", "")] + lines[cl + 1:],
    }
    for why, m in muts.items():
        mr = account(m)
        assert mr["problems"] and not mr["lines"], (path, why, mr)
        print(f"  control `{why}`: PM_LATE {mr['problems'][0][:140]}")


if __name__ == "__main__":
    if sys.argv[1:2] == ["--self-test"]:
        self_test()
        for path in sys.argv[2:]:
            replay(path)
    else:
        sys.exit("usage: pm-late-reply.py --self-test [LOG...]")
