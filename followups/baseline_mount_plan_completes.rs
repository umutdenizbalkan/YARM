// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan
// CI-RESTORE1 failing reproducer (NOT in the delivery branch).
// Place in crates/yarm-control-plane-servers/tests/ and run:
//   cargo test -p yarm-control-plane-servers --test baseline_mount_plan_completes
use yarm_control_plane_servers::control_plane::init::InitService;

/// With no injected failure, the baseline mount plan should complete. It returns WrongObject:
/// `run_mount_ext4` does a write cycle and ext4_srv is strictly read-only.
#[test]
fn baseline_mount_plan_completes() {
    let r = InitService::new().execute_mount_plan_with_fail_at(None);
    assert!(r.is_ok(), "{r:?}");
}
