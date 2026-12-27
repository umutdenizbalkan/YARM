"""Grade one downloaded CI run against predeclaration 3: grade-run.py compat|smoke RUN_DIR SHA."""
# The UI marker is anchored to the server's own line: the gate then echoes its match as `N:USER_LOG ...`.
import collections, json, lzma, os, re, sys
kind, d, sha = sys.argv[1:]
bad = []
jobs = json.load(open(os.path.join(d, "jobs.json")))["jobs"]
want = {"compat": 22, "smoke": 6}[kind]
print(f"jobs={len(jobs)} success={sum(j['conclusion'] == 'success' for j in jobs)} want={want}")
if len(jobs) != want: bad.append("job count")
for j in jobs:
    if j["conclusion"] != "success" or j["head_sha"] != sha or j["run_attempt"] != 1:
        bad.append(f"{j['name']}: {j['conclusion']} {j['head_sha']} attempt {j['run_attempt']}")
    bad += [f"{j['name']}: step {s['name']} {s['conclusion']}" for s in j["steps"] if s["conclusion"] != "success"]
log = {j["name"]: re.sub(r"\x1b\[[0-9;]*m", "", lzma.open(os.path.join(d, j["name"] + ".log.xz"), "rt", errors="replace").read()) for j in jobs}
def need(job, pattern, n=1):
    got = re.findall(r"^\S+Z " + pattern, log[job], re.M)
    print(f"{job}: {len(got)} x {got[0] if got else pattern}")
    if len(got) != n: bad.append(f"{job}: {len(got)} of {n}: {pattern}")
if kind == "compat":
    counts = {"core-profile": [7362], "posix-compat-profile": [7362], "control-plane-hosted-suite": [293], "kernel-nofp-gates": [20],
              "phase2-driver-gates": [7, 2, 8], "phase3-network-gates": [1, 11, 2], "phase4-ui-gates": [1, 5],
              "phase3-4-strict-runtime-gate": [1, 1], "mount-failure-matrix-sim-gate": [4, 2], "storage-contract-fast-lane": [2, 7],
              "tid-allocation-policy-gates": [4], "phase5-boundary-gates": [4, 5]}
    counts.update({f"{x}-runtime-entrypoint-boundary-check": [1] for x in ("fs", "driver", "network", "ui")})
    for name, text in log.items():
        rows = re.findall(r"^\S+Z VERIFIED_TESTS (.*)", text, re.M)
        got = []
        if name != "ci-workflow-enforcement":
            for r in rows:
                f = dict(x.split("=") for x in r.split())
                got.append(int(f["passed"]))
                if f["selected"] != f["passed"] or f["failed"] != "0" or f["result"] != "ok" or f["selected"] == "0": bad.append(f"{name}: {r}")
                if "profile" in name and (f["targets"], f["ignored"]) != ("47", "3"): bad.append(f"{name}: {r}")
        print(f"{name}: {got}")
        if collections.Counter(got) != collections.Counter(counts.get(name, [])): bad.append(f"{name}: {got}, want {counts.get(name)}")
    need("ci-workflow-enforcement", r"CI_GUARD_CONTROLS cases=110 failed=0 result=ok")
    need("ci-workflow-enforcement", r"\[ok\] CI workflow enforcement checks passed")
    for t in ("server_died_is_eio", "unavailable_is_eagain", "every_other_syscall_error_keeps_its_errno", "errno_values_negate_and_round_trip", "abi_numbers_are_unchanged"):
        need("phase5-boundary-gates", r"\[ok\] ran and passed: yarm-compat-servers test:errno " + t + "$")
    need("mount-failure-matrix-sim-gate", r"\[ok\] ran and passed: .* full_baseline_plan_mounts_all_four_without_fallback$")
    for j in ("phase4-ui-smoke-marker", "phase3-4-strict-runtime-gate"): need(j, r"USER_LOG \[ui\] boot-to-shell marker$")
    for j, t in (("arch-boundary-check", "arch"), ("service-boundary-check", "service"), ("service-domain-ownership-check", "service domain"), ("roadmap-readiness-check", "roadmap")):
        need(j, r"\[ok\] .*" + t + ".*passed.*")
else:
    x, a, r = (f"{q}-core-smoke-strict" for q in ("x86_64", "aarch64", "riscv64"))
    need(x, r"\[ok\] strict smoke: [1-9]\d* serviced timer interrupts, all re-armed.*")
    need(x, r".*timer contract witness.*began=1.*seal_ok=1.*")
    need(x, r".*timer IRQ \+ EOI \+ scheduler tick progression verified.*")
    need(a, r".*init's terminal park, then idle.*in order.*PASS.*")
    need(a, r"\d+:.*YARM_INIT_DONE.*")
    need(r, r".*qemu-riscv64-core-smoke passed.*")
    need(r, r"RISCV_WORKLOAD_CENSUS workload=core nr29_extra=0 nr29_refusals=0 nrs=none")
    for j in log:
        d2 = re.findall(r"D2_PUBLISH_RACE_CHECK verdict=(\w+) .*?defects=(\d+) unverified=(\d+) lost_records=(\d+)", log[j])
        if d2 != [("ok", "0", "0", "0")]: bad.append(f"{j}: D2 {d2}")
        m = [l for l in log[j].splitlines() if re.search(r"census|PASS|passed|\[ok\].*(D2|d2_publish)", l) and "##[" not in l]
        print(j, *[f"\n    {l[29:229]}" for l in m[-8:]])
for name, text in log.items():
    for l in text.splitlines():
        if re.search(r"command not found|No such file or directory|os error|selected=0|running 0 tests|\bskipp(ed|ing)\b|cannot access", l, re.I): print(f"scan {name}: {l[29:220]}")
print("GRADE", "FAIL" if bad else "ok"); [print("  ", b) for b in bad]
sys.exit(bool(bad))
