import re,sys,statistics as st
def rd(p):
    return {m[1]+m[2]:int(m[3])/1000 for l in open(p+"/grade-perf.txt") if (m:=re.match(r"\s+(\w+)\s+n=(\d) .*?p50=(\d+)",l))}
root=sys.argv[1]; labels=sys.argv[2].split(","); n=int(sys.argv[3])
D={l:[rd(f"{root}/{l}{i}") for i in range(1,n+1)] for l in labels}
base=D[labels[0]]
print("p50 us, each boot; last column of each group: change of the median against",labels[0])
for k in base[0]:
    b=st.median(r[k] for r in base)
    print(f"{k:7}"+" | ".join(f"{l} "+" ".join(f"{r[k]:5.0f}" for r in D[l])+f" {100*(st.median(r[k] for r in D[l])/b-1):+5.1f}%" for l in labels))
