#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""SMP-PLACEMENT1: run placement_extract.py over a fixed sample of archived boots.

Usage: run_sample.py <yarm-repo> <out-dir>
Each log is streamed from git (`git show REF:PATH`, gunzipped when *.gz) straight into the
extractor. No boot log is copied into the evidence branch. A boot whose kernel features include
nr6-settle-witness is marked DIRECTED: its balanced-placement override (rotation, load ignored)
is a witness configuration, and its placement is never evidence of production balancing.
"""
import json
import os
import subprocess
import sys

SAMPLE = [
    # (ref, path, stage label)
    ("5c4350e", "vfs-ring1r/evidence/qual-5/W_1b_riscv64/boot.log.gz", "vfs-ring1r qual-5"),
    ("5c4350e", "vfs-ring1r/evidence/qual-5/P2_verbose_riscv64/boot.log.gz", "vfs-ring1r qual-5"),
    ("5c4350e", "vfs-ring1r/evidence/qual-5/T_settle_riscv64/boot.log.gz", "vfs-ring1r qual-5"),
    ("5c4350e", "vfs-ring1r/evidence/qual-4/W_1b_aarch64/boot.log", "vfs-ring1r qual-4"),
    ("5c4350e", "vfs-ring1r/evidence/qual-4/W_1b_x86_64/boot.log.gz", "vfs-ring1r qual-4"),
    ("5c4350e", "vfs-ring1r/evidence/qual-4/P2_verbose_aarch64/boot.log.gz", "vfs-ring1r qual-4"),
    ("5c4350e", "vfs-ring1r/evidence/qual-4/P2_verbose_x86_64/boot.log.gz", "vfs-ring1r qual-4"),
    ("5c4350e", "vfs-ring1r/evidence/qual-4/T_settle_x86_64/boot.log.gz", "vfs-ring1r qual-4"),
    ("273af9f", "vfs-fork1/evidence/q4/R_quiet_x86_64/boot.log", "vfs-fork1 q4"),
    ("273af9f", "vfs-fork1/evidence/q4/R_quiet_aarch64/boot.log", "vfs-fork1 q4"),
    ("273af9f", "vfs-fork1/evidence/q4/R_quiet_riscv64/boot.log", "vfs-fork1 q4"),
    ("8676f26a", "sched-rt1a/evidence/qual/S_gp_x86_64.boot.log.gz", "rt-sched1a qual"),
    ("8676f26a", "sched-rt1a/evidence/qual/S_rt_riscv64.boot.log.gz", "rt-sched1a qual"),
    ("356281b3", "sched-rt1b/evidence/qual/S_rtb_aarch64.boot.log.gz", "rt-sched1b qual"),
    ("356281b3", "sched-rt1b/evidence/qual/S_gpb_riscv64.boot.log.gz", "rt-sched1b qual"),
    ("7fcaee4b", "vfs-session1/evidence/dev/G5-riscv64-sync-quiet/boot.log.gz", "vfs-session1 dev"),
    ("7fcaee4b", "vfs-session1/evidence/dev/G4-aarch64-sync-quiet/boot.log.gz", "vfs-session1 dev"),
    ("39f027f4", "vfs-ring1/evidence/qual-1/W_1b_x86_64/boot.log.gz", "vfs-ring1 qual-1"),
]


def binding(repo, ref, path):
    d = os.path.dirname(path)
    cands = [d + "/artifact-binding.txt"] if path.endswith("/boot.log") or path.endswith("/boot.log.gz") \
        else [path.replace(".boot.log.gz", ".artifact-binding.txt")]
    for c in cands:
        r = subprocess.run(["git", "-C", repo, "show", f"{ref}:{c}"], capture_output=True, text=True)
        if r.returncode == 0:
            f = dict(kv.split("=", 1) for kv in r.stdout.split() if "=" in kv)
            return {"binding": c, "features": f.get("kernel_features", "?")}
    return {"binding": None, "features": "?"}


def main():
    repo, out = sys.argv[1], sys.argv[2]
    os.makedirs(out, exist_ok=True)
    here = os.path.dirname(os.path.abspath(__file__))
    rows = []
    for ref, path, stage in SAMPLE:
        name = ref + "_" + path.replace("/", "_").replace(".boot.log.gz", "").replace("_boot.log.gz", "").replace("_boot.log", "")
        show = subprocess.Popen(["git", "-C", repo, "show", f"{ref}:{path}"], stdout=subprocess.PIPE)
        src = show.stdout
        dec = None
        if path.endswith(".gz"):
            dec = subprocess.Popen(["gzip", "-dc"], stdin=show.stdout, stdout=subprocess.PIPE)
            src = dec.stdout
        ex = subprocess.run([sys.executable, "-I", os.path.join(here, "placement_extract.py")],
                            stdin=src, capture_output=True, text=True, check=True)
        show.wait()
        if dec:
            dec.wait()
        d = json.loads(ex.stdout)
        b = binding(repo, ref, path)
        directed = "nr6-settle-witness" in b["features"]
        d.update({"ref": ref, "path": path, "stage": stage, "binding": b["binding"],
                  "kernel_features": b["features"], "DIRECTED_PLACEMENT": directed})
        with open(os.path.join(out, name + ".json"), "w") as fh:
            json.dump(d, fh, indent=1)
            fh.write("\n")
        arch = "riscv64" if "riscv" in path else "aarch64" if "aarch64" in path else "x86_64"
        off0 = ",".join(f"{t}:{r}" for t, r in d["tasks_dispatched_off_cpu0"].items()) or "-"
        prof = "gp(default)"
        for c in d["sched_config"]:
            if c.startswith("YARM_SCHED_PROFILE"):
                prof = c.split()[1]
            if c.startswith("YARM_SCHED_BUDGET") and "result=enforced" in c:
                prof += "+budget"
        rows.append("\t".join([ref, path, arch, "DIRECTED" if directed else "production-placement", prof,
                               "yes" if d["dispatch_records_present"] else "NO",
                               json.dumps(d["selections_by_cpu"], sort_keys=True).replace(" ", ""),
                               str(len(d["admitted"])), str(len(d["admission_refused"])),
                               json.dumps(d["spawn_classes"], sort_keys=True).replace(" ", ""),
                               str(len(d["tasks"])), off0,
                               ",".join(d["tasks_on_more_than_one_cpu"]) or "-"]))
    with open(os.path.join(out, "SUMMARY.tsv"), "w") as fh:
        fh.write("ref\tpath\tarch\tplacement_mode\tsched_profile\tdispatch_records\tselections_by_cpu(events,not_time)\tap_admitted\tap_refused\tspawn_classes\t"
                 "tasks_seen\ttasks_dispatched_off_cpu0(tid:role)\ttasks_on_two_cpus\n")
        fh.write("\n".join(rows) + "\n")


if __name__ == "__main__":
    main()
