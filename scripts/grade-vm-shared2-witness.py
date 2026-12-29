#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""VM-SHARED2 — grade one boot of the live fork-exclusion witness.

The cell is crates/yarm-control-plane-servers/src/control_plane/init/vm_shared2_witness.rs; the
kernel half, which reports by object identity and holds or fails a fork, is
src/kernel/vm_shared2_witness.rs. The cases are L1-L9 of doc/VM_SHARED_DESIGN.md 8.1. A line this
grader needs must be there exactly as often as it says: missing, duplicated and malformed evidence
all fail the rule that needs it.

  CORE     the architecture's core smoke passed (strict when run strict).
  SETUP    one backend made before any excluded object existed, given its endpoint by the kernel
           half, on CPU 1 with the sibling thread; X1, X2 and the ring are excluded.
  DONE     every case line once with ok=1, the clean-up line, VS2_DONE ok=1, no failure line of the
           cell, the backend or a child.
  CHILD    every child that was reported to init named no excluded address, saw its ordinary memory,
           and by identity has no excluded page and no excluded capability.
  L1       WRITE and READ after the fork, exact at the backend, in its file and in init, both
           excluded objects, with the child alive; the parent's five excluded pages still writable;
           both ordinary neighbours copy-on-write.
  L2       a READ accepted before the fork and completed after it is seen by init, and only then.
  L3       a WRITE accepted before the fork reaches the backend with the original bytes although the
           child put its own memory at the same addresses.
  L4       the child's every capability, sent and read back: both ordinary objects, nothing
           excluded, none lost; the parent's numbers for them lead to nothing excluded.
  L5       D1: three forks refused for the ONE transfer that was already published, with that
           object, on that endpoint, by code 7, nothing of the child left and the transfer still
           pending (a region holds a pin, a bare capability does not); one drain, then a fork that
           succeeds. An ordinary region on that endpoint and an excluded one on an endpoint the
           parent only sends to do not refuse.
  RETURN   the refusal is `None` from the typed fork on this port, from the lanes this port uses;
           an actual child's TID is at least 10000; both epoch steps were made on every attempt.
  L6       six forks, two at each of three points, each held on CPU 0 until the sibling on CPU 1 had
           created, registered, written out, read back, unregistered and released one object
           inside it: by its capability, its request ids and its clock readings.
  CLOCK    seven NR 18 into two pages a fork shares: by init alone, by the sibling on CPU 1 while a
           fork is held on CPU 0 (before the clone; after it and before any invalidation), and by
           each child. Each is one call and one attempt with both error lanes 0 and a normalized
           time between two other readings; the pages it found, its private copies and the pages it
           left agree by frame; the child has all of an earlier answer or none of a later one. No
           NR 18 of the boot was refused.
  ORDER    VM-COW-ORDER1. A store by the sibling while a fork is held between its clone and the
           first word to any CPU: the fault completes an invalidation before the copy (x86_64 and
           RISC-V; AArch64's was broadcast in the clone), the parent has the store and the child the
           page as it was. Twice, a fork by the sibling that starts and commits inside a hold of
           init's, which then fails at an earlier or a later step: init still finds its pages
           shared, its stores make copies, and the sibling's child has none of them. By frame: each
           page a child copies is the one its parent had at the fork. On three CPUs also the store
           of a third thread, with a translation from before the fork, while the sibling's copy of
           that page is in hand: the store faults, and both stores are in the page.
  RECV     VM-COPYOUT2. Sixteen NR 2 and NR 5, plain and with metadata, immediate and timed, into two
           pages a fork shares: by init, by the sibling on CPU 1 while a fork is held before the
           clone and after it, and by every child. Each was made once and answered on its first
           call with its own message, whole, and the second message waited for the child. A fork
           sees both outputs or neither. The kernel's own line gives the arguments, the route's
           answer, the pages before and after, and one private copy of each shared page.
  L7       three forks failed at three steps while a READ was accepted: unwound completely, no task,
           CNode, envelope or excluded object more or less, every request exact, and the READ
           completed after them.
  L8       a child, and a client, exited with a READ in flight. The dead client's objects lived
           exactly as long as the backend's mapping; no new object took a frame of theirs before,
           some new object did after, with its own bytes exact.
  TEARDOWN VM-REAP1. Every process of the cell, and every child of a fork that failed, had its
           capability space taken down once, and every object it named counted exactly as many
           capabilities less as its slots stood for. Three are listed object by object: V, twice,
           which made 24 ordinary and 12 excluded objects, held two of them twice and shared one
           with init, and L8's Q. Their excluded objects come after the 32nd distinct object in
           slot order; everything V alone held is gone, what init was given is still init's and goes
           with init's release, and only init's own copy-on-write pages are left over. At every
           checkpoint the count of every live object is the number of slots, in all spaces, that
           name it.
  L9       one unhandled fault in the whole boot: that child, that address; everyone else went on.
  FIELDS   no line gives a field twice.
  INJECTED the lines the runner excuses from a core smoke's scan are exactly the ones the cases
           cause: each probe of an excluded address by the child that owed it, no other
           UserMemoryFault from NR 9 anywhere, and L7's one refused publication.
  LEDGER   at the end no excluded object, envelope or transfer mapping is left, the backend is the
           only task and CNode less, and every object more is one private page that a copy-on-write
           fault of an ordinary page made.
"""
import argparse
import re
import sys
from pathlib import Path

RING, X1, X2 = 0x3A000000, 0x3A101000, 0x3A103000
CASES = ["L1", "L2", "L3", "L4", "L5", "L6", "CLOCK", "ORDER", "RECV", "L7", "L8", "L9"]
CHILD_FORKS = ["L1", "L2", "L5_region_drained", "L5_capability_drained", "L5_ordinary_pending",
               "L5_send_only_pending", "CLOCK_alone", "CLOCK_first", "CLOCK_during", "ORDER_store", "L7_after", "L8_child", "L9"]
RECV_ROWS = [("plain", 2, 0, 0, 0), ("v2", 2, 0, 1, 1), ("poll", 5, 0, 0, 0), ("poll_v2", 5, 0, 1, 0),
             ("timed", 5, 200, 0, 0), ("timed_v2", 5, 200, 1, 1), ("first", 2, 0, 1, 0),
             ("during", 5, 200, 1, 1)]  # label, number, ticks, with metadata, with a capability
CHILD_FORKS += ["RECV_" + row[0] for row in RECV_ROWS]
REFUSED_FORKS = ["L5_region", "L5_capability", "shootdown", "reservation", "enqueue"]
OVERLAPPED = ["ORDER_early", "ORDER_late"]
BAD = ("VS2_UNEXPECTED", "VS2_HEAR_FAIL", "VS2_SEND_FAIL", "VS2_OBJECT_FAIL", "VS2_BACKEND_BAD",
       "VS2_BACKEND_RECV_FAIL", "VS2_CHILD_MUTE", "VS2_TOUCH_SURVIVED", "VS2_COMMAND_UNKNOWN",
       "VS2_PROVISION_FAIL", "VS2_CLOCK_FAIL")
# Two logs can share a line under SMP: a marker is a record only at the start of one, or after the
# user runtime's prefix.
RECORD = re.compile(r"^(?:USER_LOG tid=(\d+) msg=)?((?:VS2|FORK|VM_COW|REAP_GRANT_REFS_REFUSED|PAGE_FAULT_UNHANDLED|FUTEX_WAIT_SPLIT_DONE|SPAWN_RESERV|IPC_RECV_USER_COMMIT_REFUSED)\w*)(?: |$)(.*)$")


class Rec(dict):
    def __getattr__(self, key):
        return self.get(key, "?")


def records(text):
    out = []
    for n, line in enumerate(text.splitlines()):
        m = RECORD.match(line.strip())
        if m:
            if m.group(2) == "FUTEX_WAIT_SPLIT_DONE" and "err=UserMemoryFault" not in line:
                continue
            fields = re.findall(r"(\w+)=(\S+)", m.group(3))
            r = Rec(fields)
            r.update(_n=n, _twice=sorted({k for k, _ in fields if [f[0] for f in fields].count(k) > 1}), _tid=m.group(1), _name=m.group(2), _line=line.strip())
            out.append(r)
    return out


def grade(text, core_rc, arch, smp=2):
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

    def ledger(rule, tag):
        return one(rule, "VS2_LEDGER", tag=tag)

    def objects(tag):
        return get("VS2_OBJECT", tag=tag)

    def excluded(tag):
        return {r.id: r for r in objects(tag) if r.excluded == "1"}

    def frames(rec):
        base = num(rec, "phys")
        return {base + i * 4096 for i in range(num(rec, "pages"))} if base > 0 else set()

    def rounds(rule, label):
        for reg in (1, 2):
            r = one(rule, "VS2_ROUND", label=label, reg=reg)
            holds(rule, r, wrote=-1, file=-1, read=-1, seen=-1, ok=1)

    def view(rule, tag, tid, count=1):
        got = get("VS2_VIEW", tag=tag, tid=tid)
        need(rule, len(got) == count, f"VS2_VIEW tag={tag} tid={tid}: {len(got)} lines, not {count}")
        return got

    def clean_child(rule, tag, tid):
        for v in view(rule, tag, tid):
            holds(rule, v, present=1, excluded_pages=0, marked_pages=0, excluded_caps=0)

    need("CORE", core_rc == 0, f"core smoke rc={core_rc}")

    # A line that gives a field twice says two things, and which one is read is chance.
    for r in recs:
        need("FIELDS", not r._twice, f"{r._twice} twice: {r._line[:200]}")

    # SETUP
    setup = one("SETUP", "VS2_SETUP")
    holds("SETUP", setup, ok=1)
    for tid in (setup.b, setup.s):
        holds("SETUP", one("SETUP", "VS2_PLACE", tid=tid), parent=1, want=1, home=1)
    endpoint = one("SETUP", "VS2_BACKEND_ENDPOINT", child=setup.b)
    backend = one("SETUP", "VS2_BACKEND")
    need("SETUP", backend._tid == setup.b and backend.recv == endpoint.cap, "the backend's endpoint")
    zero = ledger("SETUP", 0)
    holds("SETUP", zero, excluded=0, envelopes=0, transfers=0)
    need("SETUP", backend._n < min([r._n for r in get("VS2_OBJECT")] or [-1]),
         "the backend is older than every excluded object")
    base = excluded(1)
    need("SETUP", sorted(num(r, "pages") for r in base.values()) == [1, 2, 2], "ring, X1 and X2")
    for r in base.values():
        holds("SETUP", r, caps=2, maps=2 * num(r, "pages"), pins=0)

    # DONE
    for case in CASES:
        holds("DONE", one("DONE", "VS2_CASE", case=case), ok=1)
    need("DONE", len(get("VS2_CASE")) == len(CASES), "one line per case")
    holds("DONE", one("DONE", "VS2_DONE"), ok=1, failed=0)
    holds("DONE", one("DONE", "VS2_CLEAN"), unregistered=1, backend_exited=1, backend_reaped=1,
          released=1)
    holds("DONE", one("DONE", "VS2_BACKEND_EXIT"), given_back=1)
    for r in recs:
        need("DONE", r._name not in BAD, r._line[:200])

    # CHILD, RETURN
    child = {}
    forks = get("VS2_FORK")
    child_forks = CHILD_FORKS + ["ORDER_race"] * (smp > 2)
    for why in child_forks:
        f = one("RETURN", "VS2_FORK", why=why)
        holds("RETURN", f, epoch=2)
        need("RETURN", num(f, "child") >= 10000, f"a child's TID: {f._line}")
        child[why] = f.child
        b = one("CHILD", "VS2_BORN", why=why)
        holds("CHILD", b, tid=f.child, holes="fffff", o1_differs=-1, o2_differs=-1, ok=1)
        need("CHILD", b.o1 in ("1", "2"), "the probe tells mapped memory from a hole")
    for why in REFUSED_FORKS:
        holds("RETURN", one("RETURN", "VS2_FORK", why=why), child=-1, epoch=2)
    # Two of init's forks fail while the sibling makes one: four steps, and the child is its.
    for why in OVERLAPPED:
        holds("RETURN", one("RETURN", "VS2_FORK", why=why), child=-1, epoch=4)
    made = get("VS2_ORDER_FORK")
    need("RETURN", len(made) == 2 and all(num(r, "child") >= 10000 for r in made), "the sibling's two forks")
    for why, r in zip(OVERLAPPED, made):
        child[why] = r.child
        holds("CHILD", one("CHILD", "VS2_BORN", why=why + "_kept"), tid=r.child, holes="fffff", o1_differs=-1,
              o2_differs=-1, ok=1)
    need("RETURN", len(forks) == len(child_forks) + len(REFUSED_FORKS) + 2, "no other fork line")
    raw = one("RETURN", "VS2_FORK_RAW")
    lanes = {"ret0": 0, "err": 7} if arch == "x86_64" else {"ret0": 7, "err": 0}
    holds("RETURN", raw, epoch=2, **lanes)
    need("CHILD", len(set(child.values())) == len(child), "one TID per child")

    # L1
    l1 = one("L1", "VS2_L1")
    holds("L1", l1, child=child["L1"], before="-1/-1", rounds=1, holes="fffff", child_o1=-1,
          child_o2=-1, parent_o1=-1, parent_o2=-1)
    rounds("L1", "child_alive")
    for v in view("L1", 1, 1):
        holds("L1", v, excluded_pages=5, marked_pages=5, writable_pages=5, excluded_caps=3)
    clean_child("CHILD", 1, child["L1"])

    # L2, L3
    l2, l3 = one("L2", "VS2_L2"), one("L3", "VS2_L3")
    holds("L2", l2, child=child["L2"], held_across=1, before_gate=-1, seen=-1, seeded=-1)
    holds("L3", l3, child=child["L2"], held_across=1, overlay="1/1/-1/-1", wrote=-1, file=-1,
          buffer=-1, look="f1111")
    need("L2", num(l2, "id") > 0 and l2.id != l3.id, "two requests")
    # The held READ's frame was out of the child's reach from its birth (NR 9 on every excluded
    # address), and the kernel's view of the child after its overlay has none of it either.
    holds("L2", one("L2", "VS2_BORN", why="L2"), tid=child["L2"], holes="fffff")
    clean_child("L2", 2, child["L2"])

    # L4
    l4 = one("L4", "VS2_L4")
    holds("L4", l4, child=child["L1"], names_excluded=0, names_lost=0, excluded=0, ordinary=2, lost=0,
          given_back=l4.sendable)
    need("L4", num(l4, "sendable") == num(l4, "ordinary") + num(l4, "other"), "every one accounted for")
    clean_child("L4", 4, child["L1"])

    # L5
    x4 = [k for k in excluded(50) if k not in base]
    need("L5", len(x4) == 1, f"one new object, not {x4}")
    x4 = x4[0] if len(x4) == 1 else "?"
    refused = get("FORK_PENDING_TRANSFER_REFUSED")
    need("L5", len(refused) == 3, f"{len(refused)} refusals, not 3")
    need("L5", len({r.endpoint for r in refused}) == 1, "one endpoint")
    need("L5", len({(r.envelope, r.generation) for r in refused[:2]}) == 1
         and len({(r.envelope, r.generation) for r in refused}) == 2,
         "the first two for one transfer, the third for another")
    for r in refused:
        holds("L5", r, parent_tid=1, object=x4)
        u = one("L5", "FORK_TXN_UNWOUND", child_tid=r.child_tid)
        holds("L5", u, phase="pending_transfer", err="WouldBlock", reservation_restored=1)
        need("L5", "clone_rollback=Some(Restored" in u._line, u._line[:200])
    holds("L5", one("L5", "VS2_L5_REGION"), queued=1, code=7, refused=1, parent_exact=1, drained=-1,
          then_empty=1, retried=1)
    holds("L5", one("L5", "VS2_L5_CAPABILITY"), sent=1, refused=1, arrived=1, then_empty=1, usable=1,
          seen=-1, dropped=1, retried=1)
    holds("L5", one("L5", "VS2_L5_UNRELATED"), ordinary_queued=1, forked=1, seen=-1, then_empty=1,
          send_only_forked=1, pending_throughout=1, delivered=1)
    for tag, envelopes, pins in ((50, 0, 0), (51, 1, 1), (52, 1, 0), (53, 1, 1), (54, 0, None)):
        holds("L5", ledger("L5", tag), envelopes=envelopes, tasks=zero.tasks, cnodes=zero.cnodes)
        if pins is None:
            need("L5", x4 not in excluded(tag), "released at the end")
        else:
            holds("L5", excluded(tag).get(x4, Rec(_line=f"X4 at {tag}")), pins=pins)
    rounds("L5", "fork_refused")
    for v in view("L5", 5, 1):
        holds("L5", v, excluded_pages=6, marked_pages=6, writable_pages=6, excluded_caps=4)

    # L6
    holds("L6", one("L6", "VS2_L6"), running=1, forks=6, good=6, bad=0, idle=1, rounds=1)
    sibling = get("VS2_S")
    need("L6", all(r._tid == setup.s and r.ok == "1" for r in sibling) and len(sibling) >= 8,
         f"{len(sibling)} sibling cycles, all of them exact")
    need("L6", len({r.n for r in sibling}) == len(sibling), "one line per cycle")
    ids = [r.get(k, "?").split("/")[0] for r in sibling for k in ("w", "r")]
    need("L6", len(set(ids)) == len(ids) and "0" not in ids, "every request has its own id")
    held = get("VS2_HOLD")
    need("L6", [h.phase for h in held] == ["BeforeClone", "AfterClone", "BeforePublish"] * 2,
         f"holds {[h.phase for h in held]}")
    l6_forks = get("VS2_L6_FORK")
    need("L6", len(l6_forks) == 6, f"{len(l6_forks)} forks")
    for n, h in enumerate(held):
        holds("L6", h, cpu=0, parent=1, end="observed", sibling_cpu=1)
        opened, closed = num(h, "open_ns"), num(h, "close_ns")
        inside = [r for r in sibling if r.cap == h.sibling_cap
                  and opened <= num(r, "t0") and num(r, "t0") < closed]
        if not need("L6", len(inside) == 1, f"hold {n}: {len(inside)} cycles with its capability"):
            continue
        r = inside[0]
        for op in ("w", "r"):
            try:
                _, sub, acc, done = (int(x) for x in r[op].split("/"))
            except (KeyError, ValueError):
                need("L6", False, r._line[:200])
                continue
            need("L6", opened <= num(r, "t0") <= sub <= acc <= done <= closed,
                 f"hold {n}: {op} {r[op]} outside {opened}..{closed}")
    for r in l6_forks:
        holds("L6", r, holes="fffff", sibling_holes="ffff", ordinary=-1, ok=1)
        need("L6", num(r, "child") >= 10000, r._line)
    for v in view("L6", 6, 1, 6):
        need("L6", v.excluded_pages == v.writable_pages == v.marked_pages and num(v, "excluded_pages") >= 5,
             v._line[:200])
    rounds("L6", "after_overlap")

    # CLOCK
    clock_case(need, holds, one, get, num, setup.s, child)

    # ORDER
    third = one("ORDER", "VS2_THIRD").t if smp > 2 else None
    need("ORDER", smp > 2 or not get("VS2_THIRD"), "a third thread on two CPUs")
    if third:
        holds("ORDER", one("ORDER", "VS2_PLACE", tid=third), parent=1, want=2, home=2)
    overlapped = order_case(need, holds, one, get, num, setup.s, third, child, arch)

    # RECV
    recv_case(need, holds, one, get, num, setup.s, child, arch)

    # L7: what the overlapping forks left is before it.
    before = ledger("L7", 70)
    whole = recs
    recs = [r for r in whole if r._n > before._n]
    gone = []
    for tag, step, name, phase in ((71, "Shootdown", "FORK_TXN_UNWOUND", "shootdown"),
                                   (72, "Reservation", "FORK_TXN_UNWOUND", "publish"),
                                   (73, "Enqueue", "FORK_TXN_UNWOUND_PUBLISHED", "enqueue")):
        one("L7", "VS2_FAULT_INJECTED", step=step)
        u = one("L7", name, phase=phase)
        gone.append(u.child_tid)
        need("L7", "Restored {" in u._line, u._line[:200])
        if phase == "enqueue":
            holds("L7", u, task_removed=1, cnode_reaped=1)
        else:
            holds("L7", u, reservation_restored=1)
        holds("L7", one("L7", "VS2_L7_FAIL", step=step.lower()), refused=1, ordinary=-1, wrote=-1,
              file=-1, quiet=-1, held=1, ok=1)
        holds("L7", ledger("L7", tag), excluded=before.excluded, envelopes=before.envelopes,
              transfers=before.transfers, tasks=before.tasks, cnodes=before.cnodes)
        need("L7", {k: r.phys for k, r in excluded(tag).items()} == {k: r.phys for k, r in base.items()},
             f"the excluded objects at {tag}")
    need("L7", len(get("VS2_FAULT_INJECTED")) == 3, "three injected failures")
    recs = whole
    unwound = gone + overlapped + [r.child_tid for r in refused]
    need("L7", not [r for r in recs if r._tid in unwound], "a child of a failed fork spoke")
    for v in view("L7", 7, 1, 3):
        holds("L7", v, excluded_pages=5, marked_pages=5, writable_pages=5, excluded_caps=3)
    holds("L7", one("L7", "VS2_L7"), completed=1, seen=-1, then_forks=1)

    # L8
    holds("L8", one("L8", "VS2_L8_CHILD"), accepted=1, exited=1, held=1, quiet=-1, completed=1, seen=-1)
    p = one("L8", "VS2_L8_PARENT")
    holds("L8", p, known=1, accepted=1, q_buffer=-1, held_at_exit=1, g_holes="fff", reaped=1, gate=1,
          dropped=2, bystander=-1, reuse=1, g_reaped=1, released=1)
    dead = {k: r for k, r in excluded(81).items() if k not in base}
    need("L8", sorted(num(r, "pages") for r in dead.values()) == [1, 2], "the dead client's two objects")
    for r in dead.values():
        holds("L8", r, caps=1, maps=r.pages, pins=0)
    old = set().union(*[frames(r) for r in dead.values()]) if dead else set()
    early = {k: r for k, r in excluded(82).items() if k not in base and k not in dead}
    need("L8", len(early) == 1 and dead.keys() <= excluded(82).keys(), "a new owner while they live")
    need("L8", not any(frames(r) & old for r in early.values()), "a frame reused too early")
    need("L8", not dead.keys() & excluded(83).keys(), "they end with the backend's mapping")
    late = {k: r for k, r in excluded(84).items() if k not in base and k not in early}
    need("L8", len(late) == 2, "two new owners after")
    need("L8", old and any(frames(r) & old for r in late.values()), "no frame of theirs was reused")
    need("L8", excluded(85).keys() == base.keys(), "only the setup's objects are left")
    for tag, tasks in ((80, 0), (81, 1), (82, 1), (83, 1), (84, 1), (85, 0)):
        need("L8", num(ledger("L8", tag), "tasks") == num(zero, "tasks") + tasks, f"tasks at {tag}")
    clean_child("L8", 8, p.g)
    rounds("L8", "after_exits")

    # TEARDOWN
    init_side = {"1", setup.s, setup.b, third}
    teardowns(need, holds, one, get, ledger, excluded, num,
              list(child.values()) + unwound + [r.child for r in l6_forks] + [p.q, p.g, setup.b],
              p.q, init_side)

    # L9
    l9 = one("L9", "VS2_L9")
    holds("L9", l9, child=child["L9"], va=hex(X1), accepted=1, told=1, died=1, silent=1, quiet=-1,
          completed=1, seen=-1, rounds=1)
    touch = one("L9", "VS2_TOUCH")
    need("L9", touch._tid == child["L9"], "the child that was told to")
    fault = one("L9", "PAGE_FAULT_UNHANDLED")
    holds("L9", fault, tid=child["L9"], addr=hex(X1), access="Read")
    need("L9", touch._n < fault._n < l9._n, "in that order")
    rounds("L9", "after_fault")

    # INJECTED: five addresses at every birth, the sibling's four at each L6 birth, L1's second look
    # at five, L3's at the ring alone, and three by the dead client's child.
    probed = {}
    for r in get("FUTEX_WAIT_SPLIT_DONE", err="UserMemoryFault"):
        probed[(r.tid, num(r, "addr"))] = probed.get((r.tid, num(r, "addr")), 0) + 1
    owed = {}
    five = [RING, X1, X1 + 0x1000, X2, X2 + 0x1000]
    asks = [(t, five) for t in child.values()] + [(r.child, five + [0x3A300000 + k * 0x2000 for k in range(4)])
                                                  for r in l6_forks]
    asks += [(child["L1"], five), (child["L2"], [RING]), (p.g, [0x3A500000, 0x3A580000, 0x3A581000])]
    for tid, addrs in asks:
        for a in addrs:
            owed[(tid, a)] = owed.get((tid, a), 0) + 1
    need("INJECTED", probed == owed, f"{sum(probed.values())} refused probes, not the {sum(owed.values())} owed: "
         f"{sorted(set(probed.items()) ^ set(owed.items()))[:4]}")
    holds("INJECTED", one("INJECTED", "FORK_TXN_UNWOUND", phase="publish"), err="WrongObject")

    # LEDGER
    end = ledger("LEDGER", 10)
    holds("LEDGER", end, excluded=0, envelopes=0, transfers=zero.transfers,
          tasks=num(zero, "tasks") - 1, cnodes=num(zero, "cnodes") - 1)
    copies = {r.new_pa for r in private_copies(get)
              if r._n > zero._n}
    left = objects(10)
    for r in left:
        holds("LEDGER", r, excluded=0, pages=1, pins=0)
        need("LEDGER", r.phys in copies, f"not a copy-on-write page: {r._line}")
    need("LEDGER", num(end, "objects") - len(left) <= num(zero, "objects"), "an object unaccounted for")
    return fails


CLK, PAGE = 0x3A680000, 4096
ONE, CHILD, EDGE = CLK + 64, CLK + 128, CLK + PAGE - 8
SHARED, PRIVATE = ("0", "1"), ("1", "0")  # writable, copy-on-write


def private_copies(get):
    """Every private page made: by a store, by a clock call, by a receive."""
    return (get("VM_COW_SPLIT_COMMITTED") + get("VS2_CLOCK_COPY", outcome="committed")
            + get("VS2_RECV_COPY", outcome="committed"))


def clock_case(need, holds, one, get, num, s, child):
    """VM-COPYOUT1: seven NR 18 into pages a fork shares or has just been about to share, each made
    once and answered once. The kernel half says what each found and left; the caller, the bytes."""
    rule = "CLOCK"
    for r in get("VS2_CLOCK_REFUSED"):
        need(rule, False, f"a clock call was refused: {r._line[:160]}")
    kids = [child.get(why, "?") for why in ("CLOCK_alone", "CLOCK_first", "CLOCK_during")]
    # label, caller, CPU (None: not fixed), address, the two pages before, the pages it makes private
    owed = [("one", "1", 0, ONE, (SHARED, SHARED), {0}),
            ("mixed", "1", 0, EDGE, (PRIVATE, SHARED), {1}),
            ("child", kids[0], None, CHILD, (SHARED, SHARED), {0}),
            ("sibling", s, 1, EDGE, (PRIVATE, PRIVATE), set()),
            ("child", kids[1], None, CHILD, (SHARED, SHARED), {0}),
            ("sibling", s, 1, EDGE, (SHARED, SHARED), {0, 1}),
            ("child", kids[2], None, CHILD, (SHARED, SHARED), {0})]
    calls, traces = get("VS2_CLOCK_CALL"), get("VS2_CLOCK")
    shape = [(o[0], o[1], hex(o[3])) for o in owed]
    need(rule, [(r.label, r._tid, r.at) for r in calls] == shape,
         f"one call each and in order, not {[(r.label, r._tid, r.at) for r in calls]}")
    need(rule, [(r.tid, r.ptr) for r in traces] == [o[1:] for o in shape],
         f"one attempt each and in order, not {[(r.tid, r.ptr) for r in traces]}")
    held = get("VS2_CLOCK_HOLD")
    need(rule, [h.phase for h in held] == ["BeforeClone", "Protected"], f"holds {[h.phase for h in held]}")
    for h in held:
        holds(rule, h, cpu=0, parent=1, end="observed", sibling_cpu=1)
    if len(calls) != len(owed) or len(traces) != len(owed):
        return
    windows, given = {3: 0, 5: 1}, None
    for n, ((label, tid, cpu, at, before, makes), call, t) in enumerate(zip(owed, calls, traces)):
        what = f"{label} by {tid}"
        holds(rule, call, ret0=0, err=0)
        holds(rule, t, result="ok", clock=1, **({} if cpu is None else {"cpu": cpu}))
        nsec, value = num(call, "nsec"), num(call, "sec") * 10**9 + num(call, "nsec")
        need(rule, 0 <= nsec < 10**9 and 0 < num(call, "t0") <= value <= num(call, "t1"),
             f"{what}: {value} is not a time in {call.t0}..{call.t1}")
        try:
            was, now = ([tuple(p.split("/")) for p in t[k].split(",")] for k in ("before", "after"))
            assert len(was) == len(now) == 2 and all(len(p) == 3 for p in was + now)
        except (KeyError, AssertionError):
            need(rule, False, f"{what}: malformed: {t._line[:200]}")
            continue
        need(rule, tuple(p[:2] for p in was) == before, f"{what}: the pages were {was}")
        for page in (0, 1):
            made = get("VS2_CLOCK_COPY", tid=tid, va=hex(CLK + page * PAGE), outcome="committed")
            made = [m for m in made if traces[n - 1]._n < m._n < t._n or n == 0 and m._n < t._n]
            if page in makes:
                need(rule, now[page][:2] == PRIVATE and now[page][2] != was[page][2],
                     f"{what}: page {page} is not private after it: {was[page]} -> {now[page]}")
                need(rule, len(made) == 1 and made[0].old_pa == "0x" + was[page][2]
                     and made[0].new_pa == "0x" + now[page][2], f"{what}: page {page}: {len(made)} copies")
            else:
                need(rule, now[page] == was[page] and not made, f"{what}: page {page} changed: {now[page]}")
        # A child still has the frames its parent had at the fork.
        if label == "child":
            need(rule, given == [p[2] for p in was], f"{what}: {given} at the fork, {was} at its call")
        elif label != "mixed":
            given = [p[2] for p in was]
        if n not in windows:
            holds(rule, t, hold=0)
        elif windows[n] < len(held):
            h = held[windows[n]]
            holds(rule, t, hold=h.id)
            need(rule, num(h, "open_ns") <= num(t, "begin_ns") <= num(t, "end_ns") <= num(h, "close_ns"),
                 f"{what}: outside {h._line[:160]}")
    cases = get("VS2_CLOCK_CASE")
    need(rule, [(r.label, r.child) for r in cases] == list(zip(("alone", "first", "during"), kids)),
         f"cases {[(r.label, r.child) for r in cases]}")
    for r, view in zip(cases, ("before", "answer", "before")):
        holds(rule, r, ready=1, kept=-1, still=1, view=view, child_kept="-1/-1", reaped=1, ok=1)
    holds(rule, one(rule, "VS2_CLOCK_END"), good=3, released=1)


def order_case(need, holds, one, get, num, s, t, child, arch):
    """VM-COW-ORDER1: returns the children of init's two failed forks. Every line of a case lies
    between its line and the one before, and each is bound to the case's hold, tasks, CPUs, address
    spaces and addresses. Who is who comes from the log: S and T from the placement, each child and
    both address spaces from the kernel's own line about the fork that made it."""
    rule = "ORDER"
    labels = ["store", "early", "late"] + (["race"] if t else [])
    kids = [child.get(k, "?") for k in ["ORDER_store"] + OVERLAPPED + (["ORDER_race"] if t else [])]
    cases = get("VS2_ORDER_CASE")
    if not need(rule, [(r.label, r.child) for r in cases] == list(zip(labels, kids)),
                f"cases {[(r.label, r.child) for r in cases]}"):
        return []
    holds(rule, one(rule, "VS2_ORDER_END"), cases=len(labels), good=len(labels), released=1)
    held, faults = get("VS2_ORDER_HOLD"), get("VS2_FAULT_INJECTED")
    phases = ["Protected", "Protected", "AfterClone", "Protected"][: len(labels)]
    if not need(rule, [h.phase for h in held] == phases, f"holds {[h.phase for h in held]}"):
        return []
    # A hold has a number and an interval of its own, whichever case it is for.
    every = sorted(get("VS2_HOLD") + get("VS2_CLOCK_HOLD") + held + get("VS2_RECV_HOLD"), key=lambda h: h._n)
    ids = [num(h, "id") for h in every]
    need(rule, ids == list(range(ids[0], ids[0] + len(ids))), f"hold numbers {ids}")
    for a, b in zip(every, every[1:]):
        need(rule, num(a, "open_ns") < num(a, "close_ns") <= num(b, "open_ns") < num(b, "close_ns"),
             f"holds {a.id} and {b.id} are at the same time")
    start, gone = one(rule, "VS2_CLOCK_END")._n, []
    for case, label, kid, h in zip(cases, labels, kids, held):
        def inside(name, **kw):
            return [r for r in get(name, **kw) if start < r._n < case._n]

        def only(name, **kw):
            got = inside(name, **kw)
            need(rule, len(got) == 1, f"{label}: {name} {kw}: {len(got)} lines, not 1")
            return got[0] if len(got) == 1 else Rec(_n=-1, _line=f"(no {name} {kw})")

        def in_order(*recs):
            for a, b in zip(recs, recs[1:]):
                need(rule, 0 <= a._n < b._n, f"{label}: out of order: {a._line[:120]} -- {b._line[:120]}")

        def page(tag, tid, **kw):
            got = only("VS2_PAGES", tag=tag, tid=tid)
            holds(rule, got, **kw)
            m = re.fullmatch(r"([01])/([01])/([0-9a-f]+),([01])/([01])/([0-9a-f]+)", got.pages)
            need(rule, m, f"{label}: the pages {tag} of {tid}: {got._line[:160]}")
            m = m.groups() if m else "??????"
            return got, [(m[:2], m[2]), (m[3:5], m[5])]

        def store(tid, n, **kw):
            """The one private copy that a store by `tid` made of page n, on both lines about it."""
            who = dict(tid=tid, va=hex(CLK + n * PAGE))
            fault, copy = only("VS2_STORE_FAULT", **who), only("VM_COW_SPLIT_COMMITTED", **who)
            holds(rule, fault, outcome="committed", **kw)
            holds(rule, copy, acked=1, cpu=kw["cpu"], asid=kw["asid"])
            in_order(fault, copy)
            return fault, copy

        holds(rule, case, ready=1, refused=1, lost=-1, kept=-1, child_saw=-1, child_kept=-1, reaped=1, ok=1)
        holds(rule, h, cpu=0, parent=1, end="observed", sibling_cpu=1)
        # The fork that made the case's child: init's, or S's while init's is held.
        overlapped = "ORDER_" + label in OVERLAPPED
        born = only("FORK_TXN_COMMITTED", child_tid=kid)
        holds(rule, born, parent_tid=s if overlapped else 1)
        parent, theirs = born.parent_asid, born.child_asid
        need(rule, num(born, "parent_asid") > 0 and num(born, "child_asid") > 0 and parent != theirs,
             f"{label}: {born._line[:160]}")
        ours = one(rule, "VS2_FORK", why="ORDER_" + label)
        view, now = page(3, "1", cpu=0, asid=parent, hold=0)
        first, after = page(4, "1", cpu=0, asid=parent, hold=0)
        last, own = page(2, kid, cpu=born.cpu, asid=theirs, hold=0)
        torn = only("VS2_TEARDOWN", cnode=kid)
        holds(rule, torn, wrong=0)
        in_order(h, ours, view, first, last, torn, case)

        def fenced(tid, cpu, n):
            """The invalidation before a copy. On AArch64 nothing is left to ask: the clone
            broadcast it, and the line must not be there."""
            if arch == "aarch64":
                return []
            got = only("VS2_FENCED", tid=tid, va=hex(CLK + n * PAGE))
            holds(rule, got, cpu=cpu, hold=h.id, pending=1)
            return [got]

        asked = {"store": 1, "race": 2}.get(label, 0) if arch != "aarch64" else 0
        need(rule, len(inside("VS2_FENCED")) == asked, f"{label}: invalidations before a copy, not {asked}")
        sibling = dict(cpu=1, asid=parent, hold=h.id)
        copies = []
        if label == "store":
            fault, copy = store(s, 1, **sibling)
            seen_at, seen = page(1, s, **sibling)
            in_order(*fenced(s, 1, 1), fault, copy, seen_at, h, born, ours)
            copies = [copy]
            need(rule, seen == now and now[1] == (PRIVATE, copy.new_pa[2:]) and now[0][0] == SHARED,
                 f"{label}: {copy._line[:160]} and then {now}")
            given = [now[0][1], copy.old_pa[2:]]
        elif label == "race":
            # T's store faulted, was copied and is done while the copy for S's was in hand.
            fault, copy = store(t, 0, cpu=2, asid=parent, hold=h.id)
            hand = one(rule, "VS2_IN_HAND")
            holds(rule, hand, tid=s, cpu=1, va=hex(CLK), hold=h.id, stored_cpu=2)
            need(rule, num(h, "open_ns") <= num(hand, "begin_ns") < num(hand, "end_ns") <= num(h, "close_ns"),
                 f"{label}: outside the hold: {hand._line[:160]}")
            # S's copy was past the check for a page that is private already, so only the last one,
            # with the page in hand, can have sent it back.
            lost = only("VS2_STORE_FAULT", tid=s)
            holds(rule, lost, va=hex(CLK), outcome="overtaken", **sibling)
            refused = [r for r in inside("VM_COW_SPLIT_REFUSED", tid=s) if "va" in r]
            need(rule, len(refused) == 1, f"{label}: {len(refused)} refused copies of the sibling's")
            back = refused[0] if refused else Rec(_n=-1, _line="(none)")
            holds(rule, back, cpu=1, va=hex(CLK), reason="overtaken")
            seen_at, seen = page(1, s, **sibling)
            in_order(*fenced(s, 1, 0), *fenced(t, 2, 0), fault, copy, hand, lost, back, seen_at, h, born, ours)
            copies = [copy]
            need(rule, seen == now and now[0] == (PRIVATE, copy.new_pa[2:]) and now[1][0] == SHARED,
                 f"{label}: {copy._line[:160]} and then {now}")
            given = [copy.old_pa[2:], now[1][1]]
        else:
            given = [p[1] for p in now]
            need(rule, [p[0] for p in now] == [SHARED, SHARED],
                 f"{label}: init can write a page the sibling's child has: {now}")
            n = OVERLAPPED.index("ORDER_" + label)
            made = get("VS2_ORDER_FORK")[n]
            holds(rule, made, child=kid)
            need(rule, made._tid == s and num(h, "open_ns") <= num(made, "t0") < num(made, "t1") <= num(h, "close_ns"),
                 f"{label}: not inside the hold: {made._line[:160]}")
            step, name, phase = (("Shootdown", "FORK_TXN_UNWOUND", "shootdown"),
                                 ("Enqueue", "FORK_TXN_UNWOUND_PUBLISHED", "enqueue"))[n]
            failed = only("VS2_FAULT_INJECTED")
            holds(rule, failed, parent=1, step=step)
            u = only(name)
            dead = u.child_tid
            gone.append(dead)
            holds(rule, u, phase=phase)
            need(rule, re.search(r"Restored \{ child_runs: \d+, wp_runs: 0 \}", u._line) and dead != kid, u._line[:200])
            back = only("FORK_SPLIT_COW_ROLLBACK", parent_asid=parent)
            need(rule, "Restored {" in back._line and num(back, "child_asid") > 0
                 and back.child_asid not in (parent, theirs), back._line[:200])
            buried = only("VS2_TEARDOWN", cnode=dead)
            holds(rule, buried, wrong=0)
            if n == 0:
                # The unwind's line can be cut at 192 bytes, before its last value; the kernel says
                # on a line of its own that the reservation is cancelled, and which one it was.
                holds(rule, u, delegations_released=0, reservation_restored=1)
                need(rule, u.get("reservation_cancelled", "1") == "1", u._line[:200])
                kept, off = only("SPAWN_RESERVE_OK", tid=dead), only("SPAWN_RESERVATION_CANCELLED")
                holds(rule, off, tid=dead, pid=dead, generation=kept.generation, cnode_reaped=1)
                in_order(kept, h, failed, back, buried, off, u, ours)
            else:
                holds(rule, u, task_removed=1, cnode_reaped=1)
                need(rule, num(u, "delegations_released") > 0, u._line[:200])
                out, hidden = only("FORK_CHILD_PUBLISHED_SPLIT", tid=dead), only("FORK_CHILD_UNPUBLISHED_SPLIT")
                holds(rule, hidden, tid=dead, removed=1)
                in_order(h, out, failed, hidden, back, buried, u, ours)
            in_order(born, made, h)
        # Init stores to both, and the child after it: each to a frame of its own.
        for who, was, then, kw, edge in (("1", now, after, dict(cpu=0, asid=parent, hold=0), (view, first)),
                                         (kid, [(SHARED, g) for g in given], own,
                                          dict(cpu=born.cpu, asid=theirs, hold=0), (first, last))):
            for n in (0, 1):
                if was[n][0] == SHARED:
                    fault, copy = store(who, n, **kw)
                    in_order(edge[0], fault, copy, edge[1])
                    copies.append(copy)
                    got = (copy.old_pa[2:], copy.new_pa[2:])
                else:
                    got = (was[n][1], then[n][1])
                need(rule, then[n][0] == PRIVATE and got == (was[n][1], then[n][1])
                     and (was[n][0] == SHARED) == (then[n] != was[n]),
                     f"{label}: page {n} of {who}: {got}, {was[n]} -> {then[n]}")
        # Nobody else touched either page, and nothing was asked twice.
        two = [hex(CLK), hex(CLK + PAGE)]
        listed = [r for r in inside("VM_COW_SPLIT_COMMITTED") if r.va in two]
        need(rule, len(listed) == len(copies), f"{label}: {len(listed)} copies of the two pages, not {len(copies)}")
        need(rule, len(inside("VS2_STORE_FAULT")) == len(copies) + (label == "race"),
             f"{label}: {len(inside('VS2_STORE_FAULT'))} faults on the two pages")
        need(rule, len(inside("VS2_PAGES")) == 3 + (label in ("store", "race")), f"{label}: views of the two pages")
        need(rule, len({f for p in (after, own) for _, f in p} | set(given)) == 6,
             f"{label}: a frame twice: {given} {after} {own}")
        start = case._n
    need(rule, len([r for r in faults if r._n < start]) == 2, "two failed forks of init's")
    return gone


META, PAY, PAY_LEN, RCV_OP, NO_CAP = CLK + 256, CLK + PAGE - 16, 66, 0x5630, 2**64 - 1


def recv_case(need, holds, one, get, num, s, child, arch):
    """VM-COPYOUT2: sixteen receives, NR 2 and NR 5, into two pages a fork shares or has just been
    about to share. Each is made once and takes its own message, whole. The kernel half says what
    was asked, which route answered and what became of the pages; the caller, the bytes."""
    rule = "RECV"
    kids = [child.get("RECV_" + row[0], "?") for row in RECV_ROWS]
    # row, who, tid, the message it is owed
    owed = [(row, who, tid, which) for row, kid in zip(RECV_ROWS, kids)
            for who, tid, which in ((("sibling", s, 1) if row[0] in ("first", "during") else ("init", "1", 1)),
                                    ("child", kid, 2))]
    calls, metas = get("VS2_RECV_CALL"), get("VS2_RECV_META")
    traces, pages = get("VS2_RECV"), get("VS2_RECV_PAGES")
    shape = [(row[0], who, tid) for row, who, tid, _ in owed]
    for name, got in (("VS2_RECV_CALL", calls), ("VS2_RECV_META", metas)):
        need(rule, [(r.label, r.who, r._tid) for r in got] == shape, f"{name}: not one of each and in order: "
             f"{[(r.label, r.who, r._tid) for r in got]}")
    for name, got in (("VS2_RECV", traces), ("VS2_RECV_PAGES", pages)):
        need(rule, [r.tid for r in got] == [o[2] for o in owed],
             f"{name}: not one attempt each and in order: {[r.tid for r in got]}")
    held = get("VS2_RECV_HOLD")
    need(rule, [h.phase for h in held] == ["BeforeClone", "Protected"], f"holds {[h.phase for h in held]}")
    for h in held:
        holds(rule, h, cpu=0, parent=1, end="observed", sibling_cpu=1)
    need(rule, not get("IPC_RECV_USER_COMMIT_REFUSED"), "a receive was refused with its message in the queue")
    if not all(len(x) == len(owed) for x in (calls, metas, traces, pages)) or len(held) != 2:
        return
    given, last = None, one(rule, "VS2_ORDER_END")._n
    for (row, who, tid, which), call, m, t, p in zip(owed, calls, metas, traces, pages):
        label, nr, ticks, v2, grant = row
        what = f"{label} by {who}"
        need(rule, last < t._n < p._n < call._n < m._n, f"{what}: out of order")
        meta = (META, 40) if v2 else (0, 0)
        a = (*meta, 0) if nr == 2 else (ticks, *meta)
        holds(rule, t, nr=nr, ptr=hex(PAY), len=PAY_LEN, a3=hex(a[0]), a4=hex(a[1]), a5=hex(a[2]), result="ok", err=0)
        holds(rule, call, err=0, payload=which, meta="written" if v2 else "before", around=-1)
        holds(rule, m, exact=1)
        words = [int(w, 16) for w in m.words.split("/")] if re.fullmatch(r"[0-9a-f]+(/[0-9a-f]+){4}", m.words) else [-1] * 5
        carries = bool(grant and which == 1)
        if v2:
            # A message with a capability says so in its flags. Without one, the opcode stays before the bytes.
            owes = [1, 64 << 32 | 1 << 16 | RCV_OP, words[2], 2, 1] if carries else [1, PAY_LEN << 32, NO_CAP, 0, 1]
            need(rule, words == owes and (words[2] != NO_CAP) == carries, f"{what}: the metadata is {m.words}")
        lanes = f"0/{64 if carries else PAY_LEN}/{words[2]}" if v2 else f"1/{PAY_LEN}/{NO_CAP}"
        holds(rule, call, ret=lanes)
        try:
            was, now = ([tuple(x.split("/")) for x in p[k].split(",")] for k in ("before", "after"))
            assert len(was) == len(now) == 2 and all(len(x) == 3 for x in was + now)
        except (KeyError, AssertionError):
            need(rule, False, f"{what}: malformed: {p._line[:200]}")
            continue
        before = PRIVATE if label == "first" and who == "sibling" else SHARED
        need(rule, [x[:2] for x in was] == [before] * 2, f"{what}: the pages were {was}")
        made = [c for c in get("VS2_RECV_COPY", tid=tid) if last < c._n < t._n]
        if before == SHARED:
            need(rule, [(c.va, c.outcome, c.old_pa, c.new_pa) for c in made]
                 == [(hex(CLK + n * PAGE), "committed", "0x" + was[n][2], "0x" + now[n][2]) for n in (0, 1)],
                 f"{what}: {len(made)} copies: {[c._line[:120] for c in made]}")
            need(rule, all(now[n][:2] == PRIVATE and now[n][2] != was[n][2] for n in (0, 1)),
                 f"{what}: not private after it: {was} -> {now}")
        else:
            need(rule, now == was and not made, f"{what}: the pages changed: {was} -> {now}")
        # A child still has the frames its parent had at the fork.
        if who == "child":
            need(rule, given == [x[2] for x in was], f"{what}: {given} at the fork, {was} at its call")
        else:
            given = [x[2] for x in was]
        if who == "sibling":
            h = held[label == "during"]
            holds(rule, t, hold=h.id, cpu=1)
            need(rule, num(h, "open_ns") <= num(p, "begin_ns") <= num(p, "end_ns") <= num(h, "close_ns"),
                 f"{what}: outside {h._line[:160]}")
        else:
            holds(rule, t, hold=0)
        last = m._n
    cases = get("VS2_RECV_CASE")
    need(rule, [(r.label, r.child) for r in cases] == list(zip([row[0] for row in RECV_ROWS], kids)),
         f"cases {[(r.label, r.child) for r in cases]}")
    for r in cases:
        holds(rule, r, ready=1, mine=1, granted=1, view="message" if r.label == "first" else "before",
              child_around=-1, child_ok=1, still=1, empty=1, reaped=1, ok=1)
    holds(rule, one(rule, "VS2_RECV_END"), good=len(RECV_ROWS), released=1)


CUTOFF = 32  # the distinct objects a teardown used to give back
V_ORDINARY, V_EXCLUDED = 24, 12
DEBT = re.compile(r"(\d+):(\d+):(\d+):([01]):(\d+):(\d+)/(\d+)/(\d+):(?:(\d+)/(\d+)/(\d+)|gone),")


def teardowns(need, holds, one, get, ledger, excluded, num, tasks, q, init_side):
    rule = "TEARDOWN"
    rounds = get("VS2_TEARDOWN_ROUND")
    need(rule, [r.round for r in rounds] == ["0", "1"], f"rounds {[r.round for r in rounds]}")
    vs = [r.v for r in rounds]
    for r in rounds:
        holds(rule, r, ordinary=V_ORDINARY, excluded=V_EXCLUDED, twice=2, differs=-1, shared=-1,
              reaped=1, after=-1, written=-1, released=1, ok=1)
    # Each space once, and nothing lost or taken twice anywhere.
    torn = get("VS2_TEARDOWN")
    need(rule, sorted(r.cnode for r in torn) == sorted(tasks + vs),
         f"spaces {sorted(r.cnode for r in torn)}, not {sorted(tasks + vs)}")
    for r in torn:
        holds(rule, r, returned=r.memory, wrong=0, traced=int(r.cnode in vs + [q]))
    need(rule, not get("REAP_GRANT_REFS_REFUSED"), "a debit the object did not cover")
    checkpoints = get("VS2_LEDGER")
    for r in checkpoints:
        holds(rule, r, memory_refs=r.memory_slots, unmatched=0)
    need(rule, all(num(r, "memory_slots") > 0 for r in checkpoints), "a count of nothing")

    def debts(cnode):
        """The objects of one space in slot order: every one listed, once, whole."""
        head = one(rule, "VS2_TEARDOWN", cnode=cnode)
        out = []
        for r in get("VS2_DEBTS", cnode=cnode):
            need(rule, num(r, "from") == len(out), f"rows from {len(out)} are missing: {r._line[:120]}")
            whole = DEBT.sub("", r.get("rows", "?")) == ""
            need(rule, whole, f"malformed rows: {r._line[:200]}")
            for m in DEBT.finditer(r.get("rows", "")):
                v = [int(x) for x in m.groups() if x is not None]
                out.append(dict(zip(("id", "slot", "owed", "excluded", "pages"), v), at=len(out),
                                was=tuple(v[5:8]), now=tuple(v[8:11]) or None))
        need(rule, len(out) == num(head, "distinct") and sum(d["owed"] for d in out) == num(head, "memory")
             and sum(d["excluded"] for d in out) == num(head, "excluded"),
             f"{len(out)} objects listed for {cnode}, not what {head._line[:160]} counts")
        need(rule, len({d["id"] for d in out}) == len(out), "an object listed twice")
        slots = [d["slot"] for d in out]
        need(rule, slots == sorted(set(slots)), "not in slot order")
        for d in out:
            caps, maps, pins = d["was"]
            left = (caps - d["owed"], maps, pins)
            need(rule, d["now"] == (left if any(left) else None), f"object {d['id']} of {cnode}: {d}")
        return out

    for r in rounds:
        t = 90 + 5 * num(r, "round")
        rows = debts(r.v)
        mine = [d for d in rows if d["excluded"]]
        need(rule, len(mine) == V_EXCLUDED and all(d["pages"] == 2 and d["at"] >= CUTOFF for d in mine),
             f"V's excluded objects are at {[d['at'] for d in mine]}")
        need(rule, sum(d["now"] is None and not d["excluded"] for d in rows) >= V_ORDINARY,
             "V's ordinary objects are gone")
        twice = [d for d in rows if d["owed"] == 2]
        need(rule, len(twice) == 2 and [d["excluded"] for d in twice] == [0, 1] and twice[1]["at"] >= CUTOFF,
             f"two objects held twice, not {twice}")
        kept = [d for d in mine if d["now"]]
        need(rule, len(kept) == 1 and kept[0]["now"] == (1, 2, 0), f"init's share: {kept}")
        ids = {str(d["id"]) for d in mine}
        share = {str(d["id"]) for d in kept}
        others = set(excluded(t))
        need(rule, set(excluded(t + 1)) == others | ids, "all twelve lived with V")
        need(rule, set(excluded(t + 2)) == others | share, "init's share outlived V, alone")
        need(rule, set(excluded(t + 3)) == others, "and went with init's release")
        # Capacity: what is left over is init's side's own copy-on-write pages, to the frame.
        first, last = ledger(rule, t), ledger(rule, t + 3)
        copies = [c for c in private_copies(get)
                  if first._n < c._n < last._n and c.tid in init_side]
        for key, sign in (("objects", 1), ("slots", 1), ("free_frames", -1)):
            need(rule, sign * (num(last, key) - num(first, key)) == len(copies),
                 f"round {r.round}: {key} {first.get(key)} -> {last.get(key)} with {len(copies)} copies")
        holds(rule, last, excluded=first.excluded, transfers=first.transfers, tasks=first.tasks,
              cnodes=first.cnodes)
    # L8 under pressure: the dead client's own objects are past the cutoff, and only B's are left.
    mine = [d for d in debts(q) if d["excluded"]]
    need(rule, len(mine) == 2 and all(d["at"] >= CUTOFF and d["now"] and d["now"][0] == 1 for d in mine),
         f"Q's objects: {mine}")


def proof(text):
    """One line per listed teardown: which objects lay past the cutoff, and what became of them."""
    recs = records(text)
    for head in (r for r in recs if r._name == "VS2_TEARDOWN" and r.traced == "1"):
        rows = [m for r in recs if r._name == "VS2_DEBTS" and r.cnode == head.cnode
                for m in DEBT.findall(r.get("rows", ""))]
        past = rows[CUTOFF:]
        x = next((m for m in past if m[3] == "1"), None)
        print(f"TEARDOWN_PROOF cnode={head.cnode} references={head.memory} distinct={head.distinct} "
              f"past_cutoff={len(past)} past_cutoff_gone={sum(m[8] == '' for m in past)} "
              f"excluded_past_cutoff={sum(m[3] == '1' for m in past)} "
              + (f"example=object:{x[0]},slot:{x[1]},before:{x[5]}/{x[6]}/{x[7]},"
                 f"after:{'/'.join(x[8:11]) if x[8] else 'gone'} " if x else "") + f"returned={head.returned}")


def excerpt(text):
    """The lines the grader reads, for a fixture."""
    return "\n".join(r._line for r in records(text)) + "\n"


FIXTURES = Path(__file__).parent / "fixtures" / "vm-shared2"
# Another CPU's lines can come between the two about one unwind.
GAP = r"(?:(?!SPAWN_RESERVATION_|FORK_TXN_UNWOUND).*\n)*"
# rule: (what it stands for, regex, replacement), each applied to the first match of a passing log.
MUTATIONS = [
    ("SETUP", "the backend is not placed", r"(VS2_PLACE .*home=)1", r"\g<1>0"),
    ("DONE", "a case fails", r"(case=L6 ok=)1", r"\g<1>0"),
    ("DONE", "a case line is lost", r"USER_LOG tid=1 msg=VS2_CASE case=L3 ok=1\n", ""),
    ("DONE", "a case line comes twice", r"(USER_LOG tid=1 msg=VS2_CASE case=L3 ok=1\n)", r"\1\1"),
    ("DONE", "a helper failed", r"(USER_LOG tid=1 msg=VS2_CLEAN)", r"USER_LOG tid=1 msg=VS2_SEND_FAIL va=0x0 err=x\n\1"),
    ("CHILD", "an excluded page in a child", r"(VS2_VIEW tag=1 tid=1\d{4} .*excluded_pages=)0", r"\g<1>1"),
    ("CHILD", "a child finds something in the hole", r"(why=L2 .*holes=)fffff", r"\1ff1ff"),
    ("RETURN", "a refusal taken for child 7", r"(why=L5_region child=)-1", r"\g<1>7"),
    ("RETURN", "an epoch step missed", r"(why=enqueue child=-1 epoch=)2", r"\g<1>1"),
    ("L1", "a WRITE differs", r"(label=child_alive reg=1 wrote=)-1", r"\g<1>0"),
    ("L1", "a READ is not seen", r"(label=child_alive reg=2 .*seen=)-1", r"\g<1>4096"),
    ("L1", "excluded pages write-protected", r"(VS2_VIEW tag=1 tid=1 .*writable_pages=)5", r"\g<1>0"),
    ("L2", "the child could reach the frame", r"(VS2_BORN why=L2 .*holes=)fffff", r"\g<1>11111"),
    ("L2", "the READ is lost", r"(VS2_L2 .*before_gate=-1 seen=)-1", r"\g<1>0"),
    ("L2", "not held across the fork", r"(VS2_L2 .*held_across=)1", r"\g<1>0"),
    ("L3", "the child's bytes at the backend", r"(VS2_L3 .*wrote=)-1", r"\g<1>0"),
    ("L4", "an excluded capability", r"(VS2_L4 .* excluded=)0", r"\g<1>1"),
    ("L4", "by identity", r"(VS2_VIEW tag=4 .*excluded_caps=)0", r"\g<1>1"),
    ("L5", "a refusal missing", r"FORK_PENDING_TRANSFER_REFUSED .*\n", ""),
    ("L5", "for another object", r"(FORK_PENDING_TRANSFER_REFUSED .*object=)\d+", r"\g<1>1"),
    ("L5", "drained twice", r"(VS2_L5_REGION .*then_empty=)1", r"\g<1>0"),
    ("L5", "the capability-only transfer has a pin", r"(VS2_OBJECT tag=52 .*excluded=1 .*pins=0\n(?:VS2_OBJECT tag=52 .*\n)*VS2_OBJECT tag=52 .*pins=)0", r"\g<1>1"),
    ("L5", "the transfer went away", r"(VS2_LEDGER tag=51 .*envelopes=)1", r"\g<1>0"),
    ("L6", "a hold ended by its bound", r"(VS2_HOLD .*end=)observed", r"\1bound"),
    ("L6", "the sibling on the same CPU", r"(VS2_HOLD .*sibling_cpu=)1", r"\g<1>0"),
    ("L6", "a cycle outside its hold", r"(VS2_HOLD .*close_ns=)\d+", r"\g<1>1"),
    ("L6", "a cycle not exact", r"(VS2_S .*ok=)1", r"\g<1>0"),
    ("CLOCK", "refused, as before the repair", r"(VS2_CLOCK tid=1 .*result=)ok\n", r"\1refused\nVS2_CLOCK_REFUSED tid=1 cpu=0 err=PageFault\n"),
    ("CLOCK", "a refusal hidden by a retry", r"(USER_LOG tid=\d+ msg=VS2_S n=)", r"VS2_CLOCK_REFUSED tid=10001 cpu=1 err=PageFault\n\1"),
    ("CLOCK", "an attempt lost", r"VS2_CLOCK tid=.*\n", ""),
    ("CLOCK", "an attempt twice", r"(VS2_CLOCK tid=.*\n)", r"\1\1"),
    ("CLOCK", "a call lost", r"USER_LOG tid=1 msg=VS2_CLOCK_CALL label=mixed .*\n", ""),
    ("CLOCK", "a call twice", r"(USER_LOG tid=1 msg=VS2_CLOCK_CALL label=one .*\n)", r"\1\1"),
    ("CLOCK", "a line cut short", r"(VS2_CLOCK tid=.*? after=\d/\d)/.*\n", "\\1\n"),
    ("CLOCK", "by another task", r"(VS2_CLOCK tid=)1 ", r"\g<1>3 "),
    ("CLOCK", "the page was writable already", r"(VS2_CLOCK tid=1 .*before=)0/1", r"\g<1>1/0"),
    ("CLOCK", "only read-only, not copy-on-write", r"(VS2_CLOCK tid=1 .*before=)0/1", r"\g<1>0/0"),
    ("CLOCK", "written in the shared frame", r"(VS2_CLOCK tid=1 .*before=0/1/)([0-9a-f]+)(,.* after=)1/0/[0-9a-f]+", r"\1\2\g<3>1/0/\2"),
    ("CLOCK", "no real copy", r"VS2_CLOCK_COPY .*va=0x3a680000 .*\n", ""),
    ("CLOCK", "another frame than the copy's", r"(VS2_CLOCK_COPY .*va=0x3a680000 .*new_pa=)0x[0-9a-f]+", r"\g<1>0x1000"),
    ("CLOCK", "an error lane", r"(VS2_CLOCK_CALL label=one .*ret0=)0", r"\g<1>8"),
    ("CLOCK", "not normalized", r"(VS2_CLOCK_CALL label=one .*nsec=)\d+", r"\g<1>1000000000"),
    ("CLOCK", "outside its interval", r"(VS2_CLOCK_CALL label=one .*sec=)\d+( nsec)", r"\g<1>0\2"),
    ("CLOCK", "the child saw a part", r"(VS2_CLOCK_CASE label=during .*view=)before", r"\1torn"),
    ("CLOCK", "the child saw the later write", r"(VS2_CLOCK_CASE label=during .*view=)before", r"\1answer"),
    ("CLOCK", "the child missed the earlier write", r"(VS2_CLOCK_CASE label=first .*view=)answer", r"\1before"),
    ("CLOCK", "the child's other bytes", r"(VS2_CLOCK_CASE label=alone .*child_kept=)-1", r"\g<1>4088"),
    ("CLOCK", "a hold ended by its bound", r"(VS2_CLOCK_HOLD .*end=)observed", r"\1bound"),
    ("CLOCK", "the call was not in the hold", r"(VS2_CLOCK_HOLD .*open_ns=)\d+", r"\g<1>99999999999999"),
    ("CLOCK", "both on one CPU", r"(VS2_CLOCK_HOLD .*sibling_cpu=)1", r"\g<1>0"),
    ("CLOCK", "an overlap missing", r"VS2_CLOCK_HOLD .*phase=Protected.*\n", ""),
    ("ORDER", "the sibling's store lost", r"(VS2_ORDER_CASE label=store .*lost=)-1", r"\g<1>4608"),
    ("ORDER", "the child sees a later store", r"(VS2_ORDER_CASE label=early .*child_saw=)-1", r"\g<1>64"),
    ("ORDER", "a page writable again under the child", r"(VS2_PAGES tag=3 tid=1 .*pages=)0/1(/[0-9a-f]+,0/1)", r"\g<1>1/0\2"),
    ("ORDER", "the child has another frame", r"(VS2_PAGES tag=3 tid=1 .*pages=0/1/)[0-9a-f]+(,0/1)", r"\g<1>1000\2"),
    ("ORDER", "a store without a fault", r"VS2_STORE_FAULT tid=1 .*\n", ""),
    ("ORDER", "a store without a copy", r"(VS2_STORE_FAULT tid=1 .*va=0x3a680000 .*\n(?:.*\n)*?)VM_COW_SPLIT_COMMITTED cpu=\d tid=1 .*va=0x3a680000 .*\n", r"\1"),
    ("ORDER", "the store outside the hold", r"(VS2_STORE_FAULT tid=\d+ cpu=1 .*hold=)\d+", r"\g<1>0"),
    ("ORDER", "the store on the fork's CPU", r"(VS2_STORE_FAULT tid=\d+ cpu=)1", r"\g<1>0"),
    ("ORDER", "one frame for two", r"(VS2_PAGES tag=2 .*pages=1/0/)([0-9a-f]+)(,1/0/)[0-9a-f]+", r"\1\2\3\2"),
    ("ORDER", "a hold ended by its bound", r"(VS2_ORDER_HOLD .*end=)observed", r"\1bound"),
    ("ORDER", "a hold lost", r"VS2_ORDER_HOLD .*phase=AfterClone.*\n", ""),
    ("ORDER", "the forks did not overlap", r"(VS2_ORDER_FORK .*t1=)\d+", r"\g<1>99999999999999"),
    ("ORDER", "the first fork did not fail", r"VS2_FAULT_INJECTED parent=1 step=Shootdown\n", ""),
    ("ORDER", "its unwind is missing", r"FORK_TXN_UNWOUND child_tid=\d+ phase=shootdown .*\n", ""),
    ("ORDER", "a case lost", r"USER_LOG tid=1 msg=VS2_ORDER_CASE label=late .*\n", ""),
    ("ORDER", "a case twice", r"(USER_LOG tid=1 msg=VS2_ORDER_CASE label=late .*\n)", r"\1\1"),
    ("FIELDS", "a field twice", r"(VS2_PAGES tag=4 tid=1 )(cpu=\d )", r"\1cpu=7 \2"),
    ("ORDER", "a copy that not every CPU answered", r"@(VM_COW_SPLIT_COMMITTED .*va=0x3a681000 .*acked=)1", r"\g<1>0"),
    ("ORDER", "a copy in another space", r"@(VM_COW_SPLIT_COMMITTED cpu=\d tid=\d+ asid=)\d+( va=0x3a681000 )", r"\g<1>99\2"),
    ("ORDER", "a copy on another CPU", r"@(VM_COW_SPLIT_COMMITTED cpu=)\d( tid=\d+ asid=\d+ va=0x3a681000 )", r"\g<1>3\2"),
    ("ORDER", "a fault in another space", r"@(VS2_STORE_FAULT tid=\d+ cpu=1 asid=)\d+", r"\g<1>99"),
    ("ORDER", "a fault after its copy", r"@(VS2_STORE_FAULT tid=1 .*\n)((?:(?!VM_COW_SPLIT_COMMITTED cpu=0 tid=1 ).*\n)*VM_COW_SPLIT_COMMITTED cpu=0 tid=1 .*\n)", r"\2\1"),
    ("ORDER", "a page view of another space", r"@(VS2_PAGES tag=2 tid=\d+ cpu=\d asid=)\d+", r"\g<1>99"),
    ("ORDER", "the pages seen before the stores", r"@((?:VS2_STORE_FAULT tid=1 .*\n(?:.*\n)*?))(VS2_PAGES tag=4 tid=1 .*\n)", r"\2\1"),
    ("ORDER", "two holds with one number", r"@(VS2_ORDER_HOLD id=)\d+( phase=AfterClone )", r"\g<1>1\2"),
    ("ORDER", "two holds at once", r"@(VS2_ORDER_HOLD .*phase=AfterClone .*open_ns=)\d+", r"\g<1>1"),
    ("ORDER", "the reservation not given back", r"@(FORK_TXN_UNWOUND child_tid=\d+ phase=shootdown .*reservation_restored=)1", r"\g<1>0"),
    ("ORDER", "the reservation not cancelled", r"@SPAWN_RESERVATION_CANCELLED .*\n(" + GAP + r"FORK_TXN_UNWOUND child_tid=\d+ phase=shootdown )", r"\1"),
    ("ORDER", "another reservation cancelled", r"@(SPAWN_RESERVATION_CANCELLED tid=\d+ generation=)\d+( .*\n" + GAP + r"FORK_TXN_UNWOUND child_tid=\d+ phase=shootdown )", r"\g<1>7\2"),
    ("ORDER", "unwound before it is cancelled", r"@(SPAWN_RESERVATION_CANCELLED .*\n)(" + GAP + r"FORK_TXN_UNWOUND child_tid=\d+ phase=shootdown .*\n)", r"\2\1"),
    ("ORDER", "the child not removed", r"@(FORK_TXN_UNWOUND_PUBLISHED .*task_removed=)1", r"\g<1>0"),
    ("ORDER", "the child's space not removed", r"@(FORK_TXN_UNWOUND_PUBLISHED .*cnode_reaped=)1", r"\g<1>0"),
    ("ORDER", "its teardown lost", r"@VS2_TEARDOWN cnode=\d+ .*\n(SPAWN_RESERVATION_CANCELLED .*\n" + GAP + r"FORK_TXN_UNWOUND child_tid=\d+ phase=shootdown )", r"\1"),
    ("ORDER", "a partial undo that writes", r"@(FORK_TXN_UNWOUND child_tid=\d+ phase=shootdown .*wp_runs: )0", r"\g<1>3"),
    ("ORDER", "the child is someone else's", r"@(FORK_TXN_COMMITTED parent_tid=)(?!1 )\d+", r"\g<1>1"),
    ("RECV", "refused, as before the repair", r"(VS2_RECV tid=1 .*result=)ok err=0", r"\1refused err=8"),
    ("RECV", "a message lost and the next one taken", r"(VS2_RECV_CALL label=plain who=init .*payload=)1", r"\g<1>2"),
    ("RECV", "the child got the first message again", r"(VS2_RECV_CALL label=v2 who=child .*payload=)2", r"\g<1>1"),
    ("RECV", "a part of the payload", r"(VS2_RECV_CALL label=timed who=init .*payload=)1", r"\g<1>-1"),
    ("RECV", "a byte beside the output", r"(VS2_RECV_CALL label=poll who=child .*around=)-1", r"\g<1>256"),
    ("RECV", "the metadata is missing", r"(VS2_RECV_CALL label=poll_v2 who=init .*meta=)written", r"\1before"),
    ("RECV", "metadata of another length", r"(VS2_RECV_META label=poll_v2 who=init words=1/)4200000000", r"\g<1>4000000000"),
    ("RECV", "the capability was lost", r"(VS2_RECV_META label=v2 who=init words=1/4000015630/)[0-9a-f]+", r"\g<1>ffffffffffffffff"),
    ("RECV", "the register names another capability", r"(VS2_RECV_CALL label=v2 who=init .*ret=0/64/)\d+", r"\g<1>7"),
    ("RECV", "an error lane", r"(VS2_RECV_CALL label=during who=sibling .*err=)0", r"\g<1>8"),
    ("RECV", "an attempt lost", r"VS2_RECV tid=.*\n", ""),
    ("RECV", "an attempt twice", r"(VS2_RECV tid=.*\n)", r"\1\1"),
    ("RECV", "a call twice", r"(USER_LOG tid=1 msg=VS2_RECV_CALL label=poll .*\n)", r"\1\1"),
    ("RECV", "a refusal hidden by a retry", r"(VS2_RECV tid=1 .*\n)", r"IPC_RECV_USER_COMMIT_REFUSED tid=1 err=WouldBlock taken=0\n\1"),
    ("RECV", "another number", r"(VS2_RECV tid=1 .* nr=)2", r"\g<1>5"),
    ("RECV", "metadata not asked for", r"(VS2_RECV tid=1 .*a3=)0x3a680100", r"\g<1>0x0"),
    ("RECV", "by another task", r"(VS2_RECV tid=)1 ", r"\g<1>3 "),
    ("RECV", "the page was writable already", r"(VS2_RECV_PAGES tid=1 .*before=)0/1", r"\g<1>1/0"),
    ("RECV", "written in the shared frame", r"(VS2_RECV_PAGES tid=1 .*before=0/1/)([0-9a-f]+)(,.* after=)1/0/[0-9a-f]+", r"\1\2\g<3>1/0/\2"),
    ("RECV", "no real copy", r"VS2_RECV_COPY .*\n", ""),
    ("RECV", "a copy that failed", r"(VS2_RECV_COPY .*outcome=)committed", r"\1refused_allocation"),
    ("RECV", "another frame than the copy's", r"(VS2_RECV_COPY .*new_pa=)0x[0-9a-f]+", r"\g<1>0x1000"),
    ("RECV", "the child saw a part", r"(VS2_RECV_CASE label=during .*view=)before", r"\1torn"),
    ("RECV", "the child saw the later output", r"(VS2_RECV_CASE label=during .*view=)before", r"\1message"),
    ("RECV", "the child missed the earlier output", r"(VS2_RECV_CASE label=first .*view=)message", r"\1before"),
    ("RECV", "the child's output here", r"(VS2_RECV_CASE label=timed_v2 .*still=)1", r"\g<1>0"),
    ("RECV", "a message left over", r"(VS2_RECV_CASE label=v2 .*empty=)1", r"\g<1>0"),
    ("RECV", "a case lost", r"USER_LOG tid=1 msg=VS2_RECV_CASE label=timed .*\n", ""),
    ("RECV", "a hold ended by its bound", r"(VS2_RECV_HOLD .*end=)observed", r"\1bound"),
    ("RECV", "the receive was not in the hold", r"(VS2_RECV_HOLD .*phase=Protected .*open_ns=)\d+", r"\g<1>99999999999999"),
    ("RECV", "both on one CPU", r"(VS2_RECV_HOLD .*sibling_cpu=)1", r"\g<1>0"),
    ("RECV", "an overlap missing", r"VS2_RECV_HOLD .*phase=Protected.*\n", ""),
    ("RECV", "pages cut short", r"(VS2_RECV_PAGES tid=1 .*after=.*),.*\n", "\\1\n"),
    ("ORDER", "pages cut short", r"(VS2_PAGES tag=4 .*),.*\n", "\\1\n"),
    ("L7", "a partial child", r"(VS2_LEDGER tag=73 .*cnodes=)\d+", r"\g<1>99"),
    ("L7", "an unwind missing", r"(VS2_LEDGER tag=70 .*\n(?:.*\n)*?)FORK_TXN_UNWOUND_PUBLISHED .*\n", r"\1"),
    ("L8", "reused too early", r"(VS2_LEDGER tag=82 .*\n(?:VS2_OBJECT tag=82 .*\n)*VS2_OBJECT tag=82 .*phys=)0x[0-9a-f]+", None),
    ("L8", "never reused", r"(VS2_OBJECT tag=81 .*caps=1 .*\n)", None),
    ("TEARDOWN", "a listed object lost", r"(VS2_DEBTS cnode=\d+ from=32 rows=)[^,]*,", r"\1"),
    ("TEARDOWN", "a line of objects lost", r"VS2_DEBTS cnode=\d+ from=36 .*\n", ""),
    ("TEARDOWN", "a line twice", r"(VS2_DEBTS cnode=\d+ from=36 .*\n)", r"\1\1"),
    ("TEARDOWN", "a line cut short", r"(VS2_DEBTS cnode=\d+ from=40 rows=.*?)/\d+[^/\n]*\n", "\\1\n"),
    ("TEARDOWN", "a reference not returned", r"(VS2_DEBTS cnode=\d+ from=32 rows=[^,]*:)[^:,]*,", r"\g<1>9/0/0,"),
    ("TEARDOWN", "a repeated slot returned once", r"(VS2_TEARDOWN .*excluded=12 returned=)\d+", r"\g<1>1"),
    ("TEARDOWN", "the total does not match", r"(VS2_TEARDOWN .*memory=)\d+( .*traced=1)", r"\g<1>1\2"),
    ("TEARDOWN", "a loss in a teardown not listed", r"(VS2_TEARDOWN .*wrong=)0( traced=0)", r"\g<1>1\2"),
    ("TEARDOWN", "a teardown lost", r"VS2_TEARDOWN cnode=.*\n", ""),
    ("TEARDOWN", "a teardown twice", r"(VS2_TEARDOWN cnode=.*\n)", r"\1\1"),
    ("TEARDOWN", "a refused debit", r"(VS2_TEARDOWN cnode=.*\n)", r"\1REAP_GRANT_REFS_REFUSED refs=1 first_object=9 owed=1 held=None\n"),
    ("TEARDOWN", "an object counts more than its slots", r"(VS2_LEDGER tag=93 .*unmatched=)0", r"\g<1>1"),
    ("TEARDOWN", "capacity not back", r"(VS2_LEDGER tag=93 .*free_frames=)\d+", r"\g<1>1"),
    ("TEARDOWN", "init's share went with V", r"VS2_OBJECT tag=92 .*maps=2 pins=0\n(?!VS2_OBJECT tag=92)", ""),
    ("TEARDOWN", "init's share outlived its release", r"(VS2_LEDGER tag=93 .*\n)", r"\1VS2_OBJECT tag=93 id=9999 excluded=1 phys=0x1000 pages=2 caps=1 maps=0 pins=0\n"),
    ("TEARDOWN", "a survivor lost its bytes", r"(VS2_TEARDOWN_ROUND .*after=)-1", r"\g<1>0"),
    ("TEARDOWN", "a round lost", r"USER_LOG tid=1 msg=VS2_TEARDOWN_ROUND round=1 .*\n", ""),
    ("L9", "another address", r"(PAGE_FAULT_UNHANDLED .*addr=)0x3a101000", r"\g<1>0x3a102000"),
    ("L9", "a second fault", r"(PAGE_FAULT_UNHANDLED .*\n)", r"\1\1"),
    ("INJECTED", "a probe lost", r"FUTEX_WAIT_SPLIT_DONE .*err=UserMemoryFault.*\n", ""),
    ("INJECTED", "another address", r"(FUTEX_WAIT_SPLIT_DONE .*addr=)973078528", r"\g<1>4096"),
    ("INJECTED", "by another task", r"(FUTEX_WAIT_SPLIT_DONE tid=)\d+( .*UserMemoryFault)", r"\g<1>3\2"),
    ("LEDGER", "an excluded object left", r"(VS2_LEDGER tag=10 .*excluded=)0", r"\g<1>1"),
    ("LEDGER", "an unexplained object", r"(VS2_OBJECT tag=10 .*phys=)0x[0-9a-f]+", r"\g<1>0x1000"),
]
# The third thread's case, on three CPUs.
THREE = [
    ("ORDER", "its store lost", r"(VS2_ORDER_CASE label=race .*lost=)-1", r"\g<1>1024"),
    ("ORDER", "its store needed no fault", r"VS2_STORE_FAULT tid=\d+ cpu=2 .*\n", ""),
    ("ORDER", "no copy was in hand", r"VS2_IN_HAND .*\n", ""),
    ("ORDER", "it never stored", r"(VS2_IN_HAND .*stored_cpu=)2", r"\g<1>-1"),
    ("ORDER", "two roles on one CPU", r"(VS2_IN_HAND .*stored_cpu=)2", r"\g<1>1"),
    ("ORDER", "the older copy was installed", r"(VS2_STORE_FAULT tid=\d+ cpu=1 asid=1 va=0x3a680000 .*outcome=)overtaken", r"\1committed"),
    ("ORDER", "no invalidation before the copy", r"VS2_FENCED tid=\d+ cpu=1 va=0x3a680000 .*\n", ""),
    ("ORDER", "the fork was over", r"(VS2_FENCED tid=\d+ cpu=1 va=0x3a680000 .*pending=)1", r"\g<1>0"),
    ("ORDER", "the copy in hand was sent back by an earlier check", r"@(VS2_STORE_FAULT tid=\d+ cpu=1 .*outcome=)overtaken", r"\1already_writable"),
    ("ORDER", "the refusal is missing", r"@VM_COW_SPLIT_REFUSED .*reason=overtaken .*\n", ""),
    ("ORDER", "the copy in hand belongs to another hold", r"@(VS2_STORE_FAULT tid=\d+ cpu=1 asid=1 va=0x3a680000 hold=)\d+", r"\g<1>11"),
    ("ORDER", "its copy not answered", r"@(VM_COW_SPLIT_COMMITTED cpu=2 tid=\d+ asid=1 va=0x3a680000 .*acked=)1", r"\g<1>0"),
    ("ORDER", "its copy in another space", r"@(VM_COW_SPLIT_COMMITTED cpu=2 tid=\d+ asid=)1( va=0x3a680000 )", r"\g<1>99\2"),
    ("ORDER", "its copy on another CPU", r"@(VM_COW_SPLIT_COMMITTED cpu=)2( tid=\d+ asid=1 va=0x3a680000 )", r"\g<1>0\2"),
    ("ORDER", "its fault in another space", r"@(VS2_STORE_FAULT tid=\d+ cpu=2 asid=)1( va=0x3a680000 )", r"\g<1>99\2"),
    ("ORDER", "its invalidation came after its copy", r"@(VS2_FENCED tid=\d+ cpu=2 .*\n)(VS2_STORE_FAULT tid=\d+ cpu=2 .*\n)", r"\2\1"),
    ("ORDER", "its copy came after the one in hand", r"@(VM_COW_SPLIT_COMMITTED cpu=2 tid=\d+ asid=1 va=0x3a680000 .*\n)(VS2_IN_HAND .*\n)", r"\2\1"),
    ("FIELDS", "two outcomes", r"@(VS2_STORE_FAULT tid=\d+ cpu=2 asid=1 va=0x3a680000 hold=\d+ )(outcome=committed)", r"\1outcome=overtaken \2"),
    ("ORDER", "the third thread is elsewhere", r"(VS2_PLACE parent=1 tid=\d+ want=2 home=)2", r"\g<1>1"),
]


def mutate(text, why, pattern, new):
    if pattern.startswith("@"):  # the first match after the clock cases, which use the same page
        at = text.index("VS2_CLOCK_END")
        out = mutate(text[at:], why, pattern[1:], new)
        return out and text[:at] + out
    if new is not None:
        out, n = re.subn(pattern, new, text, count=1)
        return out if n else None
    dead = re.findall(r"VS2_OBJECT tag=81 .*?phys=(0x[0-9a-f]+) pages=\d+ caps=1 ", text)
    if len(dead) != 2:
        return None
    if why == "reused too early":
        out, n = re.subn(pattern, lambda m: m.group(1) + dead[0], text, count=1)
        return out if n else None
    moved = text
    for k, phys in enumerate(dead):
        moved = re.sub(rf"(VS2_OBJECT tag=8[12] .*phys=){phys}", rf"\g<1>0x{0x700000 + k * 0x10000:x}", moved)
    return moved


def self_test():
    logs = sorted(FIXTURES.glob("*.txt"))
    assert logs, f"no fixture in {FIXTURES}"
    for path in logs:
        arch, _, cpus = path.stem.partition("-smp")
        smp = int(cpus or 2)
        good = path.read_text()
        assert grade(good, 0, arch, smp) == [], (arch, grade(good, 0, arch, smp)[:4])
        assert ("CORE", "core smoke rc=1") in grade(good, 1, arch, smp)
        for rule, why, pattern, new in MUTATIONS + (THREE if smp > 2 else []):
            bad = mutate(good, why, pattern, new)
            assert bad is not None and bad != good, (arch, rule, why, "changed nothing")
            got = {r for r, _ in grade(bad, 0, arch, smp)}
            assert rule in got, (arch, rule, why, got)
        # Nothing at all, and half a log, are not a pass.
        assert {"DONE", "L1", "L9", "LEDGER"} <= {r for r, _ in grade("", 0, arch, smp)}
        assert "DONE" in {r for r, _ in grade(good[: len(good) // 2], 0, arch, smp)}
        assert "TEARDOWN" in {r for r, _ in grade(good[: good.index("VS2_DEBTS") + 60], 0, arch, smp)}
        # A marker in the middle of another line is not a record.
        assert "DONE" in {r for r, _ in grade(good.replace("USER_LOG tid=1 msg=VS2_DONE", "x VS2_DONE"), 0, arch, smp)}
    print(f"self-test ok: {len(logs)} logs, {len(MUTATIONS)} mutations each, {len(THREE)} more with three CPUs")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("--excerpt", action="store_true", help="print the lines the grader reads")
    ap.add_argument("--arch", default="x86_64", choices=["x86_64", "aarch64", "riscv64"])
    ap.add_argument("--smp", type=int, default=2)
    ap.add_argument("--core-rc", type=int, default=1)
    ap.add_argument("log", nargs="?")
    args = ap.parse_args()
    if args.self_test:
        return self_test()
    text = Path(args.log).read_text(errors="replace")
    if args.excerpt:
        print(excerpt(text), end="")
        return
    fails = grade(text, args.core_rc, args.arch, args.smp)
    for rule, why in fails:
        print(f"[fail] {rule}: {why}")
    proof(text)
    failed = sorted({rule for rule, _ in fails})
    print(f"VM_SHARED2_GRADE arch={args.arch} smp={args.smp} result={'fail' if fails else 'ok'} "
          f"rules_failed={','.join(failed) or 'none'}")
    sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
