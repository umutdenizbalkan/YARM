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
LIVE = {"child_maps": ("L2", r"^\[fail\] L2: holes=11111, not fffff"), "child_cap": ("L4", r"^\[fail\] L4: names_excluded=2, not 0"),
        "write_protect": ("L1", r"^\[fail\] L1: wrote=0, not -1: .*label=child_alive"), "run_head": ("L1", r"^\[fail\] L1: wrote=0, not -1: .*label=child_alive"),
        "no_queue_check": ("L5", r"^\[fail\] L5: refused=0, not 1: .*VS2_L5_REGION"), "bare_cap": ("L5", r"^\[fail\] L5: refused=0, not 1: .*VS2_L5_CAPABILITY"),
        "decode": ("RETURN", r"^\[fail\] RETURN: child=7, not -1: .*why=L5_region")}
for a in STEPS:
    s = read("controls/summary.txt")
    for c, (rule, rx) in LIVE.items():
        if c == "decode" and a == "x86_64": continue
        g = read(f"controls/{a}-{c}/grade.txt")
        ok = len(re.findall(rf"^LIVE arch={a} control={c} rule={rule} rc=0 ", s, re.M)) == 1 and bool(re.search(rx, g, re.M))
        if c == "bare_cap": ok = ok and not re.search(r"^\[fail\] L5: .*VS2_L5_REGION", g, re.M)
        say(f"control {a} {c} -> {rule}", ok, (re.findall(r"rules_failed=\S+", g) or [""])[0])
T = {"child_maps": ("adjacent_objects_keep_their_own_policy_in_both_orders", "the child has no page here"),
     "child_cap": ("the_reference_commit_asks_again", "right: Err(WrongObject)"),
     "write_protect": ("adjacent_objects_keep_their_own_policy_in_both_orders", "with its permission"),
     "run_head": ("adjacent_objects_keep_their_own_policy_in_both_orders", "with its permission"),
     "no_queue_check": ("a_pending_transfer_refuses_the_fork_then_drains_once_and_the_retry_succeeds", "right: Err(WouldBlock)"),
     "bare_cap": ("a_pending_transfer_refuses_the_fork_then_drains_once_and_the_retry_succeeds", "right: Err(WouldBlock)"),
     "decode": ("a_refused_fork_is_not_a_child", "AArch64, RISC-V: 1"),
     "early_check": ("the_child_exists_when_the_section_that_checked_is_left", "the section was left before the child existed"),
     "unacked_release": ("an_unacknowledged_invalidation_refuses_only_a_fork_that_owes_one", "the object is quarantined, not freed")}
hs = read("hosted-controls/summary.txt")
m = re.search(r"^HOSTED control=none rc=0 test result: ok\. (\d+) passed; 0 failed", hs, re.M)
say("hosted unpatched", bool(m) and int(m[1]) == 84)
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
