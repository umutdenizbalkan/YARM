import sys
fix, perf_fix, out = sys.argv[1], sys.argv[2], sys.argv[3]
v = open(fix).read().splitlines()
T = "10015"
def idx(pred, what):
    h = [i for i, l in enumerate(v) if pred(l)]
    assert len(h) == 1, (what, h)
    return h[0]
n16 = idx(lambda l: l.startswith("YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=16 ") and f" outgoing={T} " in l, "nr16")
claim = idx(lambda l: l.startswith(f"EXIT_TASK_CLAIM_RETIRED tid={T} "), "claim")
rec = idx(lambda l: "msg=VR1_SETTLE_PAIR_SECOND " in l, "rec")
def w(name, x):
    open(f"{out}/{name}.log", "w").write("\n".join(x) + "\n")
x = list(v); del x[n16]; w("1-missing", x)
x = list(v); x.insert(n16 + 1, v[n16]); w("2-duplicate", x)
x = list(v); x[n16] = v[n16].replace(f"outgoing={T} ", "outgoing=10099 "); w("3-wrong-tid", x)
x = list(v); x[claim] = v[claim].replace("code=0", "code=1"); w("4-code", x)
x = list(v); del x[claim]; w("5-unclaimed", x)
x = list(v); del x[rec]; w("6-unnamed", x)
x = list(v); x[rec] = v[rec].replace("spawned=1", "spawned=0"); w("7-unspawned", x)
