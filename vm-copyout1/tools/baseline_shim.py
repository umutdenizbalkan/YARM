# Makes the new tests compile on the UNMODIFIED base: adds a test-only hook that base code never
# calls, and spells the two things whose names or arguments changed the base's way.
import sys,re
t=sys.argv[1]
c=open(sys.argv[2]+'/src/kernel/boot/cow_clone.rs').read()
hook=c[c.index("/// VM-COPYOUT1 — tests act as"):]
p=t+'/src/kernel/boot/cow_clone.rs'; open(p,'a').write("\n"+hook)
p=t+'/src/kernel/boot/mod.rs'; s=open(p).read()
s=s.replace("mod cow_clone;\n","mod cow_clone;\n#[cfg(test)]\npub(crate) use cow_clone::cow_hook;\n",1)
s=s.replace('#[cfg(test)]\n#[path = "d2_settle_tests/tests.rs"]','#[cfg(test)]\n#[path = "clock_copyout_tests/tests.rs"]\nmod clock_copyout_tests;\n#[cfg(test)]\n#[path = "d2_settle_tests/tests.rs"]',1)
open(p,'w').write(s)
import os; os.makedirs(t+'/src/kernel/boot/clock_copyout_tests',exist_ok=True)
s=open(sys.argv[2]+'/src/kernel/boot/clock_copyout_tests/tests.rs').read()
import re
s=re.sub(r"clock_gettime_split\(\s*shared,\s*CPU0,","clock_gettime_split(shared,",s)
s=s.replace("clock_gettime_split(k, CPU0, tid,","clock_gettime_split(k, tid,").replace("clock_gettime_split(shared, CPU0, PARENT,","clock_gettime_split(shared, PARENT,")
s=s[:s.index("/// The error a syscall reports for each way")]
open(t+'/src/kernel/boot/clock_copyout_tests/tests.rs','w').write(s)
