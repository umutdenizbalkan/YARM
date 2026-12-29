# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""RISCV-CENSUS2 — evidence extraction and generic lifecycle verification for the RISC-V census.

This library is shared by scripts/riscv64-workload-obligations.py, which loads it by path (the
smoke runs Python with -I, so the script's own directory is not on sys.path). It has two layers.
The third layer, the workload declarations, lives in the obligations script.

1. Evidence (`Evidence`): one streaming pass over a boot log, keeping only the records the census
   reads, each with its line index. Lines are read as the baseline read them: universal newlines,
   a final record without its newline is dropped (a boot ended by its timeout can cut it), and
   empty lines are skipped. Each record class keeps the baseline's matching rule:
   * ANCHORED records start their line;
   * ANYWHERE records may follow other text on a line that is not a USER_LOG line, and are counted
     in `midline` when they do;
   * EXACT records are a whole line.
   USER_LOG records are kept only for the tags the caller names.
   The D2_RECV_WAITER_PUBLISH flood is reduced to each task's set of receive endpoints.

2. Generic verifiers: spawns, forks, exits, NR 6 deliveries along declared routes, parked sends,
   reaps, VFS lane proofs. Each appends `RULE: …` strings to `fails` and never counts one record
   for two obligations. Attribution is by identity wherever the kernel prints one: tid, endpoint,
   reply record index plus generation. Ordering is used only where it is causal or where it is one
   thread's program order (doc/KERNEL_UNLOCKING.md, RISCV-CENSUS2 §Limits); cross-CPU print order
   never identifies a record.
"""
import gzip
import re
from collections import Counter

DISPATCH = "YARM_LOCK_SPLIT_DISPATCH arch=riscv64 "
CORE_IMAGES = ("7", "8", "9", "11", "12")  # the ordinary spawn chain: one NR 29 spawn of each
_KV = re.compile(r"(\w+)=(\S+)")
_USER = re.compile(r"USER_LOG tid=(\d+) msg=(\S+)")
_NR = re.compile(r"nr=(\d+) ")

ANCHORED = ("IPCCALL_DELIVER_SPLIT_OK ", "IPCCALL_PARK_SPLIT_PUBLISHED ", "IPCCALL_QUEUED_SPLIT_ORDERING ",
            "IPCCALL_QUEUED_SPLIT_REFUSED ", "SPAWN_THREAD_SPLIT_OK ", "REPLY_CAP_RANK_SEAM_BEGIN ",
            "DISPATCH_POST_WORK_FAIL kind=blocked_waiter_reply_cap")
ANYWHERE = ("SPAWN_FROM_MO_OK ", "FORK_TXN_COMMITTED ", "EXIT_TASK_SYSCALL_DISPATCHED ",
            "EXIT_TASK_LIFECYCLE_TRANSITION ", "EXIT_TASK_CLAIM_RETIRED ", "QUEUE_ADVANCING_DISPATCH_DEFERRED ")
EXACT = ("RISCV_SPLIT_FINALIZE_OK nr=12 result=ok", "RISCV_SPLIT_FINALIZE_OK nr=31 result=ok",
         "DISPATCH_POST_WORK_DONE kind=blocked_waiter_reply_cap result=ok")
NRS = frozenset(("6", "12", "16", "29", "31"))  # the dispatch classes a workload may own


def kv(text):
    return dict(_KV.findall(text))


class Evidence:
    """The census-relevant records of one boot, from one pass."""

    def __init__(self, tags=(), substrings=()):
        self.tags = frozenset(tags)
        self.substrings = tuple(substrings)
        self.n = 0                       # complete, non-empty lines seen
        self.user = {}                   # tag -> [(index, tid, fields, body)]
        self.rec = {p: [] for p in ANCHORED + ANYWHERE}   # prefix -> [(index, fields)]
        self.exact = Counter()
        self.dispatch = {nr: [] for nr in NRS}            # nr -> [(index, stripped line)]
        self.recv = {}                   # tid -> {endpoint}: D2_RECV_WAITER_PUBLISH
        self.receivers = {}              # endpoint -> {tid}
        self.found = {s: [] for s in self.substrings}     # substring -> [(index, line)]
        self.midline = 0
        self.truncated = 0

    # ---- extraction ---------------------------------------------------------------------------
    @classmethod
    def from_path(cls, path, **kw):
        ev = cls(**kw)
        opener = gzip.open if path.endswith(".gz") else open
        with opener(path, "rt", errors="replace") as fh:
            ev.feed(fh)
        return ev

    @classmethod
    def from_lines(cls, lines, **kw):
        """For synthetic boots: every element is one complete line."""
        ev = cls(**kw)
        ev.feed(x + "\n" for x in lines)
        return ev

    def feed(self, stream):
        pending = None
        for raw in stream:
            if pending is not None:
                self._line(pending)
            pending = raw
        if pending is not None:
            if pending.endswith("\n"):
                self._line(pending)
            else:
                self.truncated = 1

    def _line(self, raw):
        x = raw.rstrip("\n")
        if not x:
            return
        i = self.n
        self.n += 1
        if "USER_LOG" in x:
            for m in _USER.finditer(x):
                tag = m.group(2)
                if tag in self.tags:
                    rest = x[m.end():]
                    if rest and rest[0] != " ":
                        continue
                    body = rest[1:]
                    self.user.setdefault(tag, []).append((i, m.group(1), kv(body), body))
        else:
            for p in ANYWHERE:
                j = x.find(p)
                if j >= 0:
                    self.rec[p].append((i, kv(x[j:])))
                    self.midline += j > 0
        if x.startswith(DISPATCH):
            m = _NR.match(x, len(DISPATCH))
            if m and m.group(1) in NRS:
                self.dispatch[m.group(1)].append((i, x.strip()))
        elif x.startswith("D2_RECV_WAITER_PUBLISH "):
            f = kv(x)
            t, ep = f.get("tid"), f.get("endpoint")
            self.recv.setdefault(t, set()).add(ep)
            self.receivers.setdefault(ep, set()).add(t)
        elif x.startswith(ANCHORED):
            for p in ANCHORED:
                if x.startswith(p):
                    self.rec[p].append((i, kv(x)))
                    break
        s = x.strip()
        if s in EXACT:
            self.exact[s] += 1
        for sub in self.substrings:
            if sub in x:
                self.found[sub].append((i, x))

    # ---- queries ------------------------------------------------------------------------------
    def users(self, tag):
        """[(tid, fields)] for `USER_LOG tid=T msg=TAG …`, in print order."""
        return [(t, f) for _, t, f, _ in self.user.get(tag, [])]

    def users_at(self, tag):
        return [(i, t, f) for i, t, f, _ in self.user.get(tag, [])]

    def raw_users(self, tag):
        return [(t, body) for _, t, _, body in self.user.get(tag, [])]

    def records(self, prefix):
        return [f for _, f in self.rec[prefix]]

    def records_at(self, prefix):
        return list(self.rec[prefix])

    def d(self, nr):
        return [x for _, x in self.dispatch[nr]]

    def d_at(self, nr):
        return list(self.dispatch[nr])


def one(seq, what, fails):
    if len(seq) != 1:
        fails.append(f"{what}: {len(seq)} records, expected exactly 1")
        return None
    return seq[0]


# ---- generic lifecycle verification --------------------------------------------------------------

def spawns(ev, named, fails, rule="SPAWN", refusals=0, dispatches=True):
    """Every successful NR 29 spawn of the boot is accounted for exactly once.
    * The core chain owns one spawn of each CORE_IMAGES image.
    * Each `named` (tid, image, who) owns exactly one spawn of its image.
    * No other spawn exists.
    With `dispatches`, the NR 29 dispatches must also be one `result=ok` per spawn plus exactly
    `refusals` `result=handled_err`; the shell's retired-set sum counts them independently, from the
    workload's declared extras. Returns the number of successful spawns."""
    oks = ev.records("SPAWN_FROM_MO_OK ")
    want = len(CORE_IMAGES) + len(named)
    if len(oks) != want:
        fails.append(f"{rule}: {len(oks)} successful NR 29 spawns, expected {want} (the core image's "
                     f"{len(CORE_IMAGES)} and {len(named)} the workload names)")
    rest = Counter((o.get("spawned_tid"), o.get("image_id")) for o in oks)
    for tid, image, who in named:
        mine = [o.get("image_id") for o in oks if o.get("spawned_tid") == tid]
        if mine != [image]:
            fails.append(f"{rule}: {who} {tid} is not exactly one image-{image} NR 29 spawn ({mine})")
        rest[(tid, image)] -= 1
    left = sorted(im for (t, im), c in rest.items() for _ in range(max(c, 0)))
    if len(oks) == want and left != sorted(CORE_IMAGES):
        fails.append(f"{rule}: the spawns the workload does not name are images {left}, not the core chain's "
                     f"{sorted(CORE_IMAGES)} once each")
    if dispatches:
        d29 = ev.d("29")
        ok29 = [x for x in d29 if re.fullmatch(DISPATCH + r"nr=29 cpu=\d+ result=ok", x)]
        err29 = [x for x in d29 if "result=handled_err" in x]
        if len(ok29) != want or len(err29) != refusals or len(d29) != len(ok29) + len(err29):
            fails.append(f"{rule}: NR 29 dispatches ok={len(ok29)} handled_err={len(err29)} total={len(d29)}, "
                         f"expected {want} ok and exactly {refusals} refusal(s)")
    return len(oks)


def forks(ev, pairs, fails, rule="FORK", refused=0):
    """Exactly one NR 12 `result=ok` dispatch, one finalization and one FORK_TXN_COMMITTED per
    declared (parent, child) fork, and nothing else. A refused fork is answered on the same route
    (`result=ok`: the error is in the caller's lanes), so a workload that forks to be `refused`
    owes that many more dispatches and finalizations, and one unwind record for each."""
    d12 = ev.d("12")
    bad = [x for x in d12 if not re.fullmatch(DISPATCH + r"nr=12 cpu=\d+ result=ok", x)]
    owed = len(pairs) + refused
    if len(d12) != owed or bad:
        fails.append(f"{rule}: NR 12 dispatches {d12}, expected exactly {owed} `result=ok`")
    fin = ev.exact["RISCV_SPLIT_FINALIZE_OK nr=12 result=ok"]
    if fin != owed:
        fails.append(f"{rule}: {fin} NR 12 finalizations, expected {owed}")
    unwound = len(ev.found.get("FORK_TXN_UNWOUND", ()))
    if unwound != refused:
        fails.append(f"{rule}: {unwound} unwound forks, expected {refused}")
    txn = sorted((str(x.get("parent_tid")), str(x.get("child_tid"))) for x in ev.records("FORK_TXN_COMMITTED "))
    if txn != sorted((str(a), str(b)) for a, b in pairs):
        fails.append(f"{rule}: committed forks {txn}, expected exactly {sorted(pairs)}")
    return len(d12)


def exit_records(ev, tid, cpu, fails, rule="EXIT", code="0"):
    """The kernel's own records of task `tid`'s one NR 16, dispatched on `cpu`:
    * exactly one EXIT_TASK_SYSCALL_DISPATCHED nr=16 result=ok;
    * one lifecycle transition syscall_returns=0 result=ok;
    * one exit claim with the declared code;
    * one exit switch deferred on the dispatch's CPU."""
    sd = [x for x in ev.records("EXIT_TASK_SYSCALL_DISPATCHED ") if x.get("tid") == tid]
    lt = [x for x in ev.records("EXIT_TASK_LIFECYCLE_TRANSITION ") if x.get("tid") == tid]
    cr = [x for x in ev.records("EXIT_TASK_CLAIM_RETIRED ") if x.get("tid") == tid]
    df = [x for x in ev.records("QUEUE_ADVANCING_DISPATCH_DEFERRED ")
          if x.get("tid") == tid and x.get("reason") == "exit_current_task_switch_required"]
    if len(sd) != 1 or (sd[0].get("nr"), sd[0].get("result")) != ("16", "ok"):
        fails.append(f"{rule}: tid {tid}: {len(sd)} EXIT_TASK_SYSCALL_DISPATCHED nr=16 result=ok")
    if len(lt) != 1 or (lt[0].get("syscall_returns"), lt[0].get("result")) != ("0", "ok"):
        fails.append(f"{rule}: tid {tid}: lifecycle transition {lt}")
    if len(cr) != 1 or cr[0].get("code") != code:
        fails.append(f"{rule}: tid {tid}: exit claim {cr}, expected one with code={code}")
    if len(df) != 1 or df[0].get("cpu") != cpu:
        fails.append(f"{rule}: tid {tid}: the exit switch was deferred on {[x.get('cpu') for x in df]}, "
                     f"not once on the dispatch's CPU {cpu}")


_EXIT = re.compile(DISPATCH + r"nr=16 cpu=(\d+) result=queue_advance_committed outgoing=(\d+) "
                   r"captured=0 committed=0 a0=\d+")


def exits(ev, owners, fails, rule="EXIT", owner_rule=None):
    """Every NR 16 dispatch is the one exit of a declared owner, and every owner exits exactly once.
    Each dispatch must be a committed queue advance that never captures the exiting frame
    (U9-EXIT1 §3), and each owner must have its own kernel exit records. `owners` is a list of
    tids, and a tid may not be listed twice. `owner_rule` maps a tid to the rule its own failures
    are reported under (default `rule`)."""
    owner_rule = owner_rule or {}
    d16 = ev.d("16")
    outs = []
    for x in d16:
        m = _EXIT.fullmatch(x)
        if not m:
            fails.append(f"{rule}: NR 16 dispatch with another disposition: {x}")
            outs.append((kv(x).get("outgoing"), None))
            continue
        outs.append((m.group(2), m.group(1)))
    if len(set(owners)) != len(owners):
        fails.append(f"{rule}: the workload names one exiting task twice ({owners})")
    if sorted(map(str, (o for o, _ in outs))) != sorted(map(str, owners)):
        fails.append(f"{rule}: NR 16 dispatches by {sorted(map(str, (o for o, _ in outs)))} ({len(d16)} lines), "
                     f"expected exactly one by each of {sorted(map(str, owners))}")
    for tid in dict.fromkeys(owners):
        r = owner_rule.get(tid, rule)
        mine = [cpu for o, cpu in outs if o == tid]
        if len(mine) != 1 or mine[0] is None:
            fails.append(f"{r}: tid {tid} has {len(mine)} NR 16 dispatches (cpus {mine}), expected exactly one "
                         f"`queue_advance_committed ... captured=0 committed=0`")
        else:
            exit_records(ev, tid, mine[0], fails, r)
    return len(d16)


def vfs_lanes(ev, vfs_tid):
    """VFS-RING1 recovery (twentieth and twenty-first commits): {lane tid: index of its thread
    creation} for each VFS lane started on VFS's own production path
    (crates/yarm-control-plane-servers/src/control_plane/vfs/lanes.rs `spawn_lane`: the starter
    creates the thread, then logs `VFS_LANE_START lane=N tid=L ...` once the lane acknowledges).
    - Lane 0 is started by the dispatcher:
      - exactly one `SPAWN_THREAD_SPLIT_OK parent_tid=<dispatcher> tid=L ... result=ok`;
      - exactly one VFS_LANE_START lane=0 naming L;
      - both are the dispatcher's, and there is only one such lane.
    - Lane N >= 1 is started by lane 0 while it commits a mount (`start_lane_for`, from
      `commit_mount` on lane 0):
      - exactly one SPAWN_THREAD_SPLIT_OK parent_tid=<lane 0> tid=L result=ok;
      - exactly one VFS_LANE_START lane=N naming L;
      - exactly one `VFS_MOUNT_LANE ... lane=N`;
      - all three are lane 0's, and each N appears once.
    A thread with any other creation or start record is no lane."""
    spawned, starts = {}, {}
    for i, f in ev.records_at("SPAWN_THREAD_SPLIT_OK "):
        spawned.setdefault(f.get("tid"), []).append((f.get("parent_tid"), f.get("result"), i))
    for t, f in ev.users("VFS_LANE_START"):
        starts.setdefault(f.get("tid"), []).append((t, f.get("lane")))

    def started_by(tid, parent, lane_ok):
        sp, st = spawned.get(tid, []), starts.get(tid, [])
        if len(sp) != 1 or len(st) != 1 or sp[0][:2] != (parent, "ok") or st[0][0] != parent:
            return None
        return sp[0][2] if lane_ok(st[0][1]) and tid not in (vfs_tid, parent) else None
    zero = {t: i for t in spawned if (i := started_by(t, vfs_tid, lambda n: n == "0")) is not None}
    if len(zero) != 1:
        return {}
    lane0 = next(iter(zero))
    mounted = [f.get("lane") for t, f in ev.users("VFS_MOUNT_LANE") if t == lane0]
    more = {}
    for t in spawned:
        i = started_by(t, lane0, lambda n: (n or "").isdigit() and n != "0" and not n.startswith("0")
                       and mounted.count(n) == 1)
        if i is not None:
            more.setdefault(starts[t][0][1], []).append((t, i))
    return {**zero, **{v[0][0]: v[0][1] for v in more.values() if len(v) == 1}}


class Route:
    """One legitimate NR 6 path: a call by one of `callers` to one of `receivers` on an endpoint
    that receiver receives on.
    * `own`: the endpoint is the receiver's own; no other declared server receives on it.
    * `created`: caller tid -> index of the thread creation that must precede its delivery.
    Callers and receivers are task identities the workload derives from its own evidence; a route
    never names a constant TID."""

    def __init__(self, name, callers, receivers, own=False, created=None):
        self.name, self.callers, self.receivers = name, set(callers), set(receivers)
        self.own, self.created = own, created or {}


def _prefix_paired(firsts, seconds):
    """Hall's condition for pairing each `second` with a distinct earlier `first` (the k-th first
    precedes the k-th second, both in print order). No identity is used: this is all a count can
    prove, and it holds because each dispatch line follows its own route record on its own CPU."""
    return len(firsts) == len(seconds) and all(a < b for a, b in zip(sorted(firsts), sorted(seconds)))


def deliveries(ev, routes, fails, rule="DELIVER", servers=()):
    """Every IPCCALL_DELIVER_SPLIT_OK is one call along a declared route.
    * Its `finalized=1` NR 6 dispatch is counted once (count + prefix pairing; the dispatch line
      carries no tid).
    * Its reply record (receiver, index, generation) is distinct from every other delivery's.
    * That record's reply cap executed exactly once in the whole boot. The kernel reports a delivery
      once it is made (VM-COPYOUT3), so the execution comes first; older boots deferred it, and have
      it after. A record incarnation is never used again, so one on either side is the only one.
    * Every reply-cap execution of the boot finished ok. This last check is an aggregate:
      DISPATCH_POST_WORK_DONE carries no record identity.
    `servers` widens the set of tasks whose receive endpoints make an endpoint not a route
    receiver's own. Returns the number of deliveries."""
    delivers = ev.records_at("IPCCALL_DELIVER_SPLIT_OK ")
    fin1 = [i for i, x in ev.d_at("6") if re.fullmatch(DISPATCH + r"nr=6 cpu=\d+ result=post_work_committed finalized=1", x)]
    if not _prefix_paired([i for i, _ in delivers], fin1):
        fails.append(f"{rule}: {len(fin1)} NR 6 `finalized=1` dispatches for {len(delivers)} IPCCALL_DELIVER_SPLIT_OK, "
                     f"expected exactly one per delivery, each after its own")
    if not delivers:
        return 0
    all_servers = set(servers).union(*[r.receivers for r in routes]) if routes else set(servers)
    seams = {}
    for si, s in ev.records_at("REPLY_CAP_RANK_SEAM_BEGIN "):
        seams.setdefault((s.get("waiter_tid"), s.get("reply_index"), s.get("reply_gen")), []).append(si)
    seen = Counter()
    for k, (di, d) in enumerate(delivers):
        c, w, ep = d.get("tid"), d.get("waiter_tid"), d.get("endpoint")
        who = f"delivery {k} ({c} -> {w} on {ep})"
        if d.get("result") != "ok":
            fails.append(f"{rule}: {who} is not result=ok")
        why = []
        for r in routes:
            if c not in r.callers:
                why.append(f"{r.name}: caller not in {sorted(r.callers)}")
            elif w not in r.receivers:
                why.append(f"{r.name}: receiver not in {sorted(r.receivers)}")
            elif ep not in ev.recv.get(w, ()):
                why.append(f"{r.name}: endpoint {ep} is not one {w} receives on {sorted(ev.recv.get(w, ()))}")
            elif r.own and (ev.receivers.get(ep, set()) & all_servers) - {w}:
                why.append(f"{r.name}: endpoint {ep} is also received on by "
                           f"{sorted((ev.receivers.get(ep, set()) & all_servers) - {w})}, so it is not {w}'s own")
            elif c in r.created and not r.created[c] < di:
                why.append(f"{r.name}: the caller's thread creation does not precede its delivery")
            else:
                why = None
                break
        if why is not None:
            fails.append(f"{rule}: {who} is on no declared route ({'; '.join(why) or 'no route declared'})")
        rec = (w, d.get("record_index"), d.get("record_generation"))
        seen[rec] += 1
        ran = seams.get(rec, [])
        if len(ran) != 1:
            fails.append(f"{rule}: {who}: {len(ran)} reply-cap executions for its record {rec[1]}/{rec[2]}, "
                         f"expected exactly 1")
    dup = sorted(r for r, n in seen.items() if n > 1)
    if dup:
        fails.append(f"{rule}: delivery records {dup} are not distinct: one call matched twice")
    nseams = sum(len(v) for v in seams.values())
    done = ev.exact["DISPATCH_POST_WORK_DONE kind=blocked_waiter_reply_cap result=ok"]
    failed = ev.records("DISPATCH_POST_WORK_FAIL kind=blocked_waiter_reply_cap")
    if failed or done != nseams:
        fails.append(f"{rule}: {nseams} reply-cap executions, {done} finished ok, failures {len(failed)}")
    return len(delivers)


def parks(ev, parkers, owners, fails, rule="PARK", within=None, servers=()):
    """Every IPCCALL_PARK_SPLIT_PUBLISHED is a send by one of `parkers` parked on an endpoint that
    one of `owners` receives on and no other declared server does. Each park has a distinct record
    and is counted once by a `finalized=0` NR 6 dispatch (count + prefix pairing). `within`
    (lo, hi) optionally bounds each park between two causally ordered line indexes. Returns the
    parks."""
    ps = ev.records_at("IPCCALL_PARK_SPLIT_PUBLISHED ")
    fin0 = [i for i, x in ev.d_at("6") if re.fullmatch(DISPATCH + r"nr=6 cpu=\d+ result=post_work_committed finalized=0", x)]
    if not _prefix_paired([i for i, _ in ps], fin0):
        fails.append(f"{rule}: {len(fin0)} NR 6 `finalized=0` dispatches for {len(ps)} parked sends, expected "
                     f"exactly one per park, each after its own")
    all_servers = set(servers) | set(owners)
    seen = Counter()
    for k, (pi, p) in enumerate(ps):
        t, ep = p.get("tid"), p.get("endpoint")
        who = f"park {k} ({t} on {ep})"
        if t not in parkers:
            fails.append(f"{rule}: {who}: the parked sender is not one of {sorted(parkers)}")
        own = (ev.receivers.get(ep, set()) & all_servers)
        if len(own) != 1 or not own <= set(owners):
            fails.append(f"{rule}: {who}: endpoint {ep} is received on by {sorted(own)}, not by exactly one of "
                         f"{sorted(owners)}")
        if within is not None and not (within[0] < pi < within[1]):
            fails.append(f"{rule}: {who} is not inside {within}")
        seen[(ep, p.get("endpoint_generation"), p.get("record_index"), p.get("record_generation"))] += 1
    dup = sorted(r for r, n in seen.items() if n > 1)
    if dup:
        fails.append(f"{rule}: parked records {dup} are not distinct")
    return ps


def nr6_dispositions(ev, fails, parks_allowed, rule="DELIVER"):
    """Every NR 6 dispatch is a post-work route: `finalized=1` (a delivery) or, where the workload
    owes parked sends, `finalized=0` (a park). Anything else is an unauthorized NR 6."""
    for x in ev.d("6"):
        ok = r"(1|0)" if parks_allowed else r"1"
        if not re.fullmatch(DISPATCH + r"nr=6 cpu=\d+ result=post_work_committed finalized=" + ok, x):
            fails.append(f"{rule}: an NR 6 dispatch that is not a declared post-work route: {x}")
    return len(ev.d("6"))


def reaps(ev, n, fails, rule="REAP", early=0):
    """Exactly `n` NR 31 dispatches, each `result=ok` and finalized once, and `early` more that
    asked before the task had left its CPU (`handled_err code=5`)."""
    every = ev.d("31")
    d31 = [x for x in every if not re.fullmatch(DISPATCH + r"nr=31 cpu=\d+ result=handled_err code=5", x)]
    if len(every) - len(d31) != early:
        fails.append(f"{rule}: {len(every) - len(d31)} NR 31 dispatches of a task still scheduled, expected {early}")
    fin = ev.exact["RISCV_SPLIT_FINALIZE_OK nr=31 result=ok"]
    if len(d31) != n or any(not re.fullmatch(DISPATCH + r"nr=31 cpu=\d+ result=ok", x) for x in d31) or fin != n:
        fails.append(f"{rule}: NR 31 dispatches {d31} ({fin} finalized), expected exactly {n} `result=ok`")
    return len(d31)
