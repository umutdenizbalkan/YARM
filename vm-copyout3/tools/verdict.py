"""The qualification verdict. usage: verdict.py QROOT_OUT CANDIDATE
Reads what the runners wrote; prints one line per expectation and `VERDICT result=…`. A missing file
is a failure. The expectations are the ones of PREDECLARATION.md."""
import glob, os, re, sys
O, CAND = sys.argv[1:3]
bad = 0
HOSTED = 121
def read(p):
    try: return open(os.path.join(O, p), errors="replace").read()
    except OSError: return ""
def say(name, ok, note=""):
    global bad
    bad += not ok
    print(f"{'ok  ' if ok else 'FAIL'} {name} {note}".rstrip())
STEPS = {"x86_64": ("build-default", "core-smp1", "optional-fs", "vm-shared2", "vm-shared2-smp3", "vm-copyout3", "queued-cap", "park", "lease1", "ring-quiet", "storage", "displace1", "reply-timeout", "server-dies", "settle", "live-control"),
         "aarch64": ("build-default", "optional-fs", "vm-shared2", "vm-copyout3", "queued-cap", "park", "ring-quiet", "displace1", "reply-timeout", "server-dies", "settle"),
         "riscv64": ("build-default", "vm-shared2", "vm-copyout3", "queued-cap", "park", "d2-settle", "ring-quiet", "displace1", "reply-timeout", "server-dies", "settle", "live-control")}
FORK1 = "VR1_LIFE case=forkwin st=0 forked=1 pre=1 w=393216 file=0 r=393216 dest=1 cw=393216 cursor=1"
FORK2 = "VF1_FORKWIN ring=327684 pool=393217 lease=327684 fresh=1 fresh_ring=1 cleanup=127 d_created=1 d_accepted=1 d_refused_owner=0"
for a, steps in STEPS.items():
    s = read(f"summary-{a}.txt")
    m = re.search(r"SOURCE arch=\S+ head=(\w+) dirty=(\d+)", s)
    say(f"{a} source", bool(m) and m[1] == CAND and m[2] == "0" and f"ARCH_DONE arch={a} dirty=0" in s)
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
for a in STEPS:   # VM-COPYOUT3, read again without the grader: eight sleeping receives, each delivered as its row says
    b = read(f"{a}/vm-copyout3/boot.log").replace("\r", "")
    g = read(f"{a}/vm-copyout3/grade.txt")
    say(f"{a} parked grade", g.count("VM_COPYOUT3_GRADE") == 1 and f"arch={a} smp=2 result=ok rules_failed=none" in g and "[fail]" not in g)
    rows = "writable plain grant timed legacy again call reply".split()
    done = re.findall(r"VS2_PARK_CASE label=(\w+) child=(\d+) ready=1 sent=1 mine=1 granted=1 around=-1 child_kept=-1 empty=1 reaped=1 ok=1$", b, re.M)
    ok = [x[0] for x in done] == rows and "VS2_PARK_END good=8 released=1" in b
    asleep = [(m.start(), *m.groups()) for m in re.finditer(r"^VS2_ASLEEP tag=(\d) tid=(\d+) asid=\d+ wait_gen=(\d+) seen_by_cpu=(\d) at_ns=(\d+) pages=(\d/\d)/\w+,(\d/\d)/\w+$", b, re.M)]
    stored = [(m.start(), *m.groups()) for m in re.finditer(r"^VS2_PARK_STORED by=(\d+) cpu=(\d) tid=(\d+) asid=\d+ wait_gen=(\d+) ", b, re.M)]
    copies = re.findall(r"^VS2_PARK_COPY tid=(\d+) cpu=(\d) .* outcome=committed old_pa=(\S+) new_pa=(\S+)$", b, re.M)
    calls = re.findall(r"VS2_PARK_CALL label=(\w+) who=\w+ turn=(\d) .* ret=(\S+) err=(\d+) memory=(\d) around=(-?\d+)", b)
    ok = ok and [x[1] for x in asleep] == ["1", "2"] * 8 and len(stored) == 7 and len(copies) == 12 and all(x[2] != x[3] for x in copies)
    ok = ok and [x[6:8] for x in asleep] == [("1/0", "1/0")] * 3 + [("0/1", "0/1"), ("1/0", "1/0")] * 6 + [("0/1", "0/1")]
    waits = [asleep[2 * n] for n in range(8)]
    ok = ok and all(asleep[2 * n][2:4] == asleep[2 * n + 1][2:4] for n in range(8))
    for n, st in zip([0, 1, 2, 3, 4, 6, 7], stored):   # the wait seen asleep after the fork is the wait delivered to, by another thread
        ok = ok and st[3:5] == asleep[2 * n + 1][2:4] and st[1] != st[3] and asleep[2 * n + 1][0] < st[0] and (n == 7 or st[0] < asleep[2 * n + 2][0])
    ok = ok and [(c[0], c[1]) for c in calls] == [(x, "1") for x in rows[:6]] + [("again", "2")] + [(x, "1") for x in rows[6:]]
    # AArch64 and RISC-V carry the error of the refused form in ret0, x86_64 in its own lane.
    again = [c for c in calls if c[:2] == ("again", "1")]
    ok = ok and len(again) == 1 and again[0][4] == "0" and (again[0][3] == "7" or again[0][2].startswith("7/")) and all(c[4:] == ("1", "-1") and c[3] == "0" for c in calls if c[:2] != ("again", "1"))
    ok = ok and "PAGE_FAULT_UNHANDLED" not in b.split("VS2_BEGIN", 1)[-1] and "PARKED_DELIVERY_REFUSED" not in b
    say(f"{a} eight sleeping receives", ok, f"slept={len(waits)} stored={len(stored)} private_copies={len(copies)}")
for a, c, line in (("x86_64", "shared_page_refused", r"VS2_PARK_CASE label=plain child=\d+ ready=0 sent=0 .*ok=0"), ("riscv64", "inferred_claim", r"VS2_PARK_CASE label=again child=\d+ ready=0 sent=1 .*empty=0 reaped=1 ok=0")):
    r = read(f"{a}/live-control/runner.txt")
    m = re.search(r"^LIVE_CONTROL patch=(\w+) arch=(\w+) smoke_rc=(\d+) :: .*result=fail rules_failed=(\S+)", r, re.M)
    say(f"{a} live control {c}", bool(m) and m[1] == c and m[2] == a and m[3] != "0" and "PARK" in m[4]
        and re.search(line, read(f"{a}/live-control/boot.log")) is not None, m[0][:200] if m else "")
for a in STEPS:   # the neighbours, by the line each ends with
    t = lambda n: [x for x in read(f"{a}/{n}/runner.txt").splitlines() if x.strip()][-1:] or [""]
    say(f"{a} reply deadline", t("reply-timeout")[0].endswith("result=ok"))
    say(f"{a} server death", "_SERVER_DIES_SEAL" in t("server-dies")[0] and f"sha={CAND} " in t("server-dies")[0] and t("server-dies")[0].endswith("result=ok"))
    say(f"{a} NR 6 settlement", t("settle")[0].endswith("profile=sync-settle result=ok"))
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
say("park grader self-test", "SELF_TEST cases=132 failed=0" in read("park-self-test.txt"))
T = {}  # control: [(the named test, the assertion it has to fail)], from expected-failures.txt
for line in open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "expected-failures.txt")):
    c, t, msg = line.rstrip("\n").split("\t")
    T.setdefault(c, []).append((t, msg))
hs = read("hosted-controls/summary.txt") + read("hosted-controls-2/summary.txt")
WANTED = {"recv_copyout_tests": 73, "cow_order_tests": None, "cow_lifetime_tests": None, "clock_copyout_tests": None}
total = 0
for n, w in enumerate(WANTED, 1):
    l = read(f"hosted-controls/none.{n}.log")
    m = re.search(r"^test result: ok\. (\d+) passed; 0 failed; 0 ignored", l, re.M)
    total += int(m[1]) if m else 0
    say(f"hosted unpatched {w}", bool(m) and l.endswith("RC=0\n") and int(m[1]) >= 1 and WANTED[w] in (None, int(m[1])), m[0] if m else "")
say("hosted unpatched, all", total == HOSTED, str(total))
rows = re.findall(r"^HOSTED control=(\w+) part=(\d) RC=(\d+) ", hs, re.M)
say("every control, once", sorted(rows) == sorted([("none", str(n), "0") for n in (1, 2, 3, 4)] + [(c, str(n), "101") for c, t in T.items() for n in range(1, len(t) + 1)]) and hs.count("HOSTED_DONE") == 2)
for c, tests in T.items():
    for n, (t, msg) in enumerate(tests, 1):
        l = read(f"hosted-controls/{c}.{n}.log") or read(f"hosted-controls-2/{c}.{n}.log")
        m = re.search(r"---- \S*" + t + r" stdout ----\n(.*?)(?=\n---- |\nfailures:)", l, re.S)
        say(f"hosted {c}", bool(m) and msg in m[1], t)
for n, want in (("user-rt", 0), ("fs", 0), ("driver", 0), ("ipc-abi", 0)):
    s = read(f"suites/{n}.txt"); m = re.search(r"VERIFIED_TESTS .*selected=(\d+) passed=(\d+) .*failed=0 .*result=ok", s)
    say(f"suite {n}", bool(m) and int(m[1]) > 0 and m[1] == m[2], m[0][:140] if m else "")
gl = read("guards.txt")
say("guards", gl.count("\nGUARD ") + gl.startswith("GUARD ") == gl.count(" rc=0") and gl.count(" rc=0") == 11)
# PREDECLARATION-3.md: failures that a smoke prints but does not exit on. sys.argv[3] holds regrade/ and replay/.
R = sys.argv[3]
for a in ("x86_64", "aarch64", "riscv64"):
    r = open(f"{R}/regrade/{a}/result.txt").read()
    say(f"{a} settlement boot, every rule again", re.search(r"head=551b337d\w+ rc=0 core_rc=0 failed_lines=0 same_log=yes killed_for_memory=0 :: .*result=ok$", r.strip()) is not None, r.strip()[:200])
    img = lambda p: {l.split()[1]: l.split()[0] for l in open(p) if re.search(r"/yarm-\w+\.(elf|bin)$|\.cpio$", l)}
    x, y = img(f"{R}/regrade/{a}/images.sha256"), img(f"{sys.argv[1]}/{a}/settle/sha256.txt")
    say(f"{a} the two candidates build the same images", len(x) > 0 and x == y, f"{len(x)} files, differing {[k for k in x if x[k] != y.get(k)]}")
rows = [l.split("\t") for l in open(f"{R}/replay/TABLE.tsv")][1:]
say("RISC-V census of every boot that has one", len(rows) == 3 and all(r[4:7] == ["0", "0", "-"] for r in rows), " ".join(f"{r[3]}={r[4]}" for r in rows))
print(f"VERDICT candidate={CAND} failures={bad} result={'fail' if bad else 'ok'}"); sys.exit(bool(bad))
