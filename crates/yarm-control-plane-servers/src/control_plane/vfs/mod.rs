// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

/// VFS-PERF1 — whether VFS's per-request trace is compiled in: the routine success-path markers
/// (receipt, routing, backend forwarding and reply, descriptor open/close and state, grant relay
/// and hold) are opt-in through the `vfs-request-trace` feature. Errors, refusals, lifecycle events
/// and mount administration are always logged. `doc/VFS.md` §3.5.
pub const REQUEST_TRACE: bool = cfg!(feature = "vfs-request-trace");

/// One per-request trace line (VFS-PERF1): `user_log!` behind [`REQUEST_TRACE`]. With the trace
/// off, the arguments are not evaluated and nothing is formatted (`yarm_user_rt::log_if!`).
macro_rules! vfs_trace {
    ($($arg:tt)*) => {
        yarm_user_rt::log_if!($crate::control_plane::vfs::REQUEST_TRACE, $($arg)*)
    };
}

pub(crate) mod lanes;
pub(crate) mod locked;
pub mod mount_table;
pub mod path;
pub(crate) mod router;
pub mod service;

pub use mount_table::VfsMountTable;
pub use service::run;
