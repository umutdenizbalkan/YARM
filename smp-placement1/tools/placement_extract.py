#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""SMP-PLACEMENT1 — compact placement facts from one archived boot log (stdin, plain text).

What it reads (and only that):
* CPU admission: `*_AP_SCHED_ADMITTED`, `*_ADMISSION_REFUSED`, `*_UNADMITTED`/park lines.
* Task identities and their creator:
  - bootstrap TIDs 1 (init), 2 (supervisor), 3 (PM);
  - `SPAWN_FROM_MO_OK image_id spawned_tid` (NR 29), with its image's name;
  - `SPAWN_THREAD_SPLIT_OK parent_tid tid` (NR 11);
  - `FORK_TXN_COMMITTED parent child` (NR 12);
  - VFS's dispatcher (`VFS_SRV_ENTRY`) and its lanes (`VFS_LANE_START`).
* Actual dispatch CPU per task: a queue-advance record that NAMES the selected task on the CPU
  that selected it (`*_DEQUEUE_OK cpu=C incoming|tid=T`, `D2_RECV_GENUINE_DISPATCH_DONE
  result=switch cpu=C incoming=T`). These are the scheduler's own selection records, printed by
  the selecting CPU about its own selection. They are not syscall markers about another task.
  The home is never printed in production; a task dispatched on exactly one CPU had that CPU as
  its home (SC-CPU-2: no migration), and a task seen on two CPUs would contradict it.

It does NOT infer utilization: counts are selection events, not time.
"""
import collections
import json
import re
import sys

KV = re.compile(r"(\w+)=(\S+)")
USER = re.compile(r"USER_LOG tid=(\d+) msg=(\S+)(.*)")
NAME = re.compile(r"^([A-Z][A-Z0-9_]{3,})")
ADMIT = re.compile(r"([A-Z0-9]+_AP_SCHED_ADMITTED\b.*)")
IMAGES = {"7": "driver_manager", "8": "blkcache", "9": "virtio_blk", "11": "ramfs", "12": "ext4",
          "14": "pm_refusal_fixture"}


def main():
    role = {"1": "init", "2": "supervisor", "3": "pm"}
    creator = {"1": "boot", "2": "boot", "3": "boot"}
    klass = {}
    first_msg = {}
    disp = collections.defaultdict(collections.Counter)
    admission, refused = [], []
    selections = collections.Counter()
    sched_cfg = []
    lines = 0
    for raw in sys.stdin.buffer:
        lines += 1
        x = raw.decode("utf-8", "replace").rstrip("\n")
        u = USER.match(x)
        if u:
            tid, tag, rest = u.groups()
            first_msg.setdefault(tid, tag[:48])
            f = dict(KV.findall(rest))
            if tag == "VFS_SRV_ENTRY":
                role[tid] = "vfs_dispatcher"
            elif tag == "VFS_LANE_START" and "tid" in f:
                role[f["tid"]] = f"vfs_lane{f.get('lane', '?')}"
            continue
        a = ADMIT.search(x)
        if a:
            # The x86 AP line can follow unflushed console bytes on the same line.
            admission.append(a.group(1)[:200])
            continue
        n = NAME.match(x)
        if not n:
            continue
        name = n.group(1)
        if name in ("YARM_SCHED_PROFILE", "YARM_SCHED_BUDGET"):
            sched_cfg.append(x[:160])
            continue
        if "ADMISSION_REFUSED" in name or "UNADMITTED" in name:
            refused.append(x[:200])
            continue
        f = dict(KV.findall(x))
        if name == "SPAWN_RESERVE_OK" and "tid" in f:
            klass.setdefault(f["tid"], f.get("class", "?"))
        if name == "SPAWN_IMAGE_PROVISIONED" and "tid" in f and "path" in f:
            role.setdefault(f["tid"], f["path"].rsplit("/", 1)[-1])
        if name == "SPAWN_FROM_MO_OK":
            t = f.get("spawned_tid")
            role.setdefault(t, IMAGES.get(f.get("image_id"), "image" + str(f.get("image_id"))))
            creator[t] = "nr29"
        elif name == "SPAWN_THREAD_SPLIT_OK" and f.get("result") == "ok":
            t = f.get("tid")
            role.setdefault(t, f"thread_of_{f.get('parent_tid')}")
            creator[t] = "nr11"
        elif name == "FORK_TXN_COMMITTED":
            t = f.get("child_tid")
            role.setdefault(t, f"fork_of_{f.get('parent_tid')}")
            creator[t] = "nr12"
        elif (name.endswith("_DEQUEUE_OK") or
              (name == "D2_RECV_GENUINE_DISPATCH_DONE" and f.get("result") == "switch")):
            cpu = f.get("cpu")
            t = f.get("incoming", f.get("tid"))
            if cpu is None or t is None or not t.isdigit():
                continue
            disp[t][cpu] += 1
            selections[cpu] += 1
    tasks = {}
    for t in sorted(set(disp) | set(role), key=lambda s: int(s) if s.isdigit() else 1 << 60):
        cpus = disp.get(t, {})
        tasks[t] = {"role": role.get(t, "?"), "creator": creator.get(t, "?"),
                    "class": klass.get(t, "?"), "first_user_msg": first_msg.get(t, ""),
                    "dispatch_cpus": dict(sorted(cpus.items()))}
    multi = [t for t, v in tasks.items() if len(v["dispatch_cpus"]) > 1]
    off0 = [t for t, v in tasks.items() if any(c != "0" for c in v["dispatch_cpus"])]
    out = {"lines": lines, "sched_config": sched_cfg,
           "dispatch_records_present": bool(selections), "spawn_classes": dict(collections.Counter(klass.values())), "admitted": admission, "admission_refused": refused,
           "selections_by_cpu": dict(sorted(selections.items())),
           "tasks_dispatched_off_cpu0": {t: tasks[t]["role"] for t in off0},
           "tasks_on_more_than_one_cpu": multi, "tasks": tasks}
    json.dump(out, sys.stdout, indent=1, sort_keys=False)
    print()


if __name__ == "__main__":
    main()
