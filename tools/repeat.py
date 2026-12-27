import subprocess,sys,re,collections,os,time
from concurrent.futures import ThreadPoolExecutor
exe,names,reps=sys.argv[1],open(sys.argv[2]).read().split(),int(sys.argv[3])
env=dict(os.environ,RUST_MIN_STACK='16777216'); S=re.compile(r'^test result: ok\. 1 passed; 0 failed; 0 ignored',re.M)
have={l[:-6] for l in subprocess.run([exe,'--list','--format','terse'],capture_output=True,text=True).stdout.splitlines() if l.endswith(': test')}
gone=[n for n in names if n not in have]; names=[n for n in names if n in have]
def shared(tag,filt,n):
    bad=collections.Counter(); runs=0
    for _ in range(n):
        p=subprocess.run([exe,'--test-threads=4',*filt],capture_output=True,text=True,env=env); runs+=p.returncode!=0
        for m in set(re.findall(r'^test (\S+) \.\.\. FAILED',p.stdout,re.M)): bad[m]+=1
    print(f'SHARED_PROCESS {tag} runs={n} failed_runs={runs} distinct_failing_tests={len(bad)}')
    for k,v in bad.most_common(6): print('   ',v,k)
G=['kernel::boot::tests::vc1b_spawn_admin_endpoint::','kernel::boot::tests::u9spawnvm2_provision_failure_injection::']
shared('spawn tests alone',G[:1],10); shared('spawn + frame-exhaustion injection',G,10)
shared('ap_sched4_a (per-CPU deferral slots)',['kernel::boot::tests::ap_sched4_a::'],10)
t=time.time()
def one(n):
    p=subprocess.run([exe,'--exact',n,'--test-threads=1'],capture_output=True,text=True,env=env); return n,p.returncode==0 and bool(S.search(p.stdout))
work=[n for _ in range(reps) for n in names]
with ThreadPoolExecutor(4) as x: r=list(x.map(one,work))
bad=collections.Counter(n for n,k in r if not k)
print(f'ISOLATED tests={len(names)} repetitions={reps} runs={len(r)} failures={sum(bad.values())} seconds={time.time()-t:.0f} no_longer_present={gone}'); print(dict(bad))
