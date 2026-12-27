#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""Service domain ownership over the extracted server crates.

Each domain is one crate, crates/yarm-<domain>-servers. Rust can reach another crate only through a
declared dependency, so the boundary is checked twice:

  1. manifests: the server-crate edges in every workspace Cargo.toml (all dependency tables,
     `target.*` and renamed `package = …` entries included) must be exactly EDGES;
  2. sources: every use of another domain's crate (import groups, aliases, `extern crate`, plain
     paths, renamed dependencies), with comments and literals stripped, must be on ALLOWED for its
     own file. A bare or aliased crate root is never on it. Pulling in another domain's source text
     with `#[path]` or `include!` is refused.

The intended edges are those of the retired in-tree gate (network, ui, fs, compatibility: no other
domain; drivers: no fs internals; control plane: no other domain outside vfs/ and init/). What the
exceptions below allow, and why, is stated beside each one.

scripts/check-crate-graph-boundary.py checks the other half of the graph (server crates against the
root, the kernel and the runtime bridge); it does not look at edges between domains.

Run from the repository root. Exit 0 clean, 1 violation or missing/empty input (each by name).
"""
import os
import re
import sys
import tomllib

DOMAINS = ("control-plane", "fs", "network", "driver", "ui", "compat")
CRATES = {f"yarm-{d}-servers": d for d in DOMAINS}
IDENTS = {c.replace("-", "_"): d for c, d in CRATES.items()}

# (from, to): the only dependencies between domains.
EDGES = {("control-plane", "fs"), ("driver", "fs")}

# file (or directory, trailing /) under the crate -> path prefixes it may use in the fs crate.
ALLOWED = {
    "driver": {
        # The registered-region table is shared: ramfs (fs) and the block drivers both use it, and
        # it lives in the fs crate since VFS-SESSION1. This module is the driver crate's one
        # re-export of it; every driver uses `crate::drivers::regio`.
        "src/drivers/regio.rs": ("common::regio",),
        # The console driver binary serves /dev/console through devfs's own entrypoint.
        "src/bin/console_driver.rs": ("run_devfs",),
    },
    "control-plane": {
        # vfs_server is the router of the filesystem servers: the shared request codec, service
        # wrapper, descriptor space and mount-admin state machine in fs `common`.
        "src/control_plane/vfs/mount_table.rs": ("common::mount_admin",),
        "src/control_plane/vfs/router.rs": ("common::fd_space",),
        "src/control_plane/vfs/router_tests.rs": ("common::fd_space",),
        "src/control_plane/vfs/lanes.rs": ("common::fd_space", "common::mount_admin"),
        "src/control_plane/vfs/service.rs": (
            "common::service", "common::vfs_ipc", "common::fd_space", "common::mount_admin",
            # Feature-gated benchmark counters opcode (vfs-perf-witness).
            "ramfs::perf_witness",
            # Its test module mounts concrete backends. Production code naming one is refused by
            # scripts/check-service-arch-boundary.sh rule 1.
            "devfs", "initramfs", "ramfs::RamFsBackend",
        ),
        # init owns the boot mount plan: it builds and drives each boot filesystem.
        "src/control_plane/init/core/mod.rs": (
            "common::service", "common::vfs_ipc", "devfs", "ext4", "fat", "initramfs", "ramfs",
        ),
        "src/control_plane/init/service.rs": (
            "common::service", "common::vfs_ipc", "devfs", "initramfs",
            "fat::service::FatMountConfig", "ramfs::service::RamFsMountConfig",
            "ramfs::RAMFS_DEFAULT_MAX_BYTES",
        ),
        # Default-off witnesses inside init: the peer half of each one is in ramfs.
        "src/control_plane/init/vfs_fd_witness.rs": ("ramfs::service", "common::fd_space"),
        "src/control_plane/init/vfs_perf_witness.rs": ("ramfs::perf_witness",),
        "src/control_plane/init/vs1_direct.rs": ("ramfs::perf_witness", "ramfs::session_witness"),
        "src/control_plane/init/vr1_ring.rs": ("ramfs::ring_witness",),
    },
}


def strip(src):
    """Blank comments and literals, keeping newlines; also return the literals `(offset, text)`."""
    out, lits, i, n = [], [], 0, len(src)

    def blank(a, b):
        out.append(re.sub(r"[^\n]", " ", src[a:b]))

    while i < n:
        c = src[i]
        if src.startswith("//", i):
            j = src.find("\n", i)
            j = n if j < 0 else j
        elif src.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if src.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif src.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
        elif c in "\"rbc" and (m := re.compile(r'[bc]?r(#*)"').match(src, i)) and not ident_before(src, i):
            end = src.find('"' + m.group(1), m.end())
            j = n if end < 0 else end + 1 + len(m.group(1))
            lits.append((i, src[m.end():max(m.end(), j - 1 - len(m.group(1)))]))
        elif c == '"':
            j = i + 1
            while j < n and src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            j = min(n, j + 1)
            lits.append((i, src[i + 1:j - 1]))
        elif c == "'" and (m := re.compile(r"'(\\(?:u\{[^}]*\}|x..|.)|[^\\'])'", re.S).match(src, i)):
            j = m.end()
        else:
            out.append(c)
            i += 1
            continue
        blank(i, j)
        i = j
    return "".join(out), lits


def ident_before(src, i):
    return i > 0 and (src[i - 1].isalnum() or src[i - 1] == "_")


TOKEN = re.compile(r"\s*(::|[A-Za-z_][A-Za-z0-9_]*|r#[A-Za-z_][A-Za-z0-9_]*|[{},*])")


def tree(code, pos):
    """Every path that follows position `pos` (just after a crate name): `::a::{b, c::d}` ->
    ["a::b", "a::c::d"]. A crate root used on its own (alias, `extern crate`, `use x;`) is [""]."""
    m = TOKEN.match(code, pos)
    if not m or m.group(1) != "::":
        return [""]
    return segments(code, m.end())[0]


def segments(code, pos):
    m = TOKEN.match(code, pos)
    if not m:
        return [""], pos
    t = m.group(1).removeprefix("r#")
    if t == "*":
        return ["*"], m.end()
    if t == "{":
        found, pos = [], m.end()
        while True:
            m = TOKEN.match(code, pos)
            if not m:
                return found or [""], pos
            if m.group(1) == "}":
                return found or [""], m.end()
            if m.group(1) == ",":
                pos = m.end()
                continue
            sub, pos = segments(code, pos)
            m = re.compile(r"\s*as\s+\w+").match(code, pos)
            if m:
                pos = m.end()
            found += sub
    m2 = TOKEN.match(code, m.end())
    if m2 and m2.group(1) == "::":
        after = re.compile(r"\s*<").match(code, m2.end())  # turbofish: the path ends here
        if not after:
            subs, end = segments(code, m2.end())
            return [t if s == "self" else f"{t}::{s}" for s in subs], end
    return [t], m.end()


def permitted(path, prefixes):
    return any(path == p or path.startswith(p + "::") for p in prefixes)


def dependency_tables(manifest):
    for scope in [manifest, *manifest.get("target", {}).values()]:
        for kind in ("dependencies", "dev-dependencies", "build-dependencies"):
            yield from scope.get(kind, {}).items()


def server_deps(manifest):
    """{import identifier: domain} for each server crate this manifest depends on."""
    found = {}
    for name, spec in dependency_tables(manifest):
        if isinstance(spec, dict) and spec.get("workspace"):
            spec = WORKSPACE_DEPS.get(name, spec)
        package = spec.get("package", name) if isinstance(spec, dict) else name
        if package in CRATES:
            found[name.replace("-", "_")] = CRATES[package]
    return found


WORKSPACE_DEPS = {}


def load_manifest(path):
    try:
        with open(path, "rb") as f:
            return tomllib.load(f)
    except (OSError, tomllib.TOMLDecodeError) as e:
        sys.exit(f"[fail] OWNERSHIP-INPUT: cannot read {path}: {e}")


def sources(crate_dir):
    def refuse(e):
        sys.exit(f"[fail] OWNERSHIP-INPUT: cannot list {e.filename}: {e.strerror}")

    found = []
    for sub in ("src", "tests", "benches", "examples"):
        top = os.path.join(crate_dir, sub)
        if not os.path.isdir(top):
            if sub == "src":
                sys.exit(f"[fail] OWNERSHIP-INPUT: missing directory: {top}")
            continue
        here = [os.path.join(d, f) for d, _, fs in os.walk(top, onerror=refuse) for f in fs if f.endswith(".rs")]
        if sub == "src" and not here:
            sys.exit(f"[fail] OWNERSHIP-INPUT: no Rust sources under {top}")
        found += here
    build = os.path.join(crate_dir, "build.rs")
    return sorted(found + ([build] if os.path.exists(build) else []))


def main():
    fails = []
    root = load_manifest("Cargo.toml")
    WORKSPACE_DEPS.update(root.get("workspace", {}).get("dependencies", {}))
    members = [m for m in root.get("workspace", {}).get("members", []) if m != "."]
    for crate in CRATES:
        if f"crates/{crate}" not in members:
            sys.exit(f"[fail] OWNERSHIP-INPUT: crates/{crate} is not a workspace member")

    # 1. manifests. A non-server crate that depends on a server crate could re-export it into
    #    another domain, so none may.
    seen_edges = set()
    if server_deps(root):
        fails.append("Cargo.toml: the root crate depends on a server crate")
    aliases = {}
    for member in members:
        path = f"{member}/Cargo.toml"
        manifest = load_manifest(path)
        name = manifest.get("package", {}).get("name")
        deps = server_deps(manifest)
        own = CRATES.get(name)
        if own is None:
            for d in sorted(set(deps.values())):
                fails.append(f"{path}: non-server crate {name} depends on the {d} domain")
            continue
        aliases[own] = deps
        for d in sorted(set(deps.values())):
            seen_edges.add((own, d))
            if (own, d) not in EDGES:
                fails.append(f"{path}: {own} domain must not depend on the {d} domain")

    # 2. sources
    scanned, used = 0, 0
    for crate, own in CRATES.items():
        base = f"crates/{crate}"
        names = {i: d for i, d in IDENTS.items() if d != own} | aliases[own]
        crate_re = re.compile(r"(?<![A-Za-z0-9_])(?:r#)?(" + "|".join(map(re.escape, names)) + r")(?![A-Za-z0-9_])")
        for path in sources(base):
            scanned += 1
            try:
                with open(path, encoding="utf-8") as f:
                    src = f.read()
            except (OSError, UnicodeDecodeError) as e:
                sys.exit(f"[fail] OWNERSHIP-INPUT: cannot read {path}: {e}")
            code, lits = strip(src)
            rel = path[len(base) + 1:]
            allowed = ALLOWED.get(own, {}).get(rel, ())
            for m in crate_re.finditer(code):
                line = code.count("\n", 0, m.start()) + 1
                domain = names[m.group(1)]
                for p in tree(code, m.end()):
                    used += 1
                    if domain == "fs" and (own, "fs") in EDGES and p and permitted(p, allowed):
                        continue
                    what = f"{m.group(1)}::{p}" if p else f"the {m.group(1)} crate root (alias or bare import)"
                    fails.append(f"{path}:{line}: {own} domain must not use {domain} domain internals: {what}")
            for off, text in lits:
                if re.search(r"(#\s*!?\[\s*path\s*=|\binclude!\s*\(\s*(concat!\s*\([^)]*)?)\s*$", code[max(0, off - 200):off]):
                    other = next((c for c, d in CRATES.items() if d != own and f"{c}/" in text), None)
                    if other:
                        fails.append(f"{path}:{code.count(chr(10), 0, off) + 1}: {own} domain includes {other} source: {text}")
    for own, files in ALLOWED.items():
        for rel in files:
            if not os.path.isfile(f"crates/yarm-{own}-servers/{rel}"):
                fails.append(f"stale exception: crates/yarm-{own}-servers/{rel} no longer exists")

    if fails:
        print("\n".join(f"[fail] {f}" for f in fails))
        return 1
    print(f"[ok] service domain ownership checks passed: {len(CRATES)} domains, {scanned} sources, "
          f"{used} cross-domain uses all on the allow-list, edges " + ", ".join(f"{a}->{b}" for a, b in sorted(seen_edges)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
