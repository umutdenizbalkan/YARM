#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""STORAGE-TRANSPORT1 — grade one boot of the live registered sector transport witness.

The witness (crates/yarm-control-plane-servers/src/control_plane/init/storage_transport_witness.rs)
runs init (client) -> blkcache -> the memory-backed block service. Rules:

  CORE      the architecture's core smoke passed (strict when run strict).
  DONE      ST1_WITNESS_DONE ok=1 once, and no ST1_EXPECT_FAIL.
  REGISTER  every buffer the witness allocated with NR 13 object mode was zeroed and registered.
  CYCLES    three registered READ cycles (1, 3, 8 sectors; nonzero LBA and buffer offset): status
            Ok, the bytes the witness wrote to the device directly, guards intact on both sides.
  WRITES    three registered WRITE cycles: status Ok, every sector read back from the DEVICE
            directly (inline reads to the block service, not through blkcache) equals what the
            client wrote, the neighbouring sectors unchanged.
  INLINE    F09/F10 through the real wrappers: a sector written through blkcache's inline path in
            94-byte chunks (a 128-byte NR 6 frame) lands on the device, and reads back through
            blkcache's inline read in 104-byte chunks.
  REFUSE    wrong direction, out of range (LBA, count, buffer), stale after unregister and stale
            after the slot is reused are refused with their statuses, the device unchanged, and a
            fresh registration works.
  F11       a delayed reply: the request times out (its client buffer untouched); the next request
            is answered by its own reply with its own data; blkcache logged the timeout and then
            discarded the late completion, both inside the step.
  QUEUE     the block service's endpoint filled while it slept inside a delayed request (C timed
            out in blkcache): init's bounded flood (NR 1, one-tick timeout) was answered TimedOut
            once the endpoint was full; blkcache's NR 6 for the next request (D) parked on that
            endpoint (it has no send timeout in the ABI, finding F18: the kernel's
            IPCCALL_PARK_SPLIT_PUBLISHED / U6_BLOCKING_SEND_COMMIT for blkcache's tid inside the
            step) and, once the service drained, D was answered by its own reply with its own
            data, C's quarantined slot fenced free; a request after it (E) worked.
  PARTIAL   NR 13 object mode refused an overlapping range, more than 16 pages, write-only and
            execute, leaving the existing mapping intact.
  RESTART   one replacement block service and one replacement blkcache (exactly two extra late
            spawns: PM_ELF_ZC_DONE image 8 and image 9 twice each): blkcache released the old
            staging (reason=backend_replaced), registered a new one, discarded the old instance's
            late reply as a stray, and read the NEW device; the new blkcache refused the old
            instance's registration with a different epoch and served its own.
  OWNER     a fork child registered a buffer, sent a request the block service holds for 2 s,
            waited for blkcache's forwarded stamp in its buffer (forwarded=1: blkcache had SENT the
            request to the block service; an ordering signal, not a timer) and exited while it was
            in flight; blkcache's reply to it was refused (the ORIGINAL
            blkcache, INIT_BLKCACHE_SPAWN's child_tid, which the child called and the witness keeps
            through this step, logged BLKCACHE_REPLY_REFUSED for READ_REG inside the step: the
            request outlived its owner), blkcache swept the dead owner's
            registration (OWNERS_SWEPT count=1) and PM reaped the child (status 0).
  INJECTED  every line the smoke excuses from the core smokes' blocker scans is one the witness
            caused, in exactly that number: four VIRTIO_BLK_REPLY_REFUSED opcode=0x213 (three from
            the first block service: late, queue, backend replacement; one from the replacement:
            owner exit), one BLKCACHE_REPLY_REFUSED opcode=14 from the original blkcache, and one
            IPCREPLY_DIRECT_REFUSED_PRE_LOCK terminal=IdentityMismatch by that blkcache, of the
            record the exited owner's call opened.
  COMPANION every refusal INJECTED validates has exactly one companion line from the user runtime's
            settled-reply policy, `USER_RT_REPLY_SETTLED attempts=1 ok=0 err=Some(WrongObject)`
            (VFS-RING1 recovery, commit seven: virtio-blk and blkcache reply through
            `settle_reply`, which logs every refused reply; the smoke excuses that exact line too).
            Each is paired with its refusal one-to-one: the same TID, the same witness operation
            (late, queue, backend replacement, owner exit: from its ST1_*_BEGIN to its result
            line), before the refusal, with any other output between them. So: three from the
            original block service, one from its replacement, one from the original blkcache. A
            refusal without a companion, a companion without a refusal (another TID, another
            operation, an extra one) or a failed settled reply of any other form fails.
  PM_LATE   (VFS-RING1 recovery, tenth commit; scripts/lib/pm-late-reply.py, one rule on every
            port) zero or one process-manager late reply to the supervisor's startup lifecycle
            query, accepted only with its whole chain: the supervisor's query and timeout, the
            kernel's single Timeout commit and the PM's pre-lock refusal of the same record index
            and generation (no copies, wakes or mutations), the PM's settled-reply line and
            PM_REPLY_REFUSED opcode=12. Its lines are then left out of this grader's own counts,
            which stay exact; an incomplete chain, or a second one, fails.
            Here: the witness still owes all five of its own companions (COMPANION).
  LEDGER    the kernel ledger at each checkpoint (the last ST1_LEDGER of init before its
            ST1_CHECKPOINT): warm holds exactly blkcache's staging object (one object, two pages);
            every steady step (cycles, inline, refusals, late, queue, partial) equals warm in
            objects, pages, capability and mapping references, transfer mappings, free frames and
            the occupancy of init's, blkcache's and the block service's CNodes; after the backend
            replacement the object, page, reference and mapping counts equal warm (the old staging
            went, a new one came); after the cache replacement and after the owner exit they are
            exactly twice warm (one staging per blkcache instance) — the child's buffer is gone.
  F16       (VFS-SESSION1) every reply the first block service could not deliver — its caller's
            deadline or exit had settled the record — freed the dead reply capability it held:
            one kernel IPCREPLY_DEAD_SLOT_RECLAIMED replier_tid=<block service> per
            VIRTIO_BLK_REPLY_REFUSED of it, at every checkpoint. So the block service's CNode
            equals warm at every steady step (STORAGE-TRANSPORT1 accounted one leaked slot per
            refusal instead; the LEDGER expectation is refusals minus reclaims, which is now zero).
"""
import argparse
import re
import sys


def _pm_late_reply():
    """scripts/lib/pm-late-reply.py, the shared PM_LATE check, loaded by path (this grader runs
    under `python3 -I`; no bytecode is written beside it)."""
    import importlib.util
    import os
    path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "lib", "pm-late-reply.py")
    spec = importlib.util.spec_from_file_location("pm_late_reply", path)
    mod = importlib.util.module_from_spec(spec)
    keep, sys.dont_write_bytecode = sys.dont_write_bytecode, True
    try:
        spec.loader.exec_module(mod)
    finally:
        sys.dont_write_bytecode = keep
    return mod


STEADY = ["read_1", "write_1", "read_3", "write_3", "read_8", "write_8",
          "inline", "refusals", "late", "queue", "partial"]
ORDER = ["warm"] + STEADY + ["backend_replaced", "cache_replaced", "owner_exit"]
COUNTS = ("objects", "pages", "cap_refs", "map_refs", "transfer_mappings")
# COMPANION: the witness operations that cause refusals, each from its BEGIN line to its result line.
ST1_OPS = (("late", "ST1_LATE_BEGIN", "ST1_LATE "), ("queue", "ST1_QUEUE_BEGIN", "ST1_QUEUE "),
           ("backend_replace", "ST1_BACKEND_REPLACE_BEGIN", "ST1_BACKEND_REPLACE "),
           ("owner_exit", "ST1_OWNER_EXIT_BEGIN", "ST1_OWNER_EXIT "))
REFUSALS = ("msg=VIRTIO_BLK_REPLY_REFUSED ", "msg=BLKCACHE_REPLY_REFUSED ")
COMPANION_EXACT = "msg=USER_RT_REPLY_SETTLED attempts=1 ok=0 err=Some(WrongObject)"


def grade_companions(lines, fail, excused=frozenset()):
    """COMPANION (see the module docs). Returns the pairs as (operation, tid) for the report.
    `excused`: the line indices of an accepted PM_LATE chain, left out of the count."""
    spans = []
    for name, begin, end in ST1_OPS:
        b, _ = first(lines, begin)
        e = next((i for i in range(b + 1, len(lines)) if end in lines[i]), None) if b is not None else None
        if b is None or e is None:
            fail("COMPANION", f"witness operation {name} has no {begin} .. {end.strip()} span")
        else:
            spans.append((name, b, e))
    op_of = lambda i: next((n for n, b, e in spans if b <= i <= e), None)
    tid_of = lambda l: kv(l[l.index("USER_LOG "):]).get("tid") if "USER_LOG " in l else None
    comps = []
    for i, l in enumerate(lines):
        if "msg=USER_RT_REPLY_SETTLED " in l and " ok=0 " in l + " " and i not in excused:
            if not l.rstrip().endswith(COMPANION_EXACT):
                fail("COMPANION", f"a failed settled reply of another form: {l.strip()[:120]}")
            comps.append(i)
    used, pairs = set(), []
    for j, l in enumerate(lines):
        if not any(r in l for r in REFUSALS):
            continue
        t, op = tid_of(l), op_of(j)
        cand = [i for i in comps if i < j and i not in used and tid_of(lines[i]) == t and op_of(i) == op]
        if not cand:
            fail("COMPANION", f"refusal without its companion (tid {t}, operation {op}): {l.strip()[:120]}")
            continue
        used.add(cand[-1])
        pairs.append((op, t))
    for i in comps:
        if i not in used:
            fail("COMPANION", f"companion without a refusal of the same TID and operation (tid "
                              f"{tid_of(lines[i])}, operation {op_of(i)})")
    return pairs


def kv(line):
    return dict(re.findall(r"(\w+)=([^\s]+)", line))


def lines_with(lines, prefix):
    return [(i, l) for i, l in enumerate(lines) if prefix in l]


def first(lines, prefix):
    hits = lines_with(lines, prefix)
    return hits[0] if hits else (None, None)


def between(lines, a, b, needle):
    if a is None or b is None:
        return []
    return [l for l in lines[a:b] if needle in l]


def grade(text, core_rc):
    lines = text.splitlines()
    fails = []

    def fail(rule, why):
        fails.append((rule, why))

    if core_rc != 0:
        fail("CORE", f"core smoke rc={core_rc}")

    done = lines_with(lines, "ST1_WITNESS_DONE")
    if len(done) != 1 or "ok=1" not in done[0][1]:
        fail("DONE", f"ST1_WITNESS_DONE lines={[l for _, l in done]}")
    for _, l in lines_with(lines, "ST1_EXPECT_FAIL"):
        fail("DONE", l.strip())

    regs = [kv(l) for _, l in lines_with(lines, "ST1_REGISTER ")]
    if not regs or any(r.get("zeroed") != "1" for r in regs):
        fail("REGISTER", "an allocation was not zeroed or none were made")
    parent_regs = [r for r in regs if r.get("ok") != "1"]
    if parent_regs:
        fail("REGISTER", f"{len(parent_regs)} registration(s) failed")

    cyc = [kv(l) for _, l in lines_with(lines, "ST1_CYCLE ")]
    reads = [c for c in cyc if c.get("kind") == "read"]
    writes = [c for c in cyc if c.get("kind") == "write"]
    if [r.get("sectors") for r in reads] != ["1", "3", "8"] or not all(
        r.get("status") == "Ok" and r.get("data_ok") == "1" and r.get("guard_ok") == "1"
        and r.get("lba") != "0" and r.get("off") != "0" for r in reads):
        fail("CYCLES", f"reads={reads}")
    if [w.get("sectors") for w in writes] != ["1", "3", "8"] or not all(
        w.get("status") == "Ok" and w.get("device_ok") == "1" and w.get("neighbours_ok") == "1"
        for w in writes):
        fail("WRITES", f"writes={writes}")

    _, inl = first(lines, "ST1_INLINE ")
    k = kv(inl or "")
    if not inl or not (k.get("write_ok") == k.get("device_ok") == k.get("read_ok") == "1"
                       and k.get("write_chunk") == "94" and k.get("request_frame") == "128"
                       and k.get("read_chunk") == "104"):
        fail("INLINE", inl or "missing")

    _, ref = first(lines, "ST1_REFUSE ")
    _, ref2 = first(lines, "ST1_REFUSE_STALE ")
    k = kv((ref or "") + " " + (ref2 or ""))
    ref = ref and ref2 and (ref + " | " + ref2)
    want = {"wrong_direction": "WrongDirection", "device_unchanged": "1",
            "out_of_range_lba": "OutOfRange", "out_of_range_count": "OutOfRange",
            "out_of_range_buffer": "OutOfRange", "unregister": "Ok",
            "stale_after_unregister": "Stale", "slot_reused": "1",
            "stale_after_reuse": "Stale", "fresh": "Ok"}
    if not ref or any(k.get(f) != v for f, v in want.items()):
        fail("REFUSE", ref or "missing")

    lb, _ = first(lines, "ST1_LATE_BEGIN")
    le, late = first(lines, "ST1_LATE ")
    k = kv(late or "")
    if not late or not (k.get("a_status") == "TimedOut" and k.get("a_wrote_nothing") == "1"
                        and k.get("b_status") == "Ok" and k.get("b_data_ok") == "1"
                        and k.get("a_data_absent") == "1"):
        fail("F11", late or "missing")
    if not between(lines, lb, le, "BLKCACHE_ST_TIMED_OUT"):
        fail("F11", "no blkcache timeout inside the late step")
    # The late completion either arrives and is discarded, or (this kernel) the block service's
    # reply is refused because blkcache's deadline settled the reply record, and the next
    # completed exchange fences the quarantined slot free.
    discarded = between(lines, lb, le, "BLKCACHE_ST_LATE_DISCARDED")
    refused = between(lines, lb, le, "VIRTIO_BLK_REPLY_REFUSED")
    lifted = between(lines, lb, le, "BLKCACHE_ST_QUARANTINE_LIFTED")
    if not (discarded or (refused and lifted)):
        fail("F11", f"late completion neither discarded nor refused-and-fenced "
                    f"(discarded={len(discarded)} refused={len(refused)} lifted={len(lifted)})")

    qb, _ = first(lines, "ST1_QUEUE_BEGIN")
    qe, q = first(lines, "ST1_QUEUE ")
    k = kv(q or "")
    if not q or not (k.get("c_status") == "TimedOut" and k.get("flood_err") in ("TimedOut", "QueueFull", "WouldBlock")
                     and int(k.get("flood_sent", "0")) >= 1 and k.get("d_status") == "Ok"
                     and k.get("d_data_ok") == "1"):
        fail("QUEUE", q or "missing")
    _, l = first(lines, "INIT_BLKCACHE_SPAWN_V5_CALL_RETURN")
    bc_tid = kv(l).get("child_tid") if l else None
    parked = [x for x in between(lines, qb, qe, f"tid={bc_tid} ")
              if bc_tid and ("IPCCALL_PARK_SPLIT_PUBLISHED" in x or "U6_BLOCKING_SEND_COMMIT" in x)]
    if not parked:
        fail("QUEUE", f"no kernel record of blkcache (tid {bc_tid}) parking its send on the full endpoint")
    if not (between(lines, qb, qe, "BLKCACHE_ST_QUARANTINE_LIFTED")
            or between(lines, qb, qe, "BLKCACHE_ST_LATE_DISCARDED")):
        fail("QUEUE", "C's quarantined staging slot was not freed by D's completion")
    _, qa = first(lines, "ST1_QUEUE_AFTER")
    k = kv(qa or "")
    if not qa or k.get("e_status") != "Ok" or k.get("e_data_ok") != "1":
        fail("QUEUE", qa or "no request after the backlog")

    _, part = first(lines, "ST1_PARTIAL ")
    k = kv(part or "")
    if not part or any(k.get(f) != "1" for f in ("overlap_refused", "over_limit_refused",
                                                  "write_only_refused", "exec_refused", "held_intact")):
        fail("PARTIAL", part or "missing")

    for img in ("7", "8", "9"):
        n = len([l for l in lines if re.search(rf"PM_ELF_ZC_DONE image_id={img}\b", l)])
        want_n = 1 if img == "7" else 2
        if n != want_n:
            fail("RESTART", f"PM_ELF_ZC_DONE image_id={img} count={n} expected={want_n}")
    bb, _ = first(lines, "ST1_BACKEND_REPLACE_BEGIN")
    be, br = first(lines, "ST1_BACKEND_REPLACE ")
    k = kv(br or "")
    if not br or not (k.get("f_status") == "TimedOut" and k.get("replaced") == "1" and k.get("admin") == "1"
                      and k.get("g_status") == "Ok" and k.get("g_from_new_device") == "1"
                      and k.get("h_status") == "Ok" and k.get("h_from_new_device") == "1"):
        fail("RESTART", br or "no backend replacement")
    if not between(lines, bb, be, "BLKCACHE_ST_STAGING_RELEASED reason=backend_replaced"):
        fail("RESTART", "old staging not released on replacement")
    if not between(lines, bb, be, "BLKCACHE_ST_STAGING_READY"):
        fail("RESTART", "no new staging registered with the new block service")
    old_vb = None
    _, l = first(lines, "INIT_VIRTIO_BLK_SPAWN_V5_CALL_RETURN")
    if l:
        old_vb = kv(l).get("child_tid")
    old_refused = [x for x in between(lines, bb, be, "VIRTIO_BLK_REPLY_REFUSED")
                   if old_vb and f"tid={old_vb} " in x]
    if not (between(lines, bb, be, "BLKCACHE_ST_STRAY_DISCARDED") or old_refused):
        fail("RESTART", "the old instance's late reply was neither refused nor discarded")
    epochs = [kv(l).get("backend_epoch") for l in lines if "BLKCACHE_ST_STAGING_READY" in l]
    if len(epochs) != 3 or len(set(epochs[:2])) != 2:
        fail("RESTART", f"staging registrations={epochs} (want 3: warm, new backend, new cache)")
    _, cr = first(lines, "ST1_CACHE_REPLACE ")
    k = kv(cr or "")
    if not cr or not (k.get("registered") == "1" and k.get("admin") == "1"
                      and k.get("old_at_new") in ("Stale", "UnknownRegistration")
                      and k.get("epochs_differ") == "1" and k.get("new_status") == "Ok"
                      and k.get("new_data_ok") == "1"):
        fail("RESTART", cr or "no cache replacement")

    ob, _ = first(lines, "ST1_OWNER_EXIT_BEGIN")
    oe, ox = first(lines, "ST1_OWNER_EXIT ")
    _, child = first(lines, "ST1_CHILD_EXIT")
    k = kv(ox or "")
    ck = kv(child or "")
    if not child or ck.get("registered") != "1" or ck.get("sent") != "1" or ck.get("forwarded") != "1":
        fail("OWNER", child or "no child exit")
    if not ox or k.get("after_status") != "Ok" or k.get("reap_status") != "0":
        fail("OWNER", ox or "missing")
    if not between(lines, ob, oe, "BLKCACHE_ST_OWNERS_SWEPT count=1"):
        fail("OWNER", "blkcache did not sweep the dead owner's registration")
    # The witness keeps the original blkcache through the owner-exit step.
    _, l = first(lines, "INIT_BLKCACHE_SPAWN_V5_CALL_RETURN")
    bc1 = kv(l).get("child_tid") if l else None
    if not [x for x in between(lines, ob, oe, "BLKCACHE_REPLY_REFUSED")
            if bc1 and f"tid={bc1} " in x and "opcode=14 " in x]:
        fail("OWNER", f"no refused READ_REG reply from blkcache (tid {bc1}): the request did not outlive its owner")

    # ── INJECTED ──
    _, l = first(lines, "INIT_VIRTIO_BLK_SPAWN_V5_CALL_RETURN")
    vb1 = kv(l).get("child_tid") if l else None
    _, br2 = first(lines, "ST1_BACKEND_REPLACE ")
    vb2 = kv(br2 or "").get("new_tid")
    vref = [kv(x) for x in lines if "msg=VIRTIO_BLK_REPLY_REFUSED " in x]
    by = lambda t: len([v for v in vref if v.get("tid") == t])
    if len(vref) != 4 or by(vb1) != 3 or by(vb2) != 1 or any(v.get("opcode") != "0x213" for v in vref):
        fail("INJECTED", f"block-service refused replies {[(v.get('tid'), v.get('opcode')) for v in vref]} "
                         f"(want 3 from {vb1}, 1 from {vb2}, all 0x213)")
    bref = [kv(x) for x in lines if "msg=BLKCACHE_REPLY_REFUSED " in x]
    if [(b.get("tid"), b.get("opcode")) for b in bref] != [(bc1, "14")]:
        fail("INJECTED", f"blkcache refused replies {[(b.get('tid'), b.get('opcode')) for b in bref]} "
                         f"(want one READ_REG from {bc1})")
    child = kv(ox or "").get("child")
    # Every route an NR 6 can take names its caller and record: DIRECT (caller_tid=), QUEUED,
    # DELIVER and PARK (tid=).
    child_recs = {(kv(x).get("record_index"), kv(x).get("record_generation")) for x in lines
                  if re.match(rf"IPCCALL_(DIRECT_SPLIT_OK caller_tid|(QUEUED|DELIVER)_SPLIT_OK tid|PARK_SPLIT_PUBLISHED tid)={child} ", x)}
    idm = [kv(x) for x in lines if x.startswith("IPCREPLY_DIRECT_REFUSED_PRE_LOCK") and "terminal=IdentityMismatch" in x]
    if len(idm) != 1 or idm[0].get("replier_tid") != bc1 or \
            (idm[0].get("record_index"), idm[0].get("record_generation")) not in child_recs:
        fail("INJECTED", f"identity-mismatch refusals {[(i.get('replier_tid'), i.get('record_index'), i.get('record_generation')) for i in idm]} "
                         f"(want one by {bc1} of the owner's call record {sorted(child_recs)})")
    if not [l for l in lines if "PM_ST1_REAP_EXITED_CHILD" in l and "status=0" in l]:
        fail("OWNER", "PM did not reap the child")
    pm = _pm_late_reply().account(lines)
    for why in pm["problems"]:
        fail("PM_LATE", why)
    pairs = grade_companions(lines, fail, pm["lines"])
    want = sorted([("late", vb1), ("queue", vb1), ("backend_replace", vb1), ("owner_exit", vb2),
                   ("owner_exit", bc1)], key=str)
    if sorted(pairs, key=str) != want:
        fail("COMPANION", f"companion pairs {sorted(pairs, key=str)} (want {want})")

    # ── ledger ──
    pids = {"1"}
    for marker in ("INIT_BLKCACHE_SPAWN_V5_CALL_RETURN", "INIT_VIRTIO_BLK_SPAWN_V5_CALL_RETURN"):
        _, l = first(lines, marker)
        if l:
            pids.add(kv(l).get("child_tid"))
    _, l = first(lines, "INIT_VIRTIO_BLK_SPAWN_V5_CALL_RETURN")
    vb_pid = kv(l).get("child_tid") if l else None
    ledgers = {}
    refused_at = {}
    refused = 0
    reclaimed_at = {}
    reclaimed = 0
    last = None
    cnodes = {}
    for l in lines:
        if "VIRTIO_BLK_REPLY_REFUSED" in l and vb_pid and f"tid={vb_pid} " in l:
            refused += 1
        if "IPCREPLY_DEAD_SLOT_RECLAIMED " in l and vb_pid and f"replier_tid={vb_pid} " in l:
            reclaimed += 1
        if "ST1_LEDGER " in l:
            d = kv(l)
            if d.get("tid") == "1":
                last = d
                cnodes = {}
        elif "ST1_LEDGER_CNODE" in l and last is not None:
            d = kv(l)
            cnodes[d.get("pid")] = d.get("occupied")
        elif "ST1_CHECKPOINT tag=" in l:
            tag = kv(l).get("tag")
            if last is None:
                fail("LEDGER", f"no ledger before checkpoint {tag}")
            else:
                ledgers[tag] = (dict(last), dict(cnodes))
                refused_at[tag] = refused
                reclaimed_at[tag] = reclaimed
            last = None
    missing = [t for t in ORDER if t not in ledgers]
    if missing:
        fail("LEDGER", f"missing checkpoints {missing}")
    else:
        warm, warm_c = ledgers["warm"]
        if warm.get("objects") != "1" or warm.get("pages") != "2":
            fail("LEDGER", f"warm should hold exactly the staging object: {warm}")
        for tag in STEADY:
            got, got_c = ledgers[tag]
            for f in COUNTS + ("free_frames",):
                if got.get(f) != warm.get(f):
                    fail("LEDGER", f"{tag}: {f}={got.get(f)} warm={warm.get(f)}")
            for pid in pids:
                want = warm_c.get(pid)
                # F16: a reply the block service could not deliver (its caller's deadline had
                # settled the record) left that dead reply capability in its CNode unless the
                # kernel reclaimed it; VFS-SESSION1 reclaims each (rule F16 below).
                if pid == vb_pid and want is not None:
                    want = str(int(want) + (refused_at[tag] - refused_at["warm"])
                               - (reclaimed_at[tag] - reclaimed_at["warm"]))
                if got_c.get(pid) != want:
                    fail("LEDGER", f"{tag}: cnode pid={pid} occupied={got_c.get(pid)} expected={want}")
        for tag in ORDER:
            if (reclaimed_at[tag] - reclaimed_at["warm"]) != (refused_at[tag] - refused_at["warm"]):
                fail("F16", f"{tag}: the block service refused {refused_at[tag] - refused_at['warm']} "
                            f"replies since warm and the kernel freed "
                            f"{reclaimed_at[tag] - reclaimed_at['warm']} dead reply slots of it")
        if refused == 0:
            fail("F16", "no refused block-service reply: the witness did not exercise F16")
        for f in COUNTS:
            if ledgers["backend_replaced"][0].get(f) != warm.get(f):
                fail("LEDGER", f"backend_replaced: {f}={ledgers['backend_replaced'][0].get(f)} warm={warm.get(f)}")
            twice = str(2 * int(warm.get(f, "0")))
            for tag in ("cache_replaced", "owner_exit"):
                if ledgers[tag][0].get(f) != twice:
                    fail("LEDGER", f"{tag}: {f}={ledgers[tag][0].get(f)} expected {twice}")
    return fails


# ── self-test ────────────────────────────────────────────────────────────────────────────────

def _fixture():
    L = []
    L.append("INIT_BLKCACHE_SPAWN_V5_CALL_RETURN ok=1 child_tid=8")
    L.append("INIT_VIRTIO_BLK_SPAWN_V5_CALL_RETURN ok=1 child_tid=9")
    L += ["PM_ELF_ZC_DONE image_id=7 zc_pages=3", "PM_ELF_ZC_DONE image_id=8 zc_pages=3",
          "PM_ELF_ZC_DONE image_id=9 zc_pages=3"]
    led = "ST1_LEDGER event=nr22_refused tid=1 objects={o} pages={p} cap_refs={c} map_refs={m} transfer_mappings={t} free_frames=500 cnodes=3 truncated=0"

    extra = [0]

    def cp(tag, mult=1, vb_extra=0):
        extra[0] += vb_extra
        L.append(led.format(o=mult, p=2 * mult, c=2 * mult, m=4 * mult, t=mult))
        for pid, occ in (("1", 30), ("8", 12), ("9", 10 + extra[0])):
            L.append(f"ST1_LEDGER_CNODE event=nr22_refused pid={pid} occupied={occ}")
        L.append(f"ST1_CHECKPOINT tag={tag} probe=refused_invalid")

    L.append("ST1_BEGIN blkcache_admin=1 virtio_admin=1")
    L.append("ST1_REGISTER va=0x31000000 len=8192 dir=1 zeroed=1 ok=1")
    L.append("BLKCACHE_ST_STAGING_READY backend_epoch=0xa reg_id=1 generation=1")
    cp("warm")
    for s, lba in (("1", 5), ("3", 11), ("8", 17)):
        L.append(f"ST1_CYCLE kind=read sectors={s} lba={lba} off=512 status=Ok bytes=1 data_ok=1 guard_ok=1")
        cp("read_" + s)
        L.append(f"ST1_CYCLE kind=write sectors={s} lba={lba + 2} off=512 status=Ok bytes=1 device_ok=1 neighbours_ok=1")
        cp("write_" + s)
    L.append("ST1_INLINE write_ok=1 device_ok=1 read_ok=1 write_chunk=94 request_frame=128 read_chunk=104")
    cp("inline")
    L.append("ST1_REFUSE wrong_direction=WrongDirection device_unchanged=1 out_of_range_lba=OutOfRange "
             "out_of_range_count=OutOfRange out_of_range_buffer=OutOfRange")
    L.append("ST1_REFUSE_STALE unregister=Ok stale_after_unregister=Stale slot_reused=1 "
             "stale_after_reuse=Stale fresh=Ok")
    cp("refusals")
    L += ["ST1_LATE_BEGIN delay_ms=1500", "BLKCACHE_ST_TIMED_OUT request_id=0x1 slot=0 quarantined=1",
          "IPCREPLY_DEAD_SLOT_RECLAIMED route=split replier_tid=9 cap=7 record_index=2 record_generation=5",
          "USER_LOG tid=9 msg=USER_RT_REPLY_SETTLED attempts=1 ok=0 err=Some(WrongObject)",
          "USER_LOG tid=9 msg=VIRTIO_BLK_REPLY_REFUSED opcode=0x213 reply_cap=7 err=WrongObject",
          "BLKCACHE_ST_QUARANTINE_LIFTED request_id=0x1 by=later_completion",
          "ST1_LATE a_status=TimedOut a_wrote_nothing=1 b_status=Ok b_data_ok=1 a_data_absent=1"]
    cp("late")
    L += ["ST1_QUEUE_BEGIN delay_ms=4400", "BLKCACHE_ST_TIMED_OUT request_id=0x2 slot=0 quarantined=1",
          "IPCCALL_PARK_SPLIT_PUBLISHED tid=8 endpoint=18 endpoint_generation=1 reply_cap=9 record_index=3 "
          "record_generation=1 result=blocking_publication_pending",
          "IPCREPLY_DEAD_SLOT_RECLAIMED route=split replier_tid=9 cap=9 record_index=3 record_generation=1",
          "USER_LOG tid=9 msg=USER_RT_REPLY_SETTLED attempts=1 ok=0 err=Some(WrongObject)",
          "USER_LOG tid=9 msg=VIRTIO_BLK_REPLY_REFUSED opcode=0x213 reply_cap=9 err=WrongObject",
          "BLKCACHE_ST_QUARANTINE_LIFTED request_id=0x2 by=later_completion",
          "ST1_QUEUE c_status=TimedOut flood_sent=8 flood_err=TimedOut d_status=Ok d_data_ok=1 d_ms=2900",
          "ST1_QUEUE_AFTER e_status=Ok e_data_ok=1"]
    cp("queue")
    L.append("ST1_PARTIAL overlap_refused=1 over_limit_refused=1 write_only_refused=1 exec_refused=1 held_intact=1")
    cp("partial")
    L += ["ST1_BACKEND_REPLACE_BEGIN", "PM_ELF_ZC_DONE image_id=9 zc_pages=3",
          "BLKCACHE_ST_STAGING_RELEASED reason=backend_replaced",
          "BLKCACHE_ST_STAGING_READY backend_epoch=0xb reg_id=1 generation=1",
          "IPCREPLY_DEAD_SLOT_RECLAIMED route=split replier_tid=9 cap=8 record_index=4 record_generation=2",
          "USER_LOG tid=9 msg=USER_RT_REPLY_SETTLED attempts=1 ok=0 err=Some(WrongObject)",
          "USER_LOG tid=9 msg=VIRTIO_BLK_REPLY_REFUSED opcode=0x213 reply_cap=8 err=WrongObject",
          "ST1_BACKEND_REPLACE new_tid=20 f_status=TimedOut replaced=1 admin=1 seeded=1 g_status=Ok "
          "g_from_new_device=1 h_status=Ok h_from_new_device=1"]
    cp("backend_replaced")
    L += ["ST1_CACHE_REPLACE_BEGIN", "PM_ELF_ZC_DONE image_id=8 zc_pages=3",
          "BLKCACHE_ST_STAGING_READY backend_epoch=0xb reg_id=2 generation=1",
          "ST1_CACHE_REPLACE new_tid=21 registered=1 admin=1 old_at_new=Stale epochs_differ=1 new_status=Ok new_data_ok=1"]
    cp("cache_replaced", 2)
    L += ["ST1_OWNER_EXIT_BEGIN", "ST1_CHILD_EXIT registered=1 sent=1 forwarded=1 request_outstanding=1",
          "IPCCALL_DIRECT_SPLIT_OK caller_tid=22 server_tid=8 endpoint=15 endpoint_generation=1 server_reply_cap=5 "
          "record_index=0 record_generation=338 len=50 result=ok",
          "USER_LOG tid=20 msg=USER_RT_REPLY_SETTLED attempts=1 ok=0 err=Some(WrongObject)",
          "USER_LOG tid=20 msg=VIRTIO_BLK_REPLY_REFUSED opcode=0x213 reply_cap=9 err=WrongObject",
          "IPCREPLY_DIRECT_REFUSED_PRE_LOCK record_index=0 record_generation=338 replier_tid=8 terminal=IdentityMismatch "
          "reply_copies=0 caller_wakes=0 mutations=0 err=WrongObject result=ok",
          "USER_LOG tid=8 msg=USER_RT_REPLY_SETTLED attempts=1 ok=0 err=Some(WrongObject)",
          "USER_LOG tid=8 msg=BLKCACHE_REPLY_REFUSED opcode=14 reply_cap=5 err=WrongObject",
          "BLKCACHE_ST_OWNERS_SWEPT count=1", "PM_ST1_REAP_EXITED_CHILD tid=22 sender_tid=1 status=0",
          "ST1_OWNER_EXIT child=22 after_status=Ok reap_status=0"]
    cp("owner_exit", 2)
    L.append("ST1_WITNESS_DONE ok=1")
    return "\n".join(L)


def self_test():
    good = _fixture()
    assert grade(good, 0) == [], grade(good, 0)
    mutations = {
        "CORE": (None, None, 1),
        "DONE": ("ST1_WITNESS_DONE ok=1", "ST1_WITNESS_DONE ok=0", 0),
        "REGISTER": ("zeroed=1 ok=1", "zeroed=0 ok=1", 0),
        "CYCLES": ("sectors=3 lba=11 off=512 status=Ok bytes=1 data_ok=1", "sectors=3 lba=11 off=512 status=Ok bytes=1 data_ok=0", 0),
        "WRITES": ("sectors=8 lba=19 off=512 status=Ok bytes=1 device_ok=1", "sectors=8 lba=19 off=512 status=Ok bytes=1 device_ok=0", 0),
        "INLINE": ("request_frame=128", "request_frame=130", 0),
        "REFUSE": ("stale_after_reuse=Stale", "stale_after_reuse=Ok", 0),
        "F11": ("BLKCACHE_ST_QUARANTINE_LIFTED request_id=0x1", "", 0),
        "QUEUE": ("IPCCALL_PARK_SPLIT_PUBLISHED tid=8 ", "IPCCALL_PARK_SPLIT_PUBLISHED tid=99 ", 0),
        "PARTIAL": ("overlap_refused=1", "overlap_refused=0", 0),
        "RESTART": ("USER_LOG tid=9 msg=VIRTIO_BLK_REPLY_REFUSED opcode=0x213 reply_cap=8", "", 0),
        "OWNER": ("BLKCACHE_ST_OWNERS_SWEPT count=1", "", 0),
        "OWNER  ": ("sent=1 forwarded=1", "sent=1 forwarded=0", 0),
        "OWNER ": ("USER_LOG tid=8 msg=BLKCACHE_REPLY_REFUSED", "USER_LOG tid=7 msg=BLKCACHE_REPLY_REFUSED", 0),
        "INJECTED": ("replier_tid=8 terminal=IdentityMismatch", "replier_tid=9 terminal=IdentityMismatch", 0),
        "INJECTED ": ("USER_LOG tid=20 msg=VIRTIO_BLK_REPLY_REFUSED", "USER_LOG tid=9 msg=VIRTIO_BLK_REPLY_REFUSED", 0),
    }
    comp = "msg=USER_RT_REPLY_SETTLED attempts=1 ok=0 err=Some(WrongObject)"
    # COMPANION controls. The total stays five where it says so; each must fail COMPANION.
    companion_controls = {
        # One companion's TID changed (the late operation's, block service 9 -> its replacement 20).
        "a companion with another TID (total still five)":
            (f"USER_LOG tid=9 {comp}", f"USER_LOG tid=20 {comp}"),
        "a missing companion":
            (f"USER_LOG tid=9 {comp}\n", ""),
        "an extra companion":
            (f"USER_LOG tid=9 {comp}\n", f"USER_LOG tid=9 {comp}\nUSER_LOG tid=9 {comp}\n"),
        "a companion of another form":
            (f"USER_LOG tid=8 {comp}", "USER_LOG tid=8 msg=USER_RT_REPLY_SETTLED attempts=2 ok=0 err=Some(WrongObject)"),
        "a companion after its refusal":
            (f"USER_LOG tid=8 {comp}\nUSER_LOG tid=8 msg=BLKCACHE_REPLY_REFUSED opcode=14 reply_cap=5 err=WrongObject",
             f"USER_LOG tid=8 msg=BLKCACHE_REPLY_REFUSED opcode=14 reply_cap=5 err=WrongObject\nUSER_LOG tid=8 {comp}"),
    }
    for why, (old, new) in companion_controls.items():
        assert good.count(old) >= 1, why
        text = good.replace(old, new, 1)
        if "total still five" in why:
            assert text.count(comp) == 5, why
        got = {r for r, _ in grade(text, 0)}
        assert "COMPANION" in got, (why, got)
    # A companion moved into another operation (blkcache's, from owner exit into the cache
    # replacement just before it): same TID, still five, wrong operation.
    lines = good.splitlines()
    k = lines.index(f"USER_LOG tid=8 {comp}")
    moved = lines.pop(k)
    lines.insert(next(n for n, l in enumerate(lines) if "ST1_OWNER_EXIT_BEGIN" in l), moved)
    assert "COMPANION" in {r for r, _ in grade("\n".join(lines), 0)}
    # Other SMP output between a companion and its refusal changes nothing.
    lines = good.splitlines()
    k = lines.index(f"USER_LOG tid=8 {comp}")
    lines[k + 1:k + 1] = ["YIELD_DISPATCH_DEQUEUE_OK cpu=1 tid=idle", "USER_LOG tid=1 msg=unrelated"]
    assert grade("\n".join(lines), 0) == [], grade("\n".join(lines), 0)
    for rule, (old, new, rc) in mutations.items():
        text = good if old is None else good.replace(old, new, 1)
        got = {r for r, _ in grade(text, rc)}
        assert rule.strip() in got, (rule, got)
    # LEDGER: one steady checkpoint off by one object; then a leak at the owner exit.
    lines = good.splitlines()
    i = next(n for n, l in enumerate(lines) if "ST1_CHECKPOINT tag=queue" in l)
    j = max(n for n in range(i) if "ST1_LEDGER " in lines[n])
    lines[j] = lines[j].replace("objects=1 ", "objects=2 ")
    assert "LEDGER" in {r for r, _ in grade("\n".join(lines), 0)}
    # The owner exit leaks the child's object: its ledger shows one object more.
    lines = good.splitlines()
    i = next(n for n, l in enumerate(lines) if "ST1_CHECKPOINT tag=owner_exit" in l)
    j = max(n for n in range(i) if "ST1_LEDGER " in lines[n])
    lines[j] = re.sub(r"objects=\d+ pages=\d+", "objects=3 pages=6", lines[j])
    assert "LEDGER" in {r for r, _ in grade("\n".join(lines), 0)}
    # F16: a refusal whose dead slot was not freed — the unrepaired kernel. Its CNode grows by
    # one, which LEDGER accepts (refusals minus reclaims); F16 does not.
    lines = good.splitlines()
    k = next(n for n, l in enumerate(lines) if "IPCREPLY_DEAD_SLOT_RECLAIMED route=split replier_tid=9 cap=9 " in l)
    del lines[k]
    for n, l in enumerate(lines):
        if n > k and "pid=9 occupied=10" in l:
            lines[n] = l.replace("occupied=10", "occupied=11")
    got = {r for r, _ in grade("\n".join(lines), 0)}
    assert "F16" in got and "LEDGER" not in got, got
    # LEDGER accounting: the block service's CNode may not exceed warm by an unexplained slot.
    lines = good.splitlines()
    i = next(n for n, l in enumerate(lines) if "ST1_CHECKPOINT tag=partial" in l)
    j = max(n for n in range(i) if "pid=9 occupied=" in lines[n])
    lines[j] = lines[j].replace("occupied=10", "occupied=11")
    assert "occupied=11" in lines[j]
    assert "LEDGER" in {r for r, _ in grade("\n".join(lines), 0)}
    # PM_LATE: the shared cases, on this grader's boot; the witness's five companions stay owed.
    head, *rest = good.splitlines()
    for why, (extra, want_ok) in _pm_late_reply().variants().items():
        got = {r for r, _ in grade("\n".join([head] + extra + rest), 0)}
        assert (not got) == want_ok and (want_ok or "PM_LATE" in got), (why, got)
    chain = _pm_late_reply().variants()["a complete chain"][0]
    k = next(n for n, l in enumerate(rest) if l == f"USER_LOG tid=9 {comp}")
    got = {r for r, _ in grade("\n".join([head] + chain + rest[:k] + rest[k + 1:]), 0)}
    assert got == {"COMPANION"}, got
    print("[self-test] ok")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("log", nargs="?")
    ap.add_argument("--arch", default="?")
    ap.add_argument("--smp", default="?")
    ap.add_argument("--core-rc", type=int, default=0)
    ap.add_argument("--self-test", action="store_true")
    a = ap.parse_args()
    if a.self_test:
        self_test()
        return 0
    text = open(a.log, encoding="utf-8", errors="replace").read()
    fails = grade(text, a.core_rc)
    for rule, why in fails:
        print(f"[fail] {rule}: {why}")
    verdict = "ok" if not fails else "fail"
    print(f"STORAGE_TRANSPORT_GRADE arch={a.arch} smp={a.smp} result={verdict} failures={len(fails)}")
    return 0 if not fails else 1


if __name__ == "__main__":
    sys.exit(main())
