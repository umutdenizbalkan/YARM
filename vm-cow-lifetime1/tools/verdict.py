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
T = {  # control: (the named test, the assertion it has to fail)
     "early_capability": ("no_child_gets_the_page_of_a_copy_in_progress", "a page that was not the parent's yet when its capabilities were listed"),
     "no_source_hold": ("a_page_stays_its_own_until_it_has_been_read", "somebody else has the page that is being read"),
     "hold_too_short": ("a_page_stays_its_own_until_it_has_been_read", "somebody else has the page that is being read"),
     "rollback_keeps_source": ("every_ending_gives_the_page_back_once", "given back once"),
     "refusal_keeps_source": ("every_ending_gives_the_page_back_once", "given back once"),
     "bare_goes_early": ("a_replaced_page_waits_for_every_cpu", "another CPU can still read it"),
     "bare_ignores_silence": ("a_replaced_page_waits_for_every_cpu", "Bare answers=false"),
     "no_withdrawal": ("a_copy_that_cannot_commit_leaves_nothing", "assertion `left == right` failed: Runs"),
     "cap_gone_fails": ("a_released_capability_is_inherited_only_if_the_fork_had_taken_it", "a release does not refuse the fork: InvalidCapability"),
     "any_failure_skipped": ("a_delegation_that_fails_for_another_reason_still_fails_the_fork", "right: Err(CapabilityFull)"),
     "whole_run_counts": ("threads_that_take_turns_do_not_count_as_overlapping", "right: (false, false)"),
     "no_fence": ("a_store_through_an_old_translation_is_in_the_private_copy", "the sibling's completed store was lost"),
     "no_stamp": ("a_fault_does_not_install_a_copy_older_than_a_second_protection", "an older copy replaced the page"),
     "undo_shared": ("a_forks_child_stays_private_when_an_overlapping_fork_fails", "is writable and shared"),
     "rely_on_pending": ("a_child_is_not_published_while_a_page_it_inherits_can_be_written", "CPU 1 can still write its pages")}
NAMED = ("cow_lifetime_tests::nobody_can_name_a_copy_in_progress", "cow_lifetime_tests::copies_that_are_overtaken_leave_nothing_however_often",
         "cow_lifetime_tests::borrowed_memory_is_copied_without_a_hold", "cow_lifetime_tests::the_abi_says_when_a_capability_is_inherited",
         "cow_order_tests::overlapping_forks_and_stores_on_real_threads", "cow_order_tests::a_fork_does_not_list_a_copy_it_overtakes")
hs = read("hosted-controls/summary.txt") + read("hosted-controls-2/summary.txt")
m = re.search(r"^HOSTED control=none rc=0 test result: ok\. (\d+) passed; 0 failed; 0 ignored", hs, re.M)
say("hosted unpatched", bool(m) and int(m[1]) == 26, m[0] if m else "")
clean = read("hosted-controls/none.log")
for t in sorted({t for t, _ in T.values()} | {n.split("::")[1] for n in NAMED}):
    say(f"named test {t}", len(re.findall(rf"^test \S*::{t} \.\.\. ok$", clean, re.M)) == 1)
say("every control, once", sorted(re.findall(r"^HOSTED control=(\w+) ", hs, re.M)) == sorted([*T, "none"]) and hs.count("HOSTED_DONE") == 2)
for c, (t, msg) in T.items():
    l = read(f"hosted-controls/{c}.log") or read(f"hosted-controls-2/{c}.log")
    m = re.search(r"---- \S*" + t + r" stdout ----\n(.*?)(?=\n---- |\nfailures:)", l, re.S)
    say(f"hosted {c}", bool(m) and msg in m[1] and len(re.findall(rf"^HOSTED control={c} rc=101 ", hs, re.M)) == 1, t)
for n, want in (("user-rt", 0), ("fs", 0), ("driver", 0), ("ipc-abi", 0)):
    s = read(f"suites/{n}.txt"); m = re.search(r"VERIFIED_TESTS .*selected=(\d+) passed=(\d+) .*failed=0 .*result=ok", s)
    say(f"suite {n}", bool(m) and int(m[1]) > 0 and m[1] == m[2], m[0][:140] if m else "")
gl = read("guards.txt")
say("guards", gl.count("\nGUARD ") + gl.startswith("GUARD ") == gl.count(" rc=0") and gl.count(" rc=0") == 9)
print(f"VERDICT candidate={CAND} failures={bad} result={'fail' if bad else 'ok'}"); sys.exit(bool(bad))
