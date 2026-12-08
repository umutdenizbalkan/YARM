// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VFS-PERF1 — the benchmark's pre-declared workload is one workload: the constants init and
//! ramfs run with are the ones `scripts/grade-vfs-perf.py` grades against, the grader's controls
//! hold, and the smoke's profiles build images that differ only by the profile's own feature. And
//! VFS's per-request trace is opt-in: every routine marker goes through `vfs_trace!`, with no
//! effect in its arguments; the witnesses that grade those markers build the trace in, and no
//! default feature list or core smoke depends on it.

use std::process::Command;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const RAMFS: &str = include_str!("../crates/yarm-fs-servers/src/fs/ramfs/perf_witness.rs");
const INIT: &str =
    include_str!("../crates/yarm-control-plane-servers/src/control_plane/init/vfs_perf_witness.rs");
const GRADER: &str = include_str!("../scripts/grade-vfs-perf.py");
const SMOKE: &str = include_str!("../scripts/qemu-vfs-perf-smoke.sh");

fn rust_const(src: &str, name: &str) -> String {
    let needle = format!("pub const {name}: ");
    let at = src
        .find(&needle)
        .unwrap_or_else(|| panic!("{name} is declared"));
    let rest = &src[at..];
    let eq = rest.find('=').expect("an initializer");
    let semi = rest.find(';').expect("a terminator");
    rest[eq + 1..semi].trim().replace('_', "")
}

fn grader_value(key: &str) -> String {
    let line = GRADER
        .lines()
        .skip_while(|l| !l.starts_with("BASE_WORKLOAD = dict("))
        .take(3)
        .collect::<String>();
    let at = line
        .find(&format!("{key}="))
        .unwrap_or_else(|| panic!("WORKLOAD names {key}"));
    line[at + key.len() + 1..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect()
}

#[test]
fn the_rust_workload_is_the_one_the_grader_grades() {
    for (rust, src, key) in [
        ("CLIENTS", INIT, "clients"),
        ("BLOCK_REPS", INIT, "block_reps"),
        ("HOLD_NS", INIT, "hold_ns"),
        ("START_DELAY_NS", INIT, "start_delay_ns"),
        ("VP1_WARMUP", RAMFS, "warmup"),
        ("VP1_SAMPLES", RAMFS, "samples"),
        ("VP1_READ_LEN", RAMFS, "read_len"),
    ] {
        assert_eq!(
            rust_const(src, rust),
            grader_value(key),
            "{rust} vs WORKLOAD[{key}]"
        );
    }
    // VR1-F2: the round count is three, and one in the NR 6 settlement witness image — the same
    // choice on both sides (the grader's `workload_for`).
    assert_eq!(
        rust_const(INIT, "ROUNDS")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        r#"if cfg!(feature = "nr6-settle-witness") { 1 } else { 3 }"#
    );
    assert_eq!(grader_value("rounds"), "3");
    assert!(GRADER.contains(
        "    if \"nr6-settle-witness\" in (features or \"\"):\n        w[\"rounds\"] = 1"
    ));
    // The file length is derived, not restated.
    assert_eq!(
        rust_const(RAMFS, "VP1_FILE_LEN"),
        "(VP1WARMUP + VP1SAMPLES) * VP1READLEN"
    );
    assert_eq!(grader_value("file_len"), "9216");
    // The byte function and the hold value are the grader's too.
    assert!(RAMFS.contains(".wrapping_mul(131)") && GRADER.contains("f * 131 + off * 7"));
    assert!(
        RAMFS.contains("(off >> 8).wrapping_mul(3)") && GRADER.contains("(off >> 8) * 3 + 0x5A")
    );
    assert!(RAMFS.contains("VP1_HOLD_VALUE: u64 = 0x5650_3148") && GRADER.contains("0x56503148"));
}

#[test]
fn nothing_is_logged_while_a_phase_runs() {
    // The client's run loop and its timed region log nothing; samples are logged by DUMP, after
    // every client of the phase has answered.
    let run = RAMFS
        .split("fn run(&mut self")
        .nth(1)
        .and_then(|s| s.split("fn dump(").next())
        .expect("the client's run loop");
    assert!(
        !run.contains("user_log!"),
        "a client logs inside a timed phase"
    );
    let phase = INIT
        .split("fn phase(&mut self")
        .nth(1)
        .and_then(|s| s.split("let t_done = now_ns();").next())
        .expect("init's phase");
    let after_begin = phase
        .split("let t_sent = now_ns();")
        .nth(1)
        .expect("the phase body");
    assert!(
        !after_begin.contains("user_log!"),
        "init logs between sending RUN and the last client's answer"
    );
}

fn profile_features(name: &str) -> String {
    let line = SMOKE
        .lines()
        .find(|l| l.trim_start().starts_with(&format!("{name})")))
        .unwrap_or_else(|| panic!("profile {name}"));
    let at = line.find("FEATURES=").expect("FEATURES=") + "FEATURES=".len();
    line[at..]
        .split(';')
        .next()
        .expect("a list")
        .trim()
        .to_owned()
}

#[test]
fn the_profiles_differ_only_by_their_own_feature() {
    let off = profile_features("off");
    assert_eq!(off, "vfs-perf-witness");
    assert_eq!(profile_features("on"), format!("{off},vfs-request-trace"));
    // The leak control is the traced image graded as untraced.
    assert_eq!(profile_features("nc-trace-leak"), profile_features("on"));
    assert!(SMOKE.contains(
        "nc-trace-leak)  FEATURES=vfs-perf-witness,vfs-request-trace; TRACE=off; EXPECT_RULE=TRACE"
    ));
    assert_eq!(
        profile_features("nc-wrong-bytes"),
        format!("{off},vfs-perf-nc-wrong-bytes")
    );
    // VFS-SESSION1: two more client instances (the progress witness's mount B and its own clients).
    // VFS-RING1: a ring image spawns one exit client instead of SESSION1's three (11=5).
    assert!(SMOKE.contains("EXTRA_INSTANCES=\"11=6\""));
    assert!(SMOKE.contains("(( RING )) && EXTRA_INSTANCES=\"11=5\""));
    assert!(SMOKE.contains("WITNESS_EXTRA_INSTANCES=\"$EXTRA_INSTANCES\""));
    assert!(SMOKE.contains("--trace-expect \"$TRACE\""));
}

const VFS_SERVICE: &str =
    include_str!("../crates/yarm-control-plane-servers/src/control_plane/vfs/service.rs");
const VFS_ROUTER: &str =
    include_str!("../crates/yarm-control-plane-servers/src/control_plane/vfs/router.rs");
const VFS_MOD: &str =
    include_str!("../crates/yarm-control-plane-servers/src/control_plane/vfs/mod.rs");
/// The routine success-path markers the trace gate covers (the grader's ROUTINE set).
const ROUTINE: [&str; 11] = [
    "VFS_RECV_GOT_MSG opcode=",
    "VFS_FORWARD_CALL op=",
    "VFS_BACKEND_REPLY op=",
    "VFS_ROUTE_LOOKUP path=",
    "VFS_FD_OPEN tgid=",
    "VFS_FD_CLOSE tgid=",
    "VFS_FD_STATE why=",
    "VFS_FILE_GRANT_RO_RELAY client_fd=",
    "VFS_GRANT_HELD cap=",
    "VFS_GRANT_RELEASE cap={} why={}",
    "VFS_DIRFD_IGNORED op=",
];

/// Every `macro!(` invocation of `name` in `src`, as the text up to its closing `);`.
fn invocations<'a>(src: &'a str, name: &str) -> Vec<&'a str> {
    src.match_indices(&format!("{name}!("))
        .map(|(i, _)| {
            let rest = &src[i..];
            &rest[..rest.find(");").expect("closed") + 2]
        })
        .collect()
}

#[test]
fn every_routine_marker_is_behind_the_gate_and_nothing_else_is() {
    for src in [VFS_SERVICE, VFS_ROUTER] {
        for call in invocations(src, "user_log") {
            for m in ROUTINE {
                assert!(
                    !call.contains(m),
                    "a routine marker is always logged: {call}"
                );
            }
        }
        // Nothing with an effect is an argument of a trace line: when the trace is off, the
        // arguments are not evaluated.
        for call in invocations(src, "vfs_trace") {
            for effect in [
                "io.",
                "relinquish",
                "release(",
                "reply_client",
                ".take()",
                "+= ",
            ] {
                assert!(
                    !call.contains(effect),
                    "a trace argument has an effect: {call}"
                );
            }
        }
    }
    let gated: String = [VFS_SERVICE, VFS_ROUTER]
        .iter()
        .flat_map(|s| invocations(s, "vfs_trace"))
        .collect();
    for m in ROUTINE {
        assert!(gated.contains(m), "{m} is not emitted through vfs_trace!");
    }
    assert!(GRADER.contains("ROUTINE = (\"VFS_RECV_GOT_MSG\""));
    // The switch is the feature, the line is printed once per boot either way, and the macro is
    // the user-rt gate.
    assert!(
        VFS_MOD.contains("pub const REQUEST_TRACE: bool = cfg!(feature = \"vfs-request-trace\");")
    );
    assert!(VFS_MOD.contains("yarm_user_rt::log_if!($crate::control_plane::vfs::REQUEST_TRACE"));
    assert!(VFS_SERVICE.contains("\"VFS_REQUEST_TRACE mode={}\""));
}

#[test]
fn the_witnesses_that_read_trace_markers_build_the_trace_and_nothing_else_does() {
    for (name, smoke) in [
        (
            "fd",
            include_str!("../scripts/qemu-vfs-fd-witness-smoke.sh"),
        ),
        (
            "mount",
            include_str!("../scripts/qemu-vfs-mount-witness-smoke.sh"),
        ),
        (
            "lifetime",
            include_str!("../scripts/qemu-vfs-lifetime-witness-smoke.sh"),
        ),
    ] {
        let lists: Vec<&str> = smoke
            .lines()
            .filter(|l| l.contains(") ") && l.contains("FEATURES=") && !l.contains("$FEATURES"))
            .collect();
        assert!(!lists.is_empty(), "{name}");
        for l in lists {
            assert!(
                l.contains("vfs-request-trace"),
                "the {name} witness profile lacks the trace: {l}"
            );
        }
    }
    for (name, toml) in [
        ("root", include_str!("../Cargo.toml")),
        (
            "control plane",
            include_str!("../crates/yarm-control-plane-servers/Cargo.toml"),
        ),
    ] {
        let default = toml
            .lines()
            .find(|l| l.starts_with("default = "))
            .unwrap_or("default = []");
        assert!(
            !default.contains("vfs-request-trace"),
            "{name} enables the trace by default"
        );
    }
    for core in [
        include_str!("../scripts/qemu-x86_64-core-smoke.sh"),
        include_str!("../scripts/qemu-aarch64-core-smoke.sh"),
        include_str!("../scripts/qemu-riscv64-core-smoke.sh"),
    ] {
        for m in ROUTINE {
            let tag = m.split(' ').next().expect("tag");
            assert!(!core.contains(tag), "a core smoke reads {tag}");
        }
    }
}

#[test]
fn the_report_pools_boots_as_documented() {
    let out = Command::new("python3")
        .arg("-I")
        .arg(format!("{ROOT}/scripts/vfs-perf-report.py"))
        .arg("--self-test")
        .output()
        .expect("python3");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn the_grader_and_its_controls_pass() {
    let out = Command::new("python3")
        .arg("-I")
        .arg(format!("{ROOT}/scripts/grade-vfs-perf.py"))
        .arg("--self-test")
        .output()
        .expect("python3 must be available — every smoke depends on it");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
