// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VFS-PERF1 — the benchmark's pre-declared workload is one workload: the constants init and
//! ramfs run with are the ones `scripts/grade-vfs-perf.py` grades against, the grader's controls
//! hold, and the smoke's profiles build images that differ only by the profile's own feature.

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
        .skip_while(|l| !l.starts_with("WORKLOAD = dict("))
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
        ("ROUNDS", INIT, "rounds"),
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

#[test]
fn the_profiles_differ_only_by_their_own_feature() {
    let profiles: Vec<&str> = SMOKE
        .lines()
        .filter(|l| l.trim_start().starts_with("bench)") || l.trim_start().starts_with("nc-"))
        .collect();
    assert!(!profiles.is_empty());
    for p in profiles {
        assert!(
            p.contains("FEATURES=vfs-perf-witness"),
            "every profile builds the benchmark: {p}"
        );
    }
    assert!(SMOKE.contains("WITNESS_EXTRA_INSTANCES=\"11=4\""));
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
