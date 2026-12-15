#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""IPC-SEAL1 — run seal_extract.py over the predeclared archived boot sample.

Every boot log is STREAMED from git (`git cat-file blob`), decompressed in a pipe when it is
`.gz`, and never copied into the evidence branch.  Per boot the runner also records the artifact
identity that the archive already carries (artifact-binding.txt: arch, kernel_features, source,
kernel_sha256), core-smoke.rc and the first line of any grade-*.txt, so the original verdict is
kept next to the recomputed seal.

usage: run_sample.py <repo> <sample.tsv> <out-dir>
sample.tsv columns: id <TAB> commit <TAB> path-of-boot-log-blob
"""
import concurrent.futures as cf
import json
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
EXTRACT = os.path.join(HERE, "seal_extract.py")


def git(repo, *a, check=True):
    return subprocess.run(["git", "-C", repo, *a], capture_output=True, check=check)


def sidecars(repo, commit, path):
    d = os.path.dirname(path)
    out = {}
    if os.path.basename(path) not in ("boot.log", "boot.log.gz"):
        return out  # a flat S_core_*.boot.log file has no per-boot directory
    ls = git(repo, "ls-tree", "--name-only", f"{commit}:{d}", check=False).stdout.decode().split()
    if "artifact-binding.txt" in ls:
        b = git(repo, "cat-file", "blob", f"{commit}:{d}/artifact-binding.txt").stdout.decode()
        kv = dict(re.findall(r"(\w+)=(\S+)", b))
        out["binding"] = {k: kv.get(k) for k in ("arch", "kernel_features", "initramfs_features",
                                                  "source", "kernel_sha256", "result")}
    if "core-smoke.rc" in ls:
        out["core_smoke_rc"] = git(repo, "cat-file", "blob", f"{commit}:{d}/core-smoke.rc").stdout.decode().strip()
    for g in sorted(x for x in ls if x.startswith("grade-")):
        txt = git(repo, "cat-file", "blob", f"{commit}:{d}/{g}").stdout.decode().strip().splitlines()
        out.setdefault("grades", {})[g] = (txt[-1][:160] if txt else "")
    return out


def run_one(repo, sid, commit, path):
    blob = f"{commit}:{path}"
    sha = git(repo, "rev-parse", blob, check=False).stdout.decode().strip()
    cmd = f"git -C {repo} cat-file blob {blob!r}"
    if path.endswith(".gz"):
        cmd += " | gzip -dc"
    cmd += f" | python3 -I {EXTRACT!r}"
    p = subprocess.run(["bash", "-o", "pipefail", "-c", cmd], capture_output=True)
    res = {"id": sid, "commit": commit, "path": path, "blob": sha, "rc": p.returncode}
    if p.returncode != 0:
        res["error"] = p.stderr.decode()[-400:]
    else:
        res["seal"] = json.loads(p.stdout)
    res.update(sidecars(repo, commit, path))
    return res


def main():
    repo, sample, outdir = sys.argv[1:4]
    os.makedirs(outdir, exist_ok=True)
    rows = [l.rstrip("\n").split("\t") for l in open(sample) if l.strip() and not l.startswith("#")]
    with cf.ThreadPoolExecutor(max_workers=4) as ex:
        futs = {ex.submit(run_one, repo, *r): r[0] for r in rows}
        for f in cf.as_completed(futs):
            r = f.result()
            with open(os.path.join(outdir, r["id"] + ".json"), "w") as fh:
                json.dump(r, fh, indent=1)
            s = r.get("seal", {})
            print(r["id"], r["rc"], json.dumps(s.get("seal")) if s else r.get("error", "")[:100], flush=True)


if __name__ == "__main__":
    main()
