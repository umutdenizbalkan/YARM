import re
for a in ("x86_64","aarch64","riscv64"):
    m={}
    for l in ("base","cand"):
        d={}
        for x in open(f"/dev/shm/c3q/sizes/{l}.{a}.stack"):
            n,f=x.rstrip().split(" ",1); f=re.sub(r" \(\.llvm\..*","",f); d.setdefault(f,[]).append(int(n))
        m[l]={k:sorted(v) for k,v in d.items()}
    b,c=m["base"],m["cand"]
    print("==",a)
    g=sorted(((c[k][-1]-b[k][-1],b[k][-1],c[k][-1],k) for k in c if k in b and c[k][-1]>b[k][-1] and c[k][-1]>=1000),reverse=True)[:7]
    for x in g: print(" grew",*x[:3],x[3][:100])
    for n,k in sorted(((v[-1],k) for k,v in c.items() if k not in b),reverse=True)[:6]: print(" new",n,k[:110])
    for n,k in sorted(((v[-1],k) for k,v in b.items() if k not in c),reverse=True)[:5]: print(" gone",n,k[:110])
    for k in ("yarm::arch::trap_entry::handle_trap_entry_shared",): print(" trap",b.get(k),c.get(k))
