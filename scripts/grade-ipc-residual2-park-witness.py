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

--delivery-only leaves REPLY, EMPTY and COW out, for logs from before they existed.
Exit status 0 = sealed, 1 = not sealed.
"""
import argparse
import re
import sys

CALLS = 20
PARKS = 8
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
                out.append((at, kv(line[found.start():])))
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

    # REPLY
    answers = [f for _, f in rows("IPC_REPLY_QUEUED_SPLIT_OK") if f.get("replier_tid") == child]
    if [(f.get("record_index"), f.get("record_generation")) for f in answers] != records:
        bad.append(f"REPLY: {len(answers)} answers do not match the calls")
    tries = [f for _, f in rows("IPC_RESIDUAL2_PARK_REPLIES")]
    if [(f.get("answered"), f.get("refused_again")) for f in tries] != [(str(CALLS), str(CALLS))]:
        bad.append(f"REPLY: the child reports {tries}")
    verdict = [f for _, f in rows("IPC_RESIDUAL2_PARK_WITNESS")]
    v = verdict[0] if len(verdict) == 1 else {}
    if v.get("replies") != str(CALLS):
        bad.append(f"REPLY: the parent has {v.get('replies')} replies")
    counts["answered"] = len(answers)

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
        # Nothing went into the pages between the fork and this call: they were copy-on-write then.
    return bad, counts


FIXTURE = "scripts/fixtures/ipc-residual2-park/pass-{}.txt"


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
    ("a cut log", lambda t: t.split("IPC_RESIDUAL2_PARK_WITNESS_DONE")[0], "RUN: no complete"),
]


def self_test():
    failed = 0
    for arch in ("x86_64", "aarch64", "riscv64"):
        text = open(FIXTURE.format(arch), encoding="utf-8").read()
        bad, _ = grade(text)
        failed += bool(bad)
        print(f"[self-test] {arch} pass-fixture {'FAIL ' + '; '.join(bad) if bad else 'ok'}")
        for name, mutate, want in MUTATIONS:
            changed = mutate(text)
            bad, _ = grade(changed)
            ok = changed != text and any(want in b for b in bad)
            failed += not ok
            print(f"[self-test] {arch} {name}: {'refused' if ok else 'NOT REFUSED'} ({bad[:1]})")
    print(f"IPC_RESIDUAL2_PARK_SELF_TEST cases={3 * (len(MUTATIONS) + 1)} failed={failed}")
    return 1 if failed else 0


def main():
    p = argparse.ArgumentParser()
    p.add_argument("log", nargs="?")
    p.add_argument("--arch", default="?")
    p.add_argument("--delivery-only", action="store_true")
    p.add_argument("--self-test", action="store_true")
    a = p.parse_args()
    if a.self_test:
        return self_test()
    text = open(a.log, encoding="utf-8", errors="replace").read()
    bad, counts = grade(text, a.delivery_only)
    for b in bad:
        print(f"[fail] {b}")
    shown = " ".join(f"{k}={v}" for k, v in counts.items())
    print(f"IPC_RESIDUAL2_PARK_GRADE arch={a.arch} {shown} result={'fail' if bad else 'ok'}")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
