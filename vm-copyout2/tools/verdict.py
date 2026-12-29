"""The qualification verdict. usage: verdict.py QROOT_OUT CANDIDATE
Reads what the runners wrote; prints one line per expectation and `VERDICT result=…`. A missing file
is a failure. The expectations are the ones of PREDECLARATION.md."""
import glob, os, re, sys
O, CAND = sys.argv[1:3]
bad = 0
HOSTED = 70
def read(p):
    try: return open(os.path.join(O, p), errors="replace").read()
    except OSError: return ""
def say(name, ok, note=""):
    global bad
    bad += not ok
    print(f"{'ok  ' if ok else 'FAIL'} {name} {note}".rstrip())
STEPS = {"x86_64": ("build-default", "core-smp1", "optional-fs", "vm-shared2", "vm-shared2-smp3", "queued-cap", "lease1", "ring-quiet", "storage"),
         "aarch64": ("build-default", "optional-fs", "vm-shared2", "queued-cap", "ring-quiet"),
         "riscv64": ("build-default", "vm-shared2", "queued-cap", "d2-settle", "ring-quiet")}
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
T = {  # control: (the named test, the assertion it has to fail), in the order of controls/expected.txt
     "cow_refused_late": [("the_first_call_delivers_a_plain_message", "the first call answered error 8"), ("the_child_receives_into_its_own_copy", "the first call answered error 8")],
     "failed_copy_takes": [("a_page_that_cannot_be_prepared_costs_no_message", "messages, senders and records")],
     "split_outputs": [("a_fork_during_the_output_gets_all_or_nothing", "the child has a part of the output")],
     "no_wake": [("a_waiting_sender_goes_on", "left: Some(Blocked(EndpointSend("), ("a_failed_grant_does_not_strand_the_next_sender", "assertion `left == right` failed: woken")],
     "no_wake_on_failure": [("a_failed_grant_does_not_strand_the_next_sender", "assertion `left == right` failed: woken")],
     "endpoint_by_number": [("a_replaced_endpoint_is_not_read", "right: Err(5)")],
     "no_slot_rule": [("a_private_page_does_not_take_the_capabilitys_slot", "not made private in vain")],
     "remembers_the_message": [("a_competing_receiver_takes_its_own_message", "the first call answered error 3")],
     "prepares_the_whole_buffer": [("only_real_outputs_are_prepared", "assertion failed: cow(&w.k, RECEIVER, P - PG) && cow(&w.k, RECEIVER, P + 2 * PG)")],
     "grant_not_undone": [("bad_arguments_keep_their_answers", "the capability stays only with a payload fault")],
     "envelope_kept": [("the_first_call_delivers_a_grant", "the envelope of a message that was taken"), ("bad_arguments_keep_their_answers", "the envelope of a message that was taken")],
     "metadata_last": [("the_payload_wins_where_the_outputs_overlap", "the receiver: byte 0x600ff6 is")],
     "deadline_kept": [("an_answer_uses_up_the_deadline", "  left: 777\n right: 0")],
     "two_looks_only": [("the_first_call_delivers_a_plain_message", "the first call answered error 7")]}
hs = read("hosted-controls/summary.txt") + read("hosted-controls-2/summary.txt")
WANTED = {"recv_copyout_tests": 23, "cow_order_tests": None, "cow_lifetime_tests": None, "clock_copyout_tests": None}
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
say("guards", gl.count("\nGUARD ") + gl.startswith("GUARD ") == gl.count(" rc=0") and gl.count(" rc=0") == 9)
print(f"VERDICT candidate={CAND} failures={bad} result={'fail' if bad else 'ok'}"); sys.exit(bool(bad))
