"""Give the UNMODIFIED base the tests of the candidate and what they need, all of it test-only code.
usage: shim.py BASE_TREE CANDIDATE_TREE. No production line changes; tests of functions the base
does not have are left out."""
import re, sys
t, c = sys.argv[1:3]
def rd(r, p): return open(f"{r}/{p}").read()
def wr(p, s): open(f"{t}/{p}", "w").write(s)
CC, RT, MOD = "src/kernel/boot/cow_clone.rs", "src/runtime.rs", "src/kernel/boot/mod.rs"
# 1. The test hook: the candidate's module in place of the base's.
def hook(s):
    i = s.index("pub(crate) mod cow_hook {"); j = s.index("\n}\n", i) + 3; return i, j
b, d = rd(t, CC), rd(c, CC); i, j = hook(b); k, l = hook(d); wr(CC, b[:i] + d[k:l] + b[j:])
# 2. The hosted stand-in for remote CPUs, which always failed, asks the hook in test builds.
s, a = rd(t, RT), "            let _ = want;\n            false\n"
assert s.count(a) == 1
wr(RT, s.replace(a, "            let _ = want;\n            #[cfg(test)]\n            let answered = crate::kernel::boot::cow_clone::cow_hook::answered(targets, asid, virt.0);\n            #[cfg(not(test))]\n            let answered = false;\n            answered\n"))
# 3. The tests and their helpers.
for p in ("src/kernel/boot/fork_exclusion_tests/tests.rs", "src/kernel/boot/clock_copyout_tests/tests.rs"): wr(p, rd(c, p))
import os; os.makedirs(f"{t}/src/kernel/boot/cow_order_tests", exist_ok=True)
s = rd(c, "src/kernel/boot/cow_order_tests/tests.rs")
for name in sys.argv[3:]:
    s, n = re.subn(r"(?ms)^(?:///[^\n]*\n)*#\[test\]\nfn %s\(.*?^}\n" % name, "", s); assert n == 1, name
wr("src/kernel/boot/cow_order_tests/tests.rs", s)
m = '#[cfg(test)]\n#[path = "d2_settle_tests/tests.rs"]'
s = rd(t, MOD); assert s.count(m) == 1
wr(MOD, s.replace(m, '#[cfg(test)]\n#[path = "cow_order_tests/tests.rs"]\nmod cow_order_tests;\n' + m))
