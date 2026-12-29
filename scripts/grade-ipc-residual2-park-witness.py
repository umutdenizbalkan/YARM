#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""IPC-RESIDUAL2 / VM-COPYOUT2A — follow every request of one park-witness boot to its receiver.

Input: the serial log of a boot with `yarm.ipc_residual2_park_witness=1`. Only the interval from
IPC_RESIDUAL2_PARK_WITNESS_BEGIN to IPC_RESIDUAL2_PARK_WITNESS_DONE is read.

Five things happen to a request, and each has a rule of its own. One does not stand for another.

  PUBLISH   the kernel took 20 calls of the parent, in order: IPCCALL_QUEUED_SPLIT_OK for a place in
            the queue, IPCCALL_PARK_SPLIT_PUBLISHED for a sender that waits. No two calls have the
            same reply record and generation. At least PARKS of them waited.
  ADMIT     each sender that waited was committed (U6_BLOCKING_SEND_COMMITTED), completed with 0
            (U6_SEND_COMPLETION_PUBLISHED) and went on (the port's own resumption line), once each,
            in this order and under one send generation. IPC_RECV_SPLIT_REFILL_WAKE_APPLY and
            phase=after_commit alone show none of this.
  RECEIPT   the child has numbers 0 to 19, once each and in order, from the parent. The record of
            the n-th call is bound to the child (RESPONDER_BOUND) and its capability in the child's
            table (WAITER_CAP_SET) is the one that the child names with the n-th request.
  REPLY     the child answers each of these records once (IPC_REPLY_QUEUED_SPLIT_OK). A second try
            with each capability is refused. The parent has 20 replies in order.
  EMPTY     nothing was left in the endpoint: before the replies and after them.
  COW       one request that waited came by NR 5 to two pages that were copy-on-write when the call
            began and private afterwards; everything around the message is as it was.
  QUEUE     (VM-COPYOUT3) calls, waits, answers and queue numbers name one endpoint and one
            generation of it. The endpoint gave the 40 messages the numbers 1 to 40, the calls first.
            The child took 1 to 20 and the parent 21 to 40, each once and in order.

VM-COPYOUT3 also holds every line above to what it says of itself (its result, its error, its
capability), pairs each second try with the answer before it, and takes "empty" from the kernel's
own refusal (IPC_RECV_PROBE_SPLIT_EMPTY) and not from the parent's word alone. Another thread may run
at any point: only the order in which one cause follows another counts.

--delivery-only leaves REPLY, EMPTY and COW out, for logs from before they existed.
Exit status 0 = sealed, 1 = not sealed.
"""
import argparse
import re
import sys

CALLS = 20
PARKS = 8
PAGES = 0x3A680000  # the cell's two shared pages
LEN, META = 10, 40  # of the request that comes to the shared pages, and of its metadata
RESUMED = (
    "X86_BLOCKED_SEND_COMPLETION_CONSUMED",
    "AARCH64_BLOCKED_SEND_COMPLETION_CONSUMED",
    "RISCV_BLOCKED_SEND_COMPLETION_DELIVERED",
)


def kv(line):
    """The fields of a line. The first of a name counts: completions end `result=0 result=ok`."""
    return dict(reversed(re.findall(r"(\w+)=([^\s]+)", line)))


def interval(text):
    out, on = [], False
    for line in re.split(r"[\r\n]+", text):
        on = on or "IPC_RESIDUAL2_PARK_WITNESS_BEGIN" in line
        if on:
            out.append(line)
        if on and "IPC_RESIDUAL2_PARK_WITNESS_DONE" in line:
            return out
    return None


def grade(text, delivery_only=False):
    """The failures, each `RULE: text`, and what was counted."""
    bad = []
    lines = interval(text)
    if lines is None:
        return ["RUN: no complete interval"], {}

    def rows(marker):
        out = []
        for at, line in enumerate(lines):
            found = re.search(r"(?:^|[\s=])" + marker + r"(?=\s)", line)
            if found:
                fields = kv(line[found.start():])
                # A line's own verdict is its last `result`; completions have the call's before it.
                fields["ends"] = (re.findall(r"\bresult=(\S+)", line) or ["?"])[-1]
                out.append((at, fields))
        return out

    begin = kv(lines[0])
    child, parent = begin.get("child_tid"), "1"

    # PUBLISH
    calls = sorted(
        [(at, f, False) for at, f in rows("IPCCALL_QUEUED_SPLIT_OK") if f.get("tid") == parent]
        + [(at, f, True) for at, f in rows("IPCCALL_PARK_SPLIT_PUBLISHED") if f.get("tid") == parent],
        key=lambda c: c[0],
    )
    parks = [c for c in calls if c[2]]
    if len(calls) != CALLS:
        bad.append(f"PUBLISH: {len(calls)} calls, not {CALLS}")
    records = [(f.get("record_index"), f.get("record_generation")) for _, f, _ in calls]
    if len(set(records)) != len(records):
        bad.append("PUBLISH: two calls share a reply record")
    if len(parks) < PARKS:
        bad.append(f"PUBLISH: only {len(parks)} calls waited for room")

    # ADMIT
    committed = [(at, f) for at, f in rows("U6_BLOCKING_SEND_COMMITTED") if f.get("tid") == parent]
    completed = [(at, f) for at, f in rows("U6_SEND_COMPLETION_PUBLISHED") if f.get("tid") == parent]
    resumed = [(at, f) for m in RESUMED for at, f in rows(m) if f.get("tid") == parent]
    if len(committed) != len(parks):
        bad.append(f"ADMIT: {len(parks)} waits proposed, {len(committed)} committed")
    generations = [f.get("send_generation") for _, f in committed]
    if len(set(generations)) != len(generations):
        bad.append("ADMIT: a send generation was committed twice")
    for at, f in committed:
        g = f.get("send_generation")
        done = [(x, c) for x, c in completed if c.get("send_generation") == g]
        back = [(x, c) for x, c in resumed if c.get("blocked_generation") == g]
        if len(done) != 1 or done[0][1].get("result") != "0":
            bad.append(f"ADMIT: wait {g} has {len(done)} completions with 0")
        elif len(back) != 1 or back[0][1].get("result") != "0":
            bad.append(f"ADMIT: wait {g} has {len(back)} resumptions with 0")
        elif not at < done[0][0] < back[0][0]:
            bad.append(f"ADMIT: wait {g} is out of order")
        elif (f["ends"], done[0][1]["ends"], back[0][1]["ends"]) != ("ok", "ok", "ok"):
            bad.append(f"ADMIT: wait {g} did not end well: {f['ends']}, {done[0][1]['ends']}, {back[0][1]['ends']}")
    if len(completed) != len(committed) or len(resumed) != len(committed):
        bad.append(
            f"ADMIT: {len(committed)} waits, {len(completed)} completions, {len(resumed)} resumptions"
        )

    # RECEIPT
    bound, caps = {}, {}
    for _, f in rows("IPC_RECV_REPLY_CAP_RESPONDER_BOUND"):
        bound.setdefault((f.get("reply_index"), f.get("reply_gen")), []).append(f.get("responder_tid"))
    for _, f in rows("IPC_RECV_REPLY_CAP_WAITER_CAP_SET"):
        caps.setdefault((f.get("reply_index"), f.get("reply_gen")), []).append(f.get("cap"))
    got = [f for _, f in rows("IPC_RESIDUAL2_PARK_REQUEST")]
    seqs = [f.get("seq") for f in got]
    if seqs != [str(n) for n in range(CALLS)]:
        bad.append(f"RECEIPT: the child names {len(got)} requests: {','.join(map(str, seqs)) or 'none'}")
    if any(f.get("sender") != parent for f in got):
        bad.append("RECEIPT: a request from another sender")
    names = [f.get("reply_cap") for f in got]
    if len(set(names)) != len(names):
        bad.append("RECEIPT: two requests came with the same capability")
    reached = 0
    for n, record in enumerate(records):
        to, cap = bound.get(record, []), caps.get(record, [])
        if to != [child]:
            bad.append(f"RECEIPT: call {n} (record {record[0]}/{record[1]}) reached {to or 'nobody'}")
        elif len(cap) != 1 or n >= len(names) or cap[0] != names[n]:
            named = names[n] if n < len(names) else None
            bad.append(f"RECEIPT: call {n} has capability {cap}, the child names {named}")
        else:
            reached += 1
    for record in bound:
        if record not in records:
            bad.append(f"RECEIPT: record {record[0]}/{record[1]} belongs to none of the calls")

    bound_to_child = sum(bound.get(r) == [child] for r in records)
    counts = dict(
        calls=len(calls), parked=len(parks), completed=len(completed), resumed=len(resumed),
        bound_to_child=bound_to_child, received=reached,
    )
    if delivery_only:
        return bad, counts

    # The child's own count.
    report = [f for _, f in rows("IPC_RESIDUAL2_PARK_WITNESS_CHILD")]
    if [(f.get("drained"), f.get("wrong"), f["ends"]) for f in report] != [(str(CALLS), "0", "ok")]:
        bad.append(f"RECEIPT: the child reports {report}")

    # REPLY
    answers = [f for _, f in rows("IPC_REPLY_QUEUED_SPLIT_OK") if f.get("replier_tid") == child]
    if [(f.get("record_index"), f.get("record_generation")) for f in answers] != records:
        bad.append(f"REPLY: {len(answers)} answers do not match the calls")
    if any(f["ends"] != "ok" for f in answers):
        bad.append("REPLY: an answer that did not end well")
    # The child's answers and its second tries take turns: one capability at a time.
    turns = sorted(
        [(at, "answer", f) for at, f in rows("IPC_REPLY_QUEUED_SPLIT_OK") if f.get("replier_tid") == child]
        + [(at, "refusal", f) for at, f in rows("IPCREPLY_DIRECT_REFUSED_PRE_LOCK")
           if f.get("replier_tid") == child],
        key=lambda t: t[0],
    )
    if [kind for _, kind, _ in turns] != ["answer", "refusal"] * CALLS:
        bad.append(f"REPLY: {len(turns)} answers and refusals do not take turns")
    refusals = [f for _, kind, f in turns if kind == "refusal"]
    for n, f in enumerate(refusals):
        says = tuple(f.get(k) for k in ("reason", "err", "reply_copies", "caller_wakes"))
        if says != ("reply_cap", "InvalidCapability", "0", "0"):
            bad.append(f"REPLY: second try {n} says {says}")
    tries = [f for _, f in rows("IPC_RESIDUAL2_PARK_REPLIES")]
    if [(f.get("answered"), f.get("refused_again")) for f in tries] != [(str(CALLS), str(CALLS))]:
        bad.append(f"REPLY: the child reports {tries}")
    verdict = [f for _, f in rows("IPC_RESIDUAL2_PARK_WITNESS")]
    v = verdict[0] if len(verdict) == 1 else {}
    if v.get("replies") != str(CALLS):
        bad.append(f"REPLY: the parent has {v.get('replies')} replies")
    counts["answered"] = len(answers)

    # QUEUE
    queue = [(at, *f.get("q", "?/?/?").split("/"), f.get("sender")) for at, f in rows("IPC_EP_ENQ")]
    homes = {(f.get("endpoint"), f.get("endpoint_generation")) for _, f, _ in calls}
    homes |= {(f.get("endpoint"), f.get("endpoint_generation")) for f in answers}
    waits = [f for _, f in rows("U6_BLOCKING_SEND_COMMIT") if f.get("tid") == parent]
    homes |= {(f.get("endpoint"), f.get("endpoint_generation")) for f in waits}
    if len(waits) != len(parks) or any(f.get("outcome") != "committed" for f in waits):
        bad.append(f"QUEUE: {len(waits)} waits proposed for {len(parks)}, or one not committed")
    taken = [(at, f.get("tid"), *f.get("q", "?/?/?").split("/")) for at, f in rows("IPC_RECV_QUEUED_DELIVERED")]
    homes |= {(e, g) for _, tid, e, g, _ in taken if tid in (parent, child)}
    if len(homes) != 1:
        bad.append(f"QUEUE: calls, waits and answers at {sorted(homes)}")
    else:
        home = homes.pop()
        put = [(int(n), sender, at) for at, e, g, n, sender in queue if (e, g) == home]
        want = [(n + 1, parent if n < CALLS else child) for n in range(2 * CALLS)]
        if [p[:2] for p in put] != want:
            bad.append(f"QUEUE: {len(put)} messages, not 1 to {2 * CALLS} in order, the calls first")
        got_by = [(int(n), tid, at) for at, tid, e, g, n in taken if (e, g) == home]
        want = [(n + 1, child if n < CALLS else parent) for n in range(2 * CALLS)]
        if [g[:2] for g in got_by] != want:
            bad.append(f"QUEUE: {len(got_by)} messages taken, not each once, in order, by the other side")
        elif len(put) == len(got_by) and any(p[2] > g[2] for p, g in zip(put, got_by)):
            bad.append("QUEUE: a message was taken before it was there")
        # A request is taken before the child names it.
        elif len(got) == CALLS and any(
            g[2] > at for g, (at, _) in zip(got_by, rows("IPC_RESIDUAL2_PARK_REQUEST"))
        ):
            bad.append("QUEUE: a request was named before it was taken")

    # EMPTY: the kernel found the queue empty after the child was done and before the first answer,
    # and again after the last one.
    def at_of(marker, last=False):
        found = [at for at, _ in rows(marker)]
        return found[-1 if last else 0] if found else -1

    looks = [at for at, f in rows("IPC_RECV_PROBE_SPLIT_EMPTY")
             if f.get("tid") == parent and f.get("err") == "WouldBlock" and f["ends"] == "ok"]
    first_answer = min([t[0] for t in turns], default=-1)
    for what, low, high in (
        ("before the answers", at_of("IPC_RESIDUAL2_PARK_WITNESS_CHILD"), first_answer),
        ("after them", at_of("IPC_RESIDUAL2_PARK_REPLIES"), at_of("IPC_RESIDUAL2_PARK_WITNESS")),
    ):
        if low < 0 or not any(low < at < high for at in looks):
            bad.append(f"EMPTY: the kernel did not find the queue empty {what}")
    # EMPTY, and the cell's own verdict
    if (v.get("empty"), v.get("empty_again")) != ("1", "1"):
        bad.append("EMPTY: something was left in the endpoint")
    if (v.get("calls_ok"), v.get("calls_failed"), v.get("wrong")) != (str(CALLS), "0", "0"):
        bad.append(f"RUN: the cell's verdict is {v}")
    if v.get("result") != "1" or kv(lines[-1]).get("result") != "ok":
        bad.append("RUN: the cell did not end well")

    # COW
    shared = [(at, f) for at, f in rows("IPC_RESIDUAL2_PARK_REQUEST") if f.get("shared") == "1"]
    pages = [(at, f) for at, f in rows("VS2_RECV_PAGES") if f.get("tid") == child]
    call = [(at, f) for at, f in rows("VS2_RECV") if f.get("tid") == child and f.get("result") == "ok"]
    out = [f for _, f in rows("IPC_RESIDUAL2_PARK_SHARED")]
    if len(shared) != 1 or len(call) != 1 or len(out) != 1:
        bad.append(f"COW: {len(shared)} requests, {len(call)} calls into the shared pages")
    else:
        n = int(shared[0][1]["n"])
        if n >= len(calls) or not calls[n][2]:
            bad.append(f"COW: call {n} did not wait for room")
        if call[0][1].get("nr") != "5" or call[0][1].get("a3") != "0x0":
            bad.append("COW: not an NR 5 without a wait")
        if out[0].get("guards") != "1":
            bad.append("COW: the bytes around the message changed")
        states = [f for at, f in pages if call[0][0] < at < shared[0][0]]
        state = states[0] if len(states) == 1 else {}
        a = [p.split("/") for p in state.get("before", "").split(",")]
        b = [p.split("/") for p in state.get("after", "").split(",")]
        if [p[:2] for p in a] != [["0", "1"]] * 2 or [p[:2] for p in b] != [["1", "0"]] * 2:
            bad.append(f"COW: the pages were {state.get('before')} and are {state.get('after')}")
        elif len({p[2] for p in a + b}) != 4:
            bad.append("COW: a frame was not replaced")
        # The two outputs lie where the child put them, across the pages that the fork shared.
        f = call[0][1]
        asked = {"ptr": hex(PAGES + 0x1000 - 4), "len": str(LEN), "a4": hex(PAGES + 0x100), "a5": hex(META),
                 "err": "0"}
        for k, v in asked.items():
            if f.get(k) != v:
                bad.append(f"COW: the call has {k}={f.get(k)}, not {v}")
        # Its two private copies: these pages, from the frames before it to the frames after it.
        copies = [c for at, c in rows("VS2_RECV_COPY") if c.get("tid") == child]
        made = [tuple(c.get(k) for k in ("cpu", "asid", "va", "outcome", "old_pa", "new_pa")) for c in copies]
        want = [(f.get("cpu"), f.get("asid"), hex(PAGES + i * 0x1000), "committed", "0x" + a[i][-1], "0x" + b[i][-1])
                for i in range(min(len(a), len(b), 2))]
        if made != want:
            bad.append(f"COW: the copies were {made}, not {want}")
        # Registers, metadata and the child's own words name one capability.
        cap = shared[0][1].get("reply_cap", "?")
        if out[0].get("ret") != f"0/{LEN}/{cap}":
            bad.append(f"COW: the registers held {out[0].get('ret')} for capability {cap}")
        words = "/".join(f"{w:x}" for w in (1, LEN << 32 | 2 << 16, int(cap) if cap.isdigit() else 0, 1, 1))
        if out[0].get("meta") != words:
            bad.append(f"COW: the metadata is {out[0].get('meta')}, not {words}")
        # Nothing went into the pages between the fork and this call: they were copy-on-write then.
    return bad, counts


FIXTURE = "scripts/fixtures/ipc-residual2-park/pass-{}.txt"


READS = re.compile(
    r"(?:USER_LOG tid=\d+ msg=IPC_RESIDUAL2_PARK_|IPCCALL_QUEUED_SPLIT_OK|IPCCALL_PARK_SPLIT_PUBLISHED|U6_BLOCKING_SEND_COMMIT"
    r"|U6_SEND_COMPLETION_PUBLISHED|IPC_RECV_REPLY_CAP_(?:RESPONDER_BOUND|WAITER_CAP_SET)|IPC_REPLY_QUEUED_SPLIT_OK"
    r"|IPCREPLY_DIRECT_REFUSED_PRE_LOCK|IPC_EP_ENQ|IPC_RECV_QUEUED_DELIVERED|IPC_RECV_PROBE_SPLIT_EMPTY|VS2_RECV"
    r"|IPC_RECV_SPLIT_REFILL_WAKE_APPLY|" + "|".join(RESUMED) + r")[\w ].*"
)


def excerpt(text):
    """The lines of the interval that the grader reads, for a fixture."""
    return "".join(m.group(0).rstrip() + "\n" for m in map(READS.search, interval(text) or []) if m)


def _nth(marker, n, edit):
    """Edit (or, with None, drop) the n-th line that has `marker`; -1 is the last."""

    def run(text):
        lines = text.split("\n")
        at = [i for i, line in enumerate(lines) if re.search(marker, line)][n]
        lines[at : at + 1] = [] if edit is None else edit(lines[at])
        return "\n".join(lines)

    return run


def _sub(old, new):
    def edit(line):
        changed = re.sub(old, new, line, count=1)
        assert changed != line, line
        return [changed]

    return edit


def _chain(*edits):
    def run(text):
        for e in edits:
            text = e(text)
        return text

    return run


REQUEST = "IPC_RESIDUAL2_PARK_REQUEST "
MUTATIONS = [
    ("missing tail", _chain(_nth(REQUEST, -1, None), _nth("RESPONDER_BOUND", -1, None)), "RECEIPT:"),
    ("tail only published", _nth("RESPONDER_BOUND", -1, None), "RECEIPT: call 19 "),
    ("a gap", _nth(REQUEST, 9, None), "RECEIPT: the child names 19"),
    ("a duplicate", _nth(REQUEST, 9, lambda line: [line, line]), "RECEIPT: the child names 21"),
    ("out of order", _nth(REQUEST, 9, _sub(r"seq=9\b", "seq=10")), "RECEIPT: the child names 20"),
    ("another record generation", _nth("RESPONDER_BOUND", 12, _sub(r"reply_gen=(\d+)", r"reply_gen=9\1")),
     "RECEIPT: call 12 "),
    ("a capability that is not the child's", _nth(REQUEST, 12, _sub(r"reply_cap=\d+", "reply_cap=7")),
     "RECEIPT: call 12 has capability"),
    ("another receiver", _nth("RESPONDER_BOUND", 14, _sub(r"responder_tid=\d+", "responder_tid=1")),
     "RECEIPT: call 14 "),
    ("another sender", _nth(REQUEST, 3, _sub(r"sender=1\b", "sender=2")), "RECEIPT: a request from"),
    ("a wake marker and no completion", _nth("U6_SEND_COMPLETION_PUBLISHED", 5, None),
     "ADMIT: wait"),
    ("no resumption", _nth("|".join(RESUMED), 5, None), "ADMIT: wait"),
    ("another send generation", _nth("|".join(RESUMED), 5, _sub(r"blocked_generation=(\d+)", r"blocked_generation=9\1")),
     "ADMIT: wait"),
    ("nobody waited", lambda t: re.sub("IPCCALL_PARK_SPLIT_PUBLISHED", "IPCCALL_QUEUED_SPLIT_OK", t),
     "PUBLISH: only 0"),
    ("an answer that is missing", _nth("IPC_REPLY_QUEUED_SPLIT_OK", 4, None), "REPLY:"),
    ("a second answer", _nth("IPC_RESIDUAL2_PARK_REPLIES", 0, _sub("refused_again=20", "refused_again=19")),
     "REPLY:"),
    ("a request left behind", _nth("PARK_WITNESS calls_ok", 0, _sub("empty=1", "empty=0")), "EMPTY:"),
    ("a private page at entry", _nth("VS2_RECV_PAGES", 0, _sub("before=0/1/", "before=1/0/")), "COW:"),
    ("a changed neighbour", _nth("IPC_RESIDUAL2_PARK_SHARED", 0, _sub("guards=1", "guards=0")), "COW:"),
    # VM-COPYOUT3: one field each, on a log that passes otherwise.
    ("a waiting call at another generation", _nth("IPCCALL_PARK_SPLIT_PUBLISHED", 3, _sub("endpoint_generation=1", "endpoint_generation=2")),
     "QUEUE: calls, waits and answers"),
    ("a queued call at another generation", _nth("IPCCALL_QUEUED_SPLIT_OK", 3, _sub("endpoint_generation=1", "endpoint_generation=2")),
     "QUEUE: calls, waits and answers"),
    ("a wait at another generation", _nth("U6_BLOCKING_SEND_COMMIT ", 3, _sub("endpoint_generation=1", "endpoint_generation=2")),
     "QUEUE: calls, waits and answers"),
    ("an answer at another generation", _nth("IPC_REPLY_QUEUED_SPLIT_OK", 7, _sub("endpoint_generation=1", "endpoint_generation=2")),
     "QUEUE: calls, waits and answers"),
    ("a message of another queue generation", _nth("IPC_EP_ENQ q=6/", 7, _sub(r"q=6/1/", "q=6/2/")), "QUEUE: 39 messages,"),
    ("a queue number twice", _nth("IPC_EP_ENQ q=6/", 7, _sub(r"q=6/1/\d+", "q=6/1/7")), "QUEUE: 40 messages, not"),
    ("taken by the other side", _nth("IPC_RECV_QUEUED_DELIVERED", 30, _sub(r"tid=1\b", "tid=10011")), "QUEUE: 40 messages taken"),
    ("a wait that failed", _nth("U6_BLOCKING_SEND_COMMITTED", 4, _sub("result=ok", "result=refused")), "ADMIT: wait"),
    ("a completion that failed", _nth("U6_SEND_COMPLETION_PUBLISHED", 4, _sub("result=ok", "result=refused")), "ADMIT: wait"),
    ("a wrong byte at the receiver", _nth("PARK_WITNESS_CHILD", 0, _sub("wrong=0", "wrong=1")), "RECEIPT: the child reports"),
    ("a second try told to wait", _nth("IPCREPLY_DIRECT_REFUSED_PRE_LOCK", 6, _sub("err=InvalidCapability", "err=WouldBlock")),
     "REPLY: second try 6"),
    ("a second try that copied", _nth("IPCREPLY_DIRECT_REFUSED_PRE_LOCK", 6, _sub("reply_copies=0", "reply_copies=1")),
     "REPLY: second try 6"),
    ("a second try missing", _nth("IPCREPLY_DIRECT_REFUSED_PRE_LOCK", 6, None), "REPLY: 39 answers and refusals"),
    ("a copy of another page", _nth("VS2_RECV_COPY", 1, _sub(r"va=0x3a681000", "va=0x3a682000")), "COW: the copies"),
    ("a copy to another frame", _nth("VS2_RECV_COPY", 0, _sub(r"new_pa=0x", "new_pa=0x1")), "COW: the copies"),
    ("a copy that failed", _nth("VS2_RECV_COPY", 0, _sub("outcome=committed", "outcome=refused_allocation")), "COW: the copies"),
    ("another payload pointer", _nth("VS2_RECV tid=", 0, _sub("ptr=0x3a680ffc", "ptr=0x3a680ff8")), "COW: the call has ptr="),
    ("another metadata pointer", _nth("VS2_RECV tid=", 0, _sub("a4=0x3a680100", "a4=0x3a680140")), "COW: the call has a4="),
    ("an error on a success", _nth("VS2_RECV tid=", 0, _sub("err=0", "err=8")), "COW: the call has err="),
    ("another capability in the metadata", _nth("IPC_RESIDUAL2_PARK_SHARED", 0, _sub(r"(meta=1/[0-9a-f]+)/[0-9a-f]+/", r"\1/10099/")),
     "COW: the metadata"),
    ("another capability in the registers", _nth("IPC_RESIDUAL2_PARK_SHARED", 0, _sub(r"ret=0/10/\d+", "ret=0/10/7")),
     "COW: the registers"),
    ("the parent's word for an empty queue", lambda t: "\n".join(l for l in t.split("\n") if "PROBE_SPLIT_EMPTY" not in l),
     "EMPTY: the kernel did not"),
    ("empty for another reason", _nth("IPC_RECV_PROBE_SPLIT_EMPTY", -1, _sub("err=WouldBlock", "err=TimedOut")),
     "EMPTY: the kernel did not find the queue empty after"),
    ("a cut log", lambda t: t.split("IPC_RESIDUAL2_PARK_WITNESS_DONE")[0], "RUN: no complete"),
]


def _swapped(text):
    """The parent takes an answer before, or after, the child has tried that capability again: a
    timer may put either first. Swap the two lines for answer 6."""
    lines = text.split("\n")
    a = [i for i, line in enumerate(lines) if "IPCREPLY_DIRECT_REFUSED_PRE_LOCK" in line][6]
    b = [i for i, line in enumerate(lines) if re.search(r"IPC_RECV_QUEUED_DELIVERED tid=1\b", line)][6]
    lines[a], lines[b] = lines[b], lines[a]
    return "\n".join(lines)


def self_test():
    failed = 0
    for arch in ("x86_64", "aarch64", "riscv64"):
        text = open(FIXTURE.format(arch), encoding="utf-8").read()
        bad, _ = grade(text)
        failed += bool(bad)
        print(f"[self-test] {arch} pass-fixture {'FAIL ' + '; '.join(bad) if bad else 'ok'}")
        bad, _ = grade(_swapped(text))
        failed += bool(bad)
        print(f"[self-test] {arch} the other order of an answer and a second try: {'FAIL ' + '; '.join(bad) if bad else 'ok'}")
        for name, mutate, want in MUTATIONS:
            changed = mutate(text)
            bad, _ = grade(changed)
            ok = changed != text and any(want in b for b in bad)
            failed += not ok
            print(f"[self-test] {arch} {name}: {'refused' if ok else 'NOT REFUSED'} ({bad[:1]})")
    print(f"IPC_RESIDUAL2_PARK_SELF_TEST cases={3 * (len(MUTATIONS) + 2)} failed={failed}")
    return 1 if failed else 0


def main():
    p = argparse.ArgumentParser()
    p.add_argument("log", nargs="?")
    p.add_argument("--arch", default="?")
    p.add_argument("--delivery-only", action="store_true")
    p.add_argument("--self-test", action="store_true")
    p.add_argument("--excerpt", action="store_true", help="print the lines the grader reads")
    a = p.parse_args()
    if a.self_test:
        return self_test()
    text = open(a.log, encoding="utf-8", errors="replace").read()
    if a.excerpt:
        print(excerpt(text), end="")
        return 0
    bad, counts = grade(text, a.delivery_only)
    for b in bad:
        print(f"[fail] {b}")
    shown = " ".join(f"{k}={v}" for k, v in counts.items())
    print(f"IPC_RESIDUAL2_PARK_GRADE arch={a.arch} {shown} result={'fail' if bad else 'ok'}")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
