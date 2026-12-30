#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""The qualification verdict. usage: verdict.py QROOT_OUT CANDIDATE
Reads what the runners wrote; prints one line per expectation and `VERDICT result=…`. A missing file
is a failure. The expectations are the ones of PREDECLARATION.md."""
import glob, gzip, os, re, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import lines
O, CAND = sys.argv[1:3]
bad = 0
def read(p):
    p = os.path.join(O, p)
    for q, f in ((p, open), (p + ".gz", gzip.open)):
        try: return f(q, "rt", errors="replace").read()
        except OSError: pass
    return ""
def say(name, ok, note=""):
    global bad
    bad += not ok
    print(f"{'ok  ' if ok else 'FAIL'} {name} {note}".rstrip())
STEPS = {"x86_64": ("build-default", "core-smp1", "optional-fs", "vm-shared2", "vm-shared2-smp3", "vm-copyout3", "queued-cap", "park", "lease1", "ring-quiet", "sched-time", "storage", "displace1", "reply-timeout", "server-dies", "settle", "live-control"),
         "aarch64": ("build-default", "optional-fs", "vm-shared2", "vm-copyout3", "queued-cap", "park", "ring-quiet", "sched-time", "displace1", "reply-timeout", "server-dies", "settle"),
         "riscv64": ("build-default", "vm-shared2", "vm-copyout3", "queued-cap", "park", "d2-settle", "ring-quiet", "sched-time", "displace1", "reply-timeout", "server-dies", "settle", "live-control")}
for n, end in (("repeat", "ARCH_DONE arch=aarch64 dirty=0"), ("saturation", "DONE dirty=1")):   # PREDECLARATION-2 and -3
    t = read(f"summary-{n}.txt")
    say(f"{n} source", f"head={CAND} dirty=" + ("0" if n == "repeat" else "1") in t and end in t)
say("repeated boot lost no log record", "\nRECORDS_LOST 0\n" in read("summary-repeat.txt") and "PRINTK_RECORDS_LOST" not in read("aarch64/vm-shared2/boot.log"))
FORK1 = "VR1_LIFE case=forkwin st=0 forked=1 pre=1 w=393216 file=0 r=393216 dest=1 cw=393216 cursor=1"
FORK2 = "VF1_FORKWIN ring=327684 pool=393217 lease=327684 fresh=1 fresh_ring=1 cleanup=127 d_created=1 d_accepted=1 d_refused_owner=0"
for a, steps in STEPS.items():
    s = ""
    for part in ("boots", "settle"):
        t = read(f"summary-{a}-{part}.txt"); s += t
        m = re.search(r"SOURCE arch=\S+ head=(\w+) dirty=(\d+)", t)
        say(f"{a} {part} source", bool(m) and m[1] == CAND and m[2] == "0" and f"ARCH_DONE arch={a} dirty=0" in t)
    one = a == "x86_64" and len(re.findall(r"STEP arch=x86_64 name=sched-time rc=0 .* killed_for_memory=1 LINES failures=0 ", s)) == 1 and \
        re.fullmatch(r"\[.* 06:55:24 2026\] Memory cgroup out of memory: Killed process 31486 \(python3\) .*\n", read("kills.txt")) is not None   # PREDECLARATION-5
    say(f"{a} nothing killed for memory", len(re.findall(r" killed_for_memory=0 ", s)) + one == len(steps), "one, my own collector, not of a step" if one else "")
    got = re.findall(r"STEP arch=\S+ name=(\S+) rc=(\d+)", s)
    for n in steps:
        say(f"{a} {n}", got.count((n, "0")) == 1 and [x[0] for x in got].count(n) == 1)
    say(f"{a} no other step", len(got) == len(steps))
    g = read(f"{a}/vm-shared2/grade.txt")
    say(f"{a} L1-L9, TEARDOWN and CLOCK grade", g.count("VM_SHARED2_GRADE") == 1 and f"arch={a} smp=2 result=ok rules_failed=none" in g and "[fail]" not in g)
    b = read(f"{a}/vm-shared2/boot.log")
    say(f"{a} nine cases", re.findall(r"VS2_CASE case=(L\d) ok=1", b).__len__() == 9 and "VS2_DONE ok=1 failed=0" in b)
    r = read(f"{a}/ring-quiet/boot.log").replace("\r", "")
    say(f"{a} FORKWIN lines", r.count(FORK1) == 1 and r.count(FORK2) == 1)
PROOF = r"^TEARDOWN_PROOF cnode=(\d+) references=(\d+) distinct=(\d+) past_cutoff=(\d+) past_cutoff_gone=(\d+) excluded_past_cutoff=(\d+) example=\S+ returned=(\d+)"
for a in STEPS:   # two rounds of V and L8's Q, each over the old limit, each returned in full
    p = [tuple(map(int, x)) for x in re.findall(PROOF, read(f"{a}/vm-shared2/grade.txt"), re.M)]
    ok = len(p) == 3 and all(refs == back and distinct > 32 and past == distinct - 32 for _, refs, distinct, past, _, _, back in p)
    ok = ok and all(x[4] >= 35 and x[5] == 12 for x in p[:2]) and p[2][5] == 2
    say(f"{a} over the old limit", ok, "references/distinct/past/gone " + " ".join("/".join(map(str, x[1:5])) for x in p))
    say(f"{a} no refused debit", "REAP_GRANT_REFS_REFUSED" not in read(f"{a}/vm-shared2/boot.log"))
for a in STEPS:   # VM-COPYOUT1, read again without the grader: seven attempts, both error lanes, no refusal
    b = read(f"{a}/vm-shared2/boot.log").replace("\r", "")
    t = re.findall(r"^VS2_CLOCK tid=(\d+) cpu=(\d) .*ptr=(\S+) hold=(\d+) .*result=(\w+)$", b, re.M)
    c = re.findall(r"VS2_CLOCK_CALL label=(\w+) .* ret0=(\d+) err=(\d+) ", b)
    h = re.findall(r"^VS2_CLOCK_HOLD .*phase=(\w+) cpu=0 .*end=observed sibling_cpu=1$", b, re.M)
    ok = len(t) == 7 and all(x[4] == "ok" for x in t) and [x[0] for x in c] == "one mixed child sibling child sibling child".split()
    ok = ok and all(x[1:] == ("0", "0") for x in c) and h == ["BeforeClone", "Protected"]
    ok = ok and [x[1] for x in t if x[3] != "0"] == ["1", "1"] and "VS2_CLOCK_REFUSED" not in b and "VS2_CLOCK_FAIL" not in b
    say(f"{a} NR 18 on the first attempt", ok and "VS2_CASE case=CLOCK ok=1" in b, f"attempts={len(t)}")
say("x86_64 smp3 grade", "arch=x86_64 smp=3 result=ok rules_failed=none" in read("x86_64/vm-shared2-smp3/grade.txt"))
WANT = {"store": "refused=1 lost=-1 kept=-1 child_saw=-1 child_kept=-1 reaped=1 ok=1"}
for a, run, labels in [(a, "vm-shared2", ["store", "early", "late"]) for a in STEPS] + [("x86_64", "vm-shared2-smp3", ["store", "early", "late", "race"])]:
    # VM-COW-ORDER1, read again without the grader.
    b = read(f"{a}/{run}/boot.log").replace("\r", "")
    c = re.findall(r"VS2_ORDER_CASE label=(\w+) child=(\d+) ready=1 " + WANT["store"], b)
    h = re.findall(r"^VS2_ORDER_HOLD .*phase=(\w+) cpu=0 parent=1 .*end=observed sibling_cpu=1$", b, re.M)
    f = re.findall(r"^VS2_FENCED tid=\d+ cpu=(\d) va=(\S+) hold=[1-9]\d* pending=1$", b, re.M)
    want = [] if a == "aarch64" else [("1", "0x3a681000")] + [("1", "0x3a680000"), ("2", "0x3a680000")] * ("race" in labels)
    say(f"{a} {run} ORDER", [x[0] for x in c] == labels and f == want
        and h == ["Protected", "Protected", "AfterClone", "Protected"][:len(labels)], f"cases={len(c)} asked_before_copy={len(f)}")
b = read("x86_64/vm-shared2-smp3/boot.log").replace("\r", "")
say("x86_64 smp3 the third thread's store faulted while the copy was in hand",
    re.search(r"^VS2_STORE_FAULT tid=\d+ cpu=2 asid=1 va=0x3a680000 hold=[1-9]\d* outcome=committed$(?:\n.*)*?\nVS2_IN_HAND tid=\d+ cpu=1 va=0x3a680000 .*stored_cpu=2$", b, re.M) is not None)
for a, run in [(a, "vm-shared2") for a in STEPS] + [("x86_64", "vm-shared2-smp3")]:
    # VM-COPYOUT2, read again without the grader: sixteen receives, each the only attempt of its caller.
    b = read(f"{a}/{run}/boot.log").replace("\r", "")
    t = re.findall(r"VS2_RECV tid=(\d+) cpu=(\d) .* nr=(\d) .*hold=(\d+) result=(\w+) err=(\d+)$", b, re.M)
    c = re.findall(r"VS2_RECV_CALL label=(\w+) who=(\w+) .* err=(\d+) payload=(\d) meta=(\w+) around=(-?\d+)", b)
    rows = [("plain", 2, 0), ("v2", 2, 1), ("poll", 5, 0), ("poll_v2", 5, 1), ("timed", 5, 0), ("timed_v2", 5, 1), ("first", 2, 1), ("during", 5, 1)]
    want = [(l, w, "0", m, "written" if v2 else "before", "-1") for l, _, v2 in rows for w, m in ((("sibling" if l in ("first", "during") else "init"), "1"), ("child", "2"))]
    ok = c == want and [(x[2], x[4], x[5]) for x in t] == [(str(nr), "ok", "0") for _, nr, _ in rows for _ in "12"]
    ok = ok and [x[1] for x in t if x[3] != "0"] == ["1", "1"]
    p = re.findall(r"^VS2_RECV_COPY tid=(\d+) .*outcome=(\w+) old_pa=(\S+) new_pa=(\S+)$", b, re.M)
    ok = ok and len(p) == 30 and all(x[1] == "committed" and x[2] != x[3] for x in p)
    ok = ok and re.findall(r"^VS2_RECV_HOLD .*phase=(\w+) cpu=0 .*end=observed sibling_cpu=1$", b, re.M) == ["BeforeClone", "Protected"]
    e = re.findall(r"VS2_RECV_CASE label=(\w+) .*view=(\w+) child_around=-1 child_ok=1 still=1 empty=1 reaped=1 ok=1", b)
    ok = ok and e == [(l, "message" if l == "first" else "before") for l, _, _ in rows]
    ok = ok and "VS2_CASE case=RECV ok=1" in b and "IPC_RECV_USER_COMMIT_REFUSED" not in b and "IPC_RECV_QUEUED_TAKE_ROLLED_BACK" not in b
    say(f"{a} {run} RECV on the first attempt", ok, f"receives={len(t)} private_copies={len(p)}")
    k = read(f"{a}/{run}/core-smoke.log")
    say(f"{a} {run} D2 and direct seal", "D2_PUBLISH_RACE_CHECK verdict=ok" in k and "defects=0 unverified=0 lost_records=0" in k and b.count("IPC_DIRECT_SEAL_SUMMARY v=1 result=ok why=000") == b.count("IPC_DIRECT_SEAL_SUMMARY") >= 1)
for a in STEPS:   # VM-COPYOUT3 and 3A, read again without the grader: nine sleeping receives, each ended as its row says
    b = read(f"{a}/vm-copyout3/boot.log").replace("\r", "")
    g = read(f"{a}/vm-copyout3/grade.txt")
    say(f"{a} parked grade", g.count("VM_COPYOUT3_GRADE") == 1 and f"arch={a} smp=2 result=ok rules_failed=none" in g and "[fail]" not in g)
    rows = "writable plain grant timed legacy again call reply full".split()
    done = re.findall(r"VS2_PARK_CASE label=(\w+) child=(\d+) ready=1 sent=1 mine=1 granted=1 around=-1 child_kept=-1 empty=1 reaped=1 ok=1$", b, re.M)
    ok = [x[0] for x in done] == rows and "VS2_PARK_END good=9 released=1" in b
    asleep = [(m.start(), *m.groups()) for m in re.finditer(r"^VS2_ASLEEP tag=(\d) tid=(\d+) asid=\d+ wait_gen=(\d+) seen_by_cpu=(\d) at_ns=(\d+) pages=(\d/\d)/\w+,(\d/\d)/\w+$", b, re.M)]
    stored = [(m.start(), *m.groups()) for m in re.finditer(r"^VS2_PARK_STORED by=(\d+) cpu=(\d) tid=(\d+) asid=\d+ wait_gen=(\d+) ", b, re.M)]
    copies = re.findall(r"^VS2_PARK_COPY tid=(\d+) cpu=(\d) .* outcome=committed old_pa=(\S+) new_pa=(\S+)$", b, re.M)
    calls = re.findall(r"VS2_PARK_CALL label=(\w+) who=\w+ turn=(\d) .* ret=(\S+) err=(\d+) memory=(\d) around=(-?\d+)", b)
    ok = ok and [x[1] for x in asleep] == ["1", "2"] * 9 and len(stored) == 7 and len(copies) == 12 and all(x[2] != x[3] for x in copies)
    ok = ok and all(asleep[2 * n][2:4] == asleep[2 * n + 1][2:4] for n in range(9)) and len({x[2:4] for x in asleep}) == 9
    for n, st in zip([0, 1, 2, 3, 4, 6, 7], stored):   # the wait seen asleep after the fork is the wait delivered to, by another thread
        ok = ok and st[3:5] == asleep[2 * n + 1][2:4] and st[1] != st[3] and asleep[2 * n + 1][0] < st[0] < asleep[2 * n + 2][0]
    ok = ok and [(c[0], c[1]) for c in calls] == [(x, "1") for x in rows[:6]] + [("again", "2")] + [(x, "1") for x in rows[6:]] + [("full", "2")]
    # AArch64 and RISC-V carry the error of a call that is told to receive again in ret0, x86_64 in its own lane.
    told = [c for c in calls if c[:2] in (("again", "1"), ("full", "1"))]
    ok = ok and len(told) == 2 and all(c[4] == "0" and (c[3] == "7" or c[2].startswith("7/")) for c in told) and all(c[4:] == ("1", "-1") and c[3] == "0" for c in calls if c not in told)
    ok = ok and "PAGE_FAULT_UNHANDLED" not in b.split("VS2_BEGIN", 1)[-1]
    say(f"{a} nine sleeping receives", ok, f"slept={len(asleep) // 2} stored={len(stored)} private_copies={len(copies)}")
    ok, seen = len(asleep) == 18, []
    for n in (5, 8) if ok else ():   # a queued message: refused or not, one wake, for this wait, after the message is on the queue
        tid, wait = asleep[2 * n + 1][2:4]; end = asleep[2 * n + 2][0] if n < 8 else b.index("VS2_PARK_END"); w = b[asleep[2 * n + 1][0]:end]
        wake = [(m.start(), m[1]) for m in re.finditer(rf"^SCHED_WAKE tid={tid} undelivered_recv_v2=1 endpoint=(\d+) wait_gen={wait}$", w, re.M)]
        no = [(m.start(), m[1]) for m in re.finditer(rf"^PARKED_DELIVERY_REFUSED cpu=0 waiter_tid={tid} endpoint=(\d+) wait_gen={wait} class=blocked_waiter_ordinary_cap why=NotReady\(CapabilityFull\)$", w, re.M)]
        ok = ok and len(wake) == 1 and len(no) == (n == 8) and all(x[0] < wake[0][0] and x[1] == wake[0][1] for x in no)
        ok = ok and len(re.findall(rf"^SCHED_WAKE tid={tid} undelivered_recv_v2=1 ", w, re.M)) == 1; seen.append(f"{tid}/{wait}")
    ok = ok and b.count("PARKED_DELIVERY_REFUSED") == 1 and len(re.findall(r"VS2_PARK_FULL label=full slots=\d+ fillers=\d+ told=1 room=1$", b, re.M)) == 1
    meta = re.findall(r"VS2_PARK_META label=full who=sibling turn=2 words=1/[0-9a-f]+/([0-9a-f]+)/", b)
    say(f"{a} queued beside a sleeper: one wake, for that wait", ok and len(meta) == 1 and int(meta[0], 16) > 0, " ".join(seen))
for a, c, line in (("x86_64", "not_ready_is_an_error", r"(?s)(?:VS2_PARK_CASE label=(?!full)\w+ [^\n]*ok=1\r?\n.*?){8}VS2_PARK_CASE label=full child=0 ready=0 sent=0 [^\n]*ok=0"), ("riscv64", "inferred_claim", r"VS2_PARK_CASE label=again child=\d+ ready=0 sent=1 .*empty=0 reaped=1 ok=0")):
    r = read(f"{a}/live-control/runner.txt")
    m = re.search(r"^LIVE_CONTROL patch=(\w+) arch=(\w+) smoke_rc=(\d+) :: .*result=fail rules_failed=(\S+)", r, re.M)
    say(f"{a} live control {c}", bool(m) and m[1] == c and m[2] == a and m[3] != "0" and "PARK" in m[4]
        and re.search(line, read(f"{a}/live-control/boot.log")) is not None, m[0][:200] if m else "")
for a in STEPS:   # the neighbours, by the line each ends with
    t = lambda n: [x for x in read(f"{a}/{n}/runner.txt").splitlines() if x.strip()][-1:] or [""]
    say(f"{a} reply deadline", t("reply-timeout")[0].endswith("result=ok"))
    say(f"{a} server death", "_SERVER_DIES_SEAL" in t("server-dies")[0] and f"sha={CAND} " in t("server-dies")[0] and t("server-dies")[0].endswith("result=ok"))
    say(f"{a} NR 6 settlement", t("settle")[0].endswith("profile=sync-settle result=ok"))
    say(f"{a} scheduler saturation", "result=ok" in t("sched-time")[0], t("sched-time")[0][:160])
    say(f"{a} competing receiver", all(x in t("displace1")[0] for x in ("rounds=16 ", "deliveries_r1=16 ", "wakes_r1=16 ", " result=ok")))
for a in STEPS:   # VM-COPYOUT2A: every request of the full-endpoint witness, read again without its grader
    b = read(f"{a}/park/boot.log").replace("\r", "")
    q = re.findall(r"IPC_RESIDUAL2_PARK_REQUEST n=(\d+) seq=(\d+) sender=1 reply_cap=(\d+) shared=(\d)", b)
    ok = [(int(n), int(s)) for n, s, _, _ in q] == [(n, n) for n in range(20)] and len({c for _, _, c, _ in q}) == 20 and [x[3] for x in q] == ["0"] * 12 + ["1"] + ["0"] * 7
    waits = len(re.findall(r"^IPCCALL_PARK_SPLIT_PUBLISHED tid=1 ", b, re.M))
    back = len(re.findall(r"^\w+_BLOCKED_SEND_COMPLETION_(?:CONSUMED|DELIVERED) tid=1 .*result=0", b, re.M))
    ok = ok and waits >= 8 and waits == back and "answered=20 refused_again=20" in b and "replies=20 empty=1 empty_again=1 wrong=0 result=1" in b
    g = read(f"{a}/park/grade.txt")
    ok = ok and g.count("IPC_RESIDUAL2_PARK_GRADE") == 1 and "received=20 answered=20 result=ok" in g and "[fail]" not in g and "phase=before_writeback" not in b
    say(f"{a} full endpoint: 20 requests, 20 answers", ok, f"waited={waits} resumed={back}")
say("park grader self-test", "SELF_TEST cases=132 failed=0" in read("guard-park-grader-self-test.txt"))
T = {}  # control: [(the named test, the assertion it has to fail)], from expected-failures.txt
for line in open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "expected-failures.txt")):
    c, t, msg = line.rstrip("\n").split("\t")
    T.setdefault(c, []).append((t, msg))
hs = read("hosted-controls/summary.txt")
WANTED = {"recv_copyout_tests": 92, "cow_order_tests": 15, "cow_lifetime_tests": 11, "clock_copyout_tests": 22, "direct_request_txn": 24, "direct_reply_txn": 30}
for n, (w, count) in enumerate(WANTED.items(), 1):
    l = read(f"hosted-controls/none.{n}.log")
    m = re.search(r"^test result: ok\. (\d+) passed; 0 failed; 0 ignored", l, re.M)
    if n > 4:   # PREDECLARATION-4: one thread
        l = read(f"hosted-single/none.{n - 4}.log"); m = re.search(r"^test result: ok\. (\d+) passed; 0 failed; 0 ignored", l, re.M)
    say(f"hosted unpatched {w}", bool(m) and l.endswith("RC=0\n") and int(m[1]) == count, m[0] if m else "")
rows = re.findall(r"^HOSTED control=(\w+) part=(\d) RC=(\d+) ", hs, re.M)
say("every control, once", sorted(rows) == sorted([("none", str(n), "101" if n == 6 else "0") for n in range(1, len(WANTED) + 1)] + [(c, str(n), "101") for c, t in T.items() for n in range(1, len(t) + 1)]) and hs.count("HOSTED_DONE") == 1)
for c, tests in T.items():
    for n, (t, msg) in enumerate(tests, 1):
        l = read(f"hosted-controls/{c}.{n}.log")
        m = re.search(r"---- \S*" + t + r" stdout ----\n(.*?)(?=\n---- |\nfailures:)", l, re.S)
        say(f"hosted {c}", bool(m) and msg in m[1], t)
for n, want in (("user-rt", 0), ("fs", 0), ("driver", 0), ("control-plane", 0), ("ipc-abi", 0)):
    s = read(f"suites/{n}.txt"); m = re.search(r"VERIFIED_TESTS .*selected=(\d+) passed=(\d+) .*failed=0 .*result=ok", s)
    say(f"suite {n}", bool(m) and int(m[1]) > 0 and m[1] == m[2], m[0][:140] if m else "")
gl = re.findall(r"^GUARD (\S+) rc=(\d+)$", read("guards.txt"), re.M)
say("guards", len({g for g, _ in gl}) == len(gl) == 11 and all(rc == "0" for _, rc in gl))
# What a boot printed about itself, whatever its exit status: tools/lines.py. A line that an accepted boot of the same step printed
# before (known-lines.tsv) passes; any other does not. A live control is meant to fail and is judged above.
known = {tuple(l.rstrip("\n").split("\t")) for l in open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "known-lines.tsv"))}
def said(a, step, d):
    try: f = [l for l in open(f"{d}/lines.txt").read().split("\n") if l]
    except OSError: return say(f"{a} {step} failure lines", False, "none collected")
    new = [l for l in f if (a, step, lines.normal(l)) not in known]
    say(f"{a} {step} failure lines", not new, f"{len(f)} printed, {len(new)} new" + (f", first: {new[0][:160]}" if new else ""))
def census(a, step, d):
    """The smoke's own result, the workload census of RISC-V, and the seal of the direct routes' registration."""
    k = read(f"{d}/core-smoke.log"); b = read(f"{d}/boot.log")
    if a == "riscv64":
        o = re.findall(r"^RISCV_WORKLOAD_OBLIGATIONS workload=\S+ result=(\w+) fails=(\d+)", k, re.M)
        say(f"{a} {step} census", o == [("ok", "0")], str(o))
    q = re.findall(r"^IPC_DIRECT_SEAL_SUMMARY v=1 result=(\w+) why=(\w+)", b.replace("\r", ""), re.M)
    say(f"{a} {step} registration", len(q) >= 1 and set(q) == {("ok", "000")}, f"{len(q)} seals")
# The image that booted is the image that was kept. Its names come from the boot's own ARTIFACT_BINDING line.
BUILD = {"x86_64": ("kernel_boot.elf", "kernel_boot.debug.elf"), "aarch64": ("yarm-aarch64.bin", "yarm-aarch64.elf"), "riscv64": ("yarm-riscv64.bin", "yarm-riscv64.elf")}
def images(a, step, d):
    try: got = [l.split(None, 1) for l in open(f"{d}/sha256.txt").read().splitlines()]
    except OSError: got = []
    have = {n.strip(): h for h, n in got}
    want = {}
    for l in lines.bindings(d):
        m = dict(x.split("=", 1) for x in l.split() if "=" in x)
        want[m.get("kernel", "?")] = m.get("kernel_sha256"); want[os.path.relpath(m["initramfs"], re.sub(r"/build-\w+/.*", "", m["initramfs"])) if m.get("initramfs", "").startswith("/") else m.get("initramfs", "?")] = m.get("initramfs_sha256")
    kernel = [k for k in want if os.path.basename(k) == BUILD[a][0]]
    ok = len(kernel) == 1 and len(want) == 2 and all(h and have.get(k) == h for k, h in want.items())
    if kernel:   # the image with symbols: on x86_64 the same file, elsewhere the ELF that the flat image is made of
        debug = os.path.join(os.path.dirname(kernel[0]), BUILD[a][1])
        ok = ok and debug in have and (a != "x86_64" or have[debug] == have[kernel[0]])
    say(f"{a} {step} images", ok, " ".join(f"{os.path.basename(k)}={str(h)[:12]}" for k, h in sorted(want.items())))
if __name__ == "__main__":
    for a, steps in STEPS.items():
        for n in steps:
            if n != "live-control": said(a, n, f"{O}/{a}/{n}")
        for n in ("vm-shared2", "vm-copyout3", "settle"):
            images(a, n, f"{O}/{a}/{n}"); census(a, n, f"{a}/{n}")
    print(f"VERDICT candidate={CAND} failures={bad} result={'fail' if bad else 'ok'}"); sys.exit(bool(bad))
