#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""CI-RESTORE1: controls for the CI gates themselves.

Each case changes a temporary copy of the tree (never the tree), runs one gate there, and requires
the exact outcome: the clean copy passes, the intended violation is named, and a missing tool or
input fails by name instead of reading as "no match". The last group does the same for the test
runner, on a tiny crate.

  python3 -I scripts/ci/test-ci-guards.py
"""
import os
import re
import shutil
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
TREE = (".github", "Cargo.toml", "Cargo.lock", "README.md", "crates", "doc", "scripts", "src")
ARCH = ["bash", "scripts/check-kernel-arch-boundary.sh"]
SERVICE = ["bash", "scripts/check-service-arch-boundary.sh"]
OWNER = ["bash", "scripts/check-service-domain-ownership.sh"]
FREEZE = ["bash", "scripts/check-boundary-milestone-freeze.sh"]
ROADMAP = ["bash", "scripts/check-roadmap-readiness.sh"]
FLOWS = ["bash", "scripts/check-ci-workflow-enforcement.sh"]
JOBS = ["python3", "-I", "scripts/ci/check-workflows.py"]
MARKER = ["bash", "scripts/phase4-ui-smoke-marker.sh"]
PROVISION = ["bash", "scripts/ci/provision-ripgrep.sh", "--no-install"]
COMPAT = ".github/workflows/compat-gates.yml"
SMOKE = ".github/workflows/core-qemu-smoke.yml"
NETMGR = "crates/yarm-network-servers/src/network/netmgr/service.rs"
RG_STEP = "      - name: provision and verify ripgrep\n        run: scripts/ci/provision-ripgrep.sh\n"


def add(path, text):
    def change(tree):
        with open(os.path.join(tree, path), "a", encoding="utf-8") as f:
            f.write(text)
    return change


def swap(path, old, new, at_least=1):
    def change(tree):
        p = os.path.join(tree, path)
        with open(p, encoding="utf-8") as f:
            s = f.read()
        assert s.count(old) >= at_least, f"control target absent from {path}: {old!r}"
        with open(p, "w", encoding="utf-8") as f:
            f.write(s.replace(old, new, 1))
    return change


def drop(path):
    def change(tree):
        p = os.path.join(tree, path)
        shutil.rmtree(p) if os.path.isdir(p) else os.remove(p)
    return change


def empty_dir(path):
    def change(tree):
        drop(path)(tree)
        os.makedirs(os.path.join(tree, path))
    return change


def job_swap(job, old, new, workflow=COMPAT):
    def change(tree):
        p = os.path.join(tree, workflow)
        with open(p, encoding="utf-8") as f:
            head, tail = f.read().split(f"\n  {job}:\n")
        own = re.split(r"\n  [\w-]+:\n", tail)[0]
        assert old in own, f"{job} has no {old!r}"
        with open(p, "w", encoding="utf-8") as f:
            f.write(f"{head}\n  {job}:\n{tail.replace(old, new, 1)}")
    return change


# (name, command, change, environment, exit is zero, text the output must contain)
NO_RG, BROKEN_RG = "no-rg", "broken-rg"
CASES = [
    ("arch clean", ARCH, None, None, True, "[ok] kernel/arch boundary checks passed"),
    ("arch: forbidden IPC_REGISTER_WORDS", ARCH, add("src/kernel/ipc.rs", "pub const IPC_REGISTER_WORDS: usize = 4;\n"), None, False, "IPC_REGISTER_WORDS"),
    ("arch: the same violation without rg", ARCH, add("src/kernel/ipc.rs", "pub const IPC_REGISTER_WORDS: usize = 4;\n"), NO_RG, False, "SEARCH-TOOL"),
    ("arch: no rg", ARCH, None, NO_RG, False, "SEARCH-TOOL"),
    ("arch: rg that errors", ARCH, None, BROKEN_RG, False, "SEARCH-"),
    ("arch: missing input", ARCH, drop("src/kernel/lock.rs"), None, False, "SEARCH-INPUT: missing file: src/kernel/lock.rs"),
    ("service clean", SERVICE, None, None, True, "[ok]"),
    ("service: a kernel type in a server binary", SERVICE, add("crates/yarm-fs-servers/src/bin/fat_srv.rs", "use yarm::kernel::boot::KernelState;\n"), None, False, "fat_srv.rs"),
    ("service: no rg", SERVICE, None, NO_RG, False, "SEARCH-TOOL"),
    ("service: missing server directory", SERVICE, drop("crates/yarm-fs-servers/src/bin"), None, False, "SEARCH-INPUT: no service binaries in crates/yarm-fs-servers/src/bin"),
    ("freeze clean", FREEZE, None, None, True, "[ok]"),
    ("freeze: no rg", FREEZE, None, NO_RG, False, "SEARCH-TOOL"),
    ("roadmap clean", ROADMAP, None, None, True, "[ok]"),
    ("roadmap: no rg", ROADMAP, None, NO_RG, False, "SEARCH-TOOL"),
    ("roadmap: missing document", ROADMAP, drop("doc/PHASE_GATES.md"), None, False, "missing required phase-gates doc: doc/PHASE_GATES.md"),

    ("ownership clean", OWNER, None, None, True, "[ok]"),
    ("ownership: FS internal in a network server", OWNER, add(NETMGR, "use yarm_fs_servers::fs::ramfs::service::RamFs;\n"), None, False, NETMGR),
    ("ownership: the same through an alias", OWNER, add(NETMGR, "use yarm_fs_servers as storage;\n"), None, False, NETMGR),
    ("ownership: the same in a group", OWNER, add(NETMGR, "use {core::fmt, yarm_fs_servers::{fs::{ramfs}}};\n"), None, False, NETMGR),
    ("ownership: prose is not an import", OWNER, add(NETMGR, "// yarm_fs_servers::fs is another domain\nconst D: &str = \"yarm_fs_servers::fs\";\n"), None, True, "[ok]"),
    ("ownership: a new manifest edge", OWNER, swap("crates/yarm-network-servers/Cargo.toml", "[dependencies]\n", "[dependencies]\nstorage = { package = \"yarm-fs-servers\", path = \"../yarm-fs-servers\" }\n"), None, False, "yarm-network-servers"),
    ("ownership: a driver reaching past the devfs entry", OWNER, add("crates/yarm-driver-servers/src/bin/console_driver.rs", "use yarm_fs_servers::fs::devfs::service::DevFs;\n"), None, False, "console_driver.rs"),
    ("ownership: an exception no longer used", OWNER, swap("crates/yarm-driver-servers/src/bin/console_driver.rs", "run_devfs", "run_other"), None, False, "console_driver.rs"),
    ("ownership: missing crate", OWNER, drop("crates/yarm-ui-servers"), None, False, "OWNERSHIP-INPUT"),
    ("ownership: empty source set", OWNER, empty_dir("crates/yarm-ui-servers/src"), None, False, "OWNERSHIP-INPUT"),

    ("workflows clean", FLOWS, None, None, True, "[ok] CI workflow enforcement checks passed"),
    ("workflows: no rg", FLOWS, None, NO_RG, False, "SEARCH-TOOL"),
    ("workflows: missing workflow", FLOWS, drop(COMPAT), None, False, "missing workflow: .github/workflows/compat-gates.yml"),
    ("workflows: rg not provisioned", JOBS, job_swap("roadmap-readiness-check", RG_STEP, ""), None, False, "RG: .github/workflows/compat-gates.yml job roadmap-readiness-check"),
    ("workflows: rg not provisioned, indirect use", JOBS, job_swap("phase5-boundary-gates", RG_STEP, ""), None, False, "RG: .github/workflows/compat-gates.yml job phase5-boundary-gates"),
    ("workflows: a filtered cargo test", JOBS, job_swap("storage-contract-fast-lane", "run: scripts/storage-contract-fast-lane.sh", "run: cargo test -q some::name"), None, False, "FILTER: "),
    ("workflows: a filtered cargo test in a script", JOBS, add("scripts/phase2-driver-gates.sh", "cargo test -q -p yarm --lib some::name -- --nocapture\n"), None, False, "FILTER: "),
    ("workflows: a pipe that hides a failure", JOBS, job_swap("core-profile", "scripts/ci/ignored-tests.txt", "scripts/ci/ignored-tests.txt | tee log"), None, False, "PIPE: "),
    ("workflows: a script without pipefail", JOBS, swap("scripts/phase2-driver-gates.sh", "set -euo pipefail", "set -eu"), None, False, "PIPE: "),
    ("workflows: a discarded failure", JOBS, job_swap("roadmap-readiness-check", "run: scripts/check-roadmap-readiness.sh", "run: scripts/check-roadmap-readiness.sh || true"), None, False, "MASK: "),
    ("workflows: continue-on-error", JOBS, job_swap("core-profile", "    steps:\n", "    continue-on-error: true\n    steps:\n"), None, False, "MASK: "),
    ("workflows: a deleted job", JOBS, swap(COMPAT, "\n  phase4-ui-gates:\n", "\n  renamed:\n"), None, False, "JOBS: .github/workflows/compat-gates.yml has no phase4-ui-gates job"),
    ("workflows: a narrowed profile", JOBS, job_swap("core-profile", " --ignored-list", " --target lib --ignored-list"), None, False, "PROFILES: "),

    ("provision clean", PROVISION, None, None, True, "[ok] SEARCH-TOOL"),
    ("provision: no rg", PROVISION, None, NO_RG, False, "SEARCH-TOOL"),
    ("provision: rg that errors", PROVISION, None, BROKEN_RG, False, "SEARCH-TOOL"),
    ("marker: a program that prints it and fails", MARKER, None, {"UI_MARKER_COMMAND": "bash marker.sh 3"}, False, "exited with status 3"),
    ("marker: a program that prints it", MARKER, None, {"UI_MARKER_COMMAND": "bash marker.sh 0"}, True, "marker observed"),
    ("marker: a silent program", MARKER, None, {"UI_MARKER_COMMAND": "true"}, False, "did not print its boot marker"),
    ("marker: a server that does something else", ["python3", "-I", "scripts/ci/run-user-server.py", "--elf", "/bin/true"], None, None, False, "USER-SERVER"),
]



def strict_cases():
    """The strict QEMU jobs: every way found to keep one green without its verdict."""
    wrong = {"x86_64": "riscv64", "aarch64": "x86_64", "riscv64": "aarch64"}
    for arch in wrong:
        job, smoke, build = f"{arch}-core-smoke-strict", f"scripts/qemu-{arch}-core-smoke.sh", f"scripts/build-qemu-{arch}-artifacts.sh"
        run, made = f"        run: {smoke}\n", f"        run: {build}\n"
        owner = f"STRICT: {SMOKE} job {job}: "
        found = f"smoke: exactly one step must run `{smoke}` and nothing else, found "
        for what, old, new, text in (
            ("QEMU_SMOKE_STRICT=0", 'QEMU_SMOKE_STRICT: "1"', 'QEMU_SMOKE_STRICT: "0"', "smoke: QEMU_SMOKE_STRICT is '0', must be '1'"),
            ("smoke replaced by echo", run, "        run: echo skipped\n", found + "0"),
            ("smoke only in a comment", run, f"        # run: {smoke}\n        run: echo {smoke}\n", found + "0"),
            ("another architecture's smoke", run, run.replace(arch, wrong[arch]), found + "0"),
            ("masked with || exit 0", run, f"        run: {smoke} || exit 0\n", found + "0"),
            ("masked with set +e", run, f"        run: |\n          set +e\n          {smoke}\n          echo done\n", found + "0"),
            ("smoke step that never runs", run, "        if: false\n" + run, "smoke: the step's keys must be name, env and run"),
            ("the same with a quoted key", run, '        "if": false\n' + run, "smoke: the step's keys must be name, env and run"),
            ("masked by continue-on-error", run, "        continue-on-error: true\n" + run, "smoke: the step's keys must be name, env and run"),
            ("an extra smoke setting", run, "          SKIP_X: \"1\"\n" + run, "smoke: SKIP_X is '1', must be None"),
            ("ARTIFACTS_STRICT=0", 'ARTIFACTS_STRICT: "1"', 'ARTIFACTS_STRICT: "0"', "build: ARTIFACTS_STRICT is '0', must be '1'"),
            ("another architecture's build", made, made.replace(arch, wrong[arch]), "build: exactly one step must run"),
            ("a step between build and smoke", made, made + "      - name: swap\n        run: echo other\n", "the smoke must be the step right after the build"),
            ("a job condition", "    runs-on:", "    needs: never\n    runs-on:", "the job's keys must be"),
        ):
            yield (f"strict {arch}: {what}", FLOWS, job_swap(job, old, new, SMOKE), None, False, owner + text)
    x86 = "x86_64-core-smoke-strict"
    yield ("strict x86_64: no timer-contract witness", FLOWS, job_swap(x86, " --features timer-contract-witness", "", SMOKE),
           None, False, f"STRICT: {SMOKE} job {x86}: build: BOOTSTRAP_FEATURE_ARGS is '--no-default-features', must be")
    yield ("strict aarch64: no init check", FLOWS, job_swap("aarch64-core-smoke-strict", 'run: rg -n "YARM_INIT_DONE"', 'run: echo "YARM_INIT_DONE"', SMOKE),
           None, False, "a plain step after the smoke must run `rg -n \"YARM_INIT_DONE\"")
    yield ("strict: no dispatch trigger", FLOWS, swap(SMOKE, "  workflow_dispatch:\n", ""), None, False, "must run on workflow_dispatch")
    yield ("strict: workflow-wide env", FLOWS, swap(SMOKE, "jobs:\n  x86", "env:\n  A: \"1\"\n\njobs:\n  x86"), None, False, "sets workflow-wide env")


CASES += strict_cases()

CRATE = {
    "Cargo.toml": '[package]\nname = "probe"\nversion = "0.0.0"\nedition = "2021"\n[workspace]\n',
    "tests/other.rs": "#[test]\nfn elsewhere() {}\n",
    "tests/empty.rs": "",
    "src/lib.rs": """
#[cfg(test)]
mod t {
    use std::sync::atomic::{AtomicU32, Ordering};
    // The shape of the hosted kernel's instability: one process-wide resource, two tests that each
    // assume they own it. In one process the second always fails; the runner isolates them.
    static SHARED: AtomicU32 = AtomicU32::new(0);
    #[test] fn owner_a() { assert_eq!(SHARED.fetch_add(1, Ordering::SeqCst), 0); }
    #[test] fn owner_b() { assert_eq!(SHARED.fetch_add(1, Ordering::SeqCst), 0); }
    #[test] fn passes() {}
    #[test] fn passes_too() {}
    #[test] #[ignore] fn skipped() {}
}
""",
    "fail/tests.rs": """
#[test] fn good() {}
#[test] fn bad() { panic!("wanted") }
#[test] fn quits_early() { std::process::exit(0) }
#[test] fn hangs() { std::thread::sleep(std::time::Duration::from_secs(600)) }
""",
}
RUNNER = ["python3", "-I", os.path.join(ROOT, "scripts/ci/verified-tests.py")]
LIB = ["--package", "probe", "--target", "lib"]
FAIL = ["--package", "probe", "--target", "test:fail"]
RUNS = [
    ("runner: named tests", ["cases", *LIB, "t::passes", "t::passes_too"], True, "selected=2 passed=2 ignored=0 failed=0"),
    ("runner: a misspelled name", ["cases", *LIB, "t::passess"], False, "has no test 't::passess'"),
    ("runner: one missing name of two", ["cases", *LIB, "t::passes", "t::gone"], False, "has no test 't::gone'"),
    ("runner: a prefix is not a test", ["cases", *LIB, "t"], False, "has no test 't'"),
    ("runner: no names", ["cases", *LIB], False, "empty selection"),
    ("runner: an ignored test", ["cases", *LIB, "t::skipped"], False, "is ignored"),
    ("runner: the wrong target", ["cases", *LIB, "elsewhere"], False, "has no test 'elsewhere'"),
    ("runner: a missing target", ["cases", "--package", "probe", "--target", "test:nowhere", "x"], False, "build failed"),
    ("runner: a missing package", ["cases", "--package", "nowhere", "--target", "lib", "x"], False, "no such package"),
    ("runner: a failing test", ["cases", *FAIL, "good", "bad"], False, "selected=2 passed=1 ignored=0 failed=1"),
    ("runner: a process that ends early with status 0", ["cases", *FAIL, "quits_early"], False, "failed=1"),
    ("runner: a hanging test", ["cases", "--timeout", "2", *FAIL, "hangs"], False, "failed=1"),
    ("runner: an empty suite", ["suite", "--package", "probe", "--target", "test:empty"], False, "zero tests selected"),
    ("runner: an unlisted ignored test", ["suite", *LIB], False, "ignored but not on the ignored list: lib t::skipped"),
    ("runner: tests that share a resource pass alone", ["suite", *LIB, "--target", "test:other", "--target", "test:empty", "--ignored-list", "ignored"], True, "selected=5 passed=5 ignored=1 failed=0"),
    ("runner: a stale ignored entry", ["suite", *LIB, "--ignored-list", "stale"], False, "on the ignored list but not ignored here: lib t::passes"),
    ("runner: one failing binary does not hide another", ["suite", "--package", "probe", "--timeout", "2", "--ignored-list", "ignored"], False, "selected=9 passed=6 ignored=1 failed=3"),
]


def tool_path(tmp, kind):
    """A PATH with every current tool but rg (or with an rg that only ever errors)."""
    d = os.path.join(tmp, kind)
    os.makedirs(d)
    for src in os.environ["PATH"].split(os.pathsep):
        for name in os.listdir(src) if os.path.isdir(src) else ():
            if name != "rg" and not os.path.lexists(os.path.join(d, name)):
                os.symlink(os.path.join(src, name), os.path.join(d, name))
    if kind == BROKEN_RG:
        with open(os.path.join(d, "rg"), "w", encoding="utf-8") as f:
            f.write("#!/bin/sh\necho 'rg: simulated error' >&2\nexit 2\n")
        os.chmod(os.path.join(d, "rg"), 0o755)
    return d


def main():
    failed = []

    def judge(name, want_ok, text, p):
        out = p.stdout + p.stderr
        good = (p.returncode == 0) == want_ok and text in out
        print(f"[{'ok' if good else 'fail'}] CONTROL {name}: status={p.returncode}")
        if not good:
            failed.append(name)
            print("\n".join("    " + x for x in out.splitlines()[-15:]))

    with tempfile.TemporaryDirectory() as tmp:
        paths = {k: tool_path(tmp, k) for k in (NO_RG, BROKEN_RG)}

        def gate(numbered):
            n, (name, cmd, change, env, want_ok, text) = numbered
            tree = os.path.join(tmp, f"case{n}")
            os.makedirs(tree)
            for item in TREE:
                src, dst = os.path.join(ROOT, item), os.path.join(tree, item)
                shutil.copytree(src, dst, ignore=shutil.ignore_patterns("target")) if os.path.isdir(src) \
                    else shutil.copy2(src, dst)
            with open(os.path.join(tree, "marker.sh"), "w", encoding="utf-8") as f:
                f.write("echo 'USER_LOG [ui] boot-to-shell marker'; exit $1\n")
            if change:
                change(tree)
            e = dict(os.environ)
            if isinstance(env, dict):
                e.update(env)
            elif env:
                e["PATH"] = paths[env]
            p = subprocess.run(cmd, cwd=tree, env=e, capture_output=True, text=True)
            shutil.rmtree(tree)
            return name, want_ok, text, p

        with ThreadPoolExecutor(os.cpu_count() or 1) as pool:
            for r in pool.map(gate, enumerate(CASES)):
                judge(*r)

        crate = os.path.join(tmp, "probe")
        for path, text in CRATE.items():
            path = os.path.join(crate, path.replace("fail/tests.rs", "tests/fail.rs"))
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as f:
                f.write(text)
        for name, text in (("ignored", "lib t::skipped\n"), ("stale", "lib t::skipped\nlib t::passes\n")):
            with open(os.path.join(crate, name), "w", encoding="utf-8") as f:
                f.write(text)
        env = dict(os.environ, CARGO_TARGET_DIR=os.path.join(tmp, "target"))
        shared = subprocess.run(["cargo", "test", "-q", "--lib", "--", "owner_"], cwd=crate, env=env, capture_output=True, text=True)
        judge("runner: the same two tests in one process fail", False, "1 passed; 1 failed", shared)
        nothing = subprocess.run(["cargo", "test", "-q", "--lib", "t::passess"], cwd=crate, env=env, capture_output=True, text=True)
        judge("runner: plain cargo test accepts the misspelled name", True, "0 passed; 0 failed", nothing)
        for name, args, want_ok, text in RUNS:
            judge(name, want_ok, text, subprocess.run(RUNNER + args, cwd=crate, env=env, capture_output=True, text=True))

    total = len(CASES) + len(RUNS) + 2
    print(f"CI_GUARD_CONTROLS cases={total} failed={len(failed)} result={'fail' if failed else 'ok'}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
