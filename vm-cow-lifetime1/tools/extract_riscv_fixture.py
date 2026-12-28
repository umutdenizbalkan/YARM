"""Extract scripts/fixtures/riscv-workload/vm-shared2-witness.txt from one RISC-V boot log.
usage: extract_riscv_fixture.py LOG "source description" > fixture
Every kept line is verbatim (CR and NUL removed), in source order; NR 0, 2 and 5 dispatches are capped at 40."""
import hashlib, re, sys
from collections import Counter
raw = open(sys.argv[1], "rb").read()
KEEP = re.compile(r"YARM_LOCK_SPLIT_DISPATCH |RISCV_SPLIT_FINALIZE_OK |D2_RECV_WAITER_PUBLISH |SPAWN_FROM_MO_(OK|ENTER)|KSPAWN_|FORK_TXN_|EXIT_TASK_|QUEUE_ADVANCING_DISPATCH_DEFERRED reason=exit|YIELD_SPLIT_|DISPATCH_POST_WORK_(DONE|FAIL)|IPCCALL_|REPLY_CAP_RANK_SEAM_BEGIN|SPAWN_THREAD_SPLIT_OK|PAGE_FAULT_UNHANDLED |"
    r"USER_LOG tid=\d+ msg=(VS2_|PM_ST1_REAP|PM_VFS_GRANT|VFS_|INIT_|DRIVER_MANAGER_ENTRY|[A-Z]+_SRV_ENTRY)")
seen, out, waits, repeat = Counter(), [], set(), 0
for x in raw.decode(errors="replace").replace("\r", "\n").replace("\0", "").split("\n"):
    if not KEEP.search(x):
        continue
    m = re.match(r"YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=(\d+) |USER_LOG tid=\d+ msg=(VFS_FORWARD_CALL)|(YIELD_SPLIT_COMMITTED) |(D2_RECV_WAITER_PUBLISH) ", x)
    k = m and next(g for g in m.groups() if g)
    if k == "D2_RECV_WAITER_PUBLISH":  # the census reads which task waits on which endpoint
        w = re.sub(r" (asid|recv_cap)=.*", "", x)
        repeat += w in waits
        if w in waits:
            continue
        waits.add(w)
    if k in ("0", "2", "5", "VFS_FORWARD_CALL", "YIELD_SPLIT_COMMITTED"):
        seen[k] += 1
        if seen[k] > 40:
            continue
    out.append(x)
print("# VM-SHARED2 workload fixture: vm-shared2-witness")
print("# source:", sys.argv[2])
print("# source sha256:", hashlib.sha256(raw).hexdigest())
print("# selection: vm-cow-lifetime1/tools/extract_riscv_fixture.py (evidence branch); every kept line is verbatim, CR removed.")
print("# omitted:", " ".join(f"{'nr=' + k + ' dispatch' if k.isdigit() else k} lines after the first 40: {n - 40}" for k, n in sorted(seen.items()) if n > 40), f"repeated D2_RECV_WAITER_PUBLISH of one task and endpoint: {repeat}")
print("\n".join(out))
