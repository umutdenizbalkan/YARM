#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""Run Rust tests and prove which ones ran.

`cargo test NAME` succeeds when NAME selects nothing, `cargo test` stops at the first failing test
binary, and every test of a binary shares one process. This runner builds the requested targets,
lists what each binary really contains, and runs every selected test ALONE IN ITS OWN PROCESS
(`--exact NAME`), several processes at a time. It passes only if each selected test reported exactly
one pass of its own.

Why a process per test: the hosted kernel is a process-wide singleton, as on the machine (page-table
and frame pools, per-CPU deferral slots, ack stores, one-shot latches, fault-injection switches).
Two tests in one process share it, whichever of them resets it. A process is the smallest scope that
owns all of it, covering set-up, use and teardown together. Threads a test starts stay inside it.

  verified-tests.py cases --package P [--features F] --target lib|test:NAME|bin:NAME TEST…
      Run exactly the named tests (full paths). A name that target does not contain, an ignored test
      or an empty selection fails.
  verified-tests.py suite --package P [--features F] [--target …]… [--ignored-list FILE]
      Run every test of the package: all its test targets (or the given ones), then its doctests.
      Every target Cargo declares must yield a binary, one binary's failure does not hide the others,
      and the ignored tests must be exactly those in FILE (`<target> <test>` lines; none by default).

Common options: --jobs N (default: CPUs), --timeout S per test (default 900).
The last line is `VERIFIED_TESTS mode=… package=… targets=N selected=N passed=N ignored=N failed=N
result=ok|fail`. Exit 0 only for result=ok.
"""
import argparse
import json
import os
import re
import subprocess
import sys
import threading
import time
import tomllib
from concurrent.futures import ThreadPoolExecutor

SUMMARY = re.compile(r"^test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; (\d+) filtered out", re.M)
CARGO = os.environ.get("CARGO", "cargo")


class Fatal(Exception):
    pass


def tail(text, lines=60):
    return "\n".join(text.rstrip().splitlines()[-lines:])


def package_meta(name):
    p = subprocess.run([CARGO, "metadata", "--no-deps", "--format-version", "1"], capture_output=True, text=True)
    if p.returncode:
        raise Fatal(f"cargo metadata failed:\n{tail(p.stderr)}")
    meta = json.loads(p.stdout)
    for pkg in meta["packages"]:
        if pkg["name"] == name:
            return pkg, meta["workspace_root"]
    raise Fatal(f"no such package: {name}")


def target_label(target):
    kind = target["kind"][0]
    if kind in ("lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"):
        return "lib"
    return f"{kind}:{target['name']}"


def select_args(label):
    kind, _, name = label.partition(":")
    if label == "lib":
        return ["--lib"]
    if kind in ("test", "bin", "example", "bench") and name:
        return [f"--{kind}", name]
    raise Fatal(f"bad target {label!r} (want lib, test:NAME or bin:NAME)")


def build(pkg, features, labels):
    """{label: executable} for the wanted targets, from Cargo's own build messages."""
    cmd = [CARGO, "test", "-p", pkg["name"], "--no-run", "--message-format=json-render-diagnostics"]
    if features:
        cmd += ["--features", features]
    for label in labels:
        cmd += select_args(label)
    p = subprocess.run(cmd, stdout=subprocess.PIPE, text=True)
    if p.returncode:
        raise Fatal(f"build failed (cargo exited {p.returncode}): {' '.join(cmd)}")
    exes = {}
    for line in p.stdout.splitlines():
        if not line.startswith("{"):
            continue
        m = json.loads(line)
        if m.get("reason") == "compiler-artifact" and m["profile"]["test"] and m.get("executable") \
                and m["manifest_path"] == pkg["manifest_path"]:
            exes[target_label(m["target"])] = m["executable"]
    missing = [x for x in labels if x not in exes]
    if missing:
        raise Fatal(f"no test binary was built for: {', '.join(missing)}")
    return {x: exes[x] for x in labels}


def test_env(pkg, root):
    """What `cargo test` gives a test binary beyond the inherited environment."""
    env = dict(os.environ, CARGO=CARGO, CARGO_MANIFEST_DIR=os.path.dirname(pkg["manifest_path"]),
               CARGO_MANIFEST_PATH=pkg["manifest_path"], CARGO_PKG_NAME=pkg["name"], CARGO_PKG_VERSION=pkg["version"])
    config = os.path.join(root, ".cargo", "config.toml")
    if os.path.exists(config):
        with open(config, "rb") as f:
            for k, v in tomllib.load(f).get("env", {}).items():
                if not isinstance(v, str):
                    raise Fatal(f"{config}: unsupported [env] entry {k}")
                env.setdefault(k, v)
    return env


def listing(exe, env, cwd, ignored):
    cmd = [exe, "--list", "--format", "terse"] + (["--ignored"] if ignored else [])
    p = subprocess.run(cmd, capture_output=True, text=True, env=env, cwd=cwd)
    if p.returncode:
        raise Fatal(f"{' '.join(cmd)} exited {p.returncode}:\n{tail(p.stderr)}")
    names = []
    for line in p.stdout.splitlines():
        if line.endswith(": test"):
            names.append(line[: -len(": test")])
        elif line.strip() and not line.endswith(": benchmark"):
            raise Fatal(f"{exe}: unexpected listing line {line!r}")
    if len(set(names)) != len(names):
        raise Fatal(f"{exe}: duplicate test names")
    return names


def run_one(exe, name, env, cwd, timeout):
    """(ok, reason, output, seconds)"""
    start = time.monotonic()
    try:
        p = subprocess.run([exe, "--exact", name, "--test-threads=1"], stdout=subprocess.PIPE,
                           stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, env=env, cwd=cwd, timeout=timeout)
        out, rc = p.stdout.decode("utf-8", "replace"), p.returncode
    except subprocess.TimeoutExpired as e:
        return False, f"timed out after {timeout}s", (e.stdout or b"").decode("utf-8", "replace"), time.monotonic() - start
    took = time.monotonic() - start
    if rc:
        return False, f"exit status {rc}", out, took
    # The harness prints its summary last. A test's own output may contain another one (it may run
    # a test binary itself), so only the final summary is this process's.
    found = list(SUMMARY.finditer(out))
    if not found:
        return False, "no test summary (incomplete output)", out, took
    status, passed, failed, ignored = found[-1].group(1), *map(int, found[-1].group(2, 3, 4))
    if (status, passed, failed, ignored) != ("ok", 1, 0, 0):
        return False, f"summary is not one pass: {found[-1].group(0)}", out, took
    if out[found[-1].end():].count("\n") > 2:
        return False, "output after the test summary", out, took
    return True, "", out, took


def run_all(work, env, cwd, jobs, timeout):
    """work: [(label, exe, name)]. Every item is run and accounted for."""
    results, lock = {}, threading.Lock()

    def task(item):
        label, exe, name = item
        r = run_one(exe, name, env, cwd, timeout)
        with lock:
            results[(label, name)] = r
            if not r[0]:
                print(f"\n---- FAILED {label} {name}: {r[1]}\n{tail(r[2])}\n", flush=True)

    with ThreadPoolExecutor(jobs) as pool:
        for f in [pool.submit(task, w) for w in work]:
            f.result()
    if len(results) != len(work):
        raise Fatal(f"{len(work)} tests selected, {len(results)} accounted for")
    return results


def doctests(pkg, features):
    """The package's doctests, through rustdoc; (passed, ignored, ok). It has no process sharing."""
    cmd = [CARGO, "test", "-p", pkg["name"], "--doc"] + (["--features", features] if features else [])
    p = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    found = SUMMARY.findall(p.stdout)
    ok = p.returncode == 0 and bool(found) and all(s[0] == "ok" and s[2] == "0" for s in found)
    if not ok:
        print(f"\n---- FAILED doctests: exit status {p.returncode}\n{tail(p.stdout)}\n", flush=True)
    return sum(int(s[1]) for s in found), sum(int(s[3]) for s in found), ok


def read_ignored(path):
    if not path:
        return set()
    with open(path, encoding="utf-8") as f:
        rows = [line.split() for line in f if line.strip() and not line.startswith("#")]
    if any(len(r) != 2 for r in rows):
        raise Fatal(f"{path}: every line must be `<target> <test>`")
    return {tuple(r) for r in rows}


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("mode", choices=("cases", "suite"))
    ap.add_argument("--package", required=True)
    ap.add_argument("--features", default="")
    ap.add_argument("--target", action="append", default=[])
    ap.add_argument("--ignored-list")
    ap.add_argument("--jobs", type=int, default=os.cpu_count() or 1)
    ap.add_argument("--timeout", type=int, default=900)
    ap.add_argument("tests", nargs="*")
    a = ap.parse_args(argv)
    stats = dict(targets=0, selected=0, passed=0, ignored=0, failed=0)
    start, ok = time.monotonic(), False
    try:
        ok = run(a, stats)
    except Fatal as e:
        print(f"[fail] VERIFIED-TESTS: {e}")
    print(f"VERIFIED_TESTS mode={a.mode} package={a.package} features={a.features or 'default'} "
          + " ".join(f"{k}={v}" for k, v in stats.items())
          + f" seconds={time.monotonic() - start:.0f} result={'ok' if ok else 'fail'}")
    return 0 if ok else 1


def run(a, stats):
    pkg, root = package_meta(a.package)
    env, cwd = test_env(pkg, root), os.path.dirname(pkg["manifest_path"])
    ok = True
    if a.mode == "cases":
        if len(a.target) != 1:
            raise Fatal("cases needs exactly one --target")
        if not a.tests:
            raise Fatal("no tests named: an empty selection proves nothing")
        if len(set(a.tests)) != len(a.tests):
            raise Fatal("a test is named twice")
        labels = a.target
    else:
        if a.tests:
            raise Fatal("suite takes no test names")
        labels = a.target or [target_label(t) for t in pkg["targets"] if t["test"]]
        if not labels:
            raise Fatal(f"package {a.package} declares no test targets")
    exes = build(pkg, a.features, labels)
    stats["targets"] = len(exes)

    work, found_ignored = [], set()
    for label, exe in exes.items():
        names, ignored = listing(exe, env, cwd, False), set(listing(exe, env, cwd, True))
        if a.mode == "cases":
            for t in a.tests:
                if t not in names:
                    leaf = t.rsplit("::", 1)[-1]
                    near = [n for n in names if n.rsplit("::", 1)[-1] == leaf]
                    raise Fatal(f"{a.package} {label} has no test {t!r}" + (f" (did you mean {', '.join(near)}?)" if near else ""))
                if t in ignored:
                    raise Fatal(f"{a.package} {label}: {t} is ignored, so it would prove nothing")
            names = a.tests
        else:
            found_ignored |= {(label, n) for n in ignored}
            names = [n for n in names if n not in ignored]
            print(f"[info] {label}: {len(names)} tests, {len(ignored)} ignored")
        work += [(label, exe, n) for n in names]
    stats["selected"], stats["ignored"] = len(work), len(found_ignored)
    if not work:
        raise Fatal("zero tests selected")
    if a.mode == "suite":
        allowed = {r for r in read_ignored(a.ignored_list) if r[0] in exes}
        for r in sorted(found_ignored - allowed):
            print(f"[fail] VERIFIED-TESTS: ignored but not on the ignored list: {' '.join(r)}")
            ok = False
        for r in sorted(allowed - found_ignored):
            print(f"[fail] VERIFIED-TESTS: on the ignored list but not ignored here: {' '.join(r)}")
            ok = False

    # The few long tests are integration tests and late library ones: starting the integration
    # targets first keeps a long one from running alone at the end. No test depends on order.
    work.sort(key=lambda w: w[0] == "lib")
    results = run_all(work, env, cwd, max(1, a.jobs), a.timeout)
    stats["passed"] = sum(r[0] for r in results.values())
    stats["failed"] = len(results) - stats["passed"]
    if a.mode == "cases":
        for (label, name), r in results.items():
            if r[0]:
                print(f"[ok] ran and passed: {a.package} {label} {name}")
    slowest = sorted(((r[3], k) for k, r in results.items()), reverse=True)[:3]
    print("[info] slowest: " + ", ".join(f"{k[1]} {s:.1f}s" for s, k in slowest))
    for (label, name), r in sorted(results.items()):
        if not r[0]:
            print(f"[fail] {label} {name}: {r[1]}")
    if a.mode == "suite" and "lib" in exes and any("lib" == target_label(t) and t.get("doctest") for t in pkg["targets"]):
        passed, ignored, doc_ok = doctests(pkg, a.features)
        print(f"[info] doctests: passed={passed} ignored={ignored} ok={doc_ok}")
        ok = ok and doc_ok
    return ok and stats["passed"] == stats["selected"]


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
