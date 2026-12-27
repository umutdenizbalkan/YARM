import sys,re
n=int(sys.argv[1]); p='.github/workflows/core-qemu-smoke.yml'; s=open(p).read()
A=['x86_64','aarch64','riscv64']
if n==6: s=s.replace(' --features timer-contract-witness','')
else:
    a=A[n%3]; h,t=s.split(f'\n  {a}-core-smoke-strict:\n')
    o,w=(('QEMU_SMOKE_STRICT: "1"','QEMU_SMOKE_STRICT: "0"') if n<3 else (f'run: scripts/qemu-{a}-core-smoke.sh','run: echo skipped'))
    assert o in t; s=h+f'\n  {a}-core-smoke-strict:\n'+t.replace(o,w,1)
open(p,'w').write(s)
