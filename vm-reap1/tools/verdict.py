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
STEPS = {"x86_64": ("build-default", "core-smp1", "optional-fs", "vm-shared2", "ring-quiet", "storage"),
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
    say(f"{a} L1-L9 grade", g.count("VM_SHARED2_GRADE") == 1 and f"arch={a} smp=2 result=ok rules_failed=none" in g and "[fail]" not in g)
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
s = read("controls/summary.txt"); g = read("controls/x86_64-old_limit/grade.txt")
p = re.findall(PROOF, g, re.M)
say("control x86_64 old_limit -> TEARDOWN", len(re.findall(r"^LIVE arch=x86_64 control=old_limit rule=TEARDOWN rc=0 ", s, re.M)) == 1
    and len(p) == 3 and all(int(x[6]) == 32 < int(x[1]) for x in p)
    and len(re.findall(r"^\[fail\] TEARDOWN: returned=32, not \d+: VS2_TEARDOWN .*traced=1", g, re.M)) == 3
    and "VS2_DONE ok=1 failed=0" in read("controls/x86_64-old_limit/boot.log"), (re.findall(r"rules_failed=\S+", g) or [""])[0])
T = {"old_limit": ("thirty_three_objects", "refs_omitted: 1, objects: 1"),
     "count_once": ("thirty_two_objects", "refs_omitted: 1, objects: 1"),
     "omit_one": ("one_object", "refs_omitted: 1, objects: 1"),
     "extra_debit": ("each_hold_alone_keeps_the_object", "right: Some((1, 0, 0))"),
     "free_borrowed": ("borrowed_backing_never_reaches_the_allocator", "no frame was freed"),
     "early_reuse": ("each_hold_alone_keeps_the_object", "a mapping"),
     "window_ignored": ("a_window_capability_is_a_reference_too", "the window's reference is returned"),
     "stale_pair": ("a_stale_or_shared_identity_takes_nothing", "left: (true, true)"),
     "saturate": ("a_debit_that_is_not_covered_changes_nothing", "left as it was, for its other holder"),
     "not_the_last": ("only_the_last_thread_and_only_once", "authority retained")}
hs = read("hosted-controls/summary.txt")
m = re.search(r"^HOSTED control=none rc=0 test result: ok\. (\d+) passed; 0 failed", hs, re.M)
say("hosted unpatched", bool(m) and int(m[1]) == 22)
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
