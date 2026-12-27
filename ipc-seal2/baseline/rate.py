import sys,gzip,subprocess,re
rows=[]
for label,cwd,rev,path in [l.rstrip("\n").split("\t") for l in sys.stdin]:
    raw=subprocess.run(["git","show",f"{rev}:{path}"],cwd=cwd,capture_output=True).stdout
    t=(gzip.decompress(raw) if path.endswith(".gz") else raw).decode("utf-8","replace").replace("\r","\n")
    for d in("nr6","nr7"):
        a=re.search(rf"IPC_DIRECT_PRODUCTION_ACK_QUIESCENT dir={d} reserve=(\d+) .*?cancel=(\d+)",t)
        f=re.search(rf"IPC_DIRECT_PRODUCTION_ACK_FUSES dir={d} .*?not_committed=(\d+) .*?duplicate_release=(\d+)",t)
        s=re.search(r"QUIESCENT_SEAL nr6_ok.*",t)
        if not a or not f: print(label,d,"no seal");continue
        r,c,n,u=map(int,(*a.groups(),*f.groups()))
        print(f"{label:34} {d} reserve={r:6} cancel={c:3} not_committed={n:2} duplicate_release={u:2} per_10k={1e4*(n+u)/r:5.2f}  {s and s[0][-28:]}")
