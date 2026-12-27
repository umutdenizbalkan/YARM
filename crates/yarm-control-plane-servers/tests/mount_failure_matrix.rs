// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! CI-RESTORE1: init's mount-plan telemetry and failure matrix, against the code init owns today
//! (`InitService::execute_mount_plan_with_fail_at`). Restores `kernel::sim::tests::{
//! deterministic_mount_fallback_telemetry_is_reported, mount_failure_matrix_*}`, deleted with
//! `src/kernel/sim.rs`; the CI gate kept filtering for them and ran nothing.
//!
//! Every injected failure is checked against the full plan that completes without it, so a step that
//! really fails cannot pass for an injected one.

use yarm_control_plane_servers::control_plane::init::{
    InitService, MountPlan, MountRecoveryReport, MountServiceKind,
};

const EXT4_STEP: usize = 3;

fn init_with(allow_fallback_to_fat: bool) -> InitService {
    let mut plan = MountPlan::baseline();
    plan.allow_fallback_to_fat = allow_fallback_to_fat;
    let mut init = InitService::new();
    init.set_mount_plan(plan).expect("plan");
    init
}

#[test]
fn deterministic_mount_fallback_telemetry_is_reported() {
    let plan = MountPlan::baseline();
    assert_eq!(plan.order[EXT4_STEP], Some(MountServiceKind::Ext4));
    // Twice: the report is a function of the plan and the fail point.
    for _ in 0..2 {
        let report = InitService::new()
            .execute_mount_plan_with_fail_at(Some(EXT4_STEP))
            .expect("ext4 failure recovers on FAT");
        assert_eq!(
            report,
            MountRecoveryReport {
                mounted_count: 4, // initramfs, ramfs, devfs, and FAT in place of ext4
                recovered_with_fat: true,
            }
        );
    }
}

/// The clean control for every injected failure below: nothing shortened, no fallback, all four mount.
#[test]
fn full_baseline_plan_mounts_all_four_without_fallback() {
    for fallback in [false, true] {
        let init = init_with(fallback);
        assert_eq!(init.mount_plan().count, 4);
        // No injection, and an injection point the plan never reaches.
        for fail_at in [None, Some(4)] {
            assert_eq!(
                init.execute_mount_plan_with_fail_at(fail_at),
                Ok(MountRecoveryReport {
                    mounted_count: 4,
                    recovered_with_fat: false,
                }),
                "fallback={fallback} fail_at={fail_at:?}"
            );
        }
    }
}

#[test]
fn mount_failure_matrix_without_fallback_fails_all_fail_points() {
    let init = init_with(false);
    assert!(
        init.execute_mount_plan_with_fail_at(None).is_ok(),
        "the injected failure must be the only one"
    );
    for at in 0..init.mount_plan().count {
        assert!(
            init.execute_mount_plan_with_fail_at(Some(at)).is_err(),
            "a failure at step {at} must not be hidden without fallback"
        );
    }
}

#[test]
fn mount_failure_matrix_with_fallback_recovers() {
    let init = init_with(true);
    for at in 0..init.mount_plan().count {
        assert_eq!(
            init.execute_mount_plan_with_fail_at(Some(at)),
            Ok(MountRecoveryReport {
                mounted_count: at + 1, // the steps before it, and FAT
                recovered_with_fat: true,
            }),
            "failure at step {at}"
        );
    }
}
