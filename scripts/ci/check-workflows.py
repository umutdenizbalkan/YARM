#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""CI-RESTORE1: the ways a CI job can pass without checking anything, refused by name.

Called by scripts/check-ci-workflow-enforcement.sh. For every job of both workflows it follows the
job's steps into the scripts they run (by name, transitively) and requires:

  JOBS      every job of REQUIRED_JOBS exists and has steps;
  RG        a job that reaches `rg` or scripts/lib/search.sh first provisions ripgrep;
  FILTER    no step or script of a job filters `cargo test` by a test name (an empty selection
            passes): it goes through scripts/ci/verified-tests.py;
  PIPE      no step pipes a command: a step's default shell has no `pipefail`, so the pipe's last
            command decides. Scripts a job runs must set `pipefail`;
  MASK      no `continue-on-error`, no `|| true` in a step.
  PROFILES  both hosted profiles run the whole root package through the verified runner.
  STRICT    each strict QEMU job builds its own architecture with ARTIFACTS_STRICT=1 and, in the next
            step, runs that architecture's smoke with QEMU_SMOKE_STRICT=1, each as the whole command
            of a step with exactly the declared settings. x86_64 builds the timer-contract witness.

It reads the workflow text by indentation (no YAML module on a clean runner), the form both files use.
"""
import os
import re
import sys

COMPAT = ".github/workflows/compat-gates.yml"
SMOKE = ".github/workflows/core-qemu-smoke.yml"
REQUIRED_JOBS = {
    COMPAT: (
        "ci-workflow-enforcement", "arch-boundary-check", "service-boundary-check",
        "service-domain-ownership-check", "fs-runtime-entrypoint-boundary-check",
        "driver-runtime-entrypoint-boundary-check", "network-runtime-entrypoint-boundary-check",
        "ui-runtime-entrypoint-boundary-check", "phase5-boundary-gates", "tid-allocation-policy-gates",
        "roadmap-readiness-check", "phase2-driver-gates", "phase3-network-gates", "phase4-ui-gates",
        "phase4-ui-smoke-marker", "phase3-4-strict-runtime-gate", "mount-failure-matrix-sim-gate",
        "storage-contract-fast-lane", "kernel-nofp-gates", "core-profile", "posix-compat-profile",
        "control-plane-hosted-suite",
    ),
    SMOKE: (
        "x86_64-core-smoke", "x86_64-core-smoke-strict", "aarch64-core-smoke", "riscv64-core-smoke",
        "aarch64-core-smoke-strict", "riscv64-core-smoke-strict",
    ),
}
PROVISION = ("scripts/ci/provision-ripgrep.sh", "scripts/ci/provision-nofp-tools.sh")
SUITE = "python3 -I scripts/ci/verified-tests.py suite --package yarm"
PROFILES = {
    "core-profile": f"{SUITE} --ignored-list scripts/ci/ignored-tests.txt",
    "posix-compat-profile": f"{SUITE} --features posix-compat --ignored-list scripts/ci/ignored-tests.txt",
}
# job -> (architecture, its `if`, extra build settings, smoke log, steps owed after the smoke)
ON_DISPATCH = "github.event_name == 'workflow_dispatch'"
STRICT = {
    "x86_64-core-smoke-strict": ("x86_64", None, {
        "BOOTSTRAP_FEATURE_ARGS": "--no-default-features --features timer-contract-witness"}, "qemu-x86_64-core.log", ()),
    "aarch64-core-smoke-strict": ("aarch64", ON_DISPATCH, {}, "qemu-aarch64-core.log",
                                  ('rg -n "YARM_INIT_DONE" qemu-aarch64-core.log',)),
    "riscv64-core-smoke-strict": ("riscv64", ON_DISPATCH, {}, "qemu-core.log", ()),
}
USES_RG = re.compile(r"(?:^|[;&|(!`]|\$\(|\b(?:if|then|do|else|while|until)\s)\s*(?:command\s+)?rg\s|lib/search\.sh")
SCRIPT = re.compile(r"[\w.-]+\.(?:sh|py)\b")
CARGO_TEST = re.compile(r"\bcargo\s+(?:\+\S+\s+)?test\b(.*)")
TAKES_VALUE = {"-p", "--package", "--features", "--test", "--bin", "--target", "--profile", "--manifest-path", "-F", "-j"}


def die(msg):
    sys.exit(f"[fail] WORKFLOW-INPUT: {msg}")


def read(path):
    try:
        with open(path, encoding="utf-8") as f:
            return f.read()
    except OSError as e:
        die(f"cannot read {path}: {e.strerror}")


def code_lines(text):
    """Shell/YAML lines without comments, continuation lines joined."""
    kept = [re.sub(r"(^|\s)#.*$", "", line) for line in text.splitlines()]
    return re.sub(r"\\\n\s*", " ", "\n".join(kept)).splitlines()


def jobs(text):
    found, inside = {}, False
    for line in code_lines(text):
        if re.match(r"\S", line):
            inside, name = line.rstrip() == "jobs:", None
        elif inside and (m := re.match(r"  ([\w-]+):\s*$", line)):
            name = m.group(1)
            found[name] = []
        elif inside and name:
            found[name].append(line)
    return found


def steps(lines):
    """[(keys text, run command lines)] in order."""
    out, block, indent = [], None, 0
    for line in lines:
        if not line.strip():
            continue
        depth = len(line) - len(line.lstrip())
        if block is not None and depth > indent:
            out[-1][1].append(line.strip())
            continue
        block = None
        if re.match(r"      - ", line):
            out.append(([], []))
        if not out:
            continue
        out[-1][0].append(line)
        if m := re.match(r"(\s*(?:- )?)run:\s*(.*)$", line):
            if m.group(2) in ("|", "|-", ">", ">-"):
                block, indent = True, len(m.group(1))
            else:
                out[-1][1].append(m.group(2))
    return out


def unquote(value):
    value = value.strip()
    return value[1:-1] if len(value) > 1 and value[0] == value[-1] and value[0] in "\"'" else value


def settings(lines, depth):
    """{key: value, or {key: value} for a nested block} of the mapping at `depth`.

    None if a key repeats or a line has another form."""
    out, last = {}, None
    for line in lines:
        at = len(line) - len(line.lstrip())
        m = re.match(r"\s*([\w-]+):(?:\s+(.*))?$", line)
        if at == depth and m:
            last = m.group(1)
            if last in out:
                return None
            out[last] = unquote(m.group(2)) if m.group(2) else {}
        elif at == depth + 2 and m and isinstance(out.get(last), dict):
            if m.group(1) in out[last]:
                return None
            out[last][m.group(1)] = unquote(m.group(2) or "")
        elif line.strip():
            return None  # a quoted key, a merge key, odd indentation: not a form this can vouch for
    return out


def strict_job(job, lines):
    """What is wrong with one strict QEMU job, from its parsed steps; [] if it is a real verdict."""
    arch, when, features, log, after = STRICT[job]
    bad, first = [], next((i for i, x in enumerate(lines) if x.strip() == "steps:"), len(lines))
    head = settings(lines[:first] + ["    steps:"], 4)
    if head is None or set(head) - {"if"} != {"runs-on", "steps"} or head.get("if") != when:
        bad.append(f"the job's keys must be runs-on, steps and `if: {when}`" if when
                   else "the job's keys must be runs-on and steps, with no condition")
    parsed = [(settings([re.sub(r"^      - ", "        ", x) for x in keys], 8), run) for keys, run in steps(lines[first:])]
    if any("GITHUB_ENV" in c or "GITHUB_PATH" in c for _, run in parsed for c in run):
        bad.append("a step changes the environment of later steps")

    def find(what, script, env):
        at = [i for i, (_, run) in enumerate(parsed) if run == [script]]
        if len(at) != 1:
            bad.append(f"{what}: exactly one step must run `{script}` and nothing else, found {len(at)}")
            return None
        keys = parsed[at[0]][0]
        if keys is None or set(keys) != {"name", "env", "run"} or not isinstance(keys["env"], dict):
            bad.append(f"{what}: the step's keys must be name, env and run, each once")
            return at[0]
        for k in sorted(set(env) | set(keys["env"])):
            if keys["env"].get(k) != env.get(k):
                bad.append(f"{what}: {k} is {keys['env'].get(k)!r}, must be {env.get(k)!r}")
        return at[0]

    build = find("build", f"scripts/build-qemu-{arch}-artifacts.sh", {"ARTIFACTS_STRICT": "1", **features})
    smoke = find("smoke", f"scripts/qemu-{arch}-core-smoke.sh", {"QEMU_SMOKE_STRICT": "1", "LOGFILE": log})
    if None not in (build, smoke):
        if smoke != build + 1:
            bad.append("the smoke must be the step right after the build")
        for command in after:
            keys = [k for k, run in parsed[smoke + 1:] if run == [command]]
            if len(keys) != 1 or keys[0] is None or set(keys[0]) != {"name", "run"}:
                bad.append(f"a plain step after the smoke must run `{command}`")
    return bad


def scripts_by_name():
    if not os.path.isdir("scripts"):
        die("missing directory: scripts")
    return {f: os.path.join(d, f) for d, _, fs in os.walk("scripts") for f in fs if f.endswith((".sh", ".py"))}


def reach(commands, known):
    """The scripts a list of command lines runs, transitively."""
    seen, todo = {}, [n for c in commands for n in SCRIPT.findall(c)]
    while todo:
        name = todo.pop()
        if name in known and known[name] not in seen:
            path = known[name]
            body = code_lines(read(path))
            seen[path] = body
            if path.endswith(".sh"):
                todo += [n for line in body for n in SCRIPT.findall(line)]
    return seen


def name_filter(line):
    m = CARGO_TEST.search(line)
    if not m:
        return None
    args = iter(re.split(r"[;|&>]|\s--\s", m.group(1))[0].split())
    for a in args:
        if a in TAKES_VALUE:
            next(args, None)
        elif not a.startswith("-"):
            return a
    return None


def pipes(command):
    bare = re.sub(r"'[^']*'|\"(?:\\.|[^\"\\])*\"", "", command).replace("||", "")
    return "|" in bare


def main():
    fails, known, checked = [], scripts_by_name(), 0
    for wf, required in REQUIRED_JOBS.items():
        found = jobs(read(wf))
        for name in required:
            if name not in found:
                fails.append(f"JOBS: {wf} has no {name} job")
        for name, lines in found.items():
            where, body = f"{wf} job {name}", steps(lines)
            commands = [c for _, run in body for c in run]
            if not commands:
                fails.append(f"JOBS: {where} runs nothing")
            checked += 1
            if any("continue-on-error" in line for line in lines):
                fails.append(f"MASK: {where} uses continue-on-error")
            provisioned = False
            for c in commands:
                if any(c.split()[:1] == [p] for p in PROVISION):
                    provisioned = True
                    continue
                used = reach([c], known)
                needs = USES_RG.search(c) or next((p for p, b in used.items() if p not in PROVISION
                                                   and p.endswith(".sh") and any(map(USES_RG.search, b))), None)
                if needs and not provisioned:
                    via = needs if isinstance(needs, str) else "the step itself"
                    fails.append(f"RG: {where} needs rg (through {via}) before provisioning it: {c}")
                if pipes(c):
                    fails.append(f"PIPE: {where} pipes in a step without pipefail: {c}")
                if re.search(r"\|\|\s*(true|:)(\s|$)", c):
                    fails.append(f"MASK: {where} discards a failure: {c}")
                for at, line in [("step", c)] + [(p, x) for p, b in used.items() if p.endswith(".sh") for x in b]:
                    if f := name_filter(line):
                        fails.append(f"FILTER: {where} ({at}) selects tests by the filter {f!r}; an empty selection "
                                     "would pass. Use scripts/ci/verified-tests.py")
                for p, b in used.items():
                    if p.endswith(".sh") and "/lib/" not in p and not any(re.match(r"set -\w*o pipefail|set -euo pipefail", x) for x in b):
                        fails.append(f"PIPE: {where} runs {p}, which does not set pipefail")
        if wf == SMOKE:
            for name in STRICT:
                fails += [f"STRICT: {wf} job {name}: {why}" for why in strict_job(name, found.get(name, []))]
            top = code_lines(read(wf))
            if any(re.match(r"(env|defaults):", x) for x in top):
                fails.append(f"STRICT: {wf} sets workflow-wide env or defaults")
            if not any(x.rstrip() == "  workflow_dispatch:" for x in top):
                fails.append(f"STRICT: {wf} must run on workflow_dispatch, or two strict jobs never run")
        if wf == COMPAT:
            for name, command in PROFILES.items():
                if command not in [c for _, run in steps(found.get(name, [])) for c in run]:
                    fails.append(f"PROFILES: {wf} job {name} must run `{command}`")
    if fails:
        print("\n".join(f"[fail] {f}" for f in dict.fromkeys(fails)))
        return 1
    print(f"[ok] {checked} workflow jobs: tools provisioned before use, no unverified test filter, no masked failure")
    return 0


if __name__ == "__main__":
    sys.exit(main())
