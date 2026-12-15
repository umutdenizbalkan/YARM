#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""RISCV-CENSUS2 — add to a RISC-V workload fixture the verbatim lines of its OWN source boot that
the census's identity checks read, and nothing else.

usage: augment_fixture.py FIXTURE SOURCE_LOG(.gz)

The fixture's header names its source and that source's sha256 (of the decompressed boot.log). The
source must match it. Every line the fixture already keeps stays, in order. From the source, these
lines are added in their source order:
* SPAWN_THREAD_SPLIT_OK;
* VFS_SRV_ENTRY, VFS_LANE_START and VFS_MOUNT_LANE;
* REPLY_CAP_RANK_SEAM_BEGIN and DISPATCH_POST_WORK_DONE/FAIL kind=blocked_waiter_reply_cap;
* EXIT_TASK_* and QUEUE_ADVANCING_DISPATCH_DEFERRED reason=exit_current_task_switch_required;
* RISCV_SPLIT_FINALIZE_OK;
* the first D2_RECV_WAITER_PUBLISH of each (tid, endpoint) pair.
The fixture is selected again in source order: a source line is kept while the fixture still holds
an unused copy of it, or when it belongs to one of the added classes. The script then checks that
dropping the added lines gives back exactly the old fixture body."""
import gzip
import hashlib
import re
import sys
from collections import Counter

ADD = ("SPAWN_THREAD_SPLIT_OK ", "REPLY_CAP_RANK_SEAM_BEGIN ", "DISPATCH_POST_WORK_DONE kind=blocked_waiter_reply_cap",
       "DISPATCH_POST_WORK_FAIL kind=blocked_waiter_reply_cap", "EXIT_TASK_", "RISCV_SPLIT_FINALIZE_OK",
       "QUEUE_ADVANCING_DISPATCH_DEFERRED reason=exit_current_task_switch_required")
TAGS = re.compile(r"USER_LOG tid=\d+ msg=(VFS_SRV_ENTRY|VFS_LANE_START|VFS_MOUNT_LANE)(?: |$)")


def main(fix, src):
    text = open(fix).read().split("\n")
    head = [x for x in text if x.startswith("#")]
    body = [x for x in text if x and not x.startswith("#")]
    want = re.search(r"sha256[^:]*: ([0-9a-f]{64})", "\n".join(head)).group(1)
    raw = (gzip.open if src.endswith(".gz") else open)(src, "rb").read()
    got = hashlib.sha256(raw).hexdigest()
    if got != want:
        sys.exit(f"source sha256 {got} is not the fixture's {want}")
    lines = [x for x in raw.decode("utf-8", "replace").replace("\r", "\n").split("\n") if x]
    left = Counter(body)
    pairs = set()
    out, kept, added = [], [], Counter()
    for x in lines:
        d2 = x.startswith("D2_RECV_WAITER_PUBLISH ")
        pair = None
        if d2:
            f = dict(re.findall(r"(\w+)=(\S+)", x))
            pair = (f.get("tid"), f.get("endpoint"))
        if left[x] > 0:
            left[x] -= 1
            out.append(x)
            kept.append(x)
            if d2:
                pairs.add(pair)
            continue
        cls = next((p for p in ADD if x.startswith(p)), None)
        if cls is None and TAGS.search(x):
            cls = TAGS.search(x).group(1)
        if cls is None and d2 and pair not in pairs:
            pairs.add(pair)
            cls = "D2_RECV_WAITER_PUBLISH"
        if cls is not None:
            out.append(x)
            added[cls] += 1
    if +left or kept != body:
        sys.exit(f"{sum(left.values())} fixture lines are not in the source in fixture order")
    note = ("# augmented: RISCV-CENSUS2 riscv-census2/tools/augment_fixture.py (wip/riscv-census2-evidence) added "
            "these verbatim lines of the same source, in source order: "
            + " ".join(f"{k}={v}" for k, v in sorted(added.items())))
    open(fix, "w").write("\n".join(head + [note] + out) + "\n")
    print(f"{fix}: {len(body)} -> {len(out)} lines; {note[2:]}")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
