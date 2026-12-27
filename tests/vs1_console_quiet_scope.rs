// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VFS-SESSION1 — the quiet benchmark console (`console-quiet`) is safe to turn on: it removes
//! the kernel's diagnostics and nothing else. `yarm_log!` becomes a dead branch under the feature,
//! so its arguments are no longer evaluated; no call site may therefore put an effect the kernel
//! relies on in its arguments. Only the user NR 15 lines and the mode's own accounting bypass the
//! gate, the feature is off by default, and the benchmark's quiet profile differs from its
//! verbose one by exactly that feature.

use std::fs;
use std::path::Path;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for e in fs::read_dir(dir).expect("readable source tree").flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// Every `name!(…)` invocation's argument text, string literals blanked, with its line.
fn invocations(src: &str, name: &str) -> Vec<(usize, String)> {
    let needle = format!("{name}!(");
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = src[from..].find(&needle) {
        let start = from + at;
        // `yarm_log!(` must not be the tail of `yarm_log_always!(` or another identifier.
        let prev = start.checked_sub(1).map(|i| b[i]);
        if prev.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_') {
            from = start + needle.len();
            continue;
        }
        let mut i = start + needle.len();
        let mut depth = 1;
        let mut text = String::new();
        while i < b.len() && depth > 0 {
            match b[i] {
                b'"' => {
                    i += 1;
                    while i < b.len() && b[i] != b'"' {
                        if b[i] == b'\\' {
                            i += 1;
                        }
                        i += 1;
                    }
                    text.push_str("\"\"");
                }
                b'(' => {
                    depth += 1;
                    text.push('(');
                }
                b')' => {
                    depth -= 1;
                    if depth > 0 {
                        text.push(')');
                    }
                }
                c => text.push(c as char),
            }
            i += 1;
        }
        let line = src[..start].matches('\n').count() + 1;
        out.push((line, text));
        from = i;
    }
    out
}

const EFFECTS: [&str; 18] = [
    ".fetch_add(",
    ".fetch_sub(",
    ".fetch_or(",
    ".fetch_and(",
    ".fetch_update(",
    ".swap(",
    ".store(",
    ".take()",
    ".pop(",
    ".push(",
    ".insert(",
    ".remove(",
    ".next()",
    ".replace(",
    ".compare_exchange",
    ".get_or_insert",
    "+=",
    "-=",
];

#[test]
fn no_kernel_diagnostic_carries_an_effect_in_its_arguments() {
    let mut files = Vec::new();
    rust_files(&Path::new(ROOT).join("src"), &mut files);
    let mut sites = 0;
    let mut bad = Vec::new();
    for f in files {
        if f.to_string_lossy().contains("tests") {
            continue;
        }
        let src = fs::read_to_string(&f).expect("readable");
        for (line, args) in invocations(&src, "yarm_log") {
            sites += 1;
            for e in EFFECTS {
                if args.contains(e) {
                    bad.push(format!("{}:{line}: {e}", f.display()));
                }
            }
        }
    }
    assert!(sites > 1000, "the scan found only {sites} call sites");
    assert!(
        bad.is_empty(),
        "diagnostics with an effect in their arguments: {bad:#?}"
    );
}

#[test]
fn only_user_lines_and_the_mode_accounting_bypass_the_gate() {
    let mut files = Vec::new();
    rust_files(&Path::new(ROOT).join("src"), &mut files);
    let mut always = Vec::new();
    for f in files {
        let src = fs::read_to_string(&f).expect("readable");
        for (_, args) in invocations(&src, "yarm_log_always") {
            always.push((f.clone(), args));
        }
    }
    // Two USER_LOG sites (the broad and the split NR 15 handler), the two accounting lines, the
    // F16 measurement's two ledger lines, which exist only in `vfs-perf-witness` builds and
    // print only at init's NR 22 checkpoint probe, outside every timed phase, the three
    // startup-query evidence sites, which print only for the one tracked record, and the direct-IPC
    // seal's one summary (IPC-SEAL2), behind the attestation's one-shot latch.
    assert_eq!(always.len(), 10, "{always:#?}");
    let seal: Vec<_> = always
        .iter()
        .filter(|(f, _)| f.ends_with("src/kernel/direct_ipc_counters.rs"))
        .collect();
    assert_eq!(seal.len(), 1, "{seal:#?}");
    assert!(seal[0].1.contains("SummaryLine(&record)"), "{seal:#?}");
    let startup: Vec<_> = always
        .iter()
        .filter(|(f, _)| f.ends_with("src/kernel/startup_query_evidence.rs"))
        .collect();
    assert_eq!(startup.len(), 3, "{startup:#?}");
    let sq = fs::read_to_string(Path::new(ROOT).join("src/kernel/startup_query_evidence.rs"))
        .expect("startup_query_evidence.rs");
    // The record is the bootstrap supervisor's first finite-deadline wait, named once.
    assert!(sq.contains("caller_tid == BOOTSTRAP_SUPERVISOR_TID && finite_deadline"));
    assert!(sq.contains("if CLAIMED.swap(1, Ordering::AcqRel) != 0 {"));
    // The naming line prints once, from the one caller that named the record.
    assert!(sq.contains(
        "\"STARTUP_QUERY_RECORD_TRACKED caller_tid={} record_index={} record_generation={}\""
    ));
    // A terminal event prints only for the tracked record.
    assert!(sq.contains("    if is_tracked(index, generation) {\n        crate::yarm_log_always!(\n            \"STARTUP_QUERY_TERMINAL "));
    // The routed chain lines bypass the gate only on a quiet console and only for that record;
    // everything else stays an ordinary diagnostic.
    assert!(sq.contains("crate::kernel::printk::CONSOLE_QUIET && is_tracked(index, generation)"));
    assert!(sq.contains(
        "        ) {\n            $crate::yarm_log_always!($($arg)*);\n        } else {\n            $crate::yarm_log!($($arg)*);\n        }"
    ));
    let ledger: Vec<_> = always
        .iter()
        .filter(|(f, _)| f.ends_with("src/kernel/boot/storage_ledger.rs"))
        .collect();
    assert_eq!(ledger.len(), 2, "{ledger:#?}");
    let src = fs::read_to_string(Path::new(ROOT).join("src/kernel/boot/storage_ledger.rs"))
        .expect("storage_ledger.rs");
    let at = src
        .find("pub(crate) fn print_vs1_cnodes_split(")
        .expect("the F16 ledger");
    assert!(
        src[..at].trim_end().ends_with(
            "#[cfg(all(feature = \"vfs-perf-witness\", not(feature = \"hosted-dev\")))]"
        ),
        "the F16 ledger lines exist only in the benchmark's witness build"
    );
    let lib = fs::read_to_string(Path::new(ROOT).join("src/lib.rs")).expect("lib.rs");
    assert!(lib.contains("if $crate::kernel::printk::CONSOLE_QUIET {"));
    let printk = fs::read_to_string(Path::new(ROOT).join("src/kernel/printk.rs")).expect("printk");
    assert!(printk.contains("pub const CONSOLE_QUIET: bool = cfg!(feature = \"console-quiet\");"));
    assert!(printk.contains("\"KCONSOLE_MODE mode={} prb_slots={}\""));
    assert!(printk.contains("\"KCONSOLE_QUIET suppressed={}\""));
    for (handler, call) in [
        (
            "src/kernel/syscall/debug.rs",
            "crate::yarm_log_always!(\"USER_LOG tid={} msg={}\", tid, msg_str);",
        ),
        (
            "src/kernel/syscall_split.rs",
            "crate::yarm_log_always!(\"USER_LOG tid={} msg={}\", tid, msg);",
        ),
    ] {
        let src = fs::read_to_string(Path::new(ROOT).join(handler)).expect("handler");
        assert!(
            src.contains(call),
            "{handler} prints user lines through the gate"
        );
        assert!(!src.contains("crate::yarm_log!(\"USER_LOG"), "{handler}");
    }
}

#[test]
fn the_quiet_console_is_off_by_default_and_only_the_quiet_profile_builds_it() {
    let toml = fs::read_to_string(Path::new(ROOT).join("Cargo.toml")).expect("Cargo.toml");
    let default = toml
        .lines()
        .find(|l| l.starts_with("default = "))
        .unwrap_or("default = []");
    assert!(!default.contains("console-quiet"));
    for pkg in [
        "crates/yarm-fs-servers/Cargo.toml",
        "crates/yarm-driver-servers/Cargo.toml",
        "crates/yarm-control-plane-servers/Cargo.toml",
    ] {
        let t = fs::read_to_string(Path::new(ROOT).join(pkg)).expect("package manifest");
        assert!(
            t.lines().any(|l| l == "console-quiet = []"),
            "{pkg} does not accept the feature, so one feature list cannot build every image"
        );
    }
    let smoke =
        fs::read_to_string(Path::new(ROOT).join("scripts/qemu-vfs-perf-smoke.sh")).expect("smoke");
    let features = |profile: &str| {
        let line = smoke
            .lines()
            .find(|l| l.trim_start().starts_with(&format!("{profile})")))
            .unwrap_or_else(|| panic!("profile {profile}"));
        let at = line.find("FEATURES=").expect("FEATURES=") + "FEATURES=".len();
        line[at..]
            .split(';')
            .next()
            .expect("a list")
            .trim()
            .to_owned()
    };
    assert_eq!(features("sync-verbose"), "vfs-perf-witness");
    assert_eq!(
        features("sync-quiet"),
        format!("{},console-quiet", features("sync-verbose"))
    );
    assert_eq!(features("nc-console-leak"), features("sync-verbose"));
    for (profile, line) in smoke.lines().filter_map(|l| {
        let t = l.trim_start();
        let name = t.split(')').next()?;
        t.contains("FEATURES=")
            .then_some((name.to_owned(), t.to_owned()))
    }) {
        // VFS-RING1: ring-quiet is the sync-quiet image plus the ring witness; each ring control
        // is exactly ring-quiet plus that control's one `vfs-ring-nc-` feature.
        if profile == "ring-quiet" {
            assert_eq!(
                features("ring-quiet"),
                "vfs-perf-witness,vfs-ring-witness,console-quiet"
            );
            continue;
        }
        if profile.starts_with("nc-ring-") {
            let extra = features(&profile)
                .strip_prefix(&format!("{},", features("ring-quiet")))
                .map(str::to_owned);
            assert!(
                extra
                    .as_deref()
                    .is_some_and(|f| !f.contains(',') && f.starts_with("vfs-ring-nc-")),
                "{profile} is not ring-quiet plus one ring control: {line}"
            );
            continue;
        }
        // VFS-FORK1: each fork control is exactly ring-quiet plus its one `vfs-fork-nc-` feature.
        if profile.starts_with("nc-fork-") {
            let extra = features(&profile)
                .strip_prefix(&format!("{},", features("ring-quiet")))
                .map(str::to_owned);
            assert!(
                extra
                    .as_deref()
                    .is_some_and(|f| !f.contains(',') && f.starts_with("vfs-fork-nc-")),
                "{profile} is not ring-quiet plus one fork control: {line}"
            );
            continue;
        }
        // Besides sync-quiet, only a control may build the quiet console, and then it is exactly
        // the sync-quiet image plus that control's one feature (VFS-SESSION1's controls).
        if profile != "sync-quiet" && line.contains("console-quiet") {
            let extra = features(&profile)
                .strip_prefix(&format!("{},", features("sync-quiet")))
                .map(str::to_owned);
            assert!(
                profile.starts_with("nc-")
                    && extra.as_deref().is_some_and(|f| !f.contains(',')
                        && (f.starts_with("vfs-nc-") || f.starts_with("vfs-session-nc-"))),
                "{profile} builds the quiet console without being sync-quiet plus one control: {line}"
            );
        }
    }
    // No correctness smoke builds it.
    for smoke in [
        "scripts/qemu-x86_64-core-smoke.sh",
        "scripts/qemu-aarch64-core-smoke.sh",
        "scripts/qemu-riscv64-core-smoke.sh",
        "scripts/qemu-vfs-fd-witness-smoke.sh",
        "scripts/qemu-vfs-mount-witness-smoke.sh",
        "scripts/qemu-vfs-lifetime-witness-smoke.sh",
        "scripts/qemu-storage-transport-witness-smoke.sh",
    ] {
        let s = fs::read_to_string(Path::new(ROOT).join(smoke)).expect("smoke");
        assert!(!s.contains("console-quiet"), "{smoke}");
    }
}

/// The AArch64 exception vector writes a `YARM_AARCH64_EXCEPTION_KIND` line per exception straight
/// to the console (not through `yarm_log!`); measured as the quiet AArch64 benchmark's main
/// residual (11.4 lines per operation). It is gated by the same constant, so a quiet image prints
/// none of them and counts each, and every other image prints them unchanged.
#[test]
fn the_aarch64_exception_kind_lines_are_behind_the_quiet_gate() {
    let src =
        fs::read_to_string(Path::new(ROOT).join("src/arch/aarch64/boot.rs")).expect("boot.rs");
    let first = src
        .find("\"YARM_AARCH64_EXCEPTION_KIND ")
        .expect("the exception-kind lines");
    let gate = src[..first]
        .rfind("if crate::kernel::printk::CONSOLE_QUIET {")
        .expect("a quiet gate before them");
    let quiet_branch = &src[gate..first];
    let gated = &quiet_branch[..quiet_branch.find("} else {").expect("the verbose branch")];
    assert!(
        gated.contains("note_quiet_suppressed()"),
        "a suppressed line is counted"
    );
    assert!(
        !gated.contains("write_line("),
        "the quiet branch writes nothing (the gate is the closest one before the lines)"
    );
    assert_eq!(
        src.matches("\"YARM_AARCH64_EXCEPTION_KIND ").count(),
        17,
        "the sixteen vector kinds and the unknown kind, all in the gated block"
    );
}

/// IPC-SEAL2 (IPC-SF10) — the direct-IPC verdict is the seal evidence of a quiet boot. The parser's
/// controls pass, the parser accepts the exact line the kernel's own test pins, and every positive
/// benchmark profile requires it.
#[test]
fn the_ipc_seal_summary_survives_the_quiet_console_and_its_parser_fails_closed() {
    let run = |args: &[&str]| {
        std::process::Command::new("python3")
            .arg("-I")
            .arg(format!("{ROOT}/scripts/lib/ipc-seal-summary.py"))
            .args(args)
            .output()
            .expect("python3 must be available — every smoke depends on it")
    };
    let out = run(&["--self-test"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let read = |p: &str| fs::read_to_string(Path::new(ROOT).join(p)).expect(p);
    let seal = read("src/kernel/direct_ipc_seal.rs");
    let line = seal
        .split('"')
        .find(|s| s.starts_with("IPC_DIRECT_SEAL_SUMMARY v=1 result=ok "))
        .expect("the kernel's pinned line");
    let log = std::env::temp_dir().join(format!("ipc-seal-summary-{}.log", std::process::id()));
    let path = log.to_str().expect("utf-8 path");
    for (text, ok) in [
        (format!("KCONSOLE_MODE mode=quiet\n{line}\n"), true),
        ("KCONSOLE_MODE mode=quiet\n".to_owned(), false),
        (format!("KCONSOLE_MODE mode=quiet\n{line}\n{line}\n"), false),
    ] {
        fs::write(&log, &text).expect("temporary log");
        let out = run(&["--quiet", path]);
        assert_eq!(
            out.status.success(),
            ok,
            "{text}{}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
    let _ = fs::remove_file(&log);
    let smoke = read("scripts/qemu-vfs-perf-smoke.sh");
    assert!(
        smoke.contains("IPC_SEAL=require\n[[ -n \"$EXPECT_RULE\" ]] && IPC_SEAL=observe\n")
            && smoke.contains("--ipc-seal \"$IPC_SEAL\"")
    );
}
