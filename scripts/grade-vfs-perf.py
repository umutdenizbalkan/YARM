#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""VFS-PERF1 / VFS-SESSION1 — grade one live VFS benchmark boot (scripts/qemu-vfs-perf-smoke.sh) and
extract its numbers. QEMU measurements: every time is the guest's CLOCK_MONOTONIC (NR 18) in
nanoseconds.

Phases, per round: PERF1's STATX and 64-byte READ (one client, then three), VFS-SESSION1's OPEN/CLOSE
(an OPENAT of the client's file then its CLOSE, each timed on its own; one client, then three) and
CAL (the timing bracket alone: two NR 18 reads back to back; one client).

Rules (each failure prints `[fail] RULE: why`; exit 1 on any):
  CORE     the core smoke's rc is 0 (when given).
  PARAMS   VP1_BEGIN states exactly the pre-declared workload (WORKLOAD below).
  SEAL     init's VP1_SEAL result=ok fails=0.
  COUNTS   every phase (round r, kind statx|read|open with n 1|3, cal with n 1) has its BEGIN, END
           and one VP1_RESULT per client: ok=128 bad=0 errs=0, requests 144 (statx), 146 (read:
           open, 144 reads, close), 288 (open: 144 OPENAT + 144 CLOSE), 0 (cal); bytes 8192 for
           read, else 0.
  BYTES    each client's digest is the one the grader computes from the fixture itself: FNV-1a over
           the 128 STATX sizes (9216), or over the exact bytes of the client's own file at the
           timed offsets. A client that reports ok after receiving wrong bytes fails here.
  SAMPLES  every phase has, per client, exactly 128 raw samples (VP1_S, indices 0..127) — two
           arrays for open (k=open, k=close) — all > 0 (cal: >= 0), inside that client's
           [t_first, t_last] window (sum <= window).
  VFS      VFS's measured counters over each phase: requests equal the clients' requests, and one
           backend call, one backend receive and one client reply per request.
  TRACE    the trace mode the boot proves equals the one expected (--trace-expect):
           `off`: VFS printed `VFS_REQUEST_TRACE mode=off`, its NR 15 calls during a phase (its own
           counter) are exactly the always-on recovery lines (RECOVERY) VFS's threads printed
           there (normally none), and no per-request VFS marker lies inside a phase;
           `on`: `VFS_REQUEST_TRACE mode=on`, NR 15 calls and per-request markers in every phase;
           `ungated`: no mode line (a VFS from before the gate), and as `on` otherwise.
           With --binary-trace-strings N (the smoke counts the trace format strings in the built
           vfs_server): `off` requires N == 0, `on` requires N > 0.
  BLOCK    each of the 3 repetitions is well-formed: the held request reached backend A before
           client B issued, B issued before the release, A completed with the hold value after the
           release, and B completed with status 0. Whether B completed after the release (blocked)
           is REPORTED, not graded: it is the measurement.
  CONSOLE  the kernel console mode the boot proves equals the one expected (--console-expect):
           the kernel's `KCONSOLE_MODE mode=` line (printed before the first user line, in both
           modes); `quiet` also needs a `KCONSOLE_QUIET suppressed=` count after each of init's
           phase brackets (the counts the grader subtracts), with diagnostics suppressed in the
           phases; `verbose` needs no such count. `any` accepts a boot from before the mode line.
  IPC_SEAL the direct-IPC seal's one-line verdict (IPC_DIRECT_SEAL_SUMMARY, printed in both console
           modes): when present it must be one complete, coherent `result=ok` record outside every
           timed phase; --ipc-seal require also refuses a boot without one. Otherwise such a boot
           (any from before IPC-SEAL2) is reported as unobserved, never as clean.
  LOST     no PRINTK_RECORDS_LOST where a phase's samples are logged or in the blocking section.
           A loss INSIDE a phase is reported (lost_in_phases), not failed: a phase's numbers come
           from the clients' and VFS's own counters, never from counting log lines.

VFS-SESSION1 cross-mount progress (--progress-expect lanes|sync; `none` skips them, for a boot
from before the witness):
  PROGRESS_FORM  each held (VS1_PROGRESS_T/_D) and full-queue (VS1_FULL_T/_D) repetition is
           well-formed whatever the dispatch: A acknowledged its held request, B's STATX and
           fresh OPEN completed with status 0 and a descriptor (eventually), A's own request
           completed (the hold value, for the held variant), the full-queue flood ended TimedOut
           (`full=1`) after at least one accepted frame, and the recovery STATX of an ordinary
           mount-A file after each succeeded.
  PROGRESS `lanes`: B's two operations completed before the coordinator released A (held) and
           before A's stall ended (full), without the watchdog, and each reached B's backend
           (B's own OPENAT and STATX counts rose by exactly one); in the full variant VFS had a
           backend send in progress (begun, not returned) while B was served, and A's request
           completed only after A's stall. `sync`: the control — the same rule must fail, B
           having waited for A.
  F16      VFS's CNode occupancy (VS1_LEDGER_CNODE pid=<VFS>), net of the grant copies whose release
           VFS reports parked at that checkpoint (vfs_parked=, VFS-LIFETIME1), is identical at every
           abandon checkpoint (before, after each timeout round, before and after the exit round); the
           kernel's dead-reply-slot count rose by at least the round's abandoned replies; every
           round abandoned at least one request, and under `lanes` exactly the admission arithmetic
           (7 requests to a held lane of 1 running + 4 waiting: 5 abandoned, 2 refused BUSY).
  TRUNCATED  no witness line (VP1_*/VS1_*) fills the kernel's printk record (PRB_MSG_MAX = 192
           bytes, `USER_LOG tid=<t> msg=` included): such a line was cut, and its tail fields lost.
  REFUSED  (with --progress-expect lanes) VFS's late replies to the callers the witness abandons on
           purpose are refused by the kernel: every failed settled reply in the boot
           (USER_RT_REPLY_SETTLED ok=0) and every VFS_CLIENT_REPLY_REFUSED comes from VFS's threads
           with WrongObject, and both number exactly the abandoned callers (each timeout
           round's timed_out, the exit round's x_sent + y_sent, the direct witness's timed-out OPEN
           handoff). In the exit round (between VS1_CHECKPOINT tag=abandon_exit_before and its
           VS1_ABANDON round=exit), whose callers exit before VFS answers: VFS's caller-session
           lookup for one that already exited fails (VFS_CALLER_SESSION_FAIL err=InvalidCapability)
           and a late reply whose record the kernel already recycled is refused pre-lock
           (IPCREPLY_DIRECT_REFUSED_PRE_LOCK replier_tid=<VFS> terminal=IdentityMismatch); each at
           most x_sent + y_sent (which happens depends on timing), and neither outside that window.
           Not graded under `sync`: that control's image is console-quiet (its core smoke is not
           graded, so nothing is excused), and behind the synchronous router the backends' own
           replies are refused too.
           The AArch64 core smoke's blocker scan flags these (WrongObject, InvalidCapability); the
           smoke excuses exactly these four line forms, and this rule is what bounds them.
  PM_LATE  (VFS-RING1 recovery, tenth commit; scripts/lib/pm-late-reply.py, one rule on every
           port) zero or one process-manager late reply to the supervisor's startup lifecycle
           query, accepted only with its whole chain: the supervisor's query and timeout, the
           kernel's single Timeout commit and the PM's pre-lock refusal of the same record index
           and generation (no copies, wakes or mutations), the PM's settled-reply line and
           PM_REPLY_REFUSED opcode=12. Its lines are then left out of this grader's own counts,
           which stay exact; an incomplete chain, or a second one, fails.
  SETTLE   (VR1-F2) no ordinary NR 6 refused while a receiver changed state. In the directed witness
           image (`nr6-settle-witness`): a caught blocking hold, and the claimed-receiver probe's
           one operation between the ROLE callers (client 0 on CPU 0, client 1's thread homed on
           CPU 1) on VFS's endpoint, released by the paired caller's own production settlement,
           both calls completed exactly once (grade_settle, grade_settle_probe).
  CONTROL  (VR1-F2, `nc-nr6-settle-unrelated` only) the control did not reach its own signature
           (a paired, held claim; one unrelated settlement that left the hold armed; the hold's
           timeout). The smoke never counts a boot with a CONTROL failure as a detection.

Output: per kind and concurrency, operations/s, bytes/s, p50/p99 latency and the sample count;
per completed operation, VFS's NR 15 calls and IPC legs; the blocking repetitions.
--samples-out writes the raw samples and every phase's numbers as JSON (scripts/vfs-perf-report.py
aggregates several boots).
"""
import argparse
import json
import re
import sys


def _pm_late_reply():
    """scripts/lib/pm-late-reply.py, the shared PM_LATE check."""
    return _lib("pm-late-reply.py")


def _ipc_seal_summary():
    """scripts/lib/ipc-seal-summary.py, the direct-IPC seal's one-line verdict (IPC-SEAL2)."""
    return _lib("ipc-seal-summary.py")


def _lib(name):
    """A shared check, loaded by path (this grader runs under `python3 -I`; no bytecode is written
    beside it)."""
    import importlib.util
    import os
    path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "lib", name)
    spec = importlib.util.spec_from_file_location(name[:-3].replace("-", "_"), path)
    mod = importlib.util.module_from_spec(spec)
    keep, sys.dont_write_bytecode = sys.dont_write_bytecode, True
    try:
        spec.loader.exec_module(mod)
    finally:
        sys.dont_write_bytecode = keep
    return mod


BASE_WORKLOAD = dict(clients=3, rounds=3, warmup=16, samples=128, read_len=64, file_len=9216,
                     block_reps=3, hold_ns=300000000, start_delay_ns=20000000)
WORKLOAD = dict(BASE_WORKLOAD)


def workload_for(features):
    """The workload an image declares. The NR 6 settlement witness (`nr6-settle-witness`) runs ONE
    benchmark round: it is a correctness witness whose directed placement spreads every
    participant over both CPUs, which makes each request several times slower; its numbers are
    not measurements, and the disputed states are reached in the first phases."""
    w = dict(BASE_WORKLOAD)
    if "nr6-settle-witness" in (features or ""):
        w["rounds"] = 1
    return w
KINDS_DECLARED = "statx,read,open,cal"
KINDS = ("statx", "read", "open", "cal")
# (kind, client counts) per round, in the order init runs them.
PHASE_PLAN = (("statx", (1, 3)), ("read", (1, 3)), ("open", (1, 3)), ("cal", (1,)))
REQUESTS = dict(statx=144, read=146, open=288, cal=0)
FNV_OFFSET = 0xCBF29CE484222325
FNV_PRIME = 0x100000001B3
HOLD_VALUE = 0x56503148
PRB_MSG_MAX = 192  # src/kernel/printk.rs: one console record, the USER_LOG prefix included
# The per-request VFS markers the trace gate covers (the routine success path).
ROUTINE = ("VFS_RECV_GOT_MSG", "VFS_FORWARD_CALL", "VFS_BACKEND_REPLY", "VFS_ROUTE_LOOKUP",
           "VFS_FD_OPEN", "VFS_FD_CLOSE", "VFS_FD_STATE", "VFS_FILE_GRANT_RO_RELAY",
           "VFS_GRANT_HELD", "VFS_GRANT_RELEASE", "VFS_DIRFD_IGNORED")
# VFS's always-on recovery lines (VFS.md §3.5): rare, not per request, and allowed inside a
# trace-off phase as long as every NR 15 call VFS counted there is one of them.
RECOVERY = ("VFS_GRANT_RELEASE_RETRY", "VFS_CLOSE_RETRY", "VFS_LANE_WAKE_STALLED",
            "USER_RT_REPLY_SETTLED")


def vp1_byte(f, off):
    return (f * 131 + off * 7 + (off >> 8) * 3 + 0x5A) & 0xFF


def fnv(h, data):
    for b in data:
        h ^= b
        h = (h * FNV_PRIME) & 0xFFFFFFFFFFFFFFFF
    return h


def expected_digest(kind, file):
    w, s, rl = WORKLOAD["warmup"], WORKLOAD["samples"], WORKLOAD["read_len"]
    h = FNV_OFFSET
    if kind in ("open", "cal"):
        return fnv(h, b"\x01" * s)
    if kind == "statx":
        for _ in range(s):
            h = fnv(h, WORKLOAD["file_len"].to_bytes(8, "little"))
        return h
    for i in range(w, w + s):
        h = fnv(h, bytes(vp1_byte(file, i * rl + j) for j in range(rl)))
    return h


def kv(s):
    return dict(re.findall(r"(\w+)=(\S+)", s))


def pct(v, p):
    if not v:
        return None
    s = sorted(v)
    k = max(1, -(-p * len(s) // 100))  # nearest rank
    return s[k - 1]


class Boot:
    def __init__(self, lines):
        self.lines = lines
        self.user = []  # (index, tid, tag, fields)
        for i, l in enumerate(lines):
            m = re.search(r"USER_LOG tid=(\d+) msg=([A-Za-z0-9_]+)(.*)$", l)
            if m:
                self.user.append((i, m.group(1), m.group(2), kv(m.group(3))))
        self.vfs_tid = next((t for _, t, g, _ in self.user if g == "VFS_SRV_ENTRY"), None)
        # VFS's threads: the dispatcher and every lane it started (VFS.md §3.6).
        self.vfs_tids = {self.vfs_tid} | {f.get("tid") for _, _, g, f in self.user
                                           if g == "VFS_LANE_START"}

    def tag(self, name, tid=None):
        return [(i, f) for i, t, g, f in self.user if g == name and (tid is None or t == tid)]


def grade(lines, core_rc=None, trace_expect="ungated", binary_strings=None, console_expect="any",
          progress_expect="none", direct_expect="none", features="", ipc_seal="observe"):
    global WORKLOAD
    WORKLOAD = workload_for(features)
    fails = []
    fail = lambda rule, why: fails.append((rule, why))
    b = Boot(lines)
    for i, t, g, _ in b.user:
        if g.startswith(("VP1_", "VS1_")) and len(lines[i].rstrip("\r\n")) >= PRB_MSG_MAX:
            fail("TRUNCATED", f"line {i + 1}: {g} from tid {t} fills the {PRB_MSG_MAX}-byte record")
    out = {"phases": [], "blocks": [], "unloaded": [], "trace_mode": None, "console_mode": None}
    if core_rc not in (None, 0):
        fail("CORE", f"core smoke rc={core_rc}")
    begin = b.tag("VP1_BEGIN", "1")
    if len(begin) != 1:
        fail("PARAMS", f"{len(begin)} VP1_BEGIN lines")
    else:
        f = begin[0][1]
        bad = {k: f.get(k) for k, v in WORKLOAD.items() if f.get(k) != str(v)}
        if f.get("kinds") != KINDS_DECLARED:
            bad["kinds"] = f.get("kinds")
        if bad:
            fail("PARAMS", f"workload differs from the pre-declared one: {bad}")
    direct_failed = set()
    seal = b.tag("VP1_SEAL", "1")
    if len(seal) != 1 or seal[0][1].get("result") != "ok" or seal[0][1].get("fails") != "0":
        # Init's seal also counts its own progress checks; a seal that failed on those alone is
        # the PROGRESS finding (graded there from the logged times), not a broken boot.
        checks = {f.get("name") for _, f in b.tag("VP1_CHECK", "1") if f.get("ok") == "0"}
        # Under the synchronous-router control A's own full-queue request also misses its window
        # (VFS serves it only after the B requests queued behind it): `full_a` joins them there.
        allowed = {"progress_b", "full_b"} | ({"full_a"} if progress_expect == "sync" else set())
        # The direct witness's checks that need VFS to serve while A is held (A's recovery,
        # VFS's own counters, the abandoned OPEN) are consequences of the same blocking there.
        if progress_expect == "sync":
            allowed |= SYNC_BLOCKED_DIRECT_CHECKS
        prog = checks & allowed if progress_expect != "none" else set()
        # The delegated-session witness's own checks are graded by DIRECT/D_SEMANTICS/D_FAILURES/
        # SWEEP from its logged lines (and reported under DIRECT if those rules all passed).
        direct_failed = (checks & DIRECT_CHECKS) - prog if direct_expect != "none" else set()
        if seal and checks and not (checks - prog - direct_failed):
            if prog:
                fail("PROGRESS", f"init's seal failed on its progress checks {sorted(prog)}")
        else:
            fail("SEAL", f"VP1_SEAL {seal[0][1] if seal else 'missing'} failed checks {sorted(checks)}")
    lost = [i for i, l in enumerate(lines) if "PRINTK_RECORDS_LOST" in l]

    # trace mode
    modes = b.tag("VFS_REQUEST_TRACE")
    mode = modes[0][1].get("mode") if len(modes) == 1 else ("ungated" if not modes else "?")
    out["trace_mode"] = mode
    if mode != trace_expect:
        fail("TRACE", f"the boot's VFS trace mode is {mode}, expected {trace_expect}")
    out["binary_trace_strings"] = binary_strings
    if binary_strings is not None and binary_strings >= 0:
        if trace_expect == "off" and binary_strings != 0:
            fail("TRACE", f"trace off, but the built vfs_server carries {binary_strings} trace format strings")
        if trace_expect == "on" and binary_strings == 0:
            fail("TRACE", "trace on, but the built vfs_server carries no trace format string")

    # kernel console mode
    kmodes = [kv(l.split("KCONSOLE_MODE", 1)[1]).get("mode") for l in lines if "KCONSOLE_MODE mode=" in l]
    cmode = kmodes[0] if len(kmodes) == 1 else ("none" if not kmodes else "?")
    out["console_mode"] = cmode
    quiet_counts = [(i, int(kv(l.split("KCONSOLE_QUIET", 1)[1]).get("suppressed", -1)))
                    for i, l in enumerate(lines) if "KCONSOLE_QUIET suppressed=" in l]
    if console_expect != "any" and cmode != console_expect:
        fail("CONSOLE", f"the boot's kernel console mode is {cmode}, expected {console_expect}")
    if console_expect == "verbose" and quiet_counts:
        fail("CONSOLE", f"verbose console, but {len(quiet_counts)} KCONSOLE_QUIET counts")

    def suppressed_after(i):
        return next((c for j, c in quiet_counts if j > i), None)

    begins = {(f.get("r"), f.get("k"), f.get("n")): i for i, f in b.tag("VP1_PHASE_BEGIN", "1")}
    ends = {(f.get("r"), f.get("k"), f.get("n")): (i, f) for i, f in b.tag("VP1_PHASE_END", "1")}
    windows = [(lo, ends[key][0]) for key, lo in begins.items() if key in ends]
    out["ipc_seal"], _, problems = _ipc_seal_summary().check(lines, windows, ipc_seal == "require")
    for why in problems:
        fail("IPC_SEAL", why)
    firsts = [i for i, _ in b.tag("VP1_UNLOADED", "1")][:1] + [i for i, _ in b.tag("VP1_SEAL", "1")]
    in_phase_lost = 0
    results = {}
    for i, f in b.tag("VP1_RESULT", "1"):
        results.setdefault((f.get("r"), f.get("k"), f.get("n")), []).append(f)
    samples = {}
    for i, t, g, f in b.user:
        if g != "VP1_S":
            continue
        key = (f.get("r"), f.get("ph"), f.get("k"), f.get("c"))
        vals = [int(x) for x in f.get("ns", "").split(",") if x != ""]
        samples.setdefault(key, {})[int(f.get("i", -1))] = vals
    for r in range(WORKLOAD["rounds"]):
        for k, counts in PHASE_PLAN:
            for n in counts:
                key = (str(r), k, str(n))
                where = f"r={r} k={k} n={n}"
                if key not in begins or key not in ends:
                    fail("COUNTS", f"{where}: no BEGIN/END")
                    continue
                lo, (hi, end) = begins[key], ends[key]
                # The phase's dump region: from its END to the next phase's BEGIN (or the first
                # blocking line). Its samples live there; a loss there can hide one.
                nxt = min([x for x in list(begins.values()) + firsts if x > hi] or [len(lines)])
                if any(hi < x < nxt for x in lost):
                    fail("LOST", f"{where}: printk records lost where the phase's samples are logged")
                in_phase_lost += sum(1 for x in lost if lo < x < hi)
                res = results.get(key, [])
                if len(res) != n or sorted(x.get("c") for x in res) != [str(c) for c in range(n)]:
                    fail("COUNTS", f"{where}: {len(res)} VP1_RESULT lines for {n} clients")
                    continue
                want_req = REQUESTS[k]
                want_bytes = WORKLOAD["samples"] * WORKLOAD["read_len"] if k == "read" else 0
                lat, lat2, t0, t1, req, nbytes = [], [], [], [], 0, 0
                for x in res:
                    c = int(x["c"])
                    if "missing" in x:
                        fail("COUNTS", f"{where} c={c}: no answer")
                        continue
                    if (x.get("ok"), x.get("bad"), x.get("errs")) != (str(WORKLOAD["samples"]), "0", "0"):
                        fail("COUNTS", f"{where} c={c}: ok={x.get('ok')} bad={x.get('bad')} errs={x.get('errs')}")
                    if x.get("requests") != str(want_req) or x.get("bytes") != str(want_bytes):
                        fail("COUNTS", f"{where} c={c}: requests={x.get('requests')} bytes={x.get('bytes')}")
                    if int(x.get("digest", "0"), 16) != expected_digest(k, c):
                        fail("BYTES", f"{where} c={c}: digest {x.get('digest')} is not the fixture's "
                                      f"{expected_digest(k, c):016x}")
                    arrays = {}
                    for ak in ((k, "close") if k == "open" else (k,)):
                        sm = samples.get((str(r), str(n), ak, str(c)), {})
                        vals = [v for i0 in sorted(sm) for v in sm[i0]]
                        expect_idx = list(range(0, WORKLOAD["samples"], 10))
                        if sorted(sm) != expect_idx or len(vals) != WORKLOAD["samples"]:
                            fail("SAMPLES", f"{where} c={c} {ak}: {len(vals)} samples in lines {sorted(sm)}")
                        elif min(vals) < (0 if k == "cal" else 1):
                            fail("SAMPLES", f"{where} c={c} {ak}: a non-positive sample")
                        arrays[ak] = vals
                    vals = arrays.get(k, [])
                    tf, tl = int(x.get("t_first", 0)), int(x.get("t_last", 0))
                    both = sum(sum(v) for v in arrays.values())
                    if both > tl - tf:
                        fail("SAMPLES", f"{where} c={c}: samples sum {both} > window {tl - tf}")
                    lat += vals
                    lat2 += arrays.get("close", [])
                    t0.append(tf)
                    t1.append(tl)
                    req += int(x.get("requests", 0))
                    nbytes += int(x.get("bytes", 0))
                vreq = int(end.get("vfs_req", -1))
                if vreq != req:
                    fail("VFS", f"{where}: VFS counted {vreq} requests, the clients made {req}")
                for name in ("vfs_nr6", "vfs_recv", "vfs_nr7"):
                    if int(end.get(name, -1)) != vreq:
                        fail("VFS", f"{where}: {name}={end.get(name)} for {vreq} requests")
                nr15 = int(end.get("vfs_nr15", -1))
                markers = sum(1 for i, t, g, _ in b.user if lo < i < hi and t in b.vfs_tids and g in ROUTINE)
                recovery = [g for i, t, g, _ in b.user if lo < i < hi and t in b.vfs_tids and g in RECOVERY]
                if trace_expect == "off":
                    if nr15 != len(recovery) or markers:
                        fail("TRACE", f"{where}: trace off, but VFS made {nr15} NR 15 calls "
                                      f"({len(recovery)} always-on recovery lines {recovery}) and "
                                      f"{markers} per-request markers are in the phase")
                elif vreq and (nr15 < vreq or not markers):
                    fail("TRACE", f"{where}: trace {trace_expect}, but VFS made {nr15} NR 15 calls "
                                  f"for {vreq} requests ({markers} markers)")
                # Console records inside the phase (measured from the log): the kernel's own lines
                # and every USER_LOG line, VFS's among them.
                # Console lines inside the phase. The serial log ends each line with CR LF (RISC-V
                # with CR CR LF), and `boot.norm.log` turns every CR into a newline, so blank lines
                # are an artefact of that normalization and are not counted (VFS-PERF1 counted
                # them: its console lines/op were 2x the real count, 3x on RISC-V).
                inside = [x for x in lines[lo + 1:hi] if x.strip()]
                user_lines = sum(1 for x in inside if "USER_LOG tid=" in x)
                # Residual output by source: kernel lines, then user lines by their tag.
                sources = {}
                for x in inside:
                    m = re.search(r"USER_LOG tid=(\d+) msg=([A-Za-z0-9_]+)", x)
                    src = f"user:{m.group(2)}" if m else ("kconsole" if "KCONSOLE_" in x else "kernel")
                    sources[src] = sources.get(src, 0) + 1
                # Diagnostics the quiet console suppressed between the phase's brackets (the
                # counts printed after init's BEGIN and END lines).
                s0, s1 = suppressed_after(lo), suppressed_after(hi)
                suppressed = (s1 - s0) if (s0 is not None and s1 is not None) else None
                if console_expect == "quiet" and (suppressed is None or (vreq and suppressed <= 0)):
                    fail("CONSOLE", f"{where}: quiet console, but no suppression count brackets the phase "
                                    f"({s0}, {s1})")
                window = (max(t1) - min(t0)) if t0 else 0
                ops = len(lat)
                out["phases"].append(dict(
                    r=r, k=k, n=n, ops=ops, window_ns=window, samples_ns=lat, samples2_ns=lat2,
                    bytes=nbytes, requests=req, vfs=dict((x, int(end.get(x, -1))) for x in
                    ("vfs_req", "vfs_nr15", "vfs_nr6", "vfs_recv", "vfs_nr7", "vfs_sess", "vfs_live")),
                    markers=markers, recovery=recovery, console_lines=len(inside), user_lines=user_lines,
                    sources=sources, suppressed=suppressed))
    out["lost_in_phases"] = in_phase_lost
    # blocking
    bt = {f.get("rep"): (i, f) for i, f in b.tag("VP1_BLOCK_T", "1")}
    bd = {f.get("rep"): (i, f) for i, f in b.tag("VP1_BLOCK_D", "1")}
    un = {f.get("rep"): f for _, f in b.tag("VP1_UNLOADED", "1")}
    for rep in range(WORKLOAD["block_reps"]):
        s = str(rep)
        if s not in bt or s not in bd or s not in un:
            fail("BLOCK", f"rep={rep}: missing VP1_BLOCK_T/_D or VP1_UNLOADED")
            continue
        (it, t), (idd, d), u = bt[s], bd[s], un[s]
        if any(it - 40 < x < idd for x in lost):
            fail("LOST", f"rep={rep}: printk records lost in the blocking section")
        g = lambda f, k: int(f.get(k, -1))
        at_b, b_iss, rel = g(t, "a_at_backend"), g(t, "b_issue"), g(t, "release")
        rel_a, a_done, b_done = g(d, "released_at_a"), g(d, "a_done"), g(d, "b_done")
        if not (0 < at_b < b_iss < rel <= rel_a < a_done):
            fail("BLOCK", f"rep={rep}: order a_at_backend={at_b} b_issue={b_iss} release={rel} "
                          f"released_at_a={rel_a} a_done={a_done}")
        if (d.get("a_status"), d.get("a_value"), d.get("b_status"), u.get("status")) != \
                ("0", str(HOLD_VALUE), "0", "0"):
            fail("BLOCK", f"rep={rep}: statuses a={d.get('a_status')} value={d.get('a_value')} "
                          f"b={d.get('b_status')} unloaded={u.get('status')}")
        out["blocks"].append(dict(rep=rep, a_at_backend=at_b, b_issue=b_iss, release=rel,
                                  released_at_a=rel_a, a_done=a_done, b_done=b_done,
                                  b_after_release=int(b_done > rel_a),
                                  b_wait_ns=b_done - b_iss, b_done_minus_release_ns=b_done - rel_a,
                                  unloaded_ns=g(u, "lat")))
    if progress_expect != "none":
        grade_progress(b, progress_expect, fail, out)
        if progress_expect == "lanes":
            grade_refused(b, fail, out)
    if direct_expect != "none":
        grade_direct(b, fail, out, relay_corrupted="vfs-perf-nc-wrong-bytes" in features.split(","),
                     blocked_vfs=progress_expect == "sync")
        if direct_failed and not any(r in ("DIRECT", "D_SEMANTICS", "D_FAILURES", "SWEEP", "BYTES")
                                     for r, _ in fails):
            fail("DIRECT", f"init's direct-session checks failed {sorted(direct_failed)}")
    grade_settle(lines, features.split(","), fail, out)
    return fails, out


# VR1-F2 (VFS-RING1 recovery) — NR 6 calls refused while a receiver was changing state. The kernel
# settles them (`IPCCALL_QUEUED_SPLIT_SETTLED found=… outcome=…`); a refusal of either kind is a
# call that was never accepted and that its client counted as failed (VFS-RING1 qual-1z Z2).
SETTLE_REFUSALS = ("IPCCALL_QUEUED_SPLIT_REFUSED reason=waiter_ordering ",
                   "IPCCALL_DELIVER_SPLIT_REFUSED reason=delivery_error ")
SETTLE_FOUND = ("receiver_not_claimable", "receiver_blocked", "waiter_gone")


def grade_settle(lines, features, fail, out):
    """SETTLE: no ordinary NR 6 refused during waiter ordering, in any benchmark boot. With the
    directed witness (`nr6-settle-witness`) the disputed states must also have HAPPENED: the
    claimed-receiver probe's one operation (grade_settle_probe), and at least one caught blocking
    hold with a settlement that found a blocked receiver — a boot that avoided either cannot pass."""
    refused = [l.strip() for l in lines if any(r in l for r in SETTLE_REFUSALS)]
    settled = [kv(l[l.index("IPCCALL_QUEUED_SPLIT_SETTLED "):]) for l in lines
               if "IPCCALL_QUEUED_SPLIT_SETTLED " in l]
    holds = [kv(l[l.index("NR6_SETTLE_WITNESS_HOLD "):]) for l in lines if "NR6_SETTLE_WITNESS_HOLD " in l]
    found = {k: sum(1 for s in settled if s.get("found") == k) for k in SETTLE_FOUND}
    caught = sum(1 for h in holds if h.get("kind") == "blocked" and h.get("result") == "caught")
    out["settle"] = dict(refused=len(refused), settled=len(settled), found=found, holds=len(holds),
                         caught=dict(blocked=caught),
                         parked=sum(1 for s in settled if s.get("outcome") == "park"))
    if refused:
        fail("SETTLE", f"{len(refused)} ordinary NR 6 calls refused while a receiver changed state, "
                       f"first: {refused[0][:160]}")
    if any(s.get("result") != "ok" for s in settled):
        fail("SETTLE", "a settlement that did not end result=ok")
    if "nr6-settle-witness" in features:
        if caught == 0:
            fail("SETTLE", "no caught hold of kind=blocked: the boot did not reach that interleaving")
        if found["receiver_blocked"] == 0:
            fail("SETTLE", "no settlement found=receiver_blocked: the disputed state was not exercised")
        grade_settle_probe(lines, fail, out, control="nc-nr6-settle-unrelated" in features)


SETTLE_PROBE = "NR6_SETTLE_PROBE "
# The kernel console's line limit (src/kernel/printk.rs PRB_MSG_MAX): a longer line is cut off.
PRB_MSG_MAX = 192
# The probe's roles and the paired callers' own counts (kernel/nr6_settle_witness.rs,
# ramfs/settle_pair.rs, init's vfs_perf_witness::settle_pair): fixed before qualification.
SETTLE_FIRST_CALLS, SETTLE_SECOND_CALLS = 256, 64
SETTLE_FIRST_CPU, SETTLE_SECOND_CPU = "0", "1"


def _after(l, marker):
    return kv(l[l.index(marker):]) if marker in l else None


def grade_settle_probe(lines, fail, out, control=False):
    """The claimed-receiver probe (kernel/nr6_settle_witness.rs): ONE identified operation between
    two callers bound by ROLE. Client 0 declared the `first` role; client 1 declared itself the
    `second`'s parent, and its one thread, homed on CPU 1 at its first placement, is the second.
    Every NR 6 enters the direct lane, where the probe observes each of the second's calls. The
    first paired at one of its own calls (lane=direct) only with both callers verified: itself
    on CPU 0, the second's last call to this endpoint on CPU 1 (second_cpu, second_endpoint), VFS
    (the receiver) blocked in its receive, and the second ready to call. Nobody waited to pair;
    first-role calls that could not pair are logged (phase=wait, informational). The first's
    delivery then held a genuine receive claim, at whichever site production delivered it:
    site=direct right after the direct lane's claim (step 4c), or site=queued before the queued
    delivery clears the waiter record. A pairing whose claim never came was undone
    (phase=unpaired result=retry, one per earlier pairing); exhaustion, or a second call on
    another endpoint or CPU (phase=second), fails. The second's paired call, if it reached its
    entry while paired, was checked there and released only with the claim held
    (phase=arrived result=released, then phase=queued). It took the production NR 6 path, and
    the PRODUCTION settlement found and reported the claimed receiver. The hold was released by
    THAT settlement (result=matched): the second's TID, on CPU 1, on the paired endpoint. It was
    not released by a timeout, nor by any other settlement, which may only be recorded
    (phase=unrelated hold=armed). Both calls completed exactly once: the first's delivered
    request (site=queued: its last IPCCALL_DELIVER_SPLIT_OK before the hold; site=direct: its
    first IPCCALL_DIRECT_SPLIT_OK after it) and the second's queued request (the record the probe
    and its IPCCALL_QUEUED_SPLIT_OK name) were each published once and have exactly one committed
    reply, and each caller counted every one of its calls answered correctly.

    `control` (`nc-nr6-settle-unrelated`): the hold is offered the first caller's settlement and
    the second is withheld at its entry (phase=arrived result=aborted, if it called during the
    hold). Its signature is the same paired, held operation, with exactly one unrelated
    settlement (the first's, this endpoint) that left the hold armed, then the hold's own
    timeout. That signature, and only that, fails SETTLE. A control boot without it fails
    CONTROL (the control did not run), which its smoke does not count as detection."""
    pl = [(i, _after(l, SETTLE_PROBE)) for i, l in enumerate(lines) if SETTLE_PROBE in l]
    # A line at the console's limit (printk::PRB_MSG_MAX) was cut off: its last fields are lost.
    cut = [l for l in lines if "NR6_SETTLE" in l and len(l.rstrip("\r\n")) >= PRB_MSG_MAX]
    by = lambda ph: [(i, p) for i, p in pl if p.get("phase") == ph]
    paired, held, rel, unrel = by("paired"), by("held"), by("released"), by("unrelated")
    arrived, queued = by("arrived"), by("queued")
    roles = [_after(l, "NR6_SETTLE_ROLE_BOUND ") for l in lines if "NR6_SETTLE_ROLE_BOUND " in l]
    place = [_after(l, "NR6_SETTLE_PLACE ") for l in lines if "NR6_SETTLE_PLACE " in l]
    clients = {c.get("idx"): c.get("tid") for c in
               (_after(l, "msg=VP1_CLIENT idx=") for l in lines if "msg=VP1_CLIENT idx=" in l)}
    vfs = next((m.group(1) for m in (re.search(r"USER_LOG tid=(\d+) msg=VFS_SRV_ENTRY", l) for l in lines)
                if m), None)
    retries = [(i, p) for i, p in by("unpaired") if p.get("result") == "retry"]
    exhausted = [p for _, p in by("unpaired") if p.get("result") != "retry"]
    waits = {}
    for _, w in by("wait"):
        waits[w.get("reason")] = waits.get(w.get("reason"), 0) + 1
    res = dict(paired=len(paired), held=len(held), released=len(rel), unrelated=len(unrel),
               arrived=len(arrived), queued=len(queued), mismatched=len(by("second")),
               pairing_retries=len(retries), exhausted=len(exhausted), refused=len(by("refused")),
               waits=waits, control=control)
    out["settle"]["probe"] = res
    bad = lambda why: fail("CONTROL" if control else "SETTLE", f"probe: {why}")
    for l in cut:
        bad(f"a witness line reached the console's {PRB_MSG_MAX}-byte limit and was cut off: {l[:80]}...")

    # The roles, bound from the clients' declarations, and the second's placement.
    first_tid, parent = clients.get("0"), clients.get("1")
    want_roles = sorted([("first", first_tid, "ok"), ("second_parent", parent, "ok")])
    got_roles = sorted((r.get("role"), r.get("tid"), r.get("result")) for r in roles)
    second_tid = place[0].get("tid") if len(place) == 1 else None
    res.update(first_tid=first_tid, second_parent=parent, second_tid=second_tid, vfs_tid=vfs)
    if None in (first_tid, parent, vfs) or got_roles != want_roles:
        bad(f"roles {got_roles} are not client 0 first and client 1 second_parent ({want_roles})")
    if len(place) != 1 or (place[0].get("role"), place[0].get("parent"), place[0].get("home"),
                           place[0].get("result")) != ("second", parent, SETTLE_SECOND_CPU, "ok"):
        bad(f"the second's thread was not placed once on CPU {SETTLE_SECOND_CPU} for client 1: {place}")
    for _, p in by("refused"):
        bad(f"a role caller on the wrong CPU: {p}")
    for _, p in by("second"):
        bad(f"the second's paired call was on another endpoint or CPU ({p})")
    if exhausted:
        bad(f"the pairing attempts were exhausted, every claim unheld ({exhausted})")
    if len(rel) != 1 or len(held) != 1 or not paired:
        bad(f"expected one paired/held/released operation, got {len(paired)}/{len(held)}/{len(rel)} "
            f"after {len(by('unpaired'))} logged unpaired attempts; first-role calls that could not pair: "
            f"{waits}")
        return
    (pi, p), (hi, h), (ri, r) = paired[-1], held[0], rel[0]
    # The release is two lines (each under the console's line limit): the released line, then, as
    # the holding CPU's next probe line, its detail (record, spins, unrelated settlements).
    nxt = next(((i, q) for i, q in pl if i > ri), (None, {}))
    detail = by("release_detail")
    if len(detail) != 1 or nxt[1].get("phase") != "release_detail":
        bad(f"the release's detail is not its next probe line, once ({len(detail)} detail lines)")
    r = {**r, **{k: v for k, v in nxt[1].items() if k != "phase"}} if nxt[1].get("phase") == \
        "release_detail" else r
    # Every earlier pairing was undone, in order, before the next one.
    if len(retries) != len(paired) - 1 or p.get("attempt") != str(len(paired)) \
            or any(not (paired[k][0] < retries[k][0] < paired[k + 1][0]) for k in range(len(retries))):
        bad(f"{len(paired)} pairings, {len(retries)} undone, last attempt={p.get('attempt')}: "
            f"every pairing but the last must be undone before the next")
    res.update(result=r.get("result"), found=r.get("found"), endpoint=r.get("endpoint"),
               first=r.get("first"), second=r.get("second"), receiver=r.get("receiver"),
               unrelated_seen=r.get("unrelated_seen"), attempt=p.get("attempt"))
    if not pi < hi < ri:
        bad("paired, held and released lines out of order")
    ids = ("endpoint", "first", "second", "receiver")
    if any(p.get(k) != r.get(k) for k in ids) or any(h.get(k) != r.get(k) for k in ids):
        bad("paired/held/released name different operations")
    site = h.get("site")
    res.update(lane=p.get("lane"), site=site)
    if p.get("lane") != "direct" or site not in ("direct", "queued") or r.get("site") != site:
        bad(f"pairing lane {p.get('lane')}, hold site {site}, release site {r.get('site')}")
    # Both callers' actual CPUs and the endpoint, as the probe checked them before it held anything.
    want = dict(first=first_tid, first_cpu=SETTLE_FIRST_CPU, second=second_tid,
                second_cpu=SETTLE_SECOND_CPU, second_endpoint=r.get("endpoint"), receiver=vfs)
    if any(p.get(k) != v for k, v in want.items()):
        bad(f"the paired callers are not the roles on their CPUs calling VFS: "
            f"{ {k: p.get(k) for k in want} } (want {want})")
    # The second's paired call, as its entry checked it: at most once, this endpoint, CPU 1.
    want_arr = dict(lane="direct", endpoint=r.get("endpoint"), second=second_tid, cpu=SETTLE_SECOND_CPU,
                    attempt=p.get("attempt"))
    if len(arrived) > 1 or any(a.get(k) != v for _, a in arrived for k, v in want_arr.items()) \
            or any(not ri > i > pi for i, _ in arrived if not control) \
            or any(a.get("result") != ("aborted" if control else "released") for _, a in arrived):
        bad(f"the second's paired call at its entry: {[a for _, a in arrived]} (want one of {want_arr}, "
            f"result={'aborted' if control else 'released'}{'' if control else ', inside the operation'})")
    if len(queued) > 1 or any((q.get("endpoint"), q.get("second"), q.get("cpu"))
                              != (r.get("endpoint"), second_tid, SETTLE_SECOND_CPU)
                              or not hi < i < ri for i, q in queued):
        bad(f"the released second's queued admission: {[q for _, q in queued]}")
    ep = r.get("endpoint")
    # Unrelated settlements: each left the hold armed, all inside the hold, and the count agrees.
    inside = [u for i, u in unrel if hi < i < ri]
    if len(inside) != len(unrel) or any(u.get("hold") != "armed" for u in inside) \
            or str(len(unrel)) != r.get("unrelated_seen"):
        bad(f"unrelated settlements outside the hold, or not leaving it armed, or miscounted: "
            f"{len(inside)}/{len(unrel)} vs unrelated_seen={r.get('unrelated_seen')}")
    if control:
        u = unrel[0][1] if len(unrel) == 1 else {}
        sig = (r.get("result") == "timeout" and r.get("found") == "none" and len(unrel) == 1
               and (u.get("tid"), u.get("endpoint"), u.get("found"), u.get("n"))
               == (first_tid, ep, "receiver_not_claimable", "1")
               and (r.get("unrelated_tid"), r.get("unrelated_endpoint")) == (first_tid, ep))
        if sig:
            fail("SETTLE", "probe (control): one unrelated settlement left the hold armed and the hold "
                           "ended at its bound (result=timeout): the paired caller's never came")
        else:
            bad(f"the control's signature is missing: result={r.get('result')} found={r.get('found')} "
                f"unrelated={unrel}")
        return
    if r.get("result") != "matched":
        bad(f"hold released result={r.get('result')}, not by the paired caller's settlement")
        return
    if r.get("found") != "receiver_not_claimable":
        bad(f"the paired caller's settlement found={r.get('found')}")
        return
    first, second, recv = r["first"], r["second"], r["receiver"]
    rec2 = (r.get("record_index"), r.get("record_generation"))
    # The production lines: the second's own settlement (after the hold went up) and publication.
    after = [kv(l[l.index(m):]) for l in lines[hi + 1:]
             for m in ("IPCCALL_QUEUED_SPLIT_SETTLED ", "IPCCALL_QUEUED_SPLIT_OK ") if m in l]
    own = [x for x in after if x.get("tid") == second and x.get("endpoint") == ep]
    sett = next((x for x in own if "found" in x), None)
    if sett is None or sett.get("found") != "receiver_not_claimable" or sett.get("outcome") != "enqueued":
        bad(f"the second's production settlement is not found=receiver_not_claimable "
            f"outcome=enqueued ({sett})")
    pub = [x for x in own if "record_index" in x]
    if not pub or (pub[0].get("record_index"), pub[0].get("record_generation")) != rec2:
        bad(f"the second's publication does not carry the probe's record {rec2}")
    # The first's delivery. Queued: its last delivered request to the receiver before the hold
    # (that delivery claimed the receive, then held before clearing the record). Direct: the
    # held claim comes before its record exists; its first direct delivery after the hold.
    if site == "direct":
        deliv = [kv(l[l.index("IPCCALL_DIRECT_SPLIT_OK "):]) for l in lines[hi + 1:]
                 if "IPCCALL_DIRECT_SPLIT_OK " in l]
        deliv = [x for x in deliv if x.get("caller_tid") == first and x.get("endpoint") == ep
                 and x.get("server_tid") == recv][:1]
    else:
        deliv = [kv(l[l.index("IPCCALL_DELIVER_SPLIT_OK "):]) for l in lines[:hi]
                 if "IPCCALL_DELIVER_SPLIT_OK " in l]
        deliv = [x for x in deliv if x.get("tid") == first and x.get("endpoint") == ep
                 and x.get("waiter_tid") == recv][-1:]
    rec1 = (deliv[0].get("record_index"), deliv[0].get("record_generation")) if deliv else None
    if rec1 is None:
        bad(f"no {site} delivery by the first caller to the receiver around the hold")
    res.update(first_record=rec1, second_record=rec2)
    for who, rec in (("first", rec1), ("second", rec2)):
        if rec is None:
            continue
        mark = f"record_index={rec[0]} record_generation={rec[1]} "
        pubs = sum(1 for l in lines if any(m in l for m in ("IPCCALL_QUEUED_SPLIT_OK ",
                                                            "IPCCALL_DELIVER_SPLIT_OK ",
                                                            "IPCCALL_DIRECT_SPLIT_OK "))
                   and mark in l + " ")
        terms = [kv(l[l.index("IPCREPLY_DIRECT_TERMINAL_CLAIM "):]) for l in lines
                 if "IPCREPLY_DIRECT_TERMINAL_CLAIM " in l and mark in l]
        commits = [t for t in terms if t.get("terminal") == "Reply" and t.get("resolution") == "commit"]
        res[f"{who}_published"], res[f"{who}_commits"] = pubs, len(commits)
        if pubs != 1:
            bad(f"the {who} caller's request {rec} published {pubs} times")
        if len(commits) != 1 or len(terms) != 1:
            bad(f"the {who} caller's request {rec} completed {len(commits)} times "
                f"({len(terms)} terminals): not exactly once")
    # The callers' own side: every call answered once, with the fixture's size.
    f1 = [_after(l, "VR1_SETTLE_PAIR_FIRST ") for l in lines if "msg=VR1_SETTLE_PAIR_FIRST " in l]
    f2 = [_after(l, "VR1_SETTLE_PAIR_SECOND ") for l in lines if "msg=VR1_SETTLE_PAIR_SECOND " in l]
    n1, n2 = str(SETTLE_FIRST_CALLS), str(SETTLE_SECOND_CALLS)
    res.update(first_calls=f1, second_calls=f2)
    if len(f1) != 1 or (f1[0].get("tid"), f1[0].get("requests"), f1[0].get("ok"), f1[0].get("bad"),
                        f1[0].get("errs"), f1[0].get("answered")) != (first_tid, n1, n1, "0", "0", "1"):
        bad(f"the first caller's own calls are not {n1} answered correctly: {f1}")
    if len(f2) != 1 or (f2[0].get("parent"), f2[0].get("thread"), f2[0].get("spawned"),
                        f2[0].get("requests"), f2[0].get("ok"), f2[0].get("bad"), f2[0].get("errs"),
                        f2[0].get("answered")) != (parent, second_tid, "1", n2, n2, "0", "0", "1"):
        bad(f"the second caller's own calls are not {n2} answered correctly by its thread: {f2}")


# init's seal checks belonging to the delegated-session witness (init/vs1_direct.rs).
# Under the synchronous-router control VFS is blocked behind held mount A, so these direct-witness
# checks cannot be evaluated there: A's recovery inside the window, VFS's counter queries around it,
# and an OPEN through VFS while A is held (it never reaches the backend; nothing may leak).
SYNC_BLOCKED_DIRECT_CHECKS = {"d_held", "d_no_vfs", "d_handoff"}
DIRECT_CHECKS = {"d_sessions_ready", "d_open", "d_reg", "d_held", "d_no_vfs", "d_backend", "d_open_ro",
                 "d_cursor", "d_close", "d_open_c2", "d_rereg", "d_handoff", "d_owner_exit",
                 "d_exit_spawn", "d_exit_setup", "d_sweep_reg", "d_sweep", "d_end",
                 "rd_inline", "wr_inline", "rd_tail", "rd_reg", "wr_reg", "rd_reg_eof",
                 "cur_0", "cur_100", "pread_6000", "cur_200", "eof_short", "eof_zero", "other_ofd",
                 "no_right", "stale", "foreign", "stale_reg"}
# VFS-SESSION1 (3/3) — the delegated session (scripts' VS1_D_* lines, init's vs1_direct.rs).
D_FILE_LEN = 12340
D_INLINE_MAX = 104
D_ITERS = 32
D_SIZES = (103, 104, 105, 512, 4096, 8192)
D_METHODS = {1: "relay", 2: "inline", 3: "reg_amortized", 4: "reg_unamortized"}
# tag: (n, payload bytes, VFS-free, registered)
D_ACCEPT = {"rd_inline": (64, 64), "wr_inline": (50, 50), "rd_tail": (70, 70),
            "rd_reg": (4000, 0), "wr_reg": (3000, 0), "rd_reg_eof": (D_FILE_LEN - 4500, 0)}
D_SEM = {"cur_0": (100, 0), "cur_100": (100, 100), "pread_6000": (30, 6000), "cur_200": (50, 200),
         "eof_short": (30, D_FILE_LEN - 30), "eof_zero": (0, D_FILE_LEN), "other_ofd": (10, 0)}
D_FAIL_STATUS = {"no_right": 14, "stale": 12, "foreign": 13, "stale_reg": 0x1_0000 | 4}


def grade_direct(b, fail, out, relay_corrupted=False, blocked_vfs=False):
    """DIRECT, D_SEMANTICS, D_FAILURES, SWEEP (see the rule list at the top). `blocked_vfs`: the
    synchronous-router control, where VFS is blocked behind held mount A (see
    SYNC_BLOCKED_DIRECT_CHECKS); the direct I/O itself is graded the same."""
    g = lambda f, k: int(f.get(k, -1))
    out["direct"] = dict(ops=[], sweep=[])
    if len(b.tag("VS1_D_BEGIN", "1")) != 1 or len(b.tag("VS1_D_END", "1")) != 1:
        fail("DIRECT", "VS1_D_BEGIN/VS1_D_END missing (the direct witness did not run to its end)")
        return
    opens = b.tag("VS1_D_OPEN", "1")
    if not opens or g(opens[0][1], "st") != 0 or g(opens[0][1], "reach") != 1:
        fail("DIRECT", f"the session OPEN through VFS failed or brought no reach: {opens[:1]}")
    ops = {f.get("tag"): f for _, f in b.tag("VS1_D_OP", "1")}
    for tag, (n, pay) in D_ACCEPT.items():
        f = ops.get(tag)
        if f is None:
            fail("DIRECT", f"{tag}: missing")
            continue
        out["direct"]["ops"].append(dict(tag=tag, **{k: g(f, k) for k in ("n", "req", "pay", "copy", "maps", "lat")}))
        if (g(f, "st"), g(f, "n"), g(f, "ok")) != (0, n, 1):
            fail("DIRECT", f"{tag}: status/length/bytes {f} (want n={n}, every byte checked)")
        if g(f, "req") != 1:
            fail("DIRECT", f"{tag}: {f.get('req')} requests for one operation (want one request, one completion)")
        if g(f, "pay") != pay:
            fail("DIRECT", f"{tag}: {f.get('pay')} file bytes in IPC payloads (want {pay})")
        if g(f, "maps") != 0:
            fail("DIRECT", f"{tag}: {f.get('maps')} mapping syscalls in the client during the transfer")
    acc = b.tag("VS1_D_ACCEPT", "1")
    a = acc[0][1] if acc else {}
    if blocked_vfs:
        if g(a, "held") != 1:
            fail("DIRECT", f"mount A was not held through the direct I/O: {a}")
    elif (g(a, "held"), g(a, "a_released"), g(a, "a_ok")) != (1, 1, 1):
        fail("DIRECT", f"mount A was not held through the direct I/O, or did not recover: {a}")
    if not blocked_vfs and (g(a, "vfs_d_req"), g(a, "vfs_d_nr6"), g(a, "vfs_d_nr7")) != (0, 0, 0):
        fail("DIRECT", f"VFS took part in the direct I/O (requests, backend calls, replies): {a}")
    be = b.tag("VS1_D_BACKEND", "1")
    e = be[0][1] if be else {}
    want = dict(d_inline_r=2, d_inline_w=1, d_reg_r=2, d_reg_w=1,
                d_window=4000 + 3000 + D_FILE_LEN - 4500, d_maps_steady=0)
    bad = {k: e.get(k) for k, v in want.items() if g(e, k) != v}
    if bad:
        fail("DIRECT", f"the backend's own counters disagree: {bad} (want {want})")
    out["direct"]["backend"] = {k: g(e, k) for k in list(want) + ["d_maps_reg"]}
    # semantics
    for tag, (n, at) in D_SEM.items():
        f = ops.get(tag)
        if f is None or (g(f, "st"), g(f, "n"), g(f, "ok"), g(f, "at")) != (0, n, 1, at):
            fail("D_SEMANTICS", f"{tag}: {f} (want n={n} at={at}, bytes checked)")
    fails_ = {f.get("tag"): f for _, f in b.tag("VS1_D_FAIL", "1")}
    for tag, st in D_FAIL_STATUS.items():
        f = fails_.get(tag)
        rule = "D_SEMANTICS" if tag == "no_right" else "D_FAILURES"
        if f is None or g(f, "st") != st or g(f, "as_expected") != 1:
            fail(rule, f"{tag}: {f} (want status {st:#x})")
    h = (b.tag("VS1_D_HANDOFF", "1") or [(0, {})])[0][1]
    want_h = (1, 1, 0, 0) if blocked_vfs else (1, 1, 1, 1)
    if (g(h, "held"), g(h, "timed_out"), g(h, "d_opened"), g(h, "d_closed")) != want_h \
            or g(h, "live_before") != g(h, "live_after"):
        fail("D_FAILURES", f"failed OPEN handoff not rolled back at the backend: {h}")
    x = (b.tag("VS1_D_EXIT", "1") or [(0, {})])[0][1]
    if (g(x, "open"), g(x, "reg"), g(x, "d_closed"), g(x, "d_released_windows")) != (0, 0, 1, 1) \
            or g(x, "live_after") + 1 != g(x, "live_before"):
        fail("D_FAILURES", f"an exited owner's session/window not reclaimed: {x}")
    # sweep
    samples = {}
    for _, f in b.tag("VS1_SWEEP_S"):
        key = (g(f, "m"), g(f, "z"))
        vals = [int(v) for v in f.get("v", "").split(",")[: g(f, "n")]]
        samples.setdefault(key, {})[g(f, "i")] = vals
    for _, f in b.tag("VS1_D_SWEEP", "1"):
        m, z = g(f, "m"), g(f, "z")
        key = (m, z)
        arr = [v for i in sorted(samples.get(key, {})) for v in samples[key][i]]
        it = D_ITERS
        row = dict(method=D_METHODS.get(m, m), size=z, samples=len(arr), ok=g(f, "ok"),
                   p50_ns=pct(arr, 50), p99_ns=pct(arr, 99),
                   ops_per_s=it / ((g(f, "t1") - g(f, "t0")) / 1e9) if g(f, "t1") > g(f, "t0") else 0,
                   req_per_op=g(f, "req") / it, payload_per_op=g(f, "pay") / it,
                   copy_per_op=g(f, "copy") / it, maps_per_op=g(f, "maps") / it)
        row["bytes_per_s"] = row["ops_per_s"] * z
        out["direct"]["sweep"].append(row)
        if relay_corrupted and m == 1 and g(f, "bad") > 0 and g(f, "errs") == 0 and len(arr) == it:
            # VFS-PERF1's `vfs-perf-nc-wrong-bytes` corrupts every 37th VFS READ completion of an
            # instance; the relay method reads through VFS, so it sees the same corruption: the
            # BYTES finding, through a second reader.
            fail("BYTES", f"relay z={z}: {g(f, 'bad')} of {it} relayed reads carried a wrong byte")
        elif g(f, "ok") != it or g(f, "bad") != 0 or g(f, "errs") != 0 or len(arr) != it:
            fail("SWEEP", f"{row['method']} z={z}: {f} samples={len(arr)}")
        chunks = -(-z // D_INLINE_MAX)
        exp = {1: (chunks, None, None), 2: (chunks, z, 0), 3: (1, 0, 0), 4: (None, 0, None)}[m] if m in D_METHODS else None
        if exp:
            r_, p_, mp_ = exp
            if r_ is not None and row["req_per_op"] != r_:
                fail("SWEEP", f"{row['method']} z={z}: {row['req_per_op']} requests/op (want {r_})")
            if p_ is not None and row["payload_per_op"] != p_:
                fail("SWEEP", f"{row['method']} z={z}: {row['payload_per_op']} payload bytes/op (want {p_})")
            if mp_ is not None and row["maps_per_op"] != mp_:
                fail("SWEEP", f"{row['method']} z={z}: {row['maps_per_op']} map syscalls/op (want {mp_})")
            if m == 4 and row["maps_per_op"] < 1:
                fail("SWEEP", f"reg_unamortized z={z}: no mapping per op (the registration was not redone)")
    for _, f in b.tag("VS1_D_SWEEP_FAIL", "1"):
        fail("SWEEP", f"{D_METHODS.get(g(f, 'm'), f.get('m'))} z={f.get('z')}: no answer from the client ({f})")
    if len(out["direct"]["sweep"]) != len(D_SIZES) * len(D_METHODS):
        fail("SWEEP", f"{len(out['direct']['sweep'])} sweep cells (want {len(D_SIZES) * len(D_METHODS)})")


LANE_QUEUE_DEPTH = 4
ABANDON_SENT = 7


def grade_refused(b, fail, out):
    """REFUSED (see the rule list at the top), with PM_LATE."""
    pm = _pm_late_reply().account(b.lines)
    for why in pm["problems"]:
        fail("PM_LATE", why)
    out["pm_late_reply"] = pm["report"]
    settled = [(t, f) for i, t, g, f in b.user
               if g == "USER_RT_REPLY_SETTLED" and f.get("ok") == "0" and i not in pm["lines"]]
    refused = [(t, f) for _, t, g, f in b.user if g == "VFS_CLIENT_REPLY_REFUSED"]
    stray = [(t, f.get("err")) for t, f in settled if t not in b.vfs_tids or f.get("err") != "Some(WrongObject)"]
    stray += [(t, f.get("err")) for t, f in refused if t not in b.vfs_tids or f.get("err") != "WrongObject"]
    if stray:
        fail("REFUSED", f"failed or refused replies other than VFS's WrongObject: {stray[:6]}")
    abandoned = 0
    for _, f in b.tag("VS1_ABANDON", "1"):
        if f.get("mode") == "timeout":
            abandoned += int(f.get("timed_out", 0))
        elif f.get("mode") == "exit":
            abandoned += int(f.get("x_sent", 0)) + int(f.get("y_sent", 0))
    for _, f in b.tag("VS1_D_HANDOFF", "1"):
        abandoned += int(f.get("timed_out", 0))
    sess = [(i, t, f) for i, t, g, f in b.user if g == "VFS_CALLER_SESSION_FAIL"]
    mism = [(i, kv(l[l.index("IPCREPLY_DIRECT_REFUSED_PRE_LOCK "):]))
            for i, l in enumerate(b.lines)
            if "IPCREPLY_DIRECT_REFUSED_PRE_LOCK " in l and "terminal=IdentityMismatch" in l]
    if any(t not in b.vfs_tids or f.get("err") != "InvalidCapability" for _, t, f in sess) \
            or any(f.get("replier_tid") not in b.vfs_tids or f.get("err") != "WrongObject" for _, f in mism):
        fail("REFUSED", f"caller-session failures {[(t, f.get('err')) for _, t, f in sess][:4]} / identity "
                        f"refusals {[(f.get('replier_tid'), f.get('err')) for _, f in mism][:4]} not VFS's")
    out["refused"] = dict(settled=len(settled), refused=len(refused), abandoned=abandoned,
                          session_fail=len(sess), identity_mismatch=len(mism))
    if not len(settled) == len(refused) == abandoned:
        fail("REFUSED", f"{len(settled)} failed settled replies and {len(refused)} refused client "
                        f"replies for {abandoned} abandoned callers")
    lo = next((i for i, _, g, f in b.user if g == "VS1_CHECKPOINT"
               and f.get("tag") == "abandon_exit_before"), None)
    ex = [(i, f) for i, f in b.tag("VS1_ABANDON", "1") if f.get("mode") == "exit"]
    exited = int(ex[0][1].get("x_sent", 0)) + int(ex[0][1].get("y_sent", 0)) if ex else 0
    hi = ex[0][0] if ex else None
    inside = lambda i: lo is not None and hi is not None and lo < i < hi
    if len(sess) > exited or not all(inside(i) for i, _, _ in sess):
        fail("REFUSED", f"{len(sess)} caller-session failures (at most {exited}, inside the exit round)")
    if len(mism) > exited or not all(inside(i) for i, _ in mism):
        fail("REFUSED", f"{len(mism)} identity-mismatch reply refusals (at most {exited}, inside the exit round)")


def grade_progress(b, expect, fail, out):
    out["progress"], out["full"], out["abandon"] = [], [], []
    begin = b.tag("VS1_PROGRESS_BEGIN", "1")
    if len(begin) != 1:
        fail("PROGRESS_FORM", f"{len(begin)} VS1_PROGRESS_BEGIN lines")
        return
    reps = int(begin[0][1].get("reps", 0))
    g = lambda f, k: int(f.get(k, -1))
    rec = {f.get("rep") + f.get("mode"): f for _, f in b.tag("VS1_RECOVERY", "1")}
    for kind, tname, dname in (("held", "VS1_PROGRESS_T", "VS1_PROGRESS_D"),
                               ("full", "VS1_FULL_T", "VS1_FULL_D")):
        # Each record is split over `part=` lines (the user log line is capped at 192 bytes);
        # merge the parts per repetition.
        ts, ds = {}, {}
        for into, name in ((ts, tname), (ds, dname)):
            for _, f in b.tag(name, "1"):
                into.setdefault(f.get("rep"), {}).update(f)
        for rep in range(reps):
            s = str(rep)
            where = f"{kind} rep={rep}"
            if s not in ts or s not in ds:
                fail("PROGRESS_FORM", f"{where}: missing {tname}/{dname}")
                continue
            t, d = ts[s], ds[s]
            r = rec.get(s + kind)
            # A repetition whose watchdog fired has B's (and, behind the synchronous router, A's)
            # operations still outstanding: their statuses are the PROGRESS finding, not a
            # malformed run. The structure (A at its backend, the recovery) is checked always.
            waited = d.get("watchdog") == "1"
            ok_form = (g(t, "at_backend" if kind == "full" else "a_at_backend") > 0
                       and (waited or (d.get("statx_status") == "0" and d.get("open_status") == "0"
                                       and g(d, "open_fd") > 0 and d.get("a_status") == "0"))
                       and r is not None and r.get("status") == "0")
            if kind == "held":
                ok_form = ok_form and d.get("a_value") == str(HOLD_VALUE)
            else:
                ok_form = ok_form and d.get("full") == "1" and g(d, "flood_accepted") > 0
            if not ok_form:
                fail("PROGRESS_FORM", f"{where}: {d} recovery={r}")
            if kind == "held":
                served = (d.get("b_before_release") == "1" and d.get("watchdog") == "0"
                          and g(t, "b_statx_done") < g(t, "release") and g(t, "b_open_done") < g(t, "release"))
                row = dict(rep=rep, b_statx_ns=g(t, "b_statx_done") - g(t, "b_statx_issue"),
                           b_open_ns=g(t, "b_open_done") - g(t, "b_open_issue"),
                           release_minus_b_ns=g(t, "release") - max(g(t, "b_statx_done"), g(t, "b_open_done")),
                           served_while_held=int(served), watchdog=g(d, "watchdog"))
            else:
                served = (d.get("b_before_stall_end") == "1" and d.get("watchdog") == "0"
                          and 1 <= g(d, "vfs_in_send") < 2 ** 32 and d.get("a_after_stall_end") == "1")
                row = dict(rep=rep, flood_accepted=g(d, "flood_accepted"), vfs_in_send=g(d, "vfs_in_send"),
                           b_statx_ns=g(t, "b_statx_done") - g(t, "b_statx_issue"),
                           b_open_ns=g(t, "b_open_done") - g(t, "b_open_issue"),
                           stall_end_minus_b_ns=g(t, "stalled_until") - max(g(t, "b_statx_done"), g(t, "b_open_done")),
                           served_while_full=int(served), watchdog=g(d, "watchdog"))
            reached = d.get("b_openat_delta") == "1" and d.get("b_statx_delta") == "1"
            row["reached_b"] = int(reached)
            out["progress" if kind == "held" else "full"].append(row)
            if expect in ("lanes", "sync") and not (served and reached):
                fail("PROGRESS", f"{where}: B not served while A {'held' if kind == 'held' else 'was stalled with a full queue'} "
                                 f"({ {k: d.get(k) for k in ('b_before_release', 'b_before_stall_end', 'watchdog', 'vfs_in_send', 'b_openat_delta', 'b_statx_delta') if k in d} })")
    # F16
    ab = b.tag("VS1_ABANDON_BEGIN", "1")
    if len(ab) != 1:
        fail("F16", f"{len(ab)} VS1_ABANDON_BEGIN lines")
        return
    vfs_pid = ab[0][1].get("vfs_tid")
    occ, reclaimed, parked, cur_occ, cur_rec = [], [], [], {}, None
    for i, l in enumerate(b.lines):
        if "VS1_LEDGER_CNODE " in l:
            f = kv(l[l.index("VS1_LEDGER_CNODE "):])
            cur_occ[f.get("pid")] = int(f.get("occupied", -1))
        elif "VS1_LEDGER " in l:
            cur_occ = {}
            cur_rec = int(kv(l[l.index("VS1_LEDGER "):]).get("dead_reply_slots_reclaimed", -1))
        elif "msg=VS1_CHECKPOINT " in l:
            f = kv(l[l.index("msg=VS1_CHECKPOINT ") + 4:])
            occ.append((f.get("tag") + f.get("round", ""), cur_occ.get(vfs_pid)))
            reclaimed.append(cur_rec)
            parked.append(int(f.get("vfs_parked", -1)))
            cur_occ, cur_rec = {}, None
    rounds = {f.get("round"): f for _, f in b.tag("VS1_ABANDON", "1")}
    tags = [t_ for t_, _ in occ]
    want = ["abandon_before0"] + [f"abandon{r}" for r in range(len(rounds) - 1)] + \
           ["abandon_exit_before0", "abandon_exit0"]
    if tags != want or any(o is None for _, o in occ) or None in reclaimed or min(parked) < 0:
        fail("F16", f"checkpoints {occ} (expected tags {want}) reclaimed={reclaimed} parked={parked}")
        return
    # A grant copy whose release VFS parked (VFS-LIFETIME1: a queued transfer still derived from
    # it) occupies a slot until VFS's next request retries it; it is not a reply capability, and
    # the checkpoint reports how many there were. The base is net of them.
    base = occ[0][1] - parked[0]
    for (tag, o_raw), rc0, rc1, pk in zip(occ[1:], reclaimed, reclaimed[1:], parked[1:]):
        o = o_raw - pk
        r = rounds.get(tag[len("abandon"):]) if tag.startswith("abandon") and tag[7:].isdigit() else None
        # The exit round abandons two requests; behind the synchronous router the second (Y's,
        # queued at VFS's endpoint when Y exits) never reaches VFS, so it leaves no reply slot.
        exit_abandoned = 2 if expect == "lanes" else 1
        abandoned = int(r.get("timed_out", -1)) if r else (exit_abandoned if tag == "abandon_exit0" else 0)
        row = dict(tag=tag, vfs_occupied=o, base=base, parked=pk, reclaimed=rc1 - rc0, abandoned=abandoned)
        if r:
            row.update(sent=int(r.get("sent", -1)), busy=int(r.get("busy", -1)), other=int(r.get("other", -1)))
        out["abandon"].append(row)
        if o != base:
            fail("F16", f"{tag}: VFS occupies {o} CNode slots net of {pk} parked grant releases, {base} before the abandon rounds "
                        f"(kernel freed {rc1 - rc0} dead reply slots, {abandoned} replies abandoned)")
        if rc1 - rc0 < abandoned:
            fail("F16", f"{tag}: the kernel freed {rc1 - rc0} dead reply slots for {abandoned} abandoned replies")
        if r:
            if int(r.get("sent", -1)) != ABANDON_SENT or int(r.get("timed_out", 0)) < 1 or r.get("other") != "0":
                fail("F16", f"{tag}: outcomes {r}")
            if expect == "lanes" and (int(r.get("timed_out", -1)), int(r.get("busy", -1))) != \
                    (1 + LANE_QUEUE_DEPTH, ABANDON_SENT - 1 - LANE_QUEUE_DEPTH):
                fail("F16", f"{tag}: lanes admit 1 running + {LANE_QUEUE_DEPTH} waiting, got {r}")


def summarize(out):
    rows = []
    for k, counts in PHASE_PLAN + (("close", (1, 3)),):
        for n in counts:
            src = "open" if k == "close" else k
            ph = [p for p in out["phases"] if p["k"] == src and p["n"] == n]
            if not ph:
                continue
            lat = [v for p in ph for v in (p["samples2_ns"] if k == "close" else p["samples_ns"])]
            ops = sum(p["ops"] for p in ph)
            win = sum(p["window_ns"] for p in ph)
            req = sum(p["vfs"]["vfs_req"] for p in ph)
            per = lambda x: sum(p["vfs"][x] for p in ph) / req if req else 0
            rows.append(dict(k=k, n=n, samples=len(lat), ops_per_s=ops / (win / 1e9) if win else 0,
                             bytes_per_s=(sum(p["bytes"] for p in ph) / (win / 1e9)) if win else 0,
                             p50_ns=pct(lat, 50), p99_ns=pct(lat, 99), nr15_per_op=per("vfs_nr15"),
                             nr6_per_op=per("vfs_nr6"), nr7_per_op=per("vfs_nr7"),
                             sess_per_op=per("vfs_sess"), live_per_op=per("vfs_live"),
                             console_lines_per_op=sum(p["console_lines"] for p in ph) / req if req else 0,
                             user_lines_per_op=sum(p["user_lines"] for p in ph) / req if req else 0,
                             console_lines_per_sample=sum(p["console_lines"] for p in ph) / ops if ops else 0,
                             suppressed_per_op=(sum(p["suppressed"] or 0 for p in ph) / req) if req else 0))
    return rows


def report(rows, out):
    print(f"VFS_PERF trace_mode={out['trace_mode']} console_mode={out.get('console_mode')} "
          f"lost_in_phases={out.get('lost_in_phases', 0)} (QEMU measurement; CLOCK_MONOTONIC ns)")
    for r in rows:
        print(f"  {r['k']:5} n={r['n']} samples={r['samples']} ops/s={r['ops_per_s']:.1f} "
              f"bytes/s={r['bytes_per_s']:.0f} p50={r['p50_ns']} p99={r['p99_ns']} "
              f"vfs_nr15/op={r['nr15_per_op']:.3f} nr6/op={r['nr6_per_op']:.3f} "
              f"nr7/op={r['nr7_per_op']:.3f} nr21_session/op={r['sess_per_op']:.3f} "
              f"nr21_liveness/op={r['live_per_op']:.3f} console_lines/op={r['console_lines_per_op']:.1f} "
              f"user_log_lines/op={r['user_lines_per_op']:.2f} suppressed/op={r['suppressed_per_op']:.1f} "
              f"console_lines/sample={r['console_lines_per_sample']:.1f}")
    # Residual console output inside the phases, by source, per VFS request (all phases).
    agg, reqs = {}, 0
    for p in out["phases"]:
        reqs += p["vfs"]["vfs_req"]
        for s, c in p.get("sources", {}).items():
            agg[s] = agg.get(s, 0) + c
    if agg and reqs:
        top = sorted(agg.items(), key=lambda kv_: -kv_[1])[:8]
        print("  residual_by_source/op " + " ".join(f"{s}={c / reqs:.3f}" for s, c in top))
    for bl in out["blocks"]:
        print(f"  block rep={bl['rep']} b_after_release={bl['b_after_release']} "
              f"b_wait={bl['b_wait_ns']} b_done-release={bl['b_done_minus_release_ns']} "
              f"unloaded={bl['unloaded_ns']}")
    for p in out.get("progress", []):
        print(f"  progress held rep={p['rep']} served_while_held={p['served_while_held']} reached_b={p['reached_b']} "
              f"watchdog={p['watchdog']} b_statx={p['b_statx_ns']} b_open={p['b_open_ns']} "
              f"release-b={p['release_minus_b_ns']}")
    for p in out.get("full", []):
        print(f"  progress full rep={p['rep']} served_while_full={p['served_while_full']} reached_b={p['reached_b']} "
              f"watchdog={p['watchdog']} flood_accepted={p['flood_accepted']} vfs_in_send={p['vfs_in_send']} "
              f"b_statx={p['b_statx_ns']} b_open={p['b_open_ns']} stall_end-b={p['stall_end_minus_b_ns']}")
    d = out.get("direct")
    if d:
        for o in d["ops"]:
            print(f"  direct {o['tag']} n={o['n']} requests={o['req']} payload_bytes={o['pay']} "
                  f"wrapper_copy={o['copy']} client_map_syscalls={o['maps']} lat_ns={o['lat']}")
        if d.get("backend"):
            print("  direct backend " + " ".join(f"{k}={v}" for k, v in d["backend"].items()))
        for s in d["sweep"]:
            print(f"  sweep {s['method']:15} z={s['size']:5} samples={s['samples']} p50={s['p50_ns']} "
                  f"p99={s['p99_ns']} ops/s={s['ops_per_s']:.1f} bytes/s={s['bytes_per_s']:.0f} "
                  f"req/op={s['req_per_op']:.2f} payload/op={s['payload_per_op']:.0f} "
                  f"copy/op={s['copy_per_op']:.0f} maps/op={s['maps_per_op']:.2f}")
    for a in out.get("abandon", []):
        print(f"  abandon {a['tag']} vfs_occupied={a['vfs_occupied']} base={a['base']} parked={a['parked']} "
              f"dead_slots_freed={a['reclaimed']} abandoned={a['abandoned']} "
              + " ".join(f"{k}={a[k]}" for k in ("sent", "busy", "other") if k in a))


def load(path):
    with open(path, "r", errors="replace") as fh:
        text = fh.read()
    lines = text.replace("\r", "\n").split("\n")
    if text and not text.endswith(("\n", "\r")):
        lines = lines[:-1]
    return lines


# ── self-test ──────────────────────────────────────────────────────────────────────────────────

def synthetic(trace="ungated", lat=1000, console="none", progress="none", rounds=3):
    """A boot that satisfies every rule."""
    L = []
    if console != "none":
        L.append(f"KCONSOLE_MODE mode={console} prb_slots=64")
    L.append("USER_LOG tid=10002 msg=VFS_SRV_ENTRY")
    if trace != "ungated":
        L.append(f"USER_LOG tid=10002 msg=VFS_REQUEST_TRACE mode={trace}")
    sup = [0]

    def u(s):
        L.append("USER_LOG tid=1 msg=" + s)
        if console == "quiet":
            sup[0] += 500
            L.append(f"KCONSOLE_QUIET suppressed={sup[0]}")
    declared = dict(BASE_WORKLOAD, rounds=rounds)
    u(f"VP1_BEGIN a_tid=10006 kinds={KINDS_DECLARED} " + " ".join(f"{k}={v}" for k, v in declared.items()))
    t = 10 ** 9
    for r in range(rounds):
        for k, counts in PHASE_PLAN:
            for n in counts:
                u(f"VP1_PHASE_BEGIN r={r} k={k} n={n} start_at=0")
                req = REQUESTS[k]
                if trace != "off" and req:
                    L.append("USER_LOG tid=10002 msg=VFS_RECV_GOT_MSG opcode=22 reply_cap=1")
                u(f"VP1_PHASE_END r={r} k={k} n={n} sent={t} done={t + 10**8} vfs_req={req * n} "
                  f"vfs_nr15={0 if trace == 'off' else 4 * req * n} vfs_nr6={req * n} vfs_recv={req * n} "
                  f"vfs_nr7={req * n} vfs_sess={req * n} vfs_live=0")
                for c in range(n):
                    u(f"VP1_RESULT r={r} k={k} n={n} c={c} tid={10009 + c} ok=128 bad=0 errs=0 "
                      f"bytes={8192 if k == 'read' else 0} digest={expected_digest(k, c):016x} "
                      f"t_first={t} t_last={t + 256 * lat + 5} requests={req}")
                for c in range(n):
                    for ak in ((k, "close") if k == "open" else (k,)):
                        for i in range(0, 128, 10):
                            vals = ",".join(str(lat) for _ in range(min(10, 128 - i)))
                            L.append(f"USER_LOG tid={10009 + c} msg=VP1_S r={r} ph={n} k={ak} c={c} i={i} ns={vals}")
                t += 10 ** 9
    for rep in range(3):
        u(f"VP1_UNLOADED rep={rep} issue={t} done={t + 100} lat=100 status=0")
        u(f"VP1_BLOCK_T rep={rep} a_issue={t + 200} a_at_backend={t + 300} ack_seen={t + 350} "
          f"b_issue={t + 400} b_sent={t + 390} release={t + 1000}")
        u(f"VP1_BLOCK_D rep={rep} released_at_a={t + 1010} a_done={t + 1100} b_done={t + 1200} "
          f"a_status=0 a_value={HOLD_VALUE} b_status=0 b_after_release=1")
        t += 10 ** 6
    if progress != "none":
        lanes = progress == "lanes"
        u("VS1_PROGRESS_BEGIN reps=3 watchdog_ns=1000000000 stall_ns=1500000000 flood_max=256 b_tid=10008")
        for rep in range(3):
            bd = 100 if lanes else 2000
            u(f"VS1_PROGRESS_T rep={rep} part=1 mode=held a_issue={t} a_at_backend={t + 10} "
              f"b_statx_issue={t + 20} b_statx_done={t + bd}")
            u(f"VS1_PROGRESS_T rep={rep} part=2 b_open_issue={t + 21} b_open_done={t + bd + 1} "
              f"release={t + 1000} a_done={t + 1100}")
            u(f"VS1_PROGRESS_D rep={rep} part=1 mode=held statx_status=0 open_status=0 open_fd=3 "
              f"b_openat_delta={1 if lanes else 0} b_statx_delta={1 if lanes else 0}")
            u(f"VS1_PROGRESS_D rep={rep} part=2 b_before_release={1 if lanes else 0} "
              f"watchdog={0 if lanes else 1} a_status=0 a_value={HOLD_VALUE}")
            u(f"VS1_RECOVERY rep={rep} mode=held sent=1 issue={t + 3000} done={t + 3100} lat=100 status=0")
            t += 10 ** 6
        for rep in range(3):
            bd = 100 if lanes else 2000
            u(f"VS1_FULL_T rep={rep} part=1 at_backend={t + 10} full_at={t + 15} a_issue={t + 16} "
              f"b_statx_issue={t + 20} b_statx_done={t + bd}")
            u(f"VS1_FULL_T rep={rep} part=2 b_open_issue={t + 21} b_open_done={t + bd + 1} "
              f"stalled_until={t + 1500} a_done={t + 1600}")
            u(f"VS1_FULL_D rep={rep} part=1 flood_accepted=7 full=1 flood_err=0 "
              f"vfs_in_send={1 if lanes else 18446744073709551615} statx_status=0 open_status=0 open_fd=3")
            u(f"VS1_FULL_D rep={rep} part=2 b_openat_delta={1 if lanes else 0} "
              f"b_statx_delta={1 if lanes else 0} b_before_stall_end={1 if lanes else 0} a_after_stall_end=1 "
              f"watchdog={0 if lanes else 1} a_status=0")
            u(f"VS1_RECOVERY rep={rep} mode=full sent=1 issue={t + 3000} done={t + 3100} lat=100 status=0")
            t += 10 ** 6
        u("VS1_ABANDON_BEGIN rounds=3 per_client=3 timeout_ns=50000000 vfs_tid=10002")
        rec = [0]

        def cp(tag, rnd, freed=0):
            rec[0] += freed
            L.append(f"VS1_LEDGER tid=1 dead_reply_slots_reclaimed={rec[0]} cnodes=3 truncated=0")
            for pid, o in (("1", 40), ("10002", 30), ("10006", 12)):
                L.append(f"VS1_LEDGER_CNODE pid={pid} occupied={o}")
            u(f"VS1_CHECKPOINT tag={tag} round={rnd} probe=refused vfs_parked=0")
        cp("abandon_before", 0)
        to, busy = (5, 2) if lanes else (7, 0)
        for rnd in range(3):
            cp("abandon", rnd, to)
            u(f"VS1_ABANDON round={rnd} mode=timeout sent=7 timed_out={to} busy={busy} other=0 acked=1 released=1 "
              f"vfs_nr7={to + busy} vfs_backend_calls={to}")
        cp("abandon_exit_before", 0)
        L.extend(["USER_LOG tid=10002 msg=VFS_CALLER_SESSION_FAIL reply_cap=65566 err=InvalidCapability"] * 2)
        L.append("IPCREPLY_DIRECT_REFUSED_PRE_LOCK record_index=1 record_generation=9 replier_tid=10002 "
                 "terminal=IdentityMismatch reply_copies=0 caller_wakes=0 mutations=0 err=WrongObject result=ok")
        cp("abandon_exit", 0, 2)
        u("VS1_ABANDON round=exit mode=exit x_tid=10020 y_tid=10021 x_sent=1 y_sent=1 acked=1 released=1")
        # VFS's late replies to the abandoned callers, each refused (REFUSED).
        L.extend(["USER_LOG tid=10002 msg=USER_RT_REPLY_SETTLED attempts=1 ok=0 err=Some(WrongObject)", "USER_LOG tid=10002 msg=VFS_CLIENT_REPLY_REFUSED reply_cap=65553 err=WrongObject"] * (3 * to + 2))
    u("VP1_SEAL result=ok fails=0 b_tid=10008 a_tid=10006")
    return L


def direct_lines():
    """A synthetic delegated-session block shaped like the live one (init tid 1, client 10011)."""
    L = []
    u = lambda s, tid=1: L.append(f"USER_LOG tid={tid} msg={s}")
    u(f"VS1_D_BEGIN len={D_FILE_LEN} iters={D_ITERS} sessions_ready=1 b_tid=10010 path=/ram/b/vs1-direct")
    u("VS1_D_OPEN c=1 slot=0 st=0 fd=3 id=1 gen=7 epoch=9 instance=5 reach=1 lat=100")
    u("VS1_D_REG c=1 st=0 reg_id=1 gen=1 maps=1 len=8192")
    for tag, (n, pay) in D_ACCEPT.items():
        u(f"VS1_D_OP tag={tag} st=0 n={n} ok=1 req=1 pay={pay} copy={pay} maps=0 lat=100 at=0")
    u("VS1_D_ACCEPT held=1 a_released=1 a_ok=1 vfs_d_req=0 vfs_d_nr6=0 vfs_d_nr7=0")
    u(f"VS1_D_BACKEND d_inline_r=2 d_inline_w=1 d_reg_r=2 d_reg_w=1 d_window={4000 + 3000 + D_FILE_LEN - 4500} "
      f"d_maps_steady=0 d_maps_reg=1")
    for tag, (n, at) in D_SEM.items():
        u(f"VS1_D_OP tag={tag} st=0 n={n} ok=1 req=1 pay={n} copy={n} maps=0 lat=100 at={at}")
    for tag, st in D_FAIL_STATUS.items():
        u(f"VS1_D_FAIL tag={tag} st={st} as_expected=1")
    u("VS1_D_HANDOFF held=1 timed_out=1 d_opened=1 d_closed=1 live_before=1 live_after=1")
    L.extend(["USER_LOG tid=10002 msg=USER_RT_REPLY_SETTLED attempts=1 ok=0 err=Some(WrongObject)", "USER_LOG tid=10002 msg=VFS_CLIENT_REPLY_REFUSED reply_cap=65553 err=WrongObject"])
    u("VS1_D_EXIT x_tid=10017 open=0 reg=0 exit=0 d_closed=1 d_released_windows=1 live_before=2 live_after=1")
    t = 10 ** 9
    for z in D_SIZES:
        chunks = -(-z // D_INLINE_MAX)
        for m in (1, 2, 3, 4):
            req = {1: chunks, 2: chunks, 3: 1, 4: 1}[m] * D_ITERS
            pay = {1: 2 * z, 2: z, 3: 0, 4: 0}[m] * D_ITERS
            maps = 2 * D_ITERS if m == 4 else 0
            u(f"VS1_D_SWEEP m={m} z={z} ok={D_ITERS} bad=0 errs=0 bytes={z * D_ITERS} t0={t} t1={t + 32000} "
              f"req={req} pay={pay} copy={pay if m == 2 else 0} maps={maps}")
            for i in range(0, D_ITERS, 10):
                n = min(10, D_ITERS - i)
                v = ",".join(["1000"] * n + ["0"] * (10 - n))
                u(f"VS1_SWEEP_S c=1 m={m} z={z} i={i} n={n} v={v}", 10011)
            t += 10 ** 6
    u("VS1_D_END fails=0 live=0 opened=5 closed=5 released_windows=1")
    return L


def self_test():
    n = 0

    def expect(ok, lines, rule, why, trace="ungated", core_rc=0, console="any"):
        nonlocal n
        n += 1
        f, _ = grade(lines, core_rc, trace, None, console)
        got = [r for r, _ in f]
        if ok and f:
            raise AssertionError(f"{why}: unexpected failures {f}")
        if not ok and rule not in got:
            raise AssertionError(f"{why}: expected {rule}, got {f}")

    for tr in ("ungated", "on", "off"):
        expect(True, synthetic(tr), None, f"a good {tr} boot", trace=tr)
    good = synthetic()
    expect(False, good, "CORE", "core rc", core_rc=1)
    # IPC-SEAL2: an old boot is unobserved, a required summary must be there, clean and untimed.
    seal = _ipc_seal_summary().GOOD
    inside = next(i for i, x in enumerate(good) if "VP1_PHASE_END" in x)
    for lines, need, want, state in (
            (good, "observe", set(), "unobserved"),
            (good, "require", {"IPC_SEAL"}, "unobserved"),
            (good + [seal], "require", set(), "ok"),
            (good + [seal, seal], "observe", {"IPC_SEAL"}, "invalid"),
            (good + [seal[:-2]], "observe", {"IPC_SEAL"}, "invalid"),
            (good[:inside] + [seal] + good[inside:], "require", {"IPC_SEAL"}, "ok")):
        f, o = grade(lines, 0, ipc_seal=need)
        if ({r for r, _ in f}, o["ipc_seal"]) != (want, state):
            raise AssertionError(f"ipc seal {need}: {f} {o['ipc_seal']}")
        n += 1
    expect(False, [x.replace("samples=128", "samples=64") if "VP1_BEGIN" in x else x for x in good],
           "PARAMS", "a different workload")
    expect(False, [x for x in good if "VP1_SEAL" not in x], "SEAL", "no seal")
    one = next(i for i, x in enumerate(good) if "VP1_RESULT r=1 k=read n=3 c=2" in x)
    expect(False, good[:one] + good[one + 1:], "COUNTS", "a missing client result")
    expect(False, [x.replace("bad=0", "bad=1", 1) if i == one else x for i, x in enumerate(good)],
           "COUNTS", "a client that saw wrong bytes")
    # The wrong-bytes control: the client reports success, the digest is another file's.
    wrong = [x.replace(f"digest={expected_digest('read', 2):016x}",
                       f"digest={expected_digest('read', 1):016x}") if i == one else x
             for i, x in enumerate(good)]
    expect(False, wrong, "BYTES", "ok=128 bad=0 over wrong bytes")
    s = next(i for i, x in enumerate(good) if "VP1_S r=0 ph=1 k=statx c=0 i=30 " in x)
    expect(False, good[:s] + good[s + 1:], "SAMPLES", "a lost sample line")
    # VR1-F2: a refused NR 6 fails SETTLE in any boot; a witness image must exercise both states.
    expect(False, good + ["IPCCALL_QUEUED_SPLIT_REFUSED reason=waiter_ordering tid=10012 endpoint=10 "
                          "endpoint_generation=1 err=WouldBlock result=ok"], "SETTLE", "a waiter_ordering refusal")
    expect(False, good + ["IPCCALL_DELIVER_SPLIT_REFUSED reason=delivery_error tid=10014 endpoint=10 "
                          "waiter_tid=10002 err=InvalidArgs result=ok"], "SETTLE", "a lost-claim refusal")
    # The probe's operation held at the queued site. Indexes: 0 the first's delivery, 1 paired,
    # 2 held, 3 arrived, 4 queued, 5 released, 6 the second's settlement, 7 its publication,
    # 8/9 the two committed replies.
    P = "NR6_SETTLE_PROBE "
    paired_l = (P + "phase=paired lane=direct endpoint=10 first=10012 first_cpu=0 second=10016 second_cpu=1 "
                "second_endpoint=10 receiver=10002 attempt=1")
    probe = ["IPCCALL_DELIVER_SPLIT_OK tid=10012 endpoint=10 waiter_tid=10002 reply_cap=131077 "
             "record_index=4 record_generation=2 len=38 result=ok",
             paired_l,
             P + "phase=held site=queued endpoint=10 first=10012 second=10016 receiver=10002",
             P + "phase=arrived lane=direct endpoint=10 second=10016 cpu=1 attempt=1 result=released",
             P + "phase=queued endpoint=10 second=10016 cpu=1",
             # The release is two lines; `around` splits them.
             P + "phase=released site=queued endpoint=10 first=10012 second=10016 receiver=10002 "
             "found=receiver_not_claimable result=matched\n"
             + P + "phase=release_detail record_index=3 record_generation=7 spins=900 unrelated_seen=0 "
             "unrelated_tid=0 unrelated_endpoint=0",
             "IPCCALL_QUEUED_SPLIT_SETTLED tid=10016 endpoint=10 found=receiver_not_claimable "
             "outcome=enqueued woken=0 result=ok",
             "IPCCALL_QUEUED_SPLIT_OK tid=10016 endpoint=10 endpoint_generation=1 reply_cap=65541 "
             "record_index=3 record_generation=7 len=38 result=ok",
             "IPCREPLY_DIRECT_TERMINAL_CLAIM record_index=4 record_generation=2 replier_tid=10002 "
             "terminal=Reply resolution=commit settled=1 result=ok",
             "IPCREPLY_DIRECT_TERMINAL_CLAIM record_index=3 record_generation=7 replier_tid=10002 "
             "terminal=Reply resolution=commit settled=1 result=ok"]
    REL, SET, PUB, T1, T2 = 5, 6, 7, 8, 9
    # The roles (client 0 first, client 1's thread 10016 the second, homed on CPU 1), and the
    # callers' own counts.
    roles = ["USER_LOG tid=1 msg=VP1_CLIENT idx=0 tid=10012 send_cap=40 setup_sent=1",
             "USER_LOG tid=1 msg=VP1_CLIENT idx=1 tid=10013 send_cap=41 setup_sent=1",
             "USER_LOG tid=1 msg=VP1_CLIENT idx=2 tid=10014 send_cap=42 setup_sent=1",
             "USER_LOG tid=10013 msg=NR6_SETTLE_ROLE role=second_parent",
             "NR6_SETTLE_ROLE_BOUND role=second_parent tid=10013 result=ok",
             "NR6_SETTLE_PLACE role=second parent=10013 tid=10016 home=1 result=ok",
             "USER_LOG tid=10012 msg=NR6_SETTLE_ROLE role=first",
             "NR6_SETTLE_ROLE_BOUND role=first tid=10012 result=ok"]
    pair = ["USER_LOG tid=1 msg=VR1_SETTLE_PAIR_FIRST tid=10012 role=0 requests=256 ok=256 bad=0 "
            "errs=0 answered=1",
            "USER_LOG tid=1 msg=VR1_SETTLE_PAIR_SECOND parent=10013 thread=10016 spawned=1 role=1 "
            "requests=64 ok=64 bad=0 errs=0 answered=1"]
    blocked = ["NR6_SETTLE_WITNESS_HOLD kind=blocked n=0 endpoint=21 receiver=10006 result=caught",
               "IPCCALL_QUEUED_SPLIT_SETTLED tid=10008 endpoint=21 found=receiver_blocked "
               "outcome=enqueued woken=10006 result=ok"]
    waits = [P + "phase=wait first=10012 endpoint=10 reason=second_unseen",
             P + "phase=wait first=10012 endpoint=10 reason=second_busy"]
    flat = lambda xs: [y for x in xs for y in x.split("\n")]
    around = lambda p_, r_=roles, q_=pair: blocked + r_ + waits + flat(p_) + q_
    settled = around(probe)
    sub = lambda i, a, b: around([x.replace(a, b) if j == i else x for j, x in enumerate(probe)])
    drop = lambda *i: around([x for j, x in enumerate(probe) if j not in i])
    swap = lambda lst, a, b: [x.replace(a, b) for x in lst]
    unrel = P + "phase=unrelated endpoint=10 tid=10012 found=receiver_not_claimable n=1 hold=armed"
    with_unrel = probe[:3] + [unrel] + probe[3:REL] + [
        probe[REL].replace("unrelated_seen=0 unrelated_tid=0 unrelated_endpoint=0",
                           "unrelated_seen=1 unrelated_tid=10012 unrelated_endpoint=10")] + probe[REL + 1:]
    # The same operation held at the direct lane's claim: the first's record is its direct delivery,
    # published (IPCCALL_DIRECT_SPLIT_OK) only after the hold is released.
    dsite = lambda x: x.replace("site=queued", "site=direct")
    direct = [probe[1], dsite(probe[2]), probe[3], probe[4], dsite(probe[5]), probe[6], probe[7],
              "IPCCALL_DIRECT_SPLIT_OK caller_tid=10012 server_tid=10002 endpoint=10 endpoint_generation=1 "
              "server_reply_cap=458766 record_index=4 record_generation=2 len=38 result=ok", probe[8], probe[9]]
    D_PUB1, D_T1 = 7, 8
    # Two pairings undone (their claims never held), then the third operation.
    undone = lambda k: [paired_l.replace("attempt=1", "attempt=%d" % (j + 1)) + "\n"
                        + P + "phase=unpaired second=10016 attempt=%d max=16 reason=claim_not_held result=retry"
                        % (j + 1) for j in range(k)]
    retried = lambda k, ops: ([x for u in undone(k) for x in u.split("\n")]
                              + [ops[0].replace("attempt=1", "attempt=%d" % (k + 1))]
                              + [x.replace("attempt=1", "attempt=%d" % (k + 1)) for x in ops[1:]])
    wf = "vfs-perf-witness,nr6-settle-witness"
    one_round = synthetic(rounds=1)
    for ok, lines, why in (
            (True, one_round + settled, "a witness boot whose probe matched, with a blocking hold"),
            (True, one_round + around(direct), "the probe held at the direct lane's claim"),
            (True, one_round + around(retried(2, direct)), "two undone pairings, then the operation"),
            (True, one_round + around(with_unrel),
             "an unrelated settlement that left the hold armed, then the paired one released it"),
            (True, one_round + around([x for j, x in enumerate(direct) if j != 2]),
             "the second's call was already in flight when the first paired (no arrival line)"),
            (False, one_round + around([x for u in undone(2) for x in u.split("\n")]),
             "pairings undone and no operation (pre-qual-3c's shape, unheld claims)"),
            (False, one_round + around(waits * 4), "no pairing at all"),
            (False, one_round + around(retried(1, direct)[1:]), "an earlier pairing never undone"),
            (False, one_round + around(retried(1, direct)[:1] + retried(1, direct)[2:]),
             "an undone pairing that was never logged as undone"),
            (False, one_round + around(direct + [P + "phase=unpaired second=10016 attempt=16 max=16 "
                                                 "reason=claim_not_held result=exhausted"]), "attempts exhausted"),
            (False, one_round + around(swap(direct, "second_endpoint=10", "second_endpoint=11")),
             "the second's observed call was to another endpoint"),
            (False, one_round + around(swap(direct, "second_cpu=1", "second_cpu=0")), "the second on CPU 0"),
            (False, one_round + around(swap(direct, "lane=direct endpoint=10 first", "lane=queued endpoint=10 first")),
             "a pairing outside the direct lane"),
            (False, one_round + around(swap(direct, "cpu=1 attempt=1 result=released", "cpu=0 attempt=1 result=released")),
             "the second's paired call on CPU 0"),
            (False, one_round + around(swap(direct, "attempt=1 result=released", "attempt=1 result=aborted")),
             "a second that was not released into the hold"),
            (False, one_round + around(direct[:3] + direct[2:]), "the second arrived twice"),
            (False, one_round + around(direct + [P + "phase=second endpoint=11 want_endpoint=10 second=10016 "
                                                 "cpu=1 want_cpu=1 result=second_mismatch"]),
             "a mismatched second call"),
            (False, one_round + around([direct[0], direct[3], direct[1], direct[2]] + direct[4:]),
             "the second's queued admission before the hold"),
            (False, one_round + around(direct[:4] + [direct[4].replace("site=direct", "site=queued")] + direct[5:]),
             "the released site differs from the held site"),
            (False, one_round + around([x for x in direct if "IPCCALL_DIRECT_SPLIT_OK" not in x]),
             "a direct hold whose first never delivered"),
            (False, one_round + around([probe[0]] + direct),
             "the first's record published twice (a queued delivery and the direct one)"),
            (False, one_round + around(direct[:D_PUB1] + [direct[D_PUB1].replace("caller_tid=10012", "caller_tid=10014")]
                                       + direct[D_PUB1 + 1:]), "the direct delivery after the hold is another caller's"),
            (False, one_round + around(direct) + [direct[D_T1]], "the first's direct request completed twice"),
            (False, one_round, "a witness boot that avoided both interleavings"),
            (False, one_round + roles + flat(probe) + pair, "no caught blocking hold"),
            (False, one_round + blocked, "no claimed-receiver probe"),
            (False, one_round + sub(REL, "result=matched", "result=timeout"), "a probe that timed out"),
            (False, one_round + around(with_unrel[:3] + with_unrel[4:]),
             "an unrelated settlement the probe counted but never logged"),
            (False, one_round + around(swap(with_unrel, " hold=armed", "")),
             "an unrelated settlement that did not leave the hold armed"),
            (False, one_round + around([unrel] + probe), "an unrelated settlement outside the hold"),
            (False, one_round + sub(REL, "found=receiver_not_claimable", "found=receiver_blocked"),
             "a probe whose paired settlement found a blocked receiver"),
            (False, one_round + sub(SET, "found=receiver_not_claimable", "found=waiter_gone"),
             "the second's production settlement did not find the claimed receiver"),
            (False, one_round + sub(PUB, "record_generation=7", "record_generation=8"),
             "the second's publication is another record"),
            (False, one_round + drop(0), "no delivery by the first before the hold"),
            (False, one_round + drop(T2), "the second's request never completed"),
            (False, one_round + settled + [probe[T1]], "the first's request completed twice"),
            (False, one_round + sub(1, "first_cpu=0", "first_cpu=1"), "the first on CPU 1"),
            (False, one_round + around(swap(probe, "receiver=10002", "receiver=10003")),
             "a paired endpoint whose receiver is not VFS"),
            (False, one_round + around(swap(probe, "first=10012", "first=10014")),
             "a first that is not the first role's client"),
            (False, one_round + around(probe, [x for x in roles if "NR6_SETTLE_PLACE" not in x]),
             "no placement of the second's thread"),
            (False, one_round + around(probe, swap(roles, "home=1 result=ok", "home=0 result=off_target")),
             "the second's thread homed on CPU 0"),
            (False, one_round + around(probe, swap(roles, "role=first tid=10012", "role=first tid=10014")),
             "the first role bound to another client"),
            (False, one_round + around(probe, roles + ["NR6_SETTLE_ROLE_BOUND role=first tid=10014 "
                                                       "result=already_bound"]),
             "a second declaration of a role"),
            (False, one_round + settled + [P + "phase=refused role=first tid=10012 cpu=1 want_cpu=0 "
                                           "result=wrong_cpu"], "the first role on the wrong CPU"),
            (False, one_round + around(probe, roles, swap(pair, "ok=256", "ok=255")),
             "a first call answered wrongly"),
            (False, one_round + around(probe, roles, swap(pair, "thread=10016", "thread=10017")),
             "the second's counts come from another thread"),
            (False, one_round + around(probe, roles, swap(pair, "spawned=1 role=1 requests=64 ok=64 bad=0 "
                                                                "errs=0 answered=1",
                                                          "spawned=1 role=1 requests=64 ok=64 bad=0 "
                                                          "errs=0 answered=0")),
             "the second's client never answered init"),
            (False, one_round + around(probe, roles, pair[:1]), "no second caller counts"),
            (False, one_round + settled + [probe[2]], "two holds"),
            (False, one_round + around([probe[0], probe[2], probe[1]] + probe[3:]), "lines out of order"),
            (False, one_round + around(probe[:REL] + [(P + "phase=released site=queued endpoint=10 first=10012 "
                                                       "second=10016 receiver=10002 found=receiver_not_claimable "
                                                       "record_index=3 record_generation=7 spins=900 unrelated_seen"
                                                       "=0 unrelated_tid=0 unrelated_endpoint=0 result=matched")[:192]]
                                       + probe[REL + 1:]),
             "pre-qual-3e's one-line release, cut off at the console's limit"),
            (False, one_round + around(probe[:REL] + [probe[REL].split("\n")[0]] + probe[REL + 1:]),
             "a release with no detail"),
            (False, one_round + around(probe[:REL] + [probe[REL].split("\n")[0], probe[4],
                                                      probe[REL].split("\n")[1]] + probe[REL + 1:]),
             "a release whose detail is not its next probe line"),
            (False, one_round + around(probe + [probe[REL].split("\n")[1]]), "two release details"),
            (False, one_round + around(swap(probe, "record_generation=7 spins", "record_generation=8 spins")),
             "a release detail naming another record")):
        n += 1
        f, _ = grade(lines, 0, "ungated", None, "any", features=wf)
        got = [r for r, _ in f]
        assert (not f) if ok else ("SETTLE" in got), (why, f)
    # The unrelated-settlement control: its signature alone fails SETTLE; any other control boot
    # fails CONTROL (the control did not run), which its smoke does not count as detection.
    cf = wf + ",nc-nr6-settle-unrelated"
    timeout = (P + "phase=released site=direct endpoint=10 first=10012 second=10016 receiver=10002 found=none "
               "result=timeout\n" + P + "phase=release_detail record_index=0 record_generation=0 spins=400000000 "
               "unrelated_seen=1 unrelated_tid=10012 unrelated_endpoint=10")
    aborted = P + "phase=arrived lane=direct endpoint=10 second=10016 cpu=1 attempt=1 result=aborted"
    sig = [paired_l, dsite(probe[2]), unrel, timeout, aborted]
    for detected, lines, why in (
            (True, one_round + around(sig), "the control's signature, the second withheld at its entry"),
            (True, one_round + around(sig[:4]), "the control's signature, the second not calling in the hold"),
            (False, one_round + blocked + roles + pair + [x for u in undone(2) for x in u.split("\n")],
             "a control whose probe never held (pre-qual-3c's shape)"),
            (False, one_round + blocked + roles + pair + waits, "a control that never paired"),
            (False, one_round + settled, "a control whose hold was released by the paired caller"),
            (False, one_round + around(sig[:2] + sig[3:]), "a control that timed out with no unrelated "
                                                           "settlement"),
            (False, one_round + around(sig[:3] + [unrel.replace("n=1", "n=2")] + sig[3:]),
             "a control with two unrelated settlements"),
            (False, one_round + around(swap(sig, "tid=10012 found=", "tid=10014 found=")),
             "a control whose unrelated settlement is not the first's"),
            (False, one_round + around(swap(sig, "result=aborted", "result=released")),
             "a control that released the second"),
            (False, one_round + around(swap(sig, "result=timeout", "result=claim_not_held")),
             "a control that ended otherwise")):
        n += 1
        f, _ = grade(lines, 0, "ungated", None, "any", features=cf)
        got = [r for r, _ in f]
        assert ("SETTLE" in got and "CONTROL" not in got) if detected else ("CONTROL" in got), (why, f)
    # The witness image declares one round, every other image three: either mismatch is PARAMS.
    for lines, feats, why in ((good + settled, wf, "a witness image that ran three rounds"),
                              (one_round, "vfs-perf-witness", "an ordinary image that ran one round")):
        n += 1
        f, _ = grade(lines, 0, "ungated", None, "any", features=feats)
        assert "PARAMS" in [r for r, _ in f], (why, f)
    expect(False, good[:s] + ["PRINTK_RECORDS_LOST count=3"] + good[s:], "LOST", "lost records")
    expect(False, [x.replace("vfs_nr7=144 ", "vfs_nr7=143 ", 1) for x in good], "VFS",
           "a request without its client reply")
    # The trace-leak control: an image expected off whose VFS traces.
    expect(False, synthetic("on"), "TRACE", "trace on where off was expected", trace="off")
    leak = [x.replace("mode=off", "mode=on") for x in synthetic("off")]
    expect(False, leak, "TRACE", "a mode line that says on", trace="off")
    quiet = synthetic("off")
    p = next(i for i, x in enumerate(quiet) if "VP1_PHASE_END r=2 k=read n=3" in x)
    expect(False, quiet[:p] + ["USER_LOG tid=10002 msg=VFS_FORWARD_CALL op=12 target=/ram/"] + quiet[p:],
           "TRACE", "one per-request marker inside an off phase", trace="off")
    expect(False, [x.replace("vfs_nr15=0 ", "vfs_nr15=1 ", 1) for x in quiet], "TRACE",
           "one NR 15 call inside an off phase", trace="off")
    # An always-on recovery line inside an off phase is accounted (VFS counted it), from the
    # dispatcher or from a lane; a different one-line VFS output is not.
    q = next(i for i, x in enumerate(quiet) if "VP1_PHASE_END r=2 k=read n=3" in x)
    bumped = quiet[:q] + [quiet[q].replace("vfs_nr15=0 ", "vfs_nr15=1 ", 1)] + quiet[q + 1:]
    lane = ["USER_LOG tid=10002 msg=VFS_LANE_START lane=1 tid=10040 reply_ep=65543 instance=3"]
    for tid in ("10002", "10040"):
        rec = [f"USER_LOG tid={tid} msg=VFS_GRANT_RELEASE_RETRY settled=1 parked=0"]
        expect(True, lane + bumped[:q] + rec + bumped[q:], "TRACE",
               f"an accounted recovery line from tid {tid} inside an off phase", trace="off")
    expect(False, lane + bumped[:q] + ["USER_LOG tid=10002 msg=VFS_SRV_HEARTBEAT x=1"] + bumped[q:],
           "TRACE", "an unaccounted VFS line inside an off phase", trace="off")
    cut = "USER_LOG tid=1 msg=VS1_PROGRESS_T rep=0 part=1 x=" + "9" * 160
    expect(False, synthetic("off")[:5] + [cut[:PRB_MSG_MAX]] + synthetic("off")[5:], "TRUNCATED",
           "a witness line cut at the printk record size", trace="off")
    expect(False, synthetic("off"), "TRACE", "an off boot graded as ungated")
    f, _ = grade(synthetic("off"), 0, "off", 5)
    assert any(r == "TRACE" for r, _ in f), "an off binary with trace strings"
    f, _ = grade(synthetic("on"), 0, "on", 0)
    assert any(r == "TRACE" for r, _ in f), "an on binary without trace strings"
    f, _ = grade(synthetic("off"), 0, "off", 0)
    assert not f, f
    n += 3
    bo = next(i for i, x in enumerate(good) if "VP1_BLOCK_T rep=1" in x)
    swapped = [re.sub(r"b_issue=(\d+)", lambda m: f"b_issue={int(m.group(1)) + 10**6}", x) if i == bo else x
               for i, x in enumerate(good)]
    expect(False, swapped, "BLOCK", "B issued after the release")
    expect(False, [x.replace("b_status=0", "b_status=5", 1) for x in good], "BLOCK", "B failed")
    # B not blocked is a result, not a failure.
    unblocked = [re.sub(r"b_done=(\d+)", lambda m: f"b_done={int(m.group(1)) - 700}", x) for x in good]
    f, o = grade(unblocked, 0, "ungated")
    assert not f and all(b["b_after_release"] == 0 for b in o["blocks"]), f
    n += 1
    # Blank lines from the CR normalization are not console lines.
    _, o1 = grade(synthetic("off"), 0, "off")
    blanked = [y for x in synthetic("off") for y in ((x, "") if "VFS_RECV" not in x else (x,))]
    _, o2 = grade(blanked, 0, "off")
    assert [p["console_lines"] for p in o1["phases"]] == [p["console_lines"] for p in o2["phases"]]
    n += 1
    # VFS-SESSION1: the console mode, proven like the trace mode.
    for cm in ("verbose", "quiet"):
        expect(True, synthetic("off", console=cm), None, f"a good {cm} boot", trace="off", console=cm)
    # The console-leak control: a verbose image graded as quiet.
    expect(False, synthetic("off", console="verbose"), "CONSOLE", "verbose where quiet was expected",
           trace="off", console="quiet")
    expect(False, synthetic("off", console="quiet"), "CONSOLE", "quiet where verbose was expected",
           trace="off", console="verbose")
    expect(False, synthetic("off"), "CONSOLE", "no mode line where quiet was expected", trace="off",
           console="quiet")
    q = synthetic("off", console="quiet")
    expect(False, [x for x in q if "KCONSOLE_QUIET" not in x], "CONSOLE",
           "a quiet boot without its suppression counts", trace="off", console="quiet")
    frozen = [re.sub(r"suppressed=\d+", "suppressed=7", x) for x in q]
    expect(False, frozen, "CONSOLE", "a quiet phase in which nothing was suppressed", trace="off",
           console="quiet")
    oc = next(i for i, x in enumerate(good) if "VP1_S r=1 ph=3 k=close c=1 i=60 " in x)
    expect(False, good[:oc] + good[oc + 1:], "SAMPLES", "a lost CLOSE sample line")
    expect(False, [x.replace("requests=288", "requests=287", 1) for x in good], "COUNTS",
           "an OPEN phase short of a CLOSE")
    expect(False, [x.replace(f"kinds={KINDS_DECLARED}", "kinds=statx,read") for x in good], "PARAMS",
           "PERF1's kinds only")
    # VFS-SESSION1: cross-mount progress.
    def pexpect(ok, lines, rule, why, progress):
        nonlocal n
        n += 1
        f, _ = grade(lines, 0, "off", None, "any", progress)
        got = [r for r, _ in f]
        if ok and f:
            raise AssertionError(f"{why}: unexpected failures {f}")
        if not ok and rule not in got:
            raise AssertionError(f"{why}: expected {rule}, got {f}")
        return got
    lanes = synthetic("off", progress="lanes")
    pexpect(True, lanes, None, "a good lanes boot", "lanes")
    pexpect(True, synthetic("off"), None, "a boot from before the witness, not graded on it", "none")
    pexpect(False, synthetic("off"), "PROGRESS_FORM", "no witness where one was expected", "lanes")
    # The sync-router control fails PROGRESS, and only for B waiting (its runs are well-formed).
    got = pexpect(False, synthetic("off", progress="sync"), "PROGRESS", "the synchronous router", "sync")
    assert set(got) == {"PROGRESS"}, got
    # ... also when init's own seal failed on exactly those checks.
    sealed = [x.replace("VP1_SEAL result=ok fails=0", "VP1_SEAL result=fail fails=6") for x in synthetic("off", progress="sync")]
    sealed.insert(-1, "USER_LOG tid=1 msg=VP1_CHECK name=progress_b ok=0")
    sealed.insert(-1, "USER_LOG tid=1 msg=VP1_CHECK name=full_b ok=0")
    got = pexpect(False, sealed, "PROGRESS", "the control's seal", "sync")
    assert set(got) == {"PROGRESS"}, got
    # As measured live: B's STATX still outstanding at the watchdog (status unset), A's full-queue
    # request missing its window, init's seal failing on full_a too, and only X's reply abandoned
    # in the exit round (Y's call never left VFS's queue). Still PROGRESS, and only PROGRESS.
    live = [x.replace("statx_status=0 open_status=0 open_fd=3 b_openat_delta=0",
                      "statx_status=18446744073709551615 open_status=0 open_fd=3 b_openat_delta=0", 1)
            .replace("watchdog=1 a_status=0", "watchdog=1 a_status=18446744073709551615")
            for x in sealed]
    live = [x.replace("VP1_CHECK name=full_b ok=0", "VP1_CHECK name=full_b ok=0") for x in live]
    k = next(i for i, x in enumerate(live) if "VP1_SEAL" in x)
    live = live[:k] + ["USER_LOG tid=1 msg=VP1_CHECK name=full_a ok=0"] + live[k:]
    got = pexpect(False, live, "PROGRESS", "the control as measured", "sync")
    assert set(got) == {"PROGRESS"}, got
    # ...but under lanes, A's own request missing its window is a broken seal.
    assert "SEAL" in pexpect(False, live, "SEAL", "full_a under lanes", "lanes")
    sealed.insert(-1, "USER_LOG tid=1 msg=VP1_CHECK name=recovery_a_ok ok=0")
    pexpect(False, sealed, "SEAL", "a seal that failed on more than progress", "sync")
    got = pexpect(False, synthetic("off", progress="sync"), "PROGRESS", "the synchronous router graded as lanes", "lanes")
    pexpect(False, [x.replace("b_openat_delta=1", "b_openat_delta=0", 1) for x in lanes], "PROGRESS",
            "an OPEN that never reached B's backend", "lanes")
    pexpect(False, [x.replace("vfs_in_send=1 ", "vfs_in_send=0 ", 1) for x in lanes], "PROGRESS",
            "no VFS sender parked on the full queue", "lanes")
    pexpect(False, [x.replace("full=1 ", "full=0 ", 1) for x in lanes], "PROGRESS_FORM",
            "a queue never proven full", "lanes")
    pexpect(False, [x.replace("mode=held sent=1 issue", "mode=held sent=1 issue", 1).replace(
        "lat=100 status=0", "lat=100 status=5", 1) if "VS1_RECOVERY rep=1 mode=held" in x else x for x in lanes],
            "PROGRESS_FORM", "a failed recovery", "lanes")
    # F16: one leaked slot; a freed count short of the abandoned replies; the wrong admission.
    i = max(k for k, x in enumerate(lanes) if "VS1_LEDGER_CNODE pid=10002" in x)
    pexpect(False, lanes[:i] + [lanes[i].replace("occupied=30", "occupied=32")] + lanes[i + 1:], "F16",
            "VFS's CNode grew across the exit round", "lanes")
    leak = []
    for x in lanes:
        m = re.search(r"dead_reply_slots_reclaimed=(\d+)", x)
        leak.append(x.replace(m.group(0), "dead_reply_slots_reclaimed=0") if m else x)
    pexpect(False, leak, "F16", "no dead slot freed", "lanes")
    pexpect(False, [x.replace("busy=2 ", "busy=0 ") for x in lanes], "F16", "admission arithmetic", "lanes")
    # A parked grant release accounts for exactly its own slot: one extra slot with one parked
    # passes (at the exit round's first checkpoint, as measured), two extra with one parked do not.
    j = next(k for k, x in enumerate(lanes) if "VS1_CHECKPOINT tag=abandon_exit_before" in x)
    v = max(k for k in range(j) if "VS1_LEDGER_CNODE pid=10002" in lanes[k])
    for extra, ok in ((31, True), (32, False)):
        got = list(lanes)
        got[v] = got[v].replace("occupied=30", f"occupied={extra}")
        got[j] = got[j].replace("vfs_parked=0", "vfs_parked=1")
        pexpect(ok, got, "F16", f"VFS at base+{extra - 30} with one parked grant release", "lanes")
    pexpect(False, [x.replace(" vfs_parked=0", "") for x in lanes], "F16", "a checkpoint without vfs_parked", "lanes")
    # VFS-SESSION1 (3/3): the delegated-session rules.
    def dexpect(ok, lines, rule, why):
        nonlocal n
        n += 1
        f, _ = grade(lines, 0, "off", None, "any", "lanes", "on")
        got = [r for r, _ in f]
        if ok and f:
            raise AssertionError(f"{why}: unexpected failures {f}")
        if not ok and rule not in got:
            raise AssertionError(f"{why}: expected {rule}, got {f}")
        return got
    k = next(i for i, x in enumerate(lanes) if "VP1_SEAL" in x)
    with_d = lambda d: lanes[:k] + d + lanes[k:]
    good = direct_lines()
    dexpect(True, with_d(good), None, "a good direct witness")
    dexpect(False, lanes, "DIRECT", "the direct witness missing")
    sub = lambda a, b_, once=True: [x.replace(a, b_, 1) if a in x else x for x in good]
    dexpect(False, with_d(sub("vfs_d_req=0", "vfs_d_req=1")), "DIRECT", "VFS took a request (the relay control)")
    dexpect(False, with_d(sub("tag=rd_inline st=0 n=64 ok=1", "tag=rd_inline st=0 n=64 ok=0")), "DIRECT",
            "a wrong byte (the wrong-bytes control)")
    dexpect(False, with_d(sub("tag=rd_reg st=0 n=4000 ok=1 req=1 pay=0 copy=0 maps=0",
                               "tag=rd_reg st=0 n=4000 ok=1 req=1 pay=0 copy=0 maps=1")), "DIRECT",
            "a mapping syscall in a steady-state registered transfer")
    dexpect(False, with_d(sub("tag=rd_reg st=0 n=4000 ok=1 req=1 pay=0", "tag=rd_reg st=0 n=4000 ok=1 req=1 pay=4000")),
            "DIRECT", "file bytes in a registered transfer's IPC")
    dexpect(False, with_d(sub("d_maps_steady=0", "d_maps_steady=1")), "DIRECT", "the backend mapped in steady state")
    dexpect(False, with_d(sub("tag=cur_100 st=0 n=100 ok=1 req=1 pay=100 copy=100 maps=0 lat=100 at=100",
                               "tag=cur_100 st=0 n=100 ok=1 req=1 pay=100 copy=100 maps=0 lat=100 at=0")),
            "D_SEMANTICS", "a cursor that did not advance")
    dexpect(False, with_d(sub("tag=stale_reg st=65540 as_expected=1", "tag=stale_reg st=0 as_expected=0")),
            "D_FAILURES", "a retired registration served (the no-generation control)")
    dexpect(False, with_d(sub("d_opened=1 d_closed=1", "d_opened=1 d_closed=0")), "D_FAILURES",
            "a failed OPEN handoff left the backend session")
    dexpect(False, with_d(sub("d_released_windows=1", "d_released_windows=0")), "D_FAILURES",
            "an exited owner's window kept")
    dexpect(False, with_d([x for x in good if "VS1_D_SWEEP m=4 z=8192" not in x]), "SWEEP", "a missing sweep cell")
    dexpect(False, with_d(sub("VS1_D_SWEEP m=3 z=4096 ok=32 bad=0 errs=0 bytes=131072 t0",
                               "VS1_D_SWEEP m=3 z=4096 ok=31 bad=1 errs=0 bytes=131072 t0")), "SWEEP", "a bad sweep op")
    # init's seal failing on direct checks alone is the direct rules' finding, never SEAL; a direct
    # check failing while every line looks right is still reported (DIRECT).
    sealed_d = [x.replace("VP1_SEAL result=ok fails=0", "VP1_SEAL result=fail fails=1") for x in with_d(
        sub("vfs_d_req=0", "vfs_d_req=1"))]
    sealed_d.insert(-1, "USER_LOG tid=1 msg=VP1_CHECK name=d_no_vfs ok=0")
    assert "SEAL" not in dexpect(False, sealed_d, "DIRECT", "a seal failed on d_no_vfs")
    quiet_fail = [x.replace("VP1_SEAL result=ok fails=0", "VP1_SEAL result=fail fails=1") for x in with_d(good)]
    quiet_fail.insert(-1, "USER_LOG tid=1 msg=VP1_CHECK name=d_rereg ok=0")
    assert set(dexpect(False, quiet_fail, "DIRECT", "a direct check without a failing line")) == {"DIRECT"}
    # Under VFS-PERF1's wrong-bytes control the relay sweep's bad reads are BYTES, not SWEEP; without
    # that control they are SWEEP.
    corrupt = sub("VS1_D_SWEEP m=1 z=512 ok=32 bad=0", "VS1_D_SWEEP m=1 z=512 ok=30 bad=2")
    f, _ = grade(with_d(corrupt), 0, "off", None, "any", "lanes", "on", "vfs-perf-witness,vfs-perf-nc-wrong-bytes")
    assert {r for r, _ in f} == {"BYTES"}, f
    # REFUSED: VFS's late replies to the abandoned callers, refused WrongObject, exactly one per
    # abandoned caller under lanes; any other failed reply fails it on every profile.
    lanes_ok = synthetic("off", progress="lanes")
    f, out_r = grade(lanes_ok, 0, "off", None, "any", "lanes")
    assert not f and out_r["refused"] == dict(settled=17, refused=17, abandoned=17, session_fail=2,
                                              identity_mismatch=1), (f, out_r.get("refused"))
    n += 1
    one_less = list(lanes_ok)
    del one_less[max(i for i, x in enumerate(one_less) if "VFS_CLIENT_REPLY_REFUSED" in x)]
    f, _ = grade(one_less, 0, "off", None, "any", "lanes")
    assert {r for r, _ in f} == {"REFUSED"}, f
    n += 1
    for stray in ("USER_LOG tid=10002 msg=USER_RT_REPLY_SETTLED attempts=1 ok=0 err=Some(InvalidCapability)",
                  "USER_LOG tid=10008 msg=USER_RT_REPLY_SETTLED attempts=1 ok=0 err=Some(WrongObject)",
                  "USER_LOG tid=10006 msg=VFS_CLIENT_REPLY_REFUSED reply_cap=1 err=WrongObject"):
        f, _ = grade(lanes_ok + [stray], 0, "off", None, "any", "lanes")
        assert "REFUSED" in {r for r, _ in f}, (stray, f)
        n += 1
    # The exit round's caller-session failures and identity refusals: VFS's, inside the window, counted.
    sf = [i for i, x in enumerate(lanes_ok) if "VFS_CALLER_SESSION_FAIL" in x]
    f, _ = grade([x for i, x in enumerate(lanes_ok) if i not in sf], 0, "off", None, "any", "lanes")
    assert not f, f  # timing: the callers may exit after VFS's lookups
    n += 1
    f, _ = grade(lanes_ok[:sf[0]] + [lanes_ok[sf[0]]] * 3 + lanes_ok[sf[0] + 1:], 0, "off", None, "any", "lanes")
    assert {r for r, _ in f} == {"REFUSED"}, f
    n += 1
    moved = list(lanes_ok)
    line = moved.pop(sf[0])
    moved.insert(next(i for i, x in enumerate(moved) if "VS1_ABANDON_BEGIN" in x), line)
    f, _ = grade(moved, 0, "off", None, "any", "lanes")
    assert {r for r, _ in f} == {"REFUSED"}, f
    n += 1
    mi = next(i for i, x in enumerate(lanes_ok) if "terminal=IdentityMismatch" in x)
    f, _ = grade(lanes_ok[:mi] + [lanes_ok[mi]] * 3 + lanes_ok[mi + 1:], 0, "off", None, "any", "lanes")
    assert {r for r, _ in f} == {"REFUSED"}, f
    n += 1
    f, _ = grade([x.replace("replier_tid=10002 terminal=IdentityMismatch", "replier_tid=10006 terminal=IdentityMismatch")
                  for x in lanes_ok], 0, "off", None, "any", "lanes")
    assert {r for r, _ in f} == {"REFUSED"}, f
    n += 1
    # PM_LATE: the shared cases, on this grader's lanes boot (the counts above stay exact).
    for why, (extra, want_ok) in _pm_late_reply().variants().items():
        f, out_p = grade(lanes_ok[:1] + extra + lanes_ok[1:], 0, "off", None, "any", "lanes")
        assert (not f) == want_ok and (want_ok or {"PM_LATE", "REFUSED"} <= {r for r, _ in f}), (why, f)
        assert not want_ok or out_p["refused"] == out_r["refused"], (why, out_p.get("refused"))
        n += 1
    # Not graded under the synchronous-router control (quiet image; backends' replies refused too).
    sync_extra = synthetic("off", progress="sync") + [
        "USER_LOG tid=10006 msg=USER_RT_REPLY_SETTLED attempts=1 ok=0 err=Some(WrongObject)"]
    f, _ = grade(sync_extra, 0, "off", None, "any", "sync")
    assert "REFUSED" not in {r for r, _ in f}, f
    n += 1
    # The synchronous-router control: VFS is blocked behind held A, so A's recovery inside the
    # direct window, VFS's counter queries and the OPEN-through-VFS handoff cannot happen there
    # (nothing reaches the backend, nothing leaks). Only PROGRESS fails; graded as lanes, the same
    # lines fail DIRECT and D_FAILURES.
    sync = synthetic("off", progress="sync")
    ks = next(i for i, x in enumerate(sync) if "VP1_SEAL" in x)
    blocked = [x.replace("a_ok=1", "a_ok=0").replace("vfs_d_req=0", "vfs_d_req=9")
                .replace("d_opened=1 d_closed=1", "d_opened=0 d_closed=0") for x in good]
    sync_d = sync[:ks] + blocked + sync[ks:]
    sync_d = [x.replace("VP1_SEAL result=ok fails=0", "VP1_SEAL result=fail fails=5") for x in sync_d]
    for name in ("progress_b", "full_b", "d_held", "d_no_vfs", "d_handoff"):
        sync_d.insert(-1, f"USER_LOG tid=1 msg=VP1_CHECK name={name} ok=0")
    f, _ = grade(sync_d, 0, "off", None, "any", "sync", "on")
    assert {r for r, _ in f} == {"PROGRESS"}, f
    n += 1
    f, _ = grade(sync_d, 0, "off", None, "any", "lanes", "on")
    assert {"DIRECT", "D_FAILURES"} <= {r for r, _ in f}, f
    n += 1
    # ... but a leaked session, or a byte through VFS in the direct I/O itself, still fails there.
    leak = [x.replace("live_before=1 live_after=1", "live_before=1 live_after=2") if "VS1_D_HANDOFF" in x else x
            for x in sync_d]
    assert leak != sync_d
    f, _ = grade(leak, 0, "off", None, "any", "sync", "on")
    assert "D_FAILURES" in {r for r, _ in f}, f
    n += 1
    first_op = next(i for i, x in enumerate(sync_d) if "VS1_D_OP " in x)
    relayed = list(sync_d)
    relayed[first_op] = relayed[first_op].replace(" req=1 ", " req=2 ")
    assert relayed[first_op] != sync_d[first_op]
    f, _ = grade(relayed, 0, "off", None, "any", "sync", "on")
    assert "DIRECT" in {r for r, _ in f}, f
    n += 1
    n += 1
    dexpect(False, with_d(corrupt), "SWEEP", "bad relayed reads without the control")
    other = [x.replace("VP1_SEAL result=ok fails=0", "VP1_SEAL result=fail fails=1") for x in with_d(good)]
    other.insert(-1, "USER_LOG tid=1 msg=VP1_CHECK name=client_ready ok=0")
    dexpect(False, other, "SEAL", "a non-direct check")
    print(f"grade-vfs-perf self-test ok ({n} cases)")


def main(argv):
    ap = argparse.ArgumentParser()
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("--arch")
    ap.add_argument("--smp")
    ap.add_argument("--core-rc", type=int)
    ap.add_argument("--trace-expect", choices=("on", "off", "ungated"), default="ungated")
    ap.add_argument("--console-expect", choices=("verbose", "quiet", "any"), default="any")
    ap.add_argument("--progress-expect", choices=("lanes", "sync", "none"), default="none")
    ap.add_argument("--direct-expect", choices=("on", "none"), default="none")
    ap.add_argument("--ipc-seal", choices=("require", "observe"), default="observe")
    ap.add_argument("--features", default="")
    ap.add_argument("--binary-trace-strings", type=int)
    ap.add_argument("--samples-out")
    ap.add_argument("log", nargs="?")
    a = ap.parse_args(argv)
    if a.self_test:
        self_test()
        return 0
    fails, out = grade(load(a.log), a.core_rc, a.trace_expect, a.binary_trace_strings, a.console_expect,
                       a.progress_expect, a.direct_expect, a.features, a.ipc_seal)
    rows = summarize(out)
    report(rows, out)
    if a.samples_out:
        with open(a.samples_out, "w") as fh:
            json.dump(dict(arch=a.arch, smp=a.smp, features=a.features, trace_expect=a.trace_expect,
                           console_expect=a.console_expect,
                           workload=WORKLOAD, summary=rows, **out), fh)
    for rule, why in fails:
        print(f"[fail] {rule}: {why}")
    print(f"VFS_PERF_GRADE arch={a.arch} smp={a.smp} trace={out['trace_mode']} console={out['console_mode']} "
          f"ipc_seal={out['ipc_seal']} "
          f"result={'fail' if fails else 'ok'} failures={len(fails)}")
    return 1 if fails else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
