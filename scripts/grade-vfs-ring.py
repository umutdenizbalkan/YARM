#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""VFS-RING1 — grade one live queue-pair witness boot (scripts/qemu-vfs-perf-smoke.sh, a `ring-*`
or `nc-ring-*` profile: `vfs-perf-witness,vfs-ring-witness`). Times are the guest's
CLOCK_MONOTONIC in nanoseconds (QEMU TCG).

init (init/vr1_ring.rs) drives three clients and one exit-test client against mount B's backend
(ramfs, `session_ring.rs`); the clients run `yarm_user_rt::file_ring` (ramfs/ring_witness.rs).

Rules (each failure prints `[fail] RULE: why`; exit 1 on any):
  CORE      the core smoke's rc is 0 (when given; quiet images record it, ungraded).
  CONSOLE   the kernel's `KCONSOLE_MODE mode=` equals --console-expect.
  PARAMS    VR1_BEGIN states the pre-declared workload (entries_a=128 windows_a=8 entries_b=8
            race_reps=3 file_len=65536; bench rounds/ops 2/256 quiet, 1/32 instrumented).
  SEAL      init's VP1_SEAL result=ok fails=0, and VR1_END fails=0.
  SETUP     every client's VR1_SETUP st=0 (c=0, 1, 2 and the exit client 21).
  ACCEPT    A (client 0): VR1_FILL st=0 with sq_head = cq_tail = unaccepted = ready = 128 and 256
            submitted (its CQ full and undrained, 128 waiting); A's indices are identical in
            VR1_STATUS a_before_b and a_after_b; B (client 1): VR1_IO st=0 ok=6 bad=0 write_ok=1
            in between, and the backend accepted exactly B's 9 entries over that window
            (VR1_ACCEPT_B d_accepted=9 d_completed=9) and stopped on A's full CQ at least once;
            then VR1_DRAIN: 256 submitted, 256 completed, each of the 256 ranges exactly once,
            no duplicate, none missing, no bad byte, at least one reverse doorbell, no lease left.
  WAKE      the 9 forced races (3 x BEFORE_ARM, AFTER_ARM, CQ_BEFORE_ARM): the backend paused
            there (phase_seen=1, d_race_pauses=1), the entry completed without help (stranded=0,
            ok=1, done=1); BEFORE and CQ: the producer rang nothing (signal=0) and the backend's
            re-read found the work (d_arm_found_work>=1); AFTER: the producer rang once (signal=1).
  EXACT     every accepted entry completed exactly once: VR1_DRAIN as above; every benchmark run
            ops = the declared count with unknown=0 missing=0, and for ring runs the backend's
            d_accepted = d_completed = ops (VR1_BENCH_B); VR1_LIFE close missing=0 unknown=0;
            VR1_END accepted = completed.
  BYTES     no bad byte anywhere: every VR1_BENCH bad=0, the IO/DRAIN/race checks, the overlap
            case's read and the close case's 4 accepted reads.
  LIFETIME  overlap: an in-flight range cannot be re-leased (exclusive or shared) nor its window
            taken; the backend refuses the overlapping raw READ (status 17) after accepting the
            first (0); the range is leasable again after its completion. stale_reg: an entry
            naming an unregistered window completes with status 15 / RegStatus 4. dropped: the
            dropped queue's in-flight lease stays outstanding, its range and window stay
            unusable, and the backend destroyed the ring (d_destroyed=1). close: 4 accepted (bytes
            checked) + 4 never accepted (canceled), DEAD, reason session-ended, d_torn_down=1.
            exit: the exiting client's ring is torn down with its session (d_torn_down=1,
            d_closed=1, one ring fewer).
  FORK      the client forked (forked=1); its child wrote an entry into the inherited ring
            (VR1_FORK_CHILD, by a TID other than the parent, before the parent's verdict) and the
            parent wrote one after the fork; the backend accepted neither (d_accepted=0); the
            parent's queue refused to run (parent_refused=1) and its destroy RPC succeeded.
  FORKWIN   VFS-FORK1, registered windows across a fork (VR1_LIFE case=forkwin, VF1_FORKWIN): the
            client forked (forked=1) after a pre-fork WRITE and READ of one window were exact
            (pre=1); afterwards every use of a pre-fork window was refused because the process
            forked, before anything reached the backend: the parent's registered WRITE
            (w=FORKED; the file then still holds its pre-fork bytes, file=0, never the window's
            stale ones), READ (r=FORKED; the destination keeps its sentinel, dest=1), cursor WRITE
            (cw=FORKED; the cursor is unmoved, cursor=1), a new ring on a pre-fork control area
            (ring=RING_FORKED), a new pool's adoption of a pre-fork window (pool=POOL_FORKED) and
            a pre-fork lease on a ring built after the fork (lease=RING_FORKED); the child's
            WRITE and READ on the inherited window (VF1_FORKWIN_CHILD, by the child's TID, before
            the verdict) were refused the same way. Windows registered after the fork carried
            the new bytes exactly, synchronously (fresh=1) and through a fresh ring
            (fresh_ring=1); every window and the ring were cleaned up, the fixture restored and
            the session closed (cleanup=127). The backend created exactly one ring (d_created=1),
            accepted exactly one entry (d_accepted=1) and refused no request as not the owner's
            (d_refused_owner=0: no refused use reached it).
  COALESCE  (when the benchmark ran) every ring run at depth >= 8: at least 2 operations per
            doorbell and fewer IPC calls than operations; every rpc run: one IPC call per op.
  BENCH     (quiet) every pre-declared run is present once: 2 rounds x 9 cells x {ring, rpc}, each
            st=0 with ops=samples=256 and exactly 256 raw samples dumped (VR1_S), all > 0.

--samples-out writes the runs and their raw samples (JSON) for scripts/vfs-ring-report.py.
"""
import argparse
import json
import re
import sys

ENTRIES_A, ENTRIES_B, WINDOWS_A, RACE_REPS, FILE_LEN = 128, 8, 8, 3, 65536
SIZES, DEPTHS = (64, 4096, 16384), (1, 8, 32, 128)
CAPACITY = 8 * 16384
CELLS = [(z, d) for z in SIZES for d in DEPTHS if z * d <= CAPACITY]
INIT = "1"
RACE_BEFORE, RACE_AFTER, RACE_CQ = "1", "2", "3"
CONFLICT, REG, STALE = "17", "15", "4"
DEAD, SESSION_ENDED = "2", "2"
# VFS-FORK1 refusal words (ring_witness.rs: FW_SESSION_FORKED, FW_POOL_FORKED, FW_RING_FORKED).
SESSION_FORKED, POOL_FORKED, RING_FORKED = str(0x6_0000), str(0x6_0001), str(0x5_0004)


def kv(text):
    return dict(re.findall(r"(\w+)=(\S+)", text or ""))


def parse(text):
    """[(line_no, tid, tag, fields)] for USER_LOG lines; plus kernel console mode."""
    recs, mode = [], None
    for i, x in enumerate(text.replace("\r", "\n").split("\n")):
        m = re.search(r"USER_LOG tid=(\d+) msg=(\w+)(?: (.*))?$", x)
        if m:
            recs.append((i, m.group(1), m.group(2), kv(m.group(3))))
            continue
        m = re.search(r"KCONSOLE_MODE mode=(\w+)", x)
        if m and mode is None:
            mode = m.group(1)
    return recs, mode


def grade(text, console_expect="any", core_rc=None):
    recs, mode = parse(text)
    fails = []
    facts = {}

    def fail(rule, why):
        fails.append((rule, why))

    def by(tag, tid=INIT):
        return [(n, f) for n, t, g, f in recs if g == tag and (tid is None or t == tid)]

    def one(tag, rule, tid=INIT):
        r = by(tag, tid)
        if len(r) != 1:
            fail(rule, f"{len(r)} {tag} records, expected 1")
            return None
        return r[0][1]

    if core_rc is not None and core_rc != 0:
        fail("CORE", f"core smoke rc={core_rc}")
    if console_expect != "any" and mode != console_expect:
        fail("CONSOLE", f"KCONSOLE_MODE mode={mode}, expected {console_expect}")
    begin = one("VR1_BEGIN", "PARAMS")
    quiet = begin is not None and begin.get("quiet") == "1"
    rounds, ops = (2, 256) if quiet else (1, 32)
    if begin is not None:
        want = dict(entries_a=ENTRIES_A, windows_a=WINDOWS_A, entries_b=ENTRIES_B,
                    race_reps=RACE_REPS, file_len=FILE_LEN, bench_rounds=rounds, bench_ops=ops)
        bad = {k: begin.get(k) for k, v in want.items() if begin.get(k) != str(v)}
        if bad:
            fail("PARAMS", f"VR1_BEGIN differs from the declared workload: {bad}")
    seal = one("VP1_SEAL", "SEAL")
    if seal is not None and (seal.get("result") != "ok" or seal.get("fails") != "0"):
        fail("SEAL", f"VP1_SEAL result={seal.get('result')} fails={seal.get('fails')}")
    end = one("VR1_END", "SEAL")
    if end is not None and end.get("fails") != "0":
        fail("SEAL", f"VR1_END fails={end.get('fails')}")
    setups = {f.get("c"): f for _, f in by("VR1_SETUP")}
    for c in ("0", "1", "2", "21"):
        if setups.get(c, {}).get("st") != "0":
            fail("SETUP", f"client {c}: VR1_SETUP {setups.get(c)}")

    # ACCEPT
    fill = one("VR1_FILL", "ACCEPT")
    if fill is not None:
        w = dict(st="0", sq_head=str(ENTRIES_A), cq_tail=str(ENTRIES_A), unaccepted=str(ENTRIES_A),
                 ready=str(ENTRIES_A), filled=str(2 * ENTRIES_A))
        bad = {k: fill.get(k) for k, v in w.items() if fill.get(k) != v}
        if bad:
            fail("ACCEPT", f"A's fill is not a full, undrained CQ with 128 waiting: {bad}")
    st = {f.get("tag"): (n, f) for n, f in by("VR1_STATUS")}
    io = by("VR1_IO")
    if "a_before_b" not in st or "a_after_b" not in st or len(io) != 1:
        fail("ACCEPT", "missing A's status around B's I/O, or B's VR1_IO")
    else:
        (n0, s0), (n1, s1), (ni, i) = st["a_before_b"], st["a_after_b"], io[0]
        if not n0 < ni < n1:
            fail("ACCEPT", "B's I/O is not between A's two status reads")
        keys = ("sq_head", "cq_tail", "unaccepted")
        if [s0.get(k) for k in keys] != [s1.get(k) for k in keys] or s1.get("unaccepted") != str(ENTRIES_A):
            fail("ACCEPT", f"A's indices moved while B ran: {[s0.get(k) for k in keys]} -> {[s1.get(k) for k in keys]}")
        if (i.get("st"), i.get("ok"), i.get("bad"), i.get("write_ok")) != ("0", "6", "0", "1"):
            fail("ACCEPT", f"B's byte-checked I/O did not complete: {i}")
        if (i.get("bad") or "0") != "0":
            fail("BYTES", f"B's I/O bad={i.get('bad')}")
    ab = one("VR1_ACCEPT_B", "ACCEPT")
    if ab is not None:
        if (ab.get("b_ok"), ab.get("a_unchanged"), ab.get("d_accepted"), ab.get("d_completed")) != ("1", "1", "9", "9"):
            fail("ACCEPT", f"the backend's window over B's I/O: {ab}")
        if int(ab.get("d_cq_full_stops", "0")) < 1:
            fail("ACCEPT", "the backend never found A's CQ full while B ran")
    dr = one("VR1_DRAIN", "ACCEPT")
    if dr is not None:
        n2 = str(2 * ENTRIES_A)
        if (dr.get("st"), dr.get("submitted"), dr.get("completed"), dr.get("once")) != ("0", n2, n2, n2):
            fail("ACCEPT", f"A's drain: {dr}")
        if dr.get("dup") != "0" or dr.get("missing") != "0":
            fail("EXACT", f"A's drain: dup={dr.get('dup')} missing={dr.get('missing')}")
            fail("ACCEPT", "A's requests did not complete exactly once")
        if dr.get("bad") != "0":
            fail("BYTES", f"A's drain bad={dr.get('bad')}")
        if int(dr.get("rbells", "0")) < 1:
            fail("ACCEPT", "no reverse doorbell: the drain never released a waiting backend")
        if dr.get("outstanding") != "0":
            fail("ACCEPT", f"{dr.get('outstanding')} leases left after A's drain")
        if dr.get("d_accepted") != dr.get("d_completed"):
            fail("EXACT", f"backend accepted {dr.get('d_accepted')} but completed {dr.get('d_completed')} over the acceptance")

    # WAKE
    races = [f for _, f in by("VR1_RACE")]
    if len(races) != 3 * RACE_REPS:
        fail("WAKE", f"{len(races)} races, expected {3 * RACE_REPS}")
    for r in races:
        p = r.get("point")
        tag = f"point={p} rep={r.get('rep')}"
        if r.get("st") != "0" or r.get("phase_seen") != "1" or r.get("d_race_pauses") != "1":
            fail("WAKE", f"{tag}: the backend did not pause there ({r})")
        if r.get("stranded") != "0":
            fail("WAKE", f"{tag}: the entry was stranded (lost wake)")
        if r.get("done") != "1" or r.get("ok") != "1":
            fail("WAKE", f"{tag}: done={r.get('done')} ok={r.get('ok')}")
            if r.get("ok") != "1" and r.get("done") == "1":
                fail("BYTES", f"{tag}: wrong bytes")
        want_signal = "1" if p == RACE_AFTER else "0"
        if r.get("signal") != want_signal:
            fail("WAKE", f"{tag}: signal={r.get('signal')}, expected {want_signal}")
        if p in (RACE_BEFORE, RACE_CQ) and int(r.get("d_arm_found_work", "0")) < 1:
            fail("WAKE", f"{tag}: the backend's re-read did not find the work")

    # LIFETIME / FORK
    life = {f.get("case"): (n, f) for n, f in by("VR1_LIFE")}
    o = life.get("overlap", (0, {}))[1]
    if (o.get("st"), o.get("relet_exclusive_refused"), o.get("relet_shared_refused"),
            o.get("unregister_refused"), o.get("raw1_status"), o.get("raw2_status"),
            o.get("relet_after")) != ("0", "1", "1", "1", "0", CONFLICT, "1"):
        fail("LIFETIME", f"overlap: {o}")
    if o.get("read_ok") != "1":
        fail("BYTES", f"overlap read_ok={o.get('read_ok')}")
    s = life.get("stale_reg", (0, {}))[1]
    if (s.get("st"), s.get("unregistered"), s.get("status"), s.get("value")) != ("0", "1", REG, STALE):
        fail("LIFETIME", f"stale_reg: {s}")
    d = life.get("dropped", (0, {}))[1]
    if (d.get("st"), d.get("submitted"), d.get("outstanding"), d.get("relet_refused"),
            d.get("unregister_refused"), d.get("d_destroyed")) != ("0", "1", "1", "1", "1", "1"):
        fail("LIFETIME", f"dropped: {d}")
    c = life.get("close", (0, {}))[1]
    if (c.get("st"), c.get("unaccepted"), c.get("close"), c.get("accepted"), c.get("canceled"),
            c.get("state"), c.get("reason"), c.get("d_torn_down")) != ("0", "4", "0", "4", "4", DEAD, SESSION_ENDED, "1"):
        fail("LIFETIME", f"close: {c}")
    if c.get("missing") != "0" or c.get("unknown") != "0":
        fail("EXACT", f"close: missing={c.get('missing')} unknown={c.get('unknown')}")
    if c.get("bytes_ok") != "4":
        fail("BYTES", f"close bytes_ok={c.get('bytes_ok')}")
    ex = one("VR1_EXIT", "LIFETIME")
    if ex is not None:
        if (ex.get("setup"), ex.get("fill"), ex.get("unaccepted"), ex.get("d_torn_down"), ex.get("d_closed")) != ("0", "0", "4", "1", "1") \
                or int(ex.get("live_before", "0")) != int(ex.get("live_after", "-9")) + 1:
            fail("LIFETIME", f"owner exit: {ex}")
    fk_n, fk = life.get("fork", (None, {}))
    if (fk.get("st"), fk.get("forked"), fk.get("parent_refused"), fk.get("destroyed"), fk.get("close"),
            fk.get("d_accepted"), fk.get("d_destroyed")) != ("0", "1", "1", "1", "0", "0", "1"):
        fail("FORK", f"fork: {fk}")
    parents = [(n, t, f) for n, t, g, f in recs if g == "VR1_FORK_PARENT"]
    children = [(n, t, f) for n, t, g, f in recs if g == "VR1_FORK_CHILD"]
    if len(parents) != 1 or len(children) != 1:
        fail("FORK", f"{len(parents)} VR1_FORK_PARENT and {len(children)} VR1_FORK_CHILD lines, expected 1 each")
    else:
        (pn, pt, pf), (cn, ct, cf) = parents[0], children[0]
        if ct == pt or pf.get("child") != ct:
            fail("FORK", f"the child line is by {ct}, the parent {pt} named child {pf.get('child')}")
        if fk_n is None or not cn < fk_n:
            fail("FORK", "the child's write is not logged before the parent's verdict")
        if cf.get("wrote") != "1" or cf.get("forked_refused") != "1":
            fail("FORK", f"child: {cf}")

    # FORKWIN (VFS-FORK1)
    fw_n, fw = life.get("forkwin", (None, {}))
    want = dict(st="0", forked="1", pre="1", w=SESSION_FORKED, file="0", r=SESSION_FORKED,
                dest="1", cw=SESSION_FORKED, cursor="1")
    bad = {k: fw.get(k) for k, v in want.items() if fw.get(k) != v}
    if bad:
        fail("FORKWIN", f"forkwin: {bad}")
    fb = one("VF1_FORKWIN", "FORKWIN")
    if fb is not None:
        want = dict(ring=RING_FORKED, pool=POOL_FORKED, lease=RING_FORKED, fresh="1",
                    fresh_ring="1", cleanup="127", d_created="1", d_accepted="1",
                    d_refused_owner="0")
        bad = {k: fb.get(k) for k, v in want.items() if fb.get(k) != v}
        if bad:
            fail("FORKWIN", f"VF1_FORKWIN: {bad}")
    fparents = [(n, t, f) for n, t, g, f in recs if g == "VF1_FORKWIN_PARENT"]
    fchildren = [(n, t, f) for n, t, g, f in recs if g == "VF1_FORKWIN_CHILD"]
    if len(fparents) != 1 or len(fchildren) != 1:
        fail("FORKWIN", f"{len(fparents)} VF1_FORKWIN_PARENT and {len(fchildren)} VF1_FORKWIN_CHILD lines, expected 1 each")
    else:
        (pn, pt, pf), (cn, ct, cf) = fparents[0], fchildren[0]
        if ct == pt or pf.get("child") != ct:
            fail("FORKWIN", f"the child line is by {ct}, the parent {pt} named child {pf.get('child')}")
        if fw_n is None or not cn < fw_n:
            fail("FORKWIN", "the child's attempt is not logged before the verdict")
        if cf.get("write") != SESSION_FORKED or cf.get("read") != SESSION_FORKED:
            fail("FORKWIN", f"child: {cf}")
    facts["forkwin"] = 0 if any(r == "FORKWIN" for r, _ in fails) else 1

    # BENCH / COALESCE / EXACT for runs
    # A run is two records (VR1_BENCH, VR1_BENCH_X: one printk record holds 192 bytes).
    rx = {f.get("cell"): f for _, f in by("VR1_BENCH_X")}
    runs = [dict(rx.get(f.get("cell"), {}), **f) for _, f in by("VR1_BENCH")]
    rb = {f.get("cell"): f for _, f in by("VR1_BENCH_B")}
    samples = {}
    for n, t, g, f in recs:
        if g != "VR1_S":
            continue
        cell = f.get("cell")
        try:
            vals = [int(v) for v in f.get("v", "").split(",")][: int(f.get("n", "0"))]
        except ValueError:
            vals = []
        samples.setdefault(cell, {})
        i0 = int(f.get("i", "0"))
        for k, v in enumerate(vals):
            samples[cell][i0 + k] = v
    want_runs = {(r, z, d, p) for r in range(rounds) for z, d in CELLS for p in ("ring", "rpc")}
    got_runs = {}
    for f in runs:
        key = (int(f.get("round", "-1")), int(f.get("z", "0")), int(f.get("d", "0")), f.get("path"))
        got_runs.setdefault(key, []).append(f)
    if begin is not None and runs:
        missing = sorted(want_runs - set(got_runs))
        dups = sorted(k for k, v in got_runs.items() if len(v) > 1)
        if missing or dups or set(got_runs) - want_runs:
            fail("BENCH", f"runs missing {missing[:4]} duplicated {dups[:4]} extra {sorted(set(got_runs) - want_runs)[:4]}")
    elif begin is not None:
        fail("BENCH", "no benchmark run")
    out_runs = []
    for f in runs:
        tag = f"cell={f.get('cell')} {f.get('path')} z={f.get('z')} d={f.get('d')} round={f.get('round')}"
        if f.get("bad") != "0":
            fail("BYTES", f"{tag}: bad={f.get('bad')}")
        if f.get("st") != "0" or f.get("ops") != str(ops):
            fail("EXACT", f"{tag}: st={f.get('st')} ops={f.get('ops')} (declared {ops})")
        if f.get("unknown") != "0" or f.get("missing") != "0":
            fail("EXACT", f"{tag}: unknown={f.get('unknown')} missing={f.get('missing')}")
        b = rb.get(f.get("cell"), {})
        if f.get("path") == "ring" and (b.get("d_accepted") != f.get("ops") or b.get("d_completed") != f.get("ops")):
            fail("EXACT", f"{tag}: backend accepted {b.get('d_accepted')} completed {b.get('d_completed')} for {f.get('ops')} ops")
        o_, ipc, bells = int(f.get("ops", "0")), int(f.get("ipc", "0")), int(f.get("bells", "0"))
        if f.get("path") == "ring" and int(f.get("d", "0")) >= 8 and o_ > 0:
            if bells * 2 > o_ or ipc >= o_:
                fail("COALESCE", f"{tag}: {o_} ops took {bells} doorbells and {ipc} IPC calls")
        if f.get("path") == "rpc" and ipc != o_:
            fail("COALESCE", f"{tag}: rpc ops={o_} ipc={ipc}")
        sv = samples.get(f.get("cell"), {})
        vals = [sv[k] for k in sorted(sv)]
        if quiet and (len(vals) != ops or f.get("samples") != str(ops) or sorted(sv) != list(range(len(vals))) or any(v <= 0 for v in vals)):
            fail("BENCH", f"{tag}: {len(vals)} raw samples (declared {ops}), samples={f.get('samples')}")
        out_runs.append(dict(f, backend=b, samples=vals))
    if end is not None and end.get("accepted") != end.get("completed"):
        fail("EXACT", f"VR1_END accepted={end.get('accepted')} completed={end.get('completed')}")
    facts.update(quiet=int(quiet), runs=len(runs), races=len(races))
    return fails, facts, out_runs


def run_self_test():
    def u(tid, tag, rest=""):
        return f"[    1.0] USER_LOG tid={tid} msg={tag} {rest}".rstrip()

    def good(quiet=True):
        ops = 256 if quiet else 32
        rounds = 2 if quiet else 1
        L = ["KCONSOLE_MODE mode=" + ("quiet" if quiet else "verbose"),
             u(1, "VR1_BEGIN", f"entries_a=128 windows_a=8 entries_b=8 race_reps=3 bench_rounds={rounds} bench_ops={ops} file_len=65536 quiet={int(quiet)} time_scale=1 b_tid=10008 sessions_ready=1")]
        for c in (0, 1, 2, 21):
            L.append(u(1, "VR1_SETUP", f"c={c} st=0 ring_id=1 gen=1 epoch=5 entries=8 windows=1 sid=1 sgen=3"))
        L += [u(1, "VR1_FILL", "st=0 sq_head=128 cq_tail=128 unaccepted=128 ready=128 in_flight=256 cq_space_wanted=1 filled=256"),
              u(1, "VR1_STATUS", "tag=a_before_b sq_head=128 cq_tail=128 unaccepted=128 ready=128 in_flight=256 cq_space_wanted=1 bells=1 rbells=0"),
              u(1, "VR1_IO", "st=0 n=6 ok=6 bad=0 done=6 ns=1000 bells=3 unknown=0 write_ok=1"),
              u(1, "VR1_STATUS", "tag=a_after_b sq_head=128 cq_tail=128 unaccepted=128 ready=128 in_flight=256 cq_space_wanted=1 bells=1 rbells=0"),
              u(1, "VR1_ACCEPT_B", "b_ok=1 a_unchanged=1 d_accepted=9 d_completed=9 d_cq_full_stops=3"),
              u(1, "VR1_DRAIN", "st=0 submitted=256 completed=256 once=256 dup=0 missing=0 bad=0 rbells=1 bells=2 waits=3 outstanding=0 d_accepted=265 d_completed=265")]
        for rep in range(3):
            for p in (1, 2, 3):
                sig = 1 if p == 2 else 0
                L.append(u(1, "VR1_RACE", f"point={p} rep={rep} st=0 stranded=0 signal={sig} ok=1 done=1 wait_ns=100 phase_seen=1 bells=1 rbells=0 d_race_pauses=1 d_arm_found_work={0 if p == 2 else 1}"))
        L += [u(1, "VR1_LIFE", "case=overlap st=0 relet_exclusive_refused=1 relet_shared_refused=1 unregister_refused=1 read_ok=1 raw1_status=0 raw2_status=17 relet_after=1"),
              u(1, "VR1_LIFE", "case=stale_reg st=0 unregistered=1 status=15 value=4"),
              u(1, "VR1_LIFE", "case=dropped st=0 submitted=1 outstanding=1 relet_refused=1 unregister_refused=1 d_destroyed=1 live=2"),
              u(1, "VR1_LIFE", "case=close st=0 unaccepted=4 close=0 accepted=4 canceled=4 bytes_ok=4 missing=0 unknown=0 state=2 reason=2 d_torn_down=1"),
              u(10011, "VR1_FORK_PARENT", "child=10040 err=0 head0=0"),
              u(10040, "VR1_FORK_CHILD", "wrote=1 tail=1 forked_refused=1"),
              u(1, "VR1_LIFE", "case=fork st=0 forked=1 parent_refused=1 destroyed=1 head0=0 close=0 d_accepted=0 d_refused_owner=0 d_destroyed=1"),
              u(10011, "VF1_FORKWIN_PARENT", "child=10042 err=0"),
              u(10042, "VF1_FORKWIN_CHILD", f"write={SESSION_FORKED} read={SESSION_FORKED}"),
              u(1, "VR1_LIFE", f"case=forkwin st=0 forked=1 pre=1 w={SESSION_FORKED} file=0 r={SESSION_FORKED} dest=1 cw={SESSION_FORKED} cursor=1"),
              u(1, "VF1_FORKWIN", f"ring={RING_FORKED} pool={POOL_FORKED} lease={RING_FORKED} fresh=1 fresh_ring=1 cleanup=127 d_created=1 d_accepted=1 d_refused_owner=0"),
              u(1, "VR1_EXIT", "x_tid=10041 setup=0 fill=0 unaccepted=4 exit=0 d_torn_down=1 d_closed=1 live_before=3 live_after=2")]
        cell = 0
        for r in range(rounds):
            for z, d in CELLS:
                for p in (("rpc", "ring") if r % 2 == 0 else ("ring", "rpc")):
                    bells = 1 if p == "ring" and d >= 8 else ops
                    ipc = bells if p == "ring" else ops
                    L.append(u(1, "VR1_BENCH", f"cell={cell} round={r} path={p} z={z} d={d} st=0 ops={ops} bytes={ops * z} ns=1000000 ipc={ipc} bells={bells if p == 'ring' else 0} waits=1"))
                    L.append(u(1, "VR1_BENCH_X", f"cell={cell} out_max={d} out_sum={d * ops} samples={ops} bad=0 unknown=0 missing=0 pubs=1 rbells=0 stalls=0"))
                    L.append(u(1, "VR1_BENCH_B", f"cell={cell} d_accepted={ops if p == 'ring' else 0} d_completed={ops if p == 'ring' else 0} d_batches=1 d_passes=1 d_bells=1 d_wakes=1 d_arms=1 d_cq_full=0"))
                    for i in range(0, ops, 10):
                        n = min(10, ops - i)
                        vals = ",".join(str(100 + i + k) for k in range(n)) + ",0" * (10 - n)
                        L.append(u(10010, "VR1_S", f"cell={cell} p=1 z={z} d={d} i={i} n={n} v={vals}"))
                    cell += 1
        L += [u(1, "VR1_END", "fails=0 created=6 destroyed=3 torn_down=6 accepted=9000 completed=9000 refused=2 conflicts=1 live=0"),
              u(1, "VR1_END_X", "batches=1 passes=1 cq_full_stops=1 idle_arms=1 arm_found_work=6 futex_wakes=1 doorbells=1 race_pauses=9"),
              u(1, "VP1_SEAL", "result=ok fails=0 b_tid=10008 a_tid=10006")]
        return "\n".join(L) + "\n"

    ok = 0

    def expect(rule, text, console="quiet"):
        nonlocal ok
        fails, _, _ = grade(text, console)
        rules = {r for r, _ in fails}
        if rule is None:
            assert not fails, f"clean boot failed: {fails[:5]}"
        else:
            assert rule in rules, f"expected {rule} to fail, got {sorted(rules)}"
        ok += 1

    g = good()
    expect(None, g)
    expect(None, good(False), "verbose")

    def sub(a, b, count=1):
        assert a in g, a
        return g.replace(a, b, count)

    expect("CONSOLE", g, "verbose")
    expect("PARAMS", sub("race_reps=3", "race_reps=2"))
    expect("SEAL", sub("VP1_SEAL result=ok", "VP1_SEAL result=fail"))
    expect("SETUP", sub("c=21 st=0", "c=21 st=5"))
    expect("ACCEPT", sub("unaccepted=128 ready=128 in_flight=256 cq_space_wanted=1 filled=256", "unaccepted=0 ready=128 in_flight=256 cq_space_wanted=1 filled=256"))
    expect("ACCEPT", sub("tag=a_after_b sq_head=128", "tag=a_after_b sq_head=200"))
    expect("ACCEPT", sub("d_accepted=9 d_completed=9", "d_accepted=137 d_completed=137"))
    expect("ACCEPT", sub("d_cq_full_stops=3", "d_cq_full_stops=0"))
    expect("ACCEPT", sub("rbells=1 bells=2", "rbells=0 bells=2"))
    expect("ACCEPT", sub("n=6 ok=6 bad=0", "n=6 ok=5 bad=1"))
    expect("BYTES", sub("n=6 ok=6 bad=0", "n=6 ok=5 bad=1"))
    expect("EXACT", sub("dup=0 missing=0 bad=0 rbells", "dup=1 missing=0 bad=0 rbells"))
    expect("EXACT", sub("missing=0 bad=0 rbells", "missing=3 bad=0 rbells"))
    for rule, a, b in [
        ("WAKE", "point=1 rep=0 st=0 stranded=0", "point=1 rep=0 st=0 stranded=1"),
        ("WAKE", "point=3 rep=2 st=0 stranded=0", "point=3 rep=2 st=0 stranded=1"),
        ("WAKE", "point=2 rep=1 st=0 stranded=0 signal=1", "point=2 rep=1 st=0 stranded=0 signal=0"),
        ("WAKE", "point=1 rep=1 st=0 stranded=0 signal=0", "point=1 rep=1 st=0 stranded=0 signal=1"),
        ("WAKE", "point=2 rep=0 st=0 stranded=0 signal=1 ok=1 done=1 wait_ns=100 phase_seen=1", "point=2 rep=0 st=0 stranded=0 signal=1 ok=1 done=1 wait_ns=100 phase_seen=0"),
        ("LIFETIME", "raw2_status=17", "raw2_status=0"),
        ("LIFETIME", "relet_shared_refused=1", "relet_shared_refused=0"),
        ("LIFETIME", "status=15 value=4", "status=0 value=8"),
        ("LIFETIME", "outstanding=1 relet_refused=1", "outstanding=0 relet_refused=0"),
        ("LIFETIME", "accepted=4 canceled=4", "accepted=8 canceled=0"),
        ("LIFETIME", "x_tid=10041 setup=0 fill=0 unaccepted=4 exit=0 d_torn_down=1", "x_tid=10041 setup=0 fill=0 unaccepted=4 exit=0 d_torn_down=0"),
        ("FORK", "d_accepted=0 d_refused_owner", "d_accepted=1 d_refused_owner"),
        ("FORK", "parent_refused=1", "parent_refused=0"),
        ("FORK", "tid=10040 msg=VR1_FORK_CHILD", "tid=10011 msg=VR1_FORK_CHILD"),
        # VFS-FORK1: the baseline's silent stale WRITE (accepted, the window's pre-fork bytes
        # stored), its stale READ (accepted, destination unchanged), an accepted cursor WRITE.
        ("FORKWIN", f"w={SESSION_FORKED} file=0", "w=0 file=1"),
        ("FORKWIN", f"r={SESSION_FORKED} dest=1", "r=0 dest=1"),
        ("FORKWIN", f"cw={SESSION_FORKED} cursor=1", "cw=0 cursor=2"),
        ("FORKWIN", f"ring={RING_FORKED}", "ring=0"),
        ("FORKWIN", f"pool={POOL_FORKED}", "pool=0"),
        ("FORKWIN", f"lease={RING_FORKED} fresh", "lease=0 fresh"),
        ("FORKWIN", "fresh=1 fresh_ring", "fresh=0 fresh_ring"),
        ("FORKWIN", "fresh_ring=1", "fresh_ring=0"),
        ("FORKWIN", "cleanup=127", "cleanup=123"),
        ("FORKWIN", "d_created=1 d_accepted=1 d_refused_owner=0", "d_created=2 d_accepted=1 d_refused_owner=0"),
        ("FORKWIN", "d_created=1 d_accepted=1 d_refused_owner=0", "d_created=1 d_accepted=2 d_refused_owner=0"),
        ("FORKWIN", "d_created=1 d_accepted=1 d_refused_owner=0", "d_created=1 d_accepted=1 d_refused_owner=2"),
        ("FORKWIN", f"write={SESSION_FORKED} read", "write=12 read"),
        ("FORKWIN", "tid=10042 msg=VF1_FORKWIN_CHILD", "tid=10011 msg=VF1_FORKWIN_CHILD"),
        ("FORKWIN", "case=forkwin st=0 forked=1 pre=1", "case=forkwin st=0 forked=1 pre=0"),
        ("COALESCE", "cell=3 round=0 path=ring z=64 d=8 st=0 ops=256 bytes=16384 ns=1000000 ipc=1 bells=1", "cell=3 round=0 path=ring z=64 d=8 st=0 ops=256 bytes=16384 ns=1000000 ipc=256 bells=256"),
        ("BYTES", "VR1_BENCH_X cell=0 out_max=1 out_sum=256 samples=256 bad=0", "VR1_BENCH_X cell=0 out_max=1 out_sum=256 samples=256 bad=2"),
        ("EXACT", "VR1_BENCH_X cell=1 out_max=1 out_sum=256 samples=256 bad=0 unknown=0", "VR1_BENCH_X cell=1 out_max=1 out_sum=256 samples=256 bad=0 unknown=3"),
        ("EXACT", "cell=1 d_accepted=256 d_completed=256", "cell=1 d_accepted=256 d_completed=255"),
        ("EXACT", "accepted=9000 completed=9000", "accepted=9000 completed=9031"),
        ("BENCH", "msg=VR1_S cell=5 p=1 z=64 d=32 i=0 n=10", "msg=VR1_S cell=5 p=1 z=64 d=32 i=0 n=9"),
    ]:
        expect(rule, sub(a, b))
    # A run missing entirely.
    lines = g.split("\n")
    expect("BENCH", "\n".join(x for x in lines if "msg=VR1_BENCH cell=7 " not in x))
    # A fork child logged after the parent's verdict.
    child = next(x for x in lines if "VR1_FORK_CHILD" in x)
    moved = [x for x in lines if x != child]
    idx = next(i for i, x in enumerate(moved) if "case=fork" in x)
    moved.insert(idx + 1, child)
    expect("FORK", "\n".join(moved))
    # The fork-window child logged after the verdict; the case missing altogether.
    child = next(x for x in lines if "VF1_FORKWIN_CHILD" in x)
    moved = [x for x in lines if x != child]
    idx = next(i for i, x in enumerate(moved) if "case=forkwin" in x)
    moved.insert(idx + 1, child)
    expect("FORKWIN", "\n".join(moved))
    expect("FORKWIN", "\n".join(x for x in lines if "FORKWIN" not in x and "forkwin" not in x))
    print(f"grade-vfs-ring self-test: {ok} cases ok")
    return 0


def main(argv):
    ap = argparse.ArgumentParser()
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("--arch")
    ap.add_argument("--smp")
    ap.add_argument("--core-rc", type=int)
    ap.add_argument("--console-expect", choices=("verbose", "quiet", "any"), default="any")
    ap.add_argument("--features", default="")
    ap.add_argument("--samples-out")
    ap.add_argument("log", nargs="?")
    a = ap.parse_args(argv)
    if a.self_test:
        return run_self_test()
    with open(a.log, "r", errors="replace") as fh:
        text = fh.read()
    fails, facts, runs = grade(text, a.console_expect, a.core_rc)
    for rule, why in fails:
        print(f"[fail] {rule}: {why}")
    print("VFS_RING_GRADE arch={} smp={} features={} result={} failures={} {}".format(
        a.arch, a.smp, a.features, "ok" if not fails else "fail", len(fails),
        " ".join(f"{k}={v}" for k, v in sorted(facts.items()))))
    if a.samples_out:
        with open(a.samples_out, "w") as fh:
            json.dump(dict(arch=a.arch, features=a.features, facts=facts, runs=runs), fh)
    return 0 if not fails else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
