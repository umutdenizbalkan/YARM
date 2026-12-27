import subprocess,sys,os,time
from concurrent.futures import ThreadPoolExecutor
b,n=sys.argv[1],int(sys.argv[2])
ls=[l[:-6] for l in subprocess.run([b,'--list','--format','terse'],capture_output=True,text=True).stdout.splitlines() if l.endswith(': test')]
def r(t):
    s=time.time()
    p=subprocess.run([b,'--exact',t,'--test-threads=1'],capture_output=True,text=True)
    return t,p.returncode,p.stdout+p.stderr,time.time()-s
t0=time.time(); ok=ig=0; bad=[]; T=[]
with ThreadPoolExecutor(n) as e:
    for t,rc,o,d in e.map(r,ls):
        T.append((d,t))
        if rc==0 and '1 passed; 0 failed' in o: ok+=1
        elif rc==0 and '0 passed; 0 failed; 1 ignored' in o: ig+=1
        else: bad.append(t); print('BAD',t,rc,o[-600:])
print(len(ls),'ok',ok,'ign',ig,'bad',len(bad),round(time.time()-t0,1),'s cpu',round(sum(d for d,_ in T)))
print(sorted(T,reverse=True)[:6])
