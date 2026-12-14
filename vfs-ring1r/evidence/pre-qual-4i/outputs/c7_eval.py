"""pre-qual-4i C7: each control's census/registration output against the amended criterion."""
import re, sys
d = sys.argv[1]
spec = {  # name: (intended rule, FORK/EXIT also required?)
    "1-missing": ("SETTLE_EXIT", True), "2-duplicate": ("SETTLE_EXIT", True),
    "3-wrong-tid": ("SETTLE_EXIT", True), "4-code": ("SETTLE_EXIT", False),
    "5-unclaimed": ("SETTLE_EXIT", False), "6-unnamed": ("SETTLE_EXIT", True),
    "7-unspawned": ("SETTLE_EXIT", True), "8-settle-as-ordinary": ("FORK/EXIT", None),
    "9-ordinary-as-settle": ("SETTLE_EXIT", False),
}
bad = 0
for name, (rule, fe) in spec.items():
    out = open(f"{d}/{name}.out").read()
    c = re.search(r"FAILURES\[riscv64_split_census\]=(\d+)", out).group(1)
    r = re.search(r"FAILURES\[riscv64_registration_obligation\]=(\d+)", out).group(1)
    fails = [l for l in out.splitlines() if l.startswith("[fail]")]
    rules = set()
    for l in fails:
        if "workload is not reconciled" in l:
            rules.add("AGGREGATE")
        else:
            m = re.search(r"obligation: ([A-Z_/]+):", l)
            rules.add(m.group(1) if m else "OTHER:" + l)
    allowed = {rule, "AGGREGATE"} | ({"FORK/EXIT"} if fe else set())
    ok = (c == "1" and r == "0" and rule in rules and rules <= allowed
          and (fe is not True or "FORK/EXIT" in rules) and (fe is not False or "FORK/EXIT" not in rules))
    bad += not ok
    print(f"{'PASS' if ok else 'FAIL'} {name}: census={c} registration={r} rules={sorted(rules)}")
print(f"C7 result={'ok' if bad == 0 else 'fail'} failing={bad}")
sys.exit(1 if bad else 0)
