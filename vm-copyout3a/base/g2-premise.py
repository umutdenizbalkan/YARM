import re,runpy,sys
new=runpy.run_path('/home/user/wt/a3/scripts/grade-vm-copyout3-witness.py'); old=runpy.run_path('/dev/shm/old_grade.py')
for a in ('x86_64','aarch64','riscv64'):
    good=open(f'/dev/shm/{a}.log',errors='replace').read()
    i=good.index('VS2_PARK_BEGIN'); head,good=good[:i],good[i:]
    for why,pat,rep,reason in new['BINDINGS']:
        bad,n=re.subn(pat,rep,good,count=1)
        o=old['grade'](head+bad,0); g=[t for _,t in new['grade'](head+bad,0)]
        print(a,why,'| old:', 'accepts' if not o else o[:1],'| new:',g[:2] if g else 'ACCEPTS', len(g))
