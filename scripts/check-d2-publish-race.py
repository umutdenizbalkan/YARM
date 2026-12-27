#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""IPC-D2-RULE1 — the route-specific `D2_PUBLISH_RACE_UNWIND` rule (doc/AI_AGENT_RULES.md §14.3).

This is the ONE checker every gate uses for the marker: the three core smokes, the two
optional-fs smokes and the fd witness grader call it. A boot gets one of three verdicts.

  ok          no publish race, or every split race fully attributed and recovered
  defect      stop-ship: a broken invariant, contradictory evidence, or a missing obligation
  unverified  the trace cannot attribute a race one-to-one (e.g. records were lost, or the raced
              message carries no identity on the receiving side); also a failed gate

Exit status: 0 ok, 1 defect, 2 unverified. Usage:
  check-d2-publish-race.py [--quiet] LOG...       (raw or normalized boot logs)
  check-d2-publish-race.py --self-test [FIXTURE...]   (scripts/fixtures/d2-publish-race/*.txt)

Ordering. One global printk ring; every record takes its sequence with one `fetch_add`, and the
console drains in sequence order. So the records ONE thread emits appear in that thread's program
order, and nothing else does: two CPUs' lines interleave in print order, which is not causal
order. The checker therefore uses
  * the receiver's own program order, for the markers its own syscall path emits
    (`IPC_RECV_ENTER` / `IPC_RECV_AFTER_CAP_OK`, `D2_RECV_WAITER_TASK_BLOCKED`, the race pair,
    `D2_RECV_SPLIT_UNWIND_OK`, `IPC_RECV_BLOCK_SPLIT_SETTLED`), and
  * identity across CPUs: a queued call's reply record (index, generation) links the sender's
    `IPCCALL_QUEUED_SPLIT_OK`, the receiver's `IPC_RECV_REPLY_CAP_RESPONDER_BOUND` and the replier's
    terminal commit (S6); and a queued message's endpoint-local queue identity `q=I/G/S` (endpoint
    index, endpoint generation, the sequence the endpoint assigned under the IPC lock when it
    enqueued the entry; STORAGE-TRANSPORT1) links the one `IPC_EP_ENQ` that queued it to the one
    successful `IPC_RECV_QUEUED_DELIVERED` that delivered it (Q).
Proximity and cross-CPU print order are never used to identify a wait or a message.

Why the recovery delivery is the receiver's FIRST `RESPONDER_BOUND` after the restored settle and
before its next wait or receive: between the unwind and its next publication the receiver is not a
published waiter, so no sender can deliver to it directly; only its own immediate take binds it.
A direct delivery for its NEXT wait happens after that wait's publication, which follows (in the
receiver's program order, through the publication lock) its `D2_RECV_WAITER_TASK_BLOCKED` record.

THE RULE.
  B   Broad route. `D2_PUBLISH_RACE_UNWIND endpoint=<index>` (the serialized broad arm, the only
      increment of `d2_publish_race_unwinds`) is stop-ship. So is a race line naming no route.
  F   `IPC_RECV_BLOCK_SPLIT_FAILED_CLOSED`, anywhere, is stop-ship, independently of any race.
  D   `D2_RECV_WAITER_DISPLACED` naming a different receiver (old_tid != new_tid) is stop-ship
      (IPC-DISPLACE1), independently of any race. The same receiver superseding itself is not.
  S   Each `D2_PUBLISH_RACE_UNWIND endpoint=split tid=R`, in R's program order:
      S1 consumes exactly one wait of R's current receive on endpoint E
         (`D2_RECV_WAITER_TASK_BLOCKED tid=R`) — no wait, or a wait an earlier race already
         consumed (a duplicate publication sharing one recovery), is a defect;
      S3 has exactly one companion `D2_RECV_WAITER_RACE_UNWIND tid=R` before its settle;
      S4 has exactly one `D2_RECV_SPLIT_UNWIND_OK tid=R … via=exact … priority=exact` and exactly
         one `IPC_RECV_BLOCK_SPLIT_SETTLED tid=R endpoint=E reason=queue_non_empty
         outcome=restored`;
      S5 its delivery: R's first `RESPONDER_BOUND` after that settle and before R's next wait or
         receive names record (i, g); that record has exactly one `IPCCALL_QUEUED_SPLIT_OK`,
         naming E (index and generation), and exactly one `RESPONDER_BOUND` in the boot; and no
         other race is attributed to it;
      S6 a queued CALL owes a reply: exactly one committed reply for (i, g), by the record's bound
         responder (the replier named by its one `RESPONDER_BOUND`). IPC-D2-SETTLE1: three
         markers prove a commit, each for the exact (record_index, record_generation) it names:
         * a payload direct reply, in the syscall: `IPCREPLY_DIRECT_TERMINAL_CLAIM … terminal=Reply
           resolution=commit settled=1` — `resolution` is the decision, `settled` whether the
           terminal CAS won; `resolution=commit settled=0` is a REFUSED commit and counts zero;
           `resolution=release` counts zero;
         * a capability-bearing direct reply, in its post-work settle once its copy is delivered:
           `IPC_REPLY_DIRECT_CAP_SETTLED … terminal_committed=1` (DIRECT3-CAP-FINAL);
           `terminal_committed=0` is no commit (any other value is unreadable, below);
         * a queued reply (the caller had not armed its reply wait):
           `IPC_REPLY_QUEUED_SPLIT_OK`, printed only after `commit_queued_reply_locked` consumed
           the exact record bound to that replier, under the IPC lock — whatever its `woken=`.
           Its queue delivery (`IPC_EP_ENQ`, `IPC_RECV_QUEUED_DELIVERED`), the authority
           reclamation and the wake are NOT commits.
         Exactly one valid commit across all three routes passes; two are a defect (within or
         across routes), and so is a commit naming another replier. A refused attempt followed by
         one valid commit counts once. No valid commit: a refused commit is a defect, a release
         alone is unverified. A terminal line for the record with a missing, malformed, repeated
         or contradictory required field is unverified (it might be a second commit), never a
         pass; so is any reply-terminal line that names no record. The reply requirement applies
         only to operations that owe one. STORAGE-TRANSPORT1: a call whose CALLER exited before
         any reply committed is terminated by that exit instead — the caller's
         `EXIT_TASK_CLAIM_RETIRED tid=C … caller_records=N` with N >= 1 retires its call record;
         the replier's later reply is refused. Counted only when (i, g) has no commit at all.
  W   Withdrawn (STORAGE-TRANSPORT1). The raced message was a call whose caller exited after
      queuing it and before the receiver took it: the receiver's restored receive found the record
      already retired, rolled its reply-capability mint back and failed the receive
      (`YARM_D5_SPLIT_RECORD_ROLLBACK reply_index=i reply_gen=g … receiver_tid=R`, emitted in R's
      own program order). That rollback, R's first after the settle and before its next wait or
      receive, is the race's delivery: (i, g) must have exactly one `IPCCALL_QUEUED_SPLIT_OK`
      naming E, no `RESPONDER_BOUND` and no commit anywhere in the boot, exactly one rollback, and
      its caller C one `EXIT_TASK_CLAIM_RETIRED tid=C` with `caller_records` >= 1.
  Q   Queued, owing no reply (STORAGE-TRANSPORT1). When no record is bound in the delivery window,
      the delivery is R's first `IPC_RECV_QUEUED_DELIVERED tid=R q=I/G/S` after the settle and
      before R's next wait or receive (R's own program order; the kernel prints it only after the
      user writeback succeeded). Then: (I, G) is the receive's endpoint (G is the generation's low
      24 bits); that q has exactly one
      `IPC_EP_ENQ` in the boot, of kind `msg` (a send or a reply: a `call` carries a reply
      capability and is S5's), and exactly one `IPC_RECV_QUEUED_DELIVERED`; no
      `IPC_RECV_QUEUED_TAKE_ROLLED_BACK` names it; and no other race is attributed to it. A
      delivered send or reply owes nothing further. A take of R's that rolled back is not a
      delivery: a window whose only take rolled back has no delivery (S5).
  O   Orphans, both directions: a companion with no race, and a `queue_non_empty` settle with no
      race, are defects.
  U   Unverified rather than defect, because the trace cannot decide:
      * the delivered record has no `IPCCALL_QUEUED_SPLIT_OK` (queued by a route that does not
        name it);
      * no record was bound in the delivery window, but a message that owes no reply (a queued
        send or reply) was enqueued on E, and the delivery carries no queue identity (a trace from
        before Q's markers existed, or a route that does not print one);
      * the delivered q has no `IPC_EP_ENQ` (an enqueue the trace does not show);
      * a call's only terminal evidence is a release, or a terminal line it cannot read (S6);
      * printk reported lost records (`PRINTK_RECORDS_LOST`), and an obligation is missing
        rather than contradicted.
"""
import re
import sys

RACE = re.compile(r"\bD2_PUBLISH_RACE_UNWIND\b(.*)$")
PAIR = re.compile(r"\bD2_RECV_WAITER_RACE_UNWIND tid=(\d+)\b")


def kv(line):
    return dict(re.findall(r"(\w+)=([^\s]+)", line))


def kv_strict(line):
    """Keep complete S6 field names and count empty values when detecting duplicates."""
    seen, dup = {}, set()
    for token in line.split()[1:]:
        # "settled=" is present but unreadable. "other-settled" is a different key.
        k, _, v = token.partition("=")
        if k in seen:
            dup.add(k)
        seen[k] = v
    return seen, dup


# IPC-D2-SETTLE1 — the reply-terminal markers S6 reads, and the fields each must carry.
TERM_REQUIRED = {
    "IPCREPLY_DIRECT_TERMINAL_CLAIM": ("record_index", "record_generation", "replier_tid", "terminal",
                                       "resolution", "settled", "result"),
    "IPC_REPLY_DIRECT_CAP_SETTLED": ("record_index", "record_generation", "replier_tid",
                                     "terminal_committed", "result"),
    "IPC_REPLY_QUEUED_SPLIT_OK": ("record_index", "record_generation", "replier_tid", "result"),
}
ROUTE = {"IPCREPLY_DIRECT_TERMINAL_CLAIM": "direct", "IPC_REPLY_DIRECT_CAP_SETTLED": "cap",
         "IPC_REPLY_QUEUED_SPLIT_OK": "queued"}


def classify_terminal(s):
    """One reply-terminal line → (record, route, status, replier), or None if it is not one.

    status: commit | refused | release | none (a cap settle that did not commit) | malformed.
    record is None when the line names no readable record (it cannot be attributed)."""
    marker = next((m for m in TERM_REQUIRED if s.startswith(m + " ")), None)
    if marker is None:
        return None
    d, dup = kv_strict(s)
    rec = (d.get("record_index"), d.get("record_generation"))
    if dup & {"record_index", "record_generation"} or not all(x and x.isdigit() for x in rec):
        return (None, ROUTE[marker], "malformed", None)
    replier = d.get("replier_tid")
    bad = any(not d.get(k) or k in dup for k in TERM_REQUIRED[marker]) or not (replier or "").isdigit()
    if marker == "IPCREPLY_DIRECT_TERMINAL_CLAIM":
        if bad or d["terminal"] != "Reply" or d["resolution"] not in ("commit", "release") \
                or d["settled"] not in ("0", "1"):
            return (rec, "direct", "malformed", replier)
        if d["resolution"] == "release":
            return (rec, "direct", "release", replier)
        if d["settled"] == "0":
            return (rec, "direct", "refused", replier)
        # A settled commit reporting failure contradicts itself: the producer's result is constant.
        return (rec, "direct", "commit" if d["result"] == "ok" else "malformed", replier)
    if marker == "IPC_REPLY_DIRECT_CAP_SETTLED":
        # terminal_committed is the settle's u8: 1 committed, 0 did not. Anything else, or a
        # missing or repeated field, is unreadable — never a commit, never its absence.
        if bad or d["terminal_committed"] not in ("0", "1"):
            return (rec, "cap", "malformed", replier)
        # Only a committed settle counts (DIRECT3-CAP-FINAL).
        if d["terminal_committed"] == "0":
            return (rec, "cap", "none", replier)
        return (rec, "cap", "commit" if d["result"] == "ok" else "malformed", replier)
    if bad or d["result"] != "ok":
        return (rec, "queued", "malformed", replier)
    return (rec, "queued", "commit", replier)


def norm(text):
    return [l.rstrip() for l in text.replace("\r", "\n").split("\n")]


class Report:
    def __init__(self):
        self.events = []      # dicts: line, receiver, route, verdict, notes, record
        self.defects = []
        self.unverified = []
        self.lost = False

    def verdict(self):
        if self.defects:
            return "defect"
        if self.unverified:
            return "unverified"
        return "ok"


def check_lines(lines):
    rep = Report()
    rep.lost = any("PRINTK_RECORDS_LOST" in l for l in lines)

    def defect(msg, missing=False):
        # A missing obligation in a lossy trace cannot be decided; contradictions always can.
        (rep.unverified if (missing and rep.lost) else rep.defects).append(msg)

    # ── independent failures ──
    for n, l in enumerate(lines, 1):
        if "IPC_RECV_BLOCK_SPLIT_FAILED_CLOSED" in l:
            rep.defects.append(f"F: line {n}: {l.strip()[:120]}")
        if "D2_RECV_WAITER_DISPLACED" in l:
            d = kv(l)
            if d.get("old_tid") != d.get("new_tid"):
                rep.defects.append(f"D: line {n}: another receiver displaced (old_tid={d.get('old_tid')} new_tid={d.get('new_tid')})")

    # ── identity tables (cross-CPU) ──
    enq = {}      # record -> list of (line, endpoint, endpoint_generation, sender)
    bound = {}    # record -> list of (line, responder)
    terms = {}    # record -> [(line, route, status, replier)]   (S6, IPC-D2-SETTLE1)
    unattributed = []  # reply-terminal lines naming no readable record
    noreply_enq = {}  # endpoint -> lines (queued sends / replies: owe no reply)
    exits = {}        # tid -> [(line, caller_records)] (STORAGE-TRANSPORT1)
    rollbacks = {}    # record -> [(line, receiver_tid)]
    qenq = {}         # q -> [(line, kind, sender)]   (Q)
    qdel = {}         # q -> [(line, receiver)]
    qroll = {}        # q -> [(line, receiver)]
    for n, l in enumerate(lines, 1):
        s = l.strip()
        if s.startswith("IPC_EP_ENQ "):
            d = kv(s)
            qenq.setdefault(d.get("q"), []).append((n, d.get("kind"), d.get("sender")))
        elif s.startswith("IPC_RECV_QUEUED_DELIVERED "):
            d = kv(s)
            qdel.setdefault(d.get("q"), []).append((n, d.get("tid")))
        elif s.startswith("IPC_RECV_QUEUED_TAKE_ROLLED_BACK "):
            d = kv(s)
            qroll.setdefault(d.get("q"), []).append((n, d.get("tid")))
        elif s.startswith("EXIT_TASK_CLAIM_RETIRED"):
            d = kv(s)
            exits.setdefault(d.get("tid"), []).append((n, d.get("caller_records")))
        elif s.startswith("YARM_D5_SPLIT_RECORD_ROLLBACK"):
            d = kv(s)
            rollbacks.setdefault((d.get("reply_index"), d.get("reply_gen")), []).append((n, d.get("receiver_tid")))
        elif s.startswith("IPCCALL_QUEUED_SPLIT_OK"):
            d = kv(s)
            enq.setdefault((d.get("record_index"), d.get("record_generation")), []).append(
                (n, d.get("endpoint"), d.get("endpoint_generation"), d.get("tid")))
        elif s.startswith("IPC_RECV_REPLY_CAP_RESPONDER_BOUND"):
            d = kv(s)
            bound.setdefault((d.get("reply_index"), d.get("reply_gen")), []).append((n, d.get("responder_tid")))
        elif s.startswith("IPC_SEND_SPLIT_DONE") and "result=enqueued" in s:
            noreply_enq.setdefault(kv(s).get("endpoint"), []).append(n)
        t = classify_terminal(s)
        if t is not None:
            # S6: the payload direct claim, the capability settle (VFS-LIFETIME1) and the queued
            # reply commit (IPC-D2-SETTLE1) — each for the exact record it names.
            if t[0] is None:
                unattributed.append(n)
            else:
                terms.setdefault(t[0], []).append((n, t[1], t[2], t[3]))
        if s.startswith("IPC_REPLY_QUEUED_SPLIT_OK"):
            # Q's separate role: a queued reply is a message on its endpoint that owes no reply.
            noreply_enq.setdefault(kv(s).get("endpoint"), []).append(n)

    # ── per-receiver program order ──
    receivers = set()
    for l in lines:
        m = RACE.search(l)
        if m:
            t = kv(m.group(1)).get("tid")
            if t:
                receivers.add(t)
        m = PAIR.search(l)
        if m:
            receivers.add(m.group(1))
        if "IPC_RECV_BLOCK_SPLIT_SETTLED" in l and "reason=queue_non_empty" in l:
            receivers.add(kv(l).get("tid"))

    # broad / malformed race lines
    for n, l in enumerate(lines, 1):
        m = RACE.search(l)
        if not m:
            continue
        d = kv(m.group(1))
        if d.get("endpoint") != "split":
            rep.defects.append(f"B: line {n}: broad-route or malformed race ({l.strip()[:80]})")
            rep.events.append({"line": n, "receiver": d.get("tid"), "route": d.get("endpoint"), "verdict": "defect"})

    attributed = {}  # record -> race line
    Q = {"enq": qenq, "del": qdel, "roll": qroll, "attributed": {}}
    for r in sorted(receivers, key=lambda x: int(x) if x and x.isdigit() else 0):
        own = []
        for n, l in enumerate(lines, 1):
            s = l.strip()
            if re.match(rf"(IPC_RECV_ENTER|IPC_RECV_AFTER_CAP_OK) tid={r} ", s):
                own.append(("entry", n, s))
            elif re.match(rf"D2_RECV_WAITER_TASK_BLOCKED tid={r} ", s):
                own.append(("wait", n, s))
            elif RACE.search(s) and kv(RACE.search(s).group(1)).get("tid") == r and \
                    kv(RACE.search(s).group(1)).get("endpoint") == "split":
                own.append(("race", n, s))
            elif re.fullmatch(rf".*\bD2_RECV_WAITER_RACE_UNWIND tid={r}", s):
                own.append(("pair", n, s))
            elif s.startswith("D2_RECV_SPLIT_UNWIND_OK") and f" tid={r} " in s:
                own.append(("unwind", n, s))
            elif s.startswith("IPC_RECV_BLOCK_SPLIT_SETTLED") and f" tid={r} " in s:
                own.append(("settle", n, s))
            elif s.startswith("IPC_RECV_REPLY_CAP_RESPONDER_BOUND") and f" responder_tid={r} " in s:
                own.append(("bound", n, s))
            elif s.startswith("YARM_D5_SPLIT_RECORD_ROLLBACK") and kv(s).get("receiver_tid") == r:
                own.append(("withdrawn", n, s))
            elif s.startswith("IPC_RECV_QUEUED_DELIVERED ") and kv(s).get("tid") == r:
                own.append(("qdeliv", n, s))
            elif s.startswith("IPC_RECV_QUEUED_TAKE_ROLLED_BACK ") and kv(s).get("tid") == r:
                own.append(("qroll", n, s))
        recv_ep = None          # (index, generation) of the current receive
        wait = None             # (line, gen, consumed)
        race = None             # open race context
        last_race_for_pair = None
        pending_delivery = None
        for kind, n, s in own:
            if pending_delivery is not None and kind in ("entry", "wait", "race"):
                _close_delivery(rep, pending_delivery, None, enq, bound, terms, unattributed,
                                noreply_enq, attributed, defect, exits, rollbacks, Q)
                pending_delivery = None
            if kind == "entry":
                m = re.search(r"index: (\d+), generation: (\d+)", s)
                if m:
                    recv_ep = (m.group(1), m.group(2))
                    wait = None
                if race is not None:
                    defect(f"S4: line {race['line']} tid={r}: race has no settle before the next receive", missing=True)
                    race = None
            elif kind == "wait":
                wait = {"line": n, "gen": kv(s).get("wait_gen"), "consumed": False}
            elif kind == "race":
                ev = {"line": n, "receiver": r, "route": "split", "endpoint": recv_ep,
                      "pairs": 0, "unwinds": [], "settles": []}
                rep.events.append(ev)
                if race is not None:
                    defect(f"S4: line {race['line']} tid={r}: race has no settle before the next race", missing=True)
                if wait is None:
                    defect(f"S1: line {n} tid={r}: race with no wait of the receiver's current receive", missing=True)
                elif wait["consumed"]:
                    rep.defects.append(f"S1: line {n} tid={r}: wait gen {wait['gen']} (line {wait['line']}) already "
                                       "consumed by an earlier race — a duplicate publication sharing one recovery")
                else:
                    wait["consumed"] = True
                    ev["wait_gen"] = wait["gen"]
                race = ev
                last_race_for_pair = ev
            elif kind == "pair":
                if race is None or race["pairs"] >= 1:
                    tgt = race if race is not None else last_race_for_pair
                    if race is None:
                        rep.defects.append(f"O: line {n} tid={r}: companion D2_RECV_WAITER_RACE_UNWIND with no open race")
                    else:
                        rep.defects.append(f"S3: line {n} tid={r}: a second companion for the race at line {tgt['line']}")
                else:
                    race["pairs"] += 1
            elif kind == "unwind":
                if race is not None:
                    race["unwinds"].append(s)
            elif kind == "settle":
                d = kv(s)
                reason = d.get("reason", "")
                if reason.startswith("queue_non_empty"):
                    if race is None:
                        rep.defects.append(f"O: line {n} tid={r}: a {reason} settle with no race")
                        continue
                    race["settles"].append(s)
                    if race["pairs"] != 1:
                        defect(f"S3: line {race['line']} tid={r}: {race['pairs']} companions before the settle",
                               missing=race["pairs"] == 0)
                    if len(race["unwinds"]) != 1:
                        defect(f"S4: line {race['line']} tid={r}: {len(race['unwinds'])} exact-unwind lines",
                               missing=len(race["unwinds"]) == 0)
                    elif " via=exact " not in race["unwinds"][0] or " priority=exact" not in race["unwinds"][0]:
                        rep.defects.append(f"S4: line {race['line']} tid={r}: unwind not exact ({race['unwinds'][0][:90]})")
                    if reason != "queue_non_empty" or d.get("outcome") != "restored":
                        rep.defects.append(f"S4: line {race['line']} tid={r}: settled {reason}/{d.get('outcome')}, not "
                                           "queue_non_empty/restored")
                    if recv_ep is not None and d.get("endpoint") != recv_ep[0]:
                        rep.defects.append(f"S4: line {race['line']} tid={r}: settled on endpoint {d.get('endpoint')}, "
                                           f"the receive was on {recv_ep[0]}")
                    pending_delivery = race
                    race = None
                elif race is not None:
                    rep.defects.append(f"S4: line {race['line']} tid={r}: settled {reason}, not queue_non_empty")
                    race = None
            elif kind == "bound":
                if pending_delivery is not None:
                    d = kv(s)
                    _close_delivery(rep, pending_delivery, (d.get("reply_index"), d.get("reply_gen"), n),
                                    enq, bound, terms, unattributed, noreply_enq, attributed, defect, exits,
                                    rollbacks, Q)
                    pending_delivery = None
            elif kind == "qroll":
                if pending_delivery is not None:
                    pending_delivery.setdefault("rolled_back", []).append((kv(s).get("q"), n))
            elif kind == "qdeliv":
                if pending_delivery is not None:
                    _close_delivery(rep, pending_delivery, None, enq, bound, terms, unattributed,
                                    noreply_enq, attributed, defect, exits, rollbacks, Q,
                                    queued=(kv(s).get("q"), n))
                    pending_delivery = None
            elif kind == "withdrawn":
                if pending_delivery is not None:
                    d = kv(s)
                    _close_delivery(rep, pending_delivery, (d.get("reply_index"), d.get("reply_gen"), n),
                                    enq, bound, terms, unattributed, noreply_enq, attributed, defect, exits,
                                    rollbacks, Q, withdrawn=True)
                    pending_delivery = None
        if pending_delivery is not None:
            _close_delivery(rep, pending_delivery, None, enq, bound, terms, unattributed, noreply_enq,
                            attributed, defect, exits, rollbacks, Q)
        if race is not None:
            defect(f"S4: line {race['line']} tid={r}: race never settled", missing=True)
    return rep


def _caller_retired(exits, c):
    """STORAGE-TRANSPORT1: did caller C's exit retire a call record (`caller_records` >= 1)?"""
    return [n for n, k in exits.get(c, []) if k is not None and k.isdigit() and int(k) >= 1]


def _close_q(rep, ev, q, n, Q):
    """Q: the race's delivery is the queued message `q` (owing no reply), delivered at line n."""
    r, ep = ev["receiver"], ev.get("endpoint")
    ev["queued"] = q
    parts = (q or "").split("/")
    if len(parts) != 3 or not all(x.isdigit() for x in parts):
        rep.defects.append(f"Q: line {ev['line']} tid={r}: malformed queue identity {q!r} (line {n})")
        return
    # The identity keeps the generation's low 24 bits (QUEUE_TAG_GENERATION_BITS).
    if ep is not None and (parts[0], int(parts[1])) != (ep[0], int(ep[1]) % (1 << 24)):
        rep.defects.append(f"Q: line {ev['line']} tid={r}: delivered {q} (line {n}) from endpoint {parts[0]}/{parts[1]}, "
                           f"the receive was on {ep[0]}/{ep[1]}")
    if q in Q["attributed"]:
        rep.defects.append(f"Q: line {ev['line']} tid={r}: {q} already attributed to the race at line "
                           f"{Q['attributed'][q]}")
    Q["attributed"][q] = ev["line"]
    dels = Q["del"].get(q, [])
    if len(dels) != 1:
        rep.defects.append(f"Q: line {ev['line']} tid={r}: {q} delivered {len(dels)} times (lines {[x[0] for x in dels]})")
    rolls = Q["roll"].get(q, [])
    if rolls:
        rep.defects.append(f"Q: line {ev['line']} tid={r}: {q} counted as delivered, yet its take rolled back "
                           f"(lines {[x[0] for x in rolls]})")
    e = Q["enq"].get(q, [])
    if not e:
        rep.unverified.append(f"U: line {ev['line']} tid={r}: delivered {q} has no IPC_EP_ENQ; the message on the "
                              "endpoint cannot be identified")
        return
    if len(e) != 1:
        rep.defects.append(f"Q: line {ev['line']} tid={r}: {q} enqueued {len(e)} times (lines {[x[0] for x in e]})")
        return
    if e[0][1] != "msg":
        rep.defects.append(f"Q: line {ev['line']} tid={r}: {q} was queued as kind={e[0][1]} (line {e[0][0]}); a call "
                           "is delivered with its reply capability bound (S5)")
        return
    ev["sender"] = e[0][2]
    if len(dels) == 1 and not rolls and not [m for m in rep.defects if m.startswith(f"Q: line {ev['line']} ")]:
        ev["recovered"] = True
        ev["terminal"] = "queued_message_delivered"


def _close_delivery(rep, ev, rec, enq, bound, terms, unattributed, noreply_enq, attributed, defect,
                    exits, rollbacks, Q, withdrawn=False, queued=None):
    r, ep = ev["receiver"], ev.get("endpoint")
    if rec is None and queued is not None:
        _close_q(rep, ev, queued[0], queued[1], Q)
        return
    if rec is None and ev.get("rolled_back"):
        rb = ev["rolled_back"]
        rep.defects.append(f"Q: line {ev['line']} tid={r}: the only take in the delivery window rolled back "
                           f"({rb[0][0]}, line {rb[0][1]}): a rolled-back take is not a delivery")
        return
    if rec is None:
        others = noreply_enq.get(ep[0] if ep else None, [])
        if others:
            rep.unverified.append(f"U: line {ev['line']} tid={r}: no record bound in the delivery window; a message "
                                  f"that owes no reply was queued on endpoint {ep[0]} (lines {others[:4]}), and its "
                                  "delivery carries no identity")
        else:
            defect(f"S5: line {ev['line']} tid={r}: no delivery attributable to the race", missing=True)
        return
    key = (rec[0], rec[1])
    ev["record"] = key
    if key in attributed:
        rep.defects.append(f"S5: line {ev['line']} tid={r}: record {key} already attributed to the race at line "
                           f"{attributed[key]}")
    attributed[key] = ev["line"]
    b = bound.get(key, [])
    if withdrawn:
        if b:
            rep.defects.append(f"W: line {ev['line']} tid={r}: record {key} rolled back as withdrawn, yet bound "
                               f"{len(b)} time(s)")
        if len(rollbacks.get(key, [])) != 1:
            rep.defects.append(f"W: line {ev['line']} tid={r}: record {key} rolled back "
                               f"{len(rollbacks.get(key, []))} times")
    elif len(b) != 1:
        rep.defects.append(f"S5: line {ev['line']} tid={r}: record {key} bound {len(b)} times in the boot")
    e = enq.get(key, [])
    if not e:
        rep.unverified.append(f"U: line {ev['line']} tid={r}: record {key} has no IPCCALL_QUEUED_SPLIT_OK; the "
                              "message on the endpoint cannot be identified")
        return
    if len(e) != 1:
        rep.defects.append(f"S5: line {ev['line']} tid={r}: record {key} enqueued {len(e)} times")
    if ep is not None and (e[0][1], e[0][2]) != ep:
        rep.defects.append(f"S5: line {ev['line']} tid={r}: record {key} was queued on endpoint {e[0][1]}/{e[0][2]}, "
                           f"the receive was on {ep[0]}/{ep[1]}")
    ev["sender"] = e[0][3]
    retired = _caller_retired(exits, e[0][3])
    # S6 (IPC-D2-SETTLE1): the record's reply terminals, by exact (index, generation).
    t = terms.get(key, [])
    lines_of = lambda st: [x[0] for x in t if x[2] == st]
    malformed = lines_of("malformed")
    if withdrawn:
        c = [x[0] for x in t if x[2] == "commit"]
        if c:
            rep.defects.append(f"W: line {ev['line']} tid={r}: record {key} withdrawn, yet committed (lines {c})")
        elif malformed or unattributed:
            rep.unverified.append(f"U: line {ev['line']} tid={r}: record {key} withdrawn; unreadable reply-terminal "
                                  f"lines (lines {(malformed or unattributed)[:4]}) cannot be excluded as commits")
        elif len(retired) != 1:
            defect(f"W: line {ev['line']} tid={r}: record {key} withdrawn, but its caller {e[0][3]} retired "
                   f"{len(retired)} call record exits", missing=not retired)
        else:
            ev["recovered"] = True
            ev["terminal"] = "withdrawn_by_caller_exit"
        return
    # The commit must come from the record's bound responder (its one RESPONDER_BOUND).
    responder = b[0][1] if len(b) == 1 else None
    valid = [(x[0], x[1]) for x in t if x[2] == "commit" and (responder is None or x[3] == responder)]
    foreign = [(x[0], x[1], x[3]) for x in t if x[2] == "commit" and responder is not None and x[3] != responder]
    for n, route, who in foreign:
        rep.defects.append(f"S6: line {ev['line']} tid={r}: record {key} committed by replier {who} ({route}, line "
                           f"{n}); the record is bound to responder {responder}")
    if len(valid) > 1:
        rep.defects.append(f"S6: line {ev['line']} tid={r}: record {key} committed {len(valid)} times "
                           f"(lines {[n for n, _ in valid]}, routes {[x for _, x in valid]})")
        return
    if foreign:
        return
    unreadable = malformed or unattributed
    if valid:
        if unreadable:
            rep.unverified.append(f"U: line {ev['line']} tid={r}: record {key} committed once (line {valid[0][0]}), "
                                  f"but unreadable reply-terminal lines (lines {unreadable[:4]}) may be a second commit")
            return
        ev["recovered"] = True
        ev["terminal"] = f"reply_{valid[0][1]}"
        ev["commit_line"] = valid[0][0]
        return
    if unreadable:
        rep.unverified.append(f"U: line {ev['line']} tid={r}: record {key} has no readable commit; unreadable "
                              f"reply-terminal lines (lines {unreadable[:4]}) cannot decide it")
    elif len(retired) == 1:
        # STORAGE-TRANSPORT1: the caller exited before any reply committed; its exit retired the
        # record (the replier's later reply is refused — possibly as a refused commit).
        ev["recovered"] = True
        ev["terminal"] = "caller_exit"
    elif lines_of("refused"):
        defect(f"S6: line {ev['line']} tid={r}: record {key} owes a reply; its commit was refused "
               f"(settled=0, lines {lines_of('refused')}) and none was committed", missing=True)
    elif lines_of("release"):
        rep.unverified.append(f"U: line {ev['line']} tid={r}: record {key} released (lines {lines_of('release')}) and "
                              "never committed")
    else:
        defect(f"S6: line {ev['line']} tid={r}: record {key} owes a reply and none was committed", missing=True)


def summary(rep):
    split = [e for e in rep.events if e.get("route") == "split"]
    rec = sum(1 for e in split if e.get("recovered"))
    return (f"D2_PUBLISH_RACE_CHECK verdict={rep.verdict()} races={len(rep.events)} split={len(split)} "
            f"broad={len(rep.events) - len(split)} recovered={rec} defects={len(rep.defects)} "
            f"unverified={len(rep.unverified)} lost_records={int(rep.lost)}")


def check_text(text):
    return check_lines([l for l in norm(text) if not l.startswith("#")])


# ── self-test ──────────────────────────────────────────────────────────────────────────────────

def _synthetic(two_on_same_endpoint=True):
    """Two queued calls to one endpoint, each raced and recovered, interleaved across CPUs: S2's
    enqueue prints before R's first race, S1's after it. Each race must bind its own record."""
    return [
        "IPC_RECV_AFTER_CAP_OK tid=100 cap=7 endpoint=Endpoint { index: 4, generation: 2 }",
        "D2_RECV_WAITER_TASK_BLOCKED tid=100 wait_gen=11",
        "IPCCALL_QUEUED_SPLIT_OK tid=201 endpoint=4 endpoint_generation=2 reply_cap=9 record_index=3 record_generation=50 len=8 result=ok",
        "IPCCALL_QUEUED_SPLIT_OK tid=202 endpoint=4 endpoint_generation=2 reply_cap=9 record_index=5 record_generation=60 len=8 result=ok",
        "D2_PUBLISH_RACE_UNWIND endpoint=split tid=100",
        "D2_RECV_WAITER_RACE_UNWIND tid=100",
        "D2_RECV_SPLIT_UNWIND_OK cpu=0 tid=100 asid=3 via=exact transition=dispatch_incoming from=Runnable status=running placement=current priority=exact",
        "IPC_RECV_BLOCK_SPLIT_SETTLED cpu=0 tid=100 endpoint=4 reason=queue_non_empty outcome=restored",
        "IPC_RECV_REPLY_CAP_RESPONDER_BOUND reply_index=3 reply_gen=50 responder_tid=100 responder_asid=3 result=ok",
        "IPCREPLY_DIRECT_TERMINAL_CLAIM record_index=3 record_generation=50 replier_tid=100 terminal=Reply resolution=commit settled=1 result=ok",
        "IPC_RECV_AFTER_CAP_OK tid=100 cap=7 endpoint=Endpoint { index: 4, generation: 2 }",
        "D2_RECV_WAITER_TASK_BLOCKED tid=100 wait_gen=12",
        "D2_PUBLISH_RACE_UNWIND endpoint=split tid=100",
        "D2_RECV_WAITER_RACE_UNWIND tid=100",
        "D2_RECV_SPLIT_UNWIND_OK cpu=0 tid=100 asid=3 via=exact transition=dispatch_incoming from=Runnable status=running placement=current priority=exact",
        "IPC_RECV_BLOCK_SPLIT_SETTLED cpu=0 tid=100 endpoint=4 reason=queue_non_empty outcome=restored",
        "IPC_RECV_REPLY_CAP_RESPONDER_BOUND reply_index=5 reply_gen=60 responder_tid=100 responder_asid=3 result=ok",
        "IPCREPLY_DIRECT_TERMINAL_CLAIM record_index=5 record_generation=60 replier_tid=100 terminal=Reply resolution=commit settled=1 result=ok",
    ]


def is_commit(line):
    """S6's three commit markers (see the rule): a line that `classify_terminal` reads as a commit."""
    t = classify_terminal(line.strip())
    return t is not None and t[2] == "commit"


def _sub(lines, i, a, b):
    assert a in lines[i], (a, lines[i])
    return lines[:i] + [lines[i].replace(a, b, 1)] + lines[i + 1:]


def settle_controls(syn, expect):
    """IPC-D2-SETTLE1 — S6 attribution on the synthetic two-call trace (calls 3/50 and 5/60, both
    received by 100, interleaved across CPUs). Returns the number of cases."""
    cases = []
    j = lambda ls, p: next(i for i, x in enumerate(ls) if p(x))
    c1 = j(syn, lambda x: "record_index=3 record_generation=50" in x and "TERMINAL_CLAIM" in x)
    c2 = j(syn, lambda x: "record_index=5 record_generation=60" in x and "TERMINAL_CLAIM" in x)
    R1, R2 = ("3", "50"), ("5", "60")
    q1 = ("IPC_REPLY_QUEUED_SPLIT_OK record_index=3 record_generation=50 replier_tid=100 endpoint=8 "
          "endpoint_generation=1 len=16 woken=0 result=ok")
    ok = lambda ls, why, check=None: cases.append(expect(ls, "ok", None, why, check=check))
    bad = lambda ls, v, rule, why, rec: cases.append(expect(ls, v, rule, why, rec))
    # settled
    bad(_sub(syn, c2, "settled=1", "settled=0"), "defect", "S6", "C1: a refused commit is no reply", R2)
    bad(_sub(syn, c2, " settled=1", ""), "unverified", "U", "C2: settled missing", R2)
    bad(_sub(syn, c2, "settled=1", "settled=x"), "unverified", "U", "C3: settled malformed", R2)
    bad(_sub(syn, c2, "settled=1 result=ok", "settled=0 result=fail"), "defect", "S6", "C8: refused, result=fail", R2)
    c9 = syn[:c2] + [syn[c2].replace("settled=1", "settled=0")] + syn[c2:]
    ok(c9, "C9: a refused attempt, then one genuine commit (the second line is the one commit)",
       check=lambda r: [e.get("commit_line") for e in r.events if e.get("record") == R2] == [c2 + 2])
    bad(_sub(syn, c2, "settled=1 result=ok", "settled=1 result=fail"), "unverified", "U",
        "contradictory: a settled commit reporting failure", R2)
    bad(_sub(syn, c2, "settled=1", "settled=1 settled=0"), "unverified", "U", "a repeated settled field", R2)
    bad(_sub(syn, c2, "terminal=Reply", "terminal=Timeout"), "unverified", "U", "a terminal that is not Reply", R2)
    bad(_sub(syn, c2, "resolution=commit", "resolution=maybe"), "unverified", "U", "an unknown resolution", R2)
    bad(_sub(syn, c2, "replier_tid=100 ", ""), "unverified", "U", "the replier missing", R2)
    bad(_sub(syn, c2, "replier_tid=100", "replier_tid=999"), "defect", "S6", "a commit by another replier", R2)
    bad(syn[:c2] + [syn[c2].replace("settled=1", "settled=0")] + syn[c2 + 1:] +
        [syn[c2].replace("resolution=commit settled=1", "resolution=release settled=1")], "defect", "S6",
        "a refused commit and a release: still no reply", R2)
    bad(_sub(syn, c2, "resolution=commit", "resolution=release"), "unverified", "U", "C4: released only", R2)
    bad(syn[:c2 + 1] + [syn[c2].replace("record_generation=60", "record_generation=60 record_generation=61")]
        + syn[c2 + 1:], "unverified", "U", "a line with an ambiguous record: maybe a second commit", R1)
    bad(syn + ["IPCREPLY_DIRECT_TERMINAL_CLAIM record_index=5 replier_tid=100 terminal=Reply resolution=commit "
               "settled=1 result=ok"], "unverified", "U", "a commit naming no generation is unattributable", R1)
    # the queued reply route
    ok(syn[:c1] + [q1] + syn[c1 + 1:], "call 1 answered by a queued reply")
    ok(syn[:c1] + [q1.replace("woken=0", "woken=201")] + syn[c1 + 1:], "a queued reply that woke the caller")
    bad(syn[:c1] + [q1.replace("record_generation=50", "record_generation=51")] + syn[c1 + 1:], "defect", "S6",
        "a queued reply to another generation", R1)
    bad(syn[:c1] + [q1.replace("replier_tid=100", "replier_tid=201")] + syn[c1 + 1:], "defect", "S6",
        "a queued reply from another replier", R1)
    bad(syn[:c1] + [q1, q1] + syn[c1 + 1:], "defect", "S6", "two queued commits", R1)
    bad(syn[:c1 + 1] + [q1] + syn[c1 + 1:], "defect", "S6", "mixed routes: direct and queued", R1)
    cap1 = ("IPC_REPLY_DIRECT_CAP_SETTLED record_index=3 record_generation=50 replier_tid=100 caller_tid=201 "
            "consumed=1 replier_revoked=1 caller_revoked=1 terminal_committed=1 result=ok")
    bad(syn[:c1] + [q1, cap1] + syn[c1 + 1:], "defect", "S6", "mixed routes: queued and capability", R1)
    bad(syn[:c1] + [q1.replace("record_index=3 record_generation=50", "record_index=5 record_generation=60")]
        + syn[c1 + 1:], "defect", "S6", "interleaved identical calls: call 2's queued reply cannot answer call 1",
        R1)
    bad(syn[:c1] + [q1.replace("result=ok", "result=fail")] + syn[c1 + 1:], "unverified", "U",
        "a queued marker contradicting itself", R1)
    bad(syn[:c1] + [q1.replace("replier_tid=100 ", "")] + syn[c1 + 1:], "unverified", "U",
        "a queued marker without its replier", R1)
    # delivery, reclamation and wakeup alone prove nothing
    proofs = ["IPC_EP_ENQ q=8/1/3 sender=100 kind=msg",
              "IPC_REPLY_QUEUED_AUTHORITY_RECLAIMED record_index=3 record_generation=50 replier_tid=100 replier_ok=1 "
              "caller_ok=1 result=ok", "IPC_RECV_QUEUED_DELIVERED tid=201 q=8/1/3 route=user_plain_v2",
              "IPC_REPLY_QUEUED_WAKE_FAILED record_index=3 record_generation=50 caller_tid=201 err=x"]
    bad(syn[:c1] + proofs + syn[c1 + 1:], "defect", "S6", "missing queued proof: only its effects", R1)
    bad(syn[:c1] + proofs[2:3] + syn[c1 + 1:], "defect", "S6", "an unrelated delivery", R1)
    # lossy, caller exit, rollback
    lossy = ["PRINTK_RECORDS_LOST first_seq=5 count=2 total_dropped=2"] + syn[:c1] + syn[c1 + 1:]
    bad(lossy, "unverified", "S6", "a lost queued commit in a lossy trace", R1)
    exit1 = ("EXIT_TASK_CLAIM_RETIRED tid=201 asid=9 pid=201 code=0 token=1 caller_records=1 replier_records=0 "
             "links=0 joiners=0 server_death=0")
    ok(_sub(syn, c1, "settled=1", "settled=0") + [exit1], "a refused commit because the caller exited first")
    b1 = j(syn, lambda x: "reply_index=3 reply_gen=50" in x)
    rb1 = "YARM_D5_SPLIT_RECORD_ROLLBACK reply_index=3 reply_gen=50 cap=11 reason=slot_empty receiver_tid=100"
    wd = syn[:b1] + [rb1, exit1] + [x for x in syn[b1 + 1:] if x != syn[c1]]
    ok(wd, "call 1 withdrawn (rollback) by its caller's exit")
    bad(wd + [q1], "defect", "W", "withdrawn, yet answered by a queued reply", R1)
    bad(wd + [q1.replace("result=ok", "result=x")], "unverified", "U", "withdrawn, with an unreadable terminal", R1)
    return len(cases)


def fixture_settle_controls(p, base, cm, rec, expect):
    """IPC-D2-SETTLE1 — the S6 controls on a real fixture, by the route its call was answered on."""
    line = base[cm]
    sub = lambda a, b: _sub(base, cm, a, b)
    field, value = {
        "IPCREPLY_DIRECT_TERMINAL_CLAIM": ("settled", "1"),
        "IPC_REPLY_DIRECT_CAP_SETTLED": ("terminal_committed", "1"),
        "IPC_REPLY_QUEUED_SPLIT_OK": ("result", "ok"),
    }[line.split()[0]]
    token = f"{field}={value}"
    for altered in (f"{field}= {token}", f"{token} {field}=", f"other-{token}"):
        expect(sub(token, altered), "unverified", "U", f"{p}: malformed field {altered!r}", rec)
    if line.startswith("IPCREPLY_DIRECT_TERMINAL_CLAIM"):
        expect(sub("settled=1", "settled=0"), "defect", "S6", f"{p}: C1 settled=0", rec)
        expect(sub(" settled=1", ""), "unverified", "U", f"{p}: C2 settled missing", rec)
        expect(sub("settled=1", "settled=x"), "unverified", "U", f"{p}: C3 settled malformed", rec)
        expect(sub("settled=1 result=ok", "settled=0 result=fail"), "defect", "S6", f"{p}: C8", rec)
        c9 = base[:cm] + [line.replace("settled=1", "settled=0")] + base[cm:]
        expect(c9, "ok", None, f"{p}: C9 refused then committed (exactly one commit, the second line)",
               check=lambda r: [e.get("commit_line") for e in r.events if e.get("record") == rec] == [cm + 2])
    elif line.startswith("IPC_REPLY_QUEUED_SPLIT_OK"):
        expect(sub(f"record_generation={rec[1]} ", f"record_generation={int(rec[1]) + 1} "), "defect", "S6",
               f"{p}: a queued reply to another generation", rec)
        who = kv(line)["replier_tid"]
        expect(sub(f"replier_tid={who} ", "replier_tid=1 "), "defect", "S6", f"{p}: another replier", rec)
        expect(sub(" result=ok", " result=fail"), "unverified", "U", f"{p}: contradictory queued marker", rec)
        expect(base[:cm + 1] + [f"IPCREPLY_DIRECT_TERMINAL_CLAIM record_index={rec[0]} record_generation={rec[1]} "
                                f"replier_tid={who} terminal=Reply resolution=commit settled=1 result=ok"]
               + base[cm + 1:], "defect", "S6", f"{p}: mixed-route duplicate", rec)
        expect(sub(" woken=0 ", " woken=7 "), "ok", None, f"{p}: woken does not matter")
        # the queue delivery, reclamation and wake that remain without the marker prove nothing
        expect(base[:cm] + base[cm + 1:], "defect", "S6", f"{p}: queued proof removed", rec)
    else:
        expect(sub("terminal_committed=1", "terminal_committed=0"), "defect", "S6", f"{p}: cap not committed", rec)
        expect(sub(" terminal_committed=1", ""), "unverified", "U", f"{p}: cap terminal_committed missing", rec)
        expect(sub("terminal_committed=1", "terminal_committed=x"), "unverified", "U",
               f"{p}: cap terminal_committed malformed", rec)
        expect(sub(" result=ok", " result=fail"), "unverified", "U", f"{p}: cap committed, reporting failure", rec)
        c9 = base[:cm] + [line.replace("terminal_committed=1", "terminal_committed=0")] + base[cm:]
        expect(c9, "ok", None, f"{p}: an uncommitted settle, then one committed (exactly one commit)",
               check=lambda r: [e.get("commit_line") for e in r.events if e.get("record") == rec] == [cm + 2])


def self_test(fixtures):
    count = 0

    def expect(lines, verdict, rule, why, rec=None, check=None):
        """`rec`: the record the rule's message must name (IPC-D2-SETTLE1: the affected record);
        `check`: a further predicate on the report (e.g. which line was counted as the commit)."""
        nonlocal count
        rep = check_lines(lines)
        got = rep.verdict()
        msgs = rep.defects if verdict == "defect" else rep.unverified
        hit = [m for m in msgs if rule is None or m.startswith(rule + ":")]
        assert got == verdict and (rule is None or hit) and \
            (rec is None or any(f"record {rec!r}" in m for m in hit)) and (check is None or check(rep)), \
            (why, got, rep.defects, rep.unverified, rep.events)
        count += 1
        return rep

    # (1) interleaved calls to one endpoint: each race's evidence is its own
    syn = _synthetic()
    expect(syn, "ok", None, "interleaved calls pass")
    rep = check_lines(syn)
    assert [e.get("record") for e in rep.events] == [("3", "50"), ("5", "60")], rep.events
    j = lambda p: next(i for i, x in enumerate(syn) if p(x))
    c2 = j(lambda x: "record_index=5 record_generation=60" in x and "TERMINAL_CLAIM" in x)
    expect(syn[:c2] + syn[c2 + 1:], "defect", "S6", "call 2 unanswered; call 1's commit must not satisfy it")
    b2 = j(lambda x: "reply_index=5 reply_gen=60" in x)
    expect(syn[:b2] + [syn[b2].replace("reply_index=5 reply_gen=60", "reply_index=3 reply_gen=50")] + syn[b2 + 1:],
           "defect", "S5", "race 2 claims call 1's record")
    e2 = j(lambda x: "record_index=5 record_generation=60" in x and "QUEUED" in x)
    expect(syn[:e2] + [syn[e2].replace("endpoint=4 ", "endpoint=9 ")] + syn[e2 + 1:], "defect", "S5",
           "call 2 queued on another endpoint")
    expect(syn[:e2] + syn[e2 + 1:], "unverified", "U", "call 2's message not identifiable")
    w2 = j(lambda x: "wait_gen=12" in x)
    expect(syn[:w2] + syn[w2 + 1:], "defect", "S1", "race 2 without its own wait")
    # (2) the new controls
    r1 = j(lambda x: x.startswith("D2_PUBLISH_RACE_UNWIND"))
    expect(syn[:r1 + 2] + syn[r1:r1 + 2] + syn[r1 + 2:], "defect", "S1",
           "duplicate publication sharing one recovery")
    expect(syn + ["D2_RECV_WAITER_RACE_UNWIND tid=100"], "defect", "O", "orphan companion")
    expect(syn + ["IPC_RECV_BLOCK_SPLIT_SETTLED cpu=0 tid=100 endpoint=4 reason=queue_non_empty outcome=restored"],
           "defect", "O", "orphan settle")
    c1 = j(lambda x: "record_index=3 record_generation=50" in x and "TERMINAL_CLAIM" in x)
    expect(syn[:c1 + 1] + [syn[c1]] + syn[c1 + 1:], "defect", "S6", "duplicate terminal commit")
    expect(syn + ["D2_RECV_WAITER_DISPLACED endpoint=4 old_tid=100 old_asid=3 old_wait_gen=12 new_tid=300 new_asid=4 new_wait_gen=1"],
           "defect", "D", "another receiver displaced")
    expect(syn + ["D2_RECV_WAITER_DISPLACED endpoint=4 old_tid=100 old_asid=3 old_wait_gen=11 new_tid=100 new_asid=3 new_wait_gen=12"],
           "ok", None, "self-supersession is not displacement")
    expect(["IPC_RECV_BLOCK_SPLIT_FAILED_CLOSED cpu=0 tid=5 phase=publish outcome=x reason=y"], "defect", "F",
           "fail-closed without any race")
    expect(["D2_PUBLISH_RACE_UNWIND endpoint=10 tid=3", "D2_RECV_WAITER_RACE_UNWIND tid=3"], "defect", "B", "broad race")
    expect(["D2_PUBLISH_RACE_UNWIND tid=3"], "defect", "B", "race naming no route")
    c1r = syn[c1].replace("resolution=commit", "resolution=release")
    expect(syn[:c1] + [c1r] + syn[c1 + 1:], "unverified", "U", "call released, never committed")
    # a message that owes no reply: a queued send, and no record bound
    send = [x for x in syn[:9] if "QUEUED" not in x] + \
        ["IPC_SEND_SPLIT_DONE cpu=1 tid=201 endpoint=4 result=enqueued"]
    expect(send, "unverified", "U", "queued send: delivery has no identity, no reply owed")
    expect([x for x in syn[:8] if "QUEUED" not in x], "defect", "S5", "race with nothing on the endpoint")
    lossy = ["PRINTK_RECORDS_LOST first_seq=5 count=2 total_dropped=2"] + [x for x in syn if x != "D2_RECV_WAITER_RACE_UNWIND tid=100"]
    expect(lossy, "unverified", "S3", "lost records: a missing companion is undecidable")
    expect(["noise"], "ok", None, "no race at all")
    # VFS-LIFETIME1: a capability-bearing reply commits in its post-work settle, not in the syscall
    cap2 = ("IPC_REPLY_DIRECT_CAP_SETTLED record_index=5 record_generation=60 replier_tid=100 caller_tid=202 "
            "consumed=1 replier_revoked=1 caller_revoked=1 terminal_committed=1 result=ok")
    expect(syn[:c2] + [cap2] + syn[c2 + 1:], "ok", None, "call 2 answered by a capability-bearing reply")
    expect(syn[:c2] + [cap2.replace("terminal_committed=1", "terminal_committed=0")] + syn[c2 + 1:], "defect", "S6",
           "a settle that did not commit the terminal is no reply")
    expect(syn + [cap2], "defect", "S6", "a payload commit and a capability settle for one record")
    expect(syn[:c2] + [cap2.replace("record_generation=60", "record_generation=61")] + syn[c2 + 1:], "defect", "S6",
           "a capability settle of another record must not answer call 2")
    # STORAGE-TRANSPORT1: a call whose caller exited — withdrawn before delivery (W), or
    # delivered and never answered (S6 caller-exit terminal).
    exit2 = ("EXIT_TASK_CLAIM_RETIRED tid=202 asid=9 pid=202 code=0 token=1 caller_records=1 "
             "replier_records=0 links=0 joiners=0 server_death=0")
    rb2 = "YARM_D5_SPLIT_RECORD_ROLLBACK reply_index=5 reply_gen=60 cap=11 reason=slot_empty receiver_tid=100"
    wd = syn[:b2] + [rb2, exit2] + [x for x in syn[b2 + 1:] if not (is_commit(x) and "record_index=5 " in x)]
    expect(wd, "ok", None, "call 2 withdrawn by its caller's exit")
    rep = check_lines(wd)
    assert rep.events[1].get("terminal") == "withdrawn_by_caller_exit", rep.events
    expect([x for x in wd if x != exit2], "defect", "W", "withdrawn, but the caller never exited")
    expect([x.replace("caller_records=1", "caller_records=0") for x in wd], "defect", "W",
           "the caller's exit retired no call record")
    expect([x.replace("receiver_tid=100", "receiver_tid=300") for x in wd], "defect", "S5",
           "another receiver's rollback is not this race's delivery")
    expect(wd + [syn[b2]], "defect", "W", "withdrawn and also bound")
    expect(wd + [syn[c2]], "defect", "W", "withdrawn and also committed")
    expect(wd + [rb2], "defect", "W", "rolled back twice")
    expect(wd + [exit2], "defect", "W", "the caller exited twice")
    unans = syn[:c2] + [exit2] + syn[c2 + 1:]
    expect(unans, "ok", None, "call 2 delivered; its caller exited before any reply")
    assert check_lines(unans).events[1].get("terminal") == "caller_exit"
    expect([x.replace("caller_records=1", "caller_records=0") for x in unans], "defect", "S6",
           "the caller's exit retired no call record: the reply is still owed")
    expect(unans[:c1] + unans[c1 + 1:] + [exit2.replace("tid=202", "tid=201").replace("pid=202", "pid=201")],
           "ok", None, "each call's own caller exit terminates only that call")
    expect(unans[:c1] + unans[c1 + 1:], "defect", "S6", "call 1's caller did not exit: call 2's exit does not answer it")
    # STORAGE-TRANSPORT1 (Q): a queued REPLY races the receiver's publication (qual-4b's RISC-V
    # witness, tid 10010). Two otherwise identical replies from one replier on one endpoint: only
    # the endpoint-local queue identity tells them apart.
    qr = [
        "IPC_RECV_AFTER_CAP_OK tid=100 cap=7 endpoint=Endpoint { index: 4, generation: 2 }",
        "IPC_REPLY_QUEUED_SPLIT_OK record_index=1 record_generation=271 replier_tid=300 endpoint=4 endpoint_generation=2 len=16 woken=0 result=ok",
        "IPC_EP_ENQ q=4/2/7 sender=300 kind=msg",
        "D2_RECV_WAITER_TASK_BLOCKED tid=100 wait_gen=1",
        "IPC_REPLY_QUEUED_SPLIT_OK record_index=1 record_generation=272 replier_tid=300 endpoint=4 endpoint_generation=2 len=16 woken=0 result=ok",
        "IPC_EP_ENQ q=4/2/8 sender=300 kind=msg",
        "D2_PUBLISH_RACE_UNWIND endpoint=split tid=100",
        "D2_RECV_WAITER_RACE_UNWIND tid=100",
        "D2_RECV_SPLIT_UNWIND_OK cpu=1 tid=100 asid=3 via=exact transition=dispatch_incoming from=Runnable status=running placement=current priority=exact",
        "IPC_RECV_BLOCK_SPLIT_SETTLED cpu=1 tid=100 endpoint=4 reason=queue_non_empty outcome=restored",
        "IPC_RECV_QUEUED_DELIVERED tid=100 q=4/2/7 route=user_plain_v2",
        "IPC_RECV_AFTER_CAP_OK tid=100 cap=7 endpoint=Endpoint { index: 4, generation: 2 }",
        "IPC_RECV_QUEUED_DELIVERED tid=100 q=4/2/8 route=user_plain_v2",
    ]
    expect(qr, "ok", None, "Q: a raced queued reply, matched to its one enqueue and its one delivery")
    rep = check_lines(qr)
    assert rep.events[0].get("queued") == "4/2/7" and rep.events[0].get("terminal") == "queued_message_delivered" \
        and rep.events[0].get("sender") == "300", rep.events
    qi = lambda p: next(i for i, x in enumerate(qr) if p(x))
    d1 = qi(lambda x: "q=4/2/7 route" in x)
    d2 = qi(lambda x: "q=4/2/8 route" in x)
    e1 = qi(lambda x: x == "IPC_EP_ENQ q=4/2/7 sender=300 kind=msg")
    swap = list(qr)
    swap[d1], swap[d2] = qr[d1].replace("4/2/7", "4/2/8"), qr[d2].replace("4/2/8", "4/2/7")
    expect(swap, "ok", None, "Q: either identical reply may be the raced one; each still has one delivery")
    expect(qr[:d2] + [qr[d2].replace("4/2/8", "4/2/7")], "defect", "Q", "Q: duplicate delivery of one queued reply")
    expect(qr[:d1] + [qr[d1].replace("q=4/2/7", "q=9/2/7")] + qr[d1 + 1:] + ["IPC_EP_ENQ q=9/2/7 sender=300 kind=msg"],
           "defect", "Q", "Q: wrong match, a message queued on another endpoint")
    expect(qr[:d1] + [qr[d1].replace("q=4/2/7", "q=4/1/7")] + qr[d1 + 1:] + ["IPC_EP_ENQ q=4/1/7 sender=300 kind=msg"],
           "defect", "Q", "Q: wrong match, an earlier incarnation of the endpoint")
    expect(qr[:e1] + ["IPC_EP_ENQ q=4/2/7 sender=300 kind=call"] + qr[e1 + 1:], "defect", "Q",
           "Q: wrong match, the delivered entry was a call")
    expect(qr + ["IPC_EP_ENQ q=4/2/7 sender=301 kind=msg"], "defect", "Q", "Q: one identity enqueued twice")
    roll = "IPC_RECV_QUEUED_TAKE_ROLLED_BACK tid=100 q=4/2/7 site=user_plain_v2_undersize"
    expect(qr[:d1] + [roll] + qr[d1 + 1:], "defect", "Q", "Q: the window's only take rolled back")
    expect(qr[:d1] + [roll] + qr[d1:], "defect", "Q", "Q: a rolled-back take counted as the delivery")
    expect(qr[:d1] + qr[d1 + 1:], "unverified", "U", "Q: no queue identity at delivery (a pre-Q trace): unverified")
    expect(qr[:e1] + qr[e1 + 1:], "unverified", "U", "Q: the delivered identity has no enqueue: unverified")
    lossyq = ["PRINTK_RECORDS_LOST first_seq=5 count=2 total_dropped=2"] + qr[:d1] + qr[d1 + 1:]
    expect(lossyq, "unverified", "U", "Q: lossy trace without the delivery: unverified")
    expect(qr[:d1] + [qr[d1].replace("tid=100", "tid=101")] + qr[d1 + 1:], "unverified", "U",
           "Q: another receiver's delivery is not this race's")
    # IPC-D2-SETTLE1 (S6): what counts as the call's one committed reply.
    s6 = settle_controls(syn, expect)
    n_syn = count

    # (3) the 11 retained controls of the IPC-D2-PUBLISH1 prototype, on each archived fixture
    for p in fixtures:
        base = [l for l in norm(open(p, errors="replace").read()) if not l.startswith("#")]
        rep = check_lines(base)
        assert rep.verdict() == "ok" and rep.events and all(e.get("recovered") for e in rep.events), \
            (p, rep.defects, rep.unverified)
        race = next(i for i, x in enumerate(base) if x.startswith("D2_PUBLISH_RACE_UNWIND"))
        at = lambda pred, after=race: next(i for i in range(after, len(base)) if pred(base[i]))
        # the queued call: the nearest before the publication, or (another CPU's print racing it) after it
        enq = next(i for i in [*range(race, -1, -1), *range(race, len(base))]
                   if base[i].startswith("IPCCALL_QUEUED_SPLIT_OK"))
        rec = (kv(base[enq])["record_index"], kv(base[enq])["record_generation"])
        bnd = at(lambda x: x.startswith("IPC_RECV_REPLY_CAP_RESPONDER_BOUND") and
                 f"reply_index={rec[0]} reply_gen={rec[1]} " in x)
        r = kv(base[race]).get("tid")

        def edit(i, a, b):
            ls = list(base)
            ls[i] = ls[i].replace(a, b)
            return ls

        def drop(i):
            return base[:i] + base[i + 1:]
        pair = at(lambda x: x.startswith("D2_RECV_WAITER_RACE_UNWIND"))
        unw = at(lambda x: x.startswith("D2_RECV_SPLIT_UNWIND_OK"))
        stl = at(lambda x: x.startswith("IPC_RECV_BLOCK_SPLIT_SETTLED"))
        wt = next(i for i in range(race, -1, -1) if base[i].startswith(f"D2_RECV_WAITER_TASK_BLOCKED tid={r} "))
        ctl = [
            (edit(race, "endpoint=split", "endpoint=10"), "defect", "B", "broad spelling"),
            (drop(pair), "defect", "S3", "unpaired"),
            (base[:pair] + [base[pair]] + base[pair:], "defect", "S3", "double pair"),
            (edit(unw, "via=exact", "via=fallback"), "defect", "S4", "not exact"),
            (edit(stl, "outcome=restored", "outcome=unwound"), "defect", "S4", "not restored"),
            (drop(enq), "unverified", "U", "the message on the endpoint removed"),
            (drop(bnd), "defect", None, "delivery removed"),
            (base[:bnd + 1] + [base[bnd]] + base[bnd + 1:], "defect", "S5", "double delivery"),
            ([x for x in base if not (is_commit(x) and f"record_index={rec[0]} record_generation={rec[1]} " in x)],
             "defect", "S6", "sender never answered"),
            (base[:race + 3] + [f"IPC_RECV_BLOCK_SPLIT_FAILED_CLOSED cpu=0 tid={r} phase=publish outcome=x reason=y"] +
             base[race + 3:], "defect", "F", "fail closed"),
            (drop(wt), "defect", "S1", "no wait"),
        ]
        for lines, v, rule, why in ctl:
            expect(lines, v, rule, f"{p}: {why}")
        # the three new controls on the real trace too
        expect(base + [f"D2_RECV_WAITER_RACE_UNWIND tid={r}"], "defect", "O", f"{p}: orphan companion")
        expect(base[:pair + 1] + base[race:pair + 1] + base[pair + 1:], "defect", "S1",
               f"{p}: duplicate publication sharing one recovery")
        cm = next(i for i, x in enumerate(base) if is_commit(x) and
                  f"record_index={rec[0]} record_generation={rec[1]} " in x)
        expect(base[:cm + 1] + [base[cm]] + base[cm + 1:], "defect", "S6", f"{p}: duplicate terminal commit", rec)
        fixture_settle_controls(p, base, cm, rec, expect)
    assert fixtures and count > n_syn, "the self-test needs its fixtures"
    print(f"D2_PUBLISH_RACE_CHECK_SELF_TEST result=ok synthetic={n_syn} fixtures={len(fixtures)} "
          f"cases={count} s6_settle={s6}")


def main(argv):
    if argv and argv[0] == "--self-test":
        self_test(argv[1:])
        return 0
    quiet = bool(argv) and argv[0] == "--quiet"
    paths = argv[1:] if quiet else argv
    if not paths:
        print(__doc__)
        return 2
    worst = 0
    for p in paths:
        rep = check_text(open(p, errors="replace").read())
        v = rep.verdict()
        worst = max(worst, {"ok": 0, "unverified": 2, "defect": 1}[v] if v != "defect" else 3)
        print(summary(rep) + (f" log={p}" if len(paths) > 1 else ""))
        if not quiet:
            for e in rep.events:
                print(f"  race line={e['line']} tid={e.get('receiver')} route={e.get('route')} "
                      f"wait_gen={e.get('wait_gen')} record={e.get('record')} sender={e.get('sender')} "
                      f"recovered={int(bool(e.get('recovered')))} terminal={e.get('terminal')}"
                      + (f" commit_line={e['commit_line']}" if e.get("commit_line") else ""))
        for m in rep.defects:
            print("  DEFECT " + m)
        for m in rep.unverified:
            print("  UNVERIFIED " + m)
    return {0: 0, 2: 2, 3: 1}[worst]


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
