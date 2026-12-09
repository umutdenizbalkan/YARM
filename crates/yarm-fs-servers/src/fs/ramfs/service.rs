// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

use super::super::common::service::FsService;
use super::super::common::vfs_ipc::{
    CloseRequest, ReadWriteRequest, VfsError, close_message, openat_inline_message, read_message,
    statx_inline_message, write_message,
};
use super::tree::{RAMFS_BOOT_PATH, RamFsBackend, RamFsLimits, RamFsMetrics};
use yarm_srv_common::service_loop::run_typed_request_loop;
use yarm_srv_common::vfs_reply::VfsReply;
use yarm_user_rt::ipc::Message;

pub type RamFsService = FsService<RamFsBackend>;

pub const RAMFS_DEFAULT_MOUNT_PREFIX: &[u8] = b"/ram";
pub const RAMFS_MOUNT_CONFIG_FLAG_READONLY: u16 = 1 << 0;
pub const RAMFS_MOUNT_CONFIG_SOURCE_STARTUP_WORDS: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RamFsMountConfig {
    pub prefix: [u8; 8],
    pub prefix_len: u8,
    pub readonly: bool,
    pub max_bytes: u32,
}

impl RamFsMountConfig {
    pub const fn default_compat() -> Self {
        Self {
            prefix: [b'/', b'r', b'a', b'm', 0, 0, 0, 0],
            prefix_len: 4,
            readonly: false,
            max_bytes: super::tree::RAMFS_DEFAULT_MAX_BYTES as u32,
        }
    }

    pub fn new(prefix: &[u8], readonly: bool, max_bytes: u32) -> Option<Self> {
        if prefix.is_empty() || prefix.len() > 8 || prefix[0] != b'/' {
            return None;
        }
        let mut out = [0u8; 8];
        out[..prefix.len()].copy_from_slice(prefix);
        Some(Self {
            prefix: out,
            prefix_len: prefix.len() as u8,
            readonly,
            max_bytes,
        })
    }

    pub fn prefix(&self) -> &[u8] {
        &self.prefix[..self.prefix_len as usize]
    }

    pub fn encode_startup_words(self) -> (u64, u64) {
        let mut prefix_word = 0u64;
        let mut idx = 0usize;
        while idx < self.prefix.len() {
            prefix_word |= (self.prefix[idx] as u64) << (idx * 8);
            idx += 1;
        }
        let flags = if self.readonly {
            RAMFS_MOUNT_CONFIG_FLAG_READONLY
        } else {
            0
        };
        let meta = (self.max_bytes as u64)
            | ((flags as u64) << 32)
            | ((self.prefix_len as u64) << 48)
            | ((RAMFS_MOUNT_CONFIG_SOURCE_STARTUP_WORDS as u64) << 56);
        (prefix_word, meta)
    }

    pub fn decode_startup_words(prefix_word: u64, meta: u64) -> Option<Self> {
        if prefix_word == 0 || meta == 0 {
            return None;
        }
        let prefix_len = ((meta >> 48) & 0xff) as u8;
        if prefix_len == 0 || prefix_len > 8 {
            return None;
        }
        let source = ((meta >> 56) & 0xff) as u8;
        if source != RAMFS_MOUNT_CONFIG_SOURCE_STARTUP_WORDS {
            return None;
        }
        let mut prefix = [0u8; 8];
        let mut idx = 0usize;
        while idx < 8 {
            prefix[idx] = ((prefix_word >> (idx * 8)) & 0xff) as u8;
            idx += 1;
        }
        if prefix[0] != b'/' {
            return None;
        }
        let flags = ((meta >> 32) & 0xffff) as u16;
        Some(Self {
            prefix,
            prefix_len,
            readonly: (flags & RAMFS_MOUNT_CONFIG_FLAG_READONLY) != 0,
            max_bytes: (meta & 0xffff_ffff) as u32,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RamFsStartupConfig {
    pub mount_config: Option<RamFsMountConfig>,
}

impl RamFsStartupConfig {
    pub const fn default_compat() -> Self {
        Self {
            mount_config: Some(RamFsMountConfig::default_compat()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RamFsServiceStartup {
    Mounted { mount_config: RamFsMountConfig },
    MountFailed(VfsError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RamFsLoopSummary {
    pub fd: u64,
    pub write_len: u64,
    pub read_len: u64,
    pub statx_value: u64,
    pub handled: usize,
    pub metrics: RamFsMetrics,
}

pub fn startup_config_from_runtime() -> RamFsStartupConfig {
    let raw_prefix = yarm_user_rt::runtime::startup_arg_slot(
        yarm_user_rt::runtime::STARTUP_SLOT_SERVICE_EXTRA_CAP_1,
    )
    .unwrap_or(0);
    let raw_meta =
        yarm_user_rt::runtime::startup_arg_slot(yarm_user_rt::runtime::STARTUP_SLOT_INITRD_PTR)
            .unwrap_or(0);
    RamFsStartupConfig {
        mount_config: RamFsMountConfig::decode_startup_words(raw_prefix, raw_meta),
    }
}

pub fn service_from_startup_config(
    config: RamFsStartupConfig,
) -> Result<(RamFsService, RamFsMountConfig), RamFsServiceStartup> {
    let mount_config = config.mount_config.unwrap_or_else(|| {
        yarm_user_rt::user_log!("RAMFS_CONFIG_DEFAULT prefix=/ram reason=missing-config");
        RamFsMountConfig::default_compat()
    });
    if config.mount_config.is_some() {
        yarm_user_rt::user_log!(
            "RAMFS_CONFIG_FOUND prefix={}",
            alloc::string::String::from_utf8_lossy(mount_config.prefix())
        );
    }
    let backend = RamFsBackend::with_limits(RamFsLimits {
        max_bytes: mount_config.max_bytes as usize,
        max_nodes: super::tree::RAMFS_DEFAULT_MAX_NODES,
    });
    Ok((RamFsService::with_backend(backend), mount_config))
}

fn decode_reply_u64(reply: Message) -> u64 {
    VfsReply::from_opcode_payload_checked(reply.opcode, reply.as_slice())
        .expect("decode vfs reply")
        .as_u64()
}

fn scripted_bootstrap_requests() -> Result<[Message; 1], VfsError> {
    Ok([openat_inline_message(0, RAMFS_BOOT_PATH, 0, 0)?])
}

fn scripted_bootstrap_io(fd: u64) -> Result<[Message; 4], VfsError> {
    Ok([
        write_message(ReadWriteRequest {
            fd,
            buf_ptr: 0,
            len: 64,
        })?,
        close_message(CloseRequest { fd })?,
        openat_inline_message(0, RAMFS_BOOT_PATH, 0, 0)?,
        statx_inline_message(0, RAMFS_BOOT_PATH, 0, 0)?,
    ])
}

pub fn run_request_batch<const N: usize>(
    service: &mut RamFsService,
    requests: [Message; N],
) -> Result<[Message; N], VfsError> {
    run_typed_request_loop(service, requests)
}

pub fn run_request_loop(service: &mut RamFsService) -> Result<RamFsLoopSummary, VfsError> {
    let open = run_request_batch(service, scripted_bootstrap_requests()?)?[0];
    let fd = decode_reply_u64(open);

    let io = run_request_batch(service, scripted_bootstrap_io(fd)?)?;
    let write_len = decode_reply_u64(io[0]);
    let reopened_fd = decode_reply_u64(io[2]);
    let read_reply = run_request_batch(
        service,
        [read_message(ReadWriteRequest {
            fd: reopened_fd,
            buf_ptr: 0,
            len: 32,
        })?],
    )?[0];
    let read_len = decode_reply_u64(read_reply);
    let statx_value = decode_reply_u64(io[3]);

    Ok(RamFsLoopSummary {
        fd: reopened_fd,
        write_len,
        read_len,
        statx_value,
        handled: service.handled_count(),
        metrics: service.backend().metrics(),
    })
}

pub fn run_with_config(config: RamFsStartupConfig) -> RamFsServiceStartup {
    yarm_user_rt::user_log!("RAMFS_SRV_ENTRY");
    match service_from_startup_config(config) {
        Ok((mut svc, mount_config)) => match run_request_loop(&mut svc) {
            Ok(summary) => {
                yarm_user_rt::user_log!(
                    "RAMFS_MOUNT_READY prefix={} fd={} read_len={} write_len={} handled={}",
                    alloc::string::String::from_utf8_lossy(mount_config.prefix()),
                    summary.fd,
                    summary.read_len,
                    summary.write_len,
                    summary.handled
                );
                RamFsServiceStartup::Mounted { mount_config }
            }
            Err(err) => {
                yarm_user_rt::user_log!("RAMFS_MOUNT_FAILED reason={:?}", err);
                RamFsServiceStartup::MountFailed(err)
            }
        },
        Err(err) => err,
    }
}

/// VFS-CORRECT1B — the mount witness's file, present only in ramfs (seeded under
/// `vfs-mount-witness`): 192 bytes, `byte[i] = (i * 37 + 11) mod 256`. A read of it through the
/// VFS proves the request reached this backend and no other.
pub const RAMFS_WITNESS_PATH: &[u8] = b"/ram/vc1b-witness";
pub const RAMFS_WITNESS_LEN: usize = 192;

pub const fn ramfs_witness_byte(i: usize) -> u8 {
    ((i * 37 + 11) & 0xFF) as u8
}

/// Create and fill [`RAMFS_WITNESS_PATH`] through the backend's own file operations.
pub fn seed_witness_file(svc: &mut RamFsService) -> Result<usize, super::tree::RamFsError> {
    let mut bytes = [0u8; RAMFS_WITNESS_LEN];
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = ramfs_witness_byte(i);
    }
    let backend = svc.backend_mut();
    backend.create_file(RAMFS_WITNESS_PATH)?;
    let fd = backend.open_path(RAMFS_WITNESS_PATH)?;
    let written = backend.write_bytes(fd, &bytes)?;
    backend.close_fd(fd)?;
    Ok(written)
}

/// VFS-CORRECT1C — the fd witness's files, seeded by EVERY ramfs instance under
/// `vfs-fd-witness`. Init mounts a second instance at `/ram/b/`, so `/ram/vc1c-file` is served by
/// the first and `/ram/b/vc1c-file` by the second; both instances hold both files, with bytes
/// that depend on the serving instance's own TID, so the bytes a client reads name the backend
/// that served them.
pub const RAMFS_FD_WITNESS_FILES: [&[u8]; 3] = [
    b"/ram/vc1c-file",
    b"/ram/b/vc1c-file",
    b"/ram/vc1c-failreply",
];
pub const RAMFS_FD_WITNESS_LEN: usize = 96;
/// A STATX of any path ending in this answers `(next handle << 16) | open handles` (witness
/// accounting only; nothing is opened).
pub const RAMFS_FD_WITNESS_STAT_SUFFIX: &[u8] = b"/vc1c-stat";

pub const fn ramfs_fd_witness_byte(tid: u64, file: usize, i: usize) -> u8 {
    ((tid as usize)
        .wrapping_mul(29)
        .wrapping_add(file * 83)
        .wrapping_add(i * 11)
        .wrapping_add(5)
        & 0xFF) as u8
}

/// Create `/ram/b` and the three witness files through the backend's own file operations.
pub fn seed_fd_witness_files(
    svc: &mut RamFsService,
    tid: u64,
) -> Result<(), super::tree::RamFsError> {
    let backend = svc.backend_mut();
    backend.mkdir_path(b"/ram/b")?;
    for (file, path) in RAMFS_FD_WITNESS_FILES.iter().enumerate() {
        let mut bytes = [0u8; RAMFS_FD_WITNESS_LEN];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = ramfs_fd_witness_byte(tid, file, i);
        }
        backend.create_file(path)?;
        let fd = backend.open_path(path)?;
        backend.write_bytes(fd, &bytes)?;
        backend.close_fd(fd)?;
    }
    Ok(())
}

/// The witness stat hook: `Some(reply)` for a STATX of a `…/vc1c-stat` path.
pub fn fd_witness_stat_reply(svc: &RamFsService, msg: &Message) -> Option<Message> {
    use yarm_ipc_abi::vfs_abi::{StatxInlinePath, VFS_OP_STATX, VfsCompletion};
    if msg.opcode != VFS_OP_STATX {
        return None;
    }
    let args = StatxInlinePath::decode(msg.as_slice())?;
    if !args.path.ends_with(RAMFS_FD_WITNESS_STAT_SUFFIX) {
        return None;
    }
    let (next, live) = svc.backend().handle_stats();
    let (bytes, len) = VfsCompletion::ok(VFS_OP_STATX, (next << 16) | live as u64, 0).encode(&[])?;
    Message::with_header(0, 0, 0, None, &bytes[..len]).ok()
}

/// VFS-SESSION1: this instance's epoch (its start time; distinct per instance).
fn session_epoch() -> u64 {
    yarm_user_rt::syscall::clock_gettime(1)
        .ok()
        .and_then(|t| t.as_ns())
        .unwrap_or(0)
        | 1
}

fn run_resident_service_loop(svc: &mut RamFsService, readonly: bool) {
    #[cfg(feature = "vfs-mount-witness")]
    match seed_witness_file(svc) {
        Ok(n) => yarm_user_rt::user_log!("RAMFS_WITNESS_SEEDED path=/ram/vc1b-witness len={}", n),
        Err(e) => yarm_user_rt::user_log!("RAMFS_WITNESS_SEED_FAIL err={:?}", e),
    }
    #[cfg(feature = "vfs-fd-witness")]
    {
        let tid =
            yarm_user_rt::runtime::startup_arg_slot(yarm_user_rt::runtime::STARTUP_SLOT_TASK_ID)
                .unwrap_or(0);
        let r = seed_fd_witness_files(svc, tid);
        let (next, live) = svc.backend().handle_stats();
        yarm_user_rt::user_log!(
            "RAMFS_FD_WITNESS_SEEDED tid={} ok={} next_handle={} open_handles={}",
            tid,
            r.is_ok() as u8,
            next,
            live
        );
    }
    #[cfg(feature = "vfs-perf-witness")]
    {
        let r = super::perf_witness::seed_perf_files(svc);
        yarm_user_rt::user_log!(
            "RAMFS_PERF_SEEDED ok={} files={} len={}",
            r.is_ok() as u8,
            super::perf_witness::VP1_FILES + 1,
            super::perf_witness::VP1_FILE_LEN
        );
    }
    let ctx = yarm_user_rt::runtime::startup_context();
    if let Some(recv_cap) = ctx.process_manager_service_recv_ep {
        yarm_user_rt::user_log!("RAMFS_SRV_RECV_CAP cap={}", recv_cap);
        yarm_user_rt::user_log!("RAMFS_SRV_BLOCKING_RECV_LOOP");
        #[cfg(feature = "vfs-perf-witness")]
        let mut perf = super::perf_witness::PerfState::new(recv_cap);
        // VFS-SESSION1: ramfs makes no calls of its own, so its reply endpoint is spare: it is
        // given to VFS as this mount's lane, once (`VFS_BACKEND_OP_LANE_EP`).
        let mut lane_ep = ctx.process_manager_reply_recv_cap;
        // VFS-SESSION1: delegated file sessions (`session.rs`). Registered windows arrive on the
        // admin endpoint PM provisions for this image; without one, registration is refused and
        // inline sessions still work.
        let mut direct = super::session::DirectServer::new(session_epoch());
        direct.readonly = readonly;
        let mut direct_os = super::session::SyscallDirectOs {
            reg: crate::common::regio::SyscallRegOs {
                admin_recv: ctx.service_admin_recv_ep.unwrap_or(0),
            },
        };
        yarm_user_rt::user_log!(
            "RAMFS_SESSION_READY epoch={} admin_recv={} readonly={}",
            direct.epoch(),
            ctx.service_admin_recv_ep.unwrap_or(0),
            readonly as u8
        );
        loop {
            // VFS-RING1: with queue pairs live, a pass over them comes first. After a pass that
            // accepted work the endpoint is only polled (NR 5, deadline 0), so requests and rings
            // interleave; otherwise the rings are armed and re-read (`arm_rings`) and the server
            // blocks only if the re-read found nothing. Without rings: the blocking receive.
            let got = if direct.has_rings() {
                if direct.poll_rings(&mut direct_os, svc.backend_mut()) {
                    // SAFETY: ramfs_srv owns its service recv endpoint; a zero deadline polls.
                    match unsafe { yarm_user_rt::syscall::ipc_recv_v2_timeout_quiet(recv_cap, 0) } {
                        Ok(Some(r)) => Ok(Some(r)),
                        _ => continue,
                    }
                } else if direct.arm_rings(&mut direct_os) {
                    // The re-read found work: stay awake (and say so, producers need not ring).
                    direct.rings_awake(&mut direct_os);
                    continue;
                } else {
                    // SAFETY: as below.
                    let r = unsafe { yarm_user_rt::syscall::ipc_recv_v2(recv_cap) };
                    direct.rings_awake(&mut direct_os);
                    r
                }
            } else {
                // SAFETY: ramfs_srv owns its startup-provided service recv endpoint.
                unsafe { yarm_user_rt::syscall::ipc_recv_v2(recv_cap) }
            };
            match got {
                Ok(Some(received)) => {
                    if yarm_ipc_abi::ring_abi::is_doorbell(
                        received.message.opcode,
                        received.message.as_slice(),
                    ) {
                        direct.rings.counters.doorbells += 1;
                    }
                    // VFS-PERF1: init's benchmark commands and the held STATX, before the
                    // reply-capability check (a release or a client setup is a plain NR 1).
                    #[cfg(feature = "vfs-perf-witness")]
                    perf.note_rings(&direct);
                    #[cfg(feature = "vfs-perf-witness")]
                    if perf.on_message(&received) {
                        continue;
                    }
                    let msg = received.message;
                    let Some(reply_cap) = received.reply_cap else {
                        continue;
                    };
                    // VFS-SESSION1: VFS's lane for this mount — the spare reply endpoint, once,
                    // to the administrator (init) only.
                    if msg.opcode == yarm_ipc_abi::vfs_abi::VFS_BACKEND_OP_LANE_EP {
                        let lane = match (received.sender_tid, lane_ep.take()) {
                            (1, Some(ep)) => Some(ep),
                            (_, other) => {
                                lane_ep = other;
                                None
                            }
                        };
                        let status = if lane.is_some() {
                            0
                        } else {
                            yarm_ipc_abi::vfs_abi::VFS_STATUS_ERR_PERMISSION
                        };
                        let flags = if lane.is_some() {
                            yarm_user_rt::ipc::Message::FLAG_CAP_TRANSFER
                        } else {
                            0
                        };
                        if let Ok(r) = yarm_user_rt::ipc::Message::with_header(
                            0,
                            0,
                            flags,
                            lane,
                            &status.to_le_bytes(),
                        ) {
                            // SAFETY: the one-shot reply capability of init's request.
                            let sent =
                                unsafe { yarm_user_rt::syscall::ipc_reply_settled(reply_cap, &r) };
                            yarm_user_rt::user_log!(
                                "RAMFS_LANE_EP_DONATED sender_tid={} cap={} status={} sent={}",
                                received.sender_tid,
                                lane.unwrap_or(0),
                                status,
                                sent.is_ok() as u8
                            );
                        }
                        continue;
                    }
                    // VFS-SESSION1: a session message (VFS's open or close of a session, the
                    // administrator's TRUST_VFS, or an owner's direct I/O) is served here.
                    if let Some(r) =
                        direct.handle(&mut direct_os, svc.backend_mut(), &msg, reply_cap)
                    {
                        #[cfg(feature = "vfs-perf-witness")]
                        perf.note_direct(&direct);
                        // SAFETY: the one-shot reply capability of this request.
                        if let Err(err) =
                            unsafe { yarm_user_rt::syscall::ipc_reply_settled(reply_cap, &r) }
                        {
                            yarm_user_rt::user_log!("RAMFS_REPLY_REFUSED err={:?}", err);
                        }
                        continue;
                    }
                    #[cfg(feature = "vfs-fd-witness")]
                    if let Some(r) = fd_witness_stat_reply(svc, &msg) {
                        // SAFETY: the one-shot reply capability of this request.
                        if let Err(err) =
                            unsafe { yarm_user_rt::syscall::ipc_reply_settled(reply_cap, &r) }
                        {
                            yarm_user_rt::user_log!("RAMFS_REPLY_REFUSED err={:?}", err);
                        }
                        continue;
                    }
                    // VFS-CORRECT1A: router-forwarded operations are answered with a payload completion.
                    let response = svc.handle_completion(msg);
                    #[cfg(feature = "vfs-fd-witness")]
                    if matches!(
                        msg.opcode,
                        yarm_ipc_abi::vfs_abi::VFS_OP_OPENAT | yarm_ipc_abi::vfs_abi::VFS_OP_CLOSE
                    ) {
                        let (next, live) = svc.backend().handle_stats();
                        let handle =
                            yarm_ipc_abi::vfs_abi::VfsCompletion::decode(response.as_slice())
                                .map(|(c, _)| {
                                    if msg.opcode == yarm_ipc_abi::vfs_abi::VFS_OP_OPENAT {
                                        c.value
                                    } else {
                                        c.fd
                                    }
                                })
                                .unwrap_or(u64::MAX);
                        yarm_user_rt::user_log!(
                            "RAMFS_FD_COUNT op={} handle={} next_handle={} open_handles={}",
                            msg.opcode,
                            handle,
                            next,
                            live
                        );
                    }
                    #[cfg(feature = "vfs-perf-witness")]
                    let response = perf.outgoing(msg.opcode, response);
                    if let Err(err) =
                        unsafe { yarm_user_rt::syscall::ipc_reply_settled(reply_cap, &response) }
                    {
                        yarm_user_rt::user_log!("RAMFS_REPLY_REFUSED err={:?}", err);
                    }
                }
                _ => {
                    let _ = yarm_user_rt::syscall::yield_now();
                }
            }
        }
    } else {
        yarm_user_rt::user_log!("RAMFS_SRV_NO_RECV_CAP_RESIDENT_YIELD");
        loop {
            let _ = yarm_user_rt::syscall::yield_now();
        }
    }
}

pub fn run_resident(config: RamFsStartupConfig) {
    yarm_user_rt::user_log!("RAMFS_SRV_ENTRY");
    match service_from_startup_config(config) {
        Ok((mut svc, mount_config)) => match run_request_loop(&mut svc) {
            Ok(summary) => {
                yarm_user_rt::user_log!(
                    "RAMFS_MOUNT_READY prefix={} fd={} read_len={} write_len={} handled={}",
                    alloc::string::String::from_utf8_lossy(mount_config.prefix()),
                    summary.fd,
                    summary.read_len,
                    summary.write_len,
                    summary.handled
                );
                yarm_user_rt::user_log!("RAMFS_SRV_READY");
                run_resident_service_loop(&mut svc, mount_config.readonly);
            }
            Err(err) => {
                yarm_user_rt::user_log!("RAMFS_MOUNT_FAILED reason={:?}", err);
            }
        },
        Err(RamFsServiceStartup::MountFailed(err)) => {
            yarm_user_rt::user_log!("RAMFS_MOUNT_FAILED startup reason={:?}", err);
        }
        Err(_) => {
            yarm_user_rt::user_log!("RAMFS_MOUNT_FAILED startup reason=unknown");
        }
    }
}

pub fn run() {
    run_resident(startup_config_from_runtime());
}

#[cfg(test)]
mod tests {
    use super::super::super::common::vfs_ipc::{
        CloseRequest, MountNamespacePolicy, MountRouter, close_message, openat_inline_message,
        read_message, statx_inline_message, write_message,
    };
    use super::super::super::common::vfs_service::VfsService;
    use super::super::super::initramfs::{INITRAMFS_BOOT_MARKER_PATH_PTR, InitramfsBackend};
    use super::super::tree::{RAMFS_BOOT_PATH_PTR, RamFsNodeKind};
    use super::*;
    use yarm_ipc_abi::vfs_abi::{OpenAtInlinePath, ReadWriteArgs, StatxInlinePath, VFS_OP_OPENAT};
    use yarm_srv_common::vfs_core::VfsBackend;
    use yarm_user_rt::ipc::Message;

    #[test]
    fn ramfs_service_supports_write_read_and_stat_with_metrics() {
        let mut svc = RamFsService::with_backend(RamFsBackend::new());
        let summary = run_request_loop(&mut svc).expect("loop");
        assert_eq!(summary.fd, 101);
        assert_eq!(summary.write_len, 64);
        assert_eq!(summary.read_len, 32);
        assert_eq!(summary.handled, 6);
        assert_eq!(summary.metrics.open_count, 2);
        assert_eq!(summary.metrics.write_count, 1);
        assert_eq!(summary.metrics.read_count, 1);
        assert_eq!(summary.metrics.statx_count, 1);
    }

    #[test]
    fn ramfs_protocol_vectors_match_frozen_vfs_codec() {
        let open = openat_inline_message(0, RAMFS_BOOT_PATH, 0, 0).expect("open");
        assert_eq!(open.opcode, VFS_OP_OPENAT);
        let decoded_open = OpenAtInlinePath::decode(open.as_slice()).expect("decode open");
        assert_eq!(decoded_open.path, RAMFS_BOOT_PATH);

        let write = write_message(ReadWriteRequest {
            fd: 100,
            buf_ptr: 0,
            len: 8,
        })
        .expect("write");
        assert_eq!(write.as_slice(), &ReadWriteArgs::new(100, 0, 8).encode());

        let stat = statx_inline_message(0, RAMFS_BOOT_PATH, 0, 0).expect("stat");
        let decoded_stat = StatxInlinePath::decode(stat.as_slice()).expect("decode stat");
        assert_eq!(decoded_stat.path, RAMFS_BOOT_PATH);
    }

    #[test]
    fn ramfs_protocol_rejects_malformed_openat_payload() {
        let mut svc = RamFsService::with_backend(RamFsBackend::new());
        let malformed = Message::with_header(0, VFS_OP_OPENAT, 0, None, &[1, 2, 3]).expect("msg");
        assert_eq!(svc.handle(malformed), Err(VfsError::Malformed));
    }

    #[test]
    fn ramfs_mount_gate_routes_with_policy_denial() {
        let router = MountRouter::new(0xB000, RamFsBackend::new(), InitramfsBackend::new(4096));
        let mut svc = VfsService::with_backend(router);
        svc.mount(RAMFS_BOOT_PATH_PTR, 1).expect("mount ramfs");
        svc.mount(INITRAMFS_BOOT_MARKER_PATH_PTR, 2)
            .expect("mount initramfs");
        svc.set_policy(
            MountNamespacePolicy::deny_all()
                .with_prefix(b"/ram")
                .with_prefix(b"/initramfs"),
        );

        let open_ramfs = svc
            .handle_request(openat_inline_message(0, RAMFS_BOOT_PATH, 0, 0).expect("open"))
            .expect("ramfs open");
        assert_eq!(open_ramfs.opcode, VFS_OP_OPENAT);

        let denied = svc.handle_request(openat_inline_message(0, b"denied", 0, 0).expect("open"));
        assert_eq!(denied, Err(VfsError::PermissionDenied));
    }

    #[test]
    fn ramfs_lifecycle_gate_covers_mount_failure_recovery_and_close() {
        let mut svc = VfsService::with_backend(RamFsBackend::new());
        svc.mount(RAMFS_BOOT_PATH_PTR, 1).expect("mount");
        let open = svc
            .handle_request(openat_inline_message(0, RAMFS_BOOT_PATH, 0, 0).expect("open"))
            .expect("open reply");
        let fd = decode_reply_u64(open);

        svc.mark_mount_failed(RAMFS_BOOT_PATH_PTR)
            .expect("mark failed");
        svc.recover_mount(RAMFS_BOOT_PATH_PTR).expect("recover");

        let _ = svc
            .handle_request(close_message(CloseRequest { fd }).expect("close req"))
            .expect("close");
        assert_eq!(
            svc.handle_request(
                read_message(ReadWriteRequest {
                    fd,
                    buf_ptr: 0,
                    len: 1,
                })
                .expect("read"),
            ),
            Err(VfsError::BadFd)
        );
        svc.unmount(RAMFS_BOOT_PATH_PTR).expect("unmount");
    }

    #[test]
    fn ramfs_inflight_fd_survives_mount_failure_until_close() {
        let mut svc = VfsService::with_backend(RamFsBackend::new());
        svc.mount(RAMFS_BOOT_PATH_PTR, 1).expect("mount");
        let open = svc
            .handle_request(openat_inline_message(0, RAMFS_BOOT_PATH, 0, 0).expect("open"))
            .expect("open reply");
        let fd = decode_reply_u64(open);
        svc.mark_mount_failed(RAMFS_BOOT_PATH_PTR)
            .expect("mark failed");

        let read_ok = svc
            .handle_request(
                read_message(ReadWriteRequest {
                    fd,
                    buf_ptr: 0,
                    len: 1,
                })
                .expect("read"),
            )
            .expect("read while failed");
        assert_eq!(decode_reply_u64(read_ok), 0);

        let _ = svc
            .handle_request(close_message(CloseRequest { fd }).expect("close req"))
            .expect("close");
    }

    #[test]
    fn ramfs_config_pack_unpack_contract() {
        let default = RamFsMountConfig::default_compat();
        assert_eq!(default.prefix(), b"/ram");
        assert!(!default.readonly);

        for (prefix, readonly, max_bytes) in [
            (b"/ram".as_slice(), false, 4096u32),
            (b"/mnt/ram".as_slice(), true, 8192u32),
            (b"/1234567".as_slice(), false, u32::MAX),
        ] {
            let config = RamFsMountConfig::new(prefix, readonly, max_bytes).expect("config");
            let (prefix_word, meta) = config.encode_startup_words();
            let decoded =
                RamFsMountConfig::decode_startup_words(prefix_word, meta).expect("decode");
            assert_eq!(decoded.prefix(), prefix);
            assert_eq!(decoded.readonly, readonly);
            assert_eq!(decoded.max_bytes, max_bytes);
            assert_eq!(decoded, config);
        }

        assert!(RamFsMountConfig::new(b"relative", false, 1).is_none());
        assert!(RamFsMountConfig::new(b"/too-long", false, 1).is_none());
        assert!(RamFsMountConfig::decode_startup_words(0, 0).is_none());

        let (mut prefix_word, meta) = default.encode_startup_words();
        prefix_word &= !0xff;
        assert!(RamFsMountConfig::decode_startup_words(prefix_word, meta).is_none());

        let (prefix_word, mut meta) = default.encode_startup_words();
        meta &= !(0xffu64 << 56);
        assert!(RamFsMountConfig::decode_startup_words(prefix_word, meta).is_none());

        let (_, fallback) = service_from_startup_config(RamFsStartupConfig { mount_config: None })
            .expect("fallback service");
        assert_eq!(fallback, default);
    }

    #[test]
    fn run_with_config_mounts_configured_prefix() {
        let config = RamFsMountConfig::new(b"/mnt/ram", false, 4096).expect("config");
        let startup = RamFsStartupConfig {
            mount_config: Some(config),
        };
        assert_eq!(
            run_with_config(startup),
            RamFsServiceStartup::Mounted {
                mount_config: config
            }
        );
    }

    #[test]
    fn ramfs_vfs_write_read_close_and_statx() {
        let mut svc = RamFsService::with_backend(RamFsBackend::new());
        let open = svc
            .handle(openat_inline_message(0, RAMFS_BOOT_PATH, 0, 0).expect("open"))
            .expect("open reply");
        let fd = decode_reply_u64(open);
        let written = svc
            .handle(
                write_message(ReadWriteRequest {
                    fd,
                    buf_ptr: 0,
                    len: 16,
                })
                .expect("write"),
            )
            .expect("write reply");
        assert_eq!(decode_reply_u64(written), 16);
        svc.handle(close_message(CloseRequest { fd }).expect("close"))
            .expect("close reply");
        let fd = decode_reply_u64(
            svc.handle(openat_inline_message(0, RAMFS_BOOT_PATH, 0, 0).expect("open2"))
                .expect("open2 reply"),
        );
        let read = svc
            .handle(
                read_message(ReadWriteRequest {
                    fd,
                    buf_ptr: 0,
                    len: 32,
                })
                .expect("read"),
            )
            .expect("read reply");
        assert_eq!(decode_reply_u64(read), 16);
        let stat = svc
            .handle(statx_inline_message(0, RAMFS_BOOT_PATH, 0, 0).expect("stat"))
            .expect("stat reply");
        assert_ne!(decode_reply_u64(stat), 0);
    }

    #[test]
    fn unsupported_non_file_ops_are_clear() {
        let mut backend = RamFsBackend::new();
        assert_eq!(backend.node_kind(b"/ram"), Ok(RamFsNodeKind::Directory));
        assert_eq!(backend.ioctl(100, 0, 0), Err(VfsError::Unsupported));
    }

    #[test]
    fn ramfs_userspace_integration_source_markers_are_present() {
        let init_src = include_str!(
            "../../../../../crates/yarm-control-plane-servers/src/control_plane/init/service.rs"
        );
        let pm_src = include_str!(
            "../../../../../crates/yarm-control-plane-servers/src/control_plane/process_manager/service.rs"
        );
        let initramfs_src =
            include_str!("../../../../../crates/yarm-fs-servers/src/fs/initramfs/archive.rs");
        let ramfs_bin_src = include_str!("../../bin/ramfs_srv.rs");
        for marker in [
            "INIT_RAMFS_SPAWN_BEGIN",
            "INIT_RAMFS_SPAWN_OK",
            "VFS_MOUNT_REGISTER_RAMFS_OK prefix=",
        ] {
            assert!(init_src.contains(marker), "missing init marker: {marker}");
        }
        assert!(pm_src.contains("PM_IMAGE_ID_11_RAMFS_SRV"));
        assert!(pm_src.contains("/initramfs/sbin/ramfs_srv"));
        assert!(initramfs_src.contains("INITRAMFS_RAMFS_SRV_PATH"));
        assert!(initramfs_src.contains("sbin/ramfs_srv"));
        assert!(ramfs_bin_src.contains("RAMFS_BIN_ENTRY_START"));
        assert!(ramfs_bin_src.contains("RAMFS_BEFORE_RUN"));
    }

    #[test]
    fn ramfs_server_contract_docs_match_behavior() {
        // Pass 4 (2026-06-15): RAMFS server contract migrated into the
        // consolidated doc/FILESYSTEM_AND_STORAGE_CONTRACTS.md §3 + §11.
        let doc = include_str!("../../../../../doc/FILESYSTEM_AND_STORAGE_CONTRACTS.md");
        assert!(doc.contains("/ram"));
        for marker in [
            "INIT_RAMFS_SPAWN_BEGIN",
            "INIT_RAMFS_SPAWN_OK",
            "PM_IMAGE_ID_11_RAMFS_SRV",
            "RAMFS_BIN_ENTRY_START",
            "RAMFS_BEFORE_RUN",
            "RAMFS_CONFIG_FOUND prefix=...",
            "RAMFS_CONFIG_DEFAULT prefix=/ram reason=missing-config",
            "RAMFS_MOUNT_READY prefix=...",
            "RAMFS_MOUNT_FAILED reason=...",
            "VFS_MOUNT_REGISTER_RAMFS_OK prefix=...",
        ] {
            assert!(doc.contains(marker), "missing doc marker: {marker}");
        }
        assert!(doc.contains("memory-only"));
        assert!(doc.contains("VFS_OP_WRITE"));
    }

    #[test]
    fn vc1c_two_instances_seed_the_same_handles_and_their_own_bytes() {
        use super::{
            RAMFS_FD_WITNESS_FILES, RAMFS_FD_WITNESS_LEN, fd_witness_stat_reply,
            ramfs_fd_witness_byte, run_request_loop, seed_fd_witness_files,
            service_from_startup_config,
        };
        use yarm_ipc_abi::vfs_abi::{VFS_OP_READ, VfsCompletion};
        let mut a = service_from_startup_config(super::RamFsStartupConfig::default_compat())
            .unwrap()
            .0;
        let mut b = service_from_startup_config(super::RamFsStartupConfig::default_compat())
            .unwrap()
            .0;
        run_request_loop(&mut a).unwrap();
        run_request_loop(&mut b).unwrap();
        seed_fd_witness_files(&mut a, 10006).unwrap();
        seed_fd_witness_files(&mut b, 10013).unwrap();
        assert_eq!(a.backend().handle_stats(), b.backend().handle_stats());
        // The stat hook reports (next << 16) | open, and opens nothing.
        let stat = statx_inline_message(0, b"/ram/b/vc1c-stat", 0, 0).unwrap();
        let (next, live) = b.backend().handle_stats();
        let r = fd_witness_stat_reply(&b, &stat).unwrap();
        let (c, _) = VfsCompletion::decode(r.as_slice()).unwrap();
        assert_eq!(c.value, (next << 16) | live as u64);
        assert_eq!(b.backend().handle_stats(), (next, live));
        // Same path, same handle number, different bytes on each instance.
        let open = openat_inline_message(0, RAMFS_FD_WITNESS_FILES[1], 0, 0).unwrap();
        let ha = VfsCompletion::decode(a.handle_completion(open).as_slice())
            .unwrap()
            .0
            .value;
        let hb = VfsCompletion::decode(b.handle_completion(open).as_slice())
            .unwrap()
            .0
            .value;
        assert_eq!(ha, hb, "two instances, one handle number");
        let read = |svc: &mut super::RamFsService, h| {
            let m = svc.handle_completion(
                read_message(ReadWriteRequest {
                    fd: h,
                    buf_ptr: 0,
                    len: 8,
                })
                .unwrap(),
            );
            let (c, d) = VfsCompletion::decode(m.as_slice()).unwrap();
            assert_eq!(c.op, VFS_OP_READ);
            d.to_vec()
        };
        let want = |tid| {
            (0..8)
                .map(|i| ramfs_fd_witness_byte(tid, 1, i))
                .collect::<alloc::vec::Vec<_>>()
        };
        assert_eq!(read(&mut a, ha), want(10006));
        assert_eq!(read(&mut b, hb), want(10013));
        assert_ne!(want(10006), want(10013));
        assert!(RAMFS_FD_WITNESS_LEN <= 104);
    }
}
