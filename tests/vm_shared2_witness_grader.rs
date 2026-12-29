// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VM-SHARED2: the grader of the live fork-exclusion witness proves itself on every hosted run,
//! and the witness stays out of every image that did not ask for it.

use std::fs;
use std::path::Path;
use std::process::Command;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");

/// One passing boot per port, and one of x86_64 with three CPUs, grades clean, and every one-change mutation of each is refused by the
/// rule that owns it.
#[test]
fn the_grader_passes_its_four_boots_and_refuses_every_mutation() {
    let out = Command::new("python3")
        .arg("-I")
        .arg(Path::new(ROOT).join("scripts/grade-vm-shared2-witness.py"))
        .arg("--self-test")
        .output()
        .expect("python3 must be available");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{text}");
    assert!(text.contains("self-test ok: 4 logs, "), "{text}");
}

/// The same for the grader of deliveries into a sleeping receiver (VM-COPYOUT3).
#[test]
fn the_parked_delivery_grader_passes_its_three_boots_and_refuses_every_mutation() {
    let out = Command::new("python3")
        .arg("-I")
        .arg(Path::new(ROOT).join("scripts/grade-vm-copyout3-witness.py"))
        .arg("--self-test")
        .output()
        .expect("python3 must be available");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{text}");
    assert!(text.contains("self-test ok: 3 logs, "), "{text}");
}

/// Default off in every package, and no core smoke or witness smoke but its own turns it on.
#[test]
fn the_witness_is_off_unless_its_own_smoke_builds_it() {
    for manifest in [
        "Cargo.toml",
        "crates/yarm-control-plane-servers/Cargo.toml",
        "crates/yarm-driver-servers/Cargo.toml",
        "crates/yarm-fs-servers/Cargo.toml",
    ] {
        let s = fs::read_to_string(Path::new(ROOT).join(manifest)).expect("manifest");
        // Once, and in the kernel's own manifest under the name that the full-endpoint witness
        // uses for its kernel (VM-COPYOUT2A).
        let alias = s
            .matches("\nipc-park-pages-witness = [\"vm-shared2-witness\"]\n")
            .count();
        assert_eq!(alias, usize::from(manifest == "Cargo.toml"), "{manifest}");
        // And once under the name of VM-COPYOUT3's own image.
        let own = s
            .matches("\nvm-copyout3-witness = [\"vm-shared2-witness\"]\n")
            .count();
        assert_eq!(own, 1, "{manifest}");
        assert_eq!(s.matches("vm-copyout3-witness").count(), 1, "{manifest}");
        assert_eq!(
            s.matches("vm-shared2-witness").count(),
            2 + alias,
            "{manifest}"
        );
        assert_eq!(
            s.matches("ipc-park-pages-witness").count(),
            alias,
            "{manifest}"
        );
    }
    for entry in fs::read_dir(Path::new(ROOT).join("scripts")).expect("scripts") {
        let path = entry.expect("entry").path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !name.ends_with(".sh")
            || name == "qemu-vm-shared2-witness-smoke.sh"
            || name == "qemu-vm-copyout3-witness-smoke.sh"
            || name == "qemu-riscv64-core-smoke.sh"
        {
            continue;
        }
        let s = fs::read_to_string(&path).expect("script");
        assert!(!s.contains("vm-shared2-witness"), "{name}");
        assert!(!s.contains("vm-copyout3-witness"), "{name}");
        assert!(
            !s.contains("ipc-park-pages-witness")
                || name == "qemu-ipc-residual2-park-witness-smoke.sh",
            "{name}"
        );
    }
}

/// The full-endpoint witness's grader (VM-COPYOUT2A): one boot of each architecture passes, and each
/// edit of it is refused by the rule that owns it.
#[test]
fn the_full_endpoint_grader_passes_its_three_boots_and_refuses_every_mutation() {
    let out = Command::new("python3")
        .arg("-I")
        .arg("scripts/grade-ipc-residual2-park-witness.py")
        .arg("--self-test")
        .current_dir(ROOT)
        .output()
        .expect("python3 must be available");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{text}");
    assert!(text.contains("SELF_TEST cases=132 failed=0"), "{text}");
}
