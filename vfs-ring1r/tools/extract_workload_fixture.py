#!/usr/bin/env python3
"""VFS-RING1 recovery (nineteenth and twentieth commits): extract a RISC-V workload fixture from an
archived boot log, keeping every line the RISC-V core smoke's census, its registration obligation and
scripts/riscv64-workload-obligations.py `perf` and `fd` read, verbatim (CR removed). Extends
extract_settle_fixture.py with the refusal control's ordering/refusal records, thread spawns and the
fd witness's VC1C_ records and VFS_MOUNT_LANE (twenty-first commit). Adapted from the
earlier fixture selections (same omissions: nr=2 / nr=5 dispatch lines after the first 40 each,
repeated D2_RECV_WAITER_PUBLISH (tid, endpoint) pairs), which change no rule's verdict: the census
sums every per-NR count it reads from the same file.

usage: extract_workload_fixture.py BOOT_LOG(.gz) OUT TITLE SOURCE_DESCRIPTION
The output's equivalence to the source is checked separately (census + `perf` on both).
"""
import gzip
import hashlib
import re
import sys

DISPATCH = "YARM_LOCK_SPLIT_DISPATCH arch=riscv64 "
KERNEL = ("SPAWN_FROM_MO_OK ", "IPCCALL_DELIVER_SPLIT_OK ", "IPCCALL_PARK_SPLIT_PUBLISHED ",
          "FORK_TXN_COMMITTED ", "EXIT_TASK_SYSCALL_DISPATCHED ", "EXIT_TASK_LIFECYCLE_TRANSITION ",
          "EXIT_TASK_CLAIM_RETIRED ", "RISCV_SPLIT_FINALIZE_OK ", "DISPATCH_POST_WORK_DONE ",
          "DISPATCH_POST_WORK_FAIL ", "REPLY_CAP_RANK_SEAM_BEGIN ", "YIELD_SPLIT_COMMITTED ",
          "IPCCALL_QUEUED_SPLIT_ORDERING ", "IPCCALL_QUEUED_SPLIT_REFUSED ", "SPAWN_THREAD_SPLIT_OK ")
USER_TAGS = ("VP1_", "VS1_", "VR1_", "VC1C_", "VFS_SRV_ENTRY", "VFS_LANE_START", "VFS_MOUNT_LANE", "INIT_",
             "VFS_MOUNT_REGISTER_RAMFS_OK")
USER_SKIP = ("VP1_S ",)          # benchmark samples: read by no census or obligation
KEEP_FIRST = {"2": 40, "5": 40}


def main(src, out, title, source):
    raw = gzip.open(src, "rb").read() if src.endswith(".gz") else open(src, "rb").read()
    sha = hashlib.sha256(raw).hexdigest()
    text = raw.decode("utf-8", "replace").replace("\r", "")
    kept, seen_nr, omitted, pubs = [], {}, {}, set()
    for line in text.split("\n"):
        if not line:
            continue
        if line.startswith(DISPATCH):
            nr = re.match(DISPATCH + r"nr=(\d+) ", line)
            nr = nr.group(1) if nr else "?"
            seen_nr[nr] = seen_nr.get(nr, 0) + 1
            if nr in KEEP_FIRST and seen_nr[nr] > KEEP_FIRST[nr]:
                omitted[f"nr={nr} dispatch lines after the first {KEEP_FIRST[nr]}"] = \
                    omitted.get(f"nr={nr} dispatch lines after the first {KEEP_FIRST[nr]}", 0) + 1
                continue
            kept.append(line)
        elif line.startswith(KERNEL):
            kept.append(line)
        elif line.startswith("QUEUE_ADVANCING_DISPATCH_DEFERRED ") and \
                "reason=exit_current_task_switch_required" in line:
            kept.append(line)
        elif line.startswith("D2_RECV_WAITER_PUBLISH "):
            f = dict(re.findall(r"(\w+)=(\S+)", line))
            key = (f.get("tid"), f.get("endpoint"))
            if key in pubs:
                omitted["repeated D2_RECV_WAITER_PUBLISH (tid, endpoint) pairs"] = \
                    omitted.get("repeated D2_RECV_WAITER_PUBLISH (tid, endpoint) pairs", 0) + 1
                continue
            pubs.add(key)
            kept.append(line)
        elif line.startswith("USER_LOG "):
            m = re.match(r"USER_LOG tid=\d+ msg=(\S+)", line)
            tag = (m.group(1) + " ") if m else ""
            if tag.startswith(USER_TAGS) and not tag.startswith(USER_SKIP):
                kept.append(line)
    header = [
        f"# VFS-RING1 recovery workload fixture: {title}",
        f"# source: {source}",
        f"# source sha256 (decompressed boot.log): {sha}",
        "# selection: vfs-ring1r/tools/extract_workload_fixture.py (evidence branch); every kept line "
        "is verbatim, CR removed.",
        "# omitted: " + " ".join(f"{k}: {v}" for k, v in sorted(omitted.items())),
    ]
    with open(out, "w") as fh:
        fh.write("\n".join(header + kept) + "\n")
    print(f"{out}: {len(kept)} lines kept; source sha256 {sha}")


if __name__ == "__main__":
    if len(sys.argv) != 5:
        sys.exit(__doc__)
    main(*sys.argv[1:])
