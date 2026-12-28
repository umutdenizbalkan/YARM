"""The qualification verdict. usage: verdict.py QROOT_OUT CANDIDATE
Reads what the runners wrote; prints one line per expectation and `VERDICT result=…`. A missing file
is a failure. The expectations are the ones of PREDECLARATION.md."""
import glob, os, re, sys
O, CAND = sys.argv[1:3]
bad = 0
def read(p):
    try: return open(os.path.join(O, p), errors="replace").read()
    except OSError: return ""
def say(name, ok, note=""):
    global bad
    bad += not ok
    print(f"{'ok  ' if ok else 'FAIL'} {name} {note}".rstrip())
STEPS = {"x86_64": ("build-default", "core-smp1", "optional-fs", "vm-shared2", "vm-shared2-smp3", "ring-quiet", "storage"),
         "aarch64": ("build-default", "optional-fs", "vm-shared2", "ring-quiet"),
         "riscv64": ("build-default", "vm-shared2", "ring-quiet")}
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
s = read("controls/summary.txt")
for smp, c, msg in ((3, "no_fence", r"^\[fail\] ORDER: lost=1024, not -1: .*label=race .*child_saw=1024"),
                    (2, "undo_shared", r"^\[fail\] ORDER: child_saw=64, not -1: .*label=early"),
                    (2, "forks_in_turn", r"^\[fail\] ORDER: early: not inside the hold")):
    d = f"controls/x86_64-smp{smp}-{c}"; g = read(d + "/grade.txt")
    say(f"control x86_64 smp{smp} {c} -> ORDER", len(re.findall(rf"^LIVE arch=x86_64 control={c} rule=ORDER rc=0 ", s, re.M)) == 1
        and re.search(msg, g, re.M) is not None and "VS2_DONE" in read(d + "/boot.log"), (re.findall(r"rules_failed=\S+", g) or [""])[0])
T = {"no_fence": ("a_store_through_an_old_translation_is_in_the_private_copy", "the sibling's completed store was lost"),
     "no_stamp": ("a_fault_does_not_install_a_copy_older_than_a_second_protection", "an older copy replaced the page"),
     "undo_shared": ("a_forks_child_stays_private_when_an_overlapping_fork_fails", "is writable and shared"),
     "undo_any_frame": ("a_rollback_leaves_a_page_that_is_no_longer_the_forks_alone", "the page is not A's"),
     "rely_on_pending": ("a_child_is_not_published_while_a_page_it_inherits_can_be_written", "CPU 1 can still write its pages"),
     "always_fence": ("only_a_fault_during_a_fork_asks_before_it_copies", "every CPU has answered"),
     "stale_mark": ("a_page_mapped_where_a_shared_one_was_is_not_copy_on_write", "the mark belonged to the page before"),
     "unanswered_is_done": ("an_unanswered_invalidation_fails_closed_at_each_side_of_the_copy", "right: RefusedInvalidation"),
     "cap_gone_fails": ("a_fork_goes_on_when_a_copy_it_overtook_gives_its_capability_back", "the fork is not refused for it: InvalidCapability")}
hs = read("hosted-controls/summary.txt")
m = re.search(r"^HOSTED control=none rc=0 test result: ok\. (\d+) passed; 0 failed", hs, re.M)
say("hosted unpatched", bool(m) and int(m[1]) == 14)
for c, (t, msg) in T.items():
    l = read(f"hosted-controls/{c}.log")
    m = re.search(r"---- \S*" + t + r" stdout ----\n(.*?)(?=\n---- |\nfailures:)", l, re.S)
    say(f"hosted {c}", bool(m) and msg in m[1] and len(re.findall(rf"^HOSTED control={c} rc=101 ", hs, re.M)) == 1, t)
for n, want in (("user-rt", 0), ("fs", 0), ("driver", 0), ("ipc-abi", 0)):
    s = read(f"suites/{n}.txt"); m = re.search(r"VERIFIED_TESTS .*selected=(\d+) passed=(\d+) .*failed=0 .*result=ok", s)
    say(f"suite {n}", bool(m) and int(m[1]) > 0 and m[1] == m[2], m[0][:140] if m else "")
gl = read("guards.txt")
say("guards", gl.count("\nGUARD ") + gl.startswith("GUARD ") == gl.count(" rc=0") and gl.count(" rc=0") == 9)
print(f"VERDICT candidate={CAND} failures={bad} result={'fail' if bad else 'ok'}"); sys.exit(bool(bad))
