// SPDX-License-Identifier: Apache-2.0

//! VFS-RING1 recovery — `runtime::startup_slots_exclusive` across a panic unwind.
//!
//! The guard is audited in doc/KERNEL_UNLOCKING.md as releasing and restoring on a panic unwind
//! as well as on a normal drop. The workspace's `profile.dev` sets `panic = "abort"`; Cargo builds
//! hosted test binaries with unwinding regardless, and this file shows the claim instead of
//! assuming it: a thread holding the guard installs values distinguishable from the ones it found
//! and panics; the panic is caught at the join (the process did not abort), the guard is free again
//! within a bound (it did not leak, so no later holder spins forever), and the slots read back as
//! they were before the panicking holder took them.
//!
//! A test binary of its own, so the slot values seen here belong to this process alone.

use std::sync::mpsc;
use std::time::Duration;

use yarm_user_rt::runtime::{
    install_startup_arg_slots, startup_arg_slot, startup_context, startup_slots_exclusive,
};

/// Every slot non-zero and distinct, so a value left behind cannot be mistaken for the baseline.
const INSTALLED: [u64; 18] = [
    0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x5b, 0x5c, 0x5d, 0x5e, 0x5f, 0x60,
    0x61, 0x62,
];

/// Take the guard on a helper thread and report all 18 raw slots, or fail if it cannot be taken
/// within `bound` (a leaked guard would otherwise hang the test).
fn read_under_guard_within(bound: Duration) -> [u64; 18] {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _slots = startup_slots_exclusive();
        let mut slots = [0u64; 18];
        for (index, slot) in slots.iter_mut().enumerate() {
            *slot = startup_arg_slot(index).expect("18 slots");
        }
        assert_eq!(startup_arg_slot(18), None, "exactly 18 slots");
        let _ = tx.send(slots);
    });
    match rx.recv_timeout(bound) {
        Ok(slots) => slots,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            panic!("the startup-slot guard was not free within {bound:?}: it leaked")
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("the slot reader itself failed"),
    }
}

#[test]
fn a_panic_while_holding_the_startup_slot_guard_releases_it_and_restores_the_slots() {
    let bound = Duration::from_secs(30);
    let before = read_under_guard_within(bound);

    let holder = std::thread::spawn(|| {
        let _slots = startup_slots_exclusive();
        install_startup_arg_slots(INSTALLED);
        // The installed values are visible inside the interval ...
        assert_eq!(startup_context().task_id, 0x51);
        assert_eq!(startup_context().process_manager_caps(), Some((0x52, 0x53)));
        // ... and the holder fails while it still holds the guard.
        panic!("VFS-RING1 recovery: deliberate panic while holding the startup-slot guard");
    });
    let joined = holder.join();
    let payload = joined.expect_err("the holder panicked, and the panic unwound to the join");
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .unwrap_or("<non-str payload>");
    assert!(
        message.contains("deliberate panic while holding the startup-slot guard"),
        "the caught panic is the holder's own: {message}"
    );

    let after = read_under_guard_within(bound);
    assert_eq!(after, before, "the unwind restored all 18 slots");
    for (index, value) in INSTALLED.iter().enumerate() {
        assert_ne!(
            after[index], *value,
            "slot {index}'s installed value did not survive"
        );
    }
}
