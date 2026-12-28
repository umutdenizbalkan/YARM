#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""VM-SHARED1: a small deterministic model of fork, frames, authority and registered I/O.

Every rule is a named switch in RULES (the proposal). A control flips exactly one switch and names
the one assertion that must then fire. See ASSUMPTIONS.md. This checks rules, not a kernel.
"""
import itertools
import json
import sys

RULES = dict(
    excl_skip_map=True,      # fork maps no page of an excluded object into the child
    excl_keep_parent=True,   # fork leaves the parent's excluded pages writable, unmarked
    excl_filter_caps=True,   # the child inherits no capability for an excluded object
    policy_on_object=True,   # the policy is read from the object at the capability step, not
                             # from the set of pages the clone saw
    policy_per_page=True,    # False: a merged run is judged by its first page
    refuse_queued=True,      # fork refuses while an excluded region is queued to an inherited endpoint
    flag_at_creation=True,   # False: existing memory may be marked excluded later
    ring_excluded=True,      # False: the ring page is SHARED with the child instead
    runtime_epoch=True,      # plain windows are refused after a fork ...
    epoch_on_failure=True,   # ... and after a failed one
    fork_needs_ack=True,     # an unacknowledged write-protect shootdown fails the fork
    reuse_checks_maps=True,  # a frame is reused only with no mapping, capability or pin
    reuse_needs_ack=True,    # an unacknowledged unmap keeps the frame held
    slot_quarantine=True,    # a timed-out staging slot is not reused until the writer is done
    snapshot_quiesced=True,  # a snapshot copy excludes writers
    owner_checked=True,      # the backend serves the registering process only
)
PAGE = 4          # words per page; enough to tell torn from whole


class Violation(Exception):
    def __init__(self, name, detail=""):
        super().__init__(name + (": " + detail if detail else ""))
        self.name = name


class Refused(Exception):
    """An explicit error to the caller: never a violation."""


def check(name, ok, detail=""):
    if not ok:
        raise Violation(name, detail)


class Proc:
    def __init__(self, pid):
        self.pid, self.map, self.caps, self.recv = pid, {}, set(), set()
        self.stale = {}   # a remote CPU's cached translations: va -> (frame, writable)
        self.epoch = 0


class Model:
    def __init__(self, **flip):
        self.r = dict(RULES)
        assert set(flip) <= set(RULES), flip
        self.r.update(flip)
        self.data, self.owner_tag, self.free, self.held = {}, {}, [], set()
        self.obj, self.queue, self.procs = {}, [], {}
        self.nframe = self.nobj = self.npid = 0
        self.file, self.dev = {}, {}
        self.cow_breaks = self.shootdowns = self.allocs = 0

    # ── memory ──────────────────────────────────────────────────────────────────────────────
    def proc(self):
        self.npid += 1
        p = self.procs[self.npid] = Proc(self.npid)
        return p

    def frame(self, tag):
        if self.free:
            f = self.free.pop(0)
            live = [p.pid for p in self.procs.values()
                    if any(m[0] == f for m in p.map.values())
                    or any(s[0] == f for s in p.stale.values())]
            check("A_REUSE", not live, f"frame {f} reissued while reachable by {live}")
        else:
            self.nframe += 1
            f = self.nframe
        self.allocs += 1
        self.data[f] = [0] * PAGE
        self.owner_tag[f] = tag
        return f

    def create(self, p, vas, excluded=False):
        self.nobj += 1
        o = self.nobj
        frames = [self.frame(o) for _ in vas]
        self.obj[o] = dict(frames=frames, excl=excluded, pins=0)
        for va, f in zip(vas, frames):
            p.map[va] = [f, True, False]          # frame, writable, cow mark
        p.caps.add(o)
        return o

    def obj_of(self, f):
        return next((o for o, x in self.obj.items() if f in x["frames"]), None)

    def excl(self, f):
        o = self.obj_of(f)
        return o is not None and self.obj[o]["excl"]

    def mark_excluded_later(self, o):
        if self.r["flag_at_creation"]:
            raise Refused("the policy is fixed at creation")
        self.obj[o]["excl"] = True

    def grant(self, dst, o, vas, write=True):
        """An explicit send that the receiver maps."""
        for va, f in zip(vas, self.obj[o]["frames"]):
            dst.map[va] = [f, write, False]
        dst.caps.add(o)

    def map_by_cap(self, p, o, vas):
        """What a process can do with authority: send to itself and map."""
        if o not in p.caps or o not in self.obj:
            raise Refused("no capability")
        self.grant(p, o, vas)

    def load(self, p, va):
        if va not in p.map:
            raise Refused("fault: not mapped")
        return list(self.data[p.map[va][0]])

    def store(self, p, va, val, stale_cpu=False):
        val = [val] * PAGE if not isinstance(val, list) else val
        if stale_cpu and va in p.stale:
            f, w = p.stale[va]
            if w:
                self.data[f] = list(val)
                return
        if va not in p.map:
            raise Refused("fault: not mapped")
        m = p.map[va]
        if not m[1]:
            if not m[2]:
                raise Refused("fault: read-only")
            self.cow_breaks += 1
            old = m[0]
            new = self.frame(None)
            self.nobj += 1
            self.obj[self.nobj] = dict(frames=[new], excl=False, pins=0)
            p.caps.add(self.nobj)
            self.data[new] = list(self.data[old])
            p.map[va] = m = [new, True, False]
            self.reclaim()
        self.data[m[0]] = list(val)

    def reclaim(self):
        for o in list(self.obj):
            x = self.obj[o]
            mapped = any(m[0] in x["frames"] for p in self.procs.values() for m in p.map.values())
            capped = any(o in p.caps for p in self.procs.values()) or any(q[1] == o for q in self.queue)
            if self.r["reuse_checks_maps"]:
                gone = not (mapped or capped or x["pins"])
            else:
                gone = not capped
            if gone and not (set(x["frames"]) & self.held):
                self.free += x["frames"]
                del self.obj[o]

    def unmap(self, p, va, ack=True, cached=False):
        f = p.map.pop(va)[0]
        if cached:
            p.stale[va] = (f, True)
        if ack:
            p.stale.pop(va, None)
        elif self.r["reuse_needs_ack"]:
            self.held.add(f)

    def release(self, p, o, vas, ack=True, cached=False):
        """NR 4: unmap the caller's range, revoke the capability and every delegated copy."""
        frames = set(self.obj[o]["frames"])
        for va in vas:
            self.unmap(p, va, ack, cached)
        for q in self.procs.values():
            if o in q.caps:
                q.caps.discard(o)
                if q is not p:             # registered transfer mappings go; cloned ones stay
                    for va in [v for v, m in q.map.items() if m[0] in frames and not m[2]]:
                        del q.map[va]
        self.reclaim()

    def exit(self, p):
        p.map.clear()
        p.caps.clear()
        del self.procs[p.pid]
        self.reclaim()

    # ── fork, as separate steps so that others can run between them ───────────────────────────
    def fork_steps(self, p, st, ack=True, fail_at=None, cached=()):
        """A generator: each `next` performs one locked step. `st` receives the child or error."""
        p.epoch += 1

        def rollback(child, wp):
            self.procs.pop(child.pid, None)
            for va in wp:
                if va in p.map:            # permissions come back; frames do not
                    p.map[va][1], p.map[va][2] = True, False
            for va in list(p.stale):
                p.stale.pop(va)
            self.reclaim()
            if self.r["epoch_on_failure"]:
                p.epoch += 1
            else:
                p.epoch -= 1
            st["error"] = True

        # clone (one acquisition, preflight included)
        c = self.proc()
        wp, prev, head_excl = [], None, False
        for va in sorted(p.map):
            f, w, cow = p.map[va]
            ex = self.excl(f)
            if not self.r["policy_per_page"]:
                merged = prev is not None and va == prev[0] + 1 and f == prev[1] + 1 and w == prev[2]
                head_excl = head_excl if merged else ex
                prev = (va, f, w)
                ex = head_excl
            shared = ex and not self.r["ring_excluded"]
            if shared:
                c.map[va] = [f, w, False]
                continue
            if ex and self.r["excl_skip_map"] and self.r["excl_keep_parent"]:
                continue
            if not (ex and self.r["excl_skip_map"]):
                c.map[va] = [f, False, w or cow]
            if ex and self.r["excl_keep_parent"]:
                continue
            if w:
                if va in cached:
                    p.stale[va] = (f, True)
                p.map[va][1], p.map[va][2] = False, True
                wp.append(va)
        seen = {self.obj_of(m[0]) for m in p.map.values()}
        seen_excl = {o for o in seen if o and self.obj[o]["excl"]}
        yield "clone"
        # shootdown, no lock
        if wp:
            self.shootdowns += 1
            if ack:
                p.stale.clear()
            elif self.r["fork_needs_ack"]:
                rollback(c, wp)
                return
        yield "shootdown"
        if fail_at == "caps":
            rollback(c, wp)
            return
        # capabilities, then the queue
        caps = set(p.caps)
        if self.r["excl_filter_caps"]:
            if self.r["policy_on_object"]:
                caps = {o for o in caps if not self.obj[o]["excl"]}
            else:
                caps -= seen_excl
        c.caps, c.recv = caps, set(p.recv)
        yield "caps"
        if self.r["refuse_queued"] and any(
                self.obj[o]["excl"] and ep in c.recv for ep, o in self.queue):
            rollback(c, wp)
            return
        p.epoch += 1
        c.epoch = p.epoch
        st["child"] = c
        yield "publish"

    def fork(self, p, **kw):
        st = {}
        for _ in self.fork_steps(p, st, **kw):
            pass
        return st.get("child")

    # ── registered I/O: a window is (process, va, object, epoch, plain?) ───────────────────────
    def register(self, p, va, backend, bva):
        o = self.obj_of(p.map[va][0])
        self.grant(backend, o, [bva])
        return dict(pid=p.pid, va=va, bva=bva, b=backend, epoch=p.epoch, excl=self.obj[o]["excl"])

    def admit(self, p, w):
        if self.r["runtime_epoch"] and not w["excl"] and p.epoch != w["epoch"]:
            raise Refused("Forked")
        if self.r["owner_checked"] and p.pid != w["pid"]:
            raise Refused("NOT_OWNER")

    def backend_store(self, w, key):
        self.file[key] = self.load(w["b"], w["bva"])

    def backend_load(self, w, key):
        self.store(w["b"], w["bva"], list(self.file[key]))

    def write_io(self, p, w, key):
        self.admit(p, w)
        want = self.load(p, w["va"])
        self.backend_store(w, key)
        check("A_STALE_WRITE", self.file[key] == want, f"stored {self.file[key]} want {want}")

    def read_io(self, p, w, key):
        self.admit(p, w)
        self.backend_load(w, key)
        got = self.load(p, w["va"])
        check("A_STALE_READ", got == self.file[key], f"client sees {got} file {self.file[key]}")

    # ── what may never be true ─────────────────────────────────────────────────────────────────
    def child_cannot_reach(self, c, o, secret):
        """The child tries everything it holds: its mappings, its capabilities, its queues."""
        frames = set(self.obj[o]["frames"])
        for va in list(c.map):
            check("A_CHILD_SEES", self.load(c, va) != secret and c.map[va][0] not in frames,
                  f"mapping at {va}")
        for ep, q in list(self.queue):
            if ep in c.recv:
                self.queue.remove((ep, q))
                self.grant(c, q, [900 + i for i in range(len(self.obj[q]["frames"]))])
                check("A_CHILD_SEES", q != o, "took the queued region")
        try:
            self.map_by_cap(c, o, [800 + i for i in range(len(frames))])
        except Refused:
            return
        check("A_CHILD_SEES", False, "remapped with the inherited capability")

    def baseline(self):
        return (len(self.obj), len(self.queue), len(self.held),
                sum(len(p.map) for p in self.procs.values()))


OLD, NEW, FILE, SECRET = [1] * PAGE, [2] * PAGE, [3] * PAGE, [4] * PAGE


# ── cases: each returns the facts it observed, so that a vacuous pass is visible ──────────────────
def c01_ordinary_cow(m):
    p = m.proc()
    m.create(p, [0])
    m.store(p, 0, OLD)
    c = m.fork(p)
    m.store(p, 0, NEW)
    check("A_ISOLATION", m.load(c, 0) == OLD)
    m.store(c, 0, FILE)
    check("A_ISOLATION", m.load(p, 0) == NEW)
    return dict(child=m.load(c, 0)[0], parent=m.load(p, 0)[0], breaks=m.cow_breaks)


def c02_explicit_share(m):
    p = m.proc()
    c = m.fork(p)
    o = m.create(p, [0], excluded=True)
    m.grant(c, o, [5])
    m.store(p, 0, NEW)
    check("A_ISOLATION", m.load(c, 5) == NEW, "an explicit share must be shared")
    m.store(c, 5, FILE)
    return dict(parent=m.load(p, 0)[0], child=m.load(c, 5)[0])


def _io(m, excluded=True, vas=(0,)):
    p, b = m.proc(), m.proc()
    o = m.create(p, list(vas), excluded=excluded)
    m.store(p, vas[0], OLD)
    return p, b, o, m.register(p, vas[0], b, 100)


def c03_write_after_fork(m):
    p, b, o, w = _io(m)
    c = m.fork(p)
    m.store(p, 0, NEW)
    m.write_io(p, w, "f")
    return dict(file=m.file["f"][0], child=c is not None)


def c04_read_after_fork(m):
    p, b, o, w = _io(m)
    m.fork(p)
    m.store(p, 0, NEW)
    m.file["f"] = list(FILE)
    m.read_io(p, w, "f")
    return dict(window=m.load(p, 0)[0])


def c05_delayed_read_child_never_writes(m):
    p, b, o, w = _io(m)
    m.file["f"] = list(SECRET)
    m.admit(p, w)
    c = m.fork(p)
    m.backend_load(w, "f")                       # completes after the child exists
    check("A_STALE_READ", m.load(p, 0) == SECRET)
    m.child_cannot_reach(c, o, SECRET)
    try:
        m.load(c, 0)
        probe = "read"
    except Refused as e:
        probe = str(e)
    return dict(parent=m.load(p, 0)[0], child=probe)


def c06_delayed_write_old_new(m):
    p, b, o, w = _io(m)
    m.admit(p, w)                                # WRITE of OLD accepted
    c = m.fork(p)
    try:
        m.store(c, 0, NEW)                       # the child tries to change it
        child = "stored"
    except Refused as e:
        child = str(e)
    m.backend_store(w, "f")
    check("A_STALE_WRITE", m.file["f"] == OLD)
    m.store(p, 0, NEW)
    m.write_io(p, w, "g")
    return dict(first=m.file["f"][0], second=m.file["g"][0], child=child)


def c07_retained_authority(m):
    p, b, o, w = _io(m)
    m.map_by_cap(p, o, [7])                      # a second alias in the parent
    c = m.fork(p)
    m.store(p, 7, SECRET)
    m.child_cannot_reach(c, o, SECRET)
    return dict(child_maps=len(c.map), child_caps=len(c.caps), alias=m.load(p, 0)[0])


def c08_queued_region(m):
    p = m.proc()
    p.recv.add("ep")
    o = m.create(p, [0], excluded=True)
    m.store(p, 0, SECRET)
    m.queue.append(("ep", o))
    c = m.fork(p)
    if c is not None:
        m.child_cannot_reach(c, o, SECRET)
    m.queue.clear()                              # drained: the retry succeeds
    c2 = m.fork(p)
    m.child_cannot_reach(c2, o, SECRET)
    return dict(first="refused" if c is None else "forked", retry="forked")


def c09_mixed_run(m):
    p, b = m.proc(), m.proc()
    m.create(p, [0])                             # plain, then excluded, neighbours in both spaces
    o = m.create(p, [1], excluded=True)
    assert m.obj[o]["frames"][0] == p.map[0][0] + 1
    w = m.register(p, 1, b, 100)
    c = m.fork(p)
    m.store(p, 1, NEW)
    m.write_io(p, w, "f")
    m.child_cannot_reach(c, o, NEW)
    return dict(child_maps=len(c.map), file=m.file["f"][0])


def c10_late_marking(m):
    p, b, o, w = _io(m, excluded=False)
    m.fork(p)
    m.store(p, 0, NEW)                           # the page moved
    try:
        m.mark_excluded_later(o)
        w["excl"] = True
        marked = 1
    except Refused:
        marked = 0
    try:
        m.write_io(p, w, "f")
        io = "ok"
    except Refused as e:
        io = str(e)
    return dict(marked=marked, io=io)


def c11_plain_window_runtime_guard(m):
    p, b, o, w = _io(m, excluded=False)
    m.fork(p)
    m.store(p, 0, NEW)
    try:
        m.write_io(p, w, "f")
        io = "ok"
    except Refused as e:
        io = str(e)
    return dict(io=io, file="f" in m.file)


def c12_failed_fork_with_sibling_write(m):
    p, b, o, w = _io(m, excluded=False)
    e = m.create(p, [5], excluded=True)
    we = m.register(p, 5, b, 105)
    st = {}
    g = m.fork_steps(p, st, fail_at="caps")
    next(g)
    m.store(p, 0, NEW)                           # a sibling writes between clone and failure
    m.store(p, 5, NEW)
    for _ in g:
        pass
    assert st.get("error")
    m.write_io(p, we, "g")
    try:
        m.write_io(p, w, "f")
        io = "ok"
    except Refused as x:
        io = str(x)
    return dict(plain=io, excluded=m.file["g"][0], moved=m.cow_breaks)


def c13_failed_shootdown(m):
    p = m.proc()
    m.create(p, [0])
    m.store(p, 0, OLD)
    c = m.fork(p, ack=False, cached=(0,))
    if c is not None:
        m.store(p, 0, NEW, stale_cpu=True)       # another CPU still holds a writable translation
        check("A_ISOLATION", m.load(c, 0) == OLD, "write through a stale translation")
    m.store(p, 0, NEW)
    return dict(fork="refused" if c is None else "forked", parent=m.load(p, 0)[0])


def c14_unacked_release(m):
    p = m.proc()
    o = m.create(p, [0], excluded=True)
    m.release(p, o, [0], ack=False, cached=True)
    q = m.proc()
    m.create(q, [0])                             # must not get the frame back
    return dict(held=len(m.held), reused=len(m.free) == 0 and m.nframe == 1)


def c15_lifetime(m):
    base = m.baseline()
    p, b, o, w = _io(m)
    f = m.obj[o]["frames"][0]
    c = m.fork(p)
    m.exit(c)                                    # child cleanup leaves the window usable
    m.store(p, 0, NEW)
    m.write_io(p, w, "f")
    m.file["late"] = list(SECRET)
    m.admit(p, w)
    m.exit(p)                                    # the owner dies with a READ in flight
    x = m.proc()
    m.create(x, [0])
    m.store(x, 0, OLD)
    m.backend_load(w, "late")                    # the late write
    check("A_REUSE", m.load(x, 0) == OLD, "a late completion reached the new owner")
    alive = o in m.obj
    m.release(b, o, [100])                       # the backend's sweep
    y = m.proc()
    m.create(y, [0])
    reused = y.map[0][0] == f
    m.exit(x)
    m.exit(y)
    check("A_LEAK", m.baseline() == base, f"{m.baseline()} != {base}")
    return dict(alive_until_sweep=alive, reused_after=reused)


def c16_release_with_cloned_child(m):
    p = m.proc()
    o = m.create(p, [0])                         # plain: the child has a cloned page
    m.store(p, 0, OLD)
    c = m.fork(p)
    m.release(p, o, [0])                         # revokes the child's capability, not its page
    x = m.proc()
    m.create(x, [0])
    m.store(x, 0, NEW)
    check("A_ISOLATION", m.load(c, 0) == OLD)
    return dict(child=m.load(c, 0)[0], child_cap=o in c.caps)


def c17_ring(m):
    p, b = m.proc(), m.proc()
    o = m.create(p, [0], excluded=True)
    w = m.register(p, 0, b, 100)
    m.store(p, 0, [1, 0, 0, 0])                  # the parent publishes entry 1
    c = m.fork(p)
    try:
        m.store(c, 0, [9, 0, 0, 0])              # the child tries to publish
        child = "stored"
    except Refused as e:
        child = str(e)
    check("A_TWO_PRODUCERS", m.load(b, 100)[0] == 1, "the backend saw the child's entry")
    m.store(b, 100, [1, 1, 0, 0])                # the backend completes it
    check("A_STALE_READ", m.load(p, 0) == [1, 1, 0, 0], "the parent lost a completion")
    try:
        m.admit(c, w)
        rpc = "served"
    except Refused as e:
        rpc = str(e)
    check("A_CHILD_SERVED", rpc != "served")
    m.exit(c)
    m.store(p, 0, [2, 1, 0, 0])
    check("A_STALE_WRITE", m.load(b, 100)[0] == 2, "the parent's next entry is lost")
    return dict(child=child, rpc=rpc)


def c18_staging(m):
    """blkcache with two slots; sectors are PAGE words. A timed-out READ completes late."""
    P, Q, S = [11, 12, 13, 14], [21, 22, 23, 24], [7] * PAGE
    p, bc, bs = m.proc(), m.proc(), m.proc()
    o = m.create(p, [0], excluded=True)
    m.grant(bc, o, [100])
    s = m.create(bc, [200, 201], excluded=True)
    m.grant(bs, s, [300, 301])
    dev = {n: [n] * PAGE for n in range(1, 6)}
    slots = ["free", "free"]

    def take():
        i = slots.index("free")
        slots[i] = "busy"
        return i

    def write(sector):
        i = take()
        m.store(bc, 200 + i, m.load(bc, 100))
        dev[sector] = m.load(bs, 300 + i)
        slots[i] = "free"

    m.store(p, 0, P)
    write(3)
    c = m.fork(p)
    m.store(p, 0, Q)
    write(4)
    check("A_SECTOR", dev[3] == P and dev[4] == Q and dev[2] == [2] * PAGE and dev[5] == [5] * PAGE,
          str(dev))
    m.store(p, 0, S)
    i = take()                                   # READ 3, held by the block service past the deadline
    slots[i] = "quarantined" if m.r["slot_quarantine"] else "free"
    check("A_SECTOR", m.load(p, 0) == S, "a timed-out READ changed the client")
    j = take()                                   # READ 4
    m.store(bs, 300 + j, list(dev[4]))
    m.store(bs, 300 + i, list(dev[3]))           # the late write of READ 3 lands now
    m.store(bc, 100, m.load(bc, 200 + j))
    slots[j] = "free"
    check("A_SECTOR", m.load(p, 0) == Q, f"READ 4 returned {m.load(p, 0)}")
    slots[i] = "free"                            # fenced by the later exchange
    m.child_cannot_reach(c, o, Q)
    m.exit(c)
    m.release(p, o, [0])
    m.release(bc, s, [200, 201])
    check("A_LEAK", not m.obj and not bc.map and not bs.map and slots == ["free"] * 2,
          f"{m.obj} {bc.map} {bs.map} {slots}")
    return dict(s3=dev[3], s4=dev[4], objects=len(m.obj))


def c19_snapshot(m):
    """The rejected option: copy the page for the child while the backend may write it."""
    src, out = list(OLD), []
    for i in range(PAGE):
        if i == 2 and not m.r["snapshot_quiesced"]:
            src = list(NEW)                      # the backend's write lands mid-copy
        out.append(src[i])
    check("A_TORN", out in (OLD, NEW), str(out))
    return dict(copy=out)


# ── every interleaving of a fork with a sibling that registers and transfers ───────────────────────
def interleavings(m_factory):
    """Fork's steps (4) against a sibling: create, register, write+WRITE, READ, second WRITE."""
    paths = done = refused = 0
    sib = 5
    for slots in itertools.combinations(range(4 + sib), sib):
        for ack in (True, False):
            m = m_factory()
            p, b = m.proc(), m.proc()
            m.create(p, [0])                     # an ordinary page, so that a shootdown is owed
            st, w, step = {}, {}, 0
            g = m.fork_steps(p, st, ack=ack)
            for pos in range(4 + sib):
                if pos not in slots:
                    next(g, None)
                    continue
                if step == 0:
                    w["o"] = m.create(p, [5], excluded=True)
                elif step == 1:
                    w["w"] = m.register(p, 5, b, 100)
                elif step == 2:
                    m.store(p, 5, NEW)
                    m.write_io(p, w["w"], "f")
                elif step == 3:
                    m.file["g"] = list(SECRET)
                    m.read_io(p, w["w"], "g")
                else:
                    m.store(p, 5, SECRET)
                    m.write_io(p, w["w"], "h")
                step += 1
            for _ in g:
                pass
            paths += 1
            if st.get("child"):
                done += 1
                m.child_cannot_reach(st["child"], w["o"], SECRET)
            else:
                refused += 1
    return dict(paths=paths, forked=done, refused=refused)


def c20_race(m):
    return interleavings(lambda: Model(**{k: v for k, v in m.r.items() if RULES[k] != v}))


HOLE = "fault: not mapped"
CASES = {
    "c01_ordinary_cow": (c01_ordinary_cow, dict(child=3, parent=2, breaks=2)),
    "c02_explicit_share": (c02_explicit_share, dict(parent=3, child=3)),
    "c03_write_after_fork": (c03_write_after_fork, dict(file=2, child=True)),
    "c04_read_after_fork": (c04_read_after_fork, dict(window=3)),
    "c05_delayed_read_child_never_writes": (c05_delayed_read_child_never_writes,
                                            dict(parent=4, child=HOLE)),
    "c06_delayed_write_old_new": (c06_delayed_write_old_new, dict(first=1, second=2, child=HOLE)),
    "c07_retained_authority": (c07_retained_authority, dict(child_maps=0, child_caps=0, alias=4)),
    "c08_queued_region": (c08_queued_region, dict(first="refused", retry="forked")),
    "c09_mixed_run": (c09_mixed_run, dict(child_maps=1, file=2)),
    "c10_late_marking": (c10_late_marking, dict(marked=0, io="Forked")),
    "c11_plain_window_runtime_guard": (c11_plain_window_runtime_guard, dict(io="Forked", file=False)),
    "c12_failed_fork_with_sibling_write": (c12_failed_fork_with_sibling_write,
                                           dict(plain="Forked", excluded=2, moved=1)),
    "c13_failed_shootdown": (c13_failed_shootdown, dict(fork="refused", parent=2)),
    "c14_unacked_release": (c14_unacked_release, dict(held=1, reused=False)),
    "c15_lifetime": (c15_lifetime, dict(alive_until_sweep=True, reused_after=True)),
    "c16_release_with_cloned_child": (c16_release_with_cloned_child, dict(child=1, child_cap=False)),
    "c17_ring": (c17_ring, dict(child=HOLE, rpc="NOT_OWNER")),
    "c18_staging": (c18_staging, dict(s3=[11, 12, 13, 14], s4=[21, 22, 23, 24], objects=0)),
    "c19_snapshot": (c19_snapshot, dict(copy=OLD)),
    "c20_race": (c20_race, dict(paths=252, forked=126, refused=126)),
}
# one switch, the case that must catch it, and the one assertion that must fire there
CONTROLS = [
    ("excl_keep_parent", "c03_write_after_fork", "A_STALE_WRITE"),
    ("excl_keep_parent", "c04_read_after_fork", "A_STALE_READ"),
    ("excl_skip_map", "c05_delayed_read_child_never_writes", "A_CHILD_SEES"),
    ("excl_filter_caps", "c07_retained_authority", "A_CHILD_SEES"),
    ("refuse_queued", "c08_queued_region", "A_CHILD_SEES"),
    ("policy_per_page", "c09_mixed_run", "A_STALE_WRITE"),
    ("flag_at_creation", "c10_late_marking", "A_STALE_WRITE"),
    ("runtime_epoch", "c11_plain_window_runtime_guard", "A_STALE_WRITE"),
    ("epoch_on_failure", "c12_failed_fork_with_sibling_write", "A_STALE_WRITE"),
    ("fork_needs_ack", "c13_failed_shootdown", "A_ISOLATION"),
    ("reuse_needs_ack", "c14_unacked_release", "A_REUSE"),
    ("reuse_checks_maps", "c16_release_with_cloned_child", "A_REUSE"),
    ("ring_excluded", "c17_ring", "A_TWO_PRODUCERS"),
    ("owner_checked", "c17_ring", "A_CHILD_SERVED"),
    ("slot_quarantine", "c18_staging", "A_SECTOR"),
    ("snapshot_quiesced", "c19_snapshot", "A_TORN"),
    ("policy_on_object", "c20_race", "A_CHILD_SEES"),
]


def main():
    out, bad = dict(cases={}, controls=[]), 0
    for name, (fn, want) in CASES.items():
        try:
            got = fn(Model())
            ok = got == want
            out["cases"][name] = dict(ok=ok, observed=got, expected=want)
        except (Violation, Refused, AssertionError) as e:
            ok = False
            out["cases"][name] = dict(ok=False, error=repr(e), expected=want)
        bad += not ok
        print(f"CASE {name} ok={int(ok)} {out['cases'][name].get('observed', out['cases'][name].get('error'))}")
    for switch, case, want in CONTROLS:
        fired = "none"
        try:
            CASES[case][0](Model(**{switch: False}))
        except Violation as e:
            fired = e.name
        except (Refused, AssertionError) as e:
            fired = "unexpected:" + repr(e)
        ok = fired == want
        bad += not ok
        out["controls"].append(dict(switch=switch, case=case, want=want, fired=fired, ok=ok))
        print(f"CONTROL {switch} case={case} want={want} fired={fired} ok={int(ok)}")
    unused = set(RULES) - {c[0] for c in CONTROLS}
    bad += len(unused)
    print(f"MODEL cases={len(CASES)} controls={len(CONTROLS)} rules={len(RULES)} "
          f"rules_without_control={sorted(unused)} failures={bad}")
    if len(sys.argv) > 1:
        with open(sys.argv[1], "w") as f:
            json.dump(out, f, indent=1, sort_keys=True)
    return bad != 0


if __name__ == "__main__":
    sys.exit(main())
