// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

/// VFS-PERF1 — the benchmark fixture, hold backend and client roles (wired into the service loop
/// only under `vfs-perf-witness`).
pub mod perf_witness;
// VFS-RING1 — the queue-pair witness's client role and fixture (`vfs-ring-witness`).
pub mod ring_witness;
pub mod service;
/// VFS-SESSION1 — delegated file sessions: direct inline and registered-window I/O.
pub mod session;
/// VFS-SESSION1 — the delegated-session client and counters of the same benchmark.
pub mod session_witness;
pub mod tree;

pub use service::{
    RAMFS_DEFAULT_MOUNT_PREFIX, RAMFS_MOUNT_CONFIG_FLAG_READONLY, RamFsMountConfig, RamFsService,
    RamFsServiceStartup, RamFsStartupConfig, run, run_with_config,
};
pub use tree::{
    RAMFS_BOOT_PATH, RAMFS_BOOT_PATH_PTR, RAMFS_DEFAULT_MAX_BYTES, RAMFS_DEFAULT_MAX_NODES,
    RamFsBackend, RamFsError, RamFsLimits, RamFsMetrics, RamFsNodeKind,
};
