#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Grade a boot of the VM-COPYOUT3 witness: deliveries into a receiver that sleeps.

Usage: grade-vm-copyout3-witness.py [--arch A] [--smp N] [--core-rc N] [--rows 9|8] LOG | --excerpt LOG
       | --self-test

--rows 8 grades a boot from before VM-COPYOUT3A, which had no last row and did not name the wait in its wake.

  CORE     the architecture's own core smoke passed on the same boot
  FIELDS   no line gives one field twice
  SETUP    init, its second thread S on CPU 1, the backend, and the memory of VM-SHARED2's set-up
  DONE     the one case, the clean-up and VS2_DONE each once and ok, and no line of a failed helper
  RETURN   seven forks, each returning a child of its own once, and no other
  CHILD    each child is born without excluded memory and with init's ordinary pages as they were
  PARK     nine receives that sleep, and one delivery into each by another thread. For each wait:
             its waiter record is published; the kernel half finds the thread asleep in it, on no
             CPU, before the fork and after it, with the two pages private, then copy-on-write in the
             same frames (the writable control has no fork); the delivery names that thread, address
             space, wait and endpoint, its sender and CPU, and exactly the two ranges it wrote; both
             pages were copied by it, once each, from the shared frames to the ones that are there
             after; the production route says which one it was; and the one call returns after that,
             with the exact registers, metadata words, payload and capability. The form that saved
             nothing is told to receive again, untouched, and has the message from the queue. So is the
             receiver whose process has no free capability slot for the grant that is sent to it: the
             delivery is refused for that reason and no other, and its next receive has the grant. In
             both rows one wake, for exactly this wait, comes after the message is in the queue
             The kernel's own lines name the same things: the park that succeeded; one endpoint and
             generation for all eight; the capability that was made and the one in the metadata; the
             reply record that the sleeping caller waits for and the one that was answered; the
             place in the queue that the message got and the one it was taken from
  TEARDOWN every child's address space goes when it is reaped, and its capabilities with it
  INJECTED the refused probes of excluded memory are the ones the children owe
  LEDGER   at the end no excluded object, envelope or transfer is left, and no page or object that
           is not one of the private copies init still maps

NR 1 delivers plain messages and capabilities itself. NR 6 and NR 7 here take their direct routes.
The caller in the reply row sent its request with NR 6 before, and sleeps in an NR 2 of its own.
Not in this witness: NR 7 or NR 6 by the queue into a sleeping receiver, a timeout that meets a
delivery, and a CPU that does not answer. The hosted tests force those.
"""
import argparse
import re
import sys
from pathlib import Path

PAGE, CLK = 4096, 0x3A680000
RING, X1, X2 = 0x3A000000, 0x3A101000, 0x3A103000
SHARED, PRIVATE = ("0", "1"), ("1", "0")  # writable, copy-on-write
META, PAY, PAY_LEN, RCV_OP, NO_CAP = CLK + 256, CLK + PAGE - 16, 66, 0x5630, 2**64 - 1
# label, number, metadata, forked, who sends, with what length, by which route.
# IPC_SEND: NR 1, delivered by the sender itself. QUEUED: the message waits, the receiver is told to
# receive again. DIRECT_CALL and DIRECT_REPLY: NR 6 and NR 7 on their direct routes.
PARK_ROWS = [("writable", 2, 1, 0, "init", 66, "IPC_SEND"), ("plain", 2, 1, 1, "init", 66, "IPC_SEND"),
             ("grant", 2, 1, 1, "init", 64, "IPC_SEND_CAP"), ("timed", 5, 1, 1, "child", 66, "IPC_SEND"),
             ("legacy", 5, 0, 1, "init", 66, "IPC_SEND"), ("again", 2, 0, 1, "init", 66, "QUEUED"),
             ("call", 2, 1, 1, "init", 64, "DIRECT_CALL"), ("reply", 2, 1, 1, "sibling", 64, "DIRECT_REPLY"),
             ("full", 2, 1, 0, "init", 64, "QUEUED")]
OLD_ROWS = len(PARK_ROWS) - 1
CHILD_FORKS = ["PARK_" + row[0] for row in PARK_ROWS if row[3] and row[0] != "reply"]
ROUTES = {"IPC_SEND_BOUNDARY_WAKE_OK": "IPC_SEND", "IPC_SEND_CAP_BOUNDARY_WAKE_OK": "IPC_SEND_CAP",
          "IPCCALL_DIRECT_SPLIT_OK": "DIRECT_CALL", "IPC_REPLY_DIRECT_AUTHORITY_RECLAIMED": "DIRECT_REPLY"}
# The production lines that name what a route did, and to whom. They too count only inside the case.
BOUND = ("IPC_RECV_BLOCK_SPLIT_DONE", "IPC_SEND_CAP_BOUNDARY_MATERIALIZE_OK", "IPC_REPLY_TERMINAL_ARMED_SPLIT",
         "IPC_EP_ENQ", "IPC_RECV_QUEUED_DELIVERED", "PARKED_DELIVERY_REFUSED", "SCHED_WAKE")
BAD = ("VS2_UNEXPECTED", "VS2_HEAR_FAIL", "VS2_SEND_FAIL", "VS2_OBJECT_FAIL", "VS2_BACKEND_BAD",
       "VS2_BACKEND_RECV_FAIL", "VS2_CHILD_MUTE", "VS2_TOUCH_SURVIVED", "VS2_COMMAND_UNKNOWN",
       "VS2_PROVISION_FAIL", "VS2_CLOCK_FAIL")
# Two logs can share a line under SMP: a marker is a record only at the start of one, or after the
# user runtime's prefix.
RECORD = re.compile(r"^(?:USER_LOG tid=(\d+) msg=)?((?:VS2|VM_COW|REAP_GRANT_REFS_REFUSED|PAGE_FAULT_UNHANDLED|"
                    r"FUTEX_WAIT_SPLIT_DONE|IPC_RECV_USER_COMMIT_REFUSED|" + "|".join([*ROUTES, *BOUND]) + r")\w*)(?: |$)(.*)$")


class Rec(dict):
    def __getattr__(self, key):
        return self.get(key, "?")


def records(text):
    out, parking = [], False
    for n, line in enumerate(text.splitlines()):
        m = RECORD.match(line.strip())
        if not m:
            continue
        # The routes' own lines come throughout a boot. Those of the case count.
        parking = parking and m.group(2) != "VS2_PARK_END" or m.group(2) == "VS2_PARK_BEGIN"
        if m.group(2) in (*ROUTES, *BOUND) and not parking:
            continue
        if m.group(2) == "FUTEX_WAIT_SPLIT_DONE" and "err=UserMemoryFault" not in line:
            continue
        fields = re.findall(r"(\w+)=(\S+)", m.group(3))
        names = [k for k, _ in fields]
        r = Rec(fields)
        r.update(_n=n, _twice=sorted({k for k in names if names.count(k) > 1}), _tid=m.group(1),
                 _name=m.group(2), _line=line.strip())
        out.append(r)
    return out


def grade(text, core_rc, smp=2, rows=len(PARK_ROWS)):
    fails = []
    recs = records(text)

    def need(rule, ok, why):
        if not ok:
            fails.append((rule, why))
        return ok

    def get(name, **kw):
        return [r for r in recs if r._name == name and all(r.get(k) == str(v) for k, v in kw.items())]

    def one(rule, name, **kw):
        got = get(name, **kw)
        need(rule, len(got) == 1, f"{name} {kw}: {len(got)} lines, not 1")
        return got[0] if len(got) == 1 else Rec(_n=-1, _line=f"(no {name})")

    def holds(rule, rec, **kw):
        for k, v in kw.items():
            need(rule, rec.get(k) == str(v), f"{k}={rec.get(k)}, not {v}: {rec._line[:200]}")

    def num(rec, key):
        try:
            return int(rec.get(key), 0)
        except (TypeError, ValueError):
            return -(10**30)

    need("CORE", core_rc == 0, f"core smoke rc={core_rc}")
    for r in recs:
        need("FIELDS", not r._twice, f"{r._twice} twice: {r._line[:200]}")

    # SETUP
    setup = one("SETUP", "VS2_SETUP")
    holds("SETUP", setup, ok=1)
    for tid in (setup.b, setup.s):
        holds("SETUP", one("SETUP", "VS2_PLACE", tid=tid), parent=1, want=1, home=1)
    zero = one("SETUP", "VS2_LEDGER", tag=0)
    holds("SETUP", zero, excluded=0, envelopes=0, transfers=0)
    base = [r for r in get("VS2_OBJECT", tag=1) if r.excluded == "1"]
    need("SETUP", sorted(num(r, "pages") for r in base) == [1, 2, 2], "ring, X1 and X2")

    # DONE
    holds("DONE", one("DONE", "VS2_CASE"), case="PARK", ok=1)
    holds("DONE", one("DONE", "VS2_DONE"), ok=1, failed=0)
    holds("DONE", one("DONE", "VS2_CLEAN"), unregistered=1, backend_exited=1, backend_reaped=1, released=1)
    holds("DONE", one("DONE", "VS2_BACKEND_EXIT"), given_back=1)
    for r in recs:
        need("DONE", r._name not in BAD, r._line[:200])

    # RETURN, CHILD
    child = {why: one("RETURN", "VS2_FORK", why=why) for why in CHILD_FORKS}
    child["PARK_reply"] = one("RETURN", "VS2_PARK_FORK")  # by S, while init sleeps
    for why, f in child.items():
        if why != "PARK_reply":
            holds("RETURN", f, epoch=2)
        need("RETURN", num(f, "child") >= 10000, f"a child's TID: {f._line}")
        b = one("CHILD", "VS2_BORN", why=why)
        holds("CHILD", b, tid=f.child, holes="fffff", o1_differs=-1, o2_differs=-1, ok=1)
        need("CHILD", b.o1 in ("1", "2"), "the probe tells mapped memory from a hole")
    need("RETURN", len(get("VS2_FORK")) == len(CHILD_FORKS), "no other fork line")
    need("RETURN", len({f.child for f in child.values()}) == len(child), "one TID per child")
    child = {why: f.child for why, f in child.items()}

    # PARK
    park_case(need, holds, one, get, num, setup.s, child, recs, PARK_ROWS[:rows])

    # TEARDOWN
    gone = get("VS2_TEARDOWN")
    need("TEARDOWN", sorted(r.cnode for r in gone) == sorted([*child.values(), setup.b]),
         f"spaces {[r.cnode for r in gone]}")
    for r in gone:
        holds("TEARDOWN", r, wrong=0, returned=r.memory)
    need("TEARDOWN", not get("REAP_GRANT_REFS_REFUSED"), "a teardown gave up a reference it did not have")

    # INJECTED: five addresses at every birth.
    probed = sorted((r.tid, num(r, "addr")) for r in get("FUTEX_WAIT_SPLIT_DONE", err="UserMemoryFault"))
    owed = sorted((t, a) for t in child.values() for a in (RING, X1, X1 + PAGE, X2, X2 + PAGE))
    need("INJECTED", probed == owed, f"{len(probed)} refused probes, not the {len(owed)} owed")
    need("INJECTED", not get("PAGE_FAULT_UNHANDLED"), "an unhandled fault")

    # LEDGER
    end = one("LEDGER", "VS2_LEDGER", tag=10)
    holds("LEDGER", end, excluded=0, envelopes=0, transfers=zero.transfers, unmatched=0,
          tasks=num(zero, "tasks") - 1, cnodes=num(zero, "cnodes") - 1)
    copies = {r.new_pa for r in get("VM_COW_SPLIT_COMMITTED") + get("VS2_PARK_COPY", outcome="committed")
              + get("VS2_RECV_COPY", outcome="committed") if r._n > zero._n}
    left = get("VS2_OBJECT", tag=10)
    for r in left:
        holds("LEDGER", r, excluded=0, pages=1, pins=0)
        need("LEDGER", r.phys in copies, f"not a copy-on-write page: {r._line}")
    need("LEDGER", num(end, "objects") - len(left) <= num(zero, "objects"), "an object unaccounted for")
    return fails


def park_case(need, holds, one, get, num, s, child, recs, rows):
    """VM-COPYOUT3: nine receives that sleep, seven of them while a fork takes their two pages, each
    then given its message by another thread. The kernel half says that the thread slept in this one
    wait, on no CPU, before the fork and after it; who delivered into which wait, and where; and what
    became of the pages. The receiver says what its one call returned."""
    rule = "PARK"
    begin, end = one(rule, "VS2_PARK_BEGIN"), one(rule, "VS2_PARK_END")
    cases = get("VS2_PARK_CASE")
    if not need(rule, [r.label for r in cases] == [row[0] for row in rows],
                f"cases {[r.label for r in cases]}"):
        return
    need(rule, not get("IPC_RECV_USER_COMMIT_REFUSED"), "a receive was refused with its message in the queue")
    need(rule, begin._n < cases[0]._n and cases[-1]._n < end._n, "the case is not between its ends")
    holds(rule, end, good=len(rows), released=1)
    waits, low, places = set(), begin._n, set()
    for (label, _nr, v2, forked, sender, length, route), case in zip(rows, cases):
        def inside(name, **kw):
            return [r for r in get(name, **kw) if low < r._n < case._n]

        def only(name, **kw):
            got = inside(name, **kw)
            need(rule, len(got) == 1, f"{label}: {name} {kw}: {len(got)} lines, not 1")
            return got[0] if len(got) == 1 else Rec(_n=-1, _line=f"(no {name} {kw})")

        def pages(rec, key):
            got = [tuple(p.split("/")) for p in rec.get(key, "").split(",")]
            whole = len(got) == 2 and all(re.fullmatch(r"[01]/[01]/[0-9a-f]+", "/".join(p)) for p in got)
            need(rule, whole, f"{label}: malformed {key}: {rec._line[:200]}")
            return got if whole else [("?", "?", "0"), ("?", "?", "1")]

        kid = child.get("PARK_" + label, "0") if forked else "0"
        reply = route == "DIRECT_REPLY"
        sleeper, who = ("1", "init") if reply else (s, "sibling")
        by, cpu = {"init": ("1", 0), "child": (kid, 0), "sibling": (s, 1)}[sender]
        holds(rule, case, child=kid, ready=1, sent=1, mine=1, granted=1, around=-1, child_kept=-1, empty=1,
              reaped=1, ok=1)

        # It sleeps, in a wait of its own, on no CPU; and so it does after the fork.
        parked = only("VS2_PARKED")
        wait = dict(tid=sleeper, asid=parked.asid, wait_gen=parked.wait_gen)
        holds(rule, parked, tid=sleeper)
        need(rule, num(parked, "wait_gen") > 0 and (sleeper, parked.wait_gen) not in waits,
             f"{label}: the wait is not a new one: {parked._line[:160]}")
        waits.add((sleeper, parked.wait_gen))
        # The park itself says that it succeeded, for this wait. One endpoint serves the whole case.
        done = only("IPC_RECV_BLOCK_SPLIT_DONE", tid=sleeper, wait_gen=parked.wait_gen)
        holds(rule, done, result="blocked", endpoint=parked.endpoint.split("/")[0])
        places.add(parked.endpoint)
        first, second = only("VS2_ASLEEP", tag=1), only("VS2_ASLEEP", tag=2)
        for r in (first, second):
            holds(rule, r, seen_by_cpu=1 if reply else 0, **wait)
        order = [parked, first, second]
        if forked:
            fork = only("VS2_PARK_FORK") if reply else only("VS2_FORK", why="PARK_" + label)
            holds(rule, fork, child=kid)
            order[2:2] = [fork]
        mine, shared = pages(first, "pages"), pages(second, "pages")
        need(rule, [p[:2] for p in mine] == [PRIVATE] * 2, f"{label}: not its own before the fork: {mine}")
        need(rule, [p[:2] for p in shared] == [SHARED if forked else PRIVATE] * 2
             and [p[2] for p in mine] == [p[2] for p in shared], f"{label}: {mine} became {shared} while it slept")

        # The delivery, and what the route says of itself.
        # Those that name the sleeper as the receiver; init receives other things too, after its one.
        named = [r for r in recs if r._name in ROUTES and low < r._n < case._n
                 and sleeper in (r.waiter_tid, r.server_tid, r.caller_tid if ROUTES[r._name] == "DIRECT_REPLY" else "?")]
        told = [ROUTES[r._name] for r in named if not reply or r.replier_tid == s]
        need(rule, told == ([] if route == "QUEUED" else [route]), f"{label}: routes {told}, not {route}")
        calls, metas = inside("VS2_PARK_CALL"), inside("VS2_PARK_META")
        turns = 2 if route == "QUEUED" else 1
        if not need(rule, [(r.label, r.who, r.turn, r._tid) for r in calls]
                    == [(r.label, r.who, r.turn, r._tid) for r in metas]
                    == [(label, who, str(t + 1), sleeper) for t in range(turns)],
                    f"{label}: {[r._line[:90] for r in calls + metas]}"):
            low = case._n
            continue
        call, meta = calls[-1], metas[-1]
        stored, state = inside("VS2_PARK_STORED"), inside("VS2_PARK_PAGES")
        if route == "QUEUED":
            need(rule, not stored and not state and not inside("VS2_PARK_COPY"), f"{label}: it was delivered to")
            told_again = calls[0]
            holds(rule, told_again, memory=0, around=-1)
            need(rule, "7" in (told_again.err, told_again.ret.split("/")[0]), f"{label}: {told_again._line[:200]}")
            order += [told_again]
        elif need(rule, len(stored) == len(state) == 1, f"{label}: {len(stored)} deliveries, not 1"):
            stored, state = stored[0], state[0]
            holds(rule, stored, by=by, cpu=cpu, endpoint=parked.endpoint.split("/")[0], payload=f"{PAY:#x}+{length}",
                  meta=f"{META:#x}+40" if v2 else "0x0+0", **wait)
            holds(rule, state, tid=sleeper, wait_gen=parked.wait_gen)
            was, now = pages(state, "before"), pages(state, "after")
            need(rule, was == shared, f"{label}: {shared} asleep, {was} at the delivery")
            made = [(c.tid, c.cpu, c.asid, c.va, c.outcome, c.old_pa, c.new_pa) for c in inside("VS2_PARK_COPY")]
            want = [(sleeper, str(cpu), parked.asid, hex(CLK + n * PAGE), "committed", "0x" + was[n][2],
                     "0x" + now[n][2]) for n in (0, 1)] if forked else []
            need(rule, made == want, f"{label}: the copies were {made}, not {want}")
            need(rule, [p[:2] for p in now] == [PRIVATE] * 2 and all((a[2] != b[2]) == bool(forked) for a, b in zip(was, now)),
                 f"{label}: {was} became {now}")
            times = [num(call, "t0"), num(parked, "at_ns"), num(first, "at_ns"), num(second, "at_ns"),
                     num(state, "begin_ns"), num(state, "end_ns"), num(call, "t1")]
            need(rule, times[0] > 0 and times == sorted(times), f"{label}: the times are {times}")
            order += inside("VS2_PARK_COPY") + [stored, state]
        order += [call, meta]
        need(rule, parked._n < done._n < call._n, f"{label}: out of order: {done._line[:110]}")
        for a, b in zip(order, order[1:]):
            need(rule, 0 <= a._n < b._n, f"{label}: out of order: {a._line[:110]} -- {b._line[:110]}")

        # What the one call returned.
        holds(rule, call, err=0, memory=1, around=-1)
        words = [int(w, 16) for w in meta.words.split("/")] if re.fullmatch(r"[0-9a-f]+(/[0-9a-f]+){4}", meta.words) else [-1] * 5
        cap = {"IPC_SEND_CAP": words[2], "DIRECT_CALL": words[2], "DIRECT_REPLY": 0}.get(route, NO_CAP)
        granted = label == "full"  # from the queue, by the receiver's own second call
        cap = words[2] if granted else cap
        # What the route says it made, answered or queued is what the receiver was given.
        for r in named:
            need(rule, r.get("result", "ok") == "ok", f"{label}: the route did not succeed: {r._line[:200]}")
        if route == "IPC_SEND_CAP":
            made = only("IPC_SEND_CAP_BOUNDARY_MATERIALIZE_OK", waiter_tid=sleeper)
            need(rule, num(made, "local_cap") == cap, f"{label}: made {made.local_cap}, received {cap}")
            if stored:
                need(rule, stored._n < made._n, f"{label}: out of order: {made._line[:110]}")
        elif route == "DIRECT_CALL" and len(named) == 1:
            need(rule, num(named[0], "server_reply_cap") == cap,
                 f"{label}: made reply capability {named[0].server_reply_cap}, received {cap}")
            need(rule, f"{named[0].endpoint}/{named[0].endpoint_generation}" == parked.endpoint
                 and named[0].caller_tid == by, f"{label}: another call: {named[0]._line[:200]}")
        elif reply:
            armed = only("IPC_REPLY_TERMINAL_ARMED_SPLIT", caller_tid=sleeper, blocked_recv_generation=parked.wait_gen)
            holds(rule, armed, caller_asid=parked.asid, replier_tid=s, result="ok")
            for r in (r for r in named if r.replier_tid == s):
                need(rule, (r.record_index, r.record_generation) == (armed.record_index, armed.record_generation),
                     f"{label}: record {armed.record_index}/{armed.record_generation} waits, "
                     f"{r.record_index}/{r.record_generation} was answered")
                need(rule, r.replier_ok == r.caller_ok == "1", f"{label}: a capability was left: {r._line[:200]}")
                need(rule, armed._n < r._n < call._n, f"{label}: out of order: {r._line[:110]}")
        elif route == "QUEUED":
            put = [r for r in inside("IPC_EP_ENQ", sender=by) if r.q.rpartition("/")[0] == parked.endpoint]
            taken = inside("IPC_RECV_QUEUED_DELIVERED", tid=sleeper)
            need(rule, len(put) == len(taken) == 1 and put[0].q == taken[0].q,
                 f"{label}: queued at {[r.q for r in put]}, taken from {[r.q for r in taken]}")
            if len(put) == len(taken) == 1:
                need(rule, second._n < put[0]._n < calls[0]._n < taken[0]._n < call._n,
                     f"{label}: out of order: {put[0]._line[:110]} -- {taken[0]._line[:110]}")
                if len(rows) > OLD_ROWS:
                    woke = only("SCHED_WAKE", tid=sleeper, undelivered_recv_v2=1)
                    holds(rule, woke, endpoint=parked.endpoint.split("/")[0], wait_gen=parked.wait_gen)
                    need(rule, put[0]._n < woke._n < calls[0]._n, f"{label}: out of order: {woke._line[:110]}")
            refused = inside("PARKED_DELIVERY_REFUSED", waiter_tid=sleeper)
            if label == "full":
                need(rule, [(r.endpoint, r.wait_gen, r.why) for r in refused]
                     == [(parked.endpoint.split("/")[0], parked.wait_gen, "NotReady(CapabilityFull)")],
                     f"{label}: refused {[r._line[:200] for r in refused]}")
                full = only("VS2_PARK_FULL")
                holds(rule, full, told=1, room=1)
                need(rule, refused and second._n < refused[0]._n < put[0]._n if put else False,
                     f"{label}: refused before the message was queued")
                need(rule, calls[0]._n < full._n < calls[1]._n, f"{label}: no room before the second receive")
            else:
                need(rule, not refused, f"{label}: a delivery was tried")
        kind = 2 if granted else {"IPC_SEND_CAP": 2, "DIRECT_CALL": 1}.get(route, 0)
        opcode = RCV_OP | 1 << 16 if granted else RCV_OP if route in ("IPC_SEND_CAP", "DIRECT_CALL") else 0
        owes = [int(granted), length << 32 | opcode, cap, kind, num({"init": Rec(t="1"), "child": Rec(t=kid), "sibling": Rec(t=s)}[sender], "t")]
        need(rule, words == (owes if v2 else [0] * 5) and (not kind or cap not in (0, NO_CAP)),
             f"{label}: the metadata is {meta.words}")
        holds(rule, call, ret=f"0/{length}/{cap}" if granted else "0/0/0" if v2 else f"{by}/{length}/{NO_CAP}")
        low = case._n
    need(rule, len(places) == 1, f"one endpoint for the case, not {sorted(places)}")
    for name in ("VS2_PARKED", "VS2_ASLEEP", "VS2_PARK_STORED", "VS2_PARK_PAGES", "VS2_PARK_COPY", "VS2_PARK_CALL"):
        need(rule, all(begin._n < r._n < end._n for r in get(name)), f"a {name} outside the case")


def excerpt(text):
    """The lines the grader reads: a fixture is a whole boot's worth of them and nothing else."""
    names = tuple(BAD) + ("VS2_SETUP", "VS2_PLACE", "VS2_LEDGER", "VS2_OBJECT", "VS2_CASE", "VS2_DONE",
                          "VS2_CLEAN", "VS2_BACKEND_EXIT", "VS2_FORK", "VS2_BORN", "VS2_TEARDOWN", "VS2_RECV_COPY",
                          "VM_COW_SPLIT_COMMITTED", "FUTEX_WAIT_SPLIT_DONE", "REAP_GRANT_REFS_REFUSED",
                          "PAGE_FAULT_UNHANDLED", "IPC_RECV_USER_COMMIT_REFUSED") + tuple(ROUTES) + BOUND
    return "".join(r._line + "\n" for r in records(text)
                   if r._name in names or r._name.startswith(("VS2_PARK", "VS2_ASLEEP")))


FIXTURES = Path(__file__).parent / "fixtures"
SETS = {"vm-copyout3": OLD_ROWS, "vm-copyout3a": len(PARK_ROWS)}
# The rule that must refuse it, what it stands for, and the one edit.
MUTATIONS = [
    ("PARK", "it never slept", r"VS2_PARKED tid=.*\n", ""),
    ("PARK", "it was on a CPU still", r"VS2_ASLEEP tag=2 .*\n", ""),
    ("PARK", "it had been woken and slept again", r"(VS2_ASLEEP tag=2 tid=\d+ asid=\d+ wait_gen=)(\d+)", r"\g<1>9\2"),
    ("PARK", "another thread slept", r"(VS2_PARKED tid=)\d+", r"\g<1>7"),
    ("PARK", "the fork shared nothing", r"(VS2_ASLEEP tag=1 (?:.*\n)*?VS2_ASLEEP tag=1 (?:.*\n)*?VS2_ASLEEP tag=2 .*pages=)0/1", r"\g<1>1/0"),
    ("PARK", "delivered into another wait", r"(VS2_PARK_STORED .*wait_gen=)(\d+)", r"\g<1>9\2"),
    ("PARK", "delivered into another address space", r"(VS2_PARK_STORED .*asid=)(\d+)", r"\g<1>9\2"),
    ("PARK", "delivered at another endpoint", r"(VS2_PARK_STORED .*endpoint=)(\d+)", r"\g<1>9\2"),
    ("PARK", "the receiver served itself", r"(VS2_PARK_STORED by=)1( cpu=0 tid=)(\d+)", r"\g<1>\3\2\3"),
    ("PARK", "a delivery twice", r"(VS2_PARK_STORED .*\n)", r"\1\1"),
    ("PARK", "a delivery missing", r"VS2_PARK_STORED .*\n", ""),
    ("PARK", "a part of the metadata", r"(VS2_PARK_STORED .*meta=0x[0-9a-f]+\+)40", r"\g<1>16"),
    ("PARK", "no private copy", r"VS2_PARK_COPY .*\n", ""),
    ("PARK", "a copy that failed", r"(VS2_PARK_COPY .*outcome=)committed", r"\1refused_allocation"),
    ("PARK", "a copy on the wrong CPU", r"(VS2_PARK_COPY tid=\d+ cpu=)0", r"\g<1>1"),
    ("PARK", "a copy to another frame", r"(VS2_PARK_COPY .*new_pa=)0x[0-9a-f]+", r"\g<1>0x1000"),
    ("PARK", "written in the shared frame", r"(VS2_PARK_PAGES .*before=0/1/)([0-9a-f]+)(,.* after=)1/0/[0-9a-f]+", r"\1\2\g<3>1/0/\2"),
    ("PARK", "the writable control made a copy", r"(VS2_PARK_PAGES .*before=1/0/)([0-9a-f]+)(,.* after=)1/0/[0-9a-f]+", r"\1\2\g<3>1/0/77000"),
    ("PARK", "it returned before the delivery", r"(VS2_PARK_CALL label=plain .*t1=)\d+", r"\g<1>1"),
    ("PARK", "by another route", r"IPC_SEND_BOUNDARY_WAKE_OK (waiter_tid=\d+.*\n)", r"IPC_SEND_CAP_BOUNDARY_WAKE_OK \1"),
    ("PARK", "a direct route missing", r"IPCCALL_DIRECT_SPLIT_OK caller_tid=1 server_tid=1\d{4} .*\n", ""),
    ("PARK", "an error lane", r"(VS2_PARK_CALL label=grant .*err=)0", r"\g<1>8"),
    ("PARK", "a stale register", r"(VS2_PARK_CALL label=timed .*ret=0/)0", r"\g<1>66"),
    ("PARK", "another sender in the registers", r"(VS2_PARK_CALL label=legacy .*ret=)1", r"\g<1>2"),
    ("PARK", "a part of the payload", r"(VS2_PARK_CALL label=plain .*memory=)1", r"\g<1>-1"),
    ("PARK", "a byte beside the output", r"(VS2_PARK_CALL label=reply .*around=)-1", r"\g<1>300"),
    ("PARK", "another sender in the metadata", r"(VS2_PARK_META label=timed .*words=.*/)[0-9a-f]+\n", "\\g<1>1\n"),
    ("PARK", "the capability was lost", r"(VS2_PARK_META label=grant .*words=[0-9a-f]+/[0-9a-f]+/)[0-9a-f]+", r"\g<1>ffffffffffffffff"),
    ("PARK", "the reply capability was lost", r"(VS2_PARK_META label=call .*words=[0-9a-f]+/[0-9a-f]+/)[0-9a-f]+", r"\g<1>0"),
    ("PARK", "it was not told to receive again", r"USER_LOG tid=\d+ msg=VS2_PARK_CALL label=again who=sibling turn=1 .*\n", ""),
    ("PARK", "told to receive again with bytes there", r"(VS2_PARK_CALL label=again who=sibling turn=1 .*memory=)0", r"\g<1>1"),
    ("PARK", "it had to call twice", r"(USER_LOG tid=\d+ msg=VS2_PARK_CALL label=plain .*\n)", r"\1\1"),
    ("PARK", "the child saw the output", r"(VS2_PARK_CASE label=call .*child_kept=)-1", r"\g<1>256"),
    ("PARK", "a message left over", r"(VS2_PARK_CASE label=reply .*empty=)1", r"\g<1>0"),
    ("PARK", "the last look came before the fork", r"(USER_LOG tid=1 msg=VS2_FORK why=PARK_plain .*\n)((?:.*\n)*?)(VS2_ASLEEP tag=2 .*\n)", r"\3\1\2"),
    ("PARK", "a case lost", r"USER_LOG tid=1 msg=VS2_PARK_CASE label=timed .*\n", ""),
    ("SETUP", "the second thread on init's CPU", r"(VS2_PLACE .*want=1 home=)1", r"\g<1>0"),
    ("DONE", "the case failed", r"(VS2_CASE case=PARK ok=)1", r"\g<1>0"),
    ("DONE", "a helper failed", r"(USER_LOG tid=1 msg=VS2_CLEAN)", r"USER_LOG tid=1 msg=VS2_SEND_FAIL va=0x0 err=x\n\1"),
    ("FIELDS", "a field twice", r"(VS2_PARK_END good=\d)", r"\1 good=8"),
    ("RETURN", "a fork the case did not make", r"(USER_LOG tid=1 msg=VS2_FORK why=PARK_)(plain .*\n)", r"\1\2\1x\2"),
    ("RETURN", "one child for two forks", r"(VS2_PARK_FORK child=)\d+", r"\g<1>10012"),
    ("CHILD", "a child saw excluded memory", r"(VS2_BORN why=PARK_grant .*holes=)fffff", r"\g<1>0ffff"),
    ("TEARDOWN", "a space that stayed", r"VS2_TEARDOWN cnode=\d+ .*\n", ""),
    ("TEARDOWN", "a reference kept", r"(VS2_TEARDOWN .*returned=)\d+", r"\g<1>1"),
    ("INJECTED", "a probe that was answered", r"FUTEX_WAIT_SPLIT_DONE .*err=UserMemoryFault.*\n", ""),
    ("LEDGER", "an excluded object left", r"(VS2_LEDGER tag=10 .*excluded=)0", r"\g<1>1"),
    ("LEDGER", "an unexplained object", r"(VS2_OBJECT tag=10 .*phys=)0x[0-9a-f]+", r"\g<1>0x1000"),
]


# One edit each to a log that passes, and the reason of its own for which it must be refused.
S_ROW = r"(VS2_PARK_META label={} who=sibling .*words=[0-9a-f]+/[0-9a-f]+/)([0-9a-f]+)"
PARKED = r"(VS2_PARKED tid=(\d+) asid=\d+ wait_gen=(\d+) (?:.*\n)+?"
BINDINGS = [
    ("the park failed", PARKED + r"IPC_RECV_BLOCK_SPLIT_DONE cpu=\d+ tid=\2 endpoint=\d+ wait_gen=\3 result=)blocked",
     r"\1fail", "result=fail, not blocked"),
    ("another endpoint generation", r"(VS2_PARKED .*endpoint=\d+/)(\d+)", r"\g<1>9\2", "one endpoint for the case"),
    ("another capability in the metadata", S_ROW.format("grant"), r"\g<1>1\2", "grant: made "),
    ("another capability was made", r"(IPC_SEND_CAP_BOUNDARY_MATERIALIZE_OK waiter_tid=1\d{4} local_cap=)(\d+)",
     r"\g<1>1\2", "grant: made "),
    ("another reply capability in the metadata", S_ROW.format("call"), r"\g<1>1\2", "call: made reply capability"),
    ("another reply capability was made", r"(IPCCALL_DIRECT_SPLIT_OK caller_tid=1 server_tid=1\d{4} .*server_reply_cap=)(\d+)",
     r"\g<1>1\2", "call: made reply capability"),
    ("the call failed", r"(IPCCALL_DIRECT_SPLIT_OK caller_tid=1 server_tid=1\d{4} .*result=)ok", r"\1fail",
     "call: the route did not succeed"),
    ("another call was answered", r"(IPC_REPLY_DIRECT_AUTHORITY_RECLAIMED record_index=\d+ record_generation=)"
     r"(\d+)( replier_tid=1\d{4} )", r"\g<1>9\2\3", "was answered"),
    ("another message was taken", r"(IPC_RECV_QUEUED_DELIVERED tid=1\d{4} q=\d+/\d+/)(\d+)( route=user_plain\n)",
     r"\g<1>9\2\3", "again: queued at"),
    # And the ones beside them.
    ("another record waits", r"(IPC_REPLY_TERMINAL_ARMED_SPLIT caller_tid=1 .*record_generation=)(\d+)"
     r"( replier_tid=1\d{4} )", r"\g<1>9\2\3", "was answered"),
    ("the caller waits for another thread", r"(IPC_REPLY_TERMINAL_ARMED_SPLIT caller_tid=1 .*replier_tid=)(1\d{4} )",
     r"\g<1>9\2", "replier_tid=9"),
    ("the call went elsewhere", r"(IPCCALL_DIRECT_SPLIT_OK caller_tid=1 server_tid=1\d{4} .*endpoint_generation=)(\d+)",
     r"\g<1>9\2", "call: another call"),
    ("another message was queued", r"(IPC_EP_ENQ q=\d+/\d+/)(\d+)( sender=1 kind=msg\n(?:(?!IPC_EP_ENQ q=\S+ sender=1 ).*\n)*?USER_LOG "
     r"tid=\d+ msg=VS2_PARK_CALL label=again)", r"\g<1>9\2\3", "again: queued at"),
]


# The last row, and the wake of each queued message. As above.
FULL = r"(VS2_PARK_CASE label=reply (?:.*\n)*?)"
WAKES = [
    ("a wake for another wait", r"(SCHED_WAKE tid=1\d{4} undelivered_recv_v2=1 endpoint=\d+ wait_gen=)(\d+)", r"\g<1>9\2", "wait_gen=9"),
    ("a wake at another endpoint", FULL + r"(SCHED_WAKE tid=1\d{4} undelivered_recv_v2=1 endpoint=)(\d+)", r"\1\g<2>9\3", "endpoint=9"),
    ("a wake without an answer", FULL + r"(SCHED_WAKE tid=1\d{4} undelivered_recv_v2=)1", r"\1\g<2>0", "full: SCHED_WAKE"),
    ("refused for another reason", r"(PARKED_DELIVERY_REFUSED .*why=NotReady\()CapabilityFull", r"\1WouldBlock", "full: refused"),
    ("refused in another wait", r"(PARKED_DELIVERY_REFUSED .*wait_gen=)(\d+)", r"\g<1>9\2", "full: refused"),
    ("another message was taken", FULL + r"(IPC_RECV_QUEUED_DELIVERED tid=1\d{4} q=\d+/\d+/)(\d+)", r"\1\g<2>9\3", "full: queued at"),
    ("another capability came", r"(VS2_PARK_META label=full who=sibling turn=2 words=1/[0-9a-f]+/)([0-9a-f]+)", r"\g<1>1\2", "ret=0/64/"),
    ("the capability was lost", r"(VS2_PARK_META label=full who=sibling turn=2 words=1/[0-9a-f]+/)[0-9a-f]+", r"\g<1>0", "full: the metadata is"),
    ("there was no room after it", r"(VS2_PARK_FULL .*room=)1", r"\g<1>0", "room=0, not 1"),
]


def self_test():
    logs = [(path, rows) for name, rows in SETS.items() for path in sorted((FIXTURES / name).glob("*.txt"))]
    assert len(logs) == 3 * len(SETS), f"three fixtures for each of {sorted(SETS)}"

    def grade(text, core_rc):
        return globals()["grade"](text, core_rc, 2, rows)

    for path, rows in logs:
        good = path.read_text()
        # A boot of one witness is not a boot of the other.
        assert globals()["grade"](good, 0, 2, OLD_ROWS + len(PARK_ROWS) - rows), path
        assert grade(good, 0) == [], (path.name, grade(good, 0)[:4])
        assert ("CORE", "core smoke rc=1") in grade(good, 1)
        for rule, why, pattern, new in MUTATIONS:
            bad, n = re.subn(pattern, new, good, count=1)
            assert n and bad != good, (path.name, rule, why, "changed nothing")
            got = {r for r, _ in grade(bad, 0)}
            assert rule in got, (path.name, rule, why, got)
        for why, pattern, new, reason in BINDINGS + WAKES * (rows > OLD_ROWS):
            bad, n = re.subn(pattern, new, good, count=1)
            assert n and bad != good, (path.name, why, "changed nothing")
            assert sum(a != b for a, b in zip(good.split("\n"), bad.split("\n"))) == 1, (path.name, why)
            got = grade(bad, 0)
            assert any(rule == "PARK" and reason in text for rule, text in got), (path.name, why, got)
        # Nothing at all, and half a log, are not a pass.
        assert {"DONE", "PARK", "LEDGER"} <= {r for r, _ in grade("", 0)}
        assert "DONE" in {r for r, _ in grade(good[: len(good) // 2], 0)}
        # A marker in the middle of another line is not a record.
        assert "DONE" in {r for r, _ in grade(good.replace("USER_LOG tid=1 msg=VS2_DONE", "x VS2_DONE"), 0)}
    print(f"self-test ok: {len(logs)} logs, {len(MUTATIONS) + len(BINDINGS)} mutations each, {len(WAKES)} more for "
          f"three")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("--excerpt", action="store_true", help="print the lines the grader reads")
    ap.add_argument("--arch", default="x86_64", choices=["x86_64", "aarch64", "riscv64"])
    ap.add_argument("--smp", type=int, default=2)
    ap.add_argument("--core-rc", type=int, default=1)
    ap.add_argument("--rows", type=int, default=len(PARK_ROWS), choices=[len(PARK_ROWS), OLD_ROWS])
    ap.add_argument("log", nargs="?")
    args = ap.parse_args()
    if args.self_test:
        return self_test()
    text = Path(args.log).read_text(errors="replace")
    if args.excerpt:
        print(excerpt(text), end="")
        return
    fails = grade(text, args.core_rc, args.smp, args.rows)
    for rule, why in fails:
        print(f"[fail] {rule}: {why}")
    failed = sorted({rule for rule, _ in fails})
    print(f"VM_COPYOUT3_GRADE arch={args.arch} smp={args.smp} result={'fail' if fails else 'ok'} "
          f"rules_failed={','.join(failed) or 'none'}")
    sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
