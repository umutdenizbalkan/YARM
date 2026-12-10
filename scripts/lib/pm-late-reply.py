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
A PM_REPLY_REFUSED with any link missing, a second one, a second P companion inside the chain, a
refusal of another generation at the same index, or copies/wakes/mutations other than zero is a
problem the grader reports (rule PM_LATE). With no PM_REPLY_REFUSED nothing is accepted, so any
PM companion line stays in the grader's own counts and fails them: a TID or a WrongObject alone
proves nothing.

API: account(lines) -> dict(lines=set of the accepted chain's line indices to excuse,
record=(R, G) or None, supervisor=S, pm=P, problems=[...], report="..."). `--self-test` runs the
cases below.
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


def account(lines):
    res = dict(lines=set(), record=None, supervisor=None, pm=None, problems=[], report="none")
    prob = res["problems"].append
    user = []
    for i, l in enumerate(lines):
        m = USER.search(l)
        if m:
            user.append((i, m.group(1), m.group(2), m.group(3).strip(), _kv(m.group(3))))
    refused = [u for u in user if u[2] == "PM_REPLY_REFUSED"]
    if not refused:
        return res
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
    res.update(lines={comp[0][0], ri, ki}, record=rec,
               report=f"record={rec[0]}/{rec[1]} supervisor={s} pm={p}")
    return res


# ── self-test ──────────────────────────────────────────────────────────────────────────────

def _chain(r="0", g="1", s="2", p="3"):
    """A complete chain, as qual-2d's riscv64 W_fd boot logged it (other lines in between)."""
    return [
        f"USER_LOG tid={s} msg=SUPERVISOR_LIFECYCLE_QUERY tid={s}",
        f"IPCCALL_QUEUED_SPLIT_OK tid={s} endpoint=0 endpoint_generation=1 reply_cap=4295032837 "
        f"record_index={r} record_generation={g} len=10 result=ok",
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


def variants(r="60", g="7", s="2", p="3"):
    """The cases every grader using this check runs on its own synthetic boot: name -> (lines,
    whether the boot must still pass with them added)."""
    c = _chain(r, g, s, p)
    wrong = list(c)
    wrong[7] = _chain(r, str(int(g) + 1), s, p)[7]
    refusal = f"USER_LOG tid={p} msg=PM_REPLY_REFUSED opcode=12 err=WrongObject"
    return {
        "a complete chain": (c, True),
        "a wrong generation at the same index": (wrong, False),
        "a missing link (no Timeout commit)": (c[:2] + c[3:], False),
        "an extra refusal": (c + [refusal], False),
        "a PM TID and WrongObject lines alone": ([f"USER_LOG tid={p} msg=USER_RT_REPLY_SETTLED {COMPANION}",
                                                 refusal], False),
    }


def self_test():
    clean =["boot", "USER_LOG tid=2 msg=SUPERVISOR_LIFECYCLE_QUERY tid=2",
             "USER_LOG tid=2 msg=SUPERVISOR_LIFECYCLE_FOUND tid=2 image_id=1 restart_supported=0",
             "IPCREPLY_DIRECT_TERMINAL_CLAIM record_index=0 record_generation=1 replier_tid=3 terminal=Reply "
             "resolution=commit"]
    r = account(clean)
    assert (r["lines"], r["problems"], r["record"]) == (set(), [], None), r
    full = ["boot"] + _chain() + ["end"]
    r = account(full)
    assert not r["problems"] and r["record"] == ("0", "1") and len(r["lines"]) == 3, r
    assert {full[i].split(" msg=")[-1].split(" ")[0] if "msg=" in full[i] else full[i].split(" ")[0]
            for i in r["lines"]} == {"USER_RT_REPLY_SETTLED", "PM_REPLY_REFUSED", "IPCREPLY_DIRECT_REFUSED_PRE_LOCK"}
    # Another port, other TIDs and record: the rule names no TID.
    r = account(_chain(r="5", g="9", s="7", p="4"))
    assert not r["problems"] and (r["record"], r["supervisor"], r["pm"]) == (("5", "9"), "7", "4"), r
    # Kernel lines from the other CPU printed in the other order; the supervisor's timeout first.
    c = _chain()
    c[2], c[7] = c[7], c[2]
    c.insert(4, c.pop())
    r = account(c)
    assert not r["problems"] and r["record"] == ("0", "1"), r

    def bad(lines, why):
        r = account(lines)
        assert r["problems"] and not r["lines"], (why, r)

    def edit(i, new):
        c = _chain()
        if new is None:
            c.pop(i)
        else:
            c[i] = new
        return c

    # A wrong generation at the same index (refusal of 0/2; the timeout committed 0/1).
    bad(edit(7, _chain(g="2")[7]), "wrong generation")
    # Each missing link.
    for i, what in ((0, "supervisor query"), (12, "supervisor timeout"), (2, "Timeout commit"),
                    (7, "kernel refusal"), (4, "PM received the query"), (6, "PM query reply"),
                    (10, "PM companion")):
        bad(edit(i, None), f"missing {what}")
    # PM_REPLY_REFUSED missing: nothing accepted, so the companion stays in the grader's counts.
    r = account(edit(11, None))
    assert not r["lines"] and not r["problems"], r
    # Extra refusals and extra lines.
    bad(_chain() + ["USER_LOG tid=3 msg=PM_REPLY_REFUSED opcode=12 err=WrongObject"], "extra PM refusal")
    bad(_chain()[:11] + [f"USER_LOG tid=3 msg=USER_RT_REPLY_SETTLED {COMPANION}"] + _chain()[11:],
        "extra companion inside the chain")
    bad(_chain() + [_chain()[2]], "second Timeout commit")
    bad(_chain() + [_chain()[7]], "second pre-lock refusal")
    bad(_chain() + ["IPCREPLY_DIRECT_TERMINAL_CLAIM record_index=0 record_generation=1 replier_tid=3 "
                    "terminal=Reply resolution=commit"], "a terminal claim of the record")
    for k in ("reply_copies=0", "caller_wakes=0", "mutations=0"):
        bad(edit(7, _chain()[7].replace(k, k[:-1] + "1")), f"nonzero {k}")
    bad(edit(11, "USER_LOG tid=3 msg=PM_REPLY_REFUSED opcode=13 err=WrongObject"), "another opcode")
    bad(edit(7, _chain()[7].replace("replier_tid=3", "replier_tid=9")), "refused by another replier")
    bad(edit(2, _chain()[2].replace("caller_tid=2", "caller_tid=8")), "timed out for another caller")
    bad(edit(10, f"USER_LOG tid=3 msg=USER_RT_REPLY_SETTLED attempts=2 ok=0 err=Some(WrongObject)"),
        "companion of another form")
    # A TID of 3 and WrongObject lines alone prove nothing.
    bad(["USER_LOG tid=3 msg=USER_RT_REPLY_SETTLED " + COMPANION,
         "USER_LOG tid=3 msg=PM_REPLY_REFUSED opcode=12 err=WrongObject"], "tid 3 and WrongObject alone")
    for why, (lines, ok) in variants().items():
        r = account(lines)
        assert (bool(r["lines"]), not r["problems"]) == (ok, ok), (why, r)
    print("pm-late-reply self-test ok")


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        self_test()
    else:
        sys.exit("usage: pm-late-reply.py --self-test")
