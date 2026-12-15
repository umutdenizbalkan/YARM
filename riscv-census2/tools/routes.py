import os, re, sys, collections
import sys
wl = {}
for l in open(sys.argv[1]).read().splitlines()[1:]:
    b, w = l.split("\t")[:2]; ref, d = b.split(":", 1)
    wl[(ref[:7] + "__" + d).replace("/", "__")] = w
kv = lambda s: dict(re.findall(r"(\w+)=(\S+)", s))
agg = collections.defaultdict(collections.Counter); parks = collections.defaultdict(collections.Counter)
exitc = collections.defaultdict(collections.Counter); fin12 = collections.Counter()
for fn in sorted(os.listdir(sys.argv[2])):
    lab = fn[:-4]; w = wl.get(lab, "fork1-perf")
    L = open(os.path.join(sys.argv[2], fn), errors="replace").read().splitlines()
    role = {}; img = {}
    for x in L:
        if x.startswith("SPAWN_FROM_MO_OK "): f = kv(x); img[f["spawned_tid"]] = f["image_id"]
    for x in L:
        m = re.match(r"USER_LOG tid=(\d+) msg=(\S+)(?: (.*))?$", x)
        if not m: continue
        t, tag, f = m.group(1), m.group(2), kv(m.group(3) or "")
        if tag == "VFS_SRV_ENTRY": role[t] = "vfs"
        elif tag == "VFS_LANE_START": role[f.get("tid")] = "lane"
        elif tag in ("VP1_BEGIN", "VC1C_BEGIN", "VL1_BEGIN", "ST1_BEGIN"): role[t] = "init"
        elif tag == "VP1_CLIENT": role.setdefault(f.get("tid"), "client")
        elif tag == "VP1_MOUNT_B": role[f.get("tid")] = "mountB"
        elif tag == "INIT_RAMFS_SPAWN_OK": role[f.get("child_tid")] = "ramfsA"
        elif tag == "VS1_ABANDON" and f.get("mode") == "exit": role[f.get("x_tid")] = role[f.get("y_tid")] = "exited"
        elif tag in ("VS1_D_EXIT", "VR1_EXIT"): role[f.get("x_tid")] = "exited"
        elif tag == "VR1_SETTLE_PAIR_SECOND": role[f.get("thread")] = "settle"
        elif tag in ("VR1_FORK_PARENT", "VC1C_FORK_PARENT"): role[f.get("child")] = "forkchild"
        elif tag == "VC1C_THREAD": role[f.get("tid")] = "thread"
        elif tag == "VC1C_SECOND_RAMFS": role[f.get("tid_b")] = "ramfsB"
    if "1" not in role: role["1"] = "init?"
    def r(t): return role.get(t) or (f"img{img[t]}" if t in img else f"tid{t}" if int(t) < 10000 else "other")
    for x in L:
        if x.startswith("IPCCALL_DELIVER_SPLIT_OK "):
            f = kv(x); agg[w][(r(f["tid"]), r(f["waiter_tid"]))] += 1
        elif x.startswith("IPCCALL_PARK_SPLIT_PUBLISHED "):
            f = kv(x); parks[w][r(f["tid"])] += 1
        elif x.startswith("EXIT_TASK_CLAIM_RETIRED "):
            f = kv(x); exitc[w][(r(f["tid"]), f.get("code"))] += 1
    fin12[(w, sum(1 for x in L if x.startswith("RISCV_SPLIT_FINALIZE_OK nr=12")), sum(1 for x in L if x.startswith("YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=12 ")))] += 1
for w in sorted(agg): print("DELIVER", w, dict(agg[w]))
for w in sorted(parks): print("PARK", w, dict(parks[w]))
for w in sorted(exitc): print("EXITCODE", w, dict(exitc[w]))
print("FIN12", dict(fin12))
